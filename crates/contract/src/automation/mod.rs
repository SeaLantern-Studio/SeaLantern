//! 服务器自动任务契约模型。
//!
//! 一个自动任务由触发方式（定时或服务器事件）、按顺序执行的动作列表和执行规则组成。
//! 字段与前端 `src/api/automation.ts` 一一对应，JSON 一律 snake_case。
//!
//! 给人看的文字（步骤名称、错误原因）不在这里生成：步骤带上执行时的动作快照，错误带
//! 代码和参数，由前端按界面语言翻译。

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::backup::BackupContentType;

// ---------------------------------------------------------------------------
// 触发方式
// ---------------------------------------------------------------------------

/// 可以触发任务或被“监听”动作等待的服务器事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationEventKind {
    /// 玩家进入服务器（日志）。
    PlayerJoin,
    /// 玩家离开服务器（日志）。
    PlayerLeave,
    /// 玩家登录（日志，带 IP 等信息的那一行）。
    PlayerLogin,
    /// 玩家聊天（日志）。
    PlayerChat,
    /// 玩家达成进度（日志）。
    PlayerAdvancement,
    /// 服务器启动完成（日志里的 `Done (...)!`）。
    ServerReady,
    /// 服务器卡顿（日志里的 `Can't keep up!`）。
    ServerLag,
    /// 服务器进程已启动（进程状态）。
    ServerStarted,
    /// 服务器进程正常停止（进程状态）。
    ServerStopped,
    /// 服务器进程异常退出（进程状态）。
    ServerCrashed,
    /// 用正则匹配任意一行日志。
    Custom,
}

/// 事件匹配条件：触发方式和“监听”动作共用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMatcher {
    pub event: AutomationEventKind,
    /// 只对这些玩家生效（空表示所有玩家），仅玩家类事件。
    #[serde(default)]
    pub players: Vec<String>,
    /// 聊天消息需包含的关键词（空表示不限），仅聊天事件。
    #[serde(default)]
    pub keyword: String,
    /// 自定义规则（仅 `custom`）：两个正则，分别匹配一行日志的前缀和正文（见 [`LogPart`]），
    /// 写法一样，至少填一个，都填时要同时满足；命名分组即变量。空的表示不限。
    #[serde(default)]
    pub prefix_pattern: String,
    #[serde(default)]
    pub body_pattern: String,
}

/// 一行日志的两段。前缀是服务器写的时间、级别、线程、插件名，玩家冒充不了；正文是去掉
/// 前缀后的内容，可能是玩家打的字。认不出前缀的行没有前缀，正文就是整行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogPart {
    Prefix,
    Body,
}

/// 任务的触发方式。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationTrigger {
    /// 定时触发。`cron_expression` 按本机时区计算：5 或 6 段 cron、带年份的 7 段
    /// （日期时间都固定、星期为 `*` 的是单次任务），或 `@every Nm`（每天从 0:00 起每 N 分钟）。
    Schedule { cron_expression: String },
    /// 服务器事件触发。
    Event(EventMatcher),
}

// ---------------------------------------------------------------------------
// 动作
// ---------------------------------------------------------------------------

/// 条件不满足时（例如启动时服务器已在运行）的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenUnmet {
    Fail,
    Skip,
}

/// 备份时服务器正在运行的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupWhenRunning {
    Skip,
    Fail,
    /// 先停服，备份后再启动。
    StopAndResume,
}

/// 比较符。两边都是数字时按数值比；否则按文字比，文字只能等于、不等于。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    Eq,
    Ne,
    Gt,
    Lt,
    Ge,
    Le,
}

/// 一个条件：左边 比较符 右边。两边是可以带 `{变量}` 和 `{= 表达式}` 的文字。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    pub left: String,
    pub op: CompareOp,
    pub right: String,
}

/// 一组条件怎么合起来。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionJoin {
    /// 全部满足（且）。
    All,
    /// 任一满足（或）。
    Any,
}

