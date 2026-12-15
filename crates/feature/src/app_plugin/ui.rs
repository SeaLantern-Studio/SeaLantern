//! 清单内联的声明式 UI。组件类型及属性由宿主固定。

use std::collections::{HashMap, HashSet};

use sealantern_core::app_plugin::{ScopeBinding, ScopeKind};
use serde::{Deserialize, Serialize};

use super::{AppPluginError, PluginManifest};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiSlot {
    Dashboard,
    Settings,
    Server,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiPanel {
    pub id: String,
    pub title: String,
    pub slot: UiSlot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    pub items: Vec<UiItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum UiItem {
    Text {
        label: String,
        bind: String,
    },
    Metric {
        label: String,
        bind: String,
    },
    Button {
        label: String,
        action: String,
    },
    Toggle {
        label: String,
        bind: String,
        action: String,
    },
}

impl UiItem {
    fn label(&self) -> &str {
        match self {
            Self::Text { label, .. }
            | Self::Metric { label, .. }
            | Self::Button { label, .. }
            | Self::Toggle { label, .. } => label,
        }
    }

    pub fn bind(&self) -> Option<&str> {
        match self {
            Self::Text { bind, .. } | Self::Metric { bind, .. } | Self::Toggle { bind, .. } => {
                Some(bind)
            }
            Self::Button { .. } => None,
        }
    }

    pub fn action(&self) -> Option<&str> {
        match self {
            Self::Button { action, .. } | Self::Toggle { action, .. } => Some(action),
            Self::Text { .. } | Self::Metric { .. } => None,
        }
    }
}

fn invalid(message: impl Into<String>) -> AppPluginError {
    AppPluginError::InvalidManifest { message: message.into() }
}

fn validate_id(field: &str, id: &str) -> Result<(), AppPluginError> {
    if !(1..=64).contains(&id.len())
        || id.starts_with('-')
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        || matches!(id, "__proto__" | "constructor" | "prototype")
    {
        return Err(invalid(format!("invalid UI identifier in '{field}'")));
    }
    Ok(())
}

fn validate_label(text: &str) -> Result<(), AppPluginError> {
    if text.trim().is_empty() || text.chars().count() > 80 || text.chars().any(char::is_control) {
        return Err(invalid(
            "UI titles and labels must be nonblank, single-line and at most 80 characters",
        ));
    }
    Ok(())
}

pub(super) fn validate(manifest: &PluginManifest) -> Result<(), AppPluginError> {
    if manifest.ui.len() > 8 {
        return Err(invalid("at most 8 UI panels are allowed"));
    }
    let mut ids = HashSet::new();
    let mut bindings = HashMap::new();
    let mut actions = HashMap::new();
    let selected_server = manifest.requires_server();
    for panel in &manifest.ui {
        validate_id("id", &panel.id)?;
        validate_label(&panel.title)?;
        if !ids.insert(&panel.id) {
            return Err(invalid(format!("duplicate UI panel '{}'", panel.id)));
        }
        if !(1..=16).contains(&panel.items.len()) {
            return Err(invalid(format!("UI panel '{}' requires 1 to 16 items", panel.id)));
        }
        if let Some(server_id) = &panel.server_id {
            if selected_server {
                return Err(invalid("dynamic server panels must omit serverId"));
            }
            // Instance IDs can contain Unicode and punctuation outside the UI identifier set.
            if server_id.trim() != server_id {
                return Err(invalid("invalid UI serverId"));
            }
            let scope = ScopeBinding::new(ScopeKind::ServerInstance, server_id)
                .map_err(|_| invalid("invalid UI serverId"))?;
            if !manifest.declares("server.lifecycle.subscribe", Some(&scope))
                && !manifest.declares("server.status.read", Some(&scope))
            {
                return Err(invalid(format!(
                    "UI panel '{}' requires server.lifecycle.subscribe or server.status.read for its serverId",
                    panel.id
                )));
            }
        } else if panel.slot == UiSlot::Server && !selected_server {
            return Err(invalid("server UI panels require serverId"));
        }

        for item in &panel.items {
            validate_label(item.label())?;
            let toggle = matches!(item, UiItem::Toggle { .. });
            if let Some(bind) = item.bind() {
                validate_id("bind", bind)?;
                if bindings
                    .insert(bind, toggle)
                    .is_some_and(|previous| previous != toggle)
                {
                    return Err(invalid(format!("incompatible UI binding types for '{bind}'")));
                }
            }
            if let Some(action) = item.action() {
                validate_id("action", action)?;
                if actions
                    .insert(action, toggle)
                    .is_some_and(|previous| previous != toggle)
                {
                    return Err(invalid(format!("incompatible UI action types for '{action}'")));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::app_plugin::PluginLoader;

    fn load(ui: Value, capabilities: Value) -> Result<PluginManifest, AppPluginError> {
        let dir = tempfile::tempdir().unwrap();
        let manifest = json!({
            "apiVersion":2, "id":"demo", "name":"Demo", "version":"1", "main":"main.lua",
            "ui":ui, "capabilities":capabilities,
        });
        std::fs::write(dir.path().join("manifest.json"), manifest.to_string()).unwrap();
        PluginLoader::load_manifest(dir.path())
    }

    fn panel() -> Value {
        json!({
            "id":"status", "title":"概览", "slot":"dashboard",
            "items":[
                {"type":"text","label":"状态","bind":"state"},
                {"type":"metric","label":"次数","bind":"count"},
                {"type":"button","label":"刷新","action":"refresh"},
                {"type":"toggle","label":"暂停","bind":"paused","action":"set_paused"}
            ]
        })
    }

    #[test]
    fn panels_round_trip_and_expose_only_declared_bindings_and_actions() {
        let ui = json!([panel()]);
        let manifest = load(ui.clone(), json!([])).unwrap();
        assert_eq!(serde_json::to_value(&manifest.ui).unwrap(), ui);
        let items = &manifest.ui[0].items;
        assert_eq!(items[0].bind(), Some("state"));
        assert_eq!(items[1].action(), None);
        assert_eq!(items[2].bind(), None);
        assert_eq!(items[2].action(), Some("refresh"));
        assert_eq!(items[3].bind(), Some("paused"));
        assert_eq!(items[3].action(), Some("set_paused"));
    }

    #[test]
    fn dynamic_panels_inherit_server_selection_and_forbid_explicit_ids() {
        let capabilities = json!([
            {"id":"server.status.read","scopeKind":"server_instance"},
            {"id":"server.lifecycle.subscribe","scopeKind":"server_instance"},
            {"id":"plugin.log.emit"},
        ]);
        for slot in ["server", "dashboard", "settings"] {
            let mut panel = panel();
            panel["slot"] = json!(slot);
            let manifest = load(json!([panel]), capabilities.clone()).unwrap();
            assert!(manifest.requires_server());
            assert!(manifest.ui[0].server_id.is_none());
            for id in [json!("survival"), Value::Null] {
                panel["serverId"] = id;
                assert!(load(json!([panel]), capabilities.clone()).is_err());
            }
        }
    }

    #[test]
    fn every_server_bound_panel_requires_an_exact_declaration() {
        let mut panel = panel();
        panel["slot"] = json!("server");
        assert!(load(json!([panel]), json!([])).is_err());
        panel["serverId"] = json!("生存服.01");
        for slot in ["server", "dashboard", "settings"] {
            panel["slot"] = json!(slot);
            let ui = json!([panel]);
            let declare = |id: &str, value: &str| json!([{"id":id,"scope":{"kind":"server_instance","value":value}}]);
            assert!(load(ui.clone(), json!([])).is_err());
            assert!(load(ui.clone(), declare("server.lifecycle.start", "生存服.01")).is_err());
            assert!(load(ui.clone(), declare("server.status.read", "other")).is_err());
            for id in ["server.status.read", "server.lifecycle.subscribe"] {
                let manifest = load(ui.clone(), declare(id, "生存服.01")).unwrap();
                assert!(!manifest.requires_server());
                assert_eq!(manifest.ui[0].server_id.as_deref(), Some("生存服.01"));
            }
        }
    }

    #[test]
    fn rejects_unknown_props_invalid_identifiers_and_malformed_items() {
        for (path, value) in [
            ("/id", json!("__proto__")),
            ("/id", json!("x".repeat(65))),
            ("/title", json!("  ")),
            ("/slot", json!("custom")),
            ("/slot", json!({"dashboard":null})),
            ("/items", json!([])),
            ("/items/0/type", json!("html")),
            ("/items/0/label", json!("字".repeat(81))),
            ("/items/0/bind", json!("item.name")),
            ("/items/0/bind", json!("prototype")),
            ("/items/3/action", json!("constructor")),
            ("/items/3/action", json!("")),
        ] {
            let mut invalid = panel();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(load(json!([invalid]), json!([])).is_err(), "{path}");
        }
        let mut extra = panel();
        extra["items"][0]["props"] = json!({});
        assert!(load(json!([extra]), json!([])).is_err());
        let mut extra = panel();
        extra["source"] = json!("page.json");
        assert!(load(json!([extra]), json!([])).is_err());
        assert!(load(json!([["a", "b", "dashboard", null, panel()["items"]]]), json!([])).is_err());
    }

    #[test]
    fn enforces_panel_and_item_limits_and_consistent_types() {
        let mut panels: Vec<_> = (0..8)
            .map(|i| {
                let mut value = panel();
                value["id"] = json!(format!("panel-{i}"));
                value["items"] = json!(vec![value["items"][0].clone(); 16]);
                value
            })
            .collect();
        assert!(load(json!(panels), json!([])).is_ok());
        panels.push(panel());
        assert!(load(json!(panels), json!([])).is_err());
        panels.pop();
        panels[0]["items"]
            .as_array_mut()
            .unwrap()
            .push(panel()["items"][1].clone());
        assert!(load(json!(panels), json!([])).is_err());

        assert!(load(json!([panel(), panel()]), json!([])).is_err());
        let mut second = panel();
        second["id"] = json!("other");
        second["items"][3]["bind"] = json!("state");
        assert!(load(json!([panel(), second]), json!([])).is_err());
        second["items"][3]["bind"] = json!("paused");
        second["items"][3]["action"] = json!("refresh");
        assert!(load(json!([panel(), second]), json!([])).is_err());
    }
}
