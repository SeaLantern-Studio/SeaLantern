use serde::{Deserialize, Serialize};

use super::UiPanel;
use sealantern_core::app_plugin::{ScopeBinding, ScopeKind};

/// The only plugin API revision accepted by the first app-plugin engine.
pub const PLUGIN_API_VERSION: u32 = 2;

/// API v2 manifest 中声明的一项能力。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginCapability {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
}

impl PluginCapability {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            scope: None,
            scope_kind: None,
        }
    }

    pub(super) fn supports_selected_server(&self) -> bool {
        matches!(self.id.as_str(), "server.status.read" | "server.lifecycle.subscribe")
    }
}

/// Strict v2 metadata required before a plugin script may be evaluated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginManifest {
    pub api_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub main: String,
    #[serde(default)]
    pub capabilities: Vec<PluginCapability>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ui: Vec<UiPanel>,
}

impl PluginManifest {
    /// 动态声明只描述资源类型，具体实例必须由宿主绑定。
    pub fn requires_server(&self) -> bool {
        self.capabilities
            .iter()
            .any(|entry| entry.scope_kind == Some(ScopeKind::ServerInstance))
    }

    /// 仅检查清单是否精确声明该能力与资源。实际授权由宿主策略决定。
    pub fn declares(&self, id: &str, scope: Option<&ScopeBinding>) -> bool {
        self.declares_for(id, scope, None)
    }

    /// 仅匹配宿主选中的单个实例，未选服时不匹配任何动态项。
    pub fn declares_for(
        &self,
        id: &str,
        scope: Option<&ScopeBinding>,
        server_id: Option<&str>,
    ) -> bool {
        self.capabilities.iter().any(|entry| {
            entry.id == id
                && match entry.scope_kind {
                    None => entry.scope.as_ref() == scope,
                    Some(ScopeKind::ServerInstance) => {
                        entry.scope.is_none()
                            && entry.supports_selected_server()
                            && scope.is_some_and(|binding| {
                                binding.kind == ScopeKind::ServerInstance
                                    && Some(binding.value.as_str()) == server_id
                            })
                    }
                    Some(_) => false,
                }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{PLUGIN_API_VERSION, PluginCapability, PluginManifest};
    use sealantern_core::app_plugin::{ScopeBinding, ScopeKind};
    use serde_json::json;

    #[test]
    fn dynamic_declarations_match_only_the_selected_instance() {
        let status = "server.status.read";
        let manifest: PluginManifest = serde_json::from_value(json!({
            "apiVersion":2,"id":"demo","name":"Demo","version":"1","main":"main.lua",
            "capabilities":[
                {"id":status,"scopeKind":"server_instance"},
                {"id":"plugin.log.emit"},
                {"id":"plugin.storage.read","scope":{"kind":"plugin_data","value":"demo"}}
            ]
        }))
        .unwrap();
        let server = ScopeBinding::new(ScopeKind::ServerInstance, "服.1").unwrap();
        let other_kind = ScopeBinding::new(ScopeKind::PluginData, "服.1").unwrap();
        let storage = ScopeBinding::new(ScopeKind::PluginData, "demo").unwrap();
        assert!(manifest.requires_server());
        assert!(!manifest.declares(status, None));
        assert!(!manifest.declares(status, Some(&server)));
        assert!(!manifest.declares_for(status, None, Some("服.1")));
        assert!(!manifest.declares_for(status, Some(&other_kind), Some("服.1")));
        assert!(!manifest.declares_for(status, Some(&server), Some("服.2")));
        assert!(!manifest.declares_for("server.lifecycle.subscribe", Some(&server), Some("服.1")));
        assert!(manifest.declares_for(status, Some(&server), Some("服.1")));
        assert!(manifest.declares("plugin.log.emit", None));
        assert!(manifest.declares_for("plugin.storage.read", Some(&storage), Some("服.1")));
        let serialized = serde_json::to_value(&manifest.capabilities).unwrap();
        assert_eq!(serialized[0], json!({"id":status,"scopeKind":"server_instance"}));
        assert!(serialized[2].get("scopeKind").is_none());
    }

    #[test]
    fn v2_manifest_uses_camel_case_api_version() {
        let manifest: PluginManifest = serde_json::from_str(
            r#"{
                "apiVersion": 2,
                "id": "example.plugin",
                "name": "Example Plugin",
                "version": "1.0.0",
                "main": "main.lua",
                "capabilities": [{"id": "plugin.log.emit"}, {"id": "plugin.storage.read"}]
            }"#,
        )
        .expect("v2 manifest should deserialize");

        assert_eq!(manifest.api_version, PLUGIN_API_VERSION);
        assert!(manifest.ui.is_empty());
        assert!(serde_json::to_value(&manifest).unwrap().get("ui").is_none());
        assert_eq!(
            manifest.capabilities,
            vec![
                PluginCapability::new("plugin.log.emit"),
                PluginCapability::new("plugin.storage.read"),
            ]
        );
    }

    #[test]
    fn manifest_rejects_unknown_top_level_fields() {
        let error = serde_json::from_str::<PluginManifest>(
            r#"{
                "apiVersion": 2,
                "id": "example.plugin",
                "name": "Example Plugin",
                "version": "1.0.0",
                "main": "main.lua",
                "legacyField": true
            }"#,
        )
        .expect_err("v2 manifest must not accept legacy fields");

        assert!(error.to_string().contains("legacyField"));
    }

    #[test]
    fn capability_rejects_unknown_fields() {
        assert!(
            serde_json::from_str::<PluginCapability>(r#"{"id":"plugin.log.emit","legacy":true}"#)
                .is_err()
        );
    }
}
