//! 每次启用生成新的 UI 会话。快照只含本面板声明的字段，Lua 函数始终留在引擎内。
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use mlua::{Function, Lua, Table, Value};
use sealantern_core::app_plugin::CapabilityDispatchError;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::sdk::sdk_result;
use super::storage::lua_to_json;
use crate::app_plugin::{AppPluginError, PluginManifest, UiItem, UiPanel};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSnapshot {
    pub plugin_id: String,
    pub plugin_name: String,
    pub session: String,
    pub panel: UiPanel,
    pub state: BTreeMap<String, Json>,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiAction {
    pub plugin_id: String,
    pub session: String,
    pub panel_id: String,
    pub action: String,
    pub value: Option<bool>,
}

#[derive(Default)]
struct State {
    session: Option<String>,
    fields: BTreeMap<String, Json>,
    registered: BTreeSet<String>,
}

pub(in crate::app_plugin) struct Ui {
    handlers: Table,
    state: Arc<Mutex<State>>,
}

impl Ui {
    pub(super) fn install(lua: &Lua, sl: &Table, manifest: &PluginManifest) -> mlua::Result<Self> {
        let mut fields = BTreeMap::new();
        let mut actions = BTreeSet::new();
        for item in manifest.ui.iter().flat_map(|panel| &panel.items) {
            if let Some(bind) = item.bind() {
                fields.insert(bind.to_owned(), matches!(item, UiItem::Toggle { .. }));
            }
            if let Some(action) = item.action() {
                actions.insert(action.to_owned());
            }
        }
        let ui = Self {
            handlers: lua.create_table()?,
            state: Arc::default(),
        };
        let api = lua.create_table()?;
        let state = ui.state.clone();
        let handlers = ui.handlers.clone();
        api.set(
            "on",
            lua.create_function(move |lua, (id, handler): (String, Function)| {
                if !actions.contains(&id) {
                    return sdk_result(
                        lua,
                        Err(CapabilityDispatchError::InvalidRequest("undeclared UI action")),
                    );
                }
                let mut state = state
                    .lock()
                    .map_err(|_| mlua::Error::runtime("UI state lock"))?;
                if state.session.is_none() {
                    return sdk_result(
                        lua,
                        Err(CapabilityDispatchError::Unavailable("UI inactive")),
                    );
                }
                handlers.raw_set(id.as_str(), handler)?;
                state.registered.insert(id);
                sdk_result(lua, Ok(Json::Bool(true)))
            })?,
        )?;
        let state = ui.state.clone();
        api.set(
            "update",
            lua.create_function(move |lua, patch: Value| {
                // 先整批校验，避免错误字段留下部分更新。
                let Ok(Json::Object(patch)) = lua_to_json(&patch) else {
                    return sdk_result(
                        lua,
                        Err(CapabilityDispatchError::InvalidRequest("UI update")),
                    );
                };
                for (name, value) in &patch {
                    let valid = match fields.get(name) {
                        Some(true) => value.is_boolean(),
                        Some(false) => {
                            value.is_number()
                                || value.as_str().is_some_and(|text| text.len() <= 1024)
                        }
                        None => false,
                    };
                    if !valid {
                        return sdk_result(
                            lua,
                            Err(CapabilityDispatchError::InvalidRequest("UI binding")),
                        );
                    }
                }
                let mut state = state
                    .lock()
                    .map_err(|_| mlua::Error::runtime("UI state lock"))?;
                if state.session.is_none() {
                    return sdk_result(
                        lua,
                        Err(CapabilityDispatchError::Unavailable("UI inactive")),
                    );
                }
                state.fields.extend(patch);
                sdk_result(lua, Ok(Json::Bool(true)))
            })?,
        )?;
        sl.set("ui", api)?;
        Ok(ui)
    }

    pub(super) fn reset(&self, enabled: bool) -> mlua::Result<()> {
        self.handlers.clear()?;
        *self
            .state
            .lock()
            .map_err(|_| mlua::Error::runtime("UI state lock"))? = State {
            session: enabled.then(|| uuid::Uuid::new_v4().to_string()),
            ..State::default()
        };
        Ok(())
    }

    pub(in crate::app_plugin) fn snapshots(
        &self,
        manifest: &PluginManifest,
    ) -> Result<Vec<UiSnapshot>, AppPluginError> {
        let state = self
            .state
            .lock()
            .map_err(|_| AppPluginError::Engine("UI state lock".into()))?;
        let Some(session) = &state.session else {
            return Ok(Vec::new());
        };
        Ok(manifest
            .ui
            .iter()
            .map(|panel| UiSnapshot {
                plugin_id: manifest.id.clone(),
                plugin_name: manifest.name.clone(),
                session: session.clone(),
                state: panel
                    .items
                    .iter()
                    .filter_map(UiItem::bind)
                    .filter_map(|name| state.fields.get(name).map(|v| (name.to_owned(), v.clone())))
                    .collect(),
                actions: panel
                    .items
                    .iter()
                    .filter_map(UiItem::action)
                    .filter(|id| state.registered.contains(*id))
                    .map(str::to_owned)
                    .collect(),
                panel: panel.clone(),
            })
            .collect())
    }

    pub(super) fn dispatch(&self, request: &UiAction) -> mlua::Result<()> {
        let current = self
            .state
            .lock()
            .map_err(|_| mlua::Error::runtime("UI state lock"))?
            .session
            .as_deref()
            == Some(request.session.as_str());
        if !current {
            return Err(mlua::Error::runtime("inactive UI session"));
        }
        let callback = self.handlers.raw_get::<Function>(request.action.as_str())?;
        callback.call::<()>(request.value)
    }
}
