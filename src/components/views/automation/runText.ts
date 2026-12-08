/** 执行记录相关的图标、颜色和文案，日程视图和记录抽屉共用。 */
import type { Component } from "vue";
import {
  Ban,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  CircleSlash,
  CircleSlash2,
  Hand,
  Hourglass,
  ListX,
  Loader,
  ShieldAlert,
  SkipForward,
} from "lucide-vue-next";
import { i18n } from "@language";
import type {
  AutomationAction,
  AutomationRun,
  MissedSegment,
  RunError,
  RunMessage,
  RunStatus,
  SkipReason,
  SkippedTrigger,
  StepPathPart,
} from "@api/automation";
import { actionKindLabel, describeAction, eventLabel } from "./automationText";

/** 动作的一句话名称：类型加内容，例如“发送命令：say hi”。 */
export function actionLabel(action: AutomationAction): string {
  if (action.kind === "wait") return i18n.t("automation.step_wait", { n: action.seconds });
  const kind = actionKindLabel(action.kind);
  const detail = describeAction(action);
  return detail ? i18n.t("automation.step_label", { kind, detail }) : kind;
}

/** 步骤位置，例如“3 → 成功 → 1”。 */
export function stepPathText(path: StepPathPart[]): string {
  return path
    .map((part) =>
      part === "on_match"
        ? i18n.t("automation.branch_match")
        : part === "on_timeout"
          ? i18n.t("automation.branch_timeout")
          : String(part),
    )
    .join(" → ");
}

/** 后端给的说明代码翻成当前语言；新代码还没有译文时直接显示代码。 */
export function messageText(message: RunMessage): string {
  const key = `automation.msg_${message.code}`;
  return i18n.te(key) ? i18n.t(key, message.params) : message.code;
}

/** 失败原因，带上是第几步。 */
export function errorText(error: RunError): string {
  const reason = messageText(error.message);
  if (!error.step || error.step.length === 0) return reason;
  const step =
    error.step.length === 1
      ? i18n.t("automation.step_n", { n: error.step[0] })
      : stepPathText(error.step);
  return i18n.t("automation.error_at_step", { step, reason });
}

/** 执行结果，加上日程视图里还没到时间的“计划中”和触发了但没执行的“未执行”。 */
export type EntryStatus = RunStatus | "planned" | "skipped";

export const RUN_STATUS_ICONS: Record<EntryStatus, Component> = {
  queued: Hourglass,
  running: Loader,
  succeeded: CircleCheck,
  succeeded_with_skips: SkipForward,
  failed: CircleAlert,
  cancelled: Hand,
  interrupted: Ban,
  missed: CircleSlash,
  planned: CircleDashed,
  skipped: CircleSlash2,
};

/**
 * 日程里还没到时间的定时执行：一次，或合并的同一任务的多次。按任务现在的设置推算，
 * 库里没有这条记录；详情里列出计划的时间和到时会执行的动作。
 */
export interface PlannedRun {
  planned: true;
  /** 日程里用来标出正在看的那一行。 */
  id: string;
  task_id: string;
  task_name: string;
  /** 第一次的时间。 */
  at: string;
  /** 计划的所有时间点，按等间隔分段（和错过的时间点同一种写法）。 */
  times: MissedSegment[];
  actions: AutomationAction[];
}

/**
 * 一条记录：一次执行、一次触发了但没执行，或日程里计划中的一次。
 * 详情抽屉、日程和记录列表都按记录处理。
 */
export type RunRecord = AutomationRun | SkippedTrigger | PlannedRun;

export function isSkip(record: RunRecord): record is SkippedTrigger {
  return "reason" in record;
}

export function isPlanned(record: RunRecord): record is PlannedRun {
  return "planned" in record;
}

/** 计划中的那次要执行的动作，按执行顺序展开监听的两个分支，带上步骤位置。 */
export function plannedSteps(
  actions: AutomationAction[],
  path: StepPathPart[] = [],
): { path: StepPathPart[]; action: AutomationAction }[] {
  return actions.flatMap((action, index) => {
    const here = [...path, index + 1];
    const step = { path: here, action };
    if (action.kind !== "listen") return [step];
    return [
      step,
      ...plannedSteps(action.on_match, [...here, "on_match"]),
      ...plannedSteps(action.on_timeout, [...here, "on_timeout"]),
    ];
  });
}

