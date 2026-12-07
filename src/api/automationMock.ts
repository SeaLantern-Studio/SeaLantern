/**
 * 自动任务接口的内存模拟（后端实现之前用于预览界面）。
 *
 * 数据只存在于内存，刷新页面后会重新生成。示例任务和执行记录按服务器
 * 第一次被访问时生成，记录时间相对「现在」计算，保证日程视图里有内容。
 */

import type {
  AutomationAction,
  AutomationNotice,
  AutomationRun,
  AutomationRunPage,
  AutomationSettings,
  AutomationTask,
  AutomationTaskDraft,
  EventMatcher,
  RunStatus,
  SkippedTrigger,
  SkippedTriggerPage,
} from "@api/automation";
import {
  buildExpression,
  occurrencesBetween,
  parseExpression,
  previewNextRun,
} from "@utils/cronSchedule";

const DAY = 86_400_000;

const tasksByServer = new Map<string, AutomationTask[]>();
const runsByServer = new Map<string, AutomationRun[]>();
const skippedByServer = new Map<string, SkippedTrigger[]>();
let idCounter = 0;

function uid(prefix: string): string {
  idCounter += 1;
  return `${prefix}-${idCounter}`;
}

function delay<T>(value: T, ms = 120): Promise<T> {
  return new Promise((resolve) => setTimeout(() => resolve(structuredClone(value)), ms));
}

function settings(patch: Partial<AutomationSettings> = {}): AutomationSettings {
  return {
    when_running: "skip",
    queue_limit: 5,
    rate_limit_per_minute: 10,
    skip_notice: "page",
    failure_notice: "page",
    catch_up: false,
    catch_up_limit: 1,
    max_depth: 3,
    listen_max_seconds: 3600,
    keep_runs: null,
    max_runs: null,
    ...patch,
  };
}

function matcher(patch: Partial<EventMatcher>): EventMatcher {
  return { event: "player_join", players: [], keyword: "", pattern: "", ...patch };
}

function act<T extends AutomationAction["kind"]>(
  kind: T,
  rest: Omit<Extract<AutomationAction, { kind: T }>, "kind" | "id">,
): AutomationAction {
  return { kind, id: uid("act"), ...rest } as AutomationAction;
}

function nextRun(trigger: AutomationTask["trigger"], enabled: boolean): string | null {
  if (!enabled || trigger.kind !== "schedule") return null;
  return previewNextRun(parseExpression(trigger.cron_expression))?.toISOString() ?? null;
}

/** 简单的确定性伪随机，保证同一服务器每次生成的示例一致。 */
function seededRandom(seed: number): () => number {
  let state = seed;
  return () => {
    state = (state * 1_103_515_245 + 12_345) % 2_147_483_648;
    return state / 2_147_483_648;
  };
}

