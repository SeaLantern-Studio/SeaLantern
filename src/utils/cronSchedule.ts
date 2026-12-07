/**
 * 定时任务的周期表单与 cron 表达式互转。
 *
 * 后端按 UTC 计算 cron（`crates/feature/src/server/cron_task/engine.rs`），而用户
 * 按本地时间思考。快捷模式下用户选择本地时间，这里换算成 UTC 表达式保存；读取时
 * 再换算回本地时间。无法识别的表达式归为「自定义」，原样按 UTC 展示。
 *
 * 星期统一写成 SUN..SAT：后端 `cron` crate 的数字星期以 1 表示周日，与常见
 * crontab（1 = 周一）不同，用名称可以避免歧义。
 *
 * 单次执行用 `cron` crate 支持的第 7 段（年份）表示：`秒 分 时 日 月 * 年`，
 * 到了那一刻执行一次，之后不会再匹配。
 *
 * 每隔 N 分钟：N 能整除 60 时写成 `0 *\/N * * * *`；其余（如 45、90、120）cron 表达不了，
 * 写成 `@every Nm`，含义是按本机时间每天从 0:00 起每隔 N 分钟执行一次（N 整除 1440 时
 * 就是严格的每隔 N 分钟）。后端需要单独识别这种写法。
 *
 * 本文件不依赖项目别名，供 `tests/*.mjs` 直接导入。
 */

export type ScheduleKind = "once" | "interval" | "hourly" | "daily" | "weekly" | "custom";

export interface ScheduleForm {
  kind: ScheduleKind;
  /** interval：每隔多少分钟，1 到 INTERVAL_MAX。 */
  intervalMinutes: number;
  /** hourly：每小时的第几分钟（本地）。 */
  minute: number;
  /** once / daily / weekly：本地时间 "HH:MM"。 */
  time: string;
  /** once：本地日期 "YYYY-MM-DD"。 */
  date: string;
  /** weekly：本地星期，0 = 周日 … 6 = 周六。 */
  weekdays: number[];
  /** custom：用户输入的表达式（UTC）。 */
  expression: string;
}

/** 每隔多少分钟的上限：一天。 */
export const INTERVAL_MAX = 1440;

/** 能用 cron 的 `*\/N` 表达的间隔：整除 60，整点前后间隔才均匀。 */
function cronInterval(minutes: number): boolean {
  return minutes < 60 && 60 % minutes === 0;
}

const DAY_NAMES = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"] as const;
const MINUTES_PER_DAY = 1440;

export function defaultScheduleForm(): ScheduleForm {
  return {
    kind: "daily",
    intervalMinutes: 30,
    minute: 0,
    time: "04:00",
    date: tomorrowKey(),
    weekdays: [1],
    expression: "",
  };
}

const pad = (value: number) => String(value).padStart(2, "0");

/** 本地日期的 "YYYY-MM-DD"。 */
export function toDateKey(date: Date): string {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** 单次执行默认选明天，避免一切换过来就是已经过去的时间。 */
function tomorrowKey(): string {
  const date = new Date();
  date.setDate(date.getDate() + 1);
  return toDateKey(date);
}

function parseDate(key: string): { year: number; month: number; day: number } | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(key.trim());
  if (!match) return null;
  const [year, month, day] = [Number(match[1]), Number(match[2]), Number(match[3])];
  const check = new Date(year, month - 1, day);
  if (check.getFullYear() !== year || check.getMonth() !== month - 1 || check.getDate() !== day) {
    return null;
  }
  return { year, month, day };
}

/** 单次执行的时刻（本地时间），表单不完整时为 null。 */
export function onceAt(form: ScheduleForm): Date | null {
  const date = parseDate(form.date);
  const time = parseTime(form.time);
  if (!date || time === null) return null;
  return new Date(date.year, date.month - 1, date.day, Math.floor(time / 60), time % 60);
}

/** 当前本地时区相对 UTC 的偏移（分钟，UTC = 本地 + offset），与 `Date#getTimezoneOffset` 一致。 */
export function currentTimezoneOffset(): number {
  return new Date().getTimezoneOffset();
}

function mod(value: number, divisor: number): number {
  return ((value % divisor) + divisor) % divisor;
}

function parseTime(time: string): number | null {
  const match = /^(\d{1,2}):(\d{2})$/.exec(time.trim());
  if (!match) return null;
  const hours = Number(match[1]);
  const minutes = Number(match[2]);
  if (hours > 23 || minutes > 59) return null;
  return hours * 60 + minutes;
}

function formatTime(totalMinutes: number): string {
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  return `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}`;
}

