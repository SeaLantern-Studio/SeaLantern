import { reactive, onUnmounted, computed } from "vue";
import { invoke } from "./invoke";
import { i18n } from "@language";

export type TaskStatus = "Pending" | "Downloading" | "Completed" | { Error: string };

/** 后端给出的下载失败类别，见契约 `DownloadFailureCode`。 */
export type DownloadFailureCode =
  | "rate_limited"
  | "not_found"
  | "access_denied"
  | "server_error"
  | "range_unsupported"
  | "file_changed"
  | "network"
  | "file_write"
  | "cancelled"
  | "other";

/** 一段已下载的部分 `[start, end)`；`start` 是这一段的起点，创建后不变。 */
export interface DownloadSegment {
  start: number;
  end: number;
  /** 这一段已经写完。 */
  done: boolean;
  /** 正有连接在写入这一段。 */
  active: boolean;
}

export interface DownloadTaskInfo {
  id: string;
  total_size: number;
  downloaded: number;
  progress: number;
  /** 失败时 `Error` 中是英文诊断文本，展示给用户请用 `describeDownloadError`。 */
  status: TaskStatus;
  is_finished: boolean;
  /** 失败类别；前端自己产生的错误（如连接丢失）没有类别。 */
  error_code?: DownloadFailureCode | null;
  /** 与失败相关的 HTTP 状态码。 */
  http_status?: number | null;
  /** 每一段已下载的部分，按起点排序；文件大小未知时为空。 */
  segments?: DownloadSegment[];
}

const KNOWN_FAILURE_CODES: ReadonlySet<string> = new Set<DownloadFailureCode>([
  "rate_limited",
  "not_found",
  "access_denied",
  "server_error",
  "range_unsupported",
  "file_changed",
  "network",
  "file_write",
  "cancelled",
  "other",
]);

/**
 * 生成面向用户的下载错误文案；没有出错时返回 null。
 *
 * 后端只提供失败类别和英文诊断文本，这里按类别取本地化文案。
 * 没有类别的错误由前端自己产生，文本本身就是给用户看的，原样返回。
 */
export function describeDownloadError(
  task: Pick<DownloadTaskInfo, "status" | "error_code" | "http_status">,
): string | null {
  const status = task.status;
  if (typeof status !== "object" || !("Error" in status)) return null;
  const code = task.error_code;
  if (!code) return status.Error;
  const key = KNOWN_FAILURE_CODES.has(code) ? code : "other";
  return i18n.t(`downloader.error.${key}`, {
    status: task.http_status ?? "",
    detail: status.Error,
  });
}

export interface DownloadOptions {
  url: string;
  save_path: string;
  /** 同时使用的连接数上限；省略时由后端决定。 */
  thread_count?: number;
}

export interface DownloadLink {
  version: string; // 版本号
  fileName: string; // 文件名
  url: string; // 下载URL
}

// 类型下载链接集合
export interface TypeDownloadLinks {
  server_type: string; // 服务器类型名称
  versions: string[]; // 可用版本列表
  links: DownloadLink[]; // 下载链接列表
}

// 基础下载链接数据
export interface BaseDownloadLinks {
  server_types: string[]; // 所有服务器类型
  links: TypeDownloadLinks[]; // 各类型的详细链接
}