/** 记录的时间和结果，详情抽屉标题、列表行共用。 */
export function recordHead(record: RunRecord) {
  if (isPlanned(record)) {
    return {
      at: record.at,
      status: "planned" as EntryStatus,
      tone: "is-muted",
      label: i18n.t("automation.status_planned"),
      taskName: record.task_name,
      deleted: false,
    };
  }
  if (isSkip(record)) {
    return {
      at: record.at,
      status: "skipped" as EntryStatus,
      tone: "is-warning",
      label: i18n.t("automation.status_skipped"),
      taskName: record.task_name,
      deleted: record.task_deleted,
    };
  }
  return {
    at: record.started_at,
    status: record.status as EntryStatus,
    tone: RUN_STATUS_TONE[record.status],
    label: i18n.t(`automation.status_${record.status}`),
    taskName: record.task_name,
    deleted: record.task_deleted,
  };
}

/** 没执行的原因，记录抽屉的“未执行”标签页和日程视图共用。 */
export const SKIP_REASON_ICONS: Record<SkipReason, Component> = {
  rate_limit: ShieldAlert,
  running: SkipForward,
  // 不用沙漏：日程里“排队中”就是沙漏，两者会挨在一起
  queue_full: ListX,
};

/** 一次没执行的触发的一句话说明：原因，事件触发时再带上事件内容。 */
export function describeSkip(item: SkippedTrigger): string {
  const reason = i18n.t(`automation.skip_reason_${item.reason}`);
  if (item.trigger.kind !== "event") return reason;
  const values = Object.values(item.trigger.variables).join("，");
  return values ? `${reason}：${values}` : reason;
}

/** 结果标签的颜色，和任务卡片上的一致。 */
export const RUN_STATUS_TONE: Record<RunStatus, string> = {
  queued: "is-muted",
  running: "is-running",
  succeeded: "is-success",
  succeeded_with_skips: "is-warning",
  failed: "is-error",
  cancelled: "is-muted",
  interrupted: "is-error",
  missed: "is-error",
};

/**
 * 一次执行的一句话说明：错误、跳过原因，或者是什么触发的。
 * `withEvent` 为 false 时省掉事件名，只写变量（同一个任务的记录列表里事件都一样）。
 */
export function describeRun(run: AutomationRun, withEvent = true): string {
  if (run.status === "missed") return i18n.t("automation.detail_missed");
  if (run.status === "queued" && withEvent) return i18n.t("automation.detail_queued");
  if (run.error) return errorText(run.error);
  // 取消时正在执行的那一步记为跳过（原因“已取消”），状态标签已经说明了，不再重复
  const skipped =
    run.status === "cancelled" ? undefined : run.steps.find((step) => step.status === "skipped");
  if (skipped)
    return i18n.t("automation.detail_skipped", {
      label: actionLabel(skipped.action),
      reason: skipped.message ? messageText(skipped.message) : "",
    });
  if (run.trigger.kind === "manual") return i18n.t("automation.detail_manual");
  const vars = Object.entries(run.trigger.variables);
  if (run.trigger.kind === "event" && run.trigger.event) {
    const label = eventLabel(run.trigger.event);
    const values = vars.map(([, value]) => value).join("，");
    if (!withEvent) return values;
    return vars.length > 0 ? `${label}：${values}` : label;
  }
  return "";
}

/** 相对今天的天数，超出“昨天到后天”时为 null。 */
function relativeDay(date: Date, now: number): number | null {
  const today = new Date(now);
  today.setHours(0, 0, 0, 0);
  const day = new Date(date);
  day.setHours(0, 0, 0, 0);
  const diff = Math.round((day.getTime() - today.getTime()) / 86_400_000);
  return diff >= -1 && diff <= 2 ? diff : null;
}

/** 按天分组的主标题：近几天用“今天”等，其余直接写日期（跨年时带年份）。 */
export function dayName(date: Date, now: number): string {
  const diff = relativeDay(date, now);
  if (diff !== null) return i18n.t(`automation.day_${diff + 1}`);
  return date.toLocaleDateString(i18n.getLocale(), {
    year: date.getFullYear() === new Date(now).getFullYear() ? undefined : "numeric",
    month: "long",
    day: "numeric",
  });
}

/** 副标题：主标题是相对日期时补上日期和星期，否则只补星期。 */
export function dayDate(date: Date, now: number): string {
  if (relativeDay(date, now) === null) {
    return date.toLocaleDateString(i18n.getLocale(), { weekday: "short" });
  }
  return date.toLocaleDateString(i18n.getLocale(), {
    month: "long",
    day: "numeric",
    weekday: "short",
  });
}

export function clock(date: Date): string {
  return date.toLocaleTimeString(i18n.getLocale(), { hour: "2-digit", minute: "2-digit" });
}

/** 完整的日期和时间，精确到秒。 */
export function fullTime(iso: string): string {
  return new Date(iso).toLocaleString(i18n.getLocale(), {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}
