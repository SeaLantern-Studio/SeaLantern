mod binding;
#[cfg(test)]
mod binding_tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{
    CoreCapabilityDispatcher, DefaultMarketGateway, PluginPolicyError, PluginPolicyStore,
    PluginReadHost,
};
use async_trait::async_trait;
use sealantern_core::app_plugin::{CapabilityDispatchError, CapabilityInvocation, ScopeKind};
use sealantern_feature::app_plugin::{
    AsyncPluginManager, PluginCapability, PluginInfo, PluginLoader, PluginManagerConfig,
    PluginState, ServerLifecycleEvent, UiAction, UiSnapshot,
};

/// 桌面端展示的信任状态和当前清单中已持久授权的能力。
#[derive(Debug, serde::Serialize)]
pub struct PluginUiPermissions {
    pub trusted: bool,
    pub grants: Vec<PluginCapability>,
}

/// 应用插件生命周期的宿主入口。
#[async_trait]
pub trait PluginService: Send + Sync {
    async fn discover(&self) -> Result<Vec<PathBuf>, PluginServiceError>;
    async fn load(&self, plugin_dir: &Path) -> Result<PluginInfo, PluginServiceError>;
    async fn enable(&self, plugin_id: &str) -> Result<(), PluginServiceError>;
    async fn disable(&self, plugin_id: &str) -> Result<(), PluginServiceError>;
    async fn unload(&self, plugin_id: &str) -> Result<(), PluginServiceError>;
    async fn plugins(&self) -> Result<Vec<PluginInfo>, PluginServiceError>;
    async fn invoke(
        &self,
        invocation: CapabilityInvocation,
    ) -> Result<serde_json::Value, PluginServiceError>;
}

/// 应用插件服务的可恢复错误。
#[derive(Debug)]
pub enum PluginServiceError {
    Runtime(sealantern_feature::app_plugin::AppPluginError),
    Policy(PluginPolicyError),
    Dispatch(CapabilityDispatchError),
    Initialization(String),
}

impl std::fmt::Display for PluginServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Runtime(error) => write!(formatter, "plugin runtime failed: {error}"),
            Self::Policy(error) => write!(formatter, "plugin policy state failed: {error}"),
            Self::Dispatch(error) => {
                write!(formatter, "plugin capability dispatch failed: {error}")
            }
            Self::Initialization(error) => {
                write!(formatter, "plugin service initialization failed: {error}")
            }
        }
    }
}

impl std::error::Error for PluginServiceError {}

impl From<sealantern_feature::app_plugin::AppPluginError> for PluginServiceError {
    fn from(error: sealantern_feature::app_plugin::AppPluginError) -> Self {
        Self::Runtime(error)
    }
}

impl From<PluginPolicyError> for PluginServiceError {
    fn from(error: PluginPolicyError) -> Self {
        Self::Policy(error)
    }
}

impl From<CapabilityDispatchError> for PluginServiceError {
    fn from(error: CapabilityDispatchError) -> Self {
        Self::Dispatch(error)
    }
}

/// 将插件运行时和安全策略状态组合为单一宿主服务。
pub struct CorePluginService {
    runtime: AsyncPluginManager,
    lifecycle: tokio::sync::Mutex<()>,
    host: Option<Arc<dyn PluginReadHost>>,
    policy: Arc<PluginPolicyStore>,
    events: Option<tokio::sync::broadcast::Receiver<ServerLifecycleEvent>>,
}

impl CorePluginService {
    /// 使用明确的目录构造服务，适用于宿主配置和测试注入。
    pub async fn open(
        plugins_dir: impl Into<PathBuf>,
        data_dir: impl Into<PathBuf>,
        state_path: impl Into<PathBuf>,
    ) -> Result<Self, PluginServiceError> {
        Self::open_with_read_host(plugins_dir, data_dir, state_path, None).await
    }

