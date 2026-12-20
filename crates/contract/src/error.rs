//! 接口契约错误类型。
//!
//! 定义跨宿主（tauri / server）统一消费的契约错误：薄分类、不携带底层细节，
//! 由 `application` 层的主错误（`application::error`）转换而来。
//! 底层失败详情由应用层记录到受控日志，不跨传输面泄漏。

/// 玩家查询失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerLookupError {
    // 玩家不存在
    NotFound,
    //玩家名空或非法字符
    InvalidInput,
    //服务器目录未选择
    ServerNotSelected,
    //读取本地文件失败
    ServiceUnavailable,
}
impl std::fmt::Display for PlayerLookupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::NotFound => "player not found",
            Self::InvalidInput => "invalid player input",
            Self::ServerNotSelected => "server not selected",
            Self::ServiceUnavailable => "service unavailable",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for PlayerLookupError {}

/// 自动任务操作失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationServiceError {
    /// 指定的任务不存在。
    TaskNotFound,
    /// 指定的服务器不存在或不受信任。
    ServerNotFound,
    /// 任务内容不合法。
    InvalidInput,
    /// 任务正在执行（包括还有排队）：不能删除；没设成排队等待时也不能再手动执行。
    TaskRunning,
    /// 正在执行时手动执行，但排队已经满了。
    QueueFull,
    /// 单次任务的时间已经过了，不能启用。
    OncePassed,
    /// 读写任务定义或执行记录失败。
    StorageFailed,
    /// 任务文件在打开之后被软件外面改过（或改坏、删掉），不覆盖。
    FileChanged,
    /// 正在执行的最后一步不能中途停止，取消已经没有作用。
    NotCancellable,
    /// 任务文件有误（列表里是「文件有误」卡片），改好之前不能编辑。
    FileInvalid,
    /// 写出来的任务文件会超过大小上限（重新读时会当成文件有误）：没有写，原来的文件不变。
    TaskTooLarge,
    /// 这台服务器正在恢复备份：恢复期间不开始新的执行。
    ServerRestoring,
    /// 开始执行时写不进执行记录：写下记录是执行的一部分，所以没有执行。
    RecordFailed,
    /// 要移出的那次已经开始执行了，没能移出。
    AlreadyStarted,
}

impl std::fmt::Display for AutomationServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::TaskNotFound => "automation task not found",
            Self::ServerNotFound => "server not found",
            Self::InvalidInput => "invalid automation task",
            Self::TaskRunning => "automation task is running",
            Self::QueueFull => "automation task queue is full",
            Self::OncePassed => "one-time schedule is in the past",
            Self::StorageFailed => "automation storage failed",
            Self::FileChanged => "automation task file was changed outside the app",
            Self::NotCancellable => "the last step cannot be stopped midway",
            Self::FileInvalid => "the automation task file has errors",
            Self::TaskTooLarge => "the automation task file would exceed the size limit",
            Self::ServerRestoring => "the server is restoring a backup",
            Self::RecordFailed => "the run could not be recorded, so it did not run",
            Self::AlreadyStarted => "the queued run has already started",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for AutomationServiceError {}

/// 实例管理操作失败的契约错误类别。
///
/// 分类风格与 `server` 侧 `ConsoleCommandServiceError` 保持一致：
/// 不携带主机路径、实例内容等敏感细节，底层失败详情由应用层写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceServiceError {
    /// 指定的实例不存在。
    InstanceNotFound,
    /// 目标实例标识已存在（创建冲突）。
    AlreadyExists,
    /// 客户端提供的输入不合法（如空 ID、格式错误）。
    InvalidInput,
    /// 实例当前状态不允许该操作（如未运行时停止、已运行时重复启动）。
    InvalidState,
    /// 导入源目录不存在或不可访问。
    SourceUnavailable,
    /// 给定导入路径存在但不是目录。
    SourceNotDirectory,
    /// 导入源目录已是受管实例（重复导入）。
    SourceAlreadyImported,
    /// 导入源目录中未找到可启动的服务端文件。
    NoLaunchCandidate,
    /// 阻塞的导入检查 / 构建任务被取消或 panic。
    InspectionPanicked,
    /// 检查服务器目录并构建导入规格失败。
    BuildFailed,
    /// 导入供给计划校验失败（启动目标 / 实例规格非法）。
    PlanInvalid,
    /// 导入前查询实例列表失败。
    ListFailed,
    /// 导入实例创建持久化失败。
    CreateFailed,
    /// 底层 IO / 供给 / 进程操作失败。
    OperationFailed,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