/// 一组条件：判断和循环的退出条件共用。组里可以再放组，每组各自选全部满足或任一满足，
/// 例如“A 且（B 或 C）”。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionGroup {
    pub join: ConditionJoin,
    pub items: Vec<ConditionItem>,
}

/// 条件组里的一项：一个条件，或者一个子组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConditionItem {
    Condition(Condition),
    Group(ConditionGroup),
}

/// 循环的退出条件什么时候判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitCheck {
    /// 每轮开始前（第一轮也判断）。
    BeforeRound,
    /// 每轮结束后。
    AfterRound,
}

/// 循环的退出条件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopExit {
    pub check: ExitCheck,
    pub condition: ConditionGroup,
}

/// 任务里的一个动作。`id` 由前端生成，用来在执行记录里对应到动作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationAction {
    /// 向控制台发送命令，`text` 一行一条，按顺序发送。
    Command {
        id: String,
        text: String,
        when_unmet: WhenUnmet,
    },
    Wait {
        id: String,
        seconds: u32,
    },
    Start {
        id: String,
        wait_ready: bool,
        timeout_seconds: u32,
        when_unmet: WhenUnmet,
    },
    /// `force_after_seconds` 为空时不强制结束。
    Stop {
        id: String,
        force_after_seconds: Option<u32>,
        when_unmet: WhenUnmet,
    },
    Restart {
        id: String,
        wait_ready: bool,
        timeout_seconds: u32,
    },
    Backup {
        id: String,
        contents: Vec<BackupContentType>,
        when_running: BackupWhenRunning,
    },
    Notify {
        id: String,
        title: String,
        message: String,
    },
    /// 等待某个事件，匹配到或超时后分别执行对应分支。
    Listen {
        id: String,
        matcher: EventMatcher,
        timeout_seconds: u32,
        on_match: Vec<AutomationAction>,
        on_timeout: Vec<AutomationAction>,
    },
    RecordStart {
        id: String,
    },
    RecordStop {
        id: String,
    },
    /// 立即结束这次执行，`success` 决定记为成功还是失败。
    End {
        id: String,
        success: bool,
    },
    /// 判断：条件成立执行 `on_true`，否则执行 `on_false`。
    If {
        id: String,
        condition: ConditionGroup,
        on_true: Vec<AutomationAction>,
        on_false: Vec<AutomationAction>,
    },
    /// 循环：最多 `times` 轮（可以带变量和表达式，算出来必须是 1 到 200 的整数）。
    /// 每轮的轮次（从 1 起）放在变量 `variable` 里，只在循环里可用。
    /// 设了退出条件时，跑满还没满足就执行 `on_exit_unmet`；没设退出条件时这个分支不会执行，
    /// 内容保留（编辑页灰显，重新打开退出条件就恢复）。
    /// 满足退出条件或被“跳出循环”打断都直接往下走。
    Loop {
        id: String,
        times: String,
        variable: String,
        exit: Option<LoopExit>,
        body: Vec<AutomationAction>,
        on_exit_unmet: Vec<AutomationAction>,
    },
    /// 设置变量：外层已经有这个变量就改它的值，没有就在当前这一层新建
    /// （在分支、循环里新建的，出来就没了）。值可以带变量和表达式，结果存成文字。
    SetVariable {
        id: String,
        name: String,
        value: String,
    },
    /// 跳出最内层的循环。
    Break {
        id: String,
    },
    /// 结束最内层循环的这一轮，进入下一轮。
    Continue {
        id: String,
    },
}

impl AutomationAction {
    pub fn id(&self) -> &str {
        match self {
            Self::Command { id, .. }
            | Self::Wait { id, .. }
            | Self::Start { id, .. }
            | Self::Stop { id, .. }
            | Self::Restart { id, .. }
            | Self::Backup { id, .. }
            | Self::Notify { id, .. }
            | Self::Listen { id, .. }
            | Self::RecordStart { id }
            | Self::RecordStop { id }
            | Self::End { id, .. }
            | Self::If { id, .. }
            | Self::Loop { id, .. }
            | Self::SetVariable { id, .. }
            | Self::Break { id }
            | Self::Continue { id } => id,
        }
    }

