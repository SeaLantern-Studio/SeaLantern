use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sealantern_core::app_plugin::{
    GrantKind, PolicyDecision, PolicyDenialReason, PolicyFacts, ScopeBinding, ScopeKind,
    TrustSource, capability, evaluate,
};
use sealantern_feature::app_plugin::{PluginCapability, PluginLoader, PluginManifest};
use sealantern_infra::persistence::{Migration, PersistenceError, SqlValue, SqliteDatabase};
use tokio::sync::Mutex;
use uuid::Uuid;

const TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_AUDIT_ROWS: i64 = 10_000;
const MAX_SESSIONS: usize = 1_024;
const MAX_SESSION_GRANTS: usize = 1_024;
const MAX_SESSION_APPROVALS: usize = 1_024;
const MAX_SESSION_TOKENS: usize = 1_024;

const UPSERT_GRANT: &str = "INSERT INTO plugin_policy_grants(plugin_id, capability_id, scope_kind, scope_value, granted_at, revoked_at) \
    VALUES(?1, ?2, ?3, ?4, ?5, NULL) \
    ON CONFLICT(plugin_id, capability_id, scope_kind, scope_value) \
    DO UPDATE SET granted_at=excluded.granted_at, revoked_at=NULL";

type ActiveGrants = HashSet<(String, String, String)>;

/// 插件授权状态服务的错误。
#[derive(Debug)]
pub enum PluginPolicyError {
    Persistence(PersistenceError),
    InvalidInput(&'static str),
    Denied(PolicyDenialReason),
    TokenExpired,
    TokenUnknown,
    CapacityExceeded(&'static str),
}

impl std::fmt::Display for PluginPolicyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Persistence(error) => {
                write!(formatter, "plugin policy persistence failed: {error}")
            }
            Self::InvalidInput(subject) => {
                write!(formatter, "invalid plugin policy input: {subject}")
            }
            Self::Denied(reason) => write!(formatter, "plugin policy denied: {}", reason.as_str()),
            Self::TokenExpired => formatter.write_str("plugin approval token expired"),
            Self::TokenUnknown => {
                formatter.write_str("plugin approval token is unknown or already used")
            }
            Self::CapacityExceeded(subject) => {
                write!(formatter, "plugin policy capacity exceeded: {subject}")
            }
        }
    }
}

impl std::error::Error for PluginPolicyError {}

impl From<PersistenceError> for PluginPolicyError {
    fn from(error: PersistenceError) -> Self {
        Self::Persistence(error)
    }
}

/// 一条脱敏后的插件审计事件。
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct AuditEntry {
    pub id: i64,
    pub plugin_id: String,
    pub capability_id: String,
    pub scope: Option<ScopeBinding>,
    pub outcome: String,
    pub detail: String,
    pub created_at_unix_secs: i64,
}

/// 会话授权记录。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct SessionGrant {
    pub session_id: String,
    pub plugin_id: String,
    pub capability_id: String,
    pub scope: Option<ScopeBinding>,
}

/// 已签发的会话审批状态；token 只在内存中保存。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct SessionApproval {
    pub session_id: String,
    pub plugin_id: String,
    pub capability_id: String,
    pub scope: Option<ScopeBinding>,
}

#[derive(Debug, Clone)]
struct ApprovalToken {
    session_id: String,
    plugin_id: String,
    capability_id: String,
    scope: Option<ScopeBinding>,
    expires_at: SystemTime,
}

