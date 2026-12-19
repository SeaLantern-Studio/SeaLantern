//! 应用设置管理器。
//!
//! 管理 `AppSettings` 的加载、保存、分组 diff 和部分更新。
//! 底层复用 `infra::persistence::config::ConfigFile` 实现原子写入。
//!
//! 数据安全策略：
//! - 加载时自动检测旧版嵌套配置格式（v1：`{ version, preferences: {...} }`），
//!   在文件锁保护下迁移，迁移前备份旧文件；
//! - 配置文件损坏时备份隔离原文件，再以默认配置启动，不阻断应用；
//! - 版本升级前强制备份，并通过分步迁移链逐版本升级；
//! - `update`/`update_partial`/`reset` 持久化失败时回滚内存状态。

use std::path::{Path, PathBuf};

use sealantern_infra::fs::{DataLimit, FileLock, FsError, read_string_limited, write_atomic};
use sealantern_infra::persistence::config::ConfigFile;
use sealantern_infra::persistence::config::UpdatePersistedError;
use sealantern_infra::persistence::process_lock_registry;
use sealantern_infra::platform::AppLayout;
use serde::Deserialize;
use tokio::sync::OwnedRwLockWriteGuard;

use super::SettingsError;
use crate::models::{
    AppPreferences, AppSettings, CURRENT_CONFIG_VERSION, InstanceRegistrySection, JavaInfo,
    PartialAppPreferences, UpdateResult,
};
use crate::observability;

/// 配置文件读取上限：最大 10 MiB。
const CONFIG_READ_LIMIT: DataLimit = DataLimit::new(10 * 1024 * 1024);

/// SeaLantern 应用设置文件名。
const SETTINGS_FILE_NAME: &str = "settings.json";

/// 早期版本使用过的设置文件名，仅在升级时一次性重命名。
const LEGACY_SETTINGS_FILE_NAME: &str = "sea_lantern_settings.json";

/// 把旧文件名迁移为新文件名。
///
/// 仅在新文件不存在、旧文件存在时执行 `rename`；这是文件重命名而非
/// 配置迁移，不涉及实例数据。重命名失败直接返回错误——静默回落到旧路径
/// 会导致后续写入把偏好存回旧文件并丢失。
///
/// 不加配置锁：`rename` 本身是原子的，并发启动时另一个进程可能已抢先完成
/// 重命名，此时把 `NotFound` 视为「并发迁移已完成」而非错误——加锁反而会因
/// 非阻塞的 `FileLock::try_acquire` 让后到者拿到 `AlreadyLocked` 而失败。
async fn rename_legacy_settings_file(layout: &AppLayout) -> Result<(), FsError> {
    let new_path = layout.config_file(SETTINGS_FILE_NAME);
    let old_path = layout.config_file(LEGACY_SETTINGS_FILE_NAME);

    // 快速路径：新文件已在（无需迁移）或旧文件不在（无迁移源）。
    if tokio::fs::metadata(&new_path).await.is_ok() {
        return Ok(());
    }
    if !tokio::fs::try_exists(&old_path).await.unwrap_or(false) {
        return Ok(());
    }

    // 直接重命名；并发进程抢先完成时源文件已消失，`NotFound` 视为成功。
    match tokio::fs::rename(&old_path, &new_path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(FsError::Io {
            operation: "rename legacy settings file",
            path: new_path,
            source: e,
        }),
    }
}

/// 解析本机默认布局；设置文件名重命名与加载共用同一布局来源。
fn default_settings_layout() -> AppLayout {
    AppLayout::native(None)
}

/// 旧版嵌套配置格式（v1：`{ version, preferences: {...} }`）。
///
/// 仅用于启动迁移检测，不属于新配置结构的一部分。
#[derive(Debug, Deserialize)]
struct LegacyAppConfig {
    #[serde(default)]
    preferences: LegacyPreferences,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyPreferences {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    developer_mode: Option<bool>,
}

/// 配置文件访问锁守卫（进程内异步锁 + 跨进程文件锁）。
///
/// 与 `infra::persistence::config` 内部的锁保持一致，
/// 供 legacy 迁移等需要绕过 `ConfigFile` 直接读写的路径使用。
struct ConfigLockGuard {
    _file_lock: FileLock,
    _process_guard: OwnedRwLockWriteGuard<()>,
}

/// 应用设置管理器
pub struct SettingsManager {
    inner: ConfigFile<AppSettings>,
    path: PathBuf,
}

impl SettingsManager {
    /// 从 SeaLantern 默认配置位置加载或创建设置文件。
    ///
    /// 默认路径、文件名和持久化策略均由配置模块统一管理；调用方无需了解
    /// 配置文件在不同运行环境中的具体位置。
    pub async fn load_default() -> Result<Self, SettingsError> {
        let layout = default_settings_layout();
        rename_legacy_settings_file(&layout).await?;
        Self::load(layout.config_file(SETTINGS_FILE_NAME)).await
    }

