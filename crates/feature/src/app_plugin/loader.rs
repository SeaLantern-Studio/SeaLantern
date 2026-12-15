use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::error::AppPluginError;
use super::manifest::{PLUGIN_API_VERSION, PluginManifest};
use sealantern_core::app_plugin::{ScopeKind, capability};

/// Locates and validates plugin manifests without evaluating plugin code.
pub struct PluginLoader;

impl PluginLoader {
    pub const MANIFEST_FILE_NAME: &'static str = "manifest.json";

    /// Returns a stable digest for every regular file the bundle can expose to its runtime.
    pub fn bundle_fingerprint(plugin_dir: &Path) -> Result<String, AppPluginError> {
        let mut files = Vec::new();
        collect_bundle_files(plugin_dir, plugin_dir, &mut files)?;
        files.sort_by(|(left, _), (right, _)| left.cmp(right));

        let mut hasher = Sha256::new();
        let mut total_bytes = 0u64;
        for (relative_path, path) in files {
            let metadata = fs::metadata(&path).map_err(|error| AppPluginError::Io {
                path: path.clone(),
                message: error.to_string(),
            })?;
            total_bytes = total_bytes
                .checked_add(metadata.len())
                .ok_or_else(|| invalid_bundle_path(&path, "plugin bundle is too large"))?;
            if total_bytes > MAX_BUNDLE_BYTES {
                return Err(invalid_bundle_path(&path, "plugin bundle is too large"));
            }

            hasher.update(relative_path.to_string_lossy().as_bytes());
            hasher.update([0]);
            let mut file = fs::File::open(&path).map_err(|error| AppPluginError::Io {
                path: path.clone(),
                message: error.to_string(),
            })?;
            let mut buffer = [0u8; 8192];
            loop {
                let read = file.read(&mut buffer).map_err(|error| AppPluginError::Io {
                    path: path.clone(),
                    message: error.to_string(),
                })?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
        }
        Ok(format!("{:x}", hasher.finalize()))
    }

    /// Returns immediate child directories that contain a regular manifest file.
    ///
    /// A missing plugin root is treated as an empty installation. No directories,
    /// data files, or Lua state are created during discovery.
    pub fn discover_plugins(plugins_dir: &Path) -> Result<Vec<PathBuf>, AppPluginError> {
        if !plugins_dir.exists() {
            return Ok(Vec::new());
        }

        let entries = fs::read_dir(plugins_dir).map_err(|error| AppPluginError::Io {
            path: plugins_dir.to_path_buf(),
            message: error.to_string(),
        })?;

        let mut plugin_dirs = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| AppPluginError::Io {
                path: plugins_dir.to_path_buf(),
                message: error.to_string(),
            })?;
            let path = entry.path();
            let file_type = entry.file_type().map_err(|error| AppPluginError::Io {
                path: path.clone(),
                message: error.to_string(),
            })?;
            if !file_type.is_dir() {
                continue;
            }

            let manifest_path = path.join(Self::MANIFEST_FILE_NAME);
            match fs::metadata(&manifest_path) {
                Ok(metadata) if metadata.is_file() => plugin_dirs.push(path),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(AppPluginError::Io {
                        path: manifest_path,
                        message: error.to_string(),
                    });
                }
            }
        }

        plugin_dirs.sort();
        Ok(plugin_dirs)
    }

    /// Reads and validates a manifest before the caller can initialize a plugin.
    pub fn load_manifest(plugin_dir: &Path) -> Result<PluginManifest, AppPluginError> {
        let manifest_path = plugin_dir.join(Self::MANIFEST_FILE_NAME);
        let content = fs::read_to_string(&manifest_path).map_err(|error| AppPluginError::Io {
            path: manifest_path.clone(),
            message: error.to_string(),
        })?;

        let value: Value =
            serde_json::from_str(&content).map_err(|error| AppPluginError::MalformedManifest {
                path: manifest_path.clone(),
                message: error.to_string(),
            })?;
        let object = value
            .as_object()
            .ok_or_else(|| AppPluginError::MalformedManifest {
                path: manifest_path.clone(),
                message: "manifest root must be a JSON object".to_string(),
            })?;

        Self::validate_api_version(object, &manifest_path)?;
        if object.contains_key("permissions") {
            return Err(AppPluginError::InvalidManifest {
                message: "field 'permissions' was removed in plugin API v2; use structured 'capabilities' declarations".to_string(),
            });
        }
        let selects_server = Self::validate_capability_declarations(object, &manifest_path)?;
        // serde 还接受按位置排列的结构体数组和对象形式的枚举。UI 只允许对象面板和字符串插槽。
        if let Some(Value::Array(panels)) = object.get("ui") {
            if panels.iter().any(|panel| !panel["slot"].is_string()) {
                return Err(AppPluginError::InvalidManifest {
                    message: "field 'ui' must contain panel objects with a string slot".to_owned(),
                });
            }
            if selects_server && panels.iter().any(|panel| panel.get("serverId").is_some()) {
                return Err(AppPluginError::InvalidManifest {
                    message: "dynamic server panels must omit serverId".to_owned(),
                });
            }
        }

        // 从原始 JSON 反序列化，让 serde 能检测重复字段。
        drop(value);
        let manifest: PluginManifest =
            serde_json::from_str(&content).map_err(|error| AppPluginError::MalformedManifest {
                path: manifest_path,
                message: error.to_string(),
            })?;
        Self::validate_manifest(&manifest)?;
        Ok(manifest)
    }

    /// Validates metadata and filesystem constraints after successful parsing.
    pub fn validate_manifest(manifest: &PluginManifest) -> Result<(), AppPluginError> {
        if manifest.api_version < PLUGIN_API_VERSION {
            return Err(AppPluginError::ApiVersionTooOld { found: Some(manifest.api_version) });
        }
        if manifest.api_version > PLUGIN_API_VERSION {
            return Err(AppPluginError::UnsupportedApiVersion {
                found: manifest.api_version,
                supported: PLUGIN_API_VERSION,
            });
        }

        Self::validate_required_field("id", &manifest.id)?;
        Self::validate_required_field("name", &manifest.name)?;
        Self::validate_required_field("version", &manifest.version)?;
        Self::validate_required_field("main", &manifest.main)?;

        if !is_safe_plugin_id(&manifest.id) {
            return Err(AppPluginError::InvalidManifest {
                message: "field 'id' must start with an ASCII lowercase letter or digit and contain only lowercase letters, digits, '.', '-', or '_'".to_string(),
            });
        }

        validate_main_path(&manifest.main)?;
        Self::validate_server_declarations(manifest)?;
        super::ui::validate(manifest)
    }

    fn validate_api_version(
        object: &Map<String, Value>,
        manifest_path: &Path,
    ) -> Result<(), AppPluginError> {
        let version = match object.get("apiVersion") {
            None => return Err(AppPluginError::ApiVersionTooOld { found: None }),
            Some(Value::Number(number)) => number
                .as_u64()
                .and_then(|version| u32::try_from(version).ok())
                .ok_or_else(|| AppPluginError::MalformedManifest {
                    path: manifest_path.to_path_buf(),
                    message: "field 'apiVersion' must be an unsigned 32-bit integer".to_string(),
                })?,
            Some(_) => {
                return Err(AppPluginError::MalformedManifest {
                    path: manifest_path.to_path_buf(),
                    message: "field 'apiVersion' must be an unsigned 32-bit integer".to_string(),
                });
            }
        };

        if version < PLUGIN_API_VERSION {
            Err(AppPluginError::ApiVersionTooOld { found: Some(version) })
        } else if version > PLUGIN_API_VERSION {
            Err(AppPluginError::UnsupportedApiVersion {
                found: version,
                supported: PLUGIN_API_VERSION,
            })
        } else {
            Ok(())
        }
    }

    fn validate_capability_declarations(
        object: &Map<String, Value>,
        manifest_path: &Path,
    ) -> Result<bool, AppPluginError> {
        let Some(value) = object.get("capabilities") else {
            return Ok(false);
        };
        let capabilities = value
            .as_array()
            .ok_or_else(|| AppPluginError::MalformedManifest {
                path: manifest_path.to_path_buf(),
                message: "field 'capabilities' must be an array of objects".to_string(),
            })?;

        let mut selects_server = false;
        for capability_declaration in capabilities {
            let id = capability_declaration
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| AppPluginError::MalformedManifest {
                    path: manifest_path.to_path_buf(),
                    message: "each capability declaration requires a string 'id'".to_string(),
                })?;
            if capability(id).is_none() {
                return Err(AppPluginError::UnsupportedCapability { capability: id.to_string() });
            }
            // Option 会把 JSON null 和缺失字段都解析成 None，先按原始字段检查互斥性。
            if let Some(kind) = capability_declaration.get("scopeKind") {
                if !kind.is_string() || capability_declaration.get("scope").is_some() {
                    return Err(AppPluginError::InvalidManifest {
                        message: format!("'{id}' requires a string scopeKind without scope"),
                    });
                }
                selects_server = true;
            }
        }
        Ok(selects_server)
    }

    fn validate_server_declarations(manifest: &PluginManifest) -> Result<(), AppPluginError> {
        let mut selected = HashSet::new();
        let mut fixed_server = false;
        for entry in &manifest.capabilities {
            if let Some(kind) = entry.scope_kind {
                if kind != ScopeKind::ServerInstance
                    || entry.scope.is_some()
                    || !entry.supports_selected_server()
                {
                    return Err(AppPluginError::InvalidManifest {
                        message: format!("unsupported scopeKind for '{}'", entry.id),
                    });
                }
                if !selected.insert(&entry.id) {
                    return Err(AppPluginError::InvalidManifest {
                        message: format!("duplicate dynamic capability '{}'", entry.id),
                    });
                }
            } else {
                // 同时检查目录与清单，防止把缺失 scope 的服务器能力或错配的资源混入动态模式。
                fixed_server |= capability(&entry.id).and_then(|item| item.scope)
                    == Some(ScopeKind::ServerInstance)
                    || entry
                        .scope
                        .as_ref()
                        .is_some_and(|scope| scope.kind == ScopeKind::ServerInstance);
            }
        }
        if fixed_server && !selected.is_empty() {
            return Err(AppPluginError::InvalidManifest {
                message: "dynamic and fixed server declarations cannot be combined".to_owned(),
            });
        }
        Ok(())
    }

    fn validate_required_field(field: &str, value: &str) -> Result<(), AppPluginError> {
        if value.trim().is_empty() {
            return Err(AppPluginError::InvalidManifest {
                message: format!("field '{field}' must not be empty"),
            });
        }
        Ok(())
    }
}

