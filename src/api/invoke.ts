/**
 * 统一后端调用入口
 *
 * 按运行环境分发到 Tauri 命令或 Axum HTTP 路由。
 * 方法名直接用 Tauri 命令名（snake_case），Tauri 模式零映射透传。
 * Axum 模式通过 axumRouteMap 映射到 REST 路由，缺失的路由抛 NotImplementedError。
 */

import { isBrowserEnv, HTTP_API_BASE, NotImplementedError, type InvokeOptions } from "@api/tauri";

/** 静默模式专用选项，强制要求 defaultValue，类型上保证返回 T */
export interface SilentWithOptions<T> {
  silent: true;
  context?: string;
  defaultValue: T;
}

/** Axum 路由描述，把 Tauri 命令名映射到具体的 HTTP 请求 */
interface AxumRoute {
  method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  /** 从 args 构造路径，不含 /api 前缀 */
  path: (args: Record<string, unknown>) => string;
  /** 按接口契约从 args 提取请求体 */
  body?: (args: Record<string, unknown>) => unknown;
  /** 响应类型：缺省按 JSON 解析，`blob` 用于图片等二进制资源 */
  responseType?: "blob";
}

/** 把 args 里的几个字段拼成查询串，空值不带。 */
function query(args: Record<string, unknown>, keys: string[]): string {
  const params = new URLSearchParams();
  for (const key of keys) {
    const value = args[key];
    if (value !== null && value !== undefined) params.set(key, String(value));
  }
  return params.toString();
}

/** 一个自动任务的路径：任务 ID 只在一台服务器里唯一，所以带上服务器。 */
function automationTaskPath(args: Record<string, unknown>): string {
  const server = encodeURIComponent(String(args.server_id));
  return `/instances/${server}/automation-tasks/${encodeURIComponent(String(args.task_id))}`;
}