impl std::fmt::Display for InstanceServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InstanceNotFound => "server instance not found",
            Self::AlreadyExists => "server instance already exists",
            Self::InvalidInput => "invalid input",
            Self::InvalidState => "server instance is in an invalid state",
            Self::SourceUnavailable => "import source directory is unavailable",
            Self::SourceNotDirectory => "the selected path is not a directory",
            Self::SourceAlreadyImported => {
                "source directory is already imported as a server instance"
            }
            Self::NoLaunchCandidate => {
                "no launchable server artifact was found in the source directory"
            }
            Self::InspectionPanicked => "import spec build task panicked or was cancelled",
            Self::BuildFailed => "failed to build import spec",
            Self::PlanInvalid => "imported instance spec is invalid",
            Self::ListFailed => "failed to list instances",
            Self::CreateFailed => "failed to create imported instance",
            Self::OperationFailed => "server instance operation failed",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for InstanceServiceError {}

/// 旧版实例配置迁移失败的契约错误类别。
///
/// 与 [`InstanceServiceError`] 同一收敛风格：不携带主机路径等敏感细节。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyMigrationServiceError {
    /// 旧配置存在但无法解析（文件损坏或格式不认识）。
    InvalidLegacyData,
    /// 旧配置中的条目均不具备可迁移条件。
    NothingToMigrate,
    /// 布局 / 设置名单读写失败。
    StorageFailed,
    /// 迁移过程中写入实例文档失败。
    MigrationFailed,
    /// 未分类的内部操作失败。
    OperationFailed,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

impl std::fmt::Display for LegacyMigrationServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InvalidLegacyData => "legacy server configuration is invalid",
            Self::NothingToMigrate => "no legacy server can be migrated",
            Self::StorageFailed => "settings storage failed",
            Self::MigrationFailed => "legacy server migration failed",
            Self::OperationFailed => "operation failed",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for LegacyMigrationServiceError {}

/// 服务器进程管理失败的契约错误类别。
///
/// 分类风格与其他契约错误一致：不携带主机路径、进程细节等敏感信息，
/// 底层失败详情由应用层写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerServiceError {
    /// 指定的实例不存在。
    InstanceNotFound,
    /// 服务器进程当前状态不允许该操作（如未运行时停止、已运行时重复启动）。
    InvalidState,
    /// 目标服务器当前未运行，无法执行该操作（如向控制台发送命令）。
    ///
    /// 与 [`InvalidState`](Self::InvalidState) 区分：后者是"状态不允许"的宽泛
    /// 分类，本变体描述高频且可预期的具体原因——实例当前没有运行中的服务端
    /// 进程。宿主据此给出针对性提示（"服务器未运行"），而不必把它当作
    /// 笼统的状态错误处理。
    ///
    /// 对外标识显式收窄为 `server_not_running`，与 HTTP 适配层的错误码
    /// 保持一致；变体名保持 `NotRunning`。
    #[serde(rename = "server_not_running")]
    NotRunning,
    /// 客户端提供的输入不合法。
    InvalidInput,
    /// 底层进程 / IO 操作失败。
    OperationFailed,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

impl std::fmt::Display for ServerServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InstanceNotFound => "server instance not found",
            Self::InvalidState => "server is in an invalid state for this operation",
            Self::NotRunning => "server is not running",
            Self::InvalidInput => "invalid input",
            Self::OperationFailed => "server operation failed",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ServerServiceError {}

/// 设置信息服务失败的契约错误类别。
///
/// 分类风格与 [`InstanceServiceError`] 一致：不携带敏感细节，
/// 底层失败详情由应用层写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsServiceError {
    /// 设置分组或设置项不存在。
    NotFound,
    /// 客户端提供的设置或导入内容不合法。
    InvalidInput,
    /// 下载连接数设置不合法：须满足 单任务 ≤ 单服务器 ≤ 总连接数，且各项在取值范围内。
    InvalidDownloadConnections,
    /// 底层配置加载、锁定或持久化失败。
    StorageFailed,
    /// 设置服务暂时不可用或尚未完成装配。
    Unavailable,
    /// 未分类的设置操作失败。
    OperationFailed,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

