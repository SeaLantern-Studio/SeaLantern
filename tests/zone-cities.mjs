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

test("traditional Chinese uses its own city names", () => {
  assert.equal(zoneCity("America/New_York", "zh-TW"), "紐約");
  assert.equal(zoneCity("Japan", "zh-TW"), "東京");
  // 繁简相同的用简体表里的
  assert.equal(zoneCity("Asia/Shanghai", "zh-TW"), "上海");
});
