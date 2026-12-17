/**
 * 自动任务的前端数据结构与接口，和后端 `sealantern_contract::automation` 一一对应。
 *
 * 界面上的文字由前端按界面语言翻译：步骤带动作快照，错误带代码和参数。只有系统通知、
 * 页面提示、托盘、控制台说明行这些后端自己显示或拼好的文字由后端翻译（`crates/i18n`）。
 */

import { invoke } from "@api/invoke";
import { isBrowserEnv, tauriInvoke } from "@api/tauri";

// ---------------------------------------------------------------------------
// 触发方式
// ---------------------------------------------------------------------------

/** 从服务器日志识别的事件。 */
export type LogEventKind =
  | "player_join"
  | "player_leave"
  | "player_login"
  | "player_chat"
  | "player_advancement"
  | "server_ready"
  | "server_lag";

/** 从进程状态得到的事件。 */
export type StateEventKind = "server_started" | "server_stopped" | "server_crashed";

export type AutomationEventKind = LogEventKind | StateEventKind | "custom";

/** 事件匹配条件：触发方式和「监听」动作共用。 */
export interface EventMatcher {
  event: AutomationEventKind;
  /** 只对这些玩家生效（空表示所有玩家），仅玩家类事件。 */
  players: string[];
  /** 聊天消息需包含的关键词（空表示不限），仅聊天事件。 */
  keyword: string;
  /**
   * 自定义规则（仅 custom）：两个正则，分别匹配一行日志的前缀和正文（见 LogPart），
   * 写法一样，至少填一个，都填时要同时满足；命名分组即变量。空的表示不限。
   */
  prefix_pattern: string;
  body_pattern: string;
}

/**
 * 一行日志的两段。前缀是服务器写的时间、级别、线程、插件名，玩家冒充不了；正文是去掉前缀后的
 * 内容，可能是玩家打的字。认不出前缀的行没有前缀，正文就是整行。
 */
export type LogPart = "prefix" | "body";

/** 编辑页上两段的先后：和日志里一样，前缀在前。 */
export const LOG_PARTS: readonly LogPart[] = ["prefix", "body"];

export type AutomationTrigger =
  | { kind: "schedule"; cron_expression: string }
  | ({ kind: "event" } & EventMatcher);

// ---------------------------------------------------------------------------
// 动作
// ---------------------------------------------------------------------------

/** 条件不满足时（例如启动时服务器已在运行）的处理方式。 */
export type WhenUnmet = "fail" | "skip";

export type BackupContent = "core" | "config" | "plugins" | "world" | "logs";

/** 比较符。两边都是数字时按数值比；否则按文字比，文字只能等于、不等于。 */
export type CompareOp = "eq" | "ne" | "gt" | "lt" | "ge" | "le";

/** 一个条件：两边是可以带 `{变量}` 和 `{= 表达式}` 的文字。 */
export interface Condition {
  left: string;
  op: CompareOp;
  right: string;
}

/**
 * 一组条件：全部满足（且）或任一满足（或）。组里可以再放组，例如“A 且（B 或 C）”。
 * 判断和循环的退出条件共用。
 */
export interface ConditionGroup {
  join: "all" | "any";
  items: ConditionItem[];
}

/** 条件组里的一项：一个条件，或者一个子组。 */
export type ConditionItem =
  | ({ kind: "condition" } & Condition)
  | ({ kind: "group" } & ConditionGroup);

/** 循环的退出条件：每轮开始前还是结束后判断。 */
export interface LoopExit {
  check: "before_round" | "after_round";
  condition: ConditionGroup;
}