    /// 使用明确的只读宿主能力构造服务。
    pub async fn open_with_read_host(
        plugins_dir: impl Into<PathBuf>,
        data_dir: impl Into<PathBuf>,
        state_path: impl Into<PathBuf>,
        read_host: Option<Arc<dyn PluginReadHost>>,
    ) -> Result<Self, PluginServiceError> {
        let policy = Arc::new(PluginPolicyStore::open(state_path).await?);
        let market =
            Arc::new(DefaultMarketGateway::new().map_err(PluginServiceError::Initialization)?);
        let dispatcher = CoreCapabilityDispatcher::new(policy.clone(), market);
        let dispatcher = match read_host.clone() {
            Some(host) => dispatcher.with_read_host(host),
            None => dispatcher,
        };
        let dispatcher = Arc::new(dispatcher);
        Ok(Self {
            lifecycle: tokio::sync::Mutex::new(()),
            host: read_host,
            runtime: AsyncPluginManager::new(
                PluginManagerConfig::new(plugins_dir, data_dir).with_dispatcher(dispatcher),
            ),
            policy,
            events: None,
        })
    }

    /// 接入宿主的实例事件源，每次启用插件时建立独立的订阅。
    pub fn with_server_events(
        mut self,
        events: tokio::sync::broadcast::Receiver<ServerLifecycleEvent>,
    ) -> Self {
        self.events = Some(events);
        self
    }

    pub fn policy(&self) -> &Arc<PluginPolicyStore> {
        &self.policy
    }

    pub async fn ui_permissions(
        &self,
        plugin_id: &str,
    ) -> Result<PluginUiPermissions, PluginServiceError> {
        let plugin = self.loaded(plugin_id).await?;
        Ok(PluginUiPermissions {
            trusted: self
                .policy
                .trust_source(plugin_id)
                .await?
                .permits_scoped_capabilities(),
            grants: self.policy.declared_grants(&plugin.manifest).await?,
        })
    }

    /// 每次读取都复核启用状态和服务器授权。快照本身不执行插件脚本。
    pub async fn ui_panels(&self) -> Result<Vec<UiSnapshot>, PluginServiceError> {
        let mut panels = self.runtime.ui_panels().await?;
        if panels.is_empty() {
            return Ok(panels);
        }
        let mut enabled = HashMap::new();
        for plugin in self.runtime.plugins().await? {
            let manifest = plugin.manifest;
            if plugin.state != PluginState::Enabled
                || manifest.ui.is_empty()
                || !self.policy.is_enabled(&manifest.id).await?
            {
                continue;
            }
            let grants = if manifest.requires_server()
                || manifest.ui.iter().any(|panel| panel.server_id.is_some())
            {
                self.policy.declared_grants(&manifest).await?
            } else {
                Vec::new()
            };
            enabled.insert(manifest.id, grants);
        }
        panels.retain(|snapshot| {
            let Some(grants) = enabled.get(&snapshot.plugin_id) else {
                return false;
            };
            snapshot.panel.server_id.as_ref().is_none_or(|id| {
                grants.iter().any(|grant| {
                    matches!(grant.id.as_str(), "server.lifecycle.subscribe" | "server.status.read")
                        && grant.scope.as_ref().is_some_and(|scope| {
                            scope.kind == ScopeKind::ServerInstance && scope.value == *id
                        })
                })
            })
        });
        Ok(panels)
    }

    /// 不能信任旧页面传回的可见性。运行时执行前还会核对本次启用的会话、动作和值。
    pub async fn ui_action(&self, request: UiAction) -> Result<(), PluginServiceError> {
        if !self.ui_panels().await?.iter().any(|snapshot| {
            snapshot.plugin_id == request.plugin_id
                && snapshot.session == request.session
                && snapshot.panel.id == request.panel_id
                && snapshot.actions.contains(&request.action)
        }) {
            return Err(CapabilityDispatchError::InvalidRequest("active plugin UI action").into());
        }
        self.runtime.ui_action(request).await.map_err(Into::into)
    }
}

#[async_trait]
impl PluginService for CorePluginService {
    async fn discover(&self) -> Result<Vec<PathBuf>, PluginServiceError> {
        self.runtime.discover().await.map_err(Into::into)
    }

