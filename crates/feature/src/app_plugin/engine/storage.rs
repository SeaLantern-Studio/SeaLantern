use std::collections::BTreeMap;
use std::sync::Arc;

use mlua::{Lua, Table, Value};
use sealantern_core::app_plugin::{CapabilityDispatchError, ScopeBinding, ScopeKind};
use serde_json::{Value as JsonValue, json};

use super::sdk::{Bridge, sdk_result};

const MAX_DEPTH: usize = 64;

pub(super) fn install(lua: &Lua, sl: &Table, bridge: Arc<Bridge>) -> mlua::Result<()> {
    let storage = lua.create_table()?;
    for (op, capability) in [
        ("get", "plugin.storage.read"),
        ("keys", "plugin.storage.read"),
        ("set", "plugin.storage.write"),
        ("remove", "plugin.storage.write"),
    ] {
        let host = bridge.clone();
        storage.set(
            op,
            lua.create_function(move |lua, (key, value): (Value, Value)| {
                let result = storage_payload(op, key, value).and_then(|payload| {
                    let owner = ScopeBinding::new(ScopeKind::PluginData, &host.manifest.id)
                        .map_err(|_| {
                            CapabilityDispatchError::InvalidRequest("plugin data scope")
                        })?;
                    host.invoke(capability, payload, Some(owner), None, None)
                });
                sdk_result(lua, result)
            })?,
        )?;
    }
    sl.set("storage", storage)
}

fn storage_payload(
    op: &str,
    key: Value,
    value: Value,
) -> Result<JsonValue, CapabilityDispatchError> {
    let mut request = json!({"op":op});
    if op != "keys" {
        let Value::String(key) = key else {
            return Err(CapabilityDispatchError::InvalidRequest("storage key"));
        };
        request["key"] = JsonValue::String(
            key.to_str()
                .map_err(|_| CapabilityDispatchError::InvalidRequest("storage key"))?
                .to_string(),
        );
    }
    if op == "set" {
        if value.is_nil() {
            return Err(CapabilityDispatchError::InvalidRequest("use remove to delete a key"));
        }
        request["value"] = lua_to_json(&value)
            .map_err(|_| CapabilityDispatchError::InvalidRequest("storage value"))?;
    }
    Ok(request)
}

// 限制共享子表展开后的总开销，避免只限制 Lua 堆和序列化深度。
pub(super) fn lua_to_json(value: &Value) -> mlua::Result<JsonValue> {
    let mut remaining = 1024 * 1024;
    convert(value, 0, &mut remaining)
}

fn charge(remaining: &mut usize, cost: usize) -> mlua::Result<()> {
    *remaining = remaining
        .checked_sub(cost)
        .ok_or_else(|| mlua::Error::runtime("plugin payload too large"))?;
    Ok(())
}

fn convert(value: &Value, depth: usize, remaining: &mut usize) -> mlua::Result<JsonValue> {
    charge(remaining, 8)?;
    if let Value::String(text) = value {
        charge(remaining, text.as_bytes().len())?;
    }
    if depth >= MAX_DEPTH {
        return Err(mlua::Error::runtime("storage value exceeds the 64-level nesting limit"));
    }
    match value {
        Value::Nil => Ok(JsonValue::Null),
        Value::Boolean(value) => Ok(JsonValue::Bool(*value)),
        Value::Integer(value) => Ok(JsonValue::Number((*value).into())),
        Value::Number(value) => serde_json::Number::from_f64(*value)
            .map(JsonValue::Number)
            .ok_or_else(|| mlua::Error::runtime("storage does not support non-finite numbers")),
        Value::String(value) => Ok(JsonValue::String(
            value
                .to_str()
                .map_err(|error| {
                    mlua::Error::runtime(format!("storage string is not UTF-8: {error}"))
                })?
                .to_owned(),
        )),
        Value::Table(table) => {
            let mut array_entries = BTreeMap::new();
            let mut object = serde_json::Map::new();
            for pair in table.pairs::<Value, Value>() {
                let (key, value) = pair?;
                match key {
                    Value::String(key) => {
                        if !array_entries.is_empty() {
                            return Err(mlua::Error::runtime(
                                "storage tables cannot mix array and object keys",
                            ));
                        }
                        charge(remaining, key.as_bytes().len())?;
                        object.insert(
                            key.to_str()
                                .map_err(|error| {
                                    mlua::Error::runtime(format!(
                                        "storage object key is not UTF-8: {error}"
                                    ))
                                })?
                                .to_owned(),
                            convert(&value, depth + 1, remaining)?,
                        );
                    }
                    Value::Integer(index) if index > 0 => {
                        if !object.is_empty() {
                            return Err(mlua::Error::runtime(
                                "storage tables cannot mix array and object keys",
                            ));
                        }
                        array_entries
                            .insert(index as usize, convert(&value, depth + 1, remaining)?);
                    }
                    Value::Integer(_) => {
                        return Err(mlua::Error::runtime(
                            "storage arrays must use positive Lua indexes",
                        ));
                    }
                    key => {
                        return Err(mlua::Error::runtime(format!(
                            "storage does not support {} table keys",
                            key.type_name()
                        )));
                    }
                }
            }

            if !object.is_empty() || array_entries.is_empty() {
                return Ok(JsonValue::Object(object));
            }

            let expected_length = array_entries
                .last_key_value()
                .map(|(index, _)| *index)
                .expect("non-empty map has a last key");
            if array_entries.len() != expected_length {
                return Err(mlua::Error::runtime(
                    "storage arrays must use contiguous Lua indexes starting at 1",
                ));
            }

            Ok(JsonValue::Array(array_entries.into_values().collect()))
        }
        value => Err(mlua::Error::runtime(format!(
            "storage does not support Lua {} values",
            value.type_name()
        ))),
    }
}

pub(super) fn json_to_lua(lua: &Lua, value: &JsonValue, depth: usize) -> mlua::Result<Value> {
    if depth >= MAX_DEPTH {
        return Err(mlua::Error::runtime("stored value exceeds the 64-level nesting limit"));
    }
    match value {
        JsonValue::Null => Ok(Value::Nil),
        JsonValue::Bool(value) => Ok(Value::Boolean(*value)),
        JsonValue::Number(value) => value
            .as_i64()
            .map(Value::Integer)
            .or_else(|| value.as_f64().map(Value::Number))
            .ok_or_else(|| mlua::Error::runtime("stored number cannot be represented in Lua")),
        JsonValue::String(value) => lua.create_string(value).map(Value::String),
        JsonValue::Array(values) => {
            let table = lua.create_table_with_capacity(values.len(), 0)?;
            for (index, value) in values.iter().enumerate() {
                table.set(index + 1, json_to_lua(lua, value, depth + 1)?)?;
            }
            Ok(Value::Table(table))
        }
        JsonValue::Object(values) => {
            let table = lua.create_table_with_capacity(0, values.len())?;
            for (key, value) in values {
                table.set(key.as_str(), json_to_lua(lua, value, depth + 1)?)?;
            }
            Ok(Value::Table(table))
        }
    }
}