export type AutomationAction =
  | { kind: "command"; id: string; text: string; when_unmet: WhenUnmet }
  | { kind: "wait"; id: string; seconds: number }
  | {
      kind: "start";
      id: string;
      wait_ready: boolean;
      timeout_seconds: number;
      when_unmet: WhenUnmet;
    }
  | { kind: "stop"; id: string; force_after_seconds: number | null; when_unmet: WhenUnmet }
  | { kind: "restart"; id: string; wait_ready: boolean; timeout_seconds: number }
  | {
      kind: "backup";
      id: string;
      contents: BackupContent[];
      /** 服务器正在运行时：跳过、失败，或先停服、备份后再启动。 */
      when_running: "skip" | "fail" | "stop_and_resume";
    }
  | { kind: "notify"; id: string; title: string; message: string }
  | {
      kind: "listen";
      id: string;
      matcher: EventMatcher;
      timeout_seconds: number;
      on_match: AutomationAction[];
      on_timeout: AutomationAction[];
    }
  | { kind: "record_start"; id: string }
  | { kind: "record_stop"; id: string }
  | { kind: "end"; id: string; success: boolean }
  | {
      /** 判断：条件成立执行 `on_true`，否则执行 `on_false`。 */
      kind: "if";
      id: string;
      condition: ConditionGroup;
      on_true: AutomationAction[];
      on_false: AutomationAction[];
    }
  | {
      /**
       * 循环：最多 `times` 轮（可带变量和表达式，算出来必须是 1 到 200 的整数），
       * 第几轮放在变量 `variable` 里。设了退出条件时，跑满仍未满足就执行 `on_exit_unmet`
       * （没设退出条件时为空）。
       */
      kind: "loop";
      id: string;
      times: string;
      variable: string;
      exit: LoopExit | null;
      body: AutomationAction[];
      on_exit_unmet: AutomationAction[];
    }
  | {
      /** 设置变量：外层已有就改它的值，没有就在当前这一层新建。 */
      kind: "set_variable";
      id: string;
      name: string;
      value: string;
    }
  | { kind: "break"; id: string }
  | { kind: "continue"; id: string };

export type AutomationActionKind = AutomationAction["kind"];

// ---------------------------------------------------------------------------
// 执行规则
// ---------------------------------------------------------------------------

export interface AutomationSettings {
  /** 任务正在运行时又被触发：跳过，或排队。 */
  when_running: "skip" | "queue";
  queue_limit: number;
  /** 每分钟最多执行几次（按过去 60 秒滚动计算）。 */
  rate_limit_per_minute: number;
  /** 有触发没执行（次数保护拦截、执行中跳过、队列已满）时的提醒方式。 */
  skip_notice: "page" | "system";
  /** 执行失败时的提醒方式。 */
  failure_notice: "off" | "page" | "system";
  /** 软件未运行期间错过的定时触发是否补跑，以及最多补跑几次。 */
  catch_up: boolean;
  catch_up_limit: number;
  /** 分支（监听、判断、循环）的最大嵌套层数。 */
  max_depth: number;
  /** 监听动作的最长等待时间（秒）。 */
  listen_max_seconds: number;
  /** 只保留最近 N 次执行记录，null 表示不限。 */
  keep_runs: number | null;
  /**
   * 自动触发最多执行几次，满了之后任务自动停用；null 表示不限。
   * 手动执行不计入；修改次数或重新启用后重新计数。
   */
  max_runs: number | null;
}

// ---------------------------------------------------------------------------
// 任务与执行记录
// ---------------------------------------------------------------------------

export type RunStatus =
  /** 触发时上一次还没执行完，按“排队等待”设置在队列里等着。 */
  | "queued"
  | "running"
  | "succeeded"
  | "succeeded_with_skips"
  | "failed"
  | "cancelled"
  | "interrupted"
  | "missed";

export interface AutomationTaskDraft {
  server_id: string;
  name: string;
  /** 图标名（见 taskIcons.ts），为空时按触发方式显示默认图标。 */
  icon: string | null;
  /** 图标线条的预设颜色名，为空时跟随触发方式。 */
  icon_color: string | null;
  enabled: boolean;
  trigger: AutomationTrigger;
  actions: AutomationAction[];
  settings: AutomationSettings;
}

/** 后端给出的说明：代码加参数，前端按 `automation.msg_<code>` 翻译。 */
export interface RunMessage {
  code: string;
  params: Record<string, string | number>;
}

/** 执行失败的原因；`step` 为空时和具体步骤无关（例如软件退出）。 */
export interface RunError {
  /** 第几步（见 `RunStep.number`）。 */
  step: number | null;
  message: RunMessage;
}

