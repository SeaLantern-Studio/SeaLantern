import { defineStore } from "pinia";
import { ref, computed, watch } from "vue";
import {
  describeDownloadError,
  downloadApi,
  isTaskNotFound,
  type DownloadTaskInfo,
  type DownloadOptions,
} from "@api/downloader";

/** 结束结果没看过，30 秒后收起 */
const AUTO_DISMISS_MS = 30_000;
/** 看过（打开过面板）后关面板，8 秒后收起 */
const VIEWED_DISMISS_MS = 8_000;

/** 轮询间隔 */
const POLL_INTERVAL_MS = 800;

/** 任务列表里的一项：后端的任务信息，加上界面要用的几个字段 */
export interface TaskEntry extends DownloadTaskInfo {
  /** 保存路径的最后一段 */
  filename: string;
  /** 瞬时速度，字节/秒 */
  speed: number;
  /** 结束后用户打开面板看过 */
  seen: boolean;
  /** 任务球上不再显示它的结束结果 */
  dismissed: boolean;
}

/** 等一个任务结束的结果 */
export type TaskWaitResult =
  | { kind: "completed"; task: TaskEntry }
  | { kind: "failed"; task: TaskEntry; message: string }
  | { kind: "cancelled"; task: TaskEntry }
  /** 任务从列表里没了（被清除，或后端重启） */
  | { kind: "gone" };

/** 任务的状态：等待中（还没收到服务器的第一条响应）、下载中、已完成、失败、已取消 */
export type TaskState = "waiting" | "downloading" | "completed" | "failed" | "cancelled";

export function taskStateOf(t: DownloadTaskInfo): TaskState {
  if (!t.is_finished) return t.status === "Pending" ? "waiting" : "downloading";
  if (t.status === "Completed") return "completed";
  return t.error_code === "cancelled" ? "cancelled" : "failed";
}

/** 失败（不含取消） */
export function isFailedEntry(t: DownloadTaskInfo): boolean {
  return taskStateOf(t) === "failed";
}

/** 等待中：还没收到服务器的第一条响应 */
export function isWaitingEntry(t: DownloadTaskInfo): boolean {
  return taskStateOf(t) === "waiting";
}

function fileNameOf(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}

/** 一个已结束的任务，按结果分类 */
function resultOf(entry: TaskEntry): TaskWaitResult {
  const state = taskStateOf(entry);
  if (state === "completed") return { kind: "completed", task: entry };
  if (state === "cancelled") return { kind: "cancelled", task: entry };
  return { kind: "failed", task: entry, message: describeDownloadError(entry) ?? "" };
}

/**
 * 全局下载任务 store：任务列表来自后端，任务球、面板、下载页、创建服务器页都读它
 */