const MAX_BUNDLE_FILES: usize = 1_024;
const MAX_BUNDLE_BYTES: u64 = 32 * 1024 * 1024;

fn collect_bundle_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), AppPluginError> {
    for entry in fs::read_dir(directory).map_err(|error| AppPluginError::Io {
        path: directory.to_path_buf(),
        message: error.to_string(),
    })? {
        let entry = entry.map_err(|error| AppPluginError::Io {
            path: directory.to_path_buf(),
            message: error.to_string(),
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|error| AppPluginError::Io {
            path: path.clone(),
            message: error.to_string(),
        })?;
        if file_type.is_symlink() {
            return Err(invalid_bundle_path(&path, "plugin bundle must not contain symlinks"));
        }
        if file_type.is_dir() {
            collect_bundle_files(root, &path, files)?;
        } else if file_type.is_file() {
            if files.len() >= MAX_BUNDLE_FILES {
                return Err(invalid_bundle_path(&path, "plugin bundle contains too many files"));
            }
            let relative_path = path.strip_prefix(root).map_err(|_| {
                invalid_bundle_path(&path, "plugin bundle path is outside its root")
            })?;
            files.push((relative_path.to_path_buf(), path));
        } else {
            return Err(invalid_bundle_path(
                &path,
                "plugin bundle must contain only regular files and directories",
            ));
        }
    }
    Ok(())
}

fn invalid_bundle_path(path: &Path, message: &str) -> AppPluginError {
    AppPluginError::InvalidPath {
        path: path.to_path_buf(),
        message: message.to_owned(),
    }
}

fn is_safe_plugin_id(id: &str) -> bool {
    let mut chars = id.bytes();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    chars.all(|character| {
        character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || matches!(character, b'.' | b'-' | b'_')
    })
}

fn validate_main_path(main: &str) -> Result<(), AppPluginError> {
    let path = Path::new(main);
    let invalid = path.is_absolute()
        || path.components().any(|component| {
            matches!(component, Component::ParentDir | Component::RootDir | Component::Prefix(_))
        });

    if invalid {
        return Err(AppPluginError::InvalidPath {
            path: PathBuf::from(main),
            message: "main script must be a relative path without '..'".to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::PluginLoader;
    use crate::app_plugin::error::AppPluginError;
    use crate::app_plugin::manifest::PLUGIN_API_VERSION;

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("sealantern-app-plugin-loader-{}-{sequence}", std::process::id()));
            fs::create_dir_all(&path).expect("test directory should be created");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_manifest(root: &Path, plugin_name: &str, manifest: &str) -> PathBuf {
        let plugin_dir = root.join(plugin_name);
        fs::create_dir_all(&plugin_dir).expect("plugin directory should be created");
        fs::write(plugin_dir.join(PluginLoader::MANIFEST_FILE_NAME), manifest)
            .expect("manifest should be written");
        plugin_dir
    }

    fn valid_manifest() -> String {
        format!(
            r#"{{
                "apiVersion": {PLUGIN_API_VERSION},
                "id": "example.plugin",
                "name": "Example Plugin",
                "version": "1.0.0",
                "main": "main.lua",
                "capabilities": [{{"id": "plugin.log.emit"}}, {{"id": "plugin.storage.read"}}]
            }}"#
        )
    }

    #[test]
    fn dynamic_server_scopes_reject_ambiguous_or_ineligible_declarations() {
        use serde_json::{Value, json};
        let root = TestDirectory::new();
        let mut manifest: Value = serde_json::from_str(&valid_manifest()).unwrap();
        let dynamic = json!({"id":"server.status.read","scopeKind":"server_instance"});
        let scope = json!({"kind":"server_instance","value":"server-a"});
        for capabilities in [
            json!([{"id":"server.status.read","scopeKind":null}]),
            json!([{"id":"server.status.read","scopeKind":{"server_instance":null}}]),
            json!([{"id":"server.status.read","scopeKind":"unknown"}]),
            json!([{"id":"server.status.read","scopeKind":"plugin_data"}]),
            json!([{"id":"server.status.read","scopeKind":"server_instance","scope":null}]),
            json!([{"id":"server.status.read","scopeKind":"server_instance","scope":scope}]),
            json!([{"id":"server.console.send","scopeKind":"server_instance"}]),
            json!([{"id":"market.search","scopeKind":"server_instance"}]),
            json!([dynamic, dynamic]),
            json!([dynamic, {"id":"server.lifecycle.subscribe","scope":scope}]),
            json!([{"id":"server.metrics.read"},dynamic]),
            json!([dynamic, {"id":"plugin.log.emit","scope":scope}]),
        ] {
            manifest["capabilities"] = capabilities;
            let dir = write_manifest(root.path(), "dynamic", &manifest.to_string());
            assert!(PluginLoader::load_manifest(&dir).is_err(), "{manifest}");
        }
    }

    #[test]
    fn rejects_repeated_ui_fields_before_loading_a_script() {
        let root = TestDirectory::new();
        let manifest = valid_manifest()
            .replace(r#""main": "main.lua""#, r#""main": "main.lua", "ui": [], "ui": []"#);
        let dir = write_manifest(root.path(), "duplicate-ui", &manifest);
        assert!(matches!(
            PluginLoader::load_manifest(&dir),
            Err(AppPluginError::MalformedManifest { .. })
        ));
    }

    #[test]
    fn bundle_fingerprint_changes_when_bundle_content_changes() {
        let root = TestDirectory::new();
        let plugin_dir = write_manifest(root.path(), "fingerprint", &valid_manifest());
        fs::write(plugin_dir.join("main.lua"), "return 'first'").expect("script should be written");
        let first = PluginLoader::bundle_fingerprint(&plugin_dir)
            .expect("bundle fingerprint should be calculated");

        fs::write(plugin_dir.join("main.lua"), "return 'second'")
            .expect("script should be updated");
        let second = PluginLoader::bundle_fingerprint(&plugin_dir)
            .expect("bundle fingerprint should be recalculated");

        assert_ne!(first, second);
    }

    #[test]
    fn discovery_returns_only_directories_with_manifest_files() {
        let root = TestDirectory::new();
        let expected = write_manifest(root.path(), "plugin-a", &valid_manifest());
        fs::create_dir_all(root.path().join("empty")).expect("empty directory should be created");
        fs::write(root.path().join("file.txt"), "not a plugin").expect("file should be written");

        let discovered =
            PluginLoader::discover_plugins(root.path()).expect("discovery should work");

        assert_eq!(discovered, vec![expected]);
    }

    #[test]
    fn missing_or_old_api_is_rejected_before_other_manifest_validation() {
        let root = TestDirectory::new();
        let plugin_dir = write_manifest(
            root.path(),
            "legacy",
            r#"{
                "id": "",
                "name": "",
                "version": "",
                "main": "../old.lua",
                "capabilities": [{"id": "network.request"}]
            }"#,
        );

        let error =
            PluginLoader::load_manifest(&plugin_dir).expect_err("legacy API must be rejected");

        assert!(matches!(error, AppPluginError::ApiVersionTooOld { found: None }));
        assert_eq!(error.to_string(), "版本过旧");
    }

    #[test]
    fn future_api_is_rejected_before_script_evaluation() {
        let root = TestDirectory::new();
        let plugin_dir = write_manifest(
            root.path(),
            "future",
            r#"{
                "apiVersion": 3,
                "id": "future.plugin",
                "name": "Future Plugin",
                "version": "1.0.0",
                "main": "main.lua"
            }"#,
        );

        let error =
            PluginLoader::load_manifest(&plugin_dir).expect_err("future API must be rejected");

        assert!(matches!(
            error,
            AppPluginError::UnsupportedApiVersion { found: 3, supported: PLUGIN_API_VERSION }
        ));
    }

    #[test]
    fn unknown_capability_has_a_capability_error() {
        let root = TestDirectory::new();
        let plugin_dir = write_manifest(
            root.path(),
            "unsupported-capability",
            r#"{
                "apiVersion": 2,
                "id": "example.plugin",
                "name": "Example Plugin",
                "version": "1.0.0",
                "main": "main.lua",
                "capabilities": [{"id": "network.request"}]
            }"#,
        );

        let error =
            PluginLoader::load_manifest(&plugin_dir).expect_err("unsupported permission must fail");

        assert!(matches!(
            error,
            AppPluginError::UnsupportedCapability { ref capability } if capability == "network.request"
        ));
    }

    #[test]
    fn main_path_cannot_escape_plugin_directory() {
        let root = TestDirectory::new();
        let plugin_dir = write_manifest(
            root.path(),
            "unsafe-main",
            r#"{
                "apiVersion": 2,
                "id": "example.plugin",
                "name": "Example Plugin",
                "version": "1.0.0",
                "main": "../main.lua"
            }"#,
        );

        let error = PluginLoader::load_manifest(&plugin_dir).expect_err("unsafe main must fail");

        assert!(matches!(error, AppPluginError::InvalidPath { .. }));
    }

    #[test]
    fn valid_manifest_returns_typed_capabilities() {
        let root = TestDirectory::new();
        let plugin_dir = write_manifest(root.path(), "valid", &valid_manifest());

        let manifest = PluginLoader::load_manifest(&plugin_dir).expect("manifest should load");

        assert_eq!(manifest.capabilities.len(), 2);
        assert_eq!(manifest.capabilities[0].id, "plugin.log.emit");
    }

    #[test]
    fn legacy_permissions_field_has_actionable_migration_error() {
        let root = TestDirectory::new();
        let plugin_dir = write_manifest(
            root.path(),
            "legacy-permissions",
            r#"{
                "apiVersion": 2,
                "id": "example.plugin",
                "name": "Example Plugin",
                "version": "1.0.0",
                "main": "main.lua",
                "permissions": ["log"]
            }"#,
        );

        let error = PluginLoader::load_manifest(&plugin_dir)
            .expect_err("legacy permissions must be rejected");

        assert!(error.to_string().contains("use structured 'capabilities'"));
    }
}