#[derive(Default)]
struct SessionState {
    grants: HashSet<SessionGrantKey>,
    approvals: HashSet<SessionApprovalKey>,
    tokens: HashMap<String, ApprovalToken>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SessionGrantKey {
    plugin_id: String,
    capability_id: String,
    scope: Option<ScopeBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SessionApprovalKey {
    plugin_id: String,
    capability_id: String,
    scope: Option<ScopeBinding>,
}

/// 插件策略的 SQLite 状态和进程内会话状态。
#[derive(Clone)]
pub struct PluginPolicyStore {
    pub(super) database: SqliteDatabase,
    sessions: Arc<Mutex<HashMap<String, SessionState>>>,
}

impl PluginPolicyStore {
    /// 打开状态库并执行版本化迁移。
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self, PluginPolicyError> {
        let database = SqliteDatabase::open(path).await?;
        database
            .migrate(vec![
                Migration {
                    version: 1,
                    name: "create plugin policy state",
                    sql: "CREATE TABLE IF NOT EXISTS plugin_policy_grants (\
                    plugin_id TEXT NOT NULL,\
                    capability_id TEXT NOT NULL,\
                    scope_kind TEXT NOT NULL,\
                    scope_value TEXT NOT NULL,\
                    granted_at INTEGER NOT NULL,\
                    revoked_at INTEGER,\
                    PRIMARY KEY (plugin_id, capability_id, scope_kind, scope_value)\
                 );\
                 CREATE TABLE IF NOT EXISTS plugin_policy_trust (\
                    plugin_id TEXT PRIMARY KEY NOT NULL,\
                    trust_source TEXT NOT NULL,\
                    updated_at INTEGER NOT NULL\
                 );\
                 CREATE TABLE IF NOT EXISTS plugin_policy_plugins (\
                    plugin_id TEXT PRIMARY KEY NOT NULL,\
                    enabled INTEGER NOT NULL DEFAULT 0,\
                    updated_at INTEGER NOT NULL\
                 );\
                 CREATE TABLE IF NOT EXISTS plugin_policy_audit (\
                    id INTEGER PRIMARY KEY AUTOINCREMENT,\
                    plugin_id TEXT NOT NULL,\
                    capability_id TEXT NOT NULL,\
                    scope_kind TEXT,\
                    scope_value TEXT,\
                    outcome TEXT NOT NULL,\
                    detail TEXT NOT NULL,\
                    created_at INTEGER NOT NULL\
                 );",
                },
                Migration {
                    version: 2,
                    name: "bind plugin policy to bundle fingerprint",
                    sql: "CREATE TABLE IF NOT EXISTS plugin_policy_bundles (\
                    plugin_id TEXT PRIMARY KEY NOT NULL,\
                    fingerprint TEXT NOT NULL,\
                    updated_at INTEGER NOT NULL\
                 );",
                },
                Migration {
                    version: 3,
                    name: "create plugin private key value storage",
                    sql: "CREATE TABLE plugin_storage (\
                        plugin_id TEXT NOT NULL,\
                        key TEXT NOT NULL,\
                        value TEXT NOT NULL,\
                        PRIMARY KEY (plugin_id, key)\
                    ) WITHOUT ROWID;",
                },
            ])
            .await?;
        Ok(Self {
            database,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn database_path(&self) -> &Path {
        self.database.path()
    }

    /// Binds policy state to the bundle that is about to execute plugin code.
    /// A first observation deliberately invalidates legacy id-only state.
    pub async fn reconcile_bundle(
        &self,
        plugin_id: &str,
        fingerprint: &str,
    ) -> Result<(), PluginPolicyError> {
        validate_plugin_id(plugin_id)?;
        if fingerprint.len() != 64 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(PluginPolicyError::InvalidInput("bundle fingerprint"));
        }
        let rows = self
            .database
            .query(
                "SELECT fingerprint FROM plugin_policy_bundles WHERE plugin_id=?1",
                params(vec![text(plugin_id)]),
                |row| row.get::<_, String>(0),
            )
            .await?;
        if rows.first().is_some_and(|stored| stored == fingerprint) {
            return Ok(());
        }

        let timestamp = now();
        self.database
            .execute(
                "UPDATE plugin_policy_grants SET revoked_at=?2 WHERE plugin_id=?1 AND revoked_at IS NULL",
                params(vec![text(plugin_id), SqlValue::Integer(timestamp)]),
            )
            .await?;
        self.database
            .execute(
                "DELETE FROM plugin_policy_trust WHERE plugin_id=?1",
                params(vec![text(plugin_id)]),
            )
            .await?;
        self.database
            .execute(
                "INSERT INTO plugin_policy_plugins(plugin_id, enabled, updated_at) VALUES(?1, 0, ?2) \
                 ON CONFLICT(plugin_id) DO UPDATE SET enabled=0, updated_at=excluded.updated_at",
                params(vec![text(plugin_id), SqlValue::Integer(timestamp)]),
            )
            .await?;
        self.database
            .execute(
                "INSERT INTO plugin_policy_bundles(plugin_id, fingerprint, updated_at) VALUES(?1, ?2, ?3) \
                 ON CONFLICT(plugin_id) DO UPDATE SET fingerprint=excluded.fingerprint, updated_at=excluded.updated_at",
                params(vec![text(plugin_id), text(fingerprint), SqlValue::Integer(timestamp)]),
            )
            .await?;
        self.clear_plugin_session_state(plugin_id).await;
        Ok(())
    }

    /// 写入或恢复一个持久能力授权。
    pub async fn grant_persistent(
        &self,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&ScopeBinding>,
    ) -> Result<(), PluginPolicyError> {
        validate_ids(plugin_id, capability_id)?;
        validate_scope(scope)?;
        let (kind, value) = scope_columns(scope);
        self.database
            .execute(
                UPSERT_GRANT,
                params(vec![
                    text(plugin_id),
                    text(capability_id),
                    text(&kind),
                    text(&value),
                    SqlValue::Integer(now()),
                ]),
            )
            .await?;
        Ok(())
    }

    /// 选服仅修改该插件的服务器授权。撤销与写入必须在同一事务中提交，
    /// 避免崩溃或并发读取时暴露部分授权或两个实例。
    pub(super) async fn replace_server_grants(
        &self,
        manifest: &PluginManifest,
        server_id: Option<&str>,
    ) -> Result<(), PluginPolicyError> {
        validate_plugin_id(&manifest.id)?;
        if !manifest.requires_server() || PluginLoader::validate_manifest(manifest).is_err() {
            return Err(PluginPolicyError::InvalidInput("dynamic server manifest"));
        }
        let binding = server_id.map(server_binding).transpose()?;
        let capabilities: Vec<_> = manifest
            .capabilities
            .iter()
            .filter(|entry| entry.scope_kind == Some(ScopeKind::ServerInstance))
            .map(|entry| text(&entry.id))
            .collect();
        let plugin = text(&manifest.id);
        let kind = text(scope_kind_name(ScopeKind::ServerInstance));
        self.database
            .write("replace plugin server grants", move |tx| {
                let timestamp = SqlValue::Integer(now());
                tx.execute(
                    "UPDATE plugin_policy_grants SET revoked_at=?3 \
                     WHERE plugin_id=?1 AND scope_kind=?2 AND revoked_at IS NULL",
                    [&plugin, &kind, &timestamp],
                )?;
                if let Some(binding) = binding {
                    let value = text(&binding.value);
                    for capability in capabilities {
                        tx.execute(
                            UPSERT_GRANT,
                            [&plugin, &capability, &kind, &value, &timestamp],
                        )?;
                    }
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// 只有所有动态声明都绑定至同一个实例时才恢复选择。
    pub(super) async fn selected_server(
        &self,
        manifest: &PluginManifest,
    ) -> Result<Option<String>, PluginPolicyError> {
        if !manifest.requires_server() {
            return Ok(None);
        }
        let active = self.active_grants(&manifest.id).await?;
        Ok(selected_binding(manifest, &active).map(|binding| binding.value))
    }

    pub async fn revoke_persistent(
        &self,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&ScopeBinding>,
    ) -> Result<(), PluginPolicyError> {
        validate_ids(plugin_id, capability_id)?;
        validate_scope(scope)?;
        let (kind, value) = scope_columns(scope);
        self.database
            .execute(
                "UPDATE plugin_policy_grants SET revoked_at=?5 WHERE plugin_id=?1 AND capability_id=?2 \
                 AND scope_kind = ?3 AND scope_value = ?4",
                params(vec![
                    text(plugin_id),
                    text(capability_id),
                    text(&kind),
                    text(&value),
                    SqlValue::Integer(now()),
                ]),
            )
            .await?;
        Ok(())
    }

    pub async fn set_trust(
        &self,
        plugin_id: &str,
        source: TrustSource,
    ) -> Result<(), PluginPolicyError> {
        validate_plugin_id(plugin_id)?;
        self.database
            .execute(
                "INSERT INTO plugin_policy_trust(plugin_id, trust_source, updated_at) VALUES(?1, ?2, ?3) \
                 ON CONFLICT(plugin_id) DO UPDATE SET trust_source=excluded.trust_source, updated_at=excluded.updated_at",
                params(vec![text(plugin_id), text(trust_name(source)), SqlValue::Integer(now())]),
            )
            .await?;
        Ok(())
    }

    pub async fn trust_source(&self, plugin_id: &str) -> Result<TrustSource, PluginPolicyError> {
        validate_plugin_id(plugin_id)?;
        let rows = self
            .database
            .query(
                "SELECT trust_source FROM plugin_policy_trust WHERE plugin_id=?1",
                params(vec![text(plugin_id)]),
                |row| row.get::<_, String>(0),
            )
            .await?;
        rows.first()
            .map(|value| parse_trust(value))
            .transpose()
            .map(|value| value.unwrap_or(TrustSource::UntrustedLocal))
    }

    pub async fn set_enabled(
        &self,
        plugin_id: &str,
        enabled: bool,
    ) -> Result<(), PluginPolicyError> {
        validate_plugin_id(plugin_id)?;
        self.database
            .execute(
                "INSERT INTO plugin_policy_plugins(plugin_id, enabled, updated_at) VALUES(?1, ?2, ?3) \
                 ON CONFLICT(plugin_id) DO UPDATE SET enabled=excluded.enabled, updated_at=excluded.updated_at",
                params(vec![
                    text(plugin_id),
                    SqlValue::Integer(i64::from(enabled)),
                    SqlValue::Integer(now()),
                ]),
            )
            .await?;
        Ok(())
    }

    pub async fn is_enabled(&self, plugin_id: &str) -> Result<bool, PluginPolicyError> {
        validate_plugin_id(plugin_id)?;
        let rows = self
            .database
            .query(
                "SELECT enabled FROM plugin_policy_plugins WHERE plugin_id=?1",
                params(vec![text(plugin_id)]),
                |row| row.get::<_, i64>(0),
            )
            .await?;
        Ok(rows.first().copied().unwrap_or(0) != 0)
    }

    /// 为当前会话授予临时能力。
    pub async fn grant_session(&self, grant: SessionGrant) -> Result<(), PluginPolicyError> {
        validate_ids(&grant.plugin_id, &grant.capability_id)?;
        validate_session_id(&grant.session_id)?;
        validate_scope(grant.scope.as_ref())?;
        let mut sessions = self.sessions.lock().await;
        cleanup_sessions(&mut sessions);
        let session = session_state(&mut sessions, &grant.session_id)?;
        let key = SessionGrantKey {
            plugin_id: grant.plugin_id,
            capability_id: grant.capability_id,
            scope: grant.scope,
        };
        if !session.grants.contains(&key) && session.grants.len() >= MAX_SESSION_GRANTS {
            return Err(PluginPolicyError::CapacityExceeded("session grants"));
        }
        session.grants.insert(key);
        Ok(())
    }

    pub async fn approve_session(
        &self,
        approval: SessionApproval,
    ) -> Result<(), PluginPolicyError> {
        validate_ids(&approval.plugin_id, &approval.capability_id)?;
        validate_session_id(&approval.session_id)?;
        validate_scope(approval.scope.as_ref())?;
        let mut sessions = self.sessions.lock().await;
        cleanup_sessions(&mut sessions);
        let session = session_state(&mut sessions, &approval.session_id)?;
        let key = SessionApprovalKey {
            plugin_id: approval.plugin_id,
            capability_id: approval.capability_id,
            scope: approval.scope.clone(),
        };
        if !session.approvals.contains(&key) && session.approvals.len() >= MAX_SESSION_APPROVALS {
            return Err(PluginPolicyError::CapacityExceeded("session approvals"));
        }
        session.approvals.insert(key);
        Ok(())
    }

    /// 签发一个与具体能力和 scope 绑定的单次审批 token。
    pub async fn issue_single_use_token(
        &self,
        session_id: &str,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<ScopeBinding>,
    ) -> Result<String, PluginPolicyError> {
        validate_ids(plugin_id, capability_id)?;
        validate_session_id(session_id)?;
        validate_scope(scope.as_ref())?;
        let token = Uuid::new_v4().to_string();
        let mut sessions = self.sessions.lock().await;
        cleanup_sessions(&mut sessions);
        let session = session_state(&mut sessions, session_id)?;
        if session.tokens.len() >= MAX_SESSION_TOKENS {
            return Err(PluginPolicyError::CapacityExceeded("session approval tokens"));
        }
        session.tokens.insert(
            token.clone(),
            ApprovalToken {
                session_id: session_id.to_owned(),
                plugin_id: plugin_id.to_owned(),
                capability_id: capability_id.to_owned(),
                scope,
                expires_at: SystemTime::now() + TOKEN_TTL,
            },
        );
        Ok(token)
    }

    /// 清除一项会话中的所有临时授权和审批材料。
    pub async fn end_session(&self, session_id: &str) -> Result<(), PluginPolicyError> {
        validate_session_id(session_id)?;
        let mut sessions = self.sessions.lock().await;
        sessions.remove(session_id);
        Ok(())
    }

    /// 消费单次 token；不匹配、过期或重复使用均失败。
    pub async fn consume_single_use_token(
        &self,
        session_id: &str,
        token: &str,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&ScopeBinding>,
    ) -> Result<(), PluginPolicyError> {
        validate_session_id(session_id)?;
        validate_scope(scope)?;
        let mut sessions = self.sessions.lock().await;
        cleanup_sessions(&mut sessions);
        let session = sessions
            .get_mut(session_id)
            .ok_or(PluginPolicyError::TokenUnknown)?;
        let approval = session
            .tokens
            .remove(token)
            .ok_or(PluginPolicyError::TokenUnknown)?;
        if approval.expires_at <= SystemTime::now() {
            return Err(PluginPolicyError::TokenExpired);
        }
        if approval.session_id != session_id
            || approval.plugin_id != plugin_id
            || approval.capability_id != capability_id
            || approval.scope.as_ref() != scope
        {
            return Err(PluginPolicyError::TokenUnknown);
        }
        Ok(())
    }

    /// 将授权事实交给 core 策略求值器，并返回可记录的结果。
    pub async fn evaluate(
        &self,
        session_id: Option<&str>,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&ScopeBinding>,
        declared: bool,
        single_use_approved: bool,
    ) -> Result<PolicyDecision, PluginPolicyError> {
        validate_ids(plugin_id, capability_id)?;
        validate_scope(scope)?;
        if let Some(session_id) = session_id {
            validate_session_id(session_id)?;
        }
        if !self.is_enabled(plugin_id).await? {
            return Ok(PolicyDecision::Deny(PolicyDenialReason::PluginNotEnabled));
        }
        let trust = self.trust_source(plugin_id).await?;
        let persistent = self
            .has_persistent_grant(plugin_id, capability_id, scope)
            .await?;
        let session = if let Some(session_id) = session_id {
            let sessions = self.sessions.lock().await;
            sessions.get(session_id).map(|state| {
                let key = SessionGrantKey {
                    plugin_id: plugin_id.to_owned(),
                    capability_id: capability_id.to_owned(),
                    scope: scope.cloned(),
                };
                let approval = SessionApprovalKey {
                    plugin_id: plugin_id.to_owned(),
                    capability_id: capability_id.to_owned(),
                    scope: scope.cloned(),
                };
                (state.grants.contains(&key), state.approvals.contains(&approval))
            })
        } else {
            None
        };
        let descriptor = sealantern_core::app_plugin::capability(capability_id);
        let grant = match descriptor.map(|value| value.grant) {
            Some(GrantKind::Persistent) if persistent => Some(GrantKind::Persistent),
            Some(GrantKind::Session) if session.is_some_and(|value| value.0) => {
                Some(GrantKind::Session)
            }
            _ => None,
        };
        let session_approved = session.is_some_and(|value| value.1);
        // 即使持久授权记录有误，也不能把另一插件的私有数据授权给当前主体。
        let decision = if scope.is_some_and(|binding| {
            binding.kind == ScopeKind::PluginData && binding.value != plugin_id
        }) {
            PolicyDecision::Deny(PolicyDenialReason::ScopeNotAllowed)
        } else {
            evaluate(PolicyFacts {
                capability_id,
                scope,
                declared,
                trust_source: trust,
                grant,
                session_approved,
                single_use_approved,
            })
        };
        self.audit(
            plugin_id,
            capability_id,
            scope,
            match decision {
                PolicyDecision::Allow => "allow",
                PolicyDecision::Deny(_) => "deny",
            },
            match decision {
                PolicyDecision::Allow => "policy accepted",
                PolicyDecision::Deny(reason) => reason.as_str(),
            },
        )
        .await?;
        Ok(decision)
    }

    pub async fn audit_entries(&self, limit: u32) -> Result<Vec<AuditEntry>, PluginPolicyError> {
        let limit = i64::from(limit.clamp(1, 500));
        self.database
            .query(
                "SELECT id, plugin_id, capability_id, scope_kind, scope_value, outcome, detail, created_at \
                 FROM plugin_policy_audit ORDER BY id DESC LIMIT ?1",
                params(vec![SqlValue::Integer(limit)]),
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, i64>(7)?,
                    ))
                },
            )
            .await?
            .into_iter()
            .map(|(id, plugin_id, capability_id, kind, value, outcome, detail, created_at)| {
                let scope = match (kind, value) {
                    (Some(kind), Some(value)) if kind.is_empty() && value.is_empty() => None,
                    (Some(kind), Some(value)) => Some(
                        ScopeBinding::new(parse_scope_kind(&kind)?, value)
                            .map_err(|_| PluginPolicyError::InvalidInput("stored audit scope"))?,
                    ),
                    (None, None) => None,
                    _ => return Err(PluginPolicyError::InvalidInput("stored audit scope")),
                };
                Ok(AuditEntry {
                    id,
                    plugin_id,
                    capability_id,
                    scope,
                    outcome,
                    detail,
                    created_at_unix_secs: created_at,
                })
            })
            .collect()
    }

    async fn active_grants(&self, plugin_id: &str) -> Result<ActiveGrants, PluginPolicyError> {
        let rows = self
            .database
            .query(
                "SELECT capability_id, scope_kind, scope_value FROM plugin_policy_grants \
                 WHERE plugin_id=?1 AND revoked_at IS NULL",
                [text(plugin_id)],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// 选服与授权展示共用同一次查询，避免切换时将不同快照的授权拼在一起。
    pub(super) async fn declared_grants(
        &self,
        manifest: &PluginManifest,
    ) -> Result<Vec<PluginCapability>, PluginPolicyError> {
        let active = self.active_grants(&manifest.id).await?;
        let selected = selected_binding(manifest, &active);
        Ok(manifest
            .capabilities
            .iter()
            .filter_map(|entry| match entry.scope_kind {
                Some(ScopeKind::ServerInstance) => Some(PluginCapability {
                    id: entry.id.clone(),
                    scope: Some(selected.clone()?),
                    scope_kind: None,
                }),
                Some(_) => None,
                None => Some(entry.clone()),
            })
            .filter(|entry| {
                let Some(descriptor) = capability(&entry.id) else {
                    return false;
                };
                let scope = entry.scope.as_ref();
                if !descriptor.enabled
                    || descriptor.grant != GrantKind::Persistent
                    || descriptor.scope != scope.map(|binding| binding.kind)
                    || scope.is_some_and(|binding| {
                        matches!(binding.kind, ScopeKind::PluginData | ScopeKind::PluginBundle)
                            && binding.value != manifest.id
                    })
                {
                    return false;
                }
                let (kind, value) = scope_columns(scope);
                active.contains(&(entry.id.clone(), kind, value))
            })
            .collect())
    }

    async fn has_persistent_grant(
        &self,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&ScopeBinding>,
    ) -> Result<bool, PluginPolicyError> {
        let (kind, value) = scope_columns(scope);
        let rows = self
            .database
            .query(
                "SELECT 1 FROM plugin_policy_grants WHERE plugin_id=?1 AND capability_id=?2 \
                 AND scope_kind = ?3 AND scope_value = ?4 AND revoked_at IS NULL LIMIT 1",
                params(vec![text(plugin_id), text(capability_id), text(&kind), text(&value)]),
                |_| Ok(()),
            )
            .await?;
        Ok(!rows.is_empty())
    }

    async fn audit(
        &self,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&ScopeBinding>,
        outcome: &str,
        detail: &str,
    ) -> Result<(), PluginPolicyError> {
        let (kind, value) = scope_columns(scope);
        let detail = redact_detail(detail);
        self.database
            .execute(
                "INSERT INTO plugin_policy_audit(plugin_id, capability_id, scope_kind, scope_value, outcome, detail, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params(vec![
                    text(plugin_id),
                    text(capability_id),
                    text(&kind),
                    text(&value),
                    text(outcome),
                    text(&detail),
                    SqlValue::Integer(now()),
                ]),
            )
            .await?;
        self.database
            .execute(
                "DELETE FROM plugin_policy_audit WHERE id <= COALESCE((\
                    SELECT id FROM plugin_policy_audit ORDER BY id DESC LIMIT 1 OFFSET ?1\
                 ), 0)",
                params(vec![SqlValue::Integer(MAX_AUDIT_ROWS)]),
            )
            .await?;
        Ok(())
    }

    async fn clear_plugin_session_state(&self, plugin_id: &str) {
        let mut sessions = self.sessions.lock().await;
        sessions.retain(|_, state| {
            state.grants.retain(|grant| grant.plugin_id != plugin_id);
            state
                .approvals
                .retain(|approval| approval.plugin_id != plugin_id);
            state.tokens.retain(|_, token| token.plugin_id != plugin_id);
            !state.grants.is_empty() || !state.approvals.is_empty() || !state.tokens.is_empty()
        });
    }
}

fn server_binding(server_id: &str) -> Result<ScopeBinding, PluginPolicyError> {
    if server_id.trim() != server_id {
        return Err(PluginPolicyError::InvalidInput("server_id"));
    }
    ScopeBinding::new(ScopeKind::ServerInstance, server_id)
        .map_err(|_| PluginPolicyError::InvalidInput("server_id"))
}

fn selected_binding(manifest: &PluginManifest, active: &ActiveGrants) -> Option<ScopeBinding> {
    if !manifest.requires_server() || PluginLoader::validate_manifest(manifest).is_err() {
        return None;
    }
    let server_kind = scope_kind_name(ScopeKind::ServerInstance);
    let mut servers = active
        .iter()
        .filter(|(_, kind, _)| kind == server_kind)
        .map(|(_, _, value)| value);
    let id = servers.next()?;
    if servers.any(|other| other != id) {
        return None;
    }
    let binding = server_binding(id).ok()?;
    let complete = manifest
        .capabilities
        .iter()
        .filter(|entry| entry.scope_kind == Some(ScopeKind::ServerInstance))
        .all(|entry| active.contains(&(entry.id.clone(), server_kind.to_owned(), id.clone())));
    complete.then_some(binding)
}

fn validate_ids(plugin_id: &str, capability_id: &str) -> Result<(), PluginPolicyError> {
    validate_plugin_id(plugin_id)?;
    sealantern_core::app_plugin::CapabilityId::new(capability_id)
        .map(|_| ())
        .map_err(|_| PluginPolicyError::InvalidInput("capability_id"))
}

fn validate_plugin_id(plugin_id: &str) -> Result<(), PluginPolicyError> {
    if plugin_id.is_empty()
        || plugin_id.len() > 128
        || !plugin_id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_')
        })
    {
        return Err(PluginPolicyError::InvalidInput("plugin_id"));
    }
    Ok(())
}

fn validate_session_id(session_id: &str) -> Result<(), PluginPolicyError> {
    if session_id.is_empty() || session_id.len() > 128 || session_id.chars().any(char::is_control) {
        return Err(PluginPolicyError::InvalidInput("session_id"));
    }
    Ok(())
}

fn validate_scope(scope: Option<&ScopeBinding>) -> Result<(), PluginPolicyError> {
    if let Some(scope) = scope {
        ScopeBinding::new(scope.kind, &scope.value)
            .map_err(|_| PluginPolicyError::InvalidInput("scope"))?;
    }
    Ok(())
}

fn cleanup_sessions(sessions: &mut HashMap<String, SessionState>) {
    let now = SystemTime::now();
    sessions.retain(|_, session| {
        session.tokens.retain(|_, token| token.expires_at > now);
        !session.grants.is_empty() || !session.approvals.is_empty() || !session.tokens.is_empty()
    });
}

fn session_state<'a>(
    sessions: &'a mut HashMap<String, SessionState>,
    session_id: &str,
) -> Result<&'a mut SessionState, PluginPolicyError> {
    if !sessions.contains_key(session_id) && sessions.len() >= MAX_SESSIONS {
        return Err(PluginPolicyError::CapacityExceeded("sessions"));
    }
    Ok(sessions.entry(session_id.to_owned()).or_default())
}

fn scope_columns(scope: Option<&ScopeBinding>) -> (String, String) {
    scope.map_or_else(
        || (String::new(), String::new()),
        |scope| (scope_kind_name(scope.kind).to_owned(), scope.value.clone()),
    )
}

fn scope_kind_name(value: sealantern_core::app_plugin::ScopeKind) -> &'static str {
    use sealantern_core::app_plugin::ScopeKind;
    match value {
        ScopeKind::PluginData => "plugin_data",
        ScopeKind::PluginBundle => "plugin_bundle",
        ScopeKind::ServerInstance => "server_instance",
        ScopeKind::AppGlobal => "app_global",
        ScopeKind::NetworkOrigin => "network_origin",
        ScopeKind::UiExtension => "ui_extension",
        ScopeKind::HostElement => "host_element",
        ScopeKind::MarketArtifact => "market_artifact",
        ScopeKind::ApprovedExecutable => "approved_executable",
    }
}

