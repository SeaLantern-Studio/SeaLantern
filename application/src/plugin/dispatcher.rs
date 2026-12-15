use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sealantern_core::app_plugin::{
    CapabilityDispatchError, CapabilityDispatcher, CapabilityInvocation, ExecutionPrincipal,
    PolicyDecision, ScopeKind, capability,
};
use sealantern_feature::market::{
    Fetcher, MarketError, MarketSource, ResourceInfo, SearchResult, Version,
};
use sealantern_infra::net::{
    NetworkOrigin, PluginHttpMethod, PluginNetworkAddressPolicy, PluginNetworkExecutor,
    PluginNetworkLimits, PluginNetworkRequest, PluginNetworkScope,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;

use super::PluginPolicyStore;
use crate::port::{InstanceService, ServerService, SystemService};

const MARKET_PAGE_SIZE_LIMIT: u32 = 100;
const MAX_PLUGIN_NETWORK_IN_FLIGHT: usize = 8;
const MAX_RATE_LIMIT_KEYS: usize = 1_024;
const MAX_SERVER_CONSOLE_COMMAND_BYTES: usize = 4_096;
const RATE_WINDOW: Duration = Duration::from_secs(60);

/// 只读市场能力的宿主端口。
#[async_trait]
pub trait MarketGateway: Send + Sync {
    async fn search(
        &self,
        source: MarketSource,
        query: &str,
        page: u32,
        page_size: u32,
    ) -> Result<SearchResult, MarketError>;
    async fn resource(&self, source: MarketSource, id: &str) -> Result<ResourceInfo, MarketError>;
    async fn versions(&self, source: MarketSource, id: &str) -> Result<Vec<Version>, MarketError>;
}

/// 基于既有市场抓取器的只读网关。
pub struct DefaultMarketGateway {
    modrinth: Arc<dyn Fetcher>,
    spiget: Arc<dyn Fetcher>,
}

impl DefaultMarketGateway {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            modrinth: Arc::new(sealantern_feature::market::ModrinthFetcher::global()),
            spiget: Arc::new(sealantern_feature::market::SpigetFetcher::global()),
        })
    }

    fn fetcher(&self, source: MarketSource) -> &Arc<dyn Fetcher> {
        match source {
            MarketSource::Modrinth => &self.modrinth,
            MarketSource::Spiget => &self.spiget,
        }
    }
}

#[async_trait]
impl MarketGateway for DefaultMarketGateway {
    async fn search(
        &self,
        source: MarketSource,
        query: &str,
        page: u32,
        page_size: u32,
    ) -> Result<SearchResult, MarketError> {
        self.fetcher(source).search(query, page, page_size).await
    }

    async fn resource(&self, source: MarketSource, id: &str) -> Result<ResourceInfo, MarketError> {
        self.fetcher(source).get_resource(id).await
    }

    async fn versions(&self, source: MarketSource, id: &str) -> Result<Vec<Version>, MarketError> {
        self.fetcher(source).get_resource_versions(id).await
    }
}

/// 所有 Lua 宿主能力调用的策略、限流与执行边界。
pub struct CoreCapabilityDispatcher {
    policy: Arc<PluginPolicyStore>,
    market: Arc<dyn MarketGateway>,
    host: Option<Arc<dyn PluginReadHost>>,
    network: PluginNetworkExecutor,
    calls: Mutex<HashMap<(String, String), VecDeque<Instant>>>,
}