export interface AutomationTask extends AutomationTaskDraft {
  id: string;
  next_run_at: string | null;
  /** 上一次执行完的摘要；`id` 是这次执行的编号，打开记录时按它定位。 */
  last_run: { id: string; at: string; status: RunStatus; error: RunError | null } | null;
  /** 上次查看之后没执行的触发次数，打开“未执行”列表后清零。 */
  skipped_unseen: number;
  /** 自动触发已经执行的次数，用来和 `settings.max_runs` 比较；修改次数或重新启用时清零。 */
  run_count: number;
  /** 单次任务的时间已经过了（不会再执行，启用前要先改时间）。 */
  once_passed: boolean;
  /** 是不是单次执行的定时。 */
  is_once: boolean;
  /** 正在执行时，现在点「立即执行」能不能排到后面（设成排队等待、队列没满）。 */
  can_enqueue: boolean;
  /** 任务文件内容的版本号：保存时带回去，文件在这之后被软件外面改过就拒绝保存（file_changed）。 */
  revision: string;
  /** 定时按哪个时区算（后端本机的）；网页端浏览器在别的时区时按它说明时间。 */
  time_zone: string | null;
  /** 正在执行时的进度。 */
  running: {
    /** 正在执行的这一次（取消时传给后端，确认取消的是这一次）。 */
    run_id: string;
    /** 正在执行第几步（见 `RunStep.number`）和任务一共几步（含分支里的）。 */
    step: number;
    total: number;
    /** 正在执行的动作。 */
    action: AutomationAction;
    /** 在循环里时，最内层循环的第几轮和总轮数。 */
    round: { current: number; total: number } | null;
    /** 排在这一次后面等着执行的次数。 */
    queued: number;
    /** 现在能不能取消：最后一步正处在不能中途停的阶段（重启、备份）时为否，后端也会拒绝。 */
    cancellable: boolean;
  } | null;
}

/** 读不出来、不会运行的任务文件（或写坏了的设置文件）。改好后自动恢复。 */
export interface AutomationFileProblem {
  /** 文件名（tasks/ 下的，或 settings.yaml）。 */
  file: string;
  task_id: string | null;
  task_name: string | null;
  /** 出问题的位置（从 1 起）；内容检查的问题给出第几步。 */
  line: number | null;
  column: number | null;
  step: number | null;
  message: RunMessage;
}

export interface RunStep {
  /** 第几步：从上往下连续数，分支里的也接着数，和编辑页的编号一致；执行时算好存下。 */
  number: number;
  /** 在循环里时，从外层到内层每个循环的第几轮；不在循环里为空。 */
  rounds: number[];
  /** 执行时的动作（带分支的动作不带分支内容）。 */
  action: AutomationAction;
  status: "succeeded" | "skipped" | "failed" | "running";
  at: string;
  message: RunMessage | null;
  /** 判断、循环退出条件算出来的结果（两边替换后的实际值）。 */
  checks: ConditionCheck[];
}

/** 条件的表达式写法解析出来的结果：条件树，或者写错的地方（行、列从 1 起）。 */
export interface ConditionTextParse {
  condition: ConditionGroup | null;
  error: { line: number; column: number; message: RunMessage } | null;
}

/** 编辑页查询任务内容的结果（规则都在后端，前端只显示）。 */
export interface DraftInspection {
  /** 所有问题：任务本身的和每一步的，规则和保存时的检查是同一份。 */
  issues: DraftIssue[];
  /** 定时触发的下次执行时间（预览用）；不是定时、写法有误或单次时间已过时为空。 */
  next_run_at: string | null;
  /** 定时按哪个时区算（后端本机的）；取不到时为空。 */
  time_zone: string | null;
  /** 是不是单次执行的定时（总执行次数固定为 1）。 */
  is_once: boolean;
  /** 「每隔几分钟」的上限。 */
  interval_max_minutes: number;
  /** 每一处能用哪些变量。 */
  variables: DraftVariables;
  /** 循环体里没有会停下来等的步骤的循环（所有轮次会一口气跑完），后端按步骤会不会花时间算。 */
  loops_without_wait: string[];
}

/** 编辑页上各处能用的变量，规则和执行时一致（后端算）。 */
export interface DraftVariables {
  /** 触发的事件带出的变量；定时触发为空。 */
  trigger: string[];
  /** 每一步能用的变量，按步骤 id。 */
  steps: Record<string, string[]>;
  /** 每个监听步骤等到的事件带出的变量，按步骤 id。 */
  listens: Record<string, string[]>;
}

/**
 * 出问题的输入项。name/actions/schedule/settings 是任务本身的；step 是整步的问题；
 * pattern 是自定义规则（触发方式和监听步骤都用）；name 也是设置变量的变量名（看 action_id）。
 */
