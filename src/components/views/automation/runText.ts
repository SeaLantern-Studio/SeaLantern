/** 执行记录相关的图标、颜色和文案，日程视图和记录抽屉共用。 */
import type { Component } from "vue";
import {
  Ban,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  CircleSlash,
  Hand,
  Hourglass,
  Loader,
  SkipForward,
} from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationRun, RunStatus } from "@api/automation";
import { eventLabel } from "./automationText";

/** 执行结果，加上日程视图里还没到时间的“计划中”。 */
export type EntryStatus = RunStatus | "planned";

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
};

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
  if (run.error) return run.error;
  const skipped = run.steps.find((step) => step.status === "skipped");
  if (skipped)
    return i18n.t("automation.detail_skipped", {
      label: skipped.label,
      reason: skipped.message ?? "",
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