fn parse_scope_kind(
    value: &str,
) -> Result<sealantern_core::app_plugin::ScopeKind, PluginPolicyError> {
    use sealantern_core::app_plugin::ScopeKind;
    match value {
        "plugin_data" => Ok(ScopeKind::PluginData),
        "plugin_bundle" => Ok(ScopeKind::PluginBundle),
        "server_instance" => Ok(ScopeKind::ServerInstance),
        "app_global" => Ok(ScopeKind::AppGlobal),
        "network_origin" => Ok(ScopeKind::NetworkOrigin),
        "ui_extension" => Ok(ScopeKind::UiExtension),
        "host_element" => Ok(ScopeKind::HostElement),
        "market_artifact" => Ok(ScopeKind::MarketArtifact),
        "approved_executable" => Ok(ScopeKind::ApprovedExecutable),
        _ => Err(PluginPolicyError::InvalidInput("stored scope kind")),
    }
}

fn trust_name(value: TrustSource) -> &'static str {
    match value {
        TrustSource::UntrustedLocal => "untrusted_local",
        TrustSource::StandardMarketplace => "standard_marketplace",
        TrustSource::VerifiedPublisher => "verified_publisher",
        TrustSource::LocallyTrusted => "locally_trusted",
        TrustSource::BuiltIn => "built_in",
    }
}