export type IssueField =
  | "name"
  | "actions"
  | "schedule"
  | "settings"
  | "step"
  | "command"
  | "title"
  | "message"
  | "seconds"
  | "timeout"
  | "contents"
  | "prefix_pattern"
  | "body_pattern"
  | "condition"
  | "times"
  | "variable"
  | "value";

/** 编辑页上的一个问题：哪一步（任务本身的为 null）、哪个输入项，按 `automation.error_<code>` 翻译。 */
export interface DraftIssue {
  action_id: string | null;
  field: IssueField;
  message: RunMessage;
}

/** 一个条件的判断结果。 */
export interface ConditionCheck {
  left: string;
  op: CompareOp;
  right: string;
  met: boolean;
}

export interface AutomationRun {
  id: string;
  task_id: string;
  task_name: string;
  /** 任务已被删除，记录仍保留。 */
  task_deleted: boolean;
  trigger: {
    kind: "schedule" | "event" | "manual";
    event?: AutomationEventKind;
    /** 触发时带来的变量，例如 { player: "Steve" }。 */
    variables: Record<string, string>;
    /** 补跑：原定的触发时间（错过的那个时间点）。 */
    scheduled_at?: string;
    /** 定时触发对应的计划时间（准点的和补跑的都有）：后端用来认出同一个时间点，界面不显示。 */
    planned_at?: string;
  };
  /**
   * 排过队时是进入队列（触发）的时间，没排队为 null。
   * 状态为 queued 时还没开始，started_at 和它相同。
   */
  queued_at: string | null;
  started_at: string;
  finished_at: string | null;
  status: RunStatus;
  error: RunError | null;
  steps: RunStep[];
  /** 记录下来的控制台输出（按段）。 */
  recordings: string[][];
  /**
   * 状态为 missed 时：这一段错过的所有时间点，按等间隔分段、从早到晚。
   * started_at、finished_at 是第一个和最后一个。
   */
  missed?: TimeSegment[];
  /**
   * 错过的太多（超过这么多次）时没有逐个列出：`missed` 为空，只有 started_at 到
   * finished_at 这一段。
   */
  missed_over?: number | null;
}

/** 一段等间隔的时间点：从 start 起每隔 step_seconds 秒一次，共 count 次（只有一次时间隔为 0）。错过的记录、日程里计划中的时间都用它表示。 */
export interface TimeSegment {
  start: string;
  step_seconds: number;
  count: number;
}

/**
 * 分页接着取的位置：上一页最后一条的时间和编号（同一毫秒有好几条时靠编号接着取，
 * 跨页不漏也不重复）。
 */
export interface PageCursor {
  at: string;
  id: string;
}

/** 任务的进度或状态变了，页面据此刷新。 */
export interface AutomationChanged {
  server_id: string;
  /** 为空表示这台服务器的任务文件被软件外面改过，整个列表都要刷新。 */
  task_id: string;
}

/**
 * 一个订阅：调用它取消订阅。`ready` 在监听真正注册好之后完成（注册失败也完成，不会一直等）：
 * 要「先监听、再让宿主改成直接推送」的地方等它，不然中间推的会丢。
 */
export type Subscription = (() => void) & { ready: Promise<void> };

/** 订阅后端推送的事件；网页模式还没有推送通道，是空操作。 */
function subscribe<T>(event: string, handler: (payload: T) => void): Subscription {
  if (isBrowserEnv()) return Object.assign(() => {}, { ready: Promise.resolve() });
  let unlisten: (() => void) | null = null;
  let disposed = false;
  const ready = (async () => {
    try {
      const { listen } = await import("@tauri-apps/api/event");
      const stop = await listen<T>(event, (message) => handler(message.payload));
      if (disposed) stop();
      else unlisten = stop;
    } catch (error) {
      console.error(`Failed to listen to ${event}:`, error);
    }
  })();
  return Object.assign(
    () => {
      disposed = true;
      unlisten?.();
    },
    { ready },
  );
}

/**
 * 保存失败是因为任务文件在打开之后被软件外面改过。桌面端错误是代码 `file_changed`，
 * 网页端是后端的英文说明。
 */
export function isFileChangedError(error: unknown): boolean {
  const text = String(error);
  return text.includes("file_changed") || text.includes("changed outside the app");
}

