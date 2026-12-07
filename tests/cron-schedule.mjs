import assert from "node:assert/strict";
import test from "node:test";

import {
  buildExpression,
  defaultScheduleForm,
  parseExpression,
  previewNextRun,
  validateSchedule,
} from "../src/utils/cronSchedule.ts";

// getTimezoneOffset 语义：UTC = 本地 + offset。
const SHANGHAI = -480; // UTC+8
const NEW_YORK = 300; // UTC-5
const KOLKATA = -330; // UTC+5:30

const form = (patch) => ({ ...defaultScheduleForm(), ...patch });

test("daily local time is converted to UTC and shifts across midnight", () => {
  assert.equal(buildExpression(form({ kind: "daily", time: "04:00" }), SHANGHAI), "0 0 20 * * *");
  assert.equal(buildExpression(form({ kind: "daily", time: "22:30" }), NEW_YORK), "0 30 3 * * *");
});

test("weekly days move with the UTC day shift and use day names", () => {
  // 上海周一 04:00 = UTC 周日 20:00
  assert.equal(
    buildExpression(form({ kind: "weekly", time: "04:00", weekdays: [1, 3] }), SHANGHAI),
    "0 0 20 * * SUN,TUE",
  );
  // 纽约周六 22:00 = UTC 周日 03:00
  assert.equal(
    buildExpression(form({ kind: "weekly", time: "22:00", weekdays: [6] }), NEW_YORK),
    "0 0 3 * * SUN",
  );
});

test("hourly minute follows half-hour offsets", () => {
  assert.equal(buildExpression(form({ kind: "hourly", minute: 15 }), KOLKATA), "0 45 * * * *");
});

test("interval and custom expressions are timezone independent", () => {
  assert.equal(
    buildExpression(form({ kind: "interval", intervalMinutes: 15 }), SHANGHAI),
    "0 */15 * * * *",
  );
  assert.equal(
    buildExpression(form({ kind: "custom", expression: "  0 4  * * * " }), SHANGHAI),
    "0 4 * * *",
  );
});

test("generated expressions round-trip back to the same local form", () => {
  const cases = [
    form({ kind: "daily", time: "04:00" }),
    form({ kind: "daily", time: "23:45" }),
    form({ kind: "weekly", time: "04:00", weekdays: [0, 1, 6] }),
    form({ kind: "weekly", time: "21:10", weekdays: [2, 5] }),
    form({ kind: "hourly", minute: 7 }),
    form({ kind: "interval", intervalMinutes: 5 }),
  ];
  for (const offset of [SHANGHAI, NEW_YORK, KOLKATA, 0]) {
    for (const original of cases) {
      const parsed = parseExpression(buildExpression(original, offset), offset);
      assert.equal(parsed.kind, original.kind, `${original.kind} @ ${offset}`);
      if (original.kind === "daily" || original.kind === "weekly")
        assert.equal(parsed.time, original.time);
      if (original.kind === "weekly") assert.deepEqual(parsed.weekdays, original.weekdays);
      if (original.kind === "hourly") assert.equal(parsed.minute, original.minute);
      if (original.kind === "interval")
        assert.equal(parsed.intervalMinutes, original.intervalMinutes);
    }
  }
});

test("intervals that cron cannot express use @every and count from midnight", () => {
  assert.equal(
    buildExpression(form({ kind: "interval", intervalMinutes: 15 }), SHANGHAI),
    "0 */15 * * * *",
  );
  assert.equal(
    buildExpression(form({ kind: "interval", intervalMinutes: 45 }), SHANGHAI),
    "@every 45m",
  );
  assert.equal(
    buildExpression(form({ kind: "interval", intervalMinutes: 120 }), SHANGHAI),
    "@every 120m",
  );
  for (const minutes of [7, 45, 60, 90, 1440]) {
    const parsed = parseExpression(
      buildExpression(form({ kind: "interval", intervalMinutes: minutes })),
    );
    assert.equal(parsed.kind, "interval");
    assert.equal(parsed.intervalMinutes, minutes);
  }
  const now = new Date(2026, 11, 6, 23, 10);
  // 90 分钟：22:30 之后是第二天 0:00
  assert.equal(
    previewNextRun(form({ kind: "interval", intervalMinutes: 90 }), now)?.getTime(),
    new Date(2026, 11, 7, 0, 0).getTime(),
  );
  assert.equal(validateSchedule(form({ kind: "interval", intervalMinutes: 0 })), "interval");
  assert.equal(validateSchedule(form({ kind: "interval", intervalMinutes: 1441 })), "interval");
  assert.equal(validateSchedule(form({ kind: "hourly", minute: 60 })), "minute");
});

