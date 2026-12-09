/**
 * 自动任务的前端数据结构与接口，和后端 `sealantern_contract::automation` 一一对应。
 *
 * 给人看的文字不由后端生成：步骤带动作快照，错误带代码和参数，这里按界面语言翻译。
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
  /** 自定义正则，匹配整行日志；命名分组即变量。 */
  pattern: string;
}

export type AutomationTrigger =
  | { kind: "schedule"; cron_expression: string }
  | ({ kind: "event" } & EventMatcher);

// ---------------------------------------------------------------------------
// 动作
// ---------------------------------------------------------------------------

/** 条件不满足时（例如启动时服务器已在运行）的处理方式。 */
export type WhenUnmet = "fail" | "skip";

export type BackupContent = "core" | "config" | "plugins" | "world" | "logs";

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
  | { kind: "end"; id: string; success: boolean };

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
  /** 监听分支的最大嵌套层数。 */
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

export function defaultAutomationSettings(): AutomationSettings {
  return {
    when_running: "skip",
    queue_limit: 5,
    rate_limit_per_minute: 10,
    skip_notice: "page",
    failure_notice: "page",
    catch_up: false,
    catch_up_limit: 1,
    max_depth: 3,
    listen_max_seconds: 3600,
    keep_runs: null,
    max_runs: null,
  };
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

/** 步骤在动作树里的位置，例如 `[3, "on_match", 1]` 是第 3 步“监听到了”分支的第 1 步。 */
export type StepPathPart = number | "on_match" | "on_timeout";

/** 执行失败的原因；`step` 为空时和具体步骤无关（例如软件退出）。 */
export interface RunError {
  step: StepPathPart[] | null;
  message: RunMessage;
}

export interface AutomationTask extends AutomationTaskDraft {
  id: string;
  next_run_at: string | null;
  last_run: { at: string; status: RunStatus; error: RunError | null } | null;
  /** 上次查看之后没执行的触发次数，打开“未执行”列表后清零。 */
  skipped_unseen: number;
  /** 自动触发已经执行的次数，用来和 `settings.max_runs` 比较；修改次数或重新启用时清零。 */
  run_count: number;
  /** 正在执行时的进度。 */
  running: {
    step: number;
    total: number;
    /** 正在执行的动作。 */
    action: AutomationAction;
    /** 排在这一次后面等着执行的次数。 */
    queued: number;
  } | null;
}

export interface RunStep {
  path: StepPathPart[];
  /** 执行时的动作（监听动作不带分支内容）。 */
  action: AutomationAction;
  status: "succeeded" | "skipped" | "failed" | "running";
  at: string;
  message: RunMessage | null;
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
  missed?: MissedSegment[];
}

/** 一段等间隔的错过时间点：从 start 起每隔 step_seconds 秒一次，共 count 次（只有一次时间隔为 0）。 */
export interface MissedSegment {
  start: string;
  step_seconds: number;
  count: number;
}

/** 任务的进度或状态变了，页面据此刷新。 */
export interface AutomationChanged {
  server_id: string;
  task_id: string;
}

/** 订阅后端推送的事件；网页模式还没有推送通道，返回空操作。 */
function subscribe<T>(event: string, handler: (payload: T) => void): () => void {
  if (isBrowserEnv()) return () => {};
  let unlisten: (() => void) | null = null;
  let disposed = false;
  void (async () => {
    const { listen } = await import("@tauri-apps/api/event");
    const stop = await listen<T>(event, (message) => handler(message.payload));
    if (disposed) stop();
    else unlisten = stop;
  })();
  return () => {
    disposed = true;
    unlisten?.();
  };
}

export const automationApi = {
  list(serverId: string): Promise<AutomationTask[]> {
    return invoke("list_automation_tasks", { server_id: serverId });
  },
  get(id: string): Promise<AutomationTask | null> {
    return invoke("get_automation_task", { id });
  },
  create(draft: AutomationTaskDraft): Promise<AutomationTask> {
    return invoke("create_automation_task", { draft });
  },
  update(id: string, draft: AutomationTaskDraft): Promise<AutomationTask> {
    return invoke("update_automation_task", { id, draft });
  },
  delete(id: string): Promise<void> {
    return invoke("delete_automation_task", { id });
  },
  setEnabled(id: string, enabled: boolean): Promise<AutomationTask> {
    return invoke("set_automation_task_enabled", { id, enabled });
  },
  /** 立即执行；任务正在执行时加入队列。 */
  run(id: string): Promise<"started" | "queued"> {
    return invoke("run_automation_task", { id });
  },
  /** 取消正在执行的这一次，队列里的下一次接着开始。 */
  cancel(id: string): Promise<void> {
    return invoke("cancel_automation_run", { id });
  },
  /** 某个任务没执行的触发，从新到旧分页；`before` 传上一页最后一条的时间。 */
  skippedTriggers(
    serverId: string,
    taskId: string,
    before: string | null,
    limit = 30,
  ): Promise<SkippedTriggerPage> {
    return invoke("list_automation_skipped", {
      server_id: serverId,
      task_id: taskId,
      before,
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
  testPattern(serverId: string, pattern: string, lines: string[]): Promise<PatternTest> {
    return invoke("test_automation_pattern", { server_id: serverId, pattern, lines });
  },
  /** 这台服务器的日志格式（编辑页提示和规则测试用）。 */
  logFormat(serverId: string): Promise<AutomationLogFormat> {
    return invoke("get_automation_log_format", { server_id: serverId });
  },
  /** 看过“未执行”列表后，把任务卡片上的未执行次数清零。 */
  markSkippedSeen(taskId: string): Promise<void> {
    return invoke("mark_automation_skipped_seen", { id: taskId });
  },
  /** 订阅提醒，返回取消订阅的函数。 */
  onNotice(handler: (notice: AutomationNotice) => void): () => void {
    return subscribe("automation-notice", handler);
  },
  /** 订阅任务状态变化，返回取消订阅的函数。 */
  onChanged(handler: (change: AutomationChanged) => void): () => void {
    return subscribe("automation-changed", handler);
  },
  /** 订阅“桌面通知”动作在软件前台时改发的页面提示。 */
  onMessage(handler: (message: AutomationMessage) => void): () => void {
    return subscribe("automation-message", handler);
  },
  /** 订阅“点开了系统通知”：收到后用 takeOpenTarget 取要打开的记录。 */
  onOpenRequest(handler: () => void): () => void {
    return subscribe("automation-open", handler);
  },
  /** 取走点开系统通知要打开的记录（只有桌面端有系统通知）。 */
  async takeOpenTarget(): Promise<AutomationOpenTarget | null> {
    if (isBrowserEnv()) return null;
    return tauriInvoke<AutomationOpenTarget | null>("take_automation_open_target");
  },
  /** 正在执行和排队中的执行，按执行顺序。 */
  activeRuns(taskId: string): Promise<AutomationRun[]> {
    return invoke("list_automation_active_runs", { id: taskId });
  },
  /** 把排队中的执行移出队列，传 "all" 清空整个队列。 */
  dequeue(taskId: string, runIds: string[] | "all"): Promise<void> {
    return invoke("dequeue_automation_runs", {
      id: taskId,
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
  /** 某个任务的执行记录，从新到旧分页；`before` 传上一页最后一条的开始时间。 */
  taskRuns(
    serverId: string,
    taskId: string,
    before: string | null,
    limit = 30,
  ): Promise<AutomationRunPage> {
    return invoke("list_automation_task_runs", {
      server_id: serverId,
      task_id: taskId,
      before,
      limit,
    });
  },
};

/** 触发了但没执行的原因：次数保护拦截、正在执行时跳过、排队已满。 */
export type SkipReason = "rate_limit" | "running" | "queue_full";

/** 日程里“计划中”的一次：启用中的定时任务将来会在 `at` 执行。 */
export interface AutomationPlannedRun {
  task_id: string;
  task_name: string;
  at: string;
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
 * 执行失败或没执行时后端发来的提醒。后端按任务的提醒设置决定怎么提醒：
 * 软件在前台或设置为页面提示时发给前端弹提示框，其余情况弹系统通知。
 */
export type AutomationNotice =
  | {
      kind: "failed";
      server_id: string;
      task_id: string;
      task_name: string;
      run_id: string;
      /** 这次执行的开始时间，点开提醒时用它定位到这次执行。 */
      run_started_at: string;
      error: RunError;
      /** 任务设成了系统通知（软件不在前台时后端已经发了系统通知，不会推到这里）。 */
      system: boolean;
    }
  | {
      kind: "skipped";
      server_id: string;
      task_id: string;
      task_name: string;
      skip: SkippedTrigger;
      system: boolean;
    };

/** “桌面通知”动作发出的通知，标题和内容里的变量已经填好。点开打开发出它的那次执行。 */
export interface AutomationMessage {
  server_id: string;
  task_id: string;
  task_name: string;
  run_id: string;
  run_started_at: string;
  title: string;
  body: string;
}

/** 点开提醒或通知后要打开的记录：执行记录（runs）或未执行（skipped）里的某一条。 */
export interface AutomationOpenTarget {
  server_id: string;
  task_id: string;
  view: "runs" | "skipped";
  at: string;
  run_id?: string;
  skip_id?: string;
}

export interface AutomationRunPage {
  runs: AutomationRun[];
  has_more: boolean;
}

/** 日志格式认得怎么样：校准过、按核心类型、认不出（内置日志事件不会触发）。 */
export type LogFormatStatus = "calibrated" | "core" | "unknown";

export interface AutomationLogFormat {
  status: LogFormatStatus;
  /** 去掉前缀用的正则；认不出时为空，自定义规则匹配整行。 */
  prefix: string | null;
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
  /** 规则写错时的说明（后端正则引擎的原文）。 */
  error: string | null;
  lines: PatternTestLine[];
}
