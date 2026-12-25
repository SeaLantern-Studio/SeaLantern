import assert from "node:assert/strict";
import test from "node:test";

import { CHUNK_SIZE, chunkLines, parseLogLine } from "../src/components/console/logLine.ts";

const parse = (raw, info) => parseLogLine(0, raw, info);
const tags = (raw, info) => parse(raw, info).tags.map((tag) => [tag.text, tag.kind]);

test("行首的方括号分成时间、来源和后端标出的级别，冒号不进正文", () => {
  const paper = parse("\x1b[m\x1b[0m[08:50:59 INFO] [Minecraft]: View Distance: 10", {
    level: "info",
    level_tag: "[08:50:59 INFO]",
  });
  assert.deepEqual(
    paper.tags.map((tag) => tag.kind),
    ["info", "source"],
  );
  assert.equal(paper.body, "View Distance: 10");
  assert.deepEqual(
    tags("[12:00:00] [Server thread/WARN]: Can't keep up!", {
      level: "warning",
      level_tag: "[Server thread/WARN]",
    }),
    [
      ["[12:00:00]", "time"],
      ["[Server thread/WARN]", "warning"],
    ],
  );
  assert.deepEqual(tags("[Sea Lantern] hi", { level: "none" }), [["[Sea Lantern]", "source"]]);
});

test("冒号后面的方括号是正文", () => {
  const line = parse("[12:00:00 INFO]: [Essentials] Enabled");
  assert.equal(line.tags.length, 1);
  assert.equal(line.body, "[Essentials] Enabled");
});

test("切开的片段拼起来还是原文，导出用未处理的原文", () => {
  for (const raw of ["[12:00:00] [main/INFO]: a [b] c", "\tat a.b.C.d(C.java:1)", "> list", ""]) {
    assert.equal(
      parse(raw)
        .segments.map((segment) => segment.text)
        .join(""),
      raw,
    );
  }
  assert.equal(parse("\x1b[0mhi").raw, "\x1b[0mhi");
  assert.equal(parse("\x1b[0mhi").text, "hi");
});

test("命令按来源识别，显示和导出时加上提示符", () => {
  const line = parse("say [hi]", { source: "sealantern::user" });
  assert.equal(line.type, "input");
  assert.equal(line.raw, ">>> say [hi]");
  assert.equal(line.body, ">>> say [hi]");
  assert.deepEqual(line.tags, []);
  assert.equal(parse("> quoted", { source: "server" }).type, "output");
});

test("没有标签的行整行按级别上色，有标签的只给标签上色", () => {
  assert.equal(parse("java ERROR here", { level: "error" }).type, "error");
  assert.equal(parse("WARNING: old java", { level: "warning" }).type, "warning");
  assert.equal(parse("plain", { level: "none" }).type, "output");
  const tagged = { level: "error", level_tag: "[ERROR]" };
  assert.equal(parse("[ERROR]: Boom", tagged).type, "output");
});

test("内容没变的块沿用原来的对象", () => {
  const lines = Array.from({ length: CHUNK_SIZE * 3 }, (_, id) => parseLogLine(id, `line ${id}`));
  const before = chunkLines(lines, []);
  assert.equal(before.length, 3);

  // 追加一行，同时从头上丢掉一行：只有第一块变，另外多出一块
  const next = [...lines.slice(1), parseLogLine(CHUNK_SIZE * 3, "new")];
  const after = chunkLines(next, before);
  assert.notEqual(after[0], before[0]);
  assert.equal(after[1], before[1]);
  assert.equal(after[2], before[2]);
  assert.equal(after.length, 4);
  assert.deepEqual(
    after.flatMap((chunk) => chunk.lines),
    next,
  );
});
