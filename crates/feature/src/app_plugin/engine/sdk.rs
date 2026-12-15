//! Lua SDK 与底层 invoke 共用宿主注入的身份和清单。Lua 中的元数据仅用于展示。

mod events;
pub(super) use events::Events;

use std::sync::{Arc, Mutex};

use mlua::{Lua, LuaSerdeExt, Table, Value};
use sealantern_core::app_plugin::{
    CapabilityDispatchError, CapabilityDispatcher, CapabilityId, CapabilityInvocation,
    ExecutionPrincipal, ScopeBinding, ScopeKind, TrustSource,
};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use tokio::runtime::Handle;

use super::storage::{json_to_lua, lua_to_json};
use crate::app_plugin::PluginManifest;
use crate::market::MarketSource;

const STATUS: &str = "server.status.read";

pub(super) struct Bridge {
    pub(super) manifest: PluginManifest,
    selected_server: Mutex<Option<String>>,
    trust_source: TrustSource,
    host: Option<(Handle, Arc<dyn CapabilityDispatcher>)>,
}

type Response = Result<JsonValue, CapabilityDispatchError>;

impl Bridge {
    pub(super) fn invoke(
        &self,
        id: &str,
        payload: JsonValue,
        scope: Option<ScopeBinding>,
        session_id: Option<String>,
        approval_token: Option<String>,
    ) -> Response {
        let (handle, dispatcher) = self
            .host
            .as_ref()
            .ok_or(CapabilityDispatchError::Unavailable("plugin dispatcher is not configured"))?;
        let capability = CapabilityId::new(id)
            .map_err(|_| CapabilityDispatchError::InvalidRequest("capability id"))?;
        let declared = self.manifest.declares_for(
            id,
            scope.as_ref(),
            self.selected_server
                .lock()
                .map_err(|_| CapabilityDispatchError::Failed("server binding lock"))?
                .as_deref(),
        );
        handle.block_on(dispatcher.invoke(CapabilityInvocation {
            principal: ExecutionPrincipal::Plugin(self.manifest.id.clone()),
            trust_source: self.trust_source,
            capability,
            scope,
            declared,
            session_id,
            payload,
            approval_token,
            request_id: uuid::Uuid::new_v4().to_string(),
        }))
    }

    fn status(&self, id: Value) -> Response {
        let invalid_id = CapabilityDispatchError::InvalidRequest("server instance id");
        let Value::String(id) = id else {
            return Err(invalid_id);
        };
        let id = id.to_str().map_err(|_| invalid_id.clone())?;
        let scope =
            ScopeBinding::new(ScopeKind::ServerInstance, id.as_ref()).map_err(|_| invalid_id)?;
        self.invoke(STATUS, JsonValue::Null, Some(scope), None, None)
    }