fn parse_trust(value: &str) -> Result<TrustSource, PluginPolicyError> {
    match value {
        "untrusted_local" => Ok(TrustSource::UntrustedLocal),
        "standard_marketplace" => Ok(TrustSource::StandardMarketplace),
        "verified_publisher" => Ok(TrustSource::VerifiedPublisher),
        "locally_trusted" => Ok(TrustSource::LocallyTrusted),
        "built_in" => Ok(TrustSource::BuiltIn),
        _ => Err(PluginPolicyError::InvalidInput("stored trust source")),
    }
}

const SENSITIVE_AUDIT_KEYS: [&str; 6] =
    ["password", "token", "secret", "authorization", "cookie", "private_key"];

fn redact_detail(value: &str) -> String {
    if let Ok(mut json) = serde_json::from_str::<serde_json::Value>(value) {
        redact_json(&mut json);
        return serde_json::to_string(&json).unwrap_or_else(|_| "<redacted json>".to_owned());
    }
    value
        .split_inclusive(is_audit_pair_delimiter)
        .map(redact_text_segment)
        .collect()
}

fn redact_json(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(values) => {
            for (key, value) in values {
                if is_sensitive_audit_key(key) {
                    *value = serde_json::Value::String("<redacted>".to_owned());
                } else {
                    redact_json(value);
                }
            }
        }
        serde_json::Value::Array(values) => values.iter_mut().for_each(redact_json),
        _ => {}
    }
}

