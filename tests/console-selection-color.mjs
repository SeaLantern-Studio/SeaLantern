import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const css = await readFile(new URL("../src/styles/views/ConsoleView.css", import.meta.url), "utf8");

test("控制台显式指定高对比度主题色选区,避免回退到深色默认选中框", () => {
  const rule = css.match(/\.console-log-body ::selection \{([^}]*)\}/);
  assert.ok(rule, "未找到日志区的 ::selection 样式");
  assert.match(
    rule[1],
    /background-color: color-mix\(in srgb, var\(--sl-primary\) 26%, transparent\)/,
  );
});
