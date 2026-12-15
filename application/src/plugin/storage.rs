//! 经 dispatcher 授权后访问插件私有 KV。数据库命名空间只取执行主体的插件 ID。

use sealantern_core::app_plugin::CapabilityDispatchError as DispatchError;
use sealantern_infra::persistence::{PersistenceError, SqlValue};
use serde::Deserialize;
use serde_json::Value;

use super::PluginPolicyStore;

const MAX_KEYS: usize = 1_024;
const MAX_VALUE_BYTES: usize = 256 * 1_024;
const MAX_TOTAL_BYTES: usize = 1_024 * 1_024;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Get { key: String },
    Keys {},
    Set { key: String, value: Value },
    Remove { key: String },
}

impl PluginPolicyStore {
    pub(super) async fn storage(
        &self,
        plugin_id: &str,
        capability: &str,
        payload: Value,
    ) -> Result<Value, DispatchError> {
        let operation = serde_json::from_value(payload)
            .map_err(|_| DispatchError::InvalidRequest("storage payload"))?;
        let owner = SqlValue::Text(plugin_id.to_owned());
        match (capability, operation) {
            ("plugin.storage.read", Operation::Get { key }) => {
                validate_key(&key)?;
                let value = self
                    .database
                    .query_one(
                        "SELECT value FROM plugin_storage WHERE plugin_id=?1 AND key=?2",
                        [owner, SqlValue::Text(key)],
                        |row| row.get::<_, String>(0),
                    )
                    .await
                    .map_err(storage_error)?;
                match value {
                    Some(data) => serde_json::from_str(&data)
                        .map_err(|_| DispatchError::Failed("invalid stored JSON")),
                    None => Ok(Value::Null),
                }
            }
            ("plugin.storage.read", Operation::Keys {}) => {
                let keys = self
                    .database
                    .query(
                        "SELECT key FROM plugin_storage WHERE plugin_id=?1 ORDER BY key",
                        [owner],
                        |row| row.get(0).map(Value::String),
                    )
                    .await
                    .map_err(storage_error)?;
                Ok(Value::Array(keys))
            }
            ("plugin.storage.write", Operation::Remove { key }) => {
                validate_key(&key)?;
                self.database
                    .execute(
                        "DELETE FROM plugin_storage WHERE plugin_id=?1 AND key=?2",
                        [owner, SqlValue::Text(key)],
                    )
                    .await
                    .map_err(storage_error)?;
                Ok(Value::Bool(true))
            }
            ("plugin.storage.write", Operation::Set { key, value }) => {
                validate_key(&key)?;
                let data = serde_json::to_string(&value)
                    .map_err(|_| DispatchError::InvalidRequest("storage value"))?;
                if data.len() > MAX_VALUE_BYTES {
                    return Err(DispatchError::InvalidRequest("storage value exceeds 256 KiB"));
                }
                let bytes = key.len() + data.len();
                let key = SqlValue::Text(key);
                let saved = self.database
                    .write("set plugin storage", move |tx| {
                        // BEGIN IMMEDIATE 串行化配额检查和写入。覆盖时排除旧值，按 UTF-8 字节计量。
                        let (count, used): (usize, usize) = tx.query_row(
                            "SELECT count(*), COALESCE(sum(length(CAST(key AS BLOB)) + length(CAST(value AS BLOB))), 0) \
                             FROM plugin_storage WHERE plugin_id=?1 AND key<>?2",
                            [&owner, &key],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )?;
                        if count >= MAX_KEYS || used + bytes > MAX_TOTAL_BYTES {
                            return Ok(false);
                        }
                        tx.execute(
                            "INSERT INTO plugin_storage (plugin_id, key, value) VALUES (?1, ?2, ?3) \
                             ON CONFLICT(plugin_id, key) DO UPDATE SET value=excluded.value",
                            [owner, key, SqlValue::Text(data)],
                        )?;
                        Ok(true)
                    })
                    .await
                    .map_err(storage_error)?;
                if !saved {
                    return Err(DispatchError::InvalidRequest("plugin storage quota exceeded"));
                }
                Ok(Value::Bool(true))
            }
            _ => Err(DispatchError::InvalidRequest("storage operation for capability")),
        }
    }
}

fn validate_key(key: &str) -> Result<(), DispatchError> {
    if key.trim().is_empty() || key.len() > 256 || key.chars().any(char::is_control) {
        return Err(DispatchError::InvalidRequest("storage key"));
    }
    Ok(())
}

