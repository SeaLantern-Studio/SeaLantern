import { defineStore } from "pinia";
import { ref, computed, watch } from "vue";
import {
  describeDownloadError,
  downloadApi,
  DownloadConflictError,
  type DownloadTaskInfo,
  type DownloadOptions,
} from "@api/downloader";
import { i18n } from "@language";

/**
 * 下载任务来源标识
 * - server: 下载服务端
 * - file: 自定义下载
 */
export type TaskOrigin = "server" | "file";

/** 完成态自动消失延时，用户没查看的情况 */
const AUTO_DISMISS_MS = 30_000;
/** 用户看过了再关面板，8s 后撅掉 */
const VIEWED_DISMISS_MS = 8_000;

/** 轮询间隔 */
const POLL_INTERVAL_MS = 800;

/** 任务列表里的一项：后端的任务信息，加上界面要用的几个字段 */
export interface TaskEntry extends DownloadTaskInfo {
  filename: string;
  savePath: string;
  /** 瞬时速度，字节/秒 */
  speed: number;
  /** 结束后用户打开面板看过 */
  seen: boolean;
  /** 任务球上不再显示它的结束结果 */
  dismissed: boolean;
}

/** 失败（不含取消） */
export function isFailedEntry(t: DownloadTaskInfo): boolean {
  return t.is_finished && t.status !== "Completed" && t.error_code !== "cancelled";
}

/** 等待中：还没收到服务器的第一条响应 */
export function isWaitingEntry(t: DownloadTaskInfo): boolean {
  return !t.is_finished && t.status === "Pending";
}

/**
 * 全局下载任务 store
 * 把原来 downloader.ts 里 useDownload() 的局部 taskInfo 提升成全局状态，
 * 这样任意页面都能读下载进度，顶部任务球就靠这个
 */