function seedTasks(serverId: string): AutomationTask[] {
  const daily = buildExpression({
    kind: "daily",
    intervalMinutes: 30,
    minute: 0,
    time: "04:00",
    date: "",
    weekdays: [],
    expression: "",
  });
  const weekly = buildExpression({
    kind: "weekly",
    intervalMinutes: 30,
    minute: 0,
    time: "05:00",
    date: "",
    weekdays: [1, 4],
    expression: "",
  });
  const newYear = buildExpression({
    kind: "once",
    intervalMinutes: 30,
    minute: 0,
    time: "23:59",
    date: `${new Date().getFullYear()}-12-31`,
    weekdays: [],
    expression: "",
  });
  const yesterday = new Date(Date.now() - DAY);
  const maintenance = buildExpression({
    kind: "once",
    intervalMinutes: 30,
    minute: 0,
    time: "22:00",
    date: `${yesterday.getFullYear()}-${String(yesterday.getMonth() + 1).padStart(2, "0")}-${String(yesterday.getDate()).padStart(2, "0")}`,
    weekdays: [],
    expression: "",
  });
  const evening = buildExpression({
    kind: "daily",
    intervalMinutes: 30,
    minute: 0,
    time: "20:00",
    date: "",
    weekdays: [],
    expression: "",
  });
  const every30 = buildExpression({
    kind: "interval",
    intervalMinutes: 30,
    minute: 0,
    time: "00:00",
    date: "",
    weekdays: [],
    expression: "",
  });

  const drafts: (AutomationTaskDraft & Partial<AutomationTask>)[] = [
    {
      server_id: serverId,
      name: "每日重启",
      icon: "rotate-cw",
      icon_color: null,
      enabled: true,
      trigger: { kind: "schedule", cron_expression: daily },
      actions: [
        act("command", {
          text: "say 服务器将在 1 分钟后重启，请做好准备，重启大约需要 30 秒\nsave-all",
          when_unmet: "fail",
        }),
        act("wait", { seconds: 60 }),
        act("restart", { wait_ready: true, timeout_seconds: 300 }),
        act("command", { text: "say 服务器已恢复，欢迎回来", when_unmet: "fail" }),
      ],
      settings: settings(),
      last_run: { at: "", status: "succeeded", error: null },
    },
    {
      server_id: serverId,
      name: "定时安全备份",
      icon: "archive",
      icon_color: "green",
      enabled: true,
      trigger: { kind: "schedule", cron_expression: weekly },
      actions: [
        act("command", { text: "say 5 分钟后停服备份，请尽快下线", when_unmet: "skip" }),
        act("wait", { seconds: 300 }),
        act("stop", { force_after_seconds: 120, when_unmet: "skip" }),
        act("backup", { contents: ["world", "config", "plugins"], when_running: "skip" }),
        act("start", { wait_ready: true, timeout_seconds: 300, when_unmet: "skip" }),
      ],
      settings: settings({ catch_up: true, catch_up_limit: 1 }),
      last_run: { at: "", status: "succeeded_with_skips", error: null },
      running: { step: 2, total: 5, label: "等待 300 秒", queued: 0 },
    },
    {
      server_id: serverId,
      name: "进服欢迎",
      icon: "hand",
      icon_color: null,
      enabled: true,
      trigger: { kind: "event", ...matcher({ event: "player_join" }) },
      actions: [
        act("wait", { seconds: 3 }),
        act("command", { text: 'tellraw {player} "欢迎回来，{player}！"', when_unmet: "fail" }),
      ],
      settings: settings({ when_running: "queue" }),
      running: { step: 1, total: 2, label: "等待 3 秒", queued: 2 },
      last_run: { at: "", status: "succeeded", error: null },
    },
    {
      server_id: serverId,
      name: "聊天口令：!在线",
      icon: "message-square",
      icon_color: "blue",
      enabled: true,
      trigger: { kind: "event", ...matcher({ event: "player_chat", keyword: "!在线" }) },
      actions: [act("command", { text: "list", when_unmet: "fail" })],
      settings: settings({ rate_limit_per_minute: 5 }),
      last_run: { at: "", status: "succeeded", error: null },
      skipped_unseen: 3,
    },
    {
      server_id: serverId,
      name: "崩溃自动拉起",
      icon: "heart-pulse",
      icon_color: "red",
      enabled: true,
      trigger: { kind: "event", ...matcher({ event: "server_crashed" }) },
      actions: [
        act("record_start", {}),
        act("start", { wait_ready: true, timeout_seconds: 300, when_unmet: "skip" }),
        act("notify", { title: "服务器已自动重启", message: "检测到服务器异常退出，已重新启动" }),
      ],
      settings: settings({ rate_limit_per_minute: 2 }),
      last_run: { at: "", status: "failed", error: "第 2 步：启动超时（300 秒内未启动完成）" },
    },
    {
      server_id: serverId,
      name: "存档确认",
      icon: "save",
      icon_color: null,
      enabled: false,
      trigger: { kind: "schedule", cron_expression: every30 },
      actions: [
        act("command", { text: "save-all", when_unmet: "skip" }),
        act("listen", {
          matcher: matcher({ event: "custom", pattern: "^Saved the game" }),
          timeout_seconds: 30,
          on_match: [],
          on_timeout: [
            act("notify", { title: "存档超时", message: "save-all 后 30 秒内没有完成保存" }),
            act("end", { success: false }),
          ],
        }),
      ],
      settings: settings(),
      last_run: null,
    },
    {
      server_id: serverId,
      name: "跨年祝福",
      icon: "party-popper",
      icon_color: "pink",
      enabled: true,
      trigger: { kind: "schedule", cron_expression: newYear },
      actions: [act("command", { text: "say 新年快乐！感谢大家这一年的陪伴", when_unmet: "skip" })],
      settings: settings({ max_runs: 1 }),
      last_run: null,
    },
    {
      server_id: serverId,
      name: "维护通知",
      icon: "wrench",
      icon_color: null,
      // 昨晚执行过一次，已自动停用
      enabled: false,
      trigger: { kind: "schedule", cron_expression: maintenance },
      actions: [act("command", { text: "say 今晚 23:00 停服维护 30 分钟", when_unmet: "skip" })],
      settings: settings({ max_runs: 1 }),
      last_run: { at: "", status: "succeeded", error: null },
      run_count: 1,
    },
    {
      server_id: serverId,
      name: "开服活动公告",
      icon: "megaphone",
      icon_color: "orange",
      // 每天一次、共 7 次，已经播完自动停用
      enabled: false,
      trigger: { kind: "schedule", cron_expression: evening },
      actions: [
        act("command", {
          text: "say 开服活动进行中：每日登录可领取礼包，输入 /kit daily 领取",
          when_unmet: "skip",
        }),
      ],
      settings: settings({ max_runs: 7 }),
      last_run: { at: "", status: "succeeded", error: null },
      run_count: 7,
    },
  ];

  return drafts.map((draft) => ({
    skipped_unseen: 0,
    run_count: 0,
    running: null,
    last_run: null,
    ...draft,
    id: uid("task"),
    next_run_at: nextRun(draft.trigger, draft.enabled),
  }));
}