impl CoreCapabilityDispatcher {
    pub fn new(policy: Arc<PluginPolicyStore>, market: Arc<dyn MarketGateway>) -> Self {
        Self {
            policy,
            market,
            host: None,
            network: PluginNetworkExecutor::new(
                MAX_PLUGIN_NETWORK_IN_FLIGHT,
                PluginNetworkLimits::default(),
            )
            .expect("default plugin network limits must be valid"),
            calls: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_read_host(mut self, host: Arc<dyn PluginReadHost>) -> Self {
        self.host = Some(host);
        self
    }

    async fn check_rate_limit(
        &self,
        plugin_id: &str,
        capability_id: &str,
    ) -> Result<(), CapabilityDispatchError> {
        let Some(limit) =
            capability(capability_id).and_then(|descriptor| descriptor.max_calls_per_minute)
        else {
            return Ok(());
        };
        let now = Instant::now();
        let mut calls = self.calls.lock().await;
        calls.retain(|_, entries| {
            while entries
                .front()
                .is_some_and(|timestamp| now.duration_since(*timestamp) >= RATE_WINDOW)
            {
                entries.pop_front();
            }
            !entries.is_empty()
        });
        let key = (plugin_id.to_owned(), capability_id.to_owned());
        if !calls.contains_key(&key) && calls.len() >= MAX_RATE_LIMIT_KEYS {
            return Err(CapabilityDispatchError::Unavailable(
                "capability rate limiter is at capacity",
            ));
        }
        let entries = calls.entry(key).or_default();
        if entries.len() >= limit as usize {
            return Err(CapabilityDispatchError::Unavailable("capability rate limit exceeded"));
        }
        entries.push_back(now);
        Ok(())
    }

    async fn dispatch_market(
        &self,
        capability_id: &str,
        scope: Option<&sealantern_core::app_plugin::ScopeBinding>,
        payload: &Value,
    ) -> Result<Value, CapabilityDispatchError> {
        match capability_id {
            "market.search" => {
                let request: MarketSearchRequest = serde_json::from_value(payload.clone())
                    .map_err(|_| {
                        CapabilityDispatchError::InvalidRequest("market search payload")
                    })?;
                let page = request.page.unwrap_or(1);
                let page_size = request.page_size.unwrap_or(20);
                if request.query.trim().is_empty()
                    || page == 0
                    || page_size == 0
                    || page_size > MARKET_PAGE_SIZE_LIMIT
                {
                    return Err(CapabilityDispatchError::InvalidRequest(
                        "market search pagination",
                    ));
                }
                let result = self
                    .market
                    .search(request.source, &request.query, page, page_size)
                    .await
                    .map_err(|error| market_error("search", error))?;
                serde_json::to_value(result)
                    .map_err(|_| CapabilityDispatchError::Failed("market response encoding"))
            }
            "market.resource.read" => {
                let (source, id) = market_scope(scope)?;
                let result = self
                    .market
                    .resource(source, id)
                    .await
                    .map_err(|error| market_error("resource", error))?;
                serde_json::to_value(result)
                    .map_err(|_| CapabilityDispatchError::Failed("market response encoding"))
            }
            "market.versions.read" => {
                let (source, id) = market_scope(scope)?;
                let result = self
                    .market
                    .versions(source, id)
                    .await
                    .map_err(|error| market_error("versions", error))?;
                serde_json::to_value(result)
                    .map_err(|_| CapabilityDispatchError::Failed("market response encoding"))
            }
            _ => Err(CapabilityDispatchError::Unavailable(
                "capability implementation is not available",
            )),
        }
    }

    async fn dispatch_read_host(
        &self,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&sealantern_core::app_plugin::ScopeBinding>,
        payload: &Value,
    ) -> Result<Value, CapabilityDispatchError> {
        let host = self
            .host
            .as_ref()
            .ok_or(CapabilityDispatchError::Unavailable("plugin read host is not configured"))?;
        match capability_id {
            "host.system.facts" => host.system_facts().await,
            "plugin.installed.list" => host.installed_plugins().await,
            "server.instance.list" => {
                let id = server_scope(scope)?;
                let selected = host
                    .instances()
                    .await?
                    .into_iter()
                    .filter(|instance| instance.id == id)
                    .collect::<Vec<_>>();
                Ok(serde_json::json!(selected))
            }
            "server.status.read" => {
                let id = server_scope(scope)?;
                host.server_status(id).await
            }
            "server.lifecycle.start" | "server.lifecycle.stop" | "server.lifecycle.restart" => {
                let id = server_scope(scope)?;
                host.server_lifecycle(capability_id, id).await
            }
            "server.console.send" => {
                let id = server_scope(scope)?;
                let command = payload
                    .get("command")
                    .and_then(Value::as_str)
                    .ok_or(CapabilityDispatchError::InvalidRequest("server console command"))?;
                host.server_console(id, command).await
            }
            "server.config.patch" => {
                Err(CapabilityDispatchError::Unavailable("server config patch is not implemented"))
            }
            "server.file.metadata"
            | "server.file.read"
            | "plugin.bundle.metadata"
            | "plugin.bundle.read" => {
                let path = read_path(payload)?;
                host.scoped_file(plugin_id, capability_id, scope, &path)
                    .await
            }
            "server.metrics.read" | "server.metadata.read" | "server.config.redacted" => Err(
                CapabilityDispatchError::Unavailable("server read capability is not implemented"),
            ),
            _ => Err(CapabilityDispatchError::Unavailable(
                "capability implementation is not available",
            )),
        }
    }

    async fn dispatch_network(
        &self,
        scope: Option<&sealantern_core::app_plugin::ScopeBinding>,
        payload: &Value,
    ) -> Result<Value, CapabilityDispatchError> {
        let scope = scope.ok_or(CapabilityDispatchError::InvalidRequest("network origin scope"))?;
        if scope.kind != ScopeKind::NetworkOrigin {
            return Err(CapabilityDispatchError::InvalidRequest("network origin scope kind"));
        }
        let request: NetworkRequest = serde_json::from_value(payload.clone())
            .map_err(|_| CapabilityDispatchError::InvalidRequest("network request payload"))?;
        if request.method != "GET" {
            return Err(CapabilityDispatchError::InvalidRequest("plugin network method"));
        }
        let origin = NetworkOrigin::parse(&scope.value)
            .map_err(|_| CapabilityDispatchError::InvalidRequest("network origin scope value"))?;
        let scope = PluginNetworkScope::new(origin, PluginNetworkAddressPolicy::PublicOnly)
            .map_err(|_| CapabilityDispatchError::InvalidRequest("network origin scope value"))?;
        let execution = self
            .network
            .execute(PluginNetworkRequest::new(PluginHttpMethod::Get, request.url), scope)
            .await
            .map_err(|error| {
                tracing::warn!(
                    target: "sealantern.application.plugin",
                    error = %error,
                    "plugin allowlisted network request failed"
                );
                CapabilityDispatchError::Failed("plugin network request failed")
            })?;
        let response = execution.response;
        let body = String::from_utf8(response.body.to_vec())
            .map_err(|_| CapabilityDispatchError::Failed("plugin network response is not UTF-8"))?;
        Ok(serde_json::json!({
            "status": response.status,
            "contentType": response.content_type,
            "body": body,
        }))
    }
}

#[async_trait]
impl CapabilityDispatcher for CoreCapabilityDispatcher {
    async fn invoke(
        &self,
        invocation: CapabilityInvocation,
    ) -> Result<Value, CapabilityDispatchError> {
        let ExecutionPrincipal::Plugin(plugin_id) = &invocation.principal else {
            return Err(CapabilityDispatchError::InvalidRequest("plugin principal"));
        };
        self.check_rate_limit(plugin_id, invocation.capability.as_str())
            .await?;
        let decision = self
            .policy
            .evaluate(
                invocation.session_id.as_deref(),
                plugin_id,
                invocation.capability.as_str(),
                invocation.scope.as_ref(),
                invocation.declared,
                invocation.approval_token.is_some(),
            )
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "sealantern.application.plugin",
                    plugin_id,
                    capability_id = invocation.capability.as_str(),
                    error = %error,
                    "plugin capability policy evaluation failed"
                );
                CapabilityDispatchError::Failed("plugin policy evaluation")
            })?;
        if let PolicyDecision::Deny(reason) = decision {
            return Err(CapabilityDispatchError::Denied(reason));
        }
        if let (Some(session_id), Some(token)) =
            (invocation.session_id.as_deref(), invocation.approval_token.as_deref())
        {
            self.policy
                .consume_single_use_token(
                    session_id,
                    token,
                    plugin_id,
                    invocation.capability.as_str(),
                    invocation.scope.as_ref(),
                )
                .await
                .map_err(|_| {
                    CapabilityDispatchError::Denied(
                        sealantern_core::app_plugin::PolicyDenialReason::SingleUseApprovalRequired,
                    )
                })?;
        }
        match invocation.capability.as_str() {
            "server.lifecycle.subscribe" => Ok(Value::Bool(true)),
            capability @ ("plugin.storage.read" | "plugin.storage.write") => {
                self.policy
                    .storage(plugin_id, capability, invocation.payload)
                    .await
            }
            capability @ ("market.search" | "market.resource.read" | "market.versions.read") => {
                self.dispatch_market(capability, invocation.scope.as_ref(), &invocation.payload)
                    .await
            }
            "network.request.public_allowlisted" => {
                self.dispatch_network(invocation.scope.as_ref(), &invocation.payload)
                    .await
            }
            capability => {
                self.dispatch_read_host(
                    plugin_id,
                    capability,
                    invocation.scope.as_ref(),
                    &invocation.payload,
                )
                .await
            }
        }
    }
}

