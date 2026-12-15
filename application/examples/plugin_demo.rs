//! 从仓库根目录运行 `cargo run -p sealantern-application --example plugin_demo`。
//! Lua 引擎、调度和 SQLite 授权均使用真实实现，服务器和市场只返回本地样本。

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sealantern_application::plugin::{
    CoreCapabilityDispatcher, MarketGateway, PluginPolicyStore, PluginReadHost,
};
use sealantern_contract::server::{ServerSnapshot, ServerState};
use sealantern_core::app_plugin::{
    CapabilityDispatchError, CapabilityId, CapabilityInvocation, ExecutionPrincipal,
    PolicyDenialReason, ScopeBinding, ScopeKind, TrustSource,
};
use sealantern_feature::app_plugin::{
    AsyncPluginManager, PluginLoader, PluginManagerConfig, ServerLifecycleEvent,
};
use sealantern_feature::market::{
    MarketError, MarketResource, MarketSource, ResourceInfo, SearchResult, Version,
};
use sealantern_feature::observability::APP_PLUGIN_TARGET;
use serde_json::{Value, json};
use tracing_subscriber::prelude::*;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::registry().with(PluginLogs).init();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/plugins");
    let temp = tempfile::tempdir()?;
    let policy = Arc::new(PluginPolicyStore::open(temp.path().join("policy.sqlite")).await?);
    let host = Arc::new(FakeReadHost::default());
    let market = Arc::new(FakeMarket::default());
    let dispatcher =
        CoreCapabilityDispatcher::new(policy.clone(), market.clone()).with_read_host(host.clone());
    let runtime = AsyncPluginManager::new(
        PluginManagerConfig::new(examples.clone(), temp.path().join("data"))
            .with_dispatcher(Arc::new(dispatcher)),
    );

    for name in ["hello-world", "server-status", "market-search"] {
        let dir = examples.join(name);
        let id = format!("example.{name}");
        println!("\n加载 {id}");
        assert_eq!(PluginLoader::load_manifest(&dir)?.id, id);
        policy
            .reconcile_bundle(&id, &PluginLoader::bundle_fingerprint(&dir)?)
            .await?;
        runtime.load(&dir).await?;
        policy.set_enabled(&id, true).await?;

        if name == "server-status" {
            let scope = ScopeBinding::new(ScopeKind::ServerInstance, "survival")?;
            println!("  未授权，预期读取被拒绝");
            runtime.enable(&id).await?;
            let audit = policy.audit_entries(1).await?;
            assert_eq!(audit[0].plugin_id, id);
            assert_eq!(audit[0].capability_id, "server.status.read");
            assert_eq!(audit[0].scope.as_ref(), Some(&scope));
            assert_eq!(audit[0].outcome, "deny");
            assert_eq!(audit[0].detail, PolicyDenialReason::PersistentGrantRequired.as_str());
            assert_eq!(host.reads.load(Ordering::Relaxed), 0);
            policy.set_enabled(&id, false).await?;
            runtime.disable(&id).await?;

            println!("  仅授权读取 survival，重新启用");
            policy
                .grant_persistent(&id, "server.status.read", Some(&scope))
                .await?;
            policy.set_enabled(&id, true).await?;
        }
        runtime.enable(&id).await?;
        if name == "server-status" {
            assert_eq!(policy.audit_entries(1).await?[0].outcome, "allow");
            assert_eq!(host.reads.load(Ordering::Relaxed), 1);
        }
        policy.set_enabled(&id, false).await?;
        runtime.disable(&id).await?;
        runtime.unload(&id).await?;
    }
    assert_eq!(market.searches.load(Ordering::Relaxed), 1);
    demo_history(&examples.join("server-history"), &runtime, &policy).await?;
    println!("\n四个插件均已卸载，离线验证通过。");
    Ok(())
}