    /// 加载或创建设置文件，检测版本号并执行迁移。
    ///
    /// 处理顺序：
    /// 1. 旧版嵌套 `preferences` 格式迁移（文件锁保护，迁移前备份）；
    /// 2. 文件不存在 → 创建默认配置；
    /// 3. 文件损坏 → 备份隔离原文件，恢复默认配置并告警；
    /// 4. 版本落后 → 备份后分步升级。
    pub async fn load(path: impl Into<PathBuf>) -> Result<Self, SettingsError> {
        let path = path.into();

        // 旧版嵌套格式检测与迁移（锁内执行，迁移前自动备份旧文件）
        migrate_legacy_format(&path).await?;

        let inner = match ConfigFile::load(&path).await {
            Ok(cf) => cf,
            Err(e) if is_not_found(&e) => {
                // 文件不存在，创建默认配置
                ConfigFile::load_or_create(&path, AppSettings::default()).await?
            }
            Err(e) if is_corrupt(&e) => {
                // 文件内容损坏（非法 JSON / 编码错误 / 超限）：备份隔离后恢复默认。
                // `None` 表示并发进程已抢先隔离，无需重复记录事件。
                if let Some(backup) = quarantine_corrupt_file(&path).await? {
                    observability::config_settings_corrupt_recovered(&path, &backup);
                }
                ConfigFile::load_or_create(&path, AppSettings::default()).await?
            }
            Err(e) => {
                // 锁冲突、IO 错误等：直接传播，不能把用户配置当损坏隔离
                return Err(e.into());
            }
        };

        let mut mgr = Self { inner, path: path.clone() };

        // 版本迁移：分步升级，迁移前备份
        let version = mgr.inner.get().config_version;
        if version > CURRENT_CONFIG_VERSION {
            return Err(SettingsError::invalid_input(
                "config_version",
                format!(
                    "unsupported future config version {version}; current version is {CURRENT_CONFIG_VERSION}"
                ),
            ));
        }
        if version < CURRENT_CONFIG_VERSION {
            let mut upgraded_from = None;
            let updated = ConfigFile::try_update_persisted_if_changed_with_backup(
                &path,
                AppSettings::default(),
                true,
                |settings| {
                    let from_version = settings.config_version;
                    if from_version > CURRENT_CONFIG_VERSION {
                        return Err(SettingsError::invalid_input(
                            "config_version",
                            format!(
                                "unsupported future config version {from_version}; current version is {CURRENT_CONFIG_VERSION}"
                            ),
                        ));
                    }
                    if from_version < CURRENT_CONFIG_VERSION {
                        upgrade_settings(settings, from_version);
                        settings.validate()?;
                        upgraded_from = Some(from_version);
                        Ok(true)
                    } else {
                        settings.validate()?;
                        Ok(false)
                    }
                },
            )
            .await;
            let (settings, backup) = match updated {
                Ok(result) => result,
                Err(UpdatePersistedError::Storage(error)) => return Err(error.into()),
                Err(UpdatePersistedError::Update(error)) => return Err(error),
            };
            mgr.inner.set(settings);
            if let (Some(from_version), Some(backup)) = (upgraded_from, backup) {
                observability::config_settings_version_upgraded(
                    &path,
                    from_version,
                    CURRENT_CONFIG_VERSION,
                    &backup,
                );
            }
        } else {
            mgr.inner.get().validate()?;
        }

        observability::config_settings_loaded(&path, mgr.inner.get().config_version);

        Ok(mgr)
    }

    /// 获取当前设置的只读引用
    pub fn get(&self) -> &AppSettings {
        self.inner.get()
    }

    /// 在配置文件锁内重新载入最新状态，不写盘。
    ///
    /// 多个宿主进程可共享同一个 settings.json；读取前刷新可避免本进程把旧内存
    /// 快照当成当前文件状态。文件暂时不可读（被删除、替换成目录、锁冲突等）时
    /// 保留内存快照并继续，读取路径不应因刷新失败而不可用；真正写入时由
    /// `transact` 重新做版本门禁与错误上报。
    pub async fn refresh(&mut self) -> Result<(), SettingsError> {
        // 文件暂时不存在（外部删除/移动）时保留内存状态，不能把默认值当成
        // 用户配置发布出去；下一次写入会重新创建文件。
        if !tokio::fs::try_exists(&self.path).await.unwrap_or(false) {
            return Ok(());
        }
        let updated = ConfigFile::try_update_persisted_if_changed(
            &self.path,
            AppSettings::default(),
            false,
            |settings| {
                if settings.config_version != CURRENT_CONFIG_VERSION {
                    return Err(SettingsError::invalid_input(
                        "config_version",
                        format!(
                            "settings file version {} does not match current version {}",
                            settings.config_version, CURRENT_CONFIG_VERSION
                        ),
                    ));
                }
                settings.validate()?;
                Ok::<bool, SettingsError>(false)
            },
        )
        .await;
        let updated = match updated {
            Ok(settings) => settings,
            Err(UpdatePersistedError::Storage(error)) => {
                tracing::warn!(
                    target: "sealantern.feature.settings",
                    path = %self.path.display(),
                    error = %error,
                    "settings refresh skipped; keeping in-memory snapshot"
                );
                return Ok(());
            }
            Err(UpdatePersistedError::Update(error)) => return Err(error),
        };
        self.inner.set(updated);
        Ok(())
    }

    /// 由当前设置文件推导应用目录布局。
    ///
    /// 主配置目录取设置文件所在目录；主资源目录取
    /// `registry.main_resource_dir`（`None` 时与配置目录同址）。
    /// `AppLayout` 是纯数据、每次现构造，因此 `update_registry` 改动
    /// 资源目录后调用方立即看到最新值，无需缓存失效处理。
    pub fn layout(&self) -> AppLayout {
        let config_dir = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        AppLayout::new(config_dir, self.inner.get().registry.main_resource_dir.clone())
    }

    /// 从同一份已提交的内存快照获取布局与注册表，供实例发现使用。
    pub fn layout_and_registry(&self) -> (AppLayout, InstanceRegistrySection) {
        let settings = self.inner.get();
        let config_dir = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        (
            AppLayout::new(config_dir, settings.registry.main_resource_dir.clone()),
            settings.registry.clone(),
        )
    }

    /// 在单个文件锁内更新实例注册表分区并持久化。
    ///
    /// 与偏好字段共用同一份文件与锁，但只触碰 `registry`：调用方改偏好
    /// （`update_partial`）与本方法改注册表因此不会互相覆盖。
    ///
    /// `update` 在磁盘最新值上执行，返回是否需要写回；需要写回时在落盘前
    /// 校验注册表分区（空路径、空标识、重复条目会被拒绝），校验失败则
    /// 磁盘与内存均保持不变。即使无需写回也返回锁内加载的最新注册表，
    /// 供调用方同步内存快照。
    pub async fn update_registry(
        &mut self,
        update: impl FnOnce(&mut InstanceRegistrySection) -> bool + Send,
    ) -> Result<InstanceRegistrySection, SettingsError> {
        self.update_registry_with_layout(|_, registry| Ok(update(registry)))
            .await
            .map(|(_, registry)| registry)
    }