fn redact_text_segment(segment: &str) -> String {
    let suffix_len = segment
        .chars()
        .last()
        .filter(|value| is_audit_pair_delimiter(*value))
        .map_or(0, char::len_utf8);
    let (body, suffix) = segment.split_at(segment.len() - suffix_len);
    let Some((index, separator)) = body
        .char_indices()
        .find(|(_, value)| matches!(value, '=' | ':'))
    else {
        return segment.to_owned();
    };
    let key = &body[..index];
    if !is_sensitive_audit_key(key.trim_matches(|value: char| {
        value.is_ascii_whitespace() || matches!(value, '\"' | '\'' | '{' | '}')
    })) {
        return segment.to_owned();
    }
    format!("{key}{separator}<redacted>{suffix}")
}

fn is_audit_pair_delimiter(value: char) -> bool {
    matches!(value, '&' | ';' | ',' | '\r' | '\n')
}

fn is_sensitive_audit_key(value: &str) -> bool {
    SENSITIVE_AUDIT_KEYS
        .iter()
        .any(|key| value.eq_ignore_ascii_case(key))
}

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

fn params(values: Vec<SqlValue>) -> impl IntoIterator<Item = SqlValue> + Send + 'static {
    values
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealantern_core::app_plugin::{CapabilityId, ScopeKind};

    fn path(label: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("sealantern-plugin-policy-{label}-{}", Uuid::new_v4()))
            .join("plugin-state.sqlite")
    }

    fn scope() -> ScopeBinding {
        ScopeBinding::new(ScopeKind::ServerInstance, "server-a").unwrap()
    }

    #[tokio::test]
    async fn persists_grants_trust_and_enabled_state() {
        let database = path("persist");
        let store = PluginPolicyStore::open(&database).await.unwrap();
        store
            .grant_persistent("example.plugin", "server.status.read", Some(&scope()))
            .await
            .unwrap();
        store
            .set_trust("example.plugin", TrustSource::LocallyTrusted)
            .await
            .unwrap();
        store.set_enabled("example.plugin", true).await.unwrap();
        drop(store);
        let restored = PluginPolicyStore::open(&database).await.unwrap();
        assert_eq!(
            restored.trust_source("example.plugin").await.unwrap(),
            TrustSource::LocallyTrusted
        );
        assert!(restored.is_enabled("example.plugin").await.unwrap());
        assert_eq!(
            restored
                .evaluate(None, "example.plugin", "server.status.read", Some(&scope()), true, false)
                .await
                .unwrap(),
            PolicyDecision::Allow
        );
        cleanup(database);
    }

    #[tokio::test]
    async fn changed_bundle_does_not_inherit_policy_state() {
        let database = path("bundle-identity");
        let store = PluginPolicyStore::open(&database).await.unwrap();
        store
            .reconcile_bundle("example.plugin", &"a".repeat(64))
            .await
            .unwrap();
        store
            .grant_persistent("example.plugin", "server.status.read", Some(&scope()))
            .await
            .unwrap();
        store
            .set_trust("example.plugin", TrustSource::LocallyTrusted)
            .await
            .unwrap();
        store.set_enabled("example.plugin", true).await.unwrap();
        store
            .grant_session(SessionGrant {
                session_id: "session-1".to_owned(),
                plugin_id: "example.plugin".to_owned(),
                capability_id: "server.status.read".to_owned(),
                scope: Some(scope()),
            })
            .await
            .unwrap();
        let token = store
            .issue_single_use_token(
                "session-1",
                "example.plugin",
                "server.status.read",
                Some(scope()),
            )
            .await
            .unwrap();

        store
            .reconcile_bundle("example.plugin", &"b".repeat(64))
            .await
            .unwrap();

        assert_eq!(
            store.trust_source("example.plugin").await.unwrap(),
            TrustSource::UntrustedLocal
        );
        assert!(!store.is_enabled("example.plugin").await.unwrap());
        assert!(
            !store
                .has_persistent_grant("example.plugin", "server.status.read", Some(&scope()))
                .await
                .unwrap()
        );
        assert!(matches!(
            store
                .consume_single_use_token(
                    "session-1",
                    &token,
                    "example.plugin",
                    "server.status.read",
                    Some(&scope())
                )
                .await,
            Err(PluginPolicyError::TokenUnknown)
        ));
        cleanup(database);
    }

    #[tokio::test]
    async fn single_use_token_is_bound_and_consumed_once() {
        let database = path("token");
        let store = PluginPolicyStore::open(&database).await.unwrap();
        let token = store
            .issue_single_use_token(
                "session-1",
                "example.plugin",
                "server.console.send",
                Some(scope()),
            )
            .await
            .unwrap();
        store
            .consume_single_use_token(
                "session-1",
                &token,
                "example.plugin",
                "server.console.send",
                Some(&scope()),
            )
            .await
            .unwrap();
        assert!(matches!(
            store
                .consume_single_use_token(
                    "session-1",
                    &token,
                    "example.plugin",
                    "server.console.send",
                    Some(&scope())
                )
                .await,
            Err(PluginPolicyError::TokenUnknown)
        ));
        cleanup(database);
    }

    #[tokio::test]
    async fn audit_is_redacted_and_bounded_query_is_returned() {
        let database = path("audit");
        let store = PluginPolicyStore::open(&database).await.unwrap();
        store
            .audit("example.plugin", "plugin.log.emit", None, "deny", "token=super-secret")
            .await
            .unwrap();
        let entries = store.audit_entries(500).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].detail, "token=<redacted>");
        assert!(CapabilityId::new("plugin.log.emit").is_ok());
        cleanup(database);
    }

    #[test]
    fn audit_detail_redacts_json_headers_and_query_pairs() {
        let json = redact_detail(r#"{"token":"secret","nested":{"password":"hidden"}}"#);
        assert!(!json.contains("secret"));
        assert!(!json.contains("hidden"));
        assert!(json.contains("<redacted>"));
        assert_eq!(
            redact_detail("Authorization: Bearer secret;token=another&public=value"),
            "Authorization:<redacted>;token=<redacted>&public=value"
        );
    }

    fn cleanup(path: PathBuf) {
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}

#[cfg(test)]
mod server_grants;