    async fn load(&self, plugin_dir: &Path) -> Result<PluginInfo, PluginServiceError> {
        // 同 ID 的另一个目录不能覆盖运行中插件的包指纹、授权和启用状态。
        let _guard = self.lifecycle.lock().await;
        let manifest =
            PluginLoader::load_manifest(plugin_dir).map_err(PluginServiceError::Runtime)?;
        if self.runtime.plugin(&manifest.id).await?.is_some() {
            return Err(CapabilityDispatchError::InvalidRequest("plugin already loaded").into());
        }
        let fingerprint =
            PluginLoader::bundle_fingerprint(plugin_dir).map_err(PluginServiceError::Runtime)?;
        self.policy
            .reconcile_bundle(&manifest.id, &fingerprint)
            .await?;
        self.policy.set_enabled(&manifest.id, false).await?;
        let info = self.runtime.load(plugin_dir).await?;
        Ok(info)
    }

    async fn enable(&self, plugin_id: &str) -> Result<(), PluginServiceError> {
        let _guard = self.lifecycle.lock().await;
        let plugin = self.loaded(plugin_id).await?;
        let server = if plugin.manifest.requires_server() {
            let id = self.policy.selected_server(&plugin.manifest).await?.ok_or(
                CapabilityDispatchError::InvalidRequest("select and authorize a server first"),
            )?;
            self.validate_server(&id).await?;
            Some(id)
        } else {
            None
        };
        self.policy.set_enabled(plugin_id, true).await?;
        let events = self.events.as_ref().map(|events| events.resubscribe());
        let result = match (server, events) {
            (Some(id), events) => self.runtime.enable_for_server(plugin_id, id, events).await,
            (None, Some(events)) => self.runtime.enable_with_events(plugin_id, events).await,
            (None, None) => self.runtime.enable(plugin_id).await,
        };
        if let Err(error) = result {
            if let Err(rollback_error) = self.policy.set_enabled(plugin_id, false).await {
                tracing::error!(
                    target: "sealantern.application.plugin",
                    plugin_id,
                    error = %rollback_error,
                    "plugin enable rollback could not be persisted"
                );
            }
            tracing::error!(
                target: "sealantern.application.plugin",
                plugin_id,
                error = %error,
                "plugin enable lifecycle failed"
            );
            return Err(PluginServiceError::Runtime(error));
        }
        Ok(())
    }

    async fn disable(&self, plugin_id: &str) -> Result<(), PluginServiceError> {
        let _guard = self.lifecycle.lock().await;
        self.disable_inner(plugin_id).await
    }

    async fn unload(&self, plugin_id: &str) -> Result<(), PluginServiceError> {
        let _guard = self.lifecycle.lock().await;
        self.policy.set_enabled(plugin_id, false).await?;
        self.runtime.unload(plugin_id).await?;
        Ok(())
    }

    async fn plugins(&self) -> Result<Vec<PluginInfo>, PluginServiceError> {
        self.runtime.plugins().await.map_err(Into::into)
    }