    /// 在文件事务内以磁盘最新注册表推导布局并修改名单。
    ///
    /// 闭包只做内存操作；目录扫描等 I/O 必须在调用本方法前完成。
    pub async fn update_registry_with_layout<T: Send>(
        &mut self,
        update: impl FnOnce(&AppLayout, &mut InstanceRegistrySection) -> Result<T, SettingsError> + Send,
    ) -> Result<(T, InstanceRegistrySection), SettingsError> {
        let config_dir = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let mut result = None;
        let mut changed = false;
        let updated = self
            .transact(|settings| {
                let layout =
                    AppLayout::new(config_dir.clone(), settings.registry.main_resource_dir.clone());
                let before = settings.registry.clone();
                let value = update(&layout, &mut settings.registry)?;
                settings.registry.validate()?;
                changed = before != settings.registry;
                result = Some(value);
                Ok(changed)
            })
            .await?;
        let value = result.ok_or_else(|| {
            SettingsError::invalid_input("registry", "registry update produced no result")
        })?;
        if changed {
            observability::config_settings_updated(
                &self.path,
                &[crate::models::SettingsGroup::Registry],
            );
        }
        Ok((value, updated.registry))
    }

    /// 锁内重读并更新完整持久化对象。
    ///
    /// 回调仅负责修改锁内最新值并返回是否需要写盘；版本门禁由本方法统一执行。
    async fn transact(
        &mut self,
        update: impl FnOnce(&mut AppSettings) -> Result<bool, SettingsError>,
    ) -> Result<AppSettings, SettingsError> {
        let updated = ConfigFile::try_update_persisted_if_changed(
            &self.path,
            AppSettings::default(),
            false,
            |settings| {
                if settings.config_version != CURRENT_CONFIG_VERSION {
                    return Err(SettingsError::invalid_input(
                        "config_version",
                        format!(
                            "settings file version {} does not match current version {}",
                            settings.config_version, CURRENT_CONFIG_VERSION
                        ),
                    ));
                }
                update(settings)
            },
        )
        .await;

        let updated = match updated {
            Ok(settings) => settings,
            Err(UpdatePersistedError::Storage(error)) => return Err(error.into()),
            Err(UpdatePersistedError::Update(error)) => return Err(error),
        };
        self.inner.set(updated.clone());
        Ok(updated)
    }

    /// 记录用户已关闭旧版实例配置迁移提示。
    ///
    /// 与偏好/注册表写入共用文件事务：锁内重读磁盘、校验版本，只修改这一个
    /// 布尔字段，不会覆盖其他进程对偏好或注册表的并发修改。幂等：已为
    /// `true` 时不写盘。
    pub async fn update_legacy_migration_dismissed(
        &mut self,
        dismissed: bool,
    ) -> Result<bool, SettingsError> {
        if !dismissed {
            return Ok(false);
        }
        let mut changed = false;
        self.transact(|settings| {
            if settings.legacy_migration_dismissed {
                return Ok(false);
            }
            settings.legacy_migration_dismissed = true;
            changed = true;
            Ok(true)
        })
        .await?;
        Ok(changed)
    }

    /// 更新持久化的 Java 检测结果。
    ///
    /// Java 信息通过设置文件统一保存，旧缓存缺失置信度字段时由 serde
    /// 使用 0 补齐，并在配置版本升级时通过现有备份和原子写入流程保存。
    pub async fn update_java_cache(
        &mut self,
        installations: Vec<JavaInfo>,
    ) -> Result<UpdateResult, SettingsError> {
        let partial = PartialAppPreferences {
            cached_java_list: Some(installations),
            ..PartialAppPreferences::default()
        };
        self.update_partial(partial).await
    }

    /// 全量替换设置并持久化
    /// 持久化失败时回滚内存状态
    pub async fn update(&mut self, new: AppSettings) -> Result<UpdateResult, SettingsError> {
        self.replace_preferences(new.preferences()).await
    }

    /// 替换基础偏好；持久化文件中的 registry 与版本号保持不变。
    pub async fn replace_preferences(
        &mut self,
        preferences: AppPreferences,
    ) -> Result<UpdateResult, SettingsError> {
        preferences.validate()?;
        let mut changed_groups = Vec::new();
        let updated = self
            .transact(|current| {
                let previous_preferences = current.preferences();
                if previous_preferences == preferences {
                    changed_groups.clear();
                    return Ok(false);
                }
                preferences.apply_to(current);
                current.validate_preferences()?;
                changed_groups = previous_preferences.changed_groups(&preferences);
                Ok(true)
            })
            .await?;
        if !changed_groups.is_empty() {
            observability::config_settings_updated(&self.path, &changed_groups);
        }
        Ok(UpdateResult {
            settings: updated.preferences(),
            changed_groups,
        })
    }

    /// 部分更新（只传需要改的字段）。
    ///
    /// 在单个持久化锁内重新加载磁盘最新值、合并请求并按需写回，避免多个
    /// 管理器基于过期内存快照覆盖彼此修改。成功后同步内存快照；失败时内存
    /// 保持调用前状态。
    pub async fn update_partial(
        &mut self,
        partial: PartialAppPreferences,
    ) -> Result<UpdateResult, SettingsError> {
        let mut changed_groups = Vec::new();
        let updated = self
            .transact(|settings| {
                let previous = settings.preferences();
                let mut next = previous.clone();
                partial.merge_into(&mut next);
                next.validate()?;
                changed_groups = previous.changed_groups(&next);
                let changed = previous != next;
                if changed {
                    next.apply_to(settings);
                }
                Ok(changed)
            })
            .await;

        match updated {
            Ok(settings) => {
                if !changed_groups.is_empty() {
                    observability::config_settings_partial_updated(&self.path, &changed_groups);
                }
                Ok(UpdateResult {
                    settings: settings.preferences(),
                    changed_groups,
                })
            }
            Err(error) => {
                if let SettingsError::Storage { source } = &error {
                    observability::config_settings_persist_failed(
                        &self.path,
                        "update_partial",
                        source,
                    );
                }
                Err(error)
            }
        }
    }

