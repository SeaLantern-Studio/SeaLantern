//! 信任预检与确认请求的契约模型。
//!
//! 信任的语义是「确认配置正确后完成托管」。仅凭 `sl.json` 能解析并不等于配置
//! 可用：启动目标可能已被删除、Java 路径可能失效、核心类型可能与目录里的实际
//! 服务器不一致。本模块给出预检结果（只读）与确认请求（可带修正后的配置），
//! 供宿主在登记信任前后使用。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 信任预检结果。只读：不修改 `sl.json`，不写注册表名单。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TrustInspection {
    /// 目标实例标识（取自 `sl.json`）。
    pub id: String,

    /// 发现层给出的真实目录（已消解符号链接别名）。
    pub directory: PathBuf,

    /// 当前 `sl.json` 反序列化出的配置草案，供宿主回填确认表单。
    pub draft: TrustDraft,

    /// 目录实际内容检查结果；宿主无法做文件检查时为 `None`。
    pub artifact: Option<ArtifactInspection>,

    /// 逐项检查结果。空表示预检全部通过。
    pub issues: Vec<TrustIssue>,
}

impl TrustInspection {
    /// 是否存在阻断性问题。阻断项不因用户确认而消失。
    pub fn has_blocking_issue(&self) -> bool {
        self.issues.iter().any(|issue| issue.code.is_blocking())
    }
}

/// 可由宿主展示并编辑的配置草案。
///
/// 字段与 [`InstanceSpec`](sealantern_core::instance::InstanceSpec) 的可编辑部分
/// 一一对应；`id` / `directory` / 别名 / 时间戳 / 元数据不在其中——它们属于既有
/// 实例的身份，确认配置时不得改变。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TrustDraft {
    pub name: String,
    pub port: u16,
    pub max_memory_mib: u32,
    pub min_memory_mib: u32,
    pub java_executable: Option<PathBuf>,
    pub jvm_arguments: Vec<String>,
    /// 启动模式，取值同 [`StartupMode`](sealantern_core::instance::StartupMode)：
    /// `jar` / `bat` / `sh` / `ps1` / `starter` / `custom`。
    pub startup_mode: String,
    /// 启动目标；`custom` 模式下为空。
    pub startup_target: Option<PathBuf>,
    /// `custom` 模式的命令；其它模式为空。
    pub custom_command: Option<String>,
    /// `custom` 模式的可执行文件；与 `custom_command` 二选一。
    #[serde(default)]
    pub custom_executable: Option<PathBuf>,
    /// `custom` 模式的程序参数；`custom_command` 非空时必须为空。
    #[serde(default)]
    pub custom_arguments: Vec<String>,
    pub core_type: String,
    pub core_version: String,
    pub game_version: String,
}

/// 目录内容的实际检查结果，来自服务器构件检查器。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ArtifactInspection {
    /// 是否识别出可启动的服务器构件。
    pub recognized: bool,
    /// 识别到的核心类型键（如 `paper`）；无法识别时为 `None`。
    pub detected_core_type: Option<String>,
    /// 识别到的 Minecraft 版本。
    pub detected_mc_version: Option<String>,
    /// 识别到的 Java 主版本要求。
    pub required_java_major: Option<u16>,
    /// 可采纳的启动候选；空表示只能使用配置文件里已有的启动方式。
    pub launch_candidates: Vec<TrustLaunchCandidate>,
    /// 检查本身失败的原因（目录不可读等）。与「识别不到构件」不同：
    /// 前者是检查没做成，后者是检查做成了但没找到东西。
    pub error: Option<String>,
}

/// 一个可采纳的启动候选。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TrustLaunchCandidate {
    /// 检查器给出的候选标识，回传时用于指定采纳哪一个。
    pub id: String,
    /// 启动模式，取值同 [`TrustDraft::startup_mode`]。
    pub mode: String,
    /// 展示用主标题。
    pub label: String,
    /// 展示用副标题。
    pub detail: String,
    /// 启动文件的完整路径。
    pub path: PathBuf,
    /// 推荐优先级，数字越小越优先。
    pub recommended: i32,
}

