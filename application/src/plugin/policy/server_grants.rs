use super::*;
use serde_json::json;

const PLUGIN: &str = "example.monitor";
const STATUS: &str = "server.status.read";
const SUBSCRIBE: &str = "server.lifecycle.subscribe";
const STORAGE: &str = "plugin.storage.read";

fn manifest() -> PluginManifest {
    serde_json::from_value(json!({
        "apiVersion": 2, "id": PLUGIN, "name": "Monitor", "version": "1", "main": "main.lua",
        "capabilities": [
            {"id":STATUS, "scopeKind":"server_instance"},
            {"id":SUBSCRIBE, "scopeKind":"server_instance"},
            {"id":STORAGE, "scope":{"kind":"plugin_data","value":PLUGIN}}
        ]
    }))
    .unwrap()
}

#[tokio::test]
async fn switching_and_clearing_leave_other_permissions_and_trust_alone() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("state.db");
    let store = PluginPolicyStore::open(&db).await.unwrap();
    let manifest = manifest();
    let data = manifest.capabilities[2].clone();
    let a = server_binding("a").unwrap();
    store
        .reconcile_bundle(PLUGIN, &"a".repeat(64))
        .await
        .unwrap();
    store
        .set_trust(PLUGIN, TrustSource::LocallyTrusted)
        .await
        .unwrap();
    store
        .grant_persistent(PLUGIN, STORAGE, data.scope.as_ref())
        .await
        .unwrap();
    store
        .grant_persistent("other", STATUS, Some(&a))
        .await
        .unwrap();
    assert_eq!(store.selected_server(&manifest).await.unwrap(), None);
    store
        .replace_server_grants(&manifest, Some("a"))
        .await
        .unwrap();
    store
        .replace_server_grants(&manifest, Some("b"))
        .await
        .unwrap();
    drop(store);

    let store = PluginPolicyStore::open(&db).await.unwrap();
    assert_eq!(store.selected_server(&manifest).await.unwrap().as_deref(), Some("b"));
    let grants = store.declared_grants(&manifest).await.unwrap();
    assert_eq!(grants.len(), 3);
    for (grant, capability) in grants[..2].iter().zip([STATUS, SUBSCRIBE]) {
        assert_eq!(grant.id, capability);
        assert_eq!(grant.scope, Some(server_binding("b").unwrap()));
        assert!(grant.scope_kind.is_none());
        assert!(
            !store
                .has_persistent_grant(PLUGIN, capability, Some(&a))
                .await
                .unwrap()
        );
    }
    store.replace_server_grants(&manifest, None).await.unwrap();
    assert_eq!(store.selected_server(&manifest).await.unwrap(), None);
    assert_eq!(store.declared_grants(&manifest).await.unwrap(), [data]);
    assert_eq!(store.trust_source(PLUGIN).await.unwrap(), TrustSource::LocallyTrusted);
    assert!(
        store
            .has_persistent_grant("other", STATUS, Some(&a))
            .await
            .unwrap()
    );

    store
        .replace_server_grants(&manifest, Some("b"))
        .await
        .unwrap();
    store
        .reconcile_bundle(PLUGIN, &"b".repeat(64))
        .await
        .unwrap();
    assert_eq!(store.selected_server(&manifest).await.unwrap(), None);
    assert!(store.declared_grants(&manifest).await.unwrap().is_empty());
}

#[tokio::test]
async fn partial_or_ambiguous_grants_never_resolve_a_server() {
    let root = tempfile::tempdir().unwrap();
    let store = PluginPolicyStore::open(root.path().join("state.db"))
        .await
        .unwrap();
    let manifest = manifest();
    let a = server_binding("a").unwrap();
    let b = server_binding("b").unwrap();
    store
        .replace_server_grants(&manifest, Some("a"))
        .await
        .unwrap();
    store
        .revoke_persistent(PLUGIN, STATUS, Some(&a))
        .await
        .unwrap();
    assert_eq!(store.selected_server(&manifest).await.unwrap(), None);
    assert!(store.declared_grants(&manifest).await.unwrap().is_empty());

    // 两项授权分属不同实例、一个完整加一个残留、两个完整实例都不能自动选服。
    for (id, scope) in [(STATUS, &b), (STATUS, &a), (SUBSCRIBE, &b)] {
        store
            .grant_persistent(PLUGIN, id, Some(scope))
            .await
            .unwrap();
        assert_eq!(store.selected_server(&manifest).await.unwrap(), None);
        assert!(store.declared_grants(&manifest).await.unwrap().is_empty());
    }
    store
        .replace_server_grants(&manifest, Some("b"))
        .await
        .unwrap();
    assert_eq!(store.selected_server(&manifest).await.unwrap().as_deref(), Some("b"));
}

#[tokio::test]
async fn rejected_replacements_and_failed_transactions_leave_the_old_binding_intact() {
    let root = tempfile::tempdir().unwrap();
    let store = PluginPolicyStore::open(root.path().join("state.db"))
        .await
        .unwrap();
    let manifest = manifest();
    store
        .replace_server_grants(&manifest, Some("a"))
        .await
        .unwrap();
    let mut invalid = manifest.clone();
    invalid.capabilities[0].id = "server.console.send".into();
    assert!(
        store
            .replace_server_grants(&invalid, Some("b"))
            .await
            .is_err()
    );
    let mut fixed = manifest.clone();
    fixed.capabilities.truncate(1);
    fixed.capabilities[0].scope_kind = None;
    fixed.capabilities[0].scope = Some(server_binding("a").unwrap());
    assert!(store.replace_server_grants(&fixed, None).await.is_err());
    assert_eq!(store.selected_server(&fixed).await.unwrap(), None);
    assert_eq!(store.declared_grants(&fixed).await.unwrap(), fixed.capabilities);
    invalid = manifest.clone();
    invalid.capabilities.push(fixed.capabilities[0].clone());
    assert_eq!(store.selected_server(&invalid).await.unwrap(), None);
    assert!(store.replace_server_grants(&invalid, None).await.is_err());
    assert!(
        store
            .replace_server_grants(&manifest, Some(" "))
            .await
            .is_err()
    );

    // 在第二条新授权上制造 SQLite 错误，第一条和旧授权的撤销也必须回滚。
    store
        .database
        .execute_batch(
            "CREATE TRIGGER reject_second BEFORE INSERT ON plugin_policy_grants
             WHEN NEW.capability_id='server.lifecycle.subscribe' AND NEW.scope_value='b'
             BEGIN SELECT RAISE(ABORT, 'test rollback'); END;",
        )
        .await
        .unwrap();
    assert!(matches!(
        store.replace_server_grants(&manifest, Some("b")).await,
        Err(PluginPolicyError::Persistence(_))
    ));
    assert_eq!(store.selected_server(&manifest).await.unwrap().as_deref(), Some("a"));
}
