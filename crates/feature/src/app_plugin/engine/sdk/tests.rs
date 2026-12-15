use std::sync::Mutex;

use sealantern_core::app_plugin::PolicyDenialReason;

use super::*;
use crate::app_plugin::PluginCapability;

#[derive(Default)]
struct Host(Mutex<Vec<CapabilityInvocation>>);

#[async_trait::async_trait]
impl CapabilityDispatcher for Host {
    async fn invoke(&self, request: CapabilityInvocation) -> Response {
        let response = if !request.declared {
            Err(CapabilityDispatchError::Denied(PolicyDenialReason::CapabilityNotDeclared))
        } else if request.capability.as_str() == STATUS {
            Ok(json!({"state":"running", "uptime_secs":42}))
        } else {
            Ok(json!({"resources":[{"name":"test"}]}))
        };
        self.0.lock().unwrap().push(request);
        response
    }
}

fn sdk(host: Option<Arc<dyn CapabilityDispatcher>>) -> Lua {
    let lua = Lua::new();
    let sl = lua.create_table().unwrap();
    let manifest = PluginManifest {
        api_version: 2,
        id: "example.test".into(),
        name: "Test SDK".into(),
        version: "0.1.0".into(),
        main: "main.lua".into(),
        ui: vec![],
        capabilities: vec![
            PluginCapability {
                id: STATUS.into(),
                scope_kind: None,
                scope: Some(ScopeBinding::new(ScopeKind::ServerInstance, "one").unwrap()),
            },
            PluginCapability {
                id: "server.console.send".into(),
                scope_kind: None,
                scope: Some(ScopeBinding::new(ScopeKind::ServerInstance, "two").unwrap()),
            },
            PluginCapability::new("market.search"),
        ],
    };
    install(&lua, &sl, &manifest, host, TrustSource::UntrustedLocal).unwrap();
    lua.globals().set("sl", sl).unwrap();
    lua
}

#[tokio::test]
async fn status_uses_host_identity_and_exact_manifest_scope_even_after_lua_mutation() {
    let host = Arc::new(Host::default());
    let runtime = host.clone();
    tokio::task::spawn_blocking(move || {
        sdk(Some(runtime))
            .load(
                r#"
            assert(sl.plugin.id == "example.test" and sl.plugin.name == "Test SDK")
            assert(sl.plugin.version == "0.1.0" and sl.plugin.api_version == 2)
            sl.plugin.id = "other"
            local ids = sl.server.declared_ids()
            assert(#ids == 1 and ids[1] == "one")
            ids[1] = "two"
            assert(sl.server.declared_ids()[1] == "one")

            local value, err = sl.server.status("two")
            assert(value == nil and err.code == "denied")
            assert(err.reason == "capability_not_declared" and #err.message > 0)
            local snapshot, ok = sl.server.status("one")
            assert(ok == nil and snapshot.state == "running" and snapshot.uptime_secs == 42)
            local raw = sl.capabilities.invoke("server.status.read", nil,
                {kind="server_instance", value="one"}, "session", "approval")
            assert(raw.state == snapshot.state)
            assert(not pcall(sl.capabilities.invoke, "server.status.read", nil,
                {kind="server_instance", value="two"}))
        "#,
            )
            .exec()
            .unwrap();
    })
    .await
    .unwrap();

    let requests = host.0.lock().unwrap();
    assert_eq!(requests.len(), 4);
    for request in requests.iter() {
        assert_eq!(request.principal, ExecutionPrincipal::Plugin("example.test".into()));
        assert_eq!(request.trust_source, TrustSource::UntrustedLocal);
        assert_eq!(request.capability.as_str(), STATUS);
    }
    assert_eq!(requests[1].scope, requests[2].scope);
    assert_eq!(requests[1].payload, requests[2].payload);
    assert_ne!(requests[1].request_id, requests[2].request_id);
    assert!(requests[1].session_id.is_none() && requests[1].approval_token.is_none());
    assert_eq!(requests[2].session_id.as_deref(), Some("session"));
    assert_eq!(requests[2].approval_token.as_deref(), Some("approval"));
}

#[tokio::test]
async fn market_search_maps_pagination_and_preserves_host_defaults() {
    let host = Arc::new(Host::default());
    let runtime = host.clone();
    tokio::task::spawn_blocking(move || {
        sdk(Some(runtime)).load(r#"
            local result, err = sl.market.search({source="Spiget", query="paper", page=2, page_size=5})
            assert(err == nil and result.resources[1].name == "test")
            assert(sl.market.search({source="Modrinth", query="test"}))
        "#).exec().unwrap();
    }).await.unwrap();

    let requests = host.0.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].capability.as_str(), "market.search");
    assert!(requests[0].scope.is_none());
    assert_eq!(
        requests[0].payload,
        json!({"source":"Spiget","query":"paper","page":2,"pageSize":5})
    );
    assert!(requests[1].payload["page"].is_null() && requests[1].payload["pageSize"].is_null());
}

#[test]
fn malformed_arguments_and_missing_host_are_recoverable() {
    sdk(None)
        .load(
            r#"
        local function invalid(value, err)
            assert(value == nil and err.code == "invalid_request" and err.reason == nil)
        end
        invalid(sl.server.status(1))
        invalid(sl.server.status(""))
        invalid(sl.market.search({source="unknown", query="test"}))
        invalid(sl.market.search({source="Spiget", query="test", pageSize=5}))
        invalid(sl.market.search({source="Spiget"}))
        local value, err = sl.server.status("one")
        assert(value == nil and err.code == "unavailable" and err.reason == nil)
        assert(sl.capabilities.invoke == nil)
    "#,
        )
        .exec()
        .unwrap();
}
