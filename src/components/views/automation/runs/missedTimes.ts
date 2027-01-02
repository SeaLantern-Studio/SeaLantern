/**
 * 错过记录写成文字（详情、记录列表）。按天拆开在 missedDays.ts。
 */
import { i18n } from "@language";
import type { AutomationRun, TimeSegment } from "@api/automation";

export {
  missedByDay,
  missedCount,
  missedOver,
  missedSegments,
  segmentTimes,
  segmentsByDay,
  toSegments,
} from "./missedDays";

/** 详情里最多列几段，其余的写“还有 N 段”。 */
export const MISSED_SEGMENTS_SHOWN = 5;

/** 月日加时分，例如“12-01 10:00”；不是今年的带上年份。 */
function shortTime(date: Date): string {
  return date.toLocaleString(i18n.getLocale(), {
    year: date.getFullYear() === new Date().getFullYear() ? undefined : "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

/** 间隔，例如“每 1 分钟”。 */
function stepText(seconds: number): string {
  if (seconds % 86_400 === 0) return i18n.t("automation.missed_step_days", { n: seconds / 86_400 });
  if (seconds % 3600 === 0) return i18n.t("automation.missed_step_hours", { n: seconds / 3600 });
  if (seconds % 60 === 0) return i18n.t("automation.missed_step_minutes", { n: seconds / 60 });
  return i18n.t("automation.missed_step_seconds", { n: seconds });
}

/** 一段：只有一次时就是那个时间，否则“起 – 止，每 X，×N”。 */
export function segmentText(segment: TimeSegment): string {
  const start = new Date(segment.start);
  if (segment.count <= 1) return shortTime(start);
  const end = new Date(start.getTime() + segment.step_seconds * 1000 * (segment.count - 1));
  return i18n.t("automation.missed_segment", {
    from: shortTime(start),
    to: shortTime(end),
    step: stepText(segment.step_seconds),
    n: segment.count.toLocaleString(i18n.getLocale()),
  });
}

/** 整段的起止，例如“12-01 10:00 – 12-08 09:57”。 */
export function missedRangeText(run: AutomationRun): string {
  const first = new Date(run.started_at);
  const last = new Date(run.finished_at ?? run.started_at);
  return i18n.t("automation.missed_range", { from: shortTime(first), to: shortTime(last) });
}