const PLAYERS = ["Steve", "Alex", "Notch_Fan", "小明", "CreeperHunter"];

function makeRun(
  task: { id: string; name: string },
  at: Date,
  status: RunStatus,
  trigger: AutomationRun["trigger"],
  extra: Partial<AutomationRun> = {},
): AutomationRun {
  const finished =
    status === "missed" ? null : new Date(at.getTime() + 2_000 + (at.getTime() % 90_000));
  return {
    id: uid("run"),
    task_id: task.id,
    task_name: task.name,
    task_deleted: false,
    trigger,
    queued_at: null,
    started_at: at.toISOString(),
    finished_at: finished?.toISOString() ?? null,
    status,
    error: null,
    steps: [],
    recordings: [],
    ...extra,
  };
}

/** 进服欢迎的一次执行：等 3 秒再发欢迎语；queuedFor 大于 0 时表示先排了这么久的队。 */
function welcomeRun(
  task: { id: string; name: string },
  start: Date,
  player: string,
  queuedFor: number,
): AutomationRun {
  const text = `发送命令：tellraw ${player} "欢迎回来，${player}！"`;
  const sent = new Date(start.getTime() + 3_000);
  return makeRun(
    task,
    start,
    "succeeded",
    { kind: "event", event: "player_join", variables: { player } },
    {
      queued_at: queuedFor > 0 ? new Date(start.getTime() - queuedFor).toISOString() : null,
      finished_at: new Date(sent.getTime() + 150).toISOString(),
      steps: [
        {
          path: "1",
          label: "等待 3 秒",
          status: "succeeded",
          at: start.toISOString(),
          message: null,
        },
        { path: "2", label: text, status: "succeeded", at: sent.toISOString(), message: null },
      ],
    },
  );
}

/** 还在队列里等着的一次触发。 */
function queuedRun(task: { id: string; name: string }, at: Date, player: string): AutomationRun {
  return makeRun(
    task,
    at,
    "queued",
    { kind: "event", event: "player_join", variables: { player } },
    { queued_at: at.toISOString(), finished_at: null },
  );
}

