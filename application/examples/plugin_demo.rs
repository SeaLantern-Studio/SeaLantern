//! 从仓库根目录运行 `cargo run -p sealantern-application --example plugin_demo`。
//! Lua 引擎、调度和 SQLite 授权均使用真实实现，服务器和市场只返回本地样本。

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sealantern_application::plugin::{
    CoreCapabilityDispatcher, CorePluginService, MarketGateway, PluginPolicyStore, PluginReadHost,
    PluginServer, PluginService,
};
use sealantern_contract::server::{ServerSnapshot, ServerState};
use sealantern_core::app_plugin::{
    CapabilityDispatchError, CapabilityId, CapabilityInvocation, ExecutionPrincipal,
    PolicyDenialReason, ScopeBinding, ScopeKind, TrustSource,
};
use sealantern_feature::app_plugin::{
    AsyncPluginManager, PluginLoader, PluginManagerConfig, ServerLifecycleEvent, UiAction,
    UiSnapshot,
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
            runtime.enable_for_server(&id, "survival", None).await?;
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
            runtime.enable_for_server(&id, "survival", None).await?;
            assert_eq!(policy.audit_entries(1).await?[0].outcome, "allow");
            assert_eq!(host.reads.load(Ordering::Relaxed), 1);
            let status = runtime.ui_panels().await?.remove(0);
            assert_eq!(status.panel.server_id.as_deref(), Some("survival"));
            assert_eq!(status.state["state"], "运行中");
            runtime.ui_action(action(&status, "refresh", None)).await?;
            assert_eq!(host.reads.load(Ordering::Relaxed), 2);
        } else {
            runtime.enable(&id).await?;
        }
        policy.set_enabled(&id, false).await?;
        runtime.disable(&id).await?;
        runtime.unload(&id).await?;
    }
    assert_eq!(market.searches.load(Ordering::Relaxed), 1);
    demo_history(&examples, temp.path(), host).await?;
    println!("\n四个插件均已卸载，离线验证通过。");
    Ok(())
}