    /// 带分支的动作（监听、判断、循环）的两个分支，按编号顺序；其他动作为空。
    pub fn branches(&self) -> Option<[&[Self]; 2]> {
        match self {
            Self::Listen { on_match, on_timeout, .. } => Some([on_match, on_timeout]),
            Self::If { on_true, on_false, .. } => Some([on_true, on_false]),
            Self::Loop { body, on_exit_unmet, .. } => Some([body, on_exit_unmet]),
            _ => None,
        }
    }

    /// 这组动作一共几步，分支里的也算。
    pub fn count(actions: &[Self]) -> u32 {
        actions
            .iter()
            .map(|action| {
                1 + action
                    .branches()
                    .map_or(0, |branches| branches.iter().map(|list| Self::count(list)).sum())
            })
            .sum()
    }

    /// 执行记录里的动作快照：分支只看各自的步骤，这里清空，避免整棵树重复存。
    pub fn snapshot(&self) -> Self {
        let mut snapshot = self.clone();
        match &mut snapshot {
            Self::Listen { on_match, on_timeout, .. } => {
                on_match.clear();
                on_timeout.clear();
            }
            Self::If { on_true, on_false, .. } => {
                on_true.clear();
                on_false.clear();
            }
            Self::Loop { body, on_exit_unmet, .. } => {
                body.clear();
                on_exit_unmet.clear();
            }
            _ => {}
        }
        snapshot
    }
}

// ---------------------------------------------------------------------------
// 执行规则
// ---------------------------------------------------------------------------

/// 任务正在执行时又被触发的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenRunning {
    Skip,
    Queue,
}

/// 有触发没执行时的提醒方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipNotice {
    Page,
    System,
}

/// 执行失败时的提醒方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureNotice {
    Off,
    Page,
    System,
}

/// 任务的执行规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationSettings {
    pub when_running: WhenRunning,
    pub queue_limit: u32,
    /// 每分钟最多执行几次（按过去 60 秒滚动计算）。
    pub rate_limit_per_minute: u32,
    pub skip_notice: SkipNotice,
    pub failure_notice: FailureNotice,
    /// 软件未运行期间错过的定时触发是否补跑，以及最多补跑几次。
    pub catch_up: bool,
    pub catch_up_limit: u32,
    /// 分支（监听、判断、循环）的最大嵌套层数。
    pub max_depth: u32,
    /// 监听动作的最长等待时间（秒）。
    pub listen_max_seconds: u32,
    /// 只保留最近 N 次执行记录，空表示不限。
    pub keep_runs: Option<u32>,
    /// 自动触发最多执行几次，满了之后任务自动停用；空表示不限。手动执行不计入。
    pub max_runs: Option<u32>,
}

impl Default for AutomationSettings {
    fn default() -> Self {
        Self {
            when_running: WhenRunning::Skip,
            queue_limit: 5,
            rate_limit_per_minute: 10,
            skip_notice: SkipNotice::Page,
            failure_notice: FailureNotice::Page,
            catch_up: false,
            catch_up_limit: 1,
            max_depth: 3,
            listen_max_seconds: 3600,
            keep_runs: None,
            max_runs: None,
        }
    }
}

// ---------------------------------------------------------------------------
// 任务
// ---------------------------------------------------------------------------

/// 创建或修改任务时提交的内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationTaskDraft {
    pub server_id: String,
    pub name: String,
    /// 图标名，为空时按触发方式显示默认图标。
    pub icon: Option<String>,
    /// 图标颜色名，为空时跟随触发方式。
    pub icon_color: Option<String>,
    pub enabled: bool,
    pub trigger: AutomationTrigger,
    pub actions: Vec<AutomationAction>,
    pub settings: AutomationSettings,
}

/// 执行的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// 触发时上一次还没执行完，在队列里等着。
    Queued,
    Running,
    Succeeded,
    /// 成功，但有步骤因为条件不满足被跳过。
    SucceededWithSkips,
    Failed,
    /// 被用户取消。
    Cancelled,
    /// 执行中软件退出。
    Interrupted,
    /// 软件没在运行（关闭、卡住或电脑睡眠），错过了定时触发且没有补跑。
    /// 同一段时间里错过的合成一条，时间点见 [`AutomationRun::missed`]。
    Missed,
}