function seedRuns(tasks: AutomationTask[], seed: number): AutomationRun[] {
  const random = seededRandom(seed);
  const now = new Date();
  const from = new Date(now.getTime() - 14 * DAY);
  const runs: AutomationRun[] = [];
  const [restart, backup, welcome, chat, crash] = tasks;

  for (const at of occurrencesBetween(
    parseExpression((restart.trigger as { cron_expression: string }).cron_expression),
    from,
    now,
  )) {
    const missed = random() < 0.08;
    runs.push(
      makeRun(
        restart,
        at,
        missed ? "missed" : "succeeded",
        { kind: "schedule", variables: {} },
        {
          steps: missed
            ? []
            : [
                {
                  path: "1",
                  label: "发送命令：say 服务器将在 1 分钟后重启",
                  status: "succeeded",
                  at: at.toISOString(),
                  message: null,
                },
                {
                  path: "2",
                  label: "等待 60 秒",
                  status: "succeeded",
                  at: at.toISOString(),
                  message: null,
                },
                {
                  path: "3",
                  label: "重启服务器",
                  status: "succeeded",
                  at: at.toISOString(),
                  message: "启动完成，用时 18 秒",
                },
                {
                  path: "4",
                  label: "发送命令：say 服务器已恢复，欢迎回来",
                  status: "succeeded",
                  at: at.toISOString(),
                  message: null,
                },
              ],
        },
      ),
    );
  }

  for (const at of occurrencesBetween(
    parseExpression((backup.trigger as { cron_expression: string }).cron_expression),
    from,
    now,
  )) {
    const skipped = random() < 0.4;
    runs.push(
      makeRun(
        backup,
        at,
        skipped ? "succeeded_with_skips" : "succeeded",
        { kind: "schedule", variables: {} },
        {
          steps: [
            {
              path: "1",
              label: "发送命令：say 5 分钟后停服备份",
              status: "succeeded",
              at: at.toISOString(),
              message: null,
            },
            {
              path: "2",
              label: "等待 300 秒",
              status: "succeeded",
              at: at.toISOString(),
              message: null,
            },
            {
              path: "3",
              label: "停止服务器",
              status: skipped ? "skipped" : "succeeded",
              at: at.toISOString(),
              message: skipped ? "服务器已经停止" : null,
            },
            {
              path: "4",
              label: "备份",
              status: "succeeded",
              at: at.toISOString(),
              message: "已创建备份：自动任务·定时安全备份",
            },
            {
              path: "5",
              label: "启动服务器",
              status: "succeeded",
              at: at.toISOString(),
              message: null,
            },
          ],
        },
      ),
    );
  }

  for (let day = 0; day < 14; day += 1) {
    const base = new Date(now.getTime() - day * DAY);
    base.setHours(0, 0, 0, 0);
    const joins = 4 + Math.floor(random() * 10);
    for (let i = 0; i < joins; i += 1) {
      const at = new Date(base.getTime() + (9 + random() * 14) * 3_600_000);
      if (at > now) continue;
      const player = PLAYERS[Math.floor(random() * PLAYERS.length)];
      const queuedFor = random() < 0.2 ? 1_000 + Math.floor(random() * 5_000) : 0;
      runs.push(welcomeRun(welcome, at, player, queuedFor));
    }
    if (random() < 0.5) {
      const at = new Date(base.getTime() + (12 + random() * 10) * 3_600_000);
      if (at <= now) {
        const player = PLAYERS[Math.floor(random() * PLAYERS.length)];
        runs.push(
          makeRun(chat, at, "succeeded", {
            kind: "event",
            event: "player_chat",
            variables: { player, message: "!在线" },
          }),
        );
      }
    }
  }

  const crashAt = new Date(now.getTime() - 1 * DAY);
  crashAt.setHours(15, 42, 0, 0);
  runs.push(
    makeRun(
      crash,
      crashAt,
      "failed",
      { kind: "event", event: "server_crashed", variables: { exit_code: "1" } },
      {
        error: "第 2 步：启动超时（300 秒内未启动完成）",
        steps: [
          {
            path: "1",
            label: "开始记录",
            status: "succeeded",
            at: crashAt.toISOString(),
            message: null,
          },
          {
            path: "2",
            label: "启动服务器",
            status: "failed",
            at: crashAt.toISOString(),
            message: "300 秒内未启动完成",
          },
        ],
        recordings: [
          [
            "[15:42:03] [Server thread/INFO]: Starting minecraft server version 1.21.4",
            "[15:42:04] [Server thread/INFO]: Loading properties",
            "[15:42:09] [Server thread/WARN]: Failed to load datapack bukkit",
            "[15:42:31] [Server thread/ERROR]: Encountered an unexpected exception",
            "java.lang.OutOfMemoryError: Java heap space",
            "[自动任务·崩溃自动拉起] 启动服务器：300 秒内未启动完成",
          ],
        ],
      },
    ),
  );

  // 进服欢迎现在正在执行，后面还排着两次
  const current = new Date(now.getTime() - 2_000);
  runs.push({
    ...welcomeRun(welcome, current, "Alex", 0),
    status: "running",
    finished_at: null,
    steps: [
      {
        path: "1",
        label: "等待 3 秒",
        status: "running",
        at: current.toISOString(),
        message: null,
      },
    ],
  });
  for (const [offset, player] of [
    [1_200, "Steve"],
    [600, "小明"],
  ] as const) {
    const at = new Date(now.getTime() - offset);
    runs.push(queuedRun(welcome, at, player));
  }

  const notice = tasks.find((task) => task.name === "维护通知");
  if (notice) {
    const at = new Date(now.getTime() - DAY);
    at.setHours(22, 0, 0, 0);
    runs.push(makeRun(notice, at, "succeeded", { kind: "schedule", variables: {} }));
  }

  // 开服活动公告：前 7 天每晚 20:00 播一次，播满后自动停用
  const announce = tasks.find((task) => task.name === "开服活动公告");
  if (announce) {
    for (let day = 7; day >= 1; day -= 1) {
      const at = new Date(now.getTime() - day * DAY);
      at.setHours(20, 0, 0, 0);
      runs.push(makeRun(announce, at, "succeeded", { kind: "schedule", variables: {} }));
    }
  }

  // 已删除任务留下的记录
  const deleted = { id: "task-deleted", name: "周末活动公告" };
  for (let day = 2; day < 14; day += 7) {
    const at = new Date(now.getTime() - day * DAY);
    at.setHours(20, 0, 0, 0);
    runs.push(
      makeRun(
        deleted,
        at,
        "succeeded",
        { kind: "schedule", variables: {} },
        { task_deleted: true },
      ),
    );
  }

  return runs.toSorted((a, b) => Date.parse(a.started_at) - Date.parse(b.started_at));
}

