import assert from "node:assert/strict";
import test from "node:test";

import {
  missedByDay,
  missedCount,
  segmentTimes,
  segmentsByDay,
  toSegments,
} from "../src/components/views/automation/runs/missedDays.ts";

// 本机时间构造，和时区无关
const local = (day, hour, minute) => new Date(2026, 11, day, hour, minute);

/** 12-01 10:00 起每分钟一次，共 10,078 次（到 12-08 09:57）。 */
const week = {
  status: "missed",
  started_at: local(1, 10, 0).toISOString(),
  finished_at: local(8, 9, 57).toISOString(),
  missed: [{ start: local(1, 10, 0).toISOString(), step_seconds: 60, count: 10_078 }],
};

test("a missed week is split into one piece per day", () => {
  const days = missedByDay(week, local(1, 0, 0), local(9, 0, 0));
  assert.deepEqual(
    days.map((day) => day.count),
    [840, 1440, 1440, 1440, 1440, 1440, 1440, 598],
  );
  assert.equal(missedCount(week), 10_078);
  assert.deepEqual(days[0].first, local(1, 10, 0));
  assert.deepEqual(days[0].last, local(1, 23, 59));
  assert.deepEqual(days[7].first, local(8, 0, 0));
  assert.deepEqual(days[7].last, local(8, 9, 57));
});

test("only the part inside the range is counted", () => {
  const days = missedByDay(week, local(3, 12, 0), local(3, 13, 0));
  assert.equal(days.length, 1);
  assert.equal(days[0].count, 60);
  assert.deepEqual(days[0].first, local(3, 12, 0));
  assert.deepEqual(days[0].last, local(3, 12, 59));
});

test("segments on the same day are combined", () => {
  const run = {
    status: "missed",
    started_at: local(2, 9, 0).toISOString(),
    finished_at: local(2, 17, 2).toISOString(),
    missed: [
      { start: local(2, 9, 0).toISOString(), step_seconds: 60, count: 3 },
      { start: local(2, 17, 0).toISOString(), step_seconds: 60, count: 3 },
    ],
  };
  const days = missedByDay(run, local(1, 0, 0), local(9, 0, 0));
  assert.equal(days.length, 1);
  assert.equal(days[0].count, 6);
  assert.deepEqual(days[0].last, local(2, 17, 2));
});

test("a single missed time without segments still counts once", () => {
  const run = { status: "missed", started_at: local(4, 4, 0).toISOString(), finished_at: null };
  assert.equal(missedCount(run), 1);
  assert.equal(missedByDay(run, local(4, 0, 0), local(5, 0, 0))[0].count, 1);
});

test("planned times are combined into evenly spaced segments", () => {
  const times = [0, 10, 20, 30, 34].map((minute) => local(8, 9, minute));
  assert.deepEqual(
    toSegments(times).map((segment) => [segment.step_seconds, segment.count]),
    [
      [600, 4],
      [0, 1],
    ],
  );
  assert.deepEqual(toSegments([]), []);
});

test("planned segments keep the part of each day", () => {
  const days = segmentsByDay(
    [{ start: local(1, 22, 0).toISOString(), step_seconds: 3600, count: 5 }],
    local(1, 0, 0),
    local(9, 0, 0),
  );
  assert.deepEqual(
    days.map((day) => day.count),
    [2, 3],
  );
  assert.deepEqual(days[1].segments, [
    { start: local(2, 0, 0).toISOString(), step_seconds: 3600, count: 3 },
  ]);
});

test("records with too many missed times only give each day's span", () => {
  // 12-01 10:00 到 12-03 08:00，没有逐个列出
  const over = {
    status: "missed",
    started_at: local(1, 10, 0).toISOString(),
    finished_at: local(3, 8, 0).toISOString(),
    missed: [],
    missed_over: 100_000,
  };
  assert.equal(missedCount(over), 100_000);
  const days = missedByDay(over, local(1, 0, 0), local(4, 0, 0));
  assert.deepEqual(
    days.map((day) => [day.first.getDate(), day.first.getHours(), day.last.getDate(), day.count]),
    [
      [1, 10, 1, 0],
      [2, 0, 2, 0],
      [3, 0, 3, 0],
    ],
  );
  assert.equal(days[2].last.getTime(), local(3, 8, 0).getTime());
});

test("segment times expand a few points", () => {
  const times = segmentTimes([
    { start: local(1, 9, 0).toISOString(), step_seconds: 0, count: 1 },
    { start: local(1, 21, 0).toISOString(), step_seconds: 3600, count: 2 },
  ]);
  assert.deepEqual(
    times.map((time) => time.getHours()),
    [9, 21, 22],
  );
});