test("one-time runs carry the year and shift across midnight, month and year", () => {
  const newYear = form({ kind: "once", date: "2027-01-01", time: "04:00" });
  assert.equal(buildExpression(newYear, SHANGHAI), "0 0 20 31 12 * 2026");
  const eve = form({ kind: "once", date: "2026-12-31", time: "22:30" });
  assert.equal(buildExpression(eve, NEW_YORK), "0 30 3 1 1 * 2027");
  for (const offset of [SHANGHAI, NEW_YORK, KOLKATA, 0]) {
    for (const original of [
      newYear,
      eve,
      form({ kind: "once", date: "2028-02-29", time: "00:05" }),
    ]) {
      const parsed = parseExpression(buildExpression(original, offset), offset);
      assert.equal(parsed.kind, "once", `${original.date} @ ${offset}`);
      assert.equal(parsed.date, original.date);
      assert.equal(parsed.time, original.time);
    }
  }
});

test("one-time runs validate the date and only preview a future time", () => {
  assert.equal(validateSchedule(form({ kind: "once", date: "2026-02-30" })), "date");
  assert.equal(validateSchedule(form({ kind: "once", date: "2026-12-24", time: "24:00" })), "time");
  const once = form({ kind: "once", date: "2026-12-24", time: "20:00" });
  const before = new Date(2026, 11, 24, 19, 0);
  assert.equal(previewNextRun(once, before)?.getTime(), new Date(2026, 11, 24, 20, 0).getTime());
  assert.equal(previewNextRun(once, new Date(2026, 11, 24, 20, 1)), null);
});

test("unrecognised expressions stay custom and are kept verbatim", () => {
  for (const expression of [
    "0 0 4 1 * *",
    "0 0 4 * * 1",
    "*/10 * * * * *",
    "0 */7 * * * *",
    "bad",
  ]) {
    const parsed = parseExpression(expression, SHANGHAI);
    assert.equal(parsed.kind, "custom", expression);
    assert.equal(parsed.expression, expression);
  }
});

test("five-field expressions from the backend are recognised", () => {
  assert.equal(parseExpression("0 20 * * *", SHANGHAI).time, "04:00");
});

test("validation reports the first problem", () => {
  assert.equal(validateSchedule(form({ kind: "daily", time: "25:00" })), "time");
  assert.equal(validateSchedule(form({ kind: "weekly", weekdays: [] })), "weekdays");
  assert.equal(validateSchedule(form({ kind: "custom", expression: "0 4 *" })), "expression");
  assert.equal(validateSchedule(form({ kind: "custom", expression: "0 0 4 * * *" })), null);
});

test("next run preview uses local time", () => {
  const now = new Date(2026, 11, 7, 3, 30, 20); // 周一 03:30:20（本地）
  assert.deepEqual(
    previewNextRun(form({ kind: "daily", time: "04:00" }), now),
    new Date(2026, 11, 7, 4, 0),
  );
  assert.deepEqual(
    previewNextRun(form({ kind: "daily", time: "03:00" }), now),
    new Date(2026, 11, 8, 3, 0),
  );
  assert.deepEqual(
    previewNextRun(form({ kind: "weekly", time: "04:00", weekdays: [3] }), now),
    new Date(2026, 11, 9, 4, 0),
  );
  assert.deepEqual(
    previewNextRun(form({ kind: "interval", intervalMinutes: 20 }), now),
    new Date(2026, 11, 7, 3, 40),
  );
  assert.equal(previewNextRun(form({ kind: "custom", expression: "0 0 4 * * *" }), now), null);
});
