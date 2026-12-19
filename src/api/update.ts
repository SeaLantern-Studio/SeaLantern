import { tauriInvoke } from "@api/tauri";
import { invoke } from "@api/invoke";

export interface UpdateInfo {
  has_update: boolean;
  latest_version: string;
  current_version: string;
  download_url?: string;
  mirror_url?: string;
  sha256?: string;
  release_notes?: string;
  published_at?: string;
  source?: string;
}

export interface PendingUpdate {
  version: string;
  date: string;
}

/** 更新下载任务的发起方标识，和后端一致 */
export const UPDATE_ORIGIN = "update";

/** 下载更新的结果：已下载或已取消；下载失败时以错误抛出 */
export type UpdateDownloadOutcome =
  | { outcome: "downloaded"; file_path: string }
  | { outcome: "cancelled" };

export async function checkUpdate(): Promise<UpdateInfo | null> {
  try {
    return await invoke<UpdateInfo>("check_update");
  } catch (error) {
    console.error("检查更新失败:", error);
    throw error;
  }
}

/**
 * 下载更新包，返回已下载（本地文件路径）或已取消（用户在下载任务面板里取消）。
 *
 * `mirrorUrl` 放在参数末尾而非第二位，避免已有调用方按
 * `(url, expectedHash, version)` 传参时参数整体错位。
 */
export async function downloadUpdate(
  url: string,
  expectedHash?: string,
  version?: string,
  mirrorUrl?: string,
): Promise<UpdateDownloadOutcome> {
  // 后端参数名是 snake_case，version 非可选需给默认值
  return invoke<UpdateDownloadOutcome>("update_download", {
    url,
    mirror_url: mirrorUrl,
    expected_hash: expectedHash,
    version: version ?? "",
  });
}

export async function installUpdate(filePath: string, version: string): Promise<void> {
  // 后端 update_install 接收 file_path 和 arguments 数组
  return invoke<void>("update_install", {
    file_path: filePath,
    arguments: [version],
  });
}

export async function checkPendingUpdate(): Promise<PendingUpdate | null> {
  return invoke<PendingUpdate | null>("update_pending");
}

export async function clearPendingUpdate(): Promise<void> {
  return invoke<void>("update_clear_pending");
}

export async function restartAndInstall(): Promise<void> {
  return tauriInvoke<void>("restart_and_install");
}