/// 下载任务管理失败的契约错误类别。
///
/// 分类风格与其他契约错误一致：不携带 URL、路径等敏感信息，底层失败详情
/// 由应用层写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadServiceError {
    /// 指定的下载任务不存在。
    TaskNotFound,
    /// 任务还没结束（下载中或等待中），不能清除，要先取消。
    TaskNotFinished,
    /// 客户端提供的输入不合法（如空 URL）。
    InvalidInput,
    /// 目标路径正被另一个进行中（或等待中）的下载任务占着。
    PathInUse,
    /// 磁盘上已有同名文件。
    FileExists,
    /// 底层网络 / IO 操作失败。
    OperationFailed,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

impl std::fmt::Display for SettingsServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::NotFound => "settings not found",
            Self::InvalidInput => "invalid settings input",
            Self::InvalidDownloadConnections => "invalid download connection limits",
            Self::StorageFailed => "settings storage failed",
            Self::Unavailable => "settings service unavailable",
            Self::OperationFailed => "settings operation failed",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::fmt::Display for DownloadServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::TaskNotFound => "download task not found",
            Self::TaskNotFinished => "download task has not finished",
            Self::InvalidInput => "invalid input",
            Self::PathInUse => "another download is using this path",
            Self::FileExists => "a file with this name already exists",
            Self::OperationFailed => "download operation failed",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for SettingsServiceError {}

impl std::error::Error for DownloadServiceError {}

/// 系统资源信息服务失败的契约错误类别。
///
/// 分类风格与 [`InstanceServiceError`] 一致：不携带主机路径、进程细节等敏感
/// 信息，底层失败详情由应用层写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemServiceError {
    /// 指定的进程不存在或无权访问。
    ProcessNotFound,
    /// 指定的路径不存在或不可访问。
    PathNotFound,
    /// 底层系统采集 / IO 操作失败。
    OperationFailed,
    /// 无法确定默认运行路径（标准数据目录、文档目录与当前目录均不可用）。
    DefaultRunPathUnresolved,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

impl std::fmt::Display for SystemServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::ProcessNotFound => "process not found",
            Self::PathNotFound => "path not found",
            Self::OperationFailed => "system operation failed",
            Self::DefaultRunPathUnresolved => "default run path unresolved",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for SystemServiceError {}

/// 服务器控制台日志服务失败的契约错误类别。
///
/// 分类风格与 [`ServerServiceError`] 一致：不携带主机路径、日志内容等
/// 敏感细节，底层失败详情由应用层写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleServiceError {
    /// 指定的实例不存在（无法定位日志目录）。
    InstanceNotFound,
    /// 客户端提供的输入不合法（如游标为负、窗口大小非法）。
    InvalidInput,
    /// 底层日志数据库操作失败。
    OperationFailed,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

impl std::fmt::Display for ConsoleServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InstanceNotFound => "server instance not found",
            Self::InvalidInput => "invalid console log input",
            Self::OperationFailed => "console log operation failed",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ConsoleServiceError {}

/// 服务器备份操作失败的契约错误类别。
///
/// 分类风格与 [`ServerServiceError`] 一致：不携带主机路径、备份内容等
/// 敏感细节，底层失败详情由应用层写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupServiceError {
    /// 指定的备份或服务器实例不存在。
    NotFound,
    /// 客户端提供的输入不合法（如无效的备份 ID、服务器 ID）。
    InvalidInput,
    /// 服务器正在运行，无法执行冷备份 / 恢复。
    ServerRunning,
    /// 底层备份文件操作失败。
    OperationFailed,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

impl std::fmt::Display for BackupServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::NotFound => "backup or server instance not found",
            Self::InvalidInput => "invalid backup input",
            Self::ServerRunning => "server is running; stop it before backup or restore",
            Self::OperationFailed => "backup operation failed",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for BackupServiceError {}