export const useDownloadStore = defineStore("download", () => {
  /** 全部任务，从新到旧，来自后端列表 */
  const tasks = ref<TaskEntry[]>([]);
  /** 任务球面板开没开 */
  const panelOpen = ref(false);

  // 任务球结束结果的收起计时
  let resultTimer: number | null = null;
  let pollTimer: number | null = null;
  // 一次查询还没回来时不并发发下一次，回来后再补查一次
  let refreshing: Promise<void> | null = null;
  let refreshAgain = false;
  // 这次查询发出之后才创建的任务：这次的结果里还没有，不能当成“没了”
  let createdDuringRefresh = new Set<string>();
  // 每个任务上一次查询的已下载量和时间，算速度用
  const lastSample = new Map<string, { downloaded: number; time: number }>();
  // 正在等某个任务结束的调用方：任务编号 → 收到结果时调用
  const waiters = new Map<string, Set<(result: TaskWaitResult) => void>>();
  // 要求一直轮询的调用方个数，见 holdPolling
  let pollHolds = 0;

  // ========== Getters ==========
  /** 进行中（含等待中）的任务，从新到旧 */
  const activeTasks = computed(() => tasks.value.filter((t) => !t.is_finished));

  /** 任务球显示的进行中任务：最新的在下载的那个；只有等待中的就取最新的等待中任务 */
  const focusTask = computed<TaskEntry | null>(
    () => activeTasks.value.find((t) => !isWaitingEntry(t)) ?? activeTasks.value[0] ?? null,
  );

  /** 没有进行中的任务时，任务球显示的结束结果：最近结束、还没收起的那个（完成、失败或取消） */
  const resultTask = computed<TaskEntry | null>(() => {
    if (focusTask.value) return null;
    const last = tasks.value.find((t) => t.is_finished);
    return last && !last.dismissed ? last : null;
  });

  /** 有失败的任务用户还没看过（任务球上的红点） */
  const hasUnseenFailure = computed(() => tasks.value.some((t) => isFailedEntry(t) && !t.seen));

  /** 某个发起方最新的任务 */
  function latestOf(origin: string): TaskEntry | null {
    return tasks.value.find((t) => t.origin === origin) ?? null;
  }

  // ========== 列表和轮询 ==========
  /** 按上一次记下的已下载量算出速度（字节/秒），并记下这一次的 */
  function sampleSpeed(info: DownloadTaskInfo): number {
    const now = Date.now();
    const last = lastSample.get(info.id);
    let speed = 0;
    if (!info.is_finished && last && now > last.time) {
      speed = Math.max(0, (info.downloaded - last.downloaded) / ((now - last.time) / 1000));
    }
    lastSample.set(info.id, { downloaded: info.downloaded, time: now });
    return speed;
  }

  /** 把后端的一份任务信息合进已有的列表项（就地修改）；没有这一项时新建 */
  function mergeEntry(info: DownloadTaskInfo, existing: TaskEntry | undefined, seen: boolean) {
    const filename = fileNameOf(info.save_path);
    const speed = sampleSpeed(info);
    if (existing) {
      return Object.assign(existing, info, { filename, speed });
    }
    const entry: TaskEntry = {
      ...info,
      filename,
      speed,
      seen,
      dismissed: seen,
    };
    return entry;
  }

  /** 用后端的列表替换前端的列表，保留界面标记 */
  function applyList(list: DownloadTaskInfo[], initial: boolean) {
    const byId = new Map(tasks.value.map((t) => [t.id, t]));
    const ids = new Set(list.map((t) => t.id));
    const newer = tasks.value.filter((t) => createdDuringRefresh.has(t.id) && !ids.has(t.id));
    // 软件启动（含前端重新加载）时已经结束的任务算看过：不弹结果、不亮红点
    tasks.value = [
      ...newer,
      ...list.map((info) => mergeEntry(info, byId.get(info.id), initial && info.is_finished)),
    ];
    for (const t of newer) ids.add(t.id);
    for (const id of lastSample.keys()) if (!ids.has(id)) lastSample.delete(id);
    settleWaiters();
  }

  /** 查一次列表；期间又有人要查，就接着再查一次 */
  async function queryList(initial: boolean): Promise<void> {
    refreshAgain = false;
    createdDuringRefresh = new Set();
    try {
      applyList(await downloadApi.listTasks(), initial);
    } catch (e) {
      console.error("Failed to list download tasks:", e);
    }
    if (refreshAgain) await queryList(false);
  }

  /** 查一次后端的任务列表 */
  async function refresh(initial = false): Promise<void> {
    if (refreshing) {
      refreshAgain = true;
      return refreshing;
    }
    refreshing = (async () => {
      await queryList(initial);
      createdDuringRefresh = new Set();
      refreshing = null;
      updatePolling();
    })();
    return refreshing;
  }

  /** 有进行中的任务、有人在等或有人要求一直轮询时轮询，否则停 */
  function updatePolling() {
    const needed = activeTasks.value.length > 0 || waiters.size > 0 || pollHolds > 0;
    if (needed && pollTimer === null) {
      pollTimer = window.setInterval(() => void refresh(), POLL_INTERVAL_MS);
    } else if (!needed && pollTimer !== null) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  }

  /** 把结果交给在等的调用方：任务结束了，或者从列表里没了 */
  function settleWaiters() {
    for (const [id, callbacks] of waiters) {
      const entry = tasks.value.find((t) => t.id === id);
      if (entry && !entry.is_finished) continue;
      const result: TaskWaitResult = entry ? resultOf(entry) : { kind: "gone" };
      waiters.delete(id);
      for (const callback of callbacks) callback(result);
    }
  }

  // ========== 收起计时 ==========
  function clearResultTimer() {
    if (resultTimer !== null) {
      clearTimeout(resultTimer);
      resultTimer = null;
    }
  }

  /** 过一段时间收起任务球上的结束结果 */
  function startResultTimer(ms: number) {
    clearResultTimer();
    const target = resultTask.value;
    if (!target) return;
    resultTimer = window.setTimeout(() => {
      resultTimer = null;
      target.dismissed = true;
    }, ms);
  }

  // ========== Actions ==========
  /**
   * 创建下载任务，返回列表里的这一项
   * @throws DownloadConflictError 目标路径冲突时不建任务，抛给调用方处理
   * @throws 创建请求本身失败（参数无效、连不上后端）时抛出，由调用方提示
   */
  async function startTask(opts: DownloadOptions): Promise<TaskEntry> {
    const created = await downloadApi.downloadFile(opts);
    const entry = mergeEntry(created, undefined, false);
    if (refreshing) createdDuringRefresh.add(created.id);
    tasks.value = [entry, ...tasks.value.filter((t) => t.id !== created.id)];
    void refresh();
    return tasks.value.find((t) => t.id === created.id) ?? entry;
  }

  /**
   * 等一个任务结束（完成、失败、取消，或从列表里没了）
   * @param signal 调用方不等了（比如离开页面）就中止，promise 以 AbortError 拒绝
   */
  function waitForTask(id: string, signal?: AbortSignal): Promise<TaskWaitResult> {
    return new Promise((resolve, reject) => {
      if (signal?.aborted) {
        reject(new DOMException("Aborted", "AbortError"));
        return;
      }
      const callback = (result: TaskWaitResult) => {
        signal?.removeEventListener("abort", onAbort);
        resolve(result);
      };
      const onAbort = () => {
        const callbacks = waiters.get(id);
        callbacks?.delete(callback);
        if (callbacks?.size === 0) waiters.delete(id);
        updatePolling();
        reject(new DOMException("Aborted", "AbortError"));
      };
      signal?.addEventListener("abort", onAbort, { once: true });
      const callbacks = waiters.get(id) ?? new Set();
      callbacks.add(callback);
      waiters.set(id, callbacks);
      // 已经结束的任务马上给结果；列表里还没有的，查一次再定
      const entry = tasks.value.find((t) => t.id === id);
      if (entry?.is_finished) settleWaiters();
      else void refresh();
      updatePolling();
    });
  }

  /**
   * 一直轮询，直到调用返回的释放函数：给后端自己建任务的流程用（如软件更新换源时
   * 会短暂没有进行中的任务），期间列表照常更新
   */
  function holdPolling(): () => void {
    pollHolds += 1;
    updatePolling();
    void refresh();
    let released = false;
    return () => {
      if (released) return;
      released = true;
      pollHolds -= 1;
      // 任务可能在两次轮询之间就结束了，最后再查一次
      void refresh();
    };
  }

  /** 取消一个任务；来不及取消（已经完成或失败）时按返回的结果显示 */
  async function cancelEntry(id: string): Promise<void> {
    try {
      const result = await downloadApi.cancelDownloadTask(id);
      const entry = tasks.value.find((t) => t.id === id);
      if (entry) mergeEntry(result, entry, false);
      settleWaiters();
    } catch (e) {
      // 任务已经不在（比如被别处清除了）：重新查一次列表，不提示
      if (!isTaskNotFound(e)) console.error("Failed to cancel download task:", e);
      await refresh();
    }
  }

  /**
   * 从列表里清除一个已结束的任务；任务已经不在时当清除成功
   * @throws 其他错误抛给调用方提示
   */
  async function clearEntry(id: string): Promise<void> {
    try {
      await downloadApi.clearTask(id);
    } catch (e) {
      if (!isTaskNotFound(e)) throw e;
    }
    tasks.value = tasks.value.filter((t) => t.id !== id);
    lastSample.delete(id);
    settleWaiters();
  }

  /**
   * 清除全部已结束的任务：每个各调一次清除
   * @throws 有清除失败的，其余照常清除，抛出第一个错误
   */
  async function clearFinished(): Promise<void> {
    const finished = tasks.value.filter((t) => t.is_finished);
    const results = await Promise.allSettled(finished.map((t) => clearEntry(t.id)));
    const failure = results.find((r): r is PromiseRejectedResult => r.status === "rejected");
    if (failure) throw failure.reason;
  }

  /**
   * 开/关任务球面板
   * - 开面板：已结束的任务都算看过，停掉收起计时
   * - 关面板：面板开着时结束的也算看过；有结束结果时 8 秒后收起
   */
  function setPanelOpen(open: boolean): void {
    panelOpen.value = open;
    for (const t of tasks.value) if (t.is_finished) t.seen = true;
    if (open) clearResultTimer();
    else if (resultTask.value) startResultTimer(VIEWED_DISMISS_MS);
  }

  // 最后一个进行中的任务结束时，开始结束结果的自动收起计时
  watch(
    () => activeTasks.value.length,
    (n, old) => {
      if (n === 0 && old > 0 && resultTask.value && !panelOpen.value) {
        startResultTimer(AUTO_DISMISS_MS);
      }
    },
  );

  // 软件启动（含前端重新加载）时查一次，恢复显示后台的任务
  void refresh(true);

  return {
    tasks,
    panelOpen,
    activeTasks,
    focusTask,
    resultTask,
    hasUnseenFailure,
    latestOf,
    refresh,
    startTask,
    waitForTask,
    holdPolling,
    cancelEntry,
    clearEntry,
    clearFinished,
    setPanelOpen,
  };
});
