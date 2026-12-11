import assert from "node:assert/strict";
import test from "node:test";

import { zoneCity } from "../src/utils/zoneCities.ts";

test("aliases without a slash still name a city", () => {
  assert.equal(zoneCity("PRC", "zh-CN"), "上海");
  assert.equal(zoneCity("Japan", "zh-CN"), "东京");
  assert.equal(zoneCity("Japan", "en-US"), "Tokyo");
});

test("new identifiers use the city table's spelling", () => {
  assert.equal(zoneCity("Asia/Kolkata", "zh-CN"), "加尔各答");
  assert.equal(zoneCity("Asia/Kolkata", "en-US"), "Kolkata");
  assert.equal(zoneCity("Pacific/Kanton", "zh-CN"), "坎顿岛");
});

test("zones without a city give nothing", () => {
  assert.equal(zoneCity("UTC", "zh-CN"), null);
  assert.equal(zoneCity("Etc/GMT+8", "en-US"), null);
});