impl RunStatus {
    /// 已经结束（不会再变）。
    pub const fn is_finished(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

/// 交给前端翻译的一句话：`code` 对应文案，`params` 填进占位符。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunMessage {
    pub code: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

impl RunMessage {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            params: BTreeMap::new(),
        }
    }

    pub fn with(mut self, key: impl Into<String>, value: impl ToString) -> Self {
        self.params.insert(key.into(), value.to_string());
        self
    }
}

/// 执行失败的原因：第几步（见 [`RunStep::number`]，不属于某一步时为空）、为什么。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunError {
    pub step: Option<u32>,
    pub message: RunMessage,
}

/// 卡片上显示的上一次执行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRun {
    /// 这次执行的编号，打开记录时按它定位。
    pub id: String,
    pub at: DateTime<Utc>,
    pub status: RunStatus,
    pub error: Option<RunError>,
}

/// 正在执行时的进度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningState {
    /// 正在执行的这一次（取消时用来确认取消的是哪一次）。
    pub run_id: String,
    /// 正在执行第几步（见 [`RunStep::number`]）和任务一共几步（含分支里的）。
    pub step: u32,
    pub total: u32,
    /// 正在执行的动作（快照）。
    pub action: AutomationAction,
    /// 在循环里时，最内层循环的第几轮和总轮数。
    pub round: Option<LoopRound>,
    /// 排在这一次后面等着执行的次数。
    pub queued: u32,
    /// 现在能不能取消：正在执行的这一步处在不能中途停的阶段（重启、备份），而且它之后
    /// 不会再有步骤执行时为否（这时取消已经没有作用，后端也会拒绝）。
    pub cancellable: bool,
}

/// 循环的第几轮（从 1 起）和总轮数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopRound {
    pub current: u32,
    pub total: u32,
}

/// 任务的完整状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationTask {
    pub id: String,
    #[serde(flatten)]
    pub draft: AutomationTaskDraft,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_run: Option<LastRun>,
    /// 上次查看之后没执行的触发次数，打开“未执行”列表后清零。
    pub skipped_unseen: u32,
    /// 自动触发已经执行的次数，和 `settings.max_runs` 比较；修改次数或重新启用时清零。
    pub run_count: u32,
    pub running: Option<RunningState>,
    /// 单次任务的时间已经过了（不会再执行，启用前要先改时间）。
    pub once_passed: bool,
    /// 是不是单次执行的定时。
    pub is_once: bool,
    /// 正在执行时，现在点「立即执行」能不能排到后面（设成排队等待、队列没满）。
    pub can_enqueue: bool,
    /// 任务文件内容的版本号。保存时带回来：文件在这之后被软件外面改过就拒绝保存
    /// （[`crate::AutomationServiceError::FileChanged`]），不覆盖别人的修改。
    pub revision: String,
    /// 定时按哪个时区算（后端本机的）；网页端浏览器在别的时区时，界面按它说明时间。
    pub time_zone: Option<String>,
}

/// 一个读不出来、不会运行的任务文件（或写坏了的设置文件）。改好后自动恢复。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationFileProblem {
    /// 文件名（`tasks/` 下的，或 `settings.yaml`）。
    pub file: String,
    /// 能看出来的任务 id、名字（文件坏得厉害时没有）。
    pub task_id: Option<String>,
    pub task_name: Option<String>,
    /// 出问题的位置（行列从 1 起）；内容检查的问题给出第几步，并按步数在原文里找出行列。
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub step: Option<u32>,
    pub message: RunMessage,
}

// ---------------------------------------------------------------------------
// 执行记录
// ---------------------------------------------------------------------------

/// 这次执行是怎么被触发的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunTriggerKind {
    Schedule,
    Event,
    Manual,
}