    fn search(&self, lua: &Lua, options: Value) -> Response {
        let request: SearchOptions = lua
            .from_value(options)
            .map_err(|_| CapabilityDispatchError::InvalidRequest("market search options"))?;
        let payload = json!({
            "source": request.source,
            "query": request.query,
            "page": request.page,
            "pageSize": request.page_size,
        });
        self.invoke("market.search", payload, None, None, None)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchOptions {
    source: MarketSource,
    query: String,
    page: Option<u32>,
    page_size: Option<u32>,
}

pub(super) fn install(
    lua: &Lua,
    sl: &Table,
    manifest: &PluginManifest,
    dispatcher: Option<Arc<dyn CapabilityDispatcher>>,
    trust_source: TrustSource,
) -> mlua::Result<Events> {
    let plugin = lua.create_table()?;
    plugin.set("id", manifest.id.as_str())?;
    plugin.set("name", manifest.name.as_str())?;
    plugin.set("version", manifest.version.as_str())?;
    plugin.set("api_version", manifest.api_version)?;
    sl.set("plugin", plugin)?;

    let host = match dispatcher {
        Some(dispatcher) => {
            let handle = Handle::try_current().map_err(|_| {
                mlua::Error::runtime("plugin capability dispatcher requires a Tokio runtime")
            })?;
            Some((handle, dispatcher))
        }
        None => None,
    };
    let bridge = Arc::new(Bridge {
        manifest: manifest.clone(),
        selected_server: Mutex::new(None),
        trust_source,
        host,
    });
    let capabilities = lua.create_table()?;
    if bridge.host.is_some() {
        let raw = bridge.clone();
        capabilities.set(
            "invoke",
            lua.create_function(move |lua, (id, payload, scope, session, token): InvokeArgs| {
                let payload = lua_to_json(&payload)?;
                let response = raw
                    .invoke(&id, payload, parse_scope(scope)?, session, token)
                    .map_err(|error| mlua::Error::runtime(error.to_string()))?;
                json_to_lua(lua, &response, 0)
            })?,
        )?;
    }
    sl.set("capabilities", capabilities)?;

    let server = lua.create_table()?;
    // Only the host writes the selection. It lasts for exactly one enable cycle.
    let selected = bridge.clone();
    server.set(
        "selected_id",
        lua.create_function(move |_, ()| {
            selected
                .selected_server
                .lock()
                .map(|id| id.clone())
                .map_err(|_| mlua::Error::runtime("server binding lock"))
        })?,
    )?;
    let server_bridge = bridge.clone();
    server.set(
        "declared_ids",
        lua.create_function(move |lua, ()| {
            // 返回清单副本，不枚举宿主实例，也不推断用户已经授权。
            let ids = server_bridge
                .manifest
                .capabilities
                .iter()
                .filter(|entry| entry.id == STATUS)
                .filter_map(|entry| entry.scope.as_ref())
                .filter(|scope| scope.kind == ScopeKind::ServerInstance)
                .map(|scope| scope.value.as_str());
            lua.create_sequence_from(ids)
        })?,
    )?;
    let status = bridge.clone();
    server.set(
        "status",
        lua.create_function(move |lua, id: Value| sdk_result(lua, status.status(id)))?,
    )?;
    sl.set("server", server)?;

    super::storage::install(lua, sl, bridge.clone())?;
    let events = Events::install(lua, sl, bridge.clone())?;
    let market = lua.create_table()?;
    market.set(
        "search",
        lua.create_function(move |lua, options: Value| {
            sdk_result(lua, bridge.search(lua, options))
        })?,
    )?;
    sl.set("market", market)?;
    Ok(events)
}

type InvokeArgs = (String, Value, Option<Value>, Option<String>, Option<String>);

/// 业务错误可在 Lua 中直接分支处理。VM 和返回值转换异常仍向上抛出。
pub(super) fn sdk_result(lua: &Lua, result: Response) -> mlua::Result<(Value, Option<Table>)> {
    match result {
        Ok(value) => Ok((json_to_lua(lua, &value, 0)?, None)),
        Err(error) => {
            let detail = lua.create_table()?;
            let code = match error {
                CapabilityDispatchError::Denied(reason) => {
                    detail.set("reason", reason.as_str())?;
                    "denied"
                }
                CapabilityDispatchError::InvalidRequest(_) => "invalid_request",
                CapabilityDispatchError::Unavailable(_) => "unavailable",
                CapabilityDispatchError::Failed(_) => "failed",
            };
            detail.set("code", code)?;
            detail.set("message", error.to_string())?;
            Ok((Value::Nil, Some(detail)))
        }
    }
}

fn parse_scope(value: Option<Value>) -> mlua::Result<Option<ScopeBinding>> {
    let Some(Value::Table(table)) = value else {
        return Ok(None);
    };
    let kind: String = table.get("kind")?;
    let value: String = table.get("value")?;
    let kind = match kind.as_str() {
        "plugin_data" => ScopeKind::PluginData,
        "plugin_bundle" => ScopeKind::PluginBundle,
        "server_instance" => ScopeKind::ServerInstance,
        "app_global" => ScopeKind::AppGlobal,
        "network_origin" => ScopeKind::NetworkOrigin,
        "ui_extension" => ScopeKind::UiExtension,
        "host_element" => ScopeKind::HostElement,
        "market_artifact" => ScopeKind::MarketArtifact,
        "approved_executable" => ScopeKind::ApprovedExecutable,
        _ => return Err(mlua::Error::runtime("plugin capability scope kind is invalid")),
    };
    ScopeBinding::new(kind, value)
        .map(Some)
        .map_err(|error| mlua::Error::runtime(error.to_string()))
}

#[cfg(test)]
mod tests;
