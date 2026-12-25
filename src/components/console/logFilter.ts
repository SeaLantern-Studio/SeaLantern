import type { ConsoleLogFilter, ConsoleLogLevel } from "@api/server";
import type { LogEntry } from "./logFeed.ts";
import { toDateKey } from "../../utils/dateKey.ts";

export type LogTimePreset = "any" | "10m" | "1h" | "today" | "custom";

/** 自定义时间段：日期是 YYYY-MM-DD，时间是 HH:MM，首尾两分钟都算在内。 */
export interface LogTimeRange {
  fromDate: string;
  fromTime: string;
  toDate: string;
  toTime: string;
}

/** 筛选面板上选了什么。级别、来源留空表示不限。 */
export interface LogFilter {
  levels: ConsoleLogLevel[];
  sources: string[];
  time: LogTimePreset;
  range: LogTimeRange;
}

export function emptyFilter(): LogFilter {
  const today = toDateKey(new Date());
  return {
    levels: [],
    sources: [],
    time: "any",
    range: { fromDate: today, fromTime: "00:00", toDate: today, toTime: "23:59" },
  };
}

const seconds = (date: Date) => Math.floor(date.getTime() / 1000);

export function rangeBounds(range: LogTimeRange): { from: number; to: number } {
  return {
    from: seconds(new Date(`${range.fromDate}T${range.fromTime}:00`)),
    to: seconds(new Date(`${range.toDate}T${range.toTime}:00`)) + 60,
  };
}

function timeBounds(filter: LogFilter, now: Date): { from?: number; to?: number } {
  switch (filter.time) {
    case "10m":
      return { from: seconds(now) - 10 * 60 };
    case "1h":
      return { from: seconds(now) - 60 * 60 };
    case "today":
      return { from: seconds(new Date(now.getFullYear(), now.getMonth(), now.getDate())) };
    case "custom":
      return rangeBounds(filter.range);
    default:
      return {};
  }
}

/** 一个条件都没有时返回 undefined。 */
export function toQuery(filter: LogFilter, now = new Date()): ConsoleLogFilter | undefined {
  const { levels, sources, time } = filter;
  if (levels.length === 0 && sources.length === 0 && time === "any") return undefined;
  return { levels, sources, ...timeBounds(filter, now) };
}

/** 实时推送来的一行是否符合条件。历史日志由后端筛好。 */
export function matchesQuery(entry: LogEntry, query: ConsoleLogFilter): boolean {
  return (
    (query.levels.length === 0 || query.levels.includes(entry.level ?? "none")) &&
    (query.sources.length === 0 || query.sources.includes(entry.source ?? "")) &&
    (query.from === undefined || entry.timestamp >= query.from) &&
    (query.to === undefined || entry.timestamp < query.to)
  );
}
