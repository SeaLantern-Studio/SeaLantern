use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use mlua::{Function, Lua, Table, Value};
use sealantern_core::app_plugin::{CapabilityDispatchError, ScopeBinding, ScopeKind};

use super::{Bridge, Response, sdk_result};
use crate::app_plugin::ServerLifecycleEvent;

const STARTED: &str = "server.started";
const STOPPED: &str = "server.stopped";

pub(in crate::app_plugin::engine) struct Events {
    active: Arc<AtomicBool>,
    handlers: Table,
    bridge: Arc<Bridge>,
}

impl Events {
    pub(super) fn install(lua: &Lua, sl: &Table, bridge: Arc<Bridge>) -> mlua::Result<Self> {
        let handlers = lua.create_table()?;
        handlers.set(STARTED, lua.create_table()?)?;
        handlers.set(STOPPED, lua.create_table()?)?;
        let active = Arc::new(AtomicBool::new(false));
        let events = lua.create_table()?;
        let available = active.clone();
        let callbacks = handlers.clone();
        let host = bridge.clone();
        events.set(
            "on",
            lua.create_function(move |lua, (name, id, callback): (String, String, Function)| {
                let Some(topic) = callbacks.raw_get::<Option<Table>>(name)? else {
                    return sdk_result(
                        lua,
                        Err(CapabilityDispatchError::InvalidRequest("event name")),
                    );
                };
                if !available.load(Ordering::Acquire) {
                    return sdk_result(
                        lua,
                        Err(CapabilityDispatchError::Unavailable("server events")),
                    );
                }
                let result = authorize(&host, &id);
                if result.is_ok() {
                    topic.raw_set(id, callback)?;
                }
                sdk_result(lua, result)
            })?,
        )?;
        let callbacks = handlers.clone();
        events.set(
            "off",
            lua.create_function(move |lua, (name, id): (String, String)| {
                let Some(topic) = callbacks.raw_get::<Option<Table>>(name)? else {
                    return sdk_result(
                        lua,
                        Err(CapabilityDispatchError::InvalidRequest("event name")),
                    );
                };
                topic.raw_set(id, Value::Nil)?;
                sdk_result(lua, Ok(true.into()))
            })?,
        )?;
        sl.set("events", events)?;
        Ok(Self { active, handlers, bridge })
    }

    pub(in crate::app_plugin::engine) fn activate(
        &self,
        available: bool,
        server: Option<&str>,
    ) -> mlua::Result<()> {
        *self
            .bridge
            .selected_server
            .lock()
            .map_err(|_| mlua::Error::runtime("server binding lock"))? = server.map(str::to_owned);
        self.active.store(available, Ordering::Release);
        Ok(())
    }

    pub(in crate::app_plugin::engine) fn clear(&self) -> mlua::Result<()> {
        self.activate(false, None)?;
        for name in [STARTED, STOPPED] {
            self.handlers.raw_get::<Table>(name)?.clear()?;
        }
        Ok(())
    }

    pub(in crate::app_plugin::engine) fn deliver(
        &self,
        lua: &Lua,
        event: ServerLifecycleEvent,
        enabled: &AtomicBool,
    ) -> mlua::Result<()> {
        let name = if event.running { STARTED } else { STOPPED };
        let topic = self.handlers.raw_get::<Table>(name)?;
        let Some(callback) = topic.raw_get::<Option<Function>>(event.instance_id.as_str())? else {
            return Ok(());
        };
        // 授权可能在排队期间被撤销。每次交付都由宿主重新判定。
        if authorize(&self.bridge, &event.instance_id).is_err() || !enabled.load(Ordering::Acquire)
        {
            return Ok(());
        }
        let payload = lua.create_table()?;
        payload.set("name", name)?;
        payload.set("server_id", event.instance_id)?;
        callback.call::<()>(payload)
    }
}

fn authorize(bridge: &Bridge, id: &str) -> Response {
    let scope = ScopeBinding::new(ScopeKind::ServerInstance, id)
        .map_err(|_| CapabilityDispatchError::InvalidRequest("server instance id"))?;
    bridge.invoke("server.lifecycle.subscribe", serde_json::Value::Null, Some(scope), None, None)
}