/// 服务器配置（server.properties）操作失败的契约错误类别。
///
/// 分类风格与 [`ServerServiceError`] 一致：不携带主机路径等敏感细节，
/// 底层失败详情由应用层写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerConfigServiceError {
    /// 客户端提供的输入不合法（如路径为空、源码无法解析）。
    InvalidInput,
    /// 底层配置文件读写失败。
    OperationFailed,
    /// 该能力尚未实现（占位）。
    Unsupported,
}

impl std::fmt::Display for ServerConfigServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InvalidInput => "invalid server config input",
            Self::OperationFailed => "server config operation failed",
            Self::Unsupported => "operation not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ServerConfigServiceError {}

/// 服务器插件管理失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerPluginServiceError {
    /// 指定的目标实例不存在。
    InstanceNotFound,
    /// 客户端提供的输入不合法（如文件名含路径分量、非 jar 文件名）。
    InvalidInput,
    /// 指定的插件不在实例的 plugins 目录中。
    PluginNotFound,
    /// 底层文件操作失败。
    OperationFailed,
}

impl std::fmt::Display for ServerPluginServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InstanceNotFound => "server instance not found",
            Self::InvalidInput => "invalid server plugin input",
            Self::PluginNotFound => "server plugin not found",
            Self::OperationFailed => "server plugin operation failed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ServerPluginServiceError {}

/// 实例启动配置管理失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerStartupServiceError {
    /// 客户端提供的输入不合法（如最小内存大于最大内存）。
    InvalidInput,
    /// 底层配置文件读写失败。
    OperationFailed,
}

impl std::fmt::Display for ServerStartupServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InvalidInput => "invalid server startup config",
            Self::OperationFailed => "server startup config operation failed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ServerStartupServiceError {}

/// 应用更新检查失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateCheckServiceError {
    /// 更新源检查或响应处理失败。
    CheckFailed,
    /// 当前宿主不支持更新检查。
    Unsupported,
}

impl std::fmt::Display for UpdateCheckServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::CheckFailed => "update check failed",
            Self::Unsupported => "update check not supported",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for UpdateCheckServiceError {}

/// 服务端检查或供给计划失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvisioningServiceError {
    /// 客户端提供的输入不合法（如路径为空、请求字段冲突）。
    InvalidInput,
    /// 服务器目录检查或启动脚本读取失败。
    InspectionFailed,
    /// 未分类的内部供给计划操作失败。
    OperationFailed,
}

impl std::fmt::Display for ProvisioningServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidInput => "invalid provisioning input",
            Self::InspectionFailed => "server inspection failed",
            Self::OperationFailed => "provisioning operation failed",
        })
    }
}

impl std::error::Error for ProvisioningServiceError {}

/// Java 检测与校验失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JavaServiceError {
    /// 客户端提供的 Java 路径不合法或不可访问。
    InvalidInput,
    /// 底层 Java 检测或校验操作失败。
    OperationFailed,
}
impl std::fmt::Display for JavaServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidInput => "invalid Java installation",
            Self::OperationFailed => "Java operation failed",
        })
    }
}
impl std::error::Error for JavaServiceError {}

/// 服务器核心下载目录失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerCatalogServiceError {
    /// 指定的服务器核心类型或版本不存在。
    NotFound,
    /// 底层下载目录查询操作失败。
    OperationFailed,
}
impl std::fmt::Display for ServerCatalogServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "server catalog entry not found",
            Self::OperationFailed => "server catalog operation failed",
        })
    }
}
impl std::error::Error for ServerCatalogServiceError {}

/// 应用更新下载与安装失败的契约错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateInstallServiceError {
    /// 客户端提供的安装输入不合法（如 URL 为空或协议非法、版本号为空、哈希格式错误）。
    InvalidInput,
    /// 底层下载、校验或安装过程失败。
    OperationFailed,
    /// 当前宿主不支持更新安装。
    Unsupported,
}
impl std::fmt::Display for UpdateInstallServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidInput => "invalid update installation input",
            Self::OperationFailed => "update installation operation failed",
            Self::Unsupported => "update installation is unsupported",
        })
    }
}
impl std::error::Error for UpdateInstallServiceError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnlineTunnelServiceError {
    /// 客户端提供的隧道请求不合法（如票据为空）。
    InvalidInput,
    /// Minecraft 本地端口未开放或没有可用世界。
    PortUnavailable,
    /// 已有隧道正在启动、运行或停止，无法响应新操作。
    Busy,
    /// 当前没有运行中的隧道。
    NotRunning,
    /// 底层隧道操作失败。
    OperationFailed,
}

