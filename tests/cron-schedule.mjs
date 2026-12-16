import assert from "node:assert/strict";
import test from "node:test";

import {
  buildExpression,
  defaultScheduleForm,
  parseExpression,
  validateSchedule,
} from "../src/utils/cronSchedule.ts";

const form = (patch) => ({ ...defaultScheduleForm(), ...patch });

test("times are written as local time without timezone conversion", () => {
  assert.equal(buildExpression(form({ kind: "daily", time: "04:00" })), "0 0 4 * * *");
  assert.equal(buildExpression(form({ kind: "daily", time: "22:30" })), "0 30 22 * * *");
  assert.equal(buildExpression(form({ kind: "hourly", minute: 15 })), "0 15 * * * *");
});

test("weekly days use day names in order", () => {
  assert.equal(
    buildExpression(form({ kind: "weekly", time: "04:00", weekdays: [3, 1] })),
    "0 0 4 * * MON,WED",
  );
  assert.equal(
    buildExpression(form({ kind: "weekly", time: "22:00", weekdays: [6, 0] })),
    "0 0 22 * * SUN,SAT",
  );
});

test("custom expressions are only normalised", () => {
  assert.equal(buildExpression(form({ kind: "interval", intervalMinutes: 15 })), "0 */15 * * * *");
  assert.equal(buildExpression(form({ kind: "custom", expression: "  0 4  * * * " })), "0 4 * * *");
});

test("generated expressions round-trip back to the same form", () => {
  const cases = [
    form({ kind: "daily", time: "04:00" }),
    form({ kind: "daily", time: "23:45" }),
    form({ kind: "weekly", time: "04:00", weekdays: [0, 1, 6] }),
    form({ kind: "weekly", time: "21:10", weekdays: [2, 5] }),
    form({ kind: "hourly", minute: 7 }),
    form({ kind: "interval", intervalMinutes: 5 }),
  ];
  for (const original of cases) {
    const parsed = parseExpression(buildExpression(original));
    assert.equal(parsed.kind, original.kind, original.kind);
    if (original.kind === "daily" || original.kind === "weekly")
      assert.equal(parsed.time, original.time);
    if (original.kind === "weekly") assert.deepEqual(parsed.weekdays, original.weekdays);
    if (original.kind === "hourly") assert.equal(parsed.minute, original.minute);
    if (original.kind === "interval")
      assert.equal(parsed.intervalMinutes, original.intervalMinutes);
  }
});

test("intervals that cron cannot express use @every and count from midnight", () => {
  assert.equal(buildExpression(form({ kind: "interval", intervalMinutes: 15 })), "0 */15 * * * *");
  assert.equal(buildExpression(form({ kind: "interval", intervalMinutes: 45 })), "@every 45m");
  assert.equal(buildExpression(form({ kind: "interval", intervalMinutes: 120 })), "@every 120m");
  for (const minutes of [7, 45, 60, 90, 1440]) {
    const parsed = parseExpression(
      buildExpression(form({ kind: "interval", intervalMinutes: minutes })),
    );
    assert.equal(parsed.kind, "interval");
    assert.equal(parsed.intervalMinutes, minutes);
  }
  assert.equal(validateSchedule(form({ kind: "interval", intervalMinutes: 0 })), "interval");
  // 上限由后端检查，超出的照样拼成 @every，读回来还是「每隔几分钟」（错误显示在间隔框下）
  assert.equal(validateSchedule(form({ kind: "interval", intervalMinutes: 1441 })), null);
  assert.equal(buildExpression(form({ kind: "interval", intervalMinutes: 1441 })), "@every 1441m");
  assert.equal(parseExpression("@every 1441m").intervalMinutes, 1441);
  assert.equal(validateSchedule(form({ kind: "hourly", minute: 60 })), "minute");
});

test("one-time runs carry the year and round-trip", () => {
  const newYear = form({ kind: "once", date: "2027-01-01", time: "04:00" });
  assert.equal(buildExpression(newYear), "0 0 4 1 1 * 2027");
  for (const original of [
    newYear,
    form({ kind: "once", date: "2026-12-31", time: "22:30" }),
    form({ kind: "once", date: "2028-02-29", time: "00:05" }),
  ]) {
    const parsed = parseExpression(buildExpression(original));
    assert.equal(parsed.kind, "once", original.date);
    assert.equal(parsed.date, original.date);
    assert.equal(parsed.time, original.time);
  }
  // 不存在的日期不识别成单次执行
  assert.equal(parseExpression("0 0 4 30 2 * 2027").kind, "custom");
});

test("one-time runs validate the date and time fields", () => {
  assert.equal(validateSchedule(form({ kind: "once", date: "2026-02-30" })), "date");
  assert.equal(validateSchedule(form({ kind: "once", date: "2026-12-24", time: "24:00" })), "time");
});

test("unrecognised expressions stay custom and are kept verbatim", () => {
  for (const expression of [
    "0 0 4 1 * *",
    "0 0 4 * * 1",
    "*/10 * * * * *",
    "0 */7 * * * *",
    "bad",
  ]) {
    const parsed = parseExpression(expression);
    assert.equal(parsed.kind, "custom", expression);
    assert.equal(parsed.expression, expression);
  }
});

test("five-field expressions from the backend are recognised", () => {
  assert.equal(parseExpression("0 4 * * *").time, "04:00");
});

test("validation reports the first problem in the form fields", () => {
  assert.equal(validateSchedule(form({ kind: "daily", time: "25:00" })), "time");
  assert.equal(validateSchedule(form({ kind: "weekly", weekdays: [] })), "weekdays");
  // 自定义表达式由后端检查（Schedule::parse），表单这边不判断
  assert.equal(validateSchedule(form({ kind: "custom", expression: "0 4 *" })), null);
});