/** 没执行时生效的上限，记进记录里；之后改了设置也能看到当时的值。 */
function skipLimit(task: AutomationTask, reason: SkippedTrigger["reason"]): number | null {
  if (reason === "rate_limit") return task.settings.rate_limit_per_minute;
  if (reason === "queue_full") return task.settings.queue_limit;
  return null;
}

function chatTrigger(player: string): SkippedTrigger["trigger"] {
  return { kind: "event", event: "player_chat", variables: { player, message: "!在线" } };
}

function joinTrigger(player: string): SkippedTrigger["trigger"] {
  return { kind: "event", event: "player_join", variables: { player } };
}

/**
 * 没执行的触发：聊天口令被次数保护拦截（最近 3 次还没看过），
 * 进服欢迎几个人同时进服时队列满了，定时备份有一次赶上上一次还没结束。
 */
function seedSkipped(tasks: AutomationTask[]): SkippedTrigger[] {
  const now = Date.now();
  const [, backup, welcome, chat] = tasks;
  const items: SkippedTrigger[] = [];
  const add = (
    task: AutomationTask,
    ago: number,
    reason: SkippedTrigger["reason"],
    trigger: SkippedTrigger["trigger"],
  ) =>
    items.push({
      id: uid("skip"),
      task_id: task.id,
      task_name: task.name,
      task_deleted: false,
      at: new Date(now - ago).toISOString(),
      reason,
      limit: skipLimit(task, reason),
      trigger,
    });
  for (const [ago, player] of [
    [12 * 60_000, "CreeperHunter"],
    [12 * 60_000 + 8_000, "CreeperHunter"],
    [12 * 60_000 + 15_000, "CreeperHunter"],
    [26 * 3_600_000, "小明"],
    [26 * 3_600_000 + 5_000, "小明"],
    [3 * DAY + 4 * 3_600_000, "Notch_Fan"],
    [3 * DAY + 4 * 3_600_000 + 9_000, "Notch_Fan"],
  ] as const) {
    add(chat, ago, "rate_limit", chatTrigger(player));
  }
  add(welcome, 2 * DAY + 3_600_000, "queue_full", joinTrigger("Alex"));
  add(welcome, 2 * DAY + 3_600_000 - 2_000, "queue_full", joinTrigger("Steve"));
  add(backup, 5 * DAY, "running", { kind: "schedule", variables: {} });
  return items.toSorted((a, b) => b.at.localeCompare(a.at));
}