/** 表单校验：返回第一个问题对应的键，没有问题时返回 null。 */
export function validateSchedule(
  form: ScheduleForm,
): "date" | "time" | "weekdays" | "expression" | "interval" | "minute" | null {
  switch (form.kind) {
    case "interval":
      return Number.isInteger(form.intervalMinutes) &&
        form.intervalMinutes >= 1 &&
        form.intervalMinutes <= INTERVAL_MAX
        ? null
        : "interval";
    case "hourly":
      return Number.isInteger(form.minute) && form.minute >= 0 && form.minute <= 59
        ? null
        : "minute";
    case "once":
      if (parseDate(form.date) === null) return "date";
      return parseTime(form.time) === null ? "time" : null;
    case "daily":
      return parseTime(form.time) === null ? "time" : null;
    case "weekly":
      if (parseTime(form.time) === null) return "time";
      return form.weekdays.length === 0 ? "weekdays" : null;
    case "custom": {
      const count = form.expression.trim().split(/\s+/).filter(Boolean).length;
      return count === 5 || count === 6 ? null : "expression";
    }
    default:
      return null;
  }
}

/**
 * 由表单生成提交给后端的 6 段 UTC 表达式。
 *
 * 调用前应先通过 `validateSchedule`；`offset` 默认取当前时区偏移。
 */
export function buildExpression(form: ScheduleForm, offset = currentTimezoneOffset()): string {
  switch (form.kind) {
    case "once": {
      const date = parseDate(form.date) ?? { year: 1970, month: 1, day: 1 };
      const local = parseTime(form.time) ?? 0;
      // 按给定偏移换算成 UTC，用 Date.UTC 处理跨日、跨月、跨年
      const utc = new Date(
        Date.UTC(date.year, date.month - 1, date.day, 0, local) + offset * 60_000,
      );
      return `0 ${utc.getUTCMinutes()} ${utc.getUTCHours()} ${utc.getUTCDate()} ${utc.getUTCMonth() + 1} * ${utc.getUTCFullYear()}`;
    }
    case "interval":
      return cronInterval(form.intervalMinutes)
        ? `0 */${form.intervalMinutes} * * * *`
        : `@every ${form.intervalMinutes}m`;
    case "hourly":
      return `0 ${mod(form.minute + offset, 60)} * * * *`;
    case "daily":
    case "weekly": {
      const local = parseTime(form.time) ?? 0;
      const utcTotal = local + offset;
      const dayShift = Math.floor(utcTotal / MINUTES_PER_DAY);
      const utc = mod(utcTotal, MINUTES_PER_DAY);
      const base = `0 ${utc % 60} ${Math.floor(utc / 60)} * *`;
      if (form.kind === "daily") return `${base} *`;
      const days = [...new Set(form.weekdays.map((day) => mod(day + dayShift, 7)))].toSorted(
        (a, b) => a - b,
      );
      return `${base} ${days.map((day) => DAY_NAMES[day]).join(",")}`;
    }
    case "custom":
      return form.expression.trim().replace(/\s+/g, " ");
  }
}

function parseInteger(field: string, max: number): number | null {
  if (!/^\d{1,2}$/.test(field)) return null;
  const value = Number(field);
  return value <= max ? value : null;
}

function parseDayList(field: string): number[] | null {
  const days: number[] = [];
  for (const part of field.split(",")) {
    const index = DAY_NAMES.indexOf(part.toUpperCase() as (typeof DAY_NAMES)[number]);
    if (index < 0) return null;
    days.push(index);
  }
  return days.length > 0 ? days : null;
}

/**
 * 把后端保存的 UTC 表达式还原成表单。
 *
 * 只识别本模块生成的几种形状，其余一律返回 custom，避免把用户手写的表达式
 * 错误地改写。
 */