/// 触发信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTrigger {
    pub kind: RunTriggerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<AutomationEventKind>,
    /// 触发时带来的变量，例如 `{ "player": "Steve" }`。
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// 补跑：原定的触发时间（错过的那个时间点）。其他触发为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<DateTime<Utc>>,
    /// 定时触发（准点的和补跑的）对应的计划时间。用来认出这个时间点已经开始执行过：
    /// 软件处理到一半退出后重新算错过时，不再执行一遍、也不再记成错过。界面不显示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_at: Option<DateTime<Utc>>,
}

/// 步骤的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Succeeded,
    Skipped,
    Failed,
    Running,
}

/// 执行过的一个步骤。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStep {
    /// 第几步：任务里从上往下连续数（从 1 起），各种分支（监听、判断、循环）里的步骤也接着数，
    /// 和编辑页的编号一致。执行时算好存下，任务之后被修改也不变。
    pub number: u32,
    /// 在循环里时，从外层到内层每个循环的第几轮；不在循环里为空。
    pub rounds: Vec<u32>,
    /// 执行时的动作快照（任务之后被修改也不影响记录）。
    pub action: AutomationAction,
    pub status: StepStatus,
    pub at: DateTime<Utc>,
    pub message: Option<RunMessage>,
    /// 判断、循环退出条件算出来的结果（两边替换后的实际值），方便看为什么走了这个分支。
    /// 循环记的是决定退出（或最后一次没满足）的那次判断。
    pub checks: Vec<ConditionCheck>,
}

/// 条件的表达式写法解析出来的结果：条件树，或者写错的地方。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionTextParse {
    pub condition: Option<ConditionGroup>,
    pub error: Option<ConditionTextError>,
}

/// 表达式写错的地方（行、列从 1 起，列按字符数），前端按 `automation.condition_text_<code>` 翻译。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionTextError {
    pub line: u32,
    pub column: u32,
    pub message: RunMessage,
}

/// 编辑页查询任务内容的结果（规则都在后端，前端只显示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftInspection {
    /// 所有问题：任务本身的和每一步的，规则和保存时的检查是同一份。
    pub issues: Vec<DraftIssue>,
    /// 定时触发的下次执行时间（预览用）；不是定时、写法有误或单次时间已过时为空。
    pub next_run_at: Option<DateTime<Utc>>,
    /// 定时按哪个时区算（后端本机的，如 `Asia/Shanghai`）；取不到时为空。
    pub time_zone: Option<String>,
    /// 是不是单次执行的定时（只会执行一次，总执行次数固定为 1）。
    pub is_once: bool,
    /// 「每隔几分钟」的上限，编辑页的说明用。
    pub interval_max_minutes: u32,
    /// 每一处能用哪些变量。
    pub variables: DraftVariables,
    /// 循环体里没有会停下来等的步骤的循环（所有轮次会一口气跑完），编辑页提示用。
    pub loops_without_wait: Vec<String>,
}

/// 编辑页上各处能用的变量（插入变量的按钮用），规则和执行时一致。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftVariables {
    /// 触发的事件带出的变量；定时触发为空。
    pub trigger: Vec<String>,
    /// 每一步能用的变量，按步骤 id：触发事件的、外面各层「监听到了」分支的、循环变量，
    /// 以及同一层或外层在它前面设置过的（分支里设置的出了分支就没了）。
    pub steps: BTreeMap<String, Vec<String>>,
    /// 每个监听步骤等到的事件带出的变量，按步骤 id。
    pub listens: BTreeMap<String, Vec<String>>,
}

/// 编辑页上的一个问题：哪一步（任务本身的问题为空）、哪个输入项、什么问题
/// （前端按 `automation.error_<code>` 翻译）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftIssue {
    pub action_id: Option<String>,
    pub field: IssueField,
    pub message: RunMessage,
}