export const downloadApi = {
  /**
   * 基础 API：创建下载任务
   */
  async downloadFile(options: DownloadOptions): Promise<DownloadTaskInfo> {
    // 后端 download_create 接收 request 结构体参数（snake_case 字段）；
    // 未指定线程数时不传，由后端使用默认值；传了就原样交给后端校验。
    // 返回创建后的第一份进度：启动阶段就失败的任务此时已结束并被后端移除，
    // 之后再查询会找不到，调用方要先看这份结果。
    return invoke<DownloadTaskInfo>("download_create", {
      request: {
        url: options.url,
        save_path: options.save_path,
        ...(options.thread_count !== undefined ? { thread_count: options.thread_count } : {}),
      },
    });
  },

  /**
   * 基础 API：单次查询
   */
  async pollTask(id: string): Promise<DownloadTaskInfo> {
    return invoke<DownloadTaskInfo>("download_query", { id });
  },

  /**
   * 删除/取消下载任务
   */
  async cancelDownloadTask(id: string): Promise<void> {
    return invoke<void>("download_cancel", { id });
  },

  /**
   * 启动并自动轮询
   */
  useDownload() {
    const taskInfo = reactive<DownloadTaskInfo>({
      id: "",
      total_size: 0,
      downloaded: 0,
      progress: 0,
      status: "Pending",
      is_finished: false,
      error_code: null,
      http_status: null,
      segments: [],
    });

    const errorMessage = computed(() => describeDownloadError(taskInfo));

    const isSuccess = computed(() => taskInfo.status === "Completed");

    let timer: number | null = null;
    let activeSession = 0;

    const start = async (options: DownloadOptions) => {
      stop();

      const session = ++activeSession;
      taskInfo.is_finished = false;
      taskInfo.progress = 0;
      taskInfo.status = "Pending";
      taskInfo.error_code = null;
      taskInfo.http_status = null;
      taskInfo.segments = [];

      try {
        const created = await this.downloadFile(options);
        if (session !== activeSession) return;

        const id = created.id;
        Object.assign(taskInfo, created);
        if (created.is_finished) {
          if (created.status === "Completed") taskInfo.progress = 100;
          return;
        }
        let pollingInFlight = false;

        const intervalId = window.setInterval(async () => {
          if (session !== activeSession) {
            clearInterval(intervalId);
            if (timer === intervalId) timer = null;
            return;
          }

          if (pollingInFlight || taskInfo.id !== id || taskInfo.is_finished) {
            if (taskInfo.id !== id || taskInfo.is_finished) {
              clearInterval(intervalId);
              if (timer === intervalId) timer = null;
            }
            return;
          }

          pollingInFlight = true;
          try {
            const data = await this.pollTask(id);
            if (session !== activeSession || taskInfo.id !== id) {
              return;
            }

            Object.assign(taskInfo, data);
            if (data.is_finished) {
              // 只有成功才补满进度；失败或取消保留实际进度。
              if (data.status === "Completed") taskInfo.progress = 100;
              clearInterval(intervalId);
              if (timer === intervalId) timer = null;
            }
          } catch (err) {
            if (session === activeSession && taskInfo.id === id && !taskInfo.is_finished) {
              taskInfo.status = { Error: i18n.t("downloader.connection_lost") };
              taskInfo.error_code = null;
            }
            clearInterval(intervalId);
            if (timer === intervalId) timer = null;
          } finally {
            pollingInFlight = false;
          }
        }, 800);
        timer = intervalId;
      } catch (err: any) {
        taskInfo.status = { Error: err.toString() };
        taskInfo.error_code = null;
        taskInfo.is_finished = true;
      }
    };

    const stop = () => {
      activeSession += 1;
      if (timer) {
        clearInterval(timer);
        timer = null;
      }
    };

    const reset = () => {
      stop();
      taskInfo.id = "";
      taskInfo.total_size = 0;
      taskInfo.downloaded = 0;
      taskInfo.progress = 0;
      taskInfo.status = "Pending";
      taskInfo.is_finished = false;
      taskInfo.error_code = null;
      taskInfo.http_status = null;
      taskInfo.segments = [];
    };

    onUnmounted(stop);

    return { taskInfo, start, stop, reset, errorMessage, isSuccess };
  },
};

export const downloadServerApi = {
  async getServerTypes(): Promise<string[]> {
    return invoke<string[]>("catalog_server_types");
  },

  async getVersionsByType(serverType: string): Promise<string[]> {
    return invoke<string[]>("catalog_versions", { server_type: serverType });
  },

  async getDownloadInfo(serverType: string, version: string): Promise<DownloadLink> {
    return invoke<DownloadLink>("catalog_details", {
      server_type: serverType,
      server_version: version,
    });
  },
};