impl std::fmt::Display for OnlineTunnelServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidInput => "invalid online tunnel input",
            Self::PortUnavailable => "minecraft port is unavailable",
            Self::Busy => "online tunnel is busy",
            Self::NotRunning => "online tunnel is not running",
            Self::OperationFailed => "online tunnel operation failed",
        })
    }
}

impl std::error::Error for OnlineTunnelServiceError {}

/// 玩家列表**查询**失败的契约错误类别。
///
/// 在线玩家通过控制台命令捕获（适用 [`Self::ServerNotRunning`] 与
/// [`Self::CaptureFailed`]）；白名单、封禁、OP 列表通过读取服务器本地
/// 配置文件（适用 [`Self::ServiceUnavailable`]）。
///
/// 写操作（增删白名单、封禁/解封、授予/撤销 OP、踢人）见 [`PlayerAdminError`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerListError {
    /// 客户端提供的输入不合法（如空服务器 ID）。
    InvalidInput,
    /// 服务器未在运行（无法写入 stdin 发送命令）。
    ServerNotRunning,
    /// 服务装配层不可用。
    ServiceUnavailable,
    /// 命令已发出但未在超时内收到回显。
    CaptureFailed,
}

impl std::fmt::Display for PlayerListError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidInput => "invalid player list input",
            Self::ServerNotRunning => "server is not running",
            Self::ServiceUnavailable => "player list service unavailable",
            Self::CaptureFailed => "command capture failed or timed out",
        })
    }
}

impl std::error::Error for PlayerListError {}

/// 世界地图渲染失败的契约错误类别。
///
/// 与其它契约错误一致：不携带主机路径、世界内容等细节，底层失败原因由应用层
/// 写入受控日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldMapServiceError {
    /// 指定的实例不存在。
    InstanceNotFound,
    /// 找不到世界目录或 `level-name` 指向的目录。
    WorldNotFound,
    /// 指定的 region 文件不存在。
    RegionNotFound,
    /// 渲染或写出图片失败。
    RenderFailed,
    /// 未分类的内部操作失败。
    OperationFailed,
}

impl std::fmt::Display for WorldMapServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InstanceNotFound => "instance not found",
            Self::WorldNotFound => "world not found",
            Self::RegionNotFound => "region not found",
            Self::RenderFailed => "world map render failed",
            Self::OperationFailed => "world map operation failed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for WorldMapServiceError {}

/// 玩家实时位置查询失败的契约错误类别。
///
/// `RconDisabled` 与 `RconUnreachable` 分开报，是因为处置方式完全不同：
/// 前者要去 `server.properties` 打开 `enable-rcon` 并重启，后者多半是服务器
/// 没在运行或者端口被占，开配置没用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerPositionServiceError {
    /// 指定的实例不存在。
    InstanceNotFound,
    /// 服务器没有启用 RCON（`enable-rcon=false` 或缺少密码）。
    RconDisabled,
    /// RCON 端口连不上（服务器未运行或端口不可达）。
    RconUnreachable,
    /// RCON 认证失败（密码不对）。
    RconUnauthorized,
    /// 同一个 RCON 端口被另一个正在运行的实例占着。
    ///
    /// 与 [`Self::RconUnreachable`] 分开报：那个是「连不上」，这个是「连上了
    /// 但那是别人的服务器」。处置方式也不同 —— 去改 `rcon.port`，而不是去启动服务器。
    RconPortConflict,
    /// 命令有返回但解析不出任何玩家位置。
    MalformedResponse,
    /// 未分类的内部操作失败。
    OperationFailed,
}

impl std::fmt::Display for PlayerPositionServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InstanceNotFound => "instance not found",
            Self::RconDisabled => "rcon is not enabled for this server",
            Self::RconUnreachable => "rcon port is unreachable",
            Self::RconUnauthorized => "rcon authentication failed",
            Self::RconPortConflict => "rcon port is used by another running instance",
            Self::MalformedResponse => "rcon response could not be parsed",
            Self::OperationFailed => "player position operation failed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for PlayerPositionServiceError {}