/// 出问题的输入项，是任务本身的还是哪一步的看 [`DraftIssue::action_id`]。`Actions`、
/// `Schedule`、`Settings` 只出现在任务本身；`Name` 两边都有（任务名，或设置变量的变量名）；
/// `Step` 是整步的问题（放的位置、嵌套层数）；`PrefixPattern`、`BodyPattern` 是自定义规则的
/// 两个正则，任务的触发方式和监听步骤都用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueField {
    Name,
    Actions,
    Schedule,
    Settings,
    Step,
    Command,
    Title,
    Message,
    Seconds,
    Timeout,
    Contents,
    PrefixPattern,
    BodyPattern,
    Condition,
    Times,
    Variable,
    Value,
}

/// 一个条件的判断结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionCheck {
    pub left: String,
    pub op: CompareOp,
    pub right: String,
    pub met: bool,
}

/// 一次执行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationRun {
    pub id: String,
    pub task_id: String,
    pub task_name: String,
    /// 任务已被删除，记录仍保留。
    pub task_deleted: bool,
    pub trigger: RunTrigger,
    /// 排过队时是进入队列的时间，没排队为空。状态为 queued 时 `started_at` 和它相同。
    pub queued_at: Option<DateTime<Utc>>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub status: RunStatus,
    pub error: Option<RunError>,
    pub steps: Vec<RunStep>,
    /// 记录下来的控制台输出（按段）。
    pub recordings: Vec<Vec<String>>,
    /// 状态为错过时：这一段错过的所有时间点，按等间隔分段、从早到晚。
    /// `started_at`、`finished_at` 是第一个和最后一个。其他状态为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missed: Vec<TimeSegment>,
    /// 错过的太多（超过这么多个）时没有逐个列出：`missed` 为空，只看 `started_at` 到
    /// `finished_at` 这一段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed_over: Option<u32>,
}

/// 一段等间隔的时间点：从 `start` 起每隔 `step_seconds` 秒一次，共 `count` 次。
/// 只有一次时 `step_seconds` 为 0。错过的记录、日程里计划中的时间都用它表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSegment {
    pub start: DateTime<Utc>,
    pub step_seconds: u32,
    pub count: u32,
}

impl TimeSegment {
    /// 这一段最后一个时间点。
    pub fn last(&self) -> DateTime<Utc> {
        self.start
            + chrono::Duration::seconds(
                i64::from(self.step_seconds) * i64::from(self.count.saturating_sub(1)),
            )
    }
}

/// 触发了但没执行的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// 次数保护拦截。
    RateLimit,
    /// 正在执行，设置为跳过。
    Running,
    /// 排队已满。
    QueueFull,
}

/// 一次没执行的触发。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedTrigger {
    pub id: String,
    pub task_id: String,
    pub task_name: String,
    pub task_deleted: bool,
    pub at: DateTime<Utc>,
    pub reason: SkipReason,
    /// 当时生效的上限：次数保护是每分钟次数，排队已满是排队条数；执行中跳过为空。
    pub limit: Option<u32>,
    pub trigger: RunTrigger,
}

/// 分页接着取的位置：上一页最后一条的时间和编号。同一毫秒有好几条时按编号接着取，
/// 跨页不漏也不重复。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageCursor {
    pub at: DateTime<Utc>,
    pub id: String,
}