// Axum 路由映射：key 直接用 Tauri 命令名，Tauri 模式零映射透传
// 仅含后端已实现的接口，缺失方法浏览器模式抛 NotImplemented
const axumRouteMap: Record<string, AxumRoute> = {
  list_instances: { method: "GET", path: () => "/instances" },
  discover_instances: { method: "GET", path: () => "/instances/discovery" },
  get_instance: { method: "GET", path: (a) => `/instances/${encodeURIComponent(String(a.id))}` },
  create_instance: { method: "POST", path: () => "/instances", body: (a) => a.spec },
  import_existing_server: {
    method: "POST",
    path: () => "/instances/import-existing",
    body: (a) => a.request,
  },
  delete_instance: {
    method: "DELETE",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}`,
  },
  rename_instance: {
    method: "PATCH",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}`,
    body: (a) => ({ name: a.name }),
  },
  update_instance_path: {
    method: "PUT",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/path`,
    body: (a) => ({ path: a.path }),
  },
  trust_instance: {
    method: "POST",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/trust`,
    body: (a) => ({ apply: a.apply ?? null }),
  },
  inspect_trust: {
    method: "GET",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/trust`,
  },
  untrust_instance: {
    method: "POST",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/untrust`,
  },
  ignore_instance_dir: {
    method: "POST",
    path: () => "/instance-registry/ignored-dirs",
    body: (a) => ({ path: a.path }),
  },
  unignore_instance_dir: {
    method: "DELETE",
    path: () => "/instance-registry/ignored-dirs",
    body: (a) => ({ path: a.path }),
  },
  reassign_instance_id: {
    method: "POST",
    path: () => "/instance-registry/reassign-id",
    body: (a) => ({ dir: a.dir, new_id: a.new_id }),
  },
  add_extra_instance_dir: {
    method: "POST",
    path: () => "/instance-registry/extra-dirs",
    body: (a) => ({ path: a.path }),
  },
  remove_extra_instance_dir: {
    method: "DELETE",
    path: () => "/instance-registry/extra-dirs",
    body: (a) => ({ path: a.path }),
  },
  // 旧版实例配置迁移
  legacy_migration_status: { method: "GET", path: () => "/legacy-migration" },
  migrate_legacy_config: { method: "POST", path: () => "/legacy-migration" },
  dismiss_legacy_migration: { method: "POST", path: () => "/legacy-migration/dismiss" },
  server_status: {
    method: "GET",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/status`,
  },
  start_server: {
    method: "POST",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/start`,
  },
  restart_server: {
    method: "POST",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/restart`,
  },
  stop_server: {
    method: "POST",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/stop`,
  },
  force_stop_server: {
    method: "POST",
    // 后端只收 Path(id)，confirmationToken 仅 Tauri 模式透传
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/force-stop`,
  },
  send_server_command: {
    method: "POST",
    path: (a) => `/instances/${encodeURIComponent(String(a.id))}/command`,
    body: (a) => ({ command: a.command }),
  },
  get_system_snapshot: { method: "GET", path: () => "/system" },
  get_default_run_path: { method: "GET", path: () => "/system/default-run-path" },
  get_temp_download_dir: { method: "GET", path: () => "/system/temp-download-dir" },
  get_server_resource_usage: {
    method: "GET",
    // 参数名与 Tauri 命令契约保持一致（instance_id）
    path: (a) => `/system/servers/${encodeURIComponent(String(a.instance_id))}/usage`,
  },
  // 自动任务
  list_automation_tasks: {
    method: "GET",
    path: (a) => `/instances/${encodeURIComponent(String(a.server_id))}/automation-tasks`,
  },
  get_automation_task: {
    method: "GET",
    path: (a) => automationTaskPath(a),
  },
  create_automation_task: { method: "POST", path: () => "/automation-tasks", body: (a) => a.draft },
  update_automation_task: {
    method: "PUT",
    path: (a) => `${automationTaskPath(a)}?${query(a, ["revision"])}`,
    body: (a) => a.draft,
  },
  list_automation_file_problems: {
    method: "GET",
    path: (a) => `/instances/${encodeURIComponent(String(a.server_id))}/automation-file-problems`,
  },
  delete_automation_task: {
    method: "DELETE",
    path: (a) => `${automationTaskPath(a)}?${query(a, ["revision"])}`,
  },
  set_automation_task_enabled: {
    method: "PUT",
    path: (a) => `${automationTaskPath(a)}/enabled`,
    body: (a) => ({ enabled: a.enabled }),
  },
  run_automation_task: {
    method: "POST",
    path: (a) => `${automationTaskPath(a)}/run`,
  },
  cancel_automation_run: {
    method: "POST",
    path: (a) => `${automationTaskPath(a)}/runs/${encodeURIComponent(String(a.run_id))}/cancel`,
  },
  list_automation_active_runs: {
    method: "GET",
    path: (a) => `${automationTaskPath(a)}/active-runs`,
  },
  dequeue_automation_runs: {
    method: "POST",
    path: (a) => `${automationTaskPath(a)}/dequeue`,
    body: (a) => ({ run_ids: a.run_ids ?? null }),
  },
  mark_automation_skipped_seen: {
    method: "POST",
    path: (a) => `${automationTaskPath(a)}/skipped-seen`,
  },
  list_automation_runs: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.server_id))}/automation-runs?${query(a, ["from", "to"])}`,
  },
  get_automation_run: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.server_id))}/automation-runs/${encodeURIComponent(String(a.run_id))}`,
  },
  list_automation_task_runs: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.server_id))}/automation-tasks/${encodeURIComponent(String(a.task_id))}/runs?${query(a, ["before", "before_id", "limit"])}`,
  },
  list_automation_skipped: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.server_id))}/automation-tasks/${encodeURIComponent(String(a.task_id))}/skipped?${query(a, ["before", "before_id", "limit"])}`,
  },
  list_automation_skipped_between: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.server_id))}/automation-skipped?${query(a, ["from", "to"])}`,
  },
  list_automation_planned_between: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.server_id))}/automation-planned?${query(a, ["from", "to"])}`,
  },
  get_automation_log_format: {
    method: "GET",
    path: (a) => `/instances/${encodeURIComponent(String(a.server_id))}/automation-log-format`,
  },
  set_automation_log_prefix: {
    method: "PUT",
    path: (a) => `/instances/${encodeURIComponent(String(a.server_id))}/automation-log-prefix`,
    body: (a) => ({ prefix: a.prefix }),
  },
  test_automation_log_prefix: {
    method: "POST",
    path: () => "/automation-log-prefix-test",
    body: (a) => ({ prefix: a.prefix, lines: a.lines }),
  },
  test_automation_pattern: {
    method: "POST",
    path: (a) => `/instances/${encodeURIComponent(String(a.server_id))}/automation-pattern-test`,
    body: (a) => ({ part: a.part, pattern: a.pattern, lines: a.lines }),
  },
  inspect_automation_draft: {
    method: "POST",
    path: () => "/automation-draft-inspect",
    body: (a) => a.draft,
  },
  get_automation_default_settings: { method: "GET", path: () => "/automation-default-settings" },
  format_automation_condition: {
    method: "POST",
    path: () => "/automation-condition-format",
    body: (a) => ({ condition: a.condition }),
  },
  parse_automation_condition: {
    method: "POST",
    path: () => "/automation-condition-parse",
    body: (a) => ({ text: a.text }),
  },
  settings_overview: { method: "GET", path: () => "/settings" },
  get_settings: { method: "GET", path: () => "/settings/all" },
  check_update: { method: "GET", path: () => "/update" },
  download_create: {
    method: "POST",
    path: () => "/downloads",
    // 前端按 Tauri 命令形状传 { request: {...} }，HTTP 侧解包 request 作为请求体
    body: (a) => a.request,
  },
  download_query: {
    method: "GET",
    path: (a) => `/downloads/${encodeURIComponent(String(a.id))}`,
  },
  download_list: {
    method: "GET",
    path: (a) =>
      a.origin ? `/downloads?origin=${encodeURIComponent(String(a.origin))}` : "/downloads",
  },
  download_cancel: {
    method: "DELETE",
    path: (a) => `/downloads/${encodeURIComponent(String(a.id))}`,
  },
  download_clear: {
    method: "POST",
    path: (a) => `/downloads/${encodeURIComponent(String(a.id))}/clear`,
  },
  // 服务器检测
  inspect_server: {
    method: "POST",
    path: () => "/provisioning/inspect",
    body: (a) => ({ path: a.path }),
  },
  // 世界地图：图片是二进制（responseType: blob），摘要与清单是 JSON
  render_world_map: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.instance_id))}/map` +
      `?region_x=${a.region_x ?? 0}&region_z=${a.region_z ?? 0}` +
      `&dimension=${encodeURIComponent(String(a.dimension ?? "overworld"))}`,
    responseType: "blob",
  },
  get_world_map_info: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.instance_id))}/map/info` +
      `?region_x=${a.region_x ?? 0}&region_z=${a.region_z ?? 0}` +
      `&dimension=${encodeURIComponent(String(a.dimension ?? "overworld"))}`,
  },
  list_world_map_regions: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.instance_id))}/map/regions` +
      `?dimension=${encodeURIComponent(String(a.dimension ?? "overworld"))}`,
  },
  get_map_player_positions: {
    method: "GET",
    path: (a) =>
      `/instances/${encodeURIComponent(String(a.instance_id))}/map/players` +
      `?dimension=${encodeURIComponent(String(a.dimension ?? "overworld"))}`,
  },
};