/// 玩家管理**写操作**失败的契约错误类别。
///
/// 所有写操作（增删白名单、封禁/解封、授予/撤销 OP、踢人）都通过向运行中的
/// 服务器发送控制台命令实现：服务器未运行返回 [`Self::ServerNotRunning`]，
/// 命令发出但未收到回显返回 [`Self::CaptureFailed`]，玩家名不合法返回
/// [`Self::InvalidInput`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerAdminError {
    /// 客户端提供的输入不合法（如玩家名不符合 Minecraft 规则、空服务器 ID）。
    InvalidInput,
    /// 服务器未在运行（无法写入 stdin 发送命令）。
    ServerNotRunning,
    /// 服务装配层不可用。
    ServiceUnavailable,
    /// 命令已发出但未在超时内收到回显。
    CaptureFailed,
    /// 服务器拒绝了命令（玩家不存在、目标不在线等），或命令执行后最终状态
    /// 未达到预期（由配置文件 / 在线列表验证得出）。
    OperationFailed,
}

impl std::fmt::Display for PlayerAdminError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidInput => "invalid player admin input",
            Self::ServerNotRunning => "server is not running",
            Self::ServiceUnavailable => "player admin service unavailable",
            Self::CaptureFailed => "command capture failed or timed out",
            Self::OperationFailed => "player admin command was rejected by the server",
        })
    }
}

impl std::error::Error for PlayerAdminError {}

impl From<PlayerListError> for PlayerAdminError {
    fn from(err: PlayerListError) -> Self {
        match err {
            PlayerListError::InvalidInput => PlayerAdminError::InvalidInput,
            PlayerListError::ServerNotRunning => PlayerAdminError::ServerNotRunning,
            PlayerListError::ServiceUnavailable => PlayerAdminError::ServiceUnavailable,
            PlayerListError::CaptureFailed => PlayerAdminError::CaptureFailed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_service_errors_serialize_as_snake_case() {
        let cases = [
            (serde_json::to_string(&AutomationServiceError::TaskRunning), "\"task_running\""),
            (serde_json::to_string(&AutomationServiceError::QueueFull), "\"queue_full\""),
            (serde_json::to_string(&InstanceServiceError::InvalidInput), "\"invalid_input\""),
            (serde_json::to_string(&ServerServiceError::InvalidState), "\"invalid_state\""),
            (
                // 显式 rename：对外标识必须与 HTTP 适配层的错误码一致。
                serde_json::to_string(&ServerServiceError::NotRunning),
                "\"server_not_running\"",
            ),
            (
                serde_json::to_string(&SettingsServiceError::StorageFailed),
                "\"storage_failed\"",
            ),
            (serde_json::to_string(&DownloadServiceError::TaskNotFound), "\"task_not_found\""),
            (
                serde_json::to_string(&DownloadServiceError::TaskNotFinished),
                "\"task_not_finished\"",
            ),
            (
                serde_json::to_string(&SystemServiceError::ProcessNotFound),
                "\"process_not_found\"",
            ),
            (serde_json::to_string(&UpdateCheckServiceError::CheckFailed), "\"check_failed\""),
            (
                serde_json::to_string(&ProvisioningServiceError::InspectionFailed),
                "\"inspection_failed\"",
            ),
            (serde_json::to_string(&JavaServiceError::InvalidInput), "\"invalid_input\""),
            (
                serde_json::to_string(&ServerCatalogServiceError::OperationFailed),
                "\"operation_failed\"",
            ),
            (
                serde_json::to_string(&UpdateInstallServiceError::OperationFailed),
                "\"operation_failed\"",
            ),
            (serde_json::to_string(&OnlineTunnelServiceError::NotRunning), "\"not_running\""),
            (serde_json::to_string(&BackupServiceError::ServerRunning), "\"server_running\""),
            (
                serde_json::to_string(&ServerConfigServiceError::InvalidInput),
                "\"invalid_input\"",
            ),
        ];

        for (serialized, expected) in cases {
            assert_eq!(serialized.expect("error enum must serialize"), expected);
        }
    }
}
