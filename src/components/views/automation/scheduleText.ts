import { i18n } from "@language";
import type { ScheduleForm } from "@utils/cronSchedule";
import { zoneCity } from "@utils/zoneCities";

const pad = (value: number) => String(value).padStart(2, "0");

/** 星期列表的本地化文本，按周一到周日排序（周日放最后，符合多数用户习惯）。 */
function describeWeekdays(weekdays: number[]): string {
  if (weekdays.length === 7) return i18n.t("automation.schedule_every_day");
  const ordered = [...weekdays].toSorted((a, b) => ((a + 6) % 7) - ((b + 6) % 7));
  const separator = i18n.t("automation.schedule_weekday_separator");
  const prefix = i18n.t("automation.schedule_weekday_prefix");
  return (
    prefix + ordered.map((day) => i18n.t(`automation.schedule_weekday_${day}`)).join(separator)
  );
}

/** 把周期表单转成一句人能读懂的描述（本地时间）。 */
export function describeSchedule(form: ScheduleForm): string {
  switch (form.kind) {
    case "interval": {
      const n = form.intervalMinutes;
      if (n < 60 && 60 % n === 0) return i18n.t("automation.schedule_summary_interval", { n });
      // cron 表达不了的间隔按每天 0:00 起算，摘要里写明
      return n % 60 === 0
        ? i18n.t("automation.schedule_summary_interval_hours", { n: n / 60 })
        : i18n.t("automation.schedule_summary_interval_day", { n });
    }
    case "hourly":
      return i18n.t("automation.schedule_summary_hourly", { m: pad(form.minute) });
    case "daily":
      return i18n.t("automation.schedule_summary_daily", { time: form.time });
    case "weekly":
      return i18n.t("automation.schedule_summary_weekly", {
        days: describeWeekdays(form.weekdays),
        time: form.time,
      });
    case "once": {
      const [year, month, day] = form.date.split("-").map(Number);
      return i18n.t("automation.schedule_summary_once", {
        date: formatLongDate(new Date(year, month - 1, day)),
        time: form.time,
      });
    }
    case "custom":
      return i18n.t("automation.schedule_summary_custom", { expr: form.expression });
  }
}

/** 完整日期，例如「2026年12月24日周四」；今年的日期省略年份。 */
export function formatLongDate(date: Date): string {
  return date.toLocaleDateString(i18n.getLocale(), {
    year: date.getFullYear() === new Date().getFullYear() ? undefined : "numeric",
    month: "long",
    day: "numeric",
    weekday: "short",
  });
}

/** 绝对时间，例如「12月7日 周一 04:00」。`timeZone` 给定时按那个时区显示（默认本机）。 */
export function formatDateTime(date: Date, timeZone?: string | null): string {
  return date.toLocaleString(i18n.getLocale(), {
    month: "short",
    day: "numeric",
    weekday: "short",
    hour: "2-digit",
    minute: "2-digit",
    ...(timeZone ? { timeZone } : {}),
  });
}

/** 浏览器所在的时区。 */
export function browserTimeZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone;
}

/**
 * 定时按后端本机的时区算。网页端浏览器可能在别的时区：两者不同时返回后端的时区，
 * 界面上按它显示、说明；相同（桌面端都是）或取不到时返回 null，按本机显示即可。
 */
export function scheduleTimeZone(timeZone: string | null | undefined): string | null {
  return timeZone && timeZone !== browserTimeZone() ? timeZone : null;
}

const RELATIVE_UNITS: [Intl.RelativeTimeFormatUnit, number][] = [
  ["day", 86_400_000],
  ["hour", 3_600_000],
  ["minute", 60_000],
];

/** 相对时间，例如「3 小时后」「5 分钟前」。 */
export function formatRelative(date: Date, now = Date.now()): string {
  const diff = date.getTime() - now;
  const formatter = new Intl.RelativeTimeFormat(i18n.getLocale(), { numeric: "auto" });
  for (const [unit, size] of RELATIVE_UNITS) {
    if (Math.abs(diff) >= size || unit === "minute") {
      return formatter.format(Math.round(diff / size), unit);
    }
  }
  return formatter.format(0, "minute");
}

/** 某时区在某一刻比 UTC 快多少分钟。 */
function zoneOffsetMinutes(at: Date, timeZone: string): number {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone,
    hourCycle: "h23",
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  }).formatToParts(at);
  const part = (type: string) => Number(parts.find((item) => item.type === type)?.value ?? 0);
  const local = Date.UTC(
    part("year"),
    part("month") - 1,
    part("day"),
    part("hour"),
    part("minute"),
  );
  return Math.round((local - Math.floor(at.getTime() / 60_000) * 60_000) / 60_000);
}

/** 时区偏移，例如 "UTC+8"、"UTC+5:30"、"UTC"，按给定时刻（夏令时会变）。 */
function offsetLabel(at: Date, timeZone?: string | null): string {
  const offset = timeZone ? zoneOffsetMinutes(at, timeZone) : -at.getTimezoneOffset();
  if (offset === 0) return "UTC";
  const sign = offset > 0 ? "+" : "-";
  const hours = Math.floor(Math.abs(offset) / 60);
  const minutes = Math.abs(offset) % 60;
  return `UTC${sign}${hours}${minutes ? `:${pad(minutes)}` : ""}`;
}

/**
 * 定时按哪里的时间算，例如“上海时间 UTC+8”；时区没有对应城市时只写偏移。
 * `timeZone` 是后端的时区（和浏览器不同时，见 [`scheduleTimeZone`]），默认本机。
 */
export function zoneLabel(at = new Date(), timeZone?: string | null): string {
  const offset = offsetLabel(at, timeZone);
  const city = zoneCity(timeZone ?? browserTimeZone(), i18n.getLocale());
  return city ? i18n.t("automation.schedule_zone_city", { city, offset }) : offset;
}