/** Tauri 原生 invoke，动态导入避免浏览器环境加载失败 */
async function tauriNativeInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(command, args);
}

/** 从错误响应里尽量提取有意义的消息，兼容 JSON/纯文本/HTML */
async function extractErrorMessage(response: Response): Promise<string> {
  const contentType = response.headers.get("content-type") ?? "";

  if (contentType.includes("application/json")) {
    // REST 错误是 {code, message}
    try {
      const errorBody = await response.json();
      return errorBody?.message || errorBody?.code || response.statusText;
    } catch {
      // JSON 解析失败时回退到文本
      const text = await response.text().catch(() => "");
      return text || response.statusText;
    }
  }

  // 非 JSON 响应，直接读文本保留服务端错误详情
  const text = await response.text().catch(() => "");
  return text || response.statusText;
}

/** 发起 Axum 请求，统一处理 URL 拼接、请求体与错误消息 */
async function axumRequest(route: AxumRoute, args: Record<string, unknown>): Promise<Response> {
  const url = `${HTTP_API_BASE}/api${route.path(args)}`;
  const init: RequestInit = { method: route.method };

  if (route.body) {
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(route.body(args));
  }

  const response = await fetch(url, init);

  if (!response.ok) {
    const message = await extractErrorMessage(response);
    throw new Error(message || `HTTP ${response.status}`);
  }

  return response;
}

/** 通过 Axum HTTP 调用，响应直接是数据 */
async function axumFetch<T>(route: AxumRoute, args: Record<string, unknown>): Promise<T> {
  const response = await axumRequest(route, args);

  // 204 无内容
  if (response.status === 204) {
    return undefined as T;
  }

  return (await response.json()) as T;
}

