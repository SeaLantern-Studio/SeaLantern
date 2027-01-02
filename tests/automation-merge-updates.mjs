import assert from "node:assert/strict";
import test from "node:test";

import { mergeUpdates } from "../src/components/views/automation/mergeUpdates.ts";

test("unchanged items keep their objects, changed ones are replaced", () => {
  const a = { id: "a", status: "running" };
  const b = { id: "b", status: "succeeded" };
  const merged = mergeUpdates(
    [a, b],
    [
      { id: "c", status: "queued" },
      { id: "a", status: "succeeded" },
      { id: "b", status: "succeeded" },
    ],
    (item) => item.id,
  );
  assert.deepEqual(
    merged.map((item) => item.id),
    ["c", "a", "b"],
  );
  assert.notEqual(merged[1], a, "内容变了的换成新的");
  assert.equal(merged[2], b, "内容没变的沿用原来的对象");
});