fn storage_error(_: PersistenceError) -> DispatchError {
    DispatchError::Failed("plugin storage operation failed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const READ: &str = "plugin.storage.read";
    const WRITE: &str = "plugin.storage.write";

    #[tokio::test]
    async fn values_survive_reopen_and_keys_are_private_and_sorted() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.sqlite");
        let db = PluginPolicyStore::open(&path).await.unwrap();
        let value = json!({"saved": [false, 3, "测试"]});
        for key in ["b", "a"] {
            let set = json!({"op":"set", "key":key, "value":value});
            assert_eq!(db.storage("one", WRITE, set).await.unwrap(), true);
        }
        drop(db);

        let db = PluginPolicyStore::open(&path).await.unwrap();
        let get = json!({"op":"get","key":"a"});
        let keys = json!({"op":"keys"});
        assert_eq!(db.storage("two", READ, get.clone()).await.unwrap(), Value::Null);
        assert_eq!(db.storage("two", READ, keys.clone()).await.unwrap(), json!([]));
        assert_eq!(db.storage("one", READ, get.clone()).await.unwrap(), value);
        assert_eq!(db.storage("one", READ, keys.clone()).await.unwrap(), json!(["a", "b"]));
        db.storage("one", WRITE, json!({"op":"remove","key":"a"}))
            .await
            .unwrap();
        assert_eq!(db.storage("one", READ, get).await.unwrap(), Value::Null);
        assert_eq!(db.storage("one", READ, keys).await.unwrap(), json!(["b"]));
    }

    #[tokio::test]
    async fn rejects_invalid_keys_malformed_payloads_and_mismatched_capabilities() {
        let root = tempfile::tempdir().unwrap();
        let db = PluginPolicyStore::open(root.path().join("state.sqlite"))
            .await
            .unwrap();
        for (cap, payload) in [
            (READ, json!({"op":"set","key":"x","value":"test"})),
            (READ, json!({"op":"remove","key":"x"})),
            (READ, json!({"op":"keys","key":"x"})),
            (READ, json!({"op":"get","key":"x","plugin_id":"other"})),
            (WRITE, json!({"op":"get","key":"x"})),
            (WRITE, json!({"op":"set","key":"x"})),
            (WRITE, json!({"op":"set","key":"x","value":"a".repeat(MAX_VALUE_BYTES-1)})),
            (WRITE, json!({"op":"remove","key":"  "})),
            (WRITE, json!({"op":"remove","key":"a\n"})),
            (READ, json!({"op":"get","key":"测".repeat(86)})),
        ] {
            assert!(matches!(
                db.storage("one", cap, payload).await,
                Err(DispatchError::InvalidRequest(_))
            ));
        }
    }

    #[tokio::test]
    async fn concurrent_writes_share_an_atomic_byte_quota_and_overwrites_release_space() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.sqlite");
        let db = PluginPolicyStore::open(&path).await.unwrap();
        let other = PluginPolicyStore::open(&path).await.unwrap();
        // 每条记录含 3 字节的键和 JSON 引号，恰好占 256 KiB。
        let set = |key: &str| json!({"op":"set","key":key,"value":"x".repeat(MAX_VALUE_BYTES-5)});
        for key in ["一", "二", "三"] {
            db.storage("one", WRITE, set(key)).await.unwrap();
        }
        let (a, b) = tokio::join!(
            db.storage("one", WRITE, set("四")),
            other.storage("one", WRITE, set("五"))
        );
        assert_ne!(a.is_ok(), b.is_ok());
        assert!(matches!(a.and(b), Err(DispatchError::InvalidRequest(_))));
        assert!(
            db.storage(
                "one",
                WRITE,
                json!({"op":"set","key":"一","value":"x".repeat(MAX_VALUE_BYTES-2)})
            )
            .await
            .is_err()
        );
        assert_eq!(
            db.storage("one", READ, json!({"op":"get","key":"一"}))
                .await
                .unwrap(),
            set("一")["value"]
        );
        db.storage("one", WRITE, json!({"op":"set","key":"一","value":0}))
            .await
            .unwrap();
        db.storage("one", WRITE, json!({"op":"set","key":"six","value":1}))
            .await
            .unwrap();
        db.storage("two", WRITE, set("一")).await.unwrap();
    }

    #[tokio::test]
    async fn key_count_limit_still_allows_overwriting_existing_keys() {
        let root = tempfile::tempdir().unwrap();
        let db = PluginPolicyStore::open(root.path().join("state.sqlite"))
            .await
            .unwrap();
        db.database
            .write("fill plugin keys", |tx| {
                for i in 0..MAX_KEYS {
                    tx.execute(
                        "INSERT INTO plugin_storage VALUES ('one',?1,'0')",
                        [i.to_string()],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let set = |key: &str| json!({"op":"set","key":key,"value":1});
        assert!(db.storage("one", WRITE, set("new")).await.is_err());
        db.storage("one", WRITE, set("0")).await.unwrap();
    }
}
