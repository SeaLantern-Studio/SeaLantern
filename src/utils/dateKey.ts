/** 补成两位数字（`4` → `04`）。 */
export const pad = (value: number) => String(value).padStart(2, "0");

/** 本地日期的 `YYYY-MM-DD`，用作日期选择、日期输入框的值。 */
export function toDateKey(date: Date): string {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}
