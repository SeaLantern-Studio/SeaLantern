import assert from "node:assert/strict";
import test from "node:test";

import {
  completionsFor,
  toSingleLine,
  withCompletion,
} from "../src/components/console/commandInput.ts";

const tree = [
  { label: "time", children: [{ label: "set", children: [{ label: "day" }] }, { label: "query" }] },
  { label: "title" },
  { label: "say" },
];
const labels = (text) => completionsFor(tree, text).map((item) => item.label);

test("按已经写完的参数往下找，不分大小写", () => {
  assert.deepEqual(labels(""), ["time", "title", "say"]);
  assert.deepEqual(labels("TI"), ["time", "title"]);
  assert.deepEqual(labels("time "), ["set", "query"]);
  assert.deepEqual(labels("time  s"), ["set"]);
  assert.deepEqual(labels("time set day "), []);
  assert.deepEqual(labels("unknown "), []);
});

test("补全只换掉最后一段", () => {
  assert.equal(withCompletion("ti", "title"), "title");
  assert.equal(withCompletion("time s", "set"), "time set");
  assert.equal(withCompletion("time ", "query"), "time query");
});

test("粘贴的多行内容连成一行，行内的空格不动", () => {
  assert.equal(toSingleLine("\nsay a  b\r\n"), "say a  b");
  assert.equal(
    toSingleLine('tellraw @a {\n    "text": "hi",\r\n\n\t"bold": true\n}'),
    'tellraw @a { "text": "hi", "bold": true }',
  );
});
