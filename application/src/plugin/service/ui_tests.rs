use std::fs;

use sealantern_core::app_plugin::{ScopeBinding, ScopeKind, TrustSource};
use serde_json::json;

use super::*;

const ID: &str = "example.panel";
const STATUS: &str = "server.status.read";
const SUBSCRIBE: &str = "server.lifecycle.subscribe";

async fn fixture(root: &Path, capability: &str) -> CorePluginService {
    let dir = root.join(ID);
    fs::create_dir(&dir).unwrap();
    let manifest = json!({
        "apiVersion": 2, "id": ID, "name": "Panel", "version": "1", "main": "main.lua",
        "capabilities": [{"id": capability, "scope": {"kind":"server_instance", "value":"a"}}],
        "ui": [
            {"id":"about", "title":"About", "slot":"settings", "items":[
                {"type":"text", "label":"Version", "bind":"version"}
            ]},
            {"id":"detail", "title":"Details", "slot":"server", "serverId":"a", "items":[
                {"type":"metric", "label":"Count", "bind":"count"},
                {"type":"button", "label":"Increment", "action":"increment"}
            ]}
        ]
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    fs::write(
        dir.join("main.lua"),
        r#"
        assert(not sl.ui.update({version = "inactive"}))
        function on_enable()
            local count = 0
            assert(sl.ui.update({version = "1", count = count}))
            assert(not sl.ui.update({count = 99, undeclared = "no"}))
            assert(not sl.ui.update({count = true}))
            assert(not sl.ui.update({version = string.rep("a", 1025)}))
            assert(not sl.ui.on("unknown", function() end))
            assert(sl.ui.on("increment", function()
                count = count + 1
                assert(sl.ui.update({count = count}))
            end))
        end
    "#,
    )
    .unwrap();
    let service = CorePluginService::open(root, root.join("data"), root.join("state.db"))
        .await
        .unwrap();
    service.load(&dir).await.unwrap();
    service.enable(ID).await.unwrap();
    service
}

#[tokio::test]
async fn server_panel_requires_an_active_declared_grant_and_matching_session() {
    let root = tempfile::tempdir().unwrap();
    let service = fixture(root.path(), STATUS).await;
    let policy = service.policy();
    let a = ScopeBinding::new(ScopeKind::ServerInstance, "a").unwrap();
    let b = ScopeBinding::new(ScopeKind::ServerInstance, "b").unwrap();
    policy.grant_persistent(ID, STATUS, Some(&b)).await.unwrap();
    policy
        .grant_persistent(ID, SUBSCRIBE, Some(&a))
        .await
        .unwrap();
    let hidden = service.ui_panels().await.unwrap();
    assert_eq!(hidden.len(), 1);
    assert_eq!(hidden[0].panel.id, "about");
    assert!(service.ui_permissions(ID).await.unwrap().grants.is_empty());

    policy.grant_persistent(ID, STATUS, Some(&a)).await.unwrap();
    let panels = service.ui_panels().await.unwrap();
    let detail = panels.iter().find(|s| s.panel.id == "detail").unwrap();
    assert_eq!(detail.state.len(), 1);
    assert_eq!(detail.state["count"], 0);
    assert_eq!(hidden[0].state.len(), 1);
    assert_eq!(hidden[0].state["version"], "1");
    let request = UiAction {
        plugin_id: ID.into(),
        session: detail.session.clone(),
        panel_id: "detail".into(),
        action: "increment".into(),
        value: None,
    };
    for invalid in [
        UiAction {
            panel_id: "about".into(),
            ..request.clone()
        },
        UiAction { value: Some(true), ..request.clone() },
        UiAction {
            action: "unknown".into(),
            ..request.clone()
        },
    ] {
        assert!(service.ui_action(invalid).await.is_err());
    }
    service.ui_action(request.clone()).await.unwrap();
    policy
        .revoke_persistent(ID, STATUS, Some(&a))
        .await
        .unwrap();
    assert_eq!(service.ui_panels().await.unwrap().len(), 1);
    assert!(service.ui_action(request.clone()).await.is_err());

    policy.grant_persistent(ID, STATUS, Some(&a)).await.unwrap();
    let panels = service.ui_panels().await.unwrap();
    let detail = panels.iter().find(|s| s.panel.id == "detail").unwrap();
    assert_eq!(detail.state["count"], 1);
    service.disable(ID).await.unwrap();
    assert!(service.ui_panels().await.unwrap().is_empty());
    service.enable(ID).await.unwrap();
    assert!(service.ui_action(request).await.is_err());
    assert!(policy.audit_entries(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn permissions_report_subscription_and_trust_only_for_loaded_plugin() {
    let root = tempfile::tempdir().unwrap();
    let service = fixture(root.path(), SUBSCRIBE).await;
    let policy = service.policy();
    let a = ScopeBinding::new(ScopeKind::ServerInstance, "a").unwrap();
    policy
        .grant_persistent(ID, SUBSCRIBE, Some(&a))
        .await
        .unwrap();
    assert_eq!(service.ui_panels().await.unwrap().len(), 2);
    assert!(!service.ui_permissions(ID).await.unwrap().trusted);
    service.disable(ID).await.unwrap();
    policy
        .set_trust(ID, TrustSource::LocallyTrusted)
        .await
        .unwrap();
    let permissions = service.ui_permissions(ID).await.unwrap();
    assert!(permissions.trusted);
    assert_eq!(
        permissions.grants,
        vec![PluginCapability {
            id: SUBSCRIBE.into(),
            scope: Some(a),
            scope_kind: None,
        }]
    );
    service.unload(ID).await.unwrap();
    assert!(service.ui_permissions(ID).await.is_err());
}

#[tokio::test]
async fn duplicate_bundle_does_not_reset_an_enabled_plugin() {
    let root = tempfile::tempdir().unwrap();
    let service = fixture(root.path(), STATUS).await;
    let loaded = service.plugins().await.unwrap().remove(0);
    assert_eq!(service.discover().await.unwrap(), std::slice::from_ref(&loaded.path));
    let other = root.path().join("copy");
    fs::create_dir(&other).unwrap();
    fs::copy(loaded.path.join("manifest.json"), other.join("manifest.json")).unwrap();
    fs::write(other.join("main.lua"), "-- different bundle").unwrap();
    assert!(service.load(&other).await.is_err());
    assert!(service.policy().is_enabled(ID).await.unwrap());
    assert_eq!(service.ui_panels().await.unwrap().len(), 1);
}
