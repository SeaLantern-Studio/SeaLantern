import assert from "node:assert/strict";
import test from "node:test";

import { LogFeed } from "../src/components/console/logFeed.ts";
import { matchesQuery } from "../src/components/console/logFilter.ts";

const entry = (sequence, timestamp = sequence, info = {}) => ({
  sequence,
  timestamp,
  line: `line ${sequence}`,
  ...info,
});

/** 假的后端：stored 是已经写进数据库的日志，gate 可以让读取停在半路。 */
function setup({ limit = 100, stored = 0 } = {}) {
  const state = {
    stored: Array.from({ length: stored }, (_, i) => entry(i + 1)),
    limit,
    shown: [],
  };
  const calls = [];
  const feed = new LogFeed({
    fetch: async (_serverId, since, max, query) => {
      calls.push(since);
      await state.gate;
      if (state.fail) throw new Error("offline");
      return state.stored
        .filter((item) => item.sequence > since && (!query || matchesQuery(item, query)))
        .slice(-max);
    },
    limit: () => state.limit,
    query: () => state.query,
    onChange: (lines) => (state.shown = lines),
    emptyNote: () => "empty",
    failedNote: () => "failed",
  });
  const texts = () => {
    feed.flush();
    return state.shown.map((line) => line.raw);
  };
  return { state, feed, calls, texts };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 5));
const range = (from, to) => Array.from({ length: to - from + 1 }, (_, i) => `line ${from + i}`);

test("读历史时来的新日志不重复、不乱序", async () => {
  const { state, feed, texts } = setup({ stored: 3 });
  let open;
  state.gate = new Promise((resolve) => (open = resolve));
  const loading = feed.sync("a");
  // 3 已经在历史里，5 比 4 先到
  for (const sequence of [3, 5, 4]) feed.receive("a", entry(sequence));
  open();
  await loading;
  assert.deepEqual(texts(), range(1, 5));
});

test("发现跳号就补取，取不到也不会卡住", async () => {
  const { state, feed, calls, texts } = setup({ stored: 2 });
  await feed.sync("a");
  state.stored.push(entry(3), entry(4), entry(5));
  feed.receive("a", entry(5));
  await settle();
  assert.deepEqual(texts(), range(1, 5));
  assert.deepEqual(calls, [0, 2]);

  // 7 真的不存在
  feed.receive("a", entry(8));
  await settle();
  feed.receive("a", entry(9));
  assert.deepEqual(texts(), [...range(1, 5), "line 8", "line 9"]);
});

test("缺的比能显示的多时整个换成最新的", async () => {
  const { state, feed, texts } = setup({ limit: 3, stored: 3 });
  await feed.sync("a");
  state.stored = Array.from({ length: 20 }, (_, i) => entry(i + 1));
  await feed.sync("a");
  assert.deepEqual(texts(), range(18, 20));
});

test("重新加载后行 id 继续递增，只保留读得到的行", async () => {
  const { state, feed, texts } = setup({ stored: 3 });
  await feed.sync("a");
  const before = state.shown.at(-1).id;
  state.limit = 2;
  await feed.load("a");
  assert.deepEqual(texts(), range(2, 3));
  assert.ok(state.shown[0].id > before);
  assert.ok(state.shown[1].id > state.shown[0].id);
});

test("清空后新日志照常显示，重新进入时读回历史", async () => {
  const { state, feed, texts } = setup({ stored: 2 });
  await feed.sync("a");
  feed.clear();
  assert.deepEqual(texts(), []);
  state.stored.push(entry(3));
  feed.receive("a", entry(3));
  assert.deepEqual(texts(), ["line 3"]);
  await feed.sync("a");
  assert.deepEqual(texts(), range(1, 3));
});

test("日志库被换掉、编号重新开始时重新加载", async () => {
  const { state, feed, texts } = setup({ stored: 5 });
  await feed.sync("a");
  state.stored = [entry(1, 100), entry(2, 101)];
  feed.receive("a", entry(2, 101));
  await settle();
  assert.deepEqual(texts(), range(1, 2));
});

test("切换服务器后丢弃上一台的结果和推送", async () => {
  const { state, feed, texts } = setup({ stored: 2 });
  let open;
  state.gate = new Promise((resolve) => (open = resolve));
  const first = feed.sync("a");
  const second = feed.sync("b");
  feed.receive("a", entry(3));
  open();
  await Promise.all([first, second]);
  assert.deepEqual(texts(), range(1, 2));
});

test("没有日志和加载失败的说明不算内容，重新加载后不留下", async () => {
  const { state, feed, texts } = setup();
  await feed.sync("a");
  assert.deepEqual(texts(), ["empty"]);
  assert.equal(feed.text(), "");

  state.fail = true;
  await feed.load("a");
  assert.deepEqual(texts(), ["empty", "failed"]);
  state.fail = false;
  state.stored = [entry(1)];
  await feed.sync("a");
  assert.deepEqual(texts(), ["line 1"]);
  assert.equal(feed.text(), "line 1");
});

test("同时要求加载同一台服务器时只读一次", async () => {
  const { feed, calls, texts } = setup({ stored: 2 });
  await Promise.all([feed.sync("a"), feed.sync("a")]);
  assert.deepEqual(calls, [0]);
  assert.deepEqual(texts(), range(1, 2));
});

test("筛选时历史和新日志都只留下符合的，不符合的不会被当成跳号", async () => {
  const error = { level: "error" };
  const { state, feed, calls, texts } = setup({ limit: 3 });
  state.query = { levels: ["error"], sources: [] };
  state.stored = [entry(1, 1, error), entry(2), entry(3, 3, error), entry(4)];
  await feed.sync("a");
  assert.deepEqual(texts(), ["line 1", "line 3"]);

  // 历史停在 3，4 不符合：第一次看起来跳号，补取一次就接上
  state.stored.push(entry(5));
  feed.receive("a", entry(5));
  await settle();
  feed.receive("a", entry(6, 6, error));
  feed.receive("a", entry(7));
  feed.receive("a", entry(8, 8, error));
  assert.deepEqual(texts(), ["line 3", "line 6", "line 8"]);
  assert.deepEqual(calls, [0, 3]);

  state.query = undefined;
  await feed.load("a");
  assert.deepEqual(texts(), range(3, 5));
});

test("时间段往后移时去掉过了时间的行", async () => {
  const { feed, texts } = setup({ stored: 5 });
  await feed.sync("a");
  feed.dropBefore(4);
  assert.deepEqual(texts(), range(4, 5));
});