    /// 重置为默认设置
    /// 持久化失败时回滚内存状态，与 `update`/`update_partial` 语义一致
    pub async fn reset(&mut self) -> Result<AppSettings, SettingsError> {
        self.reset_preferences().await?;
        Ok(self.inner.get().clone())
    }

    /// 重置基础偏好，实例注册表保持不变，并返回准确变更分组。
    pub async fn reset_preferences(&mut self) -> Result<UpdateResult, SettingsError> {
        let defaults = AppPreferences::default();
        let mut changed_groups = Vec::new();
        let updated = self
            .transact(|settings| {
                let previous = settings.preferences();
                let changed = previous != defaults;
                defaults.apply_to(settings);
                settings.validate_preferences()?;
                changed_groups = previous.changed_groups(&defaults);
                Ok(changed)
            })
            .await;
        match updated {
            Ok(settings) => {
                observability::config_settings_reset(&self.path);
                self.inner.set(settings.clone());
                Ok(UpdateResult {
                    settings: settings.preferences(),
                    changed_groups,
                })
            }
            Err(error) => {
                if let SettingsError::Storage { source } = &error {
                    observability::config_settings_persist_failed(&self.path, "reset", source);
                }
                Err(error)
            }
        }
    }

    /// 导出设置为 JSON 字符串
    pub fn export_json(&self) -> Result<String, SettingsError> {
        let json = serde_json::to_string_pretty(self.inner.get())
            .map_err(|e| sealantern_infra::fs::FsError::Serialization {
                format: "json",
                operation: "serialize settings",
                path: self.path.clone(),
                message: e.to_string(),
            })
            .map_err(SettingsError::from)?;
        observability::config_settings_exported(&self.path);
        Ok(json)
    }

    /// 导出可迁移的基础偏好，不包含本机路径、信任和忽略名单。
    pub fn export_preferences_json(&self) -> Result<String, SettingsError> {
        let json = serde_json::to_string_pretty(&self.inner.get().preferences())
            .map_err(|e| sealantern_infra::fs::FsError::Serialization {
                format: "json",
                operation: "serialize settings preferences",
                path: self.path.clone(),
                message: e.to_string(),
            })
            .map_err(SettingsError::from)?;
        observability::config_settings_exported(&self.path);
        Ok(json)
    }

    /// 以补丁语义导入偏好。旧 JSON 中的 registry 字段会被忽略。
    pub async fn import_preferences_json(
        &mut self,
        json: &str,
    ) -> Result<UpdateResult, SettingsError> {
        let partial: PartialAppPreferences = serde_json::from_str(json)
            .map_err(|error| SettingsError::invalid_input("json", error.to_string()))?;
        if partial.is_empty() {
            return Err(SettingsError::invalid_input("json", "no preferences to import"));
        }
        let result = self.update_partial(partial).await?;
        observability::config_settings_imported(&self.path, &result.changed_groups);
        Ok(result)
    }