async fn demo_history(
    dir: &Path,
    runtime: &AsyncPluginManager,
    policy: &PluginPolicyStore,
) -> Result<(), Box<dyn Error>> {
    let id = "example.server-history";
    let manifest = PluginLoader::load_manifest(dir)?;
    assert_eq!(manifest.id, id);
    let data = ScopeBinding::new(ScopeKind::PluginData, id)?;
    let server = ScopeBinding::new(ScopeKind::ServerInstance, "survival")?;
    let read = CapabilityId::new("plugin.storage.read")?;
    println!("\n加载 {id}");
    policy
        .reconcile_bundle(id, &PluginLoader::bundle_fingerprint(dir)?)
        .await?;
    policy.set_trust(id, TrustSource::LocallyTrusted).await?;
    policy
        .grant_persistent(id, "server.lifecycle.subscribe", Some(&server))
        .await?;
    for capability in [read.as_str(), "plugin.storage.write"] {
        policy.grant_persistent(id, capability, Some(&data)).await?;
    }

    let (tx, _) = tokio::sync::broadcast::channel(16);
    for (transitions, count, last) in
        [(&[true, false][..], 2, "server.stopped"), (&[true][..], 3, "server.started")]
    {
        if count == 3 {
            println!("  重新加载，验证新的 Lua 实例能从私有存储恢复计数");
        }
        runtime.load(dir).await?;
        policy.set_enabled(id, true).await?;
        runtime.enable_with_events(id, tx.subscribe()).await?;
        for &running in transitions {
            tx.send(ServerLifecycleEvent {
                instance_id: server.value.clone(),
                running,
            })?;
        }

        // 回调异步执行。通过同一授权入口确认写入完成后再卸载。
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let history = runtime
                    .invoke(CapabilityInvocation {
                        principal: ExecutionPrincipal::Plugin(id.into()),
                        trust_source: TrustSource::LocallyTrusted,
                        capability: read.clone(),
                        scope: Some(data.clone()),
                        declared: manifest.declares(read.as_str(), Some(&data)),
                        session_id: None,
                        payload: json!({"op":"get","key":"history"}),
                        approval_token: None,
                        request_id: uuid::Uuid::new_v4().to_string(),
                    })
                    .await?;
                if history["count"] == count {
                    assert_eq!(history["last"], last);
                    return Ok::<_, CapabilityDispatchError>(());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await??;
        policy.set_enabled(id, false).await?;
        runtime.disable(id).await?;
        runtime.unload(id).await?;
    }
    Ok(())
}

#[test]
fn plugin_demo() -> Result<(), Box<dyn Error>> {
    main()
}

// 只显示 sl.log 写入的字符串，省略运行时事件的结构化元数据。
struct PluginLogs;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for PluginLogs {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == APP_PLUGIN_TARGET {
            event.record(&mut LogMessage(*event.metadata().level()));
        }
    }
}

struct LogMessage(tracing::Level);

impl tracing::field::Visit for LogMessage {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            println!("  [{}] {value}", self.0);
        }
    }

    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

#[derive(Default)]
struct FakeReadHost {
    reads: AtomicUsize,
}

type HostResult = Result<Value, CapabilityDispatchError>;
const OFFLINE: CapabilityDispatchError = CapabilityDispatchError::Unavailable("offline demo");

#[async_trait]
impl PluginReadHost for FakeReadHost {
    async fn server_status(&self, instance_id: &str) -> HostResult {
        assert_eq!(instance_id, "survival");
        self.reads.fetch_add(1, Ordering::Relaxed);
        println!("  模拟服务器 {instance_id} 正在运行");
        Ok(serde_json::json!(ServerSnapshot {
            instance_id: instance_id.to_owned(),
            state: ServerState::Running,
            pid: Some(1234),
            uptime_secs: Some(300),
            error_message: None,
        }))
    }

    async fn system_facts(&self) -> HostResult {
        Err(OFFLINE)
    }

    async fn installed_plugins(&self) -> HostResult {
        Err(OFFLINE)
    }

    async fn instances(&self) -> HostResult {
        Err(OFFLINE)
    }

    async fn server_lifecycle(&self, _: &str, _: &str) -> HostResult {
        Err(OFFLINE)
    }

    async fn server_console(&self, _: &str, _: &str) -> HostResult {
        Err(OFFLINE)
    }

    async fn scoped_file(
        &self,
        _: &str,
        _: &str,
        _: Option<&ScopeBinding>,
        _: &Path,
    ) -> HostResult {
        Err(OFFLINE)
    }
}

#[derive(Default)]
struct FakeMarket {
    searches: AtomicUsize,
}

#[async_trait]
impl MarketGateway for FakeMarket {
    async fn search(
        &self,
        source: MarketSource,
        query: &str,
        page: u32,
        page_size: u32,
    ) -> Result<SearchResult, MarketError> {
        assert_eq!((source, query, page, page_size), (MarketSource::Modrinth, "paper", 1, 3));
        self.searches.fetch_add(1, Ordering::Relaxed);
        println!("  模拟 {source:?} 搜索 {query}，返回 1 条结果");
        Ok(SearchResult {
            resources: vec![MarketResource {
                id: "demo".into(),
                name: "Paper Demo".into(),
                description: "本地示例".into(),
                download_count: 42,
                version_count: 1,
                source,
            }],
            total: 1,
            offset: 0,
            limit: u64::from(page_size),
        })
    }

    async fn resource(&self, _: MarketSource, _: &str) -> Result<ResourceInfo, MarketError> {
        Err(MarketError::Config("offline demo".into()))
    }

    async fn versions(&self, _: MarketSource, _: &str) -> Result<Vec<Version>, MarketError> {
        Err(MarketError::Config("offline demo".into()))
    }
}