/// 选服和实例列表只需 ID 和显示名，不序列化实例路径、启动配置等信息。
#[derive(Clone, Debug, serde::Serialize)]
pub struct PluginServer {
    pub id: String,
    pub name: String,
}

/// 服务器与宿主只读数据的应用层端口。
#[async_trait]
pub trait PluginReadHost: Send + Sync {
    async fn system_facts(&self) -> Result<Value, CapabilityDispatchError>;
    async fn installed_plugins(&self) -> Result<Value, CapabilityDispatchError>;
    async fn instances(&self) -> Result<Vec<PluginServer>, CapabilityDispatchError>;
    async fn server_status(&self, instance_id: &str) -> Result<Value, CapabilityDispatchError>;
    async fn server_lifecycle(
        &self,
        capability_id: &str,
        instance_id: &str,
    ) -> Result<Value, CapabilityDispatchError>;
    async fn server_console(
        &self,
        instance_id: &str,
        command: &str,
    ) -> Result<Value, CapabilityDispatchError>;
    async fn scoped_file(
        &self,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&sealantern_core::app_plugin::ScopeBinding>,
        relative_path: &Path,
    ) -> Result<Value, CapabilityDispatchError>;
}

/// 基于既有应用服务的只读宿主适配器。
pub struct ApplicationPluginReadHost {
    system: Arc<dyn SystemService>,
    instance: Arc<dyn InstanceService>,
    server: Arc<dyn ServerService>,
    plugin_root: PathBuf,
}