    async fn invoke(
        &self,
        mut invocation: CapabilityInvocation,
    ) -> Result<serde_json::Value, PluginServiceError> {
        let sealantern_core::app_plugin::ExecutionPrincipal::Plugin(plugin_id) =
            &invocation.principal
        else {
            return Err(CapabilityDispatchError::InvalidRequest("plugin principal").into());
        };
        let plugin = self.loaded(plugin_id).await?;
        invocation.declared = plugin.manifest.declares_for(
            invocation.capability.as_str(),
            invocation.scope.as_ref(),
            plugin.active_server_id.as_deref(),
        );
        self.runtime.invoke(invocation).await.map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use sealantern_core::app_plugin::{
        CapabilityId, ExecutionPrincipal, ScopeBinding, ScopeKind, TrustSource,
    };

    fn manifest() -> &'static str {
        r#"{
            "apiVersion": 2,
            "id": "example.plugin",
            "name": "Example Plugin",
            "version": "1.0.0",
            "main": "main.lua",
            "capabilities": []
        }"#
    }

    #[tokio::test]
    async fn service_keeps_persisted_enabled_state_in_sync_with_lifecycle() {
        let root = tempfile::tempdir().expect("temporary root should be created");
        let plugin_dir = root.path().join("plugins").join("example.plugin");
        fs::create_dir_all(&plugin_dir).expect("plugin directory should be created");
        fs::write(plugin_dir.join("manifest.json"), manifest())
            .expect("manifest should be written");
        fs::write(
            plugin_dir.join("main.lua"),
            "function on_load() end function on_enable() end function on_disable() end",
        )
        .expect("script should be written");
        let service = CorePluginService::open(
            root.path().join("plugins"),
            root.path().join("data"),
            root.path().join("plugin-state.sqlite"),
        )
        .await
        .expect("service should open");

        service
            .policy()
            .set_enabled("example.plugin", true)
            .await
            .expect("stale enabled state should be writable");
        service.load(&plugin_dir).await.expect("plugin should load");
        assert!(!service.policy().is_enabled("example.plugin").await.unwrap());
        service
            .enable("example.plugin")
            .await
            .expect("plugin should enable");
        assert!(service.policy().is_enabled("example.plugin").await.unwrap());
        service
            .disable("example.plugin")
            .await
            .expect("plugin should disable");
        assert!(!service.policy().is_enabled("example.plugin").await.unwrap());
    }

    #[tokio::test]
    async fn loading_replaced_bundle_revokes_existing_trust() {
        let root = tempfile::tempdir().expect("temporary root should be created");
        let plugin_dir = root.path().join("plugins").join("example.plugin");
        fs::create_dir_all(&plugin_dir).expect("plugin directory should be created");
        fs::write(plugin_dir.join("manifest.json"), manifest())
            .expect("manifest should be written");
        let script = plugin_dir.join("main.lua");
        fs::write(&script, "function on_load() end function on_enable() end")
            .expect("script should be written");
        let service = CorePluginService::open(
            root.path().join("plugins"),
            root.path().join("data"),
            root.path().join("plugin-state.sqlite"),
        )
        .await
        .expect("service should open");

        service.load(&plugin_dir).await.expect("plugin should load");
        service
            .policy()
            .set_trust("example.plugin", TrustSource::LocallyTrusted)
            .await
            .expect("trust should persist");
        service
            .enable("example.plugin")
            .await
            .expect("plugin should enable");
        service
            .unload("example.plugin")
            .await
            .expect("plugin should unload");

        fs::write(&script, "function on_load() end function on_enable() return 1 end")
            .expect("replacement script should be written");
        service
            .load(&plugin_dir)
            .await
            .expect("replacement plugin should load");

        assert_eq!(
            service
                .policy()
                .trust_source("example.plugin")
                .await
                .unwrap(),
            TrustSource::UntrustedLocal
        );
        assert!(!service.policy().is_enabled("example.plugin").await.unwrap());
    }

    #[tokio::test]
    async fn invoke_recomputes_manifest_declaration_at_the_host_boundary() {
        let root = tempfile::tempdir().expect("temporary root should be created");
        let plugin_dir = root.path().join("plugins").join("example.plugin");
        fs::create_dir_all(&plugin_dir).expect("plugin directory should be created");
        fs::write(plugin_dir.join("manifest.json"), manifest())
            .expect("manifest should be written");
        fs::write(
            plugin_dir.join("main.lua"),
            "function on_load() end function on_enable() end function on_disable() end",
        )
        .expect("script should be written");
        let service = CorePluginService::open(
            root.path().join("plugins"),
            root.path().join("data"),
            root.path().join("plugin-state.sqlite"),
        )
        .await
        .expect("service should open");

        service.load(&plugin_dir).await.expect("plugin should load");
        service
            .enable("example.plugin")
            .await
            .expect("plugin should enable");
        let scope = ScopeBinding::new(ScopeKind::AppGlobal, "host").unwrap();
        service
            .policy()
            .grant_persistent("example.plugin", "host.system.facts", Some(&scope))
            .await
            .expect("grant should persist");

        let error = service
            .invoke(CapabilityInvocation {
                principal: ExecutionPrincipal::Plugin("example.plugin".to_string()),
                trust_source: TrustSource::BuiltIn,
                capability: CapabilityId::new("host.system.facts").unwrap(),
                scope: Some(scope),
                declared: true,
                session_id: None,
                payload: serde_json::Value::Null,
                approval_token: None,
                request_id: "service-test-1".to_string(),
            })
            .await
            .expect_err("undeclared capability must be denied");

        assert!(matches!(
            error,
            PluginServiceError::Dispatch(CapabilityDispatchError::Denied(
                sealantern_core::app_plugin::PolicyDenialReason::CapabilityNotDeclared
            ))
        ));
    }
}

#[cfg(test)]
mod event_tests;

#[cfg(test)]
mod ui_tests;