async fn demo_history(
    examples: &Path,
    temp: &Path,
    host: Arc<FakeReadHost>,
) -> Result<(), Box<dyn Error>> {
    let id = "example.server-history";
    let dir = examples.join("server-history");
    let data = ScopeBinding::new(ScopeKind::PluginData, id)?;
    let read = CapabilityId::new("plugin.storage.read")?;
    println!("\n加载 {id}");
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    let service = CorePluginService::open_with_read_host(
        examples,
        temp.join("history-data"),
        temp.join("history.sqlite"),
        Some(host),
    )
    .await?
    .with_server_events(rx);
    service.load(&dir).await?;
    assert!(service.enable(id).await.is_err());
    service
        .policy()
        .set_trust(id, TrustSource::LocallyTrusted)
        .await?;
    for capability in [read.as_str(), "plugin.storage.write"] {
        service
            .set_persistent_grant(id, capability, Some(&data), true)
            .await?;
    }
    for (server_id, transitions, count, last, label) in [
        ("survival", &[true, false][..], 2, "server.stopped", "已停止"),
        ("creative", &[true][..], 1, "server.started", "已启动"),
        ("survival", &[true][..], 3, "server.started", "已启动"),
    ] {
        println!("  选择实例 {server_id} 并启用插件");
        service.bind_server(id, Some(server_id)).await?;
        assert!(service.ui_panels().await?.is_empty());
        let permissions = service.ui_permissions(id).await?;
        let servers: Vec<_> = permissions
            .grants
            .iter()
            .filter_map(|grant| grant.scope.as_ref())
            .filter(|scope| scope.kind == ScopeKind::ServerInstance)
            .map(|scope| scope.value.as_str())
            .collect();
        assert_eq!(servers, [server_id]);
        service.enable(id).await?;
        let panels = service.ui_panels().await?;
        assert_eq!(panels.len(), 3);
        for snapshot in &panels {
            assert_eq!(snapshot.panel.server_id.as_deref(), Some(server_id));
            assert_eq!(snapshot.state["instance"], server_id);
        }
        let overview = panel(&panels, "overview");
        let settings = panel(&panels, "preferences");
        if count == transitions.len() {
            assert_eq!(overview.state["count"], 0);
            assert_eq!(overview.state["last"], "暂无记录");
            assert_eq!(settings.state["paused"], false);
        } else {
            assert_eq!(overview.state["count"], 2);
            assert_eq!(overview.state["last"], "已停止");
            assert_eq!(settings.state["paused"], true);
            assert_eq!(panel(&panels, "activity").state["summary"], "已停止");
            println!("  暂停设置已恢复，继续记录启停事件");
            service
                .ui_action(action(settings, "set_paused", Some(false)))
                .await?;
        }
        // 另一台服务器的事件不能影响当前面板。
        let other = if server_id == "survival" {
            "creative"
        } else {
            "survival"
        };
        tx.send(ServerLifecycleEvent {
            instance_id: other.into(),
            running: false,
        })?;
        for &running in transitions {
            tx.send(ServerLifecycleEvent { instance_id: server_id.into(), running })?;
        }

        // 回调先保存记录，再发布面板状态，需等待两者都完成。
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let histories = service
                    .invoke(CapabilityInvocation {
                        principal: ExecutionPrincipal::Plugin(id.into()),
                        trust_source: TrustSource::LocallyTrusted,
                        capability: read.clone(),
                        scope: Some(data.clone()),
                        declared: false,
                        session_id: None,
                        payload: json!({"op":"get","key":"history_by_server"}),
                        approval_token: None,
                        request_id: uuid::Uuid::new_v4().to_string(),
                    })
                    .await?;
                let history = &histories[server_id];
                let panels = service.ui_panels().await?;
                let overview = panel(&panels, "overview");
                if history["count"] == count && overview.state["count"] == count {
                    assert_eq!(history["last"], last);
                    assert_eq!(history["paused"], false);
                    if server_id == "creative" {
                        assert_eq!(histories["survival"]["count"], 2);
                        assert_eq!(histories["survival"]["paused"], true);
                    }
                    assert_eq!(overview.state["last"], label);
                    assert_eq!(panel(&panels, "preferences").state["paused"], false);
                    return Ok::<_, Box<dyn Error>>(());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await??;
        if count == 2 {
            service
                .ui_action(action(panel(&panels, "activity"), "toggle_detail", None))
                .await?;
            let updated = service.ui_panels().await?;
            let summary = panel(&updated, "activity").state["summary"]
                .as_str()
                .unwrap();
            assert_eq!(summary, "已停止 · 累计 2 次 · 记录中");
            println!("  切换到详细视图，{summary}");
            service
                .ui_action(action(settings, "set_paused", Some(true)))
                .await?;
            assert_eq!(panel(&service.ui_panels().await?, "preferences").state["paused"], true);
        }
        if count == 2 {
            service.unload(id).await?;
            service.load(&dir).await?;
            service.enable(id).await?;
            assert_eq!(panel(&service.ui_panels().await?, "preferences").state["paused"], true);
        }
    }
    service.bind_server(id, None).await?;
    assert!(service.ui_panels().await?.is_empty());
    assert!(service.enable(id).await.is_err());
    service.unload(id).await?;
    Ok(())
}

fn panel<'a>(panels: &'a [UiSnapshot], id: &str) -> &'a UiSnapshot {
    panels
        .iter()
        .find(|p| p.plugin_id == "example.server-history" && p.panel.id == id)
        .unwrap_or_else(|| panic!("缺少面板 {id}"))
}

fn action(panel: &UiSnapshot, name: &str, value: Option<bool>) -> UiAction {
    assert!(panel.actions.iter().any(|action| action == name));
    UiAction {
        plugin_id: panel.plugin_id.clone(),
        session: panel.session.clone(),
        panel_id: panel.panel.id.clone(),
        action: name.into(),
        value,
    }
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

    async fn instances(&self) -> Result<Vec<PluginServer>, CapabilityDispatchError> {
        Ok(vec![
            PluginServer {
                id: "survival".into(),
                name: "生存服".into(),
            },
            PluginServer {
                id: "creative".into(),
                name: "创造服".into(),
            },
        ])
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