function ensureServer(serverId: string): AutomationTask[] {
  let tasks = tasksByServer.get(serverId);
  if (!tasks) {
    tasks = seedTasks(serverId);
    const runs = seedRuns(tasks, serverId.length * 7919 + 17);
    for (const task of tasks) {
      const last = runs.findLast(
        (run) => run.task_id === task.id && !["missed", "running", "queued"].includes(run.status),
      );
      if (task.last_run && last) task.last_run = { ...task.last_run, at: last.started_at };
      else task.last_run = null;
    }
    tasksByServer.set(serverId, tasks);
    runsByServer.set(serverId, runs);
    skippedByServer.set(serverId, seedSkipped(tasks));
  }
  return tasks;
}

// ---------------------------------------------------------------- 提醒

const noticeListeners = new Set<(notice: AutomationNotice) => void>();

function emitNotice(notice: AutomationNotice) {
  for (const listener of noticeListeners) listener(notice);
}

/** 失败提醒：同一个任务 1 分钟内只提醒第一次（真实实现由后端负责）。 */
const lastFailureNotice = new Map<string, number>();

function noticeFailure(task: AutomationTask, run: AutomationRun) {
  if (task.settings.failure_notice === "off") return;
  const now = Date.now();
  if (now - (lastFailureNotice.get(task.id) ?? 0) < 60_000) return;
  lastFailureNotice.set(task.id, now);
  emitNotice({
    kind: "failed",
    server_id: task.server_id,
    task_id: task.id,
    task_name: task.name,
    run_id: run.id,
    run_started_at: run.started_at,
    error: run.error ?? "",
  });
}

/** 记一次没执行的触发。提醒只在第一次弹出，之后累计到卡片上，看过之后重新计。 */
function recordSkip(
  task: AutomationTask,
  reason: SkippedTrigger["reason"],
  trigger: SkippedTrigger["trigger"],
) {
  const skip: SkippedTrigger = {
    id: uid("skip"),
    task_id: task.id,
    task_name: task.name,
    task_deleted: false,
    at: new Date().toISOString(),
    reason,
    limit: skipLimit(task, reason),
    trigger,
  };
  skippedByServer.get(task.server_id)?.unshift(skip);
  task.skipped_unseen += 1;
  if (task.skipped_unseen === 1) {
    emitNotice({
      kind: "skipped",
      server_id: task.server_id,
      task_id: task.id,
      task_name: task.name,
      skip,
    });
  }
}

/**
 * 开发时在控制台模拟一次没执行的触发：`__automationDemo.skip("进服欢迎")`。
 * 聊天任务按次数保护拦截，进服任务按队列已满，其他任务按“正在执行，已跳过”。
 * 卡片上已经有未看过的次数时只累计、不再提醒。
 */
if (import.meta.env.DEV && typeof window !== "undefined") {
  Object.assign(window, {
    __automationDemo: {
      skip(name: string) {
        const task = [...tasksByServer.values()].flat().find((item) => item.name.includes(name));
        if (!task) return `没有找到任务：${name}`;
        if (task.trigger.kind === "event" && task.trigger.event === "player_chat") {
          recordSkip(task, "rate_limit", chatTrigger("Steve"));
        } else if (task.trigger.kind === "event" && task.trigger.event === "player_join") {
          recordSkip(task, "queue_full", joinTrigger("Steve"));
        } else {
          recordSkip(task, "running", { kind: "schedule", variables: {} });
        }
        return `已模拟：${task.name}`;
      },
    },
  });
}

/** 执行顺序：正在执行的排最前，排队的按进入队列的先后。 */
function executionOrder(run: AutomationRun): number {
  return run.status === "running" ? 0 : Date.parse(run.queued_at ?? run.started_at);
}

