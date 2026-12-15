use std::fs;
use std::time::Duration;

use sealantern_core::app_plugin::{ScopeBinding, ScopeKind, TrustSource};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::*;

const ID: &str = "example.listener";
const SUBSCRIBE: &str = "server.lifecycle.subscribe";
const READ: &str = "plugin.storage.read";
const WRITE: &str = "plugin.storage.write";

fn event(id: &str, running: bool) -> ServerLifecycleEvent {
    ServerLifecycleEvent { instance_id: id.into(), running }
}

async fn fixture(
    root: &Path,
    script: &str,
) -> (CorePluginService, broadcast::Sender<ServerLifecycleEvent>) {
    let dir = root.join(ID);
    fs::create_dir(&dir).unwrap();
    let data = ScopeBinding::new(ScopeKind::PluginData, ID).unwrap();
    let a = ScopeBinding::new(ScopeKind::ServerInstance, "a").unwrap();
    let b = ScopeBinding::new(ScopeKind::ServerInstance, "b").unwrap();
    let grants = [(SUBSCRIBE, &a), (SUBSCRIBE, &b), (READ, &data), (WRITE, &data)];
    let capabilities: Vec<_> = grants
        .iter()
        .map(|(id, scope)| json!({"id":id, "scope":scope}))
        .collect();
    let manifest = json!({
        "apiVersion":2, "id":ID, "name":"Listener", "version":"1", "main":"main.lua",
        "capabilities":capabilities,
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    fs::write(dir.join("main.lua"), script).unwrap();
    let (tx, rx) = broadcast::channel(16);
    let service = CorePluginService::open(root, root.join("data"), root.join("state.db"))
        .await
        .unwrap()
        .with_server_events(rx);
    service.load(&dir).await.unwrap();
    let policy = service.policy();
    policy
        .set_trust(ID, TrustSource::LocallyTrusted)
        .await
        .unwrap();
    for (capability, scope) in grants {
        policy
            .grant_persistent(ID, capability, Some(scope))
            .await
            .unwrap();
    }
    (service, tx)
}

// 读取独立标记等待同一队列中先前事件的处理完成，不依赖固定延时。
async fn checkpoint(service: &CorePluginService, key: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let value = service
                .policy()
                .storage(ID, READ, json!({"op":"get","key":key}))
                .await
                .unwrap();
            if !value.is_null() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn delivery_checks_current_grants_and_discards_disabled_subscriptions() {
    let root = tempfile::tempdir().unwrap();
    let (service, tx) = fixture(
        root.path(),
        r#"
        local calls, generation = 0, 0
        function on_enable()
            generation = generation + 1
            if generation == 1 then
                local ok, err = sl.events.on("server.started", "other", function() end)
                assert(not ok and err.reason == "capability_not_declared")
                assert(sl.events.on("server.started", "a", function() calls = calls + 1 end))
            end
            assert(sl.events.on("server.stopped", "b", function()
                assert(sl.storage.set("generation" .. generation, calls))
            end))
        end
    "#,
    )
    .await;
    service.enable(ID).await.unwrap();
    let scope = ScopeBinding::new(ScopeKind::ServerInstance, "a").unwrap();
    service
        .policy()
        .revoke_persistent(ID, SUBSCRIBE, Some(&scope))
        .await
        .unwrap();
    tx.send(event("a", true)).unwrap();
    tx.send(event("b", false)).unwrap();
    assert_eq!(checkpoint(&service, "generation1").await, 0);
    assert!(
        service
            .policy()
            .audit_entries(32)
            .await
            .unwrap()
            .iter()
            .any(|row| {
                row.scope.as_ref() == Some(&scope) && row.detail == "persistent_grant_required"
            })
    );

    service.disable(ID).await.unwrap();
    service
        .policy()
        .grant_persistent(ID, SUBSCRIBE, Some(&scope))
        .await
        .unwrap();
    tx.send(event("a", true)).unwrap();
    service.enable(ID).await.unwrap();
    tx.send(event("a", true)).unwrap();
    tx.send(event("b", false)).unwrap();
    assert_eq!(checkpoint(&service, "generation2").await, 0);
    service.unload(ID).await.unwrap();
}

#[tokio::test]
async fn callback_budget_recovers_and_private_storage_round_trips() {
    let root = tempfile::tempdir().unwrap();
    let (service, tx) = fixture(
        root.path(),
        r#"
        function on_enable()
            local saved, err = sl.storage.set("bad", string.rep("x", 262145))
            assert(not saved and err.code == "invalid_request")
            assert(sl.storage.set("items", { "first", false, { key = "第三" } }))
            assert(sl.storage.keys()[1] == "items")
            local items = sl.storage.get("items")
            assert(items[1] == "first" and items[2] == false and items[3].key == "第三")
            assert(sl.storage.remove("items"))
            local missing, failure = sl.storage.get("items")
            assert(missing == nil and failure == nil and #sl.storage.keys() == 0)
            local count = 0
            assert(sl.events.on("server.started", "a", function() count = 42 end))
            assert(sl.events.on("server.started", "a", function()
                count = count + 1
                assert(sl.events.off("server.started", "a"))
                while true do end
            end))
            assert(sl.events.on("server.stopped", "a", function()
                assert(sl.storage.set("count", count))
            end))
        end
    "#,
    )
    .await;
    service.enable(ID).await.unwrap();
    tx.send(event("a", true)).unwrap();
    tx.send(event("a", true)).unwrap();
    tx.send(event("a", false)).unwrap();
    assert_eq!(checkpoint(&service, "count").await, 1);
    service.disable(ID).await.unwrap();
}