export const automationApi = {
  list(serverId: string): Promise<AutomationTask[]> {
    return invoke("list_automation_tasks", { server_id: serverId });
  },
  get(serverId: string, taskId: string): Promise<AutomationTask | null> {
    return invoke("get_automation_task", { server_id: serverId, task_id: taskId });
  },
  create(draft: AutomationTaskDraft): Promise<AutomationTask> {
    return invoke("create_automation_task", { draft });
  },
  /** `revision` 是打开编辑时任务的版本号：文件在那之后被外面改过时保存失败（file_changed）。 */
  update(
    serverId: string,
    taskId: string,
    draft: AutomationTaskDraft,
    revision: string | null,
  ): Promise<AutomationTask> {
    return invoke("update_automation_task", {
      server_id: serverId,
      task_id: taskId,
      draft,
      revision,
    });
  },
  /** 读不出来、不会运行的任务文件。 */
  fileProblems(serverId: string): Promise<AutomationFileProblem[]> {
    return invoke("list_automation_file_problems", { server_id: serverId });
  },
  /** `revision` 是确认删除时看到的版本：之后文件在软件外被改过时拒绝（`file_changed`）。 */
  delete(serverId: string, taskId: string, revision: string): Promise<void> {
    return invoke("delete_automation_task", { server_id: serverId, task_id: taskId, revision });
  },
  setEnabled(serverId: string, taskId: string, enabled: boolean): Promise<AutomationTask> {
    return invoke("set_automation_task_enabled", {
      server_id: serverId,
      task_id: taskId,
      enabled,
    });
  },
  /** 立即执行；任务正在执行时加入队列。 */
  run(serverId: string, taskId: string): Promise<"started" | "queued"> {
    return invoke("run_automation_task", { server_id: serverId, task_id: taskId });
  },
  /**
   * 取消正在执行的 `runId` 这一次，队列里的下一次接着开始。
   * 正在执行的已经不是这一次时后端什么都不做，连点或页面没刷新也不会取消下一次。
   */
  cancel(serverId: string, taskId: string, runId: string): Promise<void> {
    return invoke("cancel_automation_run", {
      server_id: serverId,
      task_id: taskId,
      run_id: runId,
    });
  },
  /** 某个任务没执行的触发，从新到旧分页；`before` 传上一页最后一条（第一页为空）。 */
  skippedTriggers(
    serverId: string,
    taskId: string,
    before: PageCursor | null,
    limit = 30,
  ): Promise<SkippedTriggerPage> {
    return invoke("list_automation_skipped", {
      server_id: serverId,
      task_id: taskId,
      before: before?.at ?? null,
      before_id: before?.id ?? null,
      limit,
    });
  },
  /** 某个服务器在一段时间内没执行的触发（包括已删除任务的），日程视图用。 */
  skippedBetween(serverId: string, from: Date, to: Date): Promise<SkippedTrigger[]> {
    return invoke("list_automation_skipped_between", {
      server_id: serverId,
      from: from.toISOString(),
      to: to.toISOString(),
    });
  },
  /**
   * 某个服务器在一段时间内计划执行的时间点，日程视图用。由后端按实际执行用的定时规则计算：
   * 只算启用中的定时任务，从现在起，设了总执行次数的只算到剩余次数。
   */
  plannedBetween(serverId: string, from: Date, to: Date): Promise<AutomationPlannedRun[]> {
    return invoke("list_automation_planned_between", {
      server_id: serverId,
      from: from.toISOString(),
      to: to.toISOString(),
    });
  },
  /** 按编号取一次执行（包括已删除任务的），从提醒打开详情时用。 */
  getRun(serverId: string, runId: string): Promise<AutomationRun | null> {
    return invoke("get_automation_run", { server_id: serverId, run_id: runId });
  },
  /** 用和执行时相同的引擎、这台服务器的前缀测试一条自定义规则。 */
  testPattern(
    serverId: string,
    part: LogPart,
    pattern: string,
    lines: string[],
  ): Promise<PatternTest> {
    return invoke("test_automation_pattern", { server_id: serverId, part, pattern, lines });
  },
  /** 新任务的默认执行规则。 */
  defaultSettings(): Promise<AutomationSettings> {
    return invoke("get_automation_default_settings");
  },
  /** 条件树写成表达式并排好格式（条件弹窗切到“表达式”时用）。 */
  formatCondition(condition: ConditionGroup): Promise<string> {
    return invoke("format_automation_condition", { condition });
  },
  /** 表达式解析成条件树，写错时给出位置。 */
  parseCondition(text: string): Promise<ConditionTextParse> {
    return invoke("parse_automation_condition", { text });
  },
  /** 编辑页查询任务内容：所有问题（保存时后端用同一份规则把关）、下次执行时间预览等。 */
  inspectDraft(draft: AutomationTaskDraft): Promise<DraftInspection> {
    return invoke("inspect_automation_draft", { draft });
  },
  /** 这台服务器的日志格式（编辑页提示和规则测试用）。 */
  logFormat(serverId: string): Promise<AutomationLogFormat> {
    return invoke("get_automation_log_format", { server_id: serverId });
  },
  /** 改这台服务器手动填写的日志前缀；`null` 改回自动识别。正则写错时后端拒绝。 */
  setLogPrefix(serverId: string, prefix: string | null): Promise<AutomationLogFormat> {
    return invoke("set_automation_log_prefix", { server_id: serverId, prefix });
  },
  /** 试一个还没保存的日志前缀：每行拆成前缀和正文，前缀对不上的行只有正文。 */
  testLogPrefix(prefix: string, lines: string[]): Promise<PatternTest> {
    return invoke("test_automation_log_prefix", { prefix, lines });
  },
  /** 看过“未执行”列表后，把任务卡片上的未执行次数清零。 */
  markSkippedSeen(serverId: string, taskId: string): Promise<void> {
    return invoke("mark_automation_skipped_seen", { server_id: serverId, task_id: taskId });
  },
  /** 订阅提醒，返回取消订阅的函数：标题、正文由宿主按软件语言拼好，页面直接显示。 */
  onNotice(handler: (view: AutomationNoticeView) => void): Subscription {
    return subscribe("automation-notice", handler);
  },
  /** 订阅任务状态变化，返回取消订阅的函数。 */
  onChanged(handler: (change: AutomationChanged) => void): Subscription {
    return subscribe("automation-changed", handler);
  },
  /** 订阅“点开了系统通知”：收到后用 takeOpenTarget 取要打开的记录。 */
  onOpenRequest(handler: () => void): Subscription {
    return subscribe("automation-open", handler);
  },
  /**
   * 页面开始监听后调用：宿主之后直接发页面提示；取走之前存着的（页面还没加载、窗口不在时
   * 发生的）。网页端没有推送通道，收不到提醒（等上游的推送通道），返回空。
   */
  async takePageNotices(): Promise<AutomationNoticeView[]> {
    if (isBrowserEnv()) return [];
    return tauriInvoke<AutomationNoticeView[]>("take_automation_page_notices");
  },
  /** 取走点开系统通知要打开的记录（只有桌面端有系统通知）。 */
  async takeOpenTarget(): Promise<AutomationOpenTarget | null> {
    if (isBrowserEnv()) return null;
    return tauriInvoke<AutomationOpenTarget | null>("take_automation_open_target");
  },
  /** 正在执行和排队中的执行，按执行顺序。 */
  activeRuns(serverId: string, taskId: string): Promise<AutomationRun[]> {
    return invoke("list_automation_active_runs", { server_id: serverId, task_id: taskId });
  },
  /** 把排队中的执行移出队列，传 "all" 清空整个队列。 */
  dequeue(serverId: string, taskId: string, runIds: string[] | "all"): Promise<void> {
    return invoke("dequeue_automation_runs", {
      server_id: serverId,
      task_id: taskId,
      run_ids: runIds === "all" ? null : runIds,
    });
  },
  /** 某服务器在时间区间内的执行记录（含已删除任务的记录）。 */
  runs(serverId: string, from: Date, to: Date): Promise<AutomationRun[]> {
    return invoke("list_automation_runs", {
      server_id: serverId,
      from: from.toISOString(),
      to: to.toISOString(),
    });
  },
  /** 某个任务的执行记录，从新到旧分页；`before` 传上一页最后一条（第一页为空）。 */
  taskRuns(
    serverId: string,
    taskId: string,
    before: PageCursor | null,
    limit = 30,
  ): Promise<AutomationRunPage> {
    return invoke("list_automation_task_runs", {
      server_id: serverId,
      task_id: taskId,
      before: before?.at ?? null,
      before_id: before?.id ?? null,
      limit,
    });
  },
};