/// 单项检查结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TrustIssue {
    /// 稳定标识，供宿主映射本地化文案；不携带自然语言。
    pub code: TrustIssueCode,
    /// 关联的配置字段名，便于宿主高亮对应输入框。
    pub field: Option<String>,
    /// 补充数据；内容由 [`TrustIssueCode`] 决定。
    pub detail: Option<TrustIssueDetail>,
}

impl TrustIssue {
    /// 构造一条只带代码的检查结果。
    pub fn new(code: TrustIssueCode) -> Self {
        Self { code, field: None, detail: None }
    }

    /// 关联到具体配置字段。
    pub fn on_field(mut self, field: &str) -> Self {
        self.field = Some(field.to_string());
        self
    }

    /// 附加结构化补充数据。
    pub fn with_detail(mut self, detail: TrustIssueDetail) -> Self {
        self.detail = Some(detail);
        self
    }
}

/// 检查结果的补充数据。
///
/// 用枚举而不是任意 JSON：契约层不引入 `serde_json`，且宿主能按变体直接
/// 映射本地化文案与表单字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum TrustIssueDetail {
    /// 相关文件或目录路径。
    Path { path: PathBuf },
    /// 内存范围。
    MemoryRange {
        min_memory_mib: u32,
        max_memory_mib: u32,
    },
    /// Java 主版本要求与实际版本。
    JavaVersion { required: u32, actual: u32 },
    /// 配置的核心类型与目录实际识别结果。
    CoreType {
        configured: String,
        detected: String,
    },
    /// 配置无法构成合法实例的原因。
    ///
    /// 用 core 的错误文本原样携带：这里不追求本地化，宿主可以按
    /// [`TrustIssueCode::InvalidConfiguration`] 显示通用说明，把这段作为
    /// 诊断详情。
    InvalidConfiguration { message: String },
}

/// 预检能发现的配置问题。
///
/// 这些代码只在预检阶段产生，不进入 [`InstanceServiceError`](crate::InstanceServiceError)：
/// 预检是只读的诊断，配置是否可写入仍由既有校验决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustIssueCode {
    /// 启动目标在磁盘上不存在。
    StartupTargetMissing,
    /// 启动目标不位于实例目录内。
    StartupTargetOutsideDirectory,
    /// Java 可执行文件不存在。
    JavaExecutableMissing,
    /// 指定 Java 的主版本低于构件要求。
    JavaVersionTooLow,
    /// 目录里没有可识别的服务器构件。
    ArtifactUnrecognized,
    /// `sl.json` 记录的核心类型与目录实际内容不一致。
    CoreTypeMismatch,
    /// 最小内存大于最大内存。
    InvalidMemoryRange,
    /// 端口为 0（由文档层拦下，预检提前提示）。
    InvalidPort,
    /// `custom` 模式缺少命令。
    CustomCommandMissing,
    /// 配置本身无法构成合法实例（core 校验失败）。
    ///
    /// 与其它变体不同：这条表示 `sl.json` 已经到了「没法当作实例」的程度
    /// （如名称空白、内存范围非法、启动模式与目标不一致）。预检仍返回完整
    /// 结果而不是抛错，宿主可以统一展示原因；提交信任时该配置会被拒绝。
    InvalidConfiguration,
}

impl TrustIssueCode {
    /// 是否属于阻断性检查项。
    ///
    /// 阻断项表示「配置在这个状态下无法工作，或越过了安全边界」，用户确认
    /// 也不能跳过；其余属于警告，允许用户在知情后仍然信任。
    ///
    /// `InvalidMemoryRange` / `InvalidPort` / `StartupTargetOutsideDirectory` /
    /// `CustomCommandMissing` 会被后端的写回校验直接拒绝，因此必须阻断；
    /// 目标文件缺失、Java 缺失、构件未识别、核心类型不一致属于运行时才发现
    /// 的问题，允许用户带警告确认。
    pub fn is_blocking(self) -> bool {
        matches!(
            self,
            Self::StartupTargetOutsideDirectory
                | Self::InvalidMemoryRange
                | Self::InvalidPort
                | Self::CustomCommandMissing
                | Self::InvalidConfiguration
        )
    }
}