export const useDownloadStore = defineStore("download", () => {
  // 当前任务，单任务模型，预留多任务扩展，null 表示没活儿
  const currentTask = ref<DownloadTaskInfo | null>(null);
  const taskOriginTab = ref<TaskOrigin | null>(null);
  // 展示用元信息，详情面板要用的
  const filename = ref("");
  const savePath = ref("");
  // 用户看没看过完成结果，控制任务球自动消失
  const viewed = ref(false);
  // 详情面板开没开
  const panelOpen = ref(false);
  // 看过之后关面板的宽限期，8s 内还显示，然后撅掉
  const viewedGracePeriod = ref(false);
  // 瞬时速度，字节/秒
  const speed = ref(0);
  // 全部任务，从新到旧；任务球和面板用它
  const tasks = ref<TaskEntry[]>([]);
  // 任务球结束结果的消失计时
  let resultTimer: number | null = null;

  let pollTimer: number | null = null;
  let dismissTimer: number | null = null;
  // 看过之后关面板的延时消失计时器
  let viewedDismissTimer: number | null = null;
  // 会话计数，防止旧轮询往新任务里写状态
  let activeSession = 0;
  // 上次轮询的已下载量和时间戳，算瞬时速度用
  let lastDownloaded = 0;
  let lastTimestamp = 0;

  // ========== Getters ==========
  /** 正在下载中，有任务 ID 且没完成 */
  const isDownloading = computed(
    () => !!currentTask.value && currentTask.value.id !== "" && !currentTask.value.is_finished,
  );

  /** 任务结束了没，完成或出错都算 */
  const isFinished = computed(() => !!currentTask.value?.is_finished);

  /** 面向用户的错误文案，没错误返回 null */
  const taskError = computed(() =>
    currentTask.value ? describeDownloadError(currentTask.value) : null,
  );

  /** 出错终止，isFinished 且有错误 */
  const isError = computed(() => isFinished.value && !!taskError.value);

  /** 正常完成，isFinished 且没错误 */
  const isCompleted = computed(() => isFinished.value && !taskError.value);

  /** 下载进度百分比 0-100 */
  const progress = computed(() => currentTask.value?.progress ?? 0);

  /** 状态文本，下载中/已完成/失败，给按钮等场景用 */
  const statusLabel = computed(() => {
    if (taskError.value) return i18n.t("download-file.failed");
    if (isCompleted.value) return i18n.t("downloadServerView.status.finished");
    return i18n.t("download-file.downloading");
  });

  /**
   * 任务球显不显示：
   * - 没任务 → 撅掉
   * - 完成/出错且看过了、面板关了、不在宽限期 → 撅掉
   * 其他情况都显示
   */
  const shouldShowPill = computed(() => {
    if (!currentTask.value || currentTask.value.id === "") return false;
    if (isFinished.value && viewed.value && !panelOpen.value && !viewedGracePeriod.value)
      return false;
    return true;
  });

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

  // ========== 内部工具 ==========
  /** 撅掉进度轮询 */
  function stopPolling() {
    if (pollTimer !== null) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  }

  /** 清掉所有消失计时器，自动消失和看过后延时消失一起撅了，顺便退出宽限期 */
  function clearDismissTimer() {
    if (dismissTimer !== null) {
      clearTimeout(dismissTimer);
      dismissTimer = null;
    }
    if (viewedDismissTimer !== null) {
      clearTimeout(viewedDismissTimer);
      viewedDismissTimer = null;
    }
    viewedGracePeriod.value = false;
  }

  /** 启动看过后的延时消失计时 */
  function startViewedDismissTimer() {
    if (viewedDismissTimer !== null) {
      clearTimeout(viewedDismissTimer);
    }
    viewedGracePeriod.value = true;
    viewedDismissTimer = window.setTimeout(() => {
      clearTask();
    }, VIEWED_DISMISS_MS);
  }

  /** 启动完成态自动消失计时 */
  function startAutoDismissTimer() {
    clearDismissTimer();
    dismissTimer = window.setTimeout(() => {
      markViewed();
    }, AUTO_DISMISS_MS);
  }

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

  /** 把新建的任务放进列表（和 currentTask 是同一个对象，轮询的更新两边都看得到） */
  function addEntry(task: DownloadTaskInfo, meta: { filename: string; savePath: string }) {
    const entry = Object.assign(task, {
      filename: meta.filename,
      savePath: meta.savePath,
      speed: 0,
      seen: false,
      dismissed: false,
    }) as TaskEntry;
    tasks.value.unshift(entry);
  }

  /** 清空任务，留给 resetTask/cancelTask 调 */
  function clearTask() {
    currentTask.value = null;
    taskOriginTab.value = null;
    filename.value = "";
    savePath.value = "";
    viewed.value = false;
    panelOpen.value = false;
    viewedGracePeriod.value = false;
    speed.value = 0;
    lastDownloaded = 0;
    lastTimestamp = 0;
  }

  // ========== Actions ==========
  /**
   * 启动下载任务，替代原来 useDownload().start
   * @param opts 下载参数
   * @param meta 展示元信息，文件名、保存路径、来源
   * @throws DownloadConflictError 目标路径冲突时不建任务，抛给调用方处理
   */
  async function startTask(
    opts: DownloadOptions,
    meta: { filename: string; savePath: string; origin: TaskOrigin },
  ): Promise<void> {
    stopPolling();
    clearDismissTimer();
    activeSession += 1;
    const session = activeSession;

    // 重置为新任务状态
    currentTask.value = {
      id: "",
      total_size: 0,
      downloaded: 0,
      progress: 0,
      status: "Pending",
      is_finished: false,
      error_code: null,
      http_status: null,
      segments: [],
    };
    taskOriginTab.value = meta.origin;
    filename.value = meta.filename;
    savePath.value = meta.savePath;
    viewed.value = false;
    panelOpen.value = false;
    viewedGracePeriod.value = false;
    speed.value = 0;
    lastDownloaded = 0;
    lastTimestamp = 0;

    try {
      const created = await downloadApi.downloadFile(opts);
      if (session !== activeSession) return;
      if (!currentTask.value) return;
      const id = created.id;
      Object.assign(currentTask.value, created);
      // 冲突参数为 rename 时，后端可能换了文件名。
      if (created.save_path) {
        savePath.value = created.save_path;
        filename.value = created.save_path.split(/[\\/]/).pop() || filename.value;
      }
      addEntry(currentTask.value, { filename: filename.value, savePath: savePath.value });
      // 创建时就结束的任务（如磁盘上已有一致的文件）不再轮询。
      if (created.is_finished) {
        if (created.status === "Completed") currentTask.value.progress = 100;
        startAutoDismissTimer();
        return;
      }

      let pollingInFlight = false;
      pollTimer = window.setInterval(async () => {
        if (session !== activeSession) {
          stopPolling();
          return;
        }
        const task = currentTask.value;
        if (!task || pollingInFlight || task.id !== id || task.is_finished) {
          if (!task || task.id !== id || task.is_finished) stopPolling();
          return;
        }

        pollingInFlight = true;
        try {
          const data = await downloadApi.pollTask(id);
          if (session !== activeSession || !currentTask.value || currentTask.value.id !== id)
            return;

          // 算瞬时速度
          const now = Date.now();
          if (lastTimestamp > 0 && now > lastTimestamp) {
            const deltaBytes = data.downloaded - lastDownloaded;
            const deltaSec = (now - lastTimestamp) / 1000;
            if (deltaSec > 0) speed.value = Math.max(0, deltaBytes / deltaSec);
          }
          lastDownloaded = data.downloaded;
          lastTimestamp = now;

          Object.assign(currentTask.value, data);
          (currentTask.value as Partial<TaskEntry>).speed = data.is_finished ? 0 : speed.value;
          if (data.is_finished) {
            // 只有成功才补满进度；失败或取消保留实际进度。
            if (data.status === "Completed") currentTask.value.progress = 100;
            speed.value = 0;
            stopPolling();
            startAutoDismissTimer();
          }
        } catch (err) {
          if (
            session === activeSession &&
            currentTask.value &&
            currentTask.value.id === id &&
            !currentTask.value.is_finished
          ) {
            currentTask.value.status = { Error: i18n.t("downloader.connection_lost") };
            currentTask.value.error_code = null;
            currentTask.value.is_finished = true;
            speed.value = 0;
            startAutoDismissTimer();
          }
          stopPolling();
        } finally {
          pollingInFlight = false;
        }
      }, POLL_INTERVAL_MS);
    } catch (err: any) {
      if (err instanceof DownloadConflictError) {
        // 没有建任务：撤掉占位，交给调用方决定怎么处理冲突。
        if (session === activeSession) clearTask();
        throw err;
      }
      if (currentTask.value) {
        currentTask.value.status = { Error: err.toString() };
        currentTask.value.error_code = null;
        currentTask.value.is_finished = true;
        startAutoDismissTimer();
      }
    }
  }

  /** 撅掉下载任务；来不及取消（已经完成或失败）时按结束的任务显示 */
  async function cancelTask(): Promise<void> {
    const id = currentTask.value?.id;
    let result: DownloadTaskInfo | null = null;
    if (id) {
      try {
        result = await downloadApi.cancelDownloadTask(id);
      } catch (e) {
        console.error("Failed to cancel download task:", e);
      }
    }
    const task = currentTask.value;
    const entry = tasks.value.find((t) => t.id === id);
    if (entry) {
      if (result) Object.assign(entry, result, { speed: 0 });
      else tasks.value = tasks.value.filter((t) => t.id !== id);
    }
    if (result && result.error_code !== "cancelled" && task && task.id === id) {
      stopPolling();
      Object.assign(task, result);
      speed.value = 0;
      startAutoDismissTimer();
      return;
    }
    resetTask();
  }

  /** 取消列表里的某个任务 */
  async function cancelEntry(id: string): Promise<void> {
    if (currentTask.value?.id === id) {
      await cancelTask();
      return;
    }
    const entry = tasks.value.find((t) => t.id === id);
    try {
      const result = await downloadApi.cancelDownloadTask(id);
      if (entry) Object.assign(entry, result, { speed: 0 });
    } catch (e) {
      console.error("Failed to cancel download task:", e);
      tasks.value = tasks.value.filter((t) => t.id !== id);
    }
  }

  /** 从列表里清除一个已结束的任务 */
  function clearEntry(id: string): void {
    tasks.value = tasks.value.filter((t) => t.id !== id || !t.is_finished);
  }

  /** 清除全部已结束的任务 */
  function clearFinished(): void {
    tasks.value = tasks.value.filter((t) => !t.is_finished);
  }

  /** 重置任务状态，全部清零 */
  function resetTask(): void {
    stopPolling();
    clearDismissTimer();
    clearTask();
  }

  /**
   * 标记用户看过完成结果了
   * - 取消自动消失计时
   * - 不清空 currentTask，留着完成态给下载页按钮态判断，只靠 shouldShowPill 把任务球藏起来
   */
  function markViewed(): void {
    viewed.value = true;
    clearDismissTimer();
  }

  /**
   * 开/关详情面板
   * - 开面板：取消看过后的延时消失计时，用户又来看了
   * - 关面板：完成了且看过了，启动短延时 8s 后真正撅掉
   */
  function setPanelOpen(open: boolean): void {
    panelOpen.value = open;
    if (open) {
      // 打开面板就算看过了所有已结束的任务
      for (const t of tasks.value) if (t.is_finished) t.seen = true;
      clearResultTimer();
    } else {
      // 面板开着时结束的任务也在面板里看到了
      for (const t of tasks.value) if (t.is_finished) t.seen = true;
      if (resultTask.value) startResultTimer(VIEWED_DISMISS_MS);
    }
    if (open) {
      // 重新开面板，取消看过后的消失计时和宽限期
      if (viewedDismissTimer !== null) {
        clearTimeout(viewedDismissTimer);
        viewedDismissTimer = null;
      }
      viewedGracePeriod.value = false;
    } else {
      // 关面板时完成了且看过了，启动短延时消失
      if (isFinished.value && viewed.value) {
        startViewedDismissTimer();
      }
    }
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

  return {
    // 状态
    tasks,
    activeTasks,
    focusTask,
    resultTask,
    hasUnseenFailure,
    cancelEntry,
    clearEntry,
    clearFinished,
    currentTask,
    taskOriginTab,
    filename,
    savePath,
    viewed,
    panelOpen,
    speed,
    // 计算属性
    isDownloading,
    isFinished,
    isCompleted,
    isError,
    taskError,
    progress,
    statusLabel,
    shouldShowPill,
    // 操作
    startTask,
    cancelTask,
    resetTask,
    markViewed,
    setPanelOpen,
  };
});