/** 触发了但没执行的原因：次数保护拦截、正在执行时跳过、排队已满。 */
export type SkipReason = "rate_limit" | "running" | "queue_full";

/** 日程里“计划中”的执行：一个启用中的定时任务将来会执行的时间点，按等间隔分段。 */
export interface AutomationPlannedRun {
  task_id: string;
  task_name: string;
  times: TimeSegment[];
}

/** 一次没执行的触发。 */
export interface SkippedTrigger {
  id: string;
  task_id: string;
  /** 和执行记录一样，任务删除后保留名字和记录，日程里还能查到。 */
  task_name: string;
  task_deleted: boolean;
  at: string;
  reason: SkipReason;
  /** 当时生效的上限：次数保护是每分钟次数，队列已满是排队条数；执行中跳过为 null。 */
  limit: number | null;
  trigger: AutomationRun["trigger"];
}

export interface SkippedTriggerPage {
  items: SkippedTrigger[];
  has_more: boolean;
}

/**
 * 推给页面的提醒（执行失败、没执行、“桌面通知”动作）：宿主按软件语言拼好的标题和正文、
 * 点开要打开的记录。发系统通知还是页面提示由宿主决定：桌面端想要系统通知且软件不在前台时
 * 发系统通知，不推到这里。网页端现在收不到（还没有推送通道，见 `subscribe`）。
 */
