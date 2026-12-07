/**
 * 自动任务的前端数据结构与接口。
 *
 * 这份结构同时是与后端约定的草稿：后端尚未实现，目前接口由
 * `automationMock.ts` 在内存中模拟，界面确定后再按这里的结构改后端。
 */

import { automationMock } from "@api/automationMock";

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

export interface AutomationTask extends AutomationTaskDraft {
  id: string;
  next_run_at: string | null;
  last_run: { at: string; status: RunStatus; error: string | null } | null;
  /** 上次查看之后没执行的触发次数，打开“未执行”列表后清零。 */
  skipped_unseen: number;
  /** 自动触发已经执行的次数，用来和 `settings.max_runs` 比较；修改次数或重新启用时清零。 */
  run_count: number;
  /** 正在执行时的进度。 */
  running: {
    step: number;
    total: number;
    label: string;
    /** 排在这一次后面等着执行的次数。 */
    queued: number;
  } | null;
}

export interface RunStep {
  /** 例如「3 → 监听到了 → 1」。 */
  path: string;
  label: string;
  status: "succeeded" | "skipped" | "failed" | "running";
  at: string;
  message: string | null;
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
  };
  /**
   * 排过队时是进入队列（触发）的时间，没排队为 null。
   * 状态为 queued 时还没开始，started_at 和它相同。
   */
  queued_at: string | null;
  started_at: string;
  finished_at: string | null;
  status: RunStatus;
  error: string | null;
  steps: RunStep[];
  /** 记录下来的控制台输出（按段）。 */
  recordings: string[][];
}

export const automationApi = {
  list(serverId: string): Promise<AutomationTask[]> {
    return automationMock.list(serverId);
  },
  get(id: string): Promise<AutomationTask | null> {
    return automationMock.get(id);
  },
  create(draft: AutomationTaskDraft): Promise<AutomationTask> {
    return automationMock.create(draft);
  },
  update(id: string, draft: AutomationTaskDraft): Promise<AutomationTask> {
    return automationMock.update(id, draft);
  },
  delete(id: string): Promise<void> {
    return automationMock.delete(id);
  },
  setEnabled(id: string, enabled: boolean): Promise<AutomationTask> {
    return automationMock.setEnabled(id, enabled);
  },
  /** 立即执行；任务正在执行且设置了排队时加入队列。 */
  run(id: string): Promise<"started" | "queued"> {
    return automationMock.run(id);
  },
  cancel(id: string): Promise<void> {
    return automationMock.cancel(id);
  },
  /** 某个任务没执行的触发，从新到旧分页；`before` 传上一页最后一条的时间。 */
  skippedTriggers(taskId: string, before: string | null, limit = 30): Promise<SkippedTriggerPage> {
    return automationMock.skippedTriggers(taskId, before, limit);
  },
  /** 某个服务器在一段时间内没执行的触发（包括已删除任务的），日程视图用。 */
  skippedBetween(serverId: string, from: Date, to: Date): Promise<SkippedTrigger[]> {
    return automationMock.skippedBetween(serverId, from, to);
  },
  /** 按编号取一次执行（包括已删除任务的），从提醒打开详情时用。 */
  getRun(runId: string): Promise<AutomationRun | null> {
    return automationMock.getRun(runId);
  },
  /** 看过“未执行”列表后，把任务卡片上的未执行次数清零。 */
  markSkippedSeen(taskId: string): Promise<void> {
    return automationMock.markSkippedSeen(taskId);
  },
  /** 订阅提醒，返回取消订阅的函数。 */
  onNotice(handler: (notice: AutomationNotice) => void): () => void {
    return automationMock.onNotice(handler);
  },
  /** 正在执行和排队中的执行，按执行顺序。 */
  activeRuns(taskId: string): Promise<AutomationRun[]> {
    return automationMock.activeRuns(taskId);
  },
  /** 把排队中的执行移出队列，传 "all" 清空整个队列。 */
  dequeue(taskId: string, runIds: string[] | "all"): Promise<void> {
    return automationMock.dequeue(taskId, runIds);
  },
  /** 某服务器在时间区间内的执行记录（含已删除任务的记录）。 */
  runs(serverId: string, from: Date, to: Date): Promise<AutomationRun[]> {
    return automationMock.runs(serverId, from, to);
  },
  /** 某个任务的执行记录，从新到旧分页；`before` 传上一页最后一条的开始时间。 */
  taskRuns(taskId: string, before: string | null, limit = 30): Promise<AutomationRunPage> {
    return automationMock.taskRuns(taskId, before, limit);
  },
};

/** 触发了但没执行的原因：次数保护拦截、正在执行时跳过、排队已满。 */
export type SkipReason = "rate_limit" | "running" | "queue_full";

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
      error: string;
    }
  | {
      kind: "skipped";
      server_id: string;
      task_id: string;
      task_name: string;
      skip: SkippedTrigger;
    };

export interface AutomationRunPage {
  runs: AutomationRun[];
  has_more: boolean;
}

let nextActionId = 0;

/** 生成动作的本地标识，用于编辑器里的列表 key 和选中状态。 */
export function newActionId(): string {
  nextActionId += 1;
  return `a${Date.now().toString(36)}${nextActionId}`;
}