export function parseExpression(
  expression: string,
  offset = currentTimezoneOffset(),
): ScheduleForm {
  const form: ScheduleForm = { ...defaultScheduleForm(), kind: "custom", expression };
  const every = /^@every (\d{1,4})m$/.exec(expression.trim());
  if (every) {
    const minutes = Number(every[1]);
    if (minutes >= 1 && minutes <= INTERVAL_MAX) {
      return { ...form, kind: "interval", intervalMinutes: minutes, expression: "" };
    }
    return form;
  }
  const fields = expression.trim().split(/\s+/);
  if (fields.length === 7) return parseOnce(fields, offset) ?? form;
  if (fields.length === 5) fields.unshift("0");
  if (fields.length !== 6) return form;

  const [second, minuteField, hourField, dayOfMonth, month, dayOfWeek] = fields;
  if (second !== "0" || dayOfMonth !== "*" || month !== "*") return form;

  const interval = /^\*\/(\d{1,2})$/.exec(minuteField);
  if (interval && hourField === "*" && dayOfWeek === "*") {
    const minutes = Number(interval[1]);
    if (minutes >= 1 && cronInterval(minutes)) {
      return { ...form, kind: "interval", intervalMinutes: minutes, expression: "" };
    }
    return form;
  }

  const utcMinute = parseInteger(minuteField, 59);
  if (utcMinute === null) return form;

  if (hourField === "*" && dayOfWeek === "*") {
    return { ...form, kind: "hourly", minute: mod(utcMinute - offset, 60), expression: "" };
  }

  const utcHour = parseInteger(hourField, 23);
  if (utcHour === null) return form;
  const localTotal = utcHour * 60 + utcMinute - offset;
  const dayShift = Math.floor(localTotal / MINUTES_PER_DAY);
  const time = formatTime(mod(localTotal, MINUTES_PER_DAY));

  if (dayOfWeek === "*") {
    return { ...form, kind: "daily", time, expression: "" };
  }
  const utcDays = parseDayList(dayOfWeek);
  if (!utcDays) return form;
  const weekdays = [...new Set(utcDays.map((day) => mod(day + dayShift, 7)))].toSorted(
    (a, b) => a - b,
  );
  return { ...form, kind: "weekly", time, weekdays, expression: "" };
}

/** 识别 `0 分 时 日 月 * 年` 形式的单次执行，换算回本地日期和时间。 */
function parseOnce(fields: string[], offset: number): ScheduleForm | null {
  const [second, minuteField, hourField, dayField, monthField, dayOfWeek, yearField] = fields;
  if (second !== "0" || dayOfWeek !== "*" || !/^\d{4}$/.test(yearField)) return null;
  const minute = parseInteger(minuteField, 59);
  const hour = parseInteger(hourField, 23);
  const day = parseInteger(dayField, 31);
  const month = parseInteger(monthField, 12);
  if (minute === null || hour === null || !day || !month) return null;
  const local = new Date(
    Date.UTC(Number(yearField), month - 1, day, hour, minute) - offset * 60_000,
  );
  const date = `${local.getUTCFullYear()}-${pad(local.getUTCMonth() + 1)}-${pad(local.getUTCDate())}`;
  const time = `${pad(local.getUTCHours())}:${pad(local.getUTCMinutes())}`;
  return { ...defaultScheduleForm(), kind: "once", date, time };
}

function matchesLocal(form: ScheduleForm, date: Date): boolean {
  const minutes = date.getHours() * 60 + date.getMinutes();
  switch (form.kind) {
    case "interval":
      // 每天从 0:00 起算；N 整除 60 时等同于 cron 的 *\/N
      return minutes % form.intervalMinutes === 0;
    case "hourly":
      return date.getMinutes() === form.minute;
    case "daily":
      return minutes === parseTime(form.time);
    case "weekly":
      return minutes === parseTime(form.time) && form.weekdays.includes(date.getDay());
    case "once":
      return date.getTime() === onceAt(form)?.getTime();
    case "custom":
      return false;
  }
}

/**
 * 预估快捷模式的下一次执行时间（本地时间），供编辑弹窗预览。
 *
 * 自定义表达式不在前端解析，返回 null；保存后以后端的 `next_run_at` 为准。
 */
export function previewNextRun(form: ScheduleForm, now = new Date()): Date | null {
  if (form.kind === "custom" || validateSchedule(form) !== null) return null;
  if (form.kind === "once") {
    const at = onceAt(form);
    return at && at > now ? at : null;
  }
  const candidate = new Date(now);
  candidate.setSeconds(0, 0);
  for (let step = 0; step < 8 * MINUTES_PER_DAY; step += 1) {
    candidate.setMinutes(candidate.getMinutes() + 1);
    if (matchesLocal(form, candidate)) return new Date(candidate);
  }
  return null;
}

/**
 * 列出快捷模式在 [from, to) 区间内的所有执行时间（本地时间），供日程视图推算计划。
 *
 * 自定义表达式不在前端解析，返回空数组；`limit` 防止高频任务在长区间里算出过多条目。
 */
export function occurrencesBetween(form: ScheduleForm, from: Date, to: Date, limit = 2000): Date[] {
  if (form.kind === "custom" || validateSchedule(form) !== null) return [];
  if (form.kind === "once") {
    const at = onceAt(form);
    return at && at >= from && at < to ? [at] : [];
  }
  const result: Date[] = [];
  const candidate = new Date(from);
  candidate.setSeconds(0, 0);
  if (candidate < from) candidate.setMinutes(candidate.getMinutes() + 1);
  const end = to.getTime();
  for (let time = candidate.getTime(); time < end && result.length < limit; ) {
    if (matchesLocal(form, candidate)) result.push(new Date(candidate));
    candidate.setMinutes(candidate.getMinutes() + 1);
    time = candidate.getTime();
  }
  return result;
}
