/** 列表页筛选相关的类型与计算。 */

export interface FilterOption {
  value: string;
  label: string;
  /** 选项分组标题（可选）。 */
  group?: string;
}

export interface FilterCategory {
  key: string;
  label: string;
  options: FilterOption[];
}

export type RangePreset =
  | "recent"
  | "today"
  | "yesterday"
  | "last7"
  | "last30"
  | "next7"
  | "custom";

export interface DateRange {
  preset: RangePreset;
  /** 自定义区间（YYYY-MM-DD，含首尾两天）。 */
  from: string;
  to: string;
}

function startOfDay(date: Date, offsetDays = 0): Date {
  const result = new Date(date);
  result.setHours(0, 0, 0, 0);
  result.setDate(result.getDate() + offsetDays);
  return result;
}

const pad = (value: number) => String(value).padStart(2, "0");

export function toDateInput(date: Date): string {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

export function defaultRange(): DateRange {
  const now = new Date();
  return {
    preset: "recent",
    from: toDateInput(startOfDay(now, -1)),
    to: toDateInput(startOfDay(now, 2)),
  };
}

/** 区间对应的 [from, to) 时间段。 */
export function rangeBounds(range: DateRange, now = new Date()): { from: Date; to: Date } {
  switch (range.preset) {
    case "recent":
      return { from: startOfDay(now, -1), to: startOfDay(now, 3) };
    case "today":
      return { from: startOfDay(now), to: startOfDay(now, 1) };
    case "yesterday":
      return { from: startOfDay(now, -1), to: startOfDay(now) };
    case "last7":
      return { from: startOfDay(now, -6), to: startOfDay(now, 1) };
    case "last30":
      return { from: startOfDay(now, -29), to: startOfDay(now, 1) };
    case "next7":
      return { from: startOfDay(now), to: startOfDay(now, 7) };
    case "custom": {
      const from = new Date(`${range.from}T00:00:00`);
      const to = startOfDay(new Date(`${range.to}T00:00:00`), 1);
      return { from, to };
    }
  }
}
