import { invoke } from "@api/invoke";

/** 定时任务动作：重启服务器，或向控制台发送命令。 */
export type CronTaskAction = { kind: "restart" } | { kind: "command"; command: string };

/** 创建或更新任务时提交的字段（与后端 `CronTaskDraft` 一致，snake_case）。 */
export interface CronTaskDraft {
  name: string;
  server_id: string;
  /** 5 或 6 段 cron 表达式，按 UTC 计算。 */
  cron_expression: string;
  action: CronTaskAction;
  enabled: boolean;
}

/** 后端返回的任务快照；时间字段为 ISO 8601 UTC 字符串。 */
export interface CronTask extends CronTaskDraft {
  id: string;
  last_run_at: string | null;
  next_run_at: string | null;
  last_error: string | null;
}

/** 一次执行结果。 */
export interface CronTaskRun {
  task_id: string;
  server_id: string;
  action: CronTaskAction;
  succeeded: boolean;
  error: string | null;
}

/** 后端 `CronTaskServiceError` 的序列化值。 */
export type CronTaskErrorCode =
  | "task_not_found"
  | "invalid_input"
  | "storage_failed"
  | "execution_failed"
  | "operation_failed"
  | "unsupported";

const ERROR_CODES: readonly CronTaskErrorCode[] = [
  "task_not_found",
  "invalid_input",
  "storage_failed",
  "execution_failed",
  "operation_failed",
  "unsupported",
];

/** HTTP 宿主返回的错误码到服务错误码的映射（见 server/src/adapter/http/error.rs）。 */
const HTTP_ERROR_CODES: Record<string, CronTaskErrorCode> = {
  cron_task_not_found: "task_not_found",
  invalid_cron_task: "invalid_input",
  cron_task_storage_failed: "storage_failed",
  cron_task_execution_failed: "execution_failed",
  cron_task_operation_failed: "operation_failed",
};

/** 从 Tauri / HTTP 抛出的错误中识别服务错误码，无法识别时返回 null。 */
export function cronErrorCode(error: unknown): CronTaskErrorCode | null {
  const raw =
    typeof error === "string" ? error : error instanceof Error ? error.message : String(error);
  const value = raw.trim();
  if ((ERROR_CODES as readonly string[]).includes(value)) return value as CronTaskErrorCode;
  return HTTP_ERROR_CODES[value] ?? null;
}

/**
 * 服务器定时任务 API。
 *
 * 参数键名统一 snake_case，与 `#[tauri::command(rename_all = "snake_case")]` 对齐；
 * Web 模式经 `src/api/invoke.ts` 映射到 `/api/cron-tasks`。
 */
export const cronApi = {
  /** 列出所有受信任实例的任务。 */
  list(): Promise<CronTask[]> {
    return invoke<CronTask[]>("list_cron_tasks");
  },

  create(draft: CronTaskDraft): Promise<CronTask> {
    return invoke<CronTask>("create_cron_task", { draft });
  },

  /** 更新任务；`draft.server_id` 必须与任务当前归属一致。 */
  update(id: string, draft: CronTaskDraft): Promise<CronTask> {
    return invoke<CronTask>("update_cron_task", { id, draft });
  },

  delete(id: string): Promise<void> {
    return invoke<void>("delete_cron_task", { id });
  },

  setEnabled(id: string, enabled: boolean): Promise<CronTask> {
    return invoke<CronTask>("set_cron_task_enabled", { id, enabled });
  },

  /** 立即执行一次；执行失败时抛出 `execution_failed`，任务状态仍会写回。 */
  run(id: string): Promise<CronTaskRun> {
    return invoke<CronTaskRun>("run_cron_task", { id });
  },
};