export interface AutomationNoticeView {
  notice: AutomationNotice;
  title: string;
  body: string;
  target: AutomationOpenTarget;
}

export type AutomationNotice =
  | {
      kind: "failed";
      server_id: string;
      task_id: string;
      task_name: string;
      run_id: string;
      error: RunError;
      /** 任务设成了系统通知。 */
      system: boolean;
    }
  | {
      kind: "skipped";
      server_id: string;
      task_id: string;
      task_name: string;
      skip: SkippedTrigger;
      system: boolean;
    }
  | {
      /** “桌面通知”动作：标题和正文里的变量已经填好，原样显示；点开打开发出它的那次执行。 */
      kind: "message";
      server_id: string;
      task_id: string;
      task_name: string;
      run_id: string;
      title: string;
      body: string;
    };

/** 点开提醒或通知后要打开的记录：执行记录（runs）或未执行（skipped）里的某一条。 */
export interface AutomationOpenTarget {
  server_id: string;
  task_id: string;
  view: "runs" | "skipped";
  /** 未执行记录的时间：任务已经删除时按这一天去找这条记录。执行记录按编号直接取，不带它。 */
  at?: string;
  run_id?: string;
  skip_id?: string;
}

export interface AutomationRunPage {
  runs: AutomationRun[];
  has_more: boolean;
}

/** 日志格式认得怎么样：校准过、按核心类型、手动填写、认不出（内置日志事件不会触发）。 */
export type LogFormatStatus = "calibrated" | "core" | "manual" | "unknown";

export interface AutomationLogFormat {
  status: LogFormatStatus;
  /** 去掉前缀用的正则（手动填写时就是填的那个）；认不出时为空，自定义规则匹配整行。 */
  prefix: string | null;
  /**
   * 自动识别的结果（日志格式弹窗的“自动识别”页显示）：没手动填时和上面一样；
   * 手动填了时不再校准，是核心类型的内置格式（core 或 unknown）。
   */
  auto_status: LogFormatStatus;
  auto_prefix: string | null;
}

/** 规则测试里一段文字：识别出的前缀、没匹配的正文、匹配部分、命名分组。 */
export interface PatternSegment {
  text: string;
  kind: "prefix" | "text" | "match" | "group";
  group?: string;
}

export interface PatternTestLine {
  /** 按顺序拼起来就是去掉颜色码的原文。 */
  segments: PatternSegment[];
  /** 匹配上时带出的变量，没匹配上为空。 */
  variables: Record<string, string> | null;
}

export interface PatternTest {
  /**
   * 正则写错时的说明：常见的几种是 `regex_<种类>`（带第几个字符 `at`），其余是
   * `pattern_invalid`（带正则引擎的英文原文 `detail`）。按 `automation.error_<code>` 翻译。
   */
  error: RunMessage | null;
  lines: PatternTestLine[];
  /** 正则里的命名分组，按出现的顺序（按这个顺序配色）。 */
  groups: string[];
}