impl PageCursor {
    /// 由分开传的时间和编号拼成（Tauri 参数、HTTP 查询串）。没有时间是第一页；
    /// 有时间没有编号时只取比这个时间早的。
    pub fn from_parts(at: Option<DateTime<Utc>>, id: Option<String>) -> Option<Self> {
        at.map(|at| Self { at, id: id.unwrap_or_default() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationRunPage {
    pub runs: Vec<AutomationRun>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedTriggerPage {
    pub items: Vec<SkippedTrigger>,
    pub has_more: bool,
}

/// 一台服务器的日志格式认得怎么样。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogFormatStatus {
    /// 这次运行用 `list` 的回应校准过。
    Calibrated,
    /// 按核心类型的内置格式。
    Core,
    /// 用户手动填写的前缀正则，不再自动识别。
    Manual,
    /// 认不出：内置日志事件不会触发，只能用自定义规则。
    Unknown,
}

/// 编辑页用：内置日志事件能不能用，以及去掉前缀用的正则（认不出时为空）。
/// `status` 为 [`LogFormatStatus::Manual`] 时 `prefix` 就是用户填的正则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationLogFormat {
    pub status: LogFormatStatus,
    pub prefix: Option<String>,
    /// 自动识别的结果（前缀规则弹窗的“自动识别”页显示，切到手动时填进输入框）：没手动填时
    /// 和上面一样；手动填了时不再校准，是核心类型的内置格式（`Core` 或 `Unknown`）。
    pub auto_status: LogFormatStatus,
    pub auto_prefix: Option<String>,
}

/// 规则测试里一段文字的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternSegmentKind {
    /// 识别出的日志前缀（规则不匹配这一段）。
    Prefix,
    /// 正文里没匹配上的部分。
    Text,
    /// 匹配上、但不在命名分组里的部分。
    Match,
    /// 命名分组（变量）的内容。
    Group,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternSegment {
    pub text: String,
    pub kind: PatternSegmentKind,
    /// 命名分组的名字，只有 `Group` 有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// 规则测试里的一行：按顺序拼起来就是去掉颜色码的原文。测的那一段里匹配上的部分是
/// `Match`、`Group`，其余是 `Prefix`（前缀）或 `Text`（正文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternTestLine {
    pub segments: Vec<PatternSegment>,
    /// 匹配上时带出的变量；没匹配上为空。
    pub variables: Option<BTreeMap<String, String>>,
}

/// 用和执行时相同的引擎、相同的前缀处理测试一条自定义规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternTest {
    /// 正则写错时的说明：常见的几种是 `regex_<种类>`（带第几个字符），其余是
    /// `pattern_invalid`（带正则引擎的英文原文）。
    pub error: Option<RunMessage>,
    pub lines: Vec<PatternTestLine>,
    /// 正则里的命名分组，按出现的顺序（编辑页按这个顺序配色）。
    pub groups: Vec<String>,
}

/// 手动执行的结果：立即开始，或加入了队列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunNowOutcome {
    Started,
    Queued,
}

/// 要告诉用户的一件事：执行失败、没执行，或“桌面通知”动作发出的一条通知。
///
/// 引擎只说发生了什么；发系统通知还是页面提示由宿主决定（桌面端：想要系统通知且软件不在
/// 前台时发系统通知；网页只有页面提示）。失败和没执行只带代码，文字由显示的一方按语言拼；
/// 桌面通知的标题和正文是用户写的，变量已经填好，原样显示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationNotice {
    Failed {
        server_id: String,
        task_id: String,
        task_name: String,
        run_id: String,
        error: RunError,
        /// 任务设置成了系统通知。
        system: bool,
    },
    Skipped {
        server_id: String,
        task_id: String,
        task_name: String,
        skip: SkippedTrigger,
        /// 任务设置成了系统通知。
        system: bool,
    },
    /// “桌面通知”动作；点开时打开发出它的那次执行。
    Message {
        server_id: String,
        task_id: String,
        task_name: String,
        run_id: String,
        title: String,
        body: String,
    },
}

impl AutomationNotice {
    /// 想要系统通知：失败和没执行看任务设置，桌面通知动作总是想要。
    pub fn wants_system(&self) -> bool {
        match self {
            Self::Failed { system, .. } | Self::Skipped { system, .. } => *system,
            Self::Message { .. } => true,
        }
    }

    pub fn server_id(&self) -> &str {
        match self {
            Self::Failed { server_id, .. }
            | Self::Skipped { server_id, .. }
            | Self::Message { server_id, .. } => server_id,
        }
    }
}

/// 任务状态有变化（进度、结束、自动停用），前端据此刷新。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationChanged {
    pub server_id: String,
    /// 为空表示这台服务器的任务文件被软件外面改过，整个列表都要刷新。
    pub task_id: String,
}

/// 日程里一个启用中的定时任务将来会执行的时间点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationPlannedRun {
    pub task_id: String,
    pub task_name: String,
    /// 计划中的时间点，按等间隔分段（和错过的记录一样）。
    pub times: Vec<TimeSegment>,
}