    /// 从 JSON 字符串导入设置。
    ///
    /// 历史入口按补丁语义处理：旧版完整导出中的 `registry` 会被忽略。
    pub async fn import_json(&mut self, json: &str) -> Result<UpdateResult, SettingsError> {
        self.import_preferences_json(json).await
    }
}

/// 判断配置加载错误是否为"文件不存在"。
fn is_not_found(err: &FsError) -> bool {
    matches!(
        err,
        FsError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound
    )
}

/// 判断配置加载错误是否属于"内容损坏"（可安全隔离重建）。
///
/// 仅当文件内容确实无法解析时才隔离重建；锁冲突、IO 权限错误等
/// 必须向上传播，不能把用户的真实配置当损坏处理。
fn is_corrupt(err: &FsError) -> bool {
    matches!(
        err,
        FsError::Serialization { .. }
            | FsError::Encoding { .. }
            | FsError::DataLimitExceeded { .. }
    )
}

/// 将损坏的配置文件重命名隔离，返回隔离后的路径。
///
/// 不加配置锁：`rename` 本身原子，并发加载器可能已抢先隔离同一文件，此时
/// `NotFound` 返回 `None`，视为并发恢复已完成——加锁反而会因非阻塞
/// `FileLock::try_acquire` 让后到者拿到 `AlreadyLocked` 而失败。
async fn quarantine_corrupt_file(path: &Path) -> Result<Option<PathBuf>, FsError> {
    let timestamp = timestamp_ms();
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings");
    let backup = path.with_file_name(format!("{file_name}.corrupt-{timestamp}-{pid}"));
    match tokio::fs::rename(path, &backup).await {
        Ok(()) => Ok(Some(backup)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(FsError::Io {
            operation: "quarantine corrupt settings",
            path: backup.clone(),
            source: e,
        }),
    }
}

/// 备份设置文件，返回备份路径。
async fn backup_settings_file(path: &Path) -> Result<PathBuf, FsError> {
    let timestamp = timestamp_ms();
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings");
    let backup = path.with_file_name(format!("{file_name}.bak-{timestamp}-{pid}"));
    tokio::fs::copy(path, &backup)
        .await
        .map_err(|e| FsError::Io {
            operation: "backup settings",
            path: backup.clone(),
            source: e,
        })?;
    Ok(backup)
}

/// 当前时间戳（毫秒）。
fn timestamp_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// 获取与 `ConfigFile` 一致的配置文件锁（进程内异步锁 + 跨进程文件锁）。
async fn lock_config_file(path: &Path) -> Result<ConfigLockGuard, FsError> {
    let resource = process_lock_registry()
        .resource(path)
        .map_err(|error| FsError::Task {
            operation: "coordinate config access",
            message: error.to_string(),
        })?;
    let process_guard = resource.write().await;
    let lock_path = path.to_path_buf();
    let file_lock = tokio::task::spawn_blocking(move || FileLock::try_acquire(&lock_path))
        .await
        .map_err(|error| FsError::Task {
            operation: "acquire config file lock",
            message: error.to_string(),
        })??;
    Ok(ConfigLockGuard {
        _file_lock: file_lock,
        _process_guard: process_guard,
    })
}

/// 检测并迁移旧版嵌套配置格式（v1：`{ version, preferences: {...} }`）。
///
/// 新配置是扁平结构，serde 会静默忽略旧版的 `preferences` 对象并用默认值
/// 填充缺失字段——若不显式迁移，用户的语言/主题/开发者模式会被覆盖丢失。
/// 迁移在文件锁保护下执行，迁移前先备份原文件，成功后原子写入扁平格式。
async fn migrate_legacy_format(path: &Path) -> Result<bool, FsError> {
    // 锁外快速路径：文件不可读或不是旧版格式时直接返回。
    // 文件不存在（首次启动）属正常情况，不记录事件。
    let content = match read_string_limited(path, CONFIG_READ_LIMIT).await {
        Ok(c) => c,
        Err(_) => return Ok(false),
    };
    if !is_legacy_format(&content) {
        return Ok(false);
    }

    // 迁移全程持锁，防止与其它进程/任务的读写交错
    let _guard = lock_config_file(path).await?;

    // 锁内重读并重新校验，避免基于锁外快照覆盖并发写入：
    // 若另一进程已抢先完成迁移（内容已变为新格式），这里直接跳过
    let content = match read_string_limited(path, CONFIG_READ_LIMIT).await {
        Ok(c) => c,
        Err(e) => {
            // 锁内读取失败属异常，记录事件后跳过迁移
            observability::config_legacy_settings_migrate_failed(path, &e);
            return Ok(false);
        }
    };
    if !is_legacy_format(&content) {
        return Ok(false);
    }

    // 解析旧版格式
    let legacy: LegacyAppConfig = serde_json::from_str(&content).map_err(|e| {
        let error = FsError::Serialization {
            format: "json",
            operation: "decode legacy settings",
            path: path.to_path_buf(),
            message: e.to_string(),
        };
        observability::config_legacy_settings_migrate_failed(path, &error);
        error
    })?;

    // 迁移前备份旧文件（时间戳 + 进程 ID，避免跨进程同名冲突）
    let _backup = backup_settings_file(path)
        .await
        .inspect_err(|e| observability::config_legacy_settings_migrate_failed(path, e))?;

    // 旧值合并到新扁平结构，其余字段保持默认值
    let defaults = AppSettings::default();
    let settings = AppSettings {
        config_version: CURRENT_CONFIG_VERSION,
        language: legacy.preferences.language.unwrap_or(defaults.language),
        theme: legacy.preferences.theme.unwrap_or(defaults.theme),
        developer_mode: legacy
            .preferences
            .developer_mode
            .unwrap_or(defaults.developer_mode),
        ..defaults
    };

    // 原子写入新格式
    let json = serde_json::to_string_pretty(&settings).map_err(|e| {
        let error = FsError::Serialization {
            format: "json",
            operation: "encode migrated settings",
            path: path.to_path_buf(),
            message: e.to_string(),
        };
        observability::config_legacy_settings_migrate_failed(path, &error);
        error
    })?;
    write_atomic(path, json.as_bytes())
        .await
        .inspect_err(|e| observability::config_legacy_settings_migrate_failed(path, e))?;

    observability::config_legacy_settings_migrated(path);
    Ok(true)
}

/// 判断 JSON 内容是否为旧版嵌套格式。
///
/// 必须同时具备旧版的数字 `version` 和嵌套 `preferences`，且不能已经是
/// 新版扁平配置；仅凭一个同名扩展字段不能触发破坏性迁移。
fn is_legacy_format(content: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(content)
        .map(|v| {
            v.get("config_version").is_none()
                && v.get("version").is_some_and(|version| version.is_number())
                && v.get("preferences")
                    .is_some_and(|preferences| preferences.is_object())
        })
        .unwrap_or(false)
}

/// 将设置从 `from_version` 分步升级到当前版本。
///
/// 每个历史版本差异在此按序补分支；只有当旧数据无法被 serde 默认值安全
/// 吸收时才需要真正的字段搬移。逐步为未来迁移预留接缝（版本号与分支同
/// 步推进），不写当前用不到的转换。
fn upgrade_settings(settings: &mut AppSettings, _from_version: u32) {
    // v7：仅新增 `registry`，旧文件缺该字段时由 `#[serde(default)]` 补默认
    // 空注册表，无字段搬移——此处只需把版本号归位。
    settings.config_version = CURRENT_CONFIG_VERSION;
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        LEGACY_SETTINGS_FILE_NAME, SETTINGS_FILE_NAME, SettingsManager, default_settings_layout,
        is_legacy_format, rename_legacy_settings_file,
    };
    use crate::config::{
        AppPreferences, AppSettings, JavaInfo, PartialAppPreferences, PartialAppSettings,
    };
    use crate::models::CURRENT_CONFIG_VERSION;
    use sealantern_infra::fs::{FileLock, FsError};
    use sealantern_infra::net::proxy::{ProxyMode, ProxySettings};
    use sealantern_infra::platform::AppLayout;

    use super::SettingsError;

    #[tokio::test]
    async fn legacy_settings_file_name_is_renamed_in_place() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let layout = AppLayout::new(root.path(), None);
        let legacy = layout.config_file(LEGACY_SETTINGS_FILE_NAME);
        tokio::fs::write(&legacy, "{}")
            .await
            .expect("legacy settings fixture should be written");

        rename_legacy_settings_file(&layout)
            .await
            .expect("legacy file should be renamed");

        assert_eq!(
            tokio::fs::read_to_string(layout.config_file(SETTINGS_FILE_NAME))
                .await
                .expect("renamed settings should be readable"),
            "{}"
        );
        assert!(tokio::fs::metadata(&legacy).await.is_err());
    }

    #[tokio::test]
    async fn existing_settings_file_is_never_overwritten_by_legacy_name() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let layout = AppLayout::new(root.path(), None);
        tokio::fs::write(layout.config_file(SETTINGS_FILE_NAME), "new")
            .await
            .expect("new settings fixture should be written");
        let legacy = layout.config_file(LEGACY_SETTINGS_FILE_NAME);
        tokio::fs::write(&legacy, "old")
            .await
            .expect("legacy settings fixture should be written");

        rename_legacy_settings_file(&layout)
            .await
            .expect("existing new file should make rename a no-op");

