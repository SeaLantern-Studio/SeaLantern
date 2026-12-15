use std::fs;

use sealantern_core::app_plugin::{
    CapabilityId, ExecutionPrincipal, PolicyDenialReason, ScopeBinding, TrustSource,
};
use serde_json::json;

use super::*;
use crate::plugin::dispatcher::tests::FakeReadHost;

const ID: &str = "sample.selector";
const STATUS: &str = "server.status.read";

async fn open(root: &Path) -> CorePluginService {
    CorePluginService::open_with_read_host(
        root,
        root.join("data"),
        root.join("state.db"),
        Some(Arc::new(FakeReadHost)),
    )
    .await
    .unwrap()
}

fn request(capability: &str, server: &str) -> CapabilityInvocation {
    CapabilityInvocation {
        principal: ExecutionPrincipal::Plugin(ID.into()),
        capability: CapabilityId::new(capability).unwrap(),
        scope: Some(ScopeBinding::new(ScopeKind::ServerInstance, server).unwrap()),
        trust_source: TrustSource::BuiltIn,
        declared: true,
        session_id: None,
        payload: json!(null),
        approval_token: None,
        request_id: "binding-test".into(),
    }
}

fn fixture(root: &Path, capabilities: serde_json::Value, script: &str) -> PathBuf {
    let dir = root.join(ID);
    fs::create_dir(&dir).unwrap();
    let manifest = json!({
        "apiVersion": 2, "id": ID, "name":"Selection", "version":"1", "main":"main.lua",
        "capabilities":capabilities,
        "ui":[{"id":"summary","slot":"dashboard","title":"Server","items":[
            {"type":"text","label":"Instance","bind":"current"},
            {"type":"button","label":"Check","action":"check"}
        ]}]
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    fs::write(dir.join("main.lua"), script).unwrap();
    dir
}

#[tokio::test]
async fn selection_is_shared_by_lua_host_events_and_panels_only_during_enable() {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture(
        root.path(),
        json!([
            {"id": STATUS,"scopeKind":"server_instance"},
            {"id": "server.lifecycle.subscribe","scopeKind":"server_instance"}
        ]),
        r#"
        assert(sl.server.selected_id() == nil)
        function on_enable()
            local id = assert(sl.server.selected_id())
            local other = id == "a" and "b" or "a"
            assert(#sl.server.declared_ids() == 0)
            assert(sl.server.status(id).instanceId == id)
            local status, err = sl.server.status(other)
            assert(status == nil and err.reason == "capability_not_declared")
            local function record(e)
                assert(e.server_id == id)
                assert(sl.ui.update({current = "started-" .. id}))
            end
            assert(sl.events.on("server.started", id, record))
            assert(not sl.events.on("server.started", other, record))
            assert(sl.ui.update({current = id}))
            assert(sl.ui.on("check", function() assert(sl.server.selected_id() == id) end))
        end
        function on_disable() assert(sl.server.selected_id() == nil) end
    "#,
    );
    let (events, rx) = tokio::sync::broadcast::channel(8);
    let service = open(root.path()).await.with_server_events(rx);
    service.load(&dir).await.unwrap();
    assert!(service.enable(ID).await.is_err());
    assert!(!service.policy().is_enabled(ID).await.unwrap());
    assert!(
        service
            .set_persistent_grant(ID, STATUS, request(STATUS, "a").scope.as_ref(), true)
            .await
            .is_err()
    );
    assert!(service.bind_server(ID, Some("missing")).await.is_err());
    service.bind_server(ID, Some("a")).await.unwrap();
    assert_eq!(service.ui_permissions(ID).await.unwrap().grants.len(), 2);
    service.enable(ID).await.unwrap();
    let panel = service.ui_panels().await.unwrap().remove(0);
    assert_eq!(panel.panel.server_id.as_deref(), Some("a"));
    let action = UiAction {
        plugin_id: ID.into(),
        session: panel.session,
        panel_id: "summary".into(),
        action: "check".into(),
        value: None,
    };
    assert!(service.bind_server(ID, Some(" b ")).await.is_err());
    service.ui_action(action.clone()).await.unwrap();
    assert_eq!(service.invoke(request(STATUS, "a")).await.unwrap()["instanceId"], "a");
    assert!(matches!(
        service.invoke(request(STATUS, "b")).await,
        Err(PluginServiceError::Dispatch(CapabilityDispatchError::Denied(
            PolicyDenialReason::CapabilityNotDeclared
        )))
    ));

    service.bind_server(ID, Some("b")).await.unwrap();
    assert!(service.ui_panels().await.unwrap().is_empty());
    assert_eq!(service.loaded(ID).await.unwrap().state, PluginState::Loaded);
    service.enable(ID).await.unwrap();
    assert!(service.ui_action(action).await.is_err());
    assert!(service.invoke(request(STATUS, "a")).await.is_err());
    assert_eq!(service.invoke(request(STATUS, "b")).await.unwrap()["instanceId"], "b");
    for id in ["a", "b"] {
        events
            .send(ServerLifecycleEvent { instance_id: id.into(), running: true })
            .unwrap();
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let panel = service.ui_panels().await.unwrap().remove(0);
            assert_eq!(panel.panel.server_id.as_deref(), Some("b"));
            if panel.state["current"] == "started-b" {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    service.unload(ID).await.unwrap();
    drop(service);
    let service = open(root.path())
        .await
        .with_server_events(events.subscribe());
    service.load(&dir).await.unwrap();
    service.enable(ID).await.unwrap();
    assert_eq!(service.ui_panels().await.unwrap()[0].state["current"], "b");
    service.bind_server(ID, None).await.unwrap();
    assert!(service.ui_permissions(ID).await.unwrap().grants.is_empty());
    assert!(service.ui_panels().await.unwrap().is_empty());
    assert!(service.enable(ID).await.is_err());
}

#[tokio::test]
async fn fixed_grants_remain_individual_and_listing_is_scoped() {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture(
        root.path(),
        json!([{"id":"server.instance.list","scope":{"kind":"server_instance","value":"b"}}]),
        "assert(sl.server.selected_id() == nil)",
    );
    let service = open(root.path()).await;
    service.load(&dir).await.unwrap();
    assert!(service.bind_server(ID, Some("a")).await.is_err());
    let invocation = || request("server.instance.list", "b");
    service
        .set_persistent_grant(ID, "server.instance.list", invocation().scope.as_ref(), true)
        .await
        .unwrap();
    service.enable(ID).await.unwrap();
    assert_eq!(service.invoke(invocation()).await.unwrap(), json!([{"id":"b","name":"Beta"}]));
    service
        .set_persistent_grant(ID, "server.instance.list", invocation().scope.as_ref(), false)
        .await
        .unwrap();
    assert!(service.invoke(invocation()).await.is_err());
}

#[tokio::test]
async fn revoke_survives_a_failing_disable_callback() {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture(
        root.path(),
        json!([{"id":STATUS,"scopeKind":"server_instance"}]),
        "function on_disable() error('failed') end",
    );
    let service = open(root.path()).await;
    service.load(&dir).await.unwrap();
    service.bind_server(ID, Some("a")).await.unwrap();
    service.enable(ID).await.unwrap();
    assert!(service.bind_server(ID, None).await.is_err());
    service.load(&dir).await.unwrap();
    assert!(service.ui_permissions(ID).await.unwrap().grants.is_empty());
    assert!(service.enable(ID).await.is_err());
}