impl ApplicationPluginReadHost {
    pub fn new(
        system: Arc<dyn SystemService>,
        instance: Arc<dyn InstanceService>,
        server: Arc<dyn ServerService>,
        plugin_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            system,
            instance,
            server,
            plugin_root: plugin_root.into(),
        }
    }
}

#[async_trait]
impl PluginReadHost for ApplicationPluginReadHost {
    async fn system_facts(&self) -> Result<Value, CapabilityDispatchError> {
        let snapshot = self
            .system
            .system_snapshot()
            .await
            .map_err(|error| host_error("system facts", error))?;
        serde_json::to_value(snapshot)
            .map_err(|_| CapabilityDispatchError::Failed("host response encoding"))
    }

    async fn installed_plugins(&self) -> Result<Value, CapabilityDispatchError> {
        Err(CapabilityDispatchError::Unavailable(
            "installed plugin inventory is not implemented",
        ))
    }

    async fn instances(&self) -> Result<Vec<PluginServer>, CapabilityDispatchError> {
        let instances = self
            .instance
            .list()
            .await
            .map_err(|error| host_error("instance list", error))?;
        Ok(instances
            .into_iter()
            .map(|instance| PluginServer {
                id: instance.id.as_str().to_owned(),
                name: instance.name,
            })
            .collect())
    }

    async fn server_status(&self, instance_id: &str) -> Result<Value, CapabilityDispatchError> {
        let id = sealantern_core::instance::InstanceId::new(instance_id)
            .map_err(|_| CapabilityDispatchError::InvalidRequest("server instance id"))?;
        let status = self
            .server
            .status(&id)
            .await
            .map_err(|error| host_error("server status", error))?;
        serde_json::to_value(status)
            .map_err(|_| CapabilityDispatchError::Failed("host response encoding"))
    }

    async fn scoped_file(
        &self,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&sealantern_core::app_plugin::ScopeBinding>,
        relative_path: &Path,
    ) -> Result<Value, CapabilityDispatchError> {
        let scope = scope.ok_or(CapabilityDispatchError::InvalidRequest("file scope"))?;
        let root = match scope.kind {
            ScopeKind::ServerInstance => {
                let id = sealantern_core::instance::InstanceId::new(&scope.value)
                    .map_err(|_| CapabilityDispatchError::InvalidRequest("server instance id"))?;
                self.instance
                    .find(&id)
                    .await
                    .map_err(|error| host_error("instance lookup", error))?
                    .ok_or(CapabilityDispatchError::Unavailable("server instance not found"))?
                    .directory
            }
            ScopeKind::PluginBundle => plugin_bundle_root(&self.plugin_root, plugin_id, scope)?,
            _ => return Err(CapabilityDispatchError::InvalidRequest("file scope kind")),
        };
        read_scoped_file(capability_id, root, relative_path).await
    }

    async fn server_lifecycle(
        &self,
        capability_id: &str,
        instance_id: &str,
    ) -> Result<Value, CapabilityDispatchError> {
        let id = sealantern_core::instance::InstanceId::new(instance_id)
            .map_err(|_| CapabilityDispatchError::InvalidRequest("server instance id"))?;
        match capability_id {
            "server.lifecycle.start" => self.server.start(&id).await,
            "server.lifecycle.stop" => self.server.stop(&id).await,
            "server.lifecycle.restart" => self.server.restart(&id).await,
            _ => {
                return Err(CapabilityDispatchError::InvalidRequest("server lifecycle capability"));
            }
        }
        .map(|_| Value::Null)
        .map_err(|error| host_error("server lifecycle", error))
    }

    async fn server_console(
        &self,
        instance_id: &str,
        command: &str,
    ) -> Result<Value, CapabilityDispatchError> {
        if command.trim().is_empty() || command.len() > MAX_SERVER_CONSOLE_COMMAND_BYTES {
            return Err(CapabilityDispatchError::InvalidRequest("server console command"));
        }
        let id = sealantern_core::instance::InstanceId::new(instance_id)
            .map_err(|_| CapabilityDispatchError::InvalidRequest("server instance id"))?;
        self.server
            .send_command(&id, command)
            .await
            .map(|_| Value::Null)
            .map_err(|error| host_error("server console", error))
    }
}

fn plugin_bundle_root(
    plugin_root: &Path,
    plugin_id: &str,
    scope: &sealantern_core::app_plugin::ScopeBinding,
) -> Result<PathBuf, CapabilityDispatchError> {
    if scope.value != plugin_id {
        return Err(CapabilityDispatchError::InvalidRequest("plugin bundle scope"));
    }
    Ok(plugin_root.join(plugin_id))
}