/// 确认后的信任请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TrustRequest {
    /// 目标实例标识。
    pub id: String,

    /// 用户确认后要写入的配置。
    ///
    /// `None` 表示保留 `sl.json` 原样、只登记信任：调用方不关心配置时行为与
    /// 引入预检前一致。`Some` 时只覆盖可编辑字段，id、目录、别名、时间戳、
    /// 定时任务与元数据仍取自原文档。
    #[serde(default)]
    pub apply: Option<TrustDraft>,
}

impl TrustRequest {
    /// 只登记信任、不改配置。
    pub fn without_changes(id: impl Into<String>) -> Self {
        Self { id: id.into(), apply: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> TrustDraft {
        TrustDraft {
            name: "paper-a".into(),
            port: 25565,
            max_memory_mib: 4096,
            min_memory_mib: 1024,
            java_executable: None,
            jvm_arguments: Vec::new(),
            startup_mode: "jar".into(),
            startup_target: Some(PathBuf::from("server.jar")),
            custom_command: None,
            custom_executable: None,
            custom_arguments: Vec::new(),
            core_type: "paper".into(),
            core_version: "1.20.4".into(),
            game_version: "1.20.4".into(),
        }
    }

    #[test]
    fn trust_request_without_changes_has_no_draft() {
        let request = TrustRequest::without_changes("abc");
        assert_eq!(request.id, "abc");
        assert!(request.apply.is_none());
    }

    #[test]
    fn trust_request_round_trips_through_json() {
        let request = TrustRequest { id: "abc".into(), apply: Some(draft()) };
        let json = serde_json::to_string(&request).expect("serialize trust request");
        let restored: TrustRequest = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored, request);
    }

    #[test]
    fn trust_request_accepts_missing_apply_field() {
        let request: TrustRequest = serde_json::from_str(r#"{"id":"abc"}"#).expect("deserialize");
        assert!(request.apply.is_none());
    }

    #[test]
    fn blocking_codes_are_the_ones_the_backend_would_reject() {
        assert!(TrustIssueCode::InvalidPort.is_blocking());
        assert!(TrustIssueCode::InvalidMemoryRange.is_blocking());
        assert!(TrustIssueCode::StartupTargetOutsideDirectory.is_blocking());
        assert!(TrustIssueCode::CustomCommandMissing.is_blocking());
        assert!(TrustIssueCode::InvalidConfiguration.is_blocking());
        assert!(!TrustIssueCode::StartupTargetMissing.is_blocking());
        assert!(!TrustIssueCode::ArtifactUnrecognized.is_blocking());
        assert!(!TrustIssueCode::JavaVersionTooLow.is_blocking());
    }

    #[test]
    fn inspection_detects_blocking_issues() {
        let inspection = TrustInspection {
            id: "abc".into(),
            directory: PathBuf::from("srv/a"),
            draft: draft(),
            artifact: None,
            issues: vec![TrustIssue::new(TrustIssueCode::StartupTargetMissing)],
        };
        assert!(!inspection.has_blocking_issue());

        let mut blocking = inspection;
        blocking
            .issues
            .push(TrustIssue::new(TrustIssueCode::InvalidPort));
        assert!(blocking.has_blocking_issue());
    }

    #[test]
    fn issue_builders_fill_optional_fields() {
        let issue = TrustIssue::new(TrustIssueCode::JavaVersionTooLow)
            .on_field("java_executable")
            .with_detail(TrustIssueDetail::JavaVersion { required: 21, actual: 17 });
        assert_eq!(issue.field.as_deref(), Some("java_executable"));
        assert_eq!(issue.detail, Some(TrustIssueDetail::JavaVersion { required: 21, actual: 17 }));
    }
}