/** 停用时正在执行的那次照常执行完，排队的移出（它们还没开始，不留记录）。 */
function dropQueue(task: AutomationTask) {
  if (!task.running) return;
  runsByServer.set(
    task.server_id,
    (runsByServer.get(task.server_id) ?? []).filter(
      (run) => !(run.task_id === task.id && run.status === "queued"),
    ),
  );
  task.running = { ...task.running, queued: 0 };
}

function findTask(id: string): AutomationTask {
  for (const tasks of tasksByServer.values()) {
    const task = tasks.find((item) => item.id === id);
    if (task) return task;
  }
  throw new Error("task_not_found");
}

export const automationMock = {
  list(serverId: string): Promise<AutomationTask[]> {
    return delay(ensureServer(serverId));
  },

  get(id: string): Promise<AutomationTask | null> {
    try {
      return delay(findTask(id), 60);
    } catch {
      return delay(null, 60);
    }
  },

  create(draft: AutomationTaskDraft): Promise<AutomationTask> {
    const task: AutomationTask = {
      ...structuredClone(draft),
      id: uid("task"),
      next_run_at: nextRun(draft.trigger, draft.enabled),
      last_run: null,
      skipped_unseen: 0,
      run_count: 0,
      running: null,
    };
    ensureServer(draft.server_id).push(task);
    return delay(task);
  },

  update(id: string, draft: AutomationTaskDraft): Promise<AutomationTask> {
    const task = findTask(id);
    // 修改了执行次数上限，或者在编辑页重新启用，都重新计数
    const recount =
      task.settings.max_runs !== draft.settings.max_runs || (draft.enabled && !task.enabled);
    if (!draft.enabled) dropQueue(task);
    Object.assign(task, structuredClone(draft), {
      next_run_at: nextRun(draft.trigger, draft.enabled),
      run_count: recount ? 0 : task.run_count,
    });
    return delay(task);
  },

  delete(id: string): Promise<void> {
    for (const [serverId, tasks] of tasksByServer) {
      const index = tasks.findIndex((task) => task.id === id);
      if (index < 0) continue;
      // 正在执行时界面上不能删除，后端也应拒绝
      if (tasks[index].running) return Promise.reject(new Error("task is running"));
      tasks.splice(index, 1);
      for (const run of runsByServer.get(serverId) ?? []) {
        if (run.task_id === id) run.task_deleted = true;
      }
      for (const skip of skippedByServer.get(serverId) ?? []) {
        if (skip.task_id === id) skip.task_deleted = true;
      }
    }
    return delay(undefined);
  },

  setEnabled(id: string, enabled: boolean): Promise<AutomationTask> {
    const task = findTask(id);
    // 重新启用后重新计数
    if (enabled && !task.enabled) task.run_count = 0;
    if (!enabled) dropQueue(task);
    task.enabled = enabled;
    task.next_run_at = nextRun(task.trigger, enabled);
    return delay(task);
  },

  run(id: string): Promise<"started" | "queued"> {
    const task = findTask(id);
    const now = new Date();
    const runs = runsByServer.get(task.server_id);
    if (task.running) {
      task.running.queued += 1;
      runs?.push(
        makeRun(
          task,
          now,
          "queued",
          { kind: "manual", variables: {} },
          { queued_at: now.toISOString(), finished_at: null },
        ),
      );
      return delay("queued", 300);
    }
    // 上一次失败的任务这次也会失败，用来演示失败提醒
    if (task.last_run?.status === "failed") {
      const error = task.last_run.error ?? "";
      const run = makeRun(
        task,
        now,
        "failed",
        { kind: "manual", variables: {} },
        {
          error,
          // 步骤沿用上一次失败的记录
          steps: (runs ?? [])
            .findLast((item) => item.task_id === task.id && item.status === "failed")
            ?.steps.map((step) => ({ ...step, at: now.toISOString() })),
        },
      );
      runs?.push(run);
      task.last_run = { at: now.toISOString(), status: "failed", error };
      setTimeout(() => noticeFailure(task, run), 1_500);
      return delay("started", 600);
    }
    runs?.push(makeRun(task, now, "succeeded", { kind: "manual", variables: {} }));
    task.last_run = { at: now.toISOString(), status: "succeeded", error: null };
    return delay("started", 600);
  },

  /** 取消正在执行的这一次；队列里还有的话，下一次接着开始。 */
  cancel(id: string): Promise<void> {
    const task = findTask(id);
    const now = new Date().toISOString();
    const runs = (runsByServer.get(task.server_id) ?? []).filter((run) => run.task_id === id);
    const current = runs.find((run) => run.status === "running");
    if (current) Object.assign(current, { status: "cancelled", finished_at: now });
    const next = runs.find((run) => run.status === "queued");
    if (task.running && next) {
      // 模拟数据里每次执行的步骤都一样，沿用当前的步骤名
      const label = task.running.label;
      Object.assign(next, {
        status: "running",
        started_at: now,
        steps: [{ path: "1", label, status: "running", at: now, message: null }],
      });
      task.running = { ...task.running, step: 1, queued: Math.max(0, task.running.queued - 1) };
    } else {
      task.running = null;
    }
    return delay(undefined);
  },

  skippedTriggers(
    taskId: string,
    before: string | null,
    limit: number,
  ): Promise<SkippedTriggerPage> {
    const all = [...skippedByServer.values()]
      .flat()
      .filter((item) => item.task_id === taskId && (!before || item.at < before));
    return delay({ items: all.slice(0, limit), has_more: all.length > limit });
  },

  skippedBetween(serverId: string, from: Date, to: Date): Promise<SkippedTrigger[]> {
    ensureServer(serverId);
    const items = (skippedByServer.get(serverId) ?? []).filter((item) => {
      const at = Date.parse(item.at);
      return at >= from.getTime() && at < to.getTime();
    });
    return delay(items);
  },

  getRun(runId: string): Promise<AutomationRun | null> {
    const run = [...runsByServer.values()].flat().find((item) => item.id === runId);
    return delay(run ?? null);
  },

  onNotice(handler: (notice: AutomationNotice) => void): () => void {
    noticeListeners.add(handler);
    return () => noticeListeners.delete(handler);
  },

  markSkippedSeen(taskId: string): Promise<void> {
    findTask(taskId).skipped_unseen = 0;
    return delay(undefined, 60);
  },

  /** 正在执行的一次和排队中的几次，按执行顺序。 */
  activeRuns(taskId: string): Promise<AutomationRun[]> {
    const task = findTask(taskId);
    const runs = (runsByServer.get(task.server_id) ?? []).filter(
      (run) => run.task_id === taskId && (run.status === "running" || run.status === "queued"),
    );
    return delay(
      runs.toSorted((a, b) => executionOrder(a) - executionOrder(b)),
      120,
    );
  },

  /** 把排队中的几次移出队列；它们没有开始过，不留记录。 */
  dequeue(taskId: string, runIds: string[] | "all"): Promise<void> {
    const task = findTask(taskId);
    const runs = runsByServer.get(task.server_id) ?? [];
    const removed = new Set(
      runs
        .filter(
          (run) =>
            run.task_id === taskId &&
            run.status === "queued" &&
            (runIds === "all" || runIds.includes(run.id)),
        )
        .map((run) => run.id),
    );
    runsByServer.set(
      task.server_id,
      runs.filter((run) => !removed.has(run.id)),
    );
    if (task.running) {
      task.running = { ...task.running, queued: Math.max(0, task.running.queued - removed.size) };
    }
    return delay(undefined, 200);
  },

  runs(serverId: string, from: Date, to: Date): Promise<AutomationRun[]> {
    ensureServer(serverId);
    const runs = (runsByServer.get(serverId) ?? []).filter((run) => {
      const at = Date.parse(run.started_at);
      return at >= from.getTime() && at < to.getTime();
    });
    return delay(runs);
  },

  taskRuns(taskId: string, before: string | null, limit: number): Promise<AutomationRunPage> {
    const all = [...runsByServer.values()]
      .flat()
      .filter((run) => run.task_id === taskId && (!before || run.started_at < before))
      .toSorted((a, b) => b.started_at.localeCompare(a.started_at));
    return delay({ runs: all.slice(0, limit), has_more: all.length > limit });
  },
};