async fn read_scoped_file(
    capability_id: &str,
    root: PathBuf,
    relative_path: &Path,
) -> Result<Value, CapabilityDispatchError> {
    let root = tokio::fs::canonicalize(&root)
        .await
        .map_err(|_| CapabilityDispatchError::Unavailable("file scope root unavailable"))?;
    let path = root.join(relative_path);
    let resolved = tokio::fs::canonicalize(&path)
        .await
        .map_err(|_| CapabilityDispatchError::Unavailable("scoped file unavailable"))?;
    if !resolved.starts_with(&root) {
        return Err(CapabilityDispatchError::InvalidRequest("scoped file escapes root"));
    }
    let metadata = tokio::fs::metadata(&resolved)
        .await
        .map_err(|_| CapabilityDispatchError::Unavailable("scoped file metadata unavailable"))?;
    if capability_id.ends_with("metadata") {
        return Ok(serde_json::json!({
            "path": relative_path,
            "isFile": metadata.is_file(),
            "isDirectory": metadata.is_dir(),
            "length": metadata.len(),
        }));
    }
    if !metadata.is_file() || metadata.len() > 1024 * 1024 {
        return Err(CapabilityDispatchError::Unavailable("scoped file exceeds read limit"));
    }
    let content = tokio::fs::read_to_string(&resolved)
        .await
        .map_err(|_| CapabilityDispatchError::Failed("scoped file read failed"))?;
    Ok(serde_json::json!({ "path": relative_path, "content": content }))
}