/// 点开提醒或通知后要打开的记录，和页面提示“查看”跳转用的参数一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTarget {
    pub server_id: String,
    pub task_id: String,
    /// `runs`（执行记录）或 `skipped`（未执行）。
    pub view: String,
    /// 未执行记录的时间：任务已经删除时按这一天去找这条记录。执行记录按编号直接取，不带它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_id: Option<String>,
}

/// 推给页面的提醒：宿主按软件语言拼好的标题和正文、点开要打开的记录。
/// 系统通知用同样的文字和记录，页面只负责显示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationNoticeView {
    pub notice: AutomationNotice,
    pub title: String,
    pub body: String,
    pub target: OpenTarget,
}

impl OpenTarget {
    /// 点开这条提醒要打开的记录（系统通知和页面提示都用它）。
    pub fn for_notice(notice: &AutomationNotice) -> Self {
        match notice {
            AutomationNotice::Failed { server_id, task_id, run_id, .. }
            | AutomationNotice::Message { server_id, task_id, run_id, .. } => Self {
                server_id: server_id.clone(),
                task_id: task_id.clone(),
                view: "runs".into(),
                at: None,
                run_id: Some(run_id.clone()),
                skip_id: None,
            },
            AutomationNotice::Skipped { server_id, task_id, skip, .. } => Self {
                server_id: server_id.clone(),
                task_id: task_id.clone(),
                view: "skipped".into(),
                at: Some(skip.at),
                run_id: None,
                skip_id: Some(skip.id.clone()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_and_triggers_match_the_frontend_shape() {
        let action: AutomationAction = serde_json::from_value(serde_json::json!({
            "kind": "listen",
            "id": "a1",
            "matcher": { "event": "player_chat", "players": [], "keyword": "hi", "body_pattern": "" },
            "timeout_seconds": 60,
            "on_match": [{ "kind": "command", "id": "a2", "text": "say hi", "when_unmet": "skip" }],
            "on_timeout": []
        }))
        .expect("listen action");
        assert!(
            matches!(&action, AutomationAction::Listen { on_match, .. } if on_match.len() == 1)
        );

        let trigger: AutomationTrigger = serde_json::from_value(serde_json::json!({
            "kind": "event", "event": "custom", "players": [], "keyword": "", "body_pattern": "x"
        }))
        .expect("event trigger");
        assert!(
            matches!(trigger, AutomationTrigger::Event(EventMatcher { body_pattern, .. }) if body_pattern == "x")
        );
    }

    #[test]
    fn count_includes_both_listen_branches() {
        let say = |id: &str| AutomationAction::Command {
            id: id.into(),
            text: "say".into(),
            when_unmet: WhenUnmet::Skip,
        };
        let listen = AutomationAction::Listen {
            id: "l".into(),
            matcher: EventMatcher {
                event: AutomationEventKind::ServerReady,
                players: vec![],
                keyword: String::new(),
                prefix_pattern: String::new(),
                body_pattern: String::new(),
            },
            timeout_seconds: 10,
            on_match: vec![say("m1"), say("m2")],
            on_timeout: vec![say("t1")],
        };
        assert_eq!(AutomationAction::count(&[say("a"), listen, say("b")]), 6);
    }

    #[test]
    fn task_flattens_the_draft() {
        let task = AutomationTask {
            id: "t1".into(),
            draft: AutomationTaskDraft {
                server_id: "s1".into(),
                name: "n".into(),
                icon: None,
                icon_color: None,
                enabled: true,
                trigger: AutomationTrigger::Schedule { cron_expression: "0 0 4 * * *".into() },
                actions: vec![],
                settings: AutomationSettings::default(),
            },
            next_run_at: None,
            last_run: None,
            skipped_unseen: 0,
            run_count: 0,
            running: None,
            once_passed: false,
            is_once: false,
            can_enqueue: false,
            revision: "r1".into(),
            time_zone: None,
        };
        let value = serde_json::to_value(&task).unwrap();
        assert_eq!(value["server_id"], "s1");
        assert_eq!(value["trigger"]["cron_expression"], "0 0 4 * * *");
    }
}