/**
 * 统一后端调用入口
 *
 * 根据运行环境自动选择 Tauri 命令或 Axum HTTP 路由。
 * Axum 模式下路由表未注册的命令抛 NotImplementedError，表示该后端尚未实现。
 *
 * 重载规则：
 * - 传 silent + defaultValue：失败时返回 defaultValue，类型保证为 T
 * - 传 silent 无 defaultValue：失败时返回 undefined，类型为 T | undefined
 * - 不传 silent 或 silent=false：失败时抛异常，类型为 T
 */
export async function invoke<T>(
  method: string,
  args: Record<string, unknown>,
  options: SilentWithOptions<T>,
): Promise<T>;
export async function invoke<T>(
  method: string,
  args?: Record<string, unknown>,
  options?: InvokeOptions,
): Promise<T>;
export async function invoke<T>(
  method: string,
  args: Record<string, unknown> = {},
  options: InvokeOptions = {},
): Promise<T | undefined> {
  const isHttp = isBrowserEnv();

  try {
    let result: T;

    if (isHttp) {
      const route = axumRouteMap[method];
      if (!route) {
        throw new NotImplementedError(method, "axum");
      }
      result = await axumFetch<T>(route, args);
    } else {
      // Tauri 模式：method 直接就是命令名，零映射透传
      result = await tauriNativeInvoke<T>(method, args);
    }

    if (import.meta.env.DEV) {
      console.debug(`[${isHttp ? "HTTP" : "Tauri"}] ${method} ok`);
    }

    return result;
  } catch (error) {
    // NotImplementedError 直接向上抛，方便调用方识别并禁用功能
    if (error instanceof NotImplementedError) {
      if (!options.silent) {
        throw error;
      }
      return options.defaultValue as T;
    }

    if (import.meta.env.DEV) {
      console.warn(`[${isHttp ? "HTTP" : "Tauri"}] ${method} failed:`, error);
    }

    if (!options.silent) {
      // 直接抛原始错误，保留堆栈信息，不做无意义的包装
      throw error;
    }

    // 静默模式无 defaultValue 时返回 undefined，类型已通过重载表达
    return options.defaultValue as T | undefined;
  }
}

/** 二进制响应的调用选项 */
export interface BlobInvokeOptions {
  /** 桌面端拿不到响应头，需要显式指定 Blob 的 MIME 类型 */
  mimeType?: string;
}

/**
 * 统一后端二进制调用入口
 *
 * 与 `invoke` 只差在响应体处理：按原始字节返回 Blob，不走 JSON（图片编成
 * JSON 数组会膨胀数倍）。
 * - 桌面端：命令返回 IPC 原始字节（`ArrayBuffer`），包装成 Blob
 * - 浏览器端：要求路由标注 `responseType: "blob"`
 *
 * 失败时直接抛异常，与 `invoke` 的非静默模式一致。
 */
export async function invokeBlob(
  method: string,
  args: Record<string, unknown> = {},
  options: BlobInvokeOptions = {},
): Promise<Blob> {
  const mimeType = options.mimeType ?? "application/octet-stream";

  if (isBrowserEnv()) {
    const route = axumRouteMap[method];
    if (!route || route.responseType !== "blob") {
      throw new NotImplementedError(method, "axum");
    }
    const response = await axumRequest(route, args);
    const blob = await response.blob();

    if (import.meta.env.DEV) {
      console.debug(`[HTTP] ${method} ok (${blob.size} bytes)`);
    }

    // 服务端带了 content-type 就直接用，否则回退到调用方声明的类型
    return blob.type ? blob : blob.slice(0, blob.size, mimeType);
  }

  const buffer = await tauriNativeInvoke<ArrayBuffer>(method, args);

  if (import.meta.env.DEV) {
    console.debug(`[Tauri] ${method} ok (${buffer.byteLength} bytes)`);
  }

  return new Blob([buffer], { type: mimeType });
}

/**
 * 判断后端返回的是不是某种错误。
 *
 * Tauri 下错误是契约里的标识（如 `path_in_use`）；浏览器模式（HTTP 接口）下
 * 前端拿到的是英文说明（如 "another download is using this path"），所以两种都认。
 * 等浏览器模式也能拿到标识后，只认 `code` 即可。
 */
export function isServiceError(error: unknown, code: string, httpMessage: string): boolean {
  const text =
    typeof error === "string" ? error : error instanceof Error ? error.message : String(error);
  return text === code || text === httpMessage;
}