        assert_eq!(
            tokio::fs::read_to_string(layout.config_file(SETTINGS_FILE_NAME))
                .await
                .expect("new settings should be readable"),
            "new"
        );
        assert_eq!(
            tokio::fs::read_to_string(&legacy)
                .await
                .expect("legacy file should be left alone"),
            "old"
        );
    }

    #[tokio::test]
    async fn rename_is_idempotent_when_legacy_file_is_absent() {
        // 并发场景：另一进程已完成重命名，旧文件消失——再次调用必须正常
        // 返回 Ok，而不是把 NotFound 当错误上抛。
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let layout = AppLayout::new(root.path(), None);

        rename_legacy_settings_file(&layout)
            .await
            .expect("absent legacy file should make rename a no-op");
        assert!(
            tokio::fs::metadata(layout.config_file(SETTINGS_FILE_NAME))
                .await
                .is_err(),
            "no settings file should be created by the rename step"
        );
    }

    #[test]
    fn default_path_uses_owned_settings_file_name() {
        assert_eq!(
            default_settings_layout()
                .config_file(SETTINGS_FILE_NAME)
                .file_name()
                .and_then(|name| name.to_str()),
            Some(SETTINGS_FILE_NAME)
        );
    }

    #[tokio::test]
    async fn empty_partial_update_does_not_rewrite_settings() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let original =
            serde_json::to_string(&AppSettings::default()).expect("settings should serialize");
        tokio::fs::write(&path, &original)
            .await
            .expect("settings fixture should be written");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings should load");

        let result = manager
            .update_partial(PartialAppSettings::default())
            .await
            .expect("empty update should succeed");

        assert!(result.changed_groups.is_empty());
        let persisted = tokio::fs::read_to_string(&path)
            .await
            .expect("settings should remain readable");
        assert_eq!(persisted, original);
    }

    #[tokio::test]
    async fn java_cache_persists_confidence() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings should load");

        manager
            .update_java_cache(vec![JavaInfo {
                path: "/opt/jdk/bin/java".to_string(),
                version: "21.0.1".to_string(),
                vendor: "OpenJDK".to_string(),
                is_64bit: true,
                major_version: 21,
                confidence: 87,
            }])
            .await
            .expect("Java cache should persist");

        let reloaded = SettingsManager::load(&path)
            .await
            .expect("persisted settings should reload");
        assert_eq!(reloaded.get().cached_java_list[0].confidence, 87);
    }

    #[tokio::test]
    async fn partial_updates_merge_with_the_latest_persisted_settings() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut first = SettingsManager::load(&path)
            .await
            .expect("first settings manager should load");
        let mut second = SettingsManager::load(&path)
            .await
            .expect("second settings manager should load");

        first
            .update_partial(PartialAppPreferences {
                theme: Some("dark".to_string()),
                ..PartialAppPreferences::default()
            })
            .await
            .expect("first partial update should persist");

        let second_result = second
            .update_partial(PartialAppPreferences {
                default_port: Some(25566),
                ..PartialAppPreferences::default()
            })
            .await
            .expect("second partial update should merge with persisted state");

        assert_eq!(second_result.settings.theme, "dark");
        assert_eq!(second_result.settings.default_port, 25566);
        assert_eq!(second.get().theme, "dark");
        assert_eq!(second.get().default_port, 25566);

        let reloaded = SettingsManager::load(&path)
            .await
            .expect("merged settings should reload");
        assert_eq!(reloaded.get().theme, "dark");
        assert_eq!(reloaded.get().default_port, 25566);
    }

    #[tokio::test]
    async fn partial_updates_keep_last_writer_semantics_for_the_same_field() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut first = SettingsManager::load(&path)
            .await
            .expect("first settings manager should load");
        let mut second = SettingsManager::load(&path)
            .await
            .expect("second settings manager should load");

        first
            .update_partial(PartialAppPreferences {
                theme: Some("dark".to_string()),
                ..PartialAppPreferences::default()
            })
            .await
            .expect("first theme update should persist");
        second
            .update_partial(PartialAppPreferences {
                theme: Some("light".to_string()),
                ..PartialAppPreferences::default()
            })
            .await
            .expect("second theme update should persist");

        let reloaded = SettingsManager::load(&path)
            .await
            .expect("latest settings should reload");
        assert_eq!(reloaded.get().theme, "light");
    }

    #[tokio::test]
    async fn failed_partial_update_keeps_memory_and_disk_unchanged() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings manager should load");
        let before = tokio::fs::read_to_string(&path)
            .await
            .expect("settings fixture should be readable");
        let file_lock = FileLock::try_acquire(&path).expect("test should acquire settings lock");

        let result = manager
            .update_partial(PartialAppPreferences {
                theme: Some("dark".to_string()),
                ..PartialAppPreferences::default()
            })
            .await;

        assert!(matches!(
            result,
            Err(SettingsError::Storage { source: FsError::AlreadyLocked(_) })
        ));
        assert_eq!(manager.get().theme, "auto");
        assert_eq!(
            tokio::fs::read_to_string(&path)
                .await
                .expect("settings should remain readable"),
            before
        );
        drop(file_lock);
    }

    #[tokio::test]
    async fn invalid_full_update_keeps_memory_and_disk_unchanged() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings manager should load");
        let before = tokio::fs::read_to_string(&path)
            .await
            .expect("settings fixture should be readable");
        let mut invalid = manager.get().clone();
        invalid.default_min_memory = invalid.default_max_memory + 1;

        let result = manager.update(invalid).await;

        assert!(matches!(
            result,
            Err(SettingsError::InvalidInput { field: "default_min_memory", .. })
        ));
        assert_eq!(manager.get().default_min_memory, 512);
        assert_eq!(
            tokio::fs::read_to_string(&path)
                .await
                .expect("settings should remain readable"),
            before
        );
    }

    #[tokio::test]
    async fn invalid_partial_update_keeps_memory_and_disk_unchanged() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings manager should load");
        let before = tokio::fs::read_to_string(&path)
            .await
            .expect("settings fixture should be readable");

        let result = manager
            .update_partial(PartialAppPreferences {
                default_port: Some(0),
                ..PartialAppPreferences::default()
            })
            .await;

        assert!(matches!(result, Err(SettingsError::InvalidInput { field: "default_port", .. })));
        assert_eq!(manager.get().default_port, 25565);
        assert_eq!(
            tokio::fs::read_to_string(&path)
                .await
                .expect("settings should remain readable"),
            before
        );
    }

    #[tokio::test]
    async fn invalid_import_is_classified_without_mutating_settings() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings manager should load");
        let before = tokio::fs::read_to_string(&path)
            .await
            .expect("settings fixture should be readable");

        let malformed = manager.import_json("not-json").await;
        assert!(matches!(malformed, Err(SettingsError::InvalidInput { field: "json", .. })));

        let invalid = manager.import_json(r#"{"default_port":0}"#).await;
        assert!(matches!(
            invalid,
            Err(SettingsError::InvalidInput { field: "default_port", .. })
        ));
        assert_eq!(manager.get().default_port, 25565);
        assert_eq!(
            tokio::fs::read_to_string(&path)
                .await
                .expect("settings should remain readable"),
            before
        );
    }

    #[tokio::test]
    async fn version_two_settings_upgrade_with_adaptive_proxy() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut version_two = serde_json::to_value(AppSettings::default())
            .expect("settings fixture should serialize");
        version_two["config_version"] = 2.into();
        version_two
            .as_object_mut()
            .expect("settings fixture should be an object")
            .remove("proxy");
        tokio::fs::write(
            &path,
            serde_json::to_vec_pretty(&version_two).expect("settings fixture should encode"),
        )
        .await
        .expect("version two fixture should be written");

        let manager = SettingsManager::load(&path)
            .await
            .expect("version two settings should upgrade");

        assert_eq!(manager.get().config_version, CURRENT_CONFIG_VERSION);
        assert_eq!(manager.get().proxy, ProxySettings::default());
        let persisted: AppSettings = serde_json::from_slice(
            &tokio::fs::read(&path)
                .await
                .expect("upgraded settings should be readable"),
        )
        .expect("upgraded settings should decode");
        assert_eq!(persisted.config_version, CURRENT_CONFIG_VERSION);
        assert_eq!(persisted.proxy.mode, ProxyMode::Adaptive);
    }

    #[tokio::test]
    async fn semantically_invalid_persisted_settings_are_rejected() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut invalid = serde_json::to_value(AppSettings::default())
            .expect("settings fixture should serialize");
        invalid["default_port"] = 0.into();
        let original = serde_json::to_string_pretty(&invalid).expect("fixture should encode");
        tokio::fs::write(&path, &original)
            .await
            .expect("invalid settings fixture should be written");

        let result = SettingsManager::load(&path).await;

        assert!(matches!(result, Err(SettingsError::InvalidInput { field: "default_port", .. })));
        assert_eq!(
            tokio::fs::read_to_string(&path)
                .await
                .expect("invalid settings should remain available for repair"),
            original
        );
    }

    #[tokio::test]
    async fn future_settings_version_is_rejected_without_rewriting_file() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut future = serde_json::to_value(AppSettings::default())
            .expect("settings fixture should serialize");
        future["config_version"] = (CURRENT_CONFIG_VERSION + 1).into();
        let original = serde_json::to_string_pretty(&future).expect("fixture should encode");
        tokio::fs::write(&path, &original)
            .await
            .expect("future settings fixture should be written");

        let result = SettingsManager::load(&path).await;

        assert!(matches!(
            result,
            Err(SettingsError::InvalidInput { field: "config_version", .. })
        ));
        assert_eq!(
            tokio::fs::read_to_string(&path)
                .await
                .expect("future settings should remain available for a newer version"),
            original
        );
    }

    #[tokio::test]
    async fn v6_settings_without_registry_upgrade_to_current_version() {
        // 旧 v6 文件缺 `registry` 字段：经默认值吸收（空注册表），随版本
        // 升级写回当前版本，并留下迁移前备份。此即"默认值增量"路径——
        // 无字段搬移步骤，版本号仍随结构变更推进。
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut legacy = serde_json::to_value(AppSettings::default())
            .expect("settings fixture should serialize");
        legacy["config_version"] = 6.into();
        legacy
            .as_object_mut()
            .expect("settings fixture should be an object")
            .remove("registry");
        tokio::fs::write(
            &path,
            serde_json::to_vec_pretty(&legacy).expect("settings fixture should encode"),
        )
        .await
        .expect("v6 fixture should be written");

        let manager = SettingsManager::load(&path)
            .await
            .expect("v6 settings should upgrade");

        assert_eq!(manager.get().config_version, CURRENT_CONFIG_VERSION);
        assert_eq!(manager.get().registry, crate::models::InstanceRegistrySection::default());

        // 磁盘已写回当前版本，且留下 `.bak-*` 迁移备份。
        let persisted: AppSettings = serde_json::from_slice(
            &tokio::fs::read(&path)
                .await
                .expect("upgraded settings should be readable"),
        )
        .expect("upgraded settings should decode");
        assert_eq!(persisted.config_version, CURRENT_CONFIG_VERSION);

        let mut entries = tokio::fs::read_dir(root.path())
            .await
            .expect("directory should be readable");
        let mut backups = 0;
        while let Some(entry) = entries.next_entry().await.expect("entry") {
            if entry.file_name().to_string_lossy().contains(".bak-") {
                backups += 1;
            }
        }
        assert_eq!(backups, 1, "upgrade should leave exactly one backup");
    }

    #[test]
    fn legacy_detection_requires_the_legacy_version_marker() {
        assert!(is_legacy_format(r#"{"version":1,"preferences":{}}"#));
        assert!(!is_legacy_format(r#"{"preferences":{}}"#));
        assert!(!is_legacy_format(r#"{"version":1,"config_version":5,"preferences":{}}"#));
    }

    #[tokio::test]
    async fn legacy_nested_settings_are_migrated_without_losing_preferences() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        tokio::fs::write(
            &path,
            r#"{
              "version": 1,
              "preferences": {
                "language": "zh-CN",
                "theme": "dark",
                "developer_mode": true
              }
            }"#,
        )
        .await
        .expect("legacy settings fixture should be written");

        let manager = SettingsManager::load(&path)
            .await
            .expect("legacy settings should migrate");

        assert_eq!(manager.get().language, "zh-CN");
        assert_eq!(manager.get().theme, "dark");
        assert!(manager.get().developer_mode);
        assert_eq!(manager.get().config_version, CURRENT_CONFIG_VERSION);
    }

    #[tokio::test]
    async fn registry_update_keeps_preference_fields_intact() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings should load");

        manager
            .update_partial(PartialAppPreferences {
                theme: Some("dark".to_string()),
                ..PartialAppPreferences::default()
            })
            .await
            .expect("partial update should succeed");

        let registry = manager
            .update_registry(|registry| {
                registry.main_resource_dir = Some(PathBuf::from("D:\\SeaLanternData"));
                registry.trusted_instances.push("instance-a".to_string());
                true
            })
            .await
            .expect("registry update should succeed");

        assert_eq!(registry.trusted_instances, vec!["instance-a".to_string()]);
        assert_eq!(manager.get().theme, "dark", "registry updates must not touch preferences");

        let reloaded = SettingsManager::load(&path)
            .await
            .expect("settings should reload");
        assert_eq!(reloaded.get().theme, "dark");
        assert_eq!(
            reloaded.get().registry.main_resource_dir,
            Some(PathBuf::from("D:\\SeaLanternData"))
        );
    }

    #[tokio::test]
    async fn partial_update_keeps_the_registry_intact() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings should load");

        manager
            .update_registry(|registry| {
                registry.trusted_instances.push("keep-me".to_string());
                true
            })
            .await
            .expect("registry update should succeed");

        manager
            .update_partial(PartialAppPreferences {
                theme: Some("light".to_string()),
                ..PartialAppPreferences::default()
            })
            .await
            .expect("partial update should succeed");

        assert_eq!(manager.get().registry.trusted_instances, vec!["keep-me".to_string()]);

        let reloaded = SettingsManager::load(&path)
            .await
            .expect("settings should reload");
        assert_eq!(reloaded.get().registry.trusted_instances, vec!["keep-me".to_string()]);
    }

    #[tokio::test]
    async fn stale_full_update_cannot_overwrite_registry() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut registry_writer = SettingsManager::load(&path)
            .await
            .expect("load first manager");
        let mut stale_preferences_writer = SettingsManager::load(&path)
            .await
            .expect("load stale manager");

        registry_writer
            .update_registry(|registry| {
                registry.trusted_instances.push("keep-me".to_string());
                true
            })
            .await
            .expect("registry write should succeed");

        let mut stale_snapshot = stale_preferences_writer.get().clone();
        stale_snapshot.theme = "dark".to_string();
        stale_snapshot.registry.trusted_instances.clear();
        stale_preferences_writer
            .update(stale_snapshot)
            .await
            .expect("legacy full-update API should only replace preferences");

        let reloaded = SettingsManager::load(&path).await.expect("reload settings");
        assert_eq!(reloaded.get().theme, "dark", "preference change must persist");
        assert_eq!(
            reloaded.get().registry.trusted_instances,
            vec!["keep-me".to_string()],
            "stale full settings snapshots must not replace the registry"
        );
    }

    #[tokio::test]
    async fn reset_preferences_preserves_the_registry() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path).await.expect("load settings");
        manager
            .update_registry(|registry| {
                registry.trusted_instances.push("keep-me".to_string());
                true
            })
            .await
            .expect("registry update should succeed");
        manager
            .update_partial(PartialAppPreferences {
                theme: Some("dark".to_string()),
                ..PartialAppPreferences::default()
            })
            .await
            .expect("change theme");

        let reset = manager
            .reset_preferences()
            .await
            .expect("reset preferences");
        assert_eq!(reset.settings.theme, AppPreferences::default().theme);
        assert_eq!(manager.get().registry.trusted_instances, vec!["keep-me".to_string()]);
    }

    #[tokio::test]
    async fn importing_preferences_ignores_registry_and_rejects_empty_input() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path).await.expect("load settings");
        manager
            .update_registry(|registry| {
                registry.trusted_instances.push("keep-me".to_string());
                true
            })
            .await
            .expect("registry update should succeed");

        let imported = manager
            .import_preferences_json(r#"{"theme":"dark","registry":{"trusted_instances":[]}}"#)
            .await
            .expect("legacy settings export should import preference fields only");
        assert_eq!(imported.settings.theme, "dark");
        assert_eq!(manager.get().registry.trusted_instances, vec!["keep-me".to_string()]);
        assert!(manager.import_preferences_json("{}").await.is_err());
    }

    #[tokio::test]
    async fn invalid_registry_update_keeps_memory_and_disk_unchanged() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings should load");
        let before = tokio::fs::read_to_string(&path)
            .await
            .expect("settings fixture should be readable");

        let result = manager
            .update_registry(|registry| {
                registry.trusted_instances.push("  ".to_string());
                true
            })
            .await;

        assert!(matches!(
            result,
            Err(SettingsError::InvalidInput { field: "trusted_instances", .. })
        ));
        assert!(manager.get().registry.trusted_instances.is_empty());
        assert_eq!(
            tokio::fs::read_to_string(&path)
                .await
                .expect("settings should remain readable"),
            before
        );
    }

    #[tokio::test]
    async fn duplicate_registry_entries_are_rejected() {
        let root = tempfile::tempdir().expect("temporary config directory should be created");
        let path = root.path().join("settings.json");
        let mut manager = SettingsManager::load(&path)
            .await
            .expect("settings should load");

        let result = manager
            .update_registry(|registry| {
                registry.trusted_instances.push("dup".to_string());
                registry.trusted_instances.push("dup".to_string());
                true
            })
            .await;

        assert!(matches!(
            result,
            Err(SettingsError::InvalidInput { field: "trusted_instances", .. })
        ));
    }
}