fn read_path(payload: &Value) -> Result<PathBuf, CapabilityDispatchError> {
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .ok_or(CapabilityDispatchError::InvalidRequest("scoped file path"))?;
    let path = Path::new(path);
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(CapabilityDispatchError::InvalidRequest("scoped file path"));
    }
    Ok(path.to_owned())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MarketSearchRequest {
    source: MarketSource,
    query: String,
    page: Option<u32>,
    page_size: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NetworkRequest {
    method: String,
    url: String,
}

fn market_scope(
    scope: Option<&sealantern_core::app_plugin::ScopeBinding>,
) -> Result<(MarketSource, &str), CapabilityDispatchError> {
    let scope = scope.ok_or(CapabilityDispatchError::InvalidRequest("market scope"))?;
    if scope.kind != ScopeKind::MarketArtifact {
        return Err(CapabilityDispatchError::InvalidRequest("market scope kind"));
    }
    let (source, id) = scope
        .value
        .split_once(':')
        .ok_or(CapabilityDispatchError::InvalidRequest("market scope value"))?;
    let source = match source {
        "modrinth" => MarketSource::Modrinth,
        "spiget" => MarketSource::Spiget,
        _ => return Err(CapabilityDispatchError::InvalidRequest("market source")),
    };
    (!id.is_empty())
        .then_some((source, id))
        .ok_or(CapabilityDispatchError::InvalidRequest("market resource id"))
}

fn server_scope(
    scope: Option<&sealantern_core::app_plugin::ScopeBinding>,
) -> Result<&str, CapabilityDispatchError> {
    let scope = scope.ok_or(CapabilityDispatchError::InvalidRequest("server scope"))?;
    (scope.kind == ScopeKind::ServerInstance)
        .then_some(scope.value.as_str())
        .ok_or(CapabilityDispatchError::InvalidRequest("server scope kind"))
}

fn market_error(operation: &'static str, error: MarketError) -> CapabilityDispatchError {
    tracing::warn!(
        target: "sealantern.application.plugin",
        operation,
        error = %error,
        "plugin market capability failed"
    );
    match error {
        MarketError::NotFound { .. } => {
            CapabilityDispatchError::Unavailable("market resource not found")
        }
        _ => CapabilityDispatchError::Failed("market request failed"),
    }
}

fn host_error(operation: &'static str, error: impl std::fmt::Display) -> CapabilityDispatchError {
    tracing::warn!(
        target: "sealantern.application.plugin",
        operation,
        error = %error,
        "plugin host read capability failed"
    );
    CapabilityDispatchError::Failed("host read request failed")
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::plugin::SessionGrant;
    use sealantern_core::app_plugin::{CapabilityId, ScopeBinding, TrustSource};

    struct FakeMarket {
        searches: AtomicUsize,
    }

    pub(crate) struct FakeReadHost;

    #[async_trait]
    impl PluginReadHost for FakeReadHost {
        async fn system_facts(&self) -> Result<Value, CapabilityDispatchError> {
            Ok(serde_json::json!({"os": "test"}))
        }

        async fn installed_plugins(&self) -> Result<Value, CapabilityDispatchError> {
            Ok(Value::Array(vec![]))
        }

        async fn instances(&self) -> Result<Vec<PluginServer>, CapabilityDispatchError> {
            Ok(vec![
                PluginServer { id: "a".into(), name: "Alpha".into() },
                PluginServer { id: "b".into(), name: "Beta".into() },
            ])
        }

        async fn server_status(&self, instance_id: &str) -> Result<Value, CapabilityDispatchError> {
            Ok(serde_json::json!({"instanceId": instance_id, "state": "stopped"}))
        }

        async fn server_lifecycle(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Value, CapabilityDispatchError> {
            Ok(Value::Null)
        }

        async fn server_console(&self, _: &str, _: &str) -> Result<Value, CapabilityDispatchError> {
            Err(CapabilityDispatchError::Unavailable("not used"))
        }

        async fn scoped_file(
            &self,
            _: &str,
            _: &str,
            _: Option<&sealantern_core::app_plugin::ScopeBinding>,
            _: &Path,
        ) -> Result<Value, CapabilityDispatchError> {
            Err(CapabilityDispatchError::Unavailable("not used"))
        }
    }

    #[async_trait]
    impl MarketGateway for FakeMarket {
        async fn search(
            &self,
            _source: MarketSource,
            _query: &str,
            page: u32,
            page_size: u32,
        ) -> Result<SearchResult, MarketError> {
            self.searches.fetch_add(1, Ordering::Relaxed);
            Ok(SearchResult {
                resources: vec![],
                total: 0,
                offset: u64::from(page - 1) * u64::from(page_size),
                limit: u64::from(page_size),
            })
        }

        async fn resource(&self, _: MarketSource, _: &str) -> Result<ResourceInfo, MarketError> {
            Err(MarketError::NotFound { resource: "test".to_string() })
        }

        async fn versions(&self, _: MarketSource, _: &str) -> Result<Vec<Version>, MarketError> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn market_search_requires_enabled_plugin_and_declared_capability() {
        let root = tempfile::tempdir().unwrap();
        let policy = Arc::new(
            PluginPolicyStore::open(root.path().join("state.sqlite"))
                .await
                .unwrap(),
        );
        policy.set_enabled("example.plugin", true).await.unwrap();
        let market = Arc::new(FakeMarket { searches: AtomicUsize::new(0) });
        let dispatcher = CoreCapabilityDispatcher::new(policy, market.clone());
        let invocation = CapabilityInvocation {
            principal: ExecutionPrincipal::Plugin("example.plugin".to_string()),
            trust_source: TrustSource::UntrustedLocal,
            capability: CapabilityId::new("market.search").unwrap(),
            scope: None,
            declared: true,
            session_id: None,
            payload: serde_json::json!({"source":"Modrinth", "query":"paper", "page":1, "pageSize":20}),
            approval_token: None,
            request_id: "request-1".to_string(),
        };
        assert!(dispatcher.invoke(invocation).await.is_ok());
        assert_eq!(market.searches.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn rate_limiter_prunes_expired_plugin_keys() {
        let root = tempfile::tempdir().unwrap();
        let dispatcher = CoreCapabilityDispatcher::new(
            Arc::new(
                PluginPolicyStore::open(root.path().join("state.sqlite"))
                    .await
                    .unwrap(),
            ),
            Arc::new(FakeMarket { searches: AtomicUsize::new(0) }),
        );
        let expired = ("old.plugin".to_owned(), "market.search".to_owned());
        dispatcher
            .calls
            .lock()
            .await
            .insert(expired.clone(), VecDeque::from([Instant::now() - RATE_WINDOW]));

        dispatcher
            .check_rate_limit("example.plugin", "market.search")
            .await
            .unwrap();

        let calls = dispatcher.calls.lock().await;
        assert!(!calls.contains_key(&expired));
        assert!(calls.contains_key(&("example.plugin".to_owned(), "market.search".to_owned())));
    }

    #[tokio::test]
    async fn market_resource_requires_matching_artifact_scope() {
        let root = tempfile::tempdir().unwrap();
        let policy = Arc::new(
            PluginPolicyStore::open(root.path().join("state.sqlite"))
                .await
                .unwrap(),
        );
        policy.set_enabled("example.plugin", true).await.unwrap();
        let dispatcher = CoreCapabilityDispatcher::new(
            policy,
            Arc::new(FakeMarket { searches: AtomicUsize::new(0) }),
        );
        let invocation = CapabilityInvocation {
            principal: ExecutionPrincipal::Plugin("example.plugin".to_string()),
            trust_source: TrustSource::UntrustedLocal,
            capability: CapabilityId::new("market.resource.read").unwrap(),
            scope: Some(ScopeBinding::new(ScopeKind::MarketArtifact, "modrinth:paper").unwrap()),
            declared: false,
            session_id: None,
            payload: Value::Null,
            approval_token: None,
            request_id: "request-2".to_string(),
        };
        assert!(matches!(
            dispatcher.invoke(invocation).await,
            Err(CapabilityDispatchError::Denied(
                sealantern_core::app_plugin::PolicyDenialReason::CapabilityNotDeclared
            ))
        ));
    }

    #[tokio::test]
    async fn server_status_uses_scoped_persistent_grant_and_read_host() {
        let root = tempfile::tempdir().unwrap();
        let policy = Arc::new(
            PluginPolicyStore::open(root.path().join("state.sqlite"))
                .await
                .unwrap(),
        );
        let scope = ScopeBinding::new(ScopeKind::ServerInstance, "server-a").unwrap();
        policy.set_enabled("example.plugin", true).await.unwrap();
        policy
            .set_trust("example.plugin", TrustSource::LocallyTrusted)
            .await
            .unwrap();
        policy
            .grant_persistent("example.plugin", "server.status.read", Some(&scope))
            .await
            .unwrap();
        let dispatcher = CoreCapabilityDispatcher::new(
            policy,
            Arc::new(FakeMarket { searches: AtomicUsize::new(0) }),
        )
        .with_read_host(Arc::new(FakeReadHost));
        let invocation = CapabilityInvocation {
            principal: ExecutionPrincipal::Plugin("example.plugin".to_string()),
            trust_source: TrustSource::UntrustedLocal,
            capability: CapabilityId::new("server.status.read").unwrap(),
            scope: Some(scope),
            declared: true,
            session_id: None,
            payload: Value::Null,
            approval_token: None,
            request_id: "request-3".to_string(),
        };

        assert_eq!(dispatcher.invoke(invocation).await.unwrap()["instanceId"], "server-a");
    }

    #[tokio::test]
    async fn private_storage_requires_own_scope_declaration_trust_and_current_grant() {
        use sealantern_core::app_plugin::PolicyDenialReason as Denial;

        let root = tempfile::tempdir().unwrap();
        let policy = Arc::new(
            PluginPolicyStore::open(root.path().join("state.sqlite"))
                .await
                .unwrap(),
        );
        let dispatcher = CoreCapabilityDispatcher::new(
            policy.clone(),
            Arc::new(FakeMarket { searches: AtomicUsize::new(0) }),
        );
        let id = "example.plugin";
        let write = "plugin.storage.write";
        let scope = ScopeBinding::new(ScopeKind::PluginData, id).unwrap();
        let mut request = CapabilityInvocation {
            principal: ExecutionPrincipal::Plugin(id.into()),
            trust_source: TrustSource::BuiltIn,
            capability: CapabilityId::new(write).unwrap(),
            scope: Some(scope.clone()),
            declared: true,
            session_id: None,
            payload: serde_json::json!({"op":"set","key":"test","value":42}),
            approval_token: None,
            request_id: "storage".into(),
        };
        let denied = |reason| Err(CapabilityDispatchError::Denied(reason));
        assert_eq!(dispatcher.invoke(request.clone()).await, denied(Denial::PluginNotEnabled));
        policy.set_enabled(id, true).await.unwrap();
        assert_eq!(dispatcher.invoke(request.clone()).await, denied(Denial::ExplicitTrustRequired));
        policy
            .set_trust(id, TrustSource::LocallyTrusted)
            .await
            .unwrap();
        assert_eq!(
            dispatcher.invoke(request.clone()).await,
            denied(Denial::PersistentGrantRequired)
        );
        policy
            .grant_persistent(id, write, Some(&scope))
            .await
            .unwrap();
        request.declared = false;
        assert_eq!(dispatcher.invoke(request.clone()).await, denied(Denial::CapabilityNotDeclared));
        request.declared = true;
        assert_eq!(dispatcher.invoke(request.clone()).await, Ok(Value::Bool(true)));
        policy
            .revoke_persistent(id, write, Some(&scope))
            .await
            .unwrap();
        assert_eq!(
            dispatcher.invoke(request.clone()).await,
            denied(Denial::PersistentGrantRequired)
        );

        let read = "plugin.storage.read";
        request.capability = CapabilityId::new(read).unwrap();
        request.payload = serde_json::json!({"op":"get","key":"test"});
        policy
            .grant_persistent(id, read, Some(&scope))
            .await
            .unwrap();
        assert_eq!(dispatcher.invoke(request.clone()).await, Ok(Value::from(42)));
        request.scope = Some(ScopeBinding::new(ScopeKind::PluginData, "another.plugin").unwrap());
        policy
            .grant_persistent(id, read, request.scope.as_ref())
            .await
            .unwrap();
        assert_eq!(dispatcher.invoke(request).await, denied(Denial::ScopeNotAllowed));
        assert_eq!(policy.audit_entries(1).await.unwrap()[0].outcome, "deny");
    }

    #[tokio::test]
    async fn lifecycle_subscription_checks_grant_without_calling_the_read_host() {
        let root = tempfile::tempdir().unwrap();
        let policy = Arc::new(
            PluginPolicyStore::open(root.path().join("state.sqlite"))
                .await
                .unwrap(),
        );
        let dispatcher = CoreCapabilityDispatcher::new(
            policy.clone(),
            Arc::new(FakeMarket { searches: AtomicUsize::new(0) }),
        );
        let id = "example.plugin";
        let capability = "server.lifecycle.subscribe";
        let scope = ScopeBinding::new(ScopeKind::ServerInstance, "example").unwrap();
        let request = CapabilityInvocation {
            principal: ExecutionPrincipal::Plugin(id.into()),
            trust_source: TrustSource::UntrustedLocal,
            capability: CapabilityId::new(capability).unwrap(),
            scope: Some(scope.clone()),
            declared: true,
            session_id: None,
            payload: Value::Null,
            approval_token: None,
            request_id: "subscribe".into(),
        };
        policy.set_enabled(id, true).await.unwrap();
        policy
            .grant_persistent(id, capability, Some(&scope))
            .await
            .unwrap();
        assert_eq!(dispatcher.invoke(request.clone()).await, Ok(Value::Bool(true)));
        policy
            .revoke_persistent(id, capability, Some(&scope))
            .await
            .unwrap();
        assert!(matches!(
            dispatcher.invoke(request).await,
            Err(CapabilityDispatchError::Denied(_))
        ));
    }

    #[tokio::test]
    async fn scoped_file_read_is_bounded_and_rejects_parent_paths() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::write(root.path().join("config.txt"), "safe content")
            .await
            .unwrap();
        let result =
            read_scoped_file("plugin.bundle.read", root.path().to_owned(), Path::new("config.txt"))
                .await
                .unwrap();
        assert_eq!(result["content"], "safe content");
        assert!(matches!(
            read_path(&serde_json::json!({"path":"../config.txt"})),
            Err(CapabilityDispatchError::InvalidRequest("scoped file path"))
        ));

        tokio::fs::write(root.path().join("large.txt"), vec![b'x'; 1024 * 1024 + 1])
            .await
            .unwrap();
        assert!(matches!(
            read_scoped_file("plugin.bundle.read", root.path().to_owned(), Path::new("large.txt"))
                .await,
            Err(CapabilityDispatchError::Unavailable("scoped file exceeds read limit"))
        ));
    }

    #[test]
    fn plugin_bundle_scope_is_bound_to_the_calling_plugin() {
        let root = Path::new("plugins");
        let own = ScopeBinding::new(ScopeKind::PluginBundle, "example.plugin").unwrap();
        let other = ScopeBinding::new(ScopeKind::PluginBundle, "other.plugin").unwrap();

        assert_eq!(
            plugin_bundle_root(root, "example.plugin", &own).unwrap(),
            root.join("example.plugin")
        );
        assert!(matches!(
            plugin_bundle_root(root, "example.plugin", &other),
            Err(CapabilityDispatchError::InvalidRequest("plugin bundle scope"))
        ));
    }

    #[tokio::test]
    async fn server_operation_consumes_single_use_approval_token_once() {
        let root = tempfile::tempdir().unwrap();
        let policy = Arc::new(
            PluginPolicyStore::open(root.path().join("state.sqlite"))
                .await
                .unwrap(),
        );
        let scope = ScopeBinding::new(ScopeKind::ServerInstance, "server-a").unwrap();
        policy.set_enabled("example.plugin", true).await.unwrap();
        policy
            .set_trust("example.plugin", TrustSource::LocallyTrusted)
            .await
            .unwrap();
        policy
            .grant_session(SessionGrant {
                session_id: "session-1".to_string(),
                plugin_id: "example.plugin".to_string(),
                capability_id: "server.lifecycle.restart".to_string(),
                scope: Some(scope.clone()),
            })
            .await
            .unwrap();
        let token = policy
            .issue_single_use_token(
                "session-1",
                "example.plugin",
                "server.lifecycle.restart",
                Some(scope.clone()),
            )
            .await
            .unwrap();
        let dispatcher = CoreCapabilityDispatcher::new(
            policy.clone(),
            Arc::new(FakeMarket { searches: AtomicUsize::new(0) }),
        )
        .with_read_host(Arc::new(FakeReadHost));
        let invocation = CapabilityInvocation {
            principal: ExecutionPrincipal::Plugin("example.plugin".to_string()),
            trust_source: TrustSource::LocallyTrusted,
            capability: CapabilityId::new("server.lifecycle.restart").unwrap(),
            scope: Some(scope.clone()),
            declared: true,
            session_id: Some("session-1".to_string()),
            payload: Value::Null,
            approval_token: Some(token.clone()),
            request_id: "request-m2".to_string(),
        };
        dispatcher.invoke(invocation.clone()).await.unwrap();
        assert!(matches!(
            dispatcher.invoke(invocation).await,
            Err(CapabilityDispatchError::Denied(
                sealantern_core::app_plugin::PolicyDenialReason::SingleUseApprovalRequired
            ))
        ));
    }
}
