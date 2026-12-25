import assert from "node:assert/strict";
import test from "node:test";

import { emptyFilter, matchesQuery, toQuery } from "../src/components/console/logFilter.ts";

const now = new Date(2026, 11, 24, 21, 30, 15);
const at = (...parts) => new Date(2026, 11, ...parts).getTime() / 1000;

test("没选条件时不筛选，选了时间就换算成起止时刻", () => {
  const filter = emptyFilter();
  assert.equal(toQuery(filter, now), undefined);
  const bounds = (time, range = filter.range) => {
    const { from, to } = toQuery({ ...filter, time, range }, now);
    return [from, to];
  };
  assert.deepEqual(bounds("10m"), [at(24, 21, 20, 15), undefined]);
  assert.deepEqual(bounds("1h"), [at(24, 20, 30, 15), undefined]);
  assert.deepEqual(bounds("today"), [at(24), undefined]);
  // 结束的那一分钟也算在内
  const range = {
    fromDate: "2026-12-23",
    fromTime: "15:00",
    toDate: "2026-12-23",
    toTime: "18:59",
  };
  assert.deepEqual(bounds("custom", range), [at(23, 15), at(23, 19)]);
});

test("同类条件满足一个即可，不同类要同时满足", () => {
  const query = { levels: ["error", "none"], sources: ["server"], from: 10, to: 20 };
  const line = { sequence: 1, timestamp: 10, line: "", source: "server", level: "error" };
  assert.ok(matchesQuery(line, query));
  assert.ok(matchesQuery({ ...line, level: undefined }, query));
  for (const change of [
    { level: "info" },
    { source: "sealantern" },
    { timestamp: 9 },
    { timestamp: 20 },
  ]) {
    assert.ok(!matchesQuery({ ...line, ...change }, query), JSON.stringify(change));
  }
});
