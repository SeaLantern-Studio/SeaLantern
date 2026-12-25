import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isBrowserEnv, tauriInvoke } from "@api/tauri";
import { invoke } from "@api/invoke";
import { isUploadSupported, pickFileFromBrowser, uploadFile } from "@api/upload";

export interface CpuInfo {
  name: string;
  count: number;
  usage: number;
}

export interface MemoryInfo {
  total: number;
  used: number;
  available: number;
  usage: number;
}

export interface DiskInfo {
  total: number;
  used: number;
  available: number;
  usage: number;
}

/** 目录磁盘占用：实例目录本身占用 + 所在挂载点容量（对齐后端 DirectoryUsage）。 */
export interface DirectoryUsage {
  path: string;
  used: number;
  total: number;
  available: number;
  usage: number;
}

/** 整台电脑的占用。 */
export interface MachineUsage {
  cpu: CpuInfo;
  memory: MemoryInfo;
  disk: DiskInfo;
}

export interface ServerResourceUsage {
  server_id: string;
  server_name: string;
  status: string;
  pid: number | null;
  cpu: CpuInfo;
  memory: MemoryInfo;
  disk: DirectoryUsage;
}

/** 后端同一次采样得到的资源占用。 */
export interface ResourceSample {
  machine: MachineUsage;
  /** 正在被查看的服务器。 */
  servers: ServerResourceUsage[];
}

export interface IPv6TestTarget {
  target: string;
  address: string;
  error: string;
  kind: string;
}

export interface IPv6TestResult {
  supported: boolean;
  message: string;
  detail?: string;
  error_kind?: string;
  targets?: IPv6TestTarget[];
}

/** 浏览器里没有推送，隔这么久取一次。桌面端由后端推送，间隔也是这么久。 */
const RESOURCE_POLL_MS = 3000;

export const systemApi = {
  async pickAndUploadBrowserFile(accept?: string): Promise<string | null> {
    if (!isUploadSupported()) {
      throw new Error("仅在Docker/浏览器环境中支持该方法");
    }

    const input = document.createElement("input");
    input.type = "file";
    if (accept) {
      input.accept = accept;
    }

    const selectedFile = await new Promise<File | null>((resolve) => {
      input.addEventListener(
        "change",
        () => {
          resolve(input.files?.[0] ?? null);
        },
        { once: true },
      );
      input.click();
    });

    if (!selectedFile) {
      return null;
    }

    const uploaded = await uploadFile(selectedFile);
    return uploaded.saved_path;
  },

  /**
   * 持续接收整台电脑和 serverId 这台服务器的资源占用，返回停止函数。
   * 采样统一在后端进行，有人看才采；推来的结果里可能还有别处在看的服务器。
   */
  watchResources(
    serverId: string | null,
    onSample: (sample: ResourceSample) => void,
    onError: (error: unknown) => void,
  ): () => void {
    let stopped = false;

    if (isBrowserEnv()) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      const poll = async () => {
        try {
          const sample = await invoke<ResourceSample>("get_resources", { server: serverId });
          if (!stopped) onSample(sample);
        } catch (error) {
          if (!stopped) onError(error);
        }
        if (!stopped) timer = setTimeout(poll, RESOURCE_POLL_MS);
      };
      void poll();
      return () => {
        stopped = true;
        clearTimeout(timer);
      };
    }

    let unlisten: UnlistenFn | undefined;
    let watchId: number | undefined;
    const start = async () => {
      try {
        unlisten = await listen<ResourceSample>("resource-sample", (event) => {
          if (!stopped) onSample(event.payload);
        });
        watchId = await tauriInvoke<number>("watch_resources", { instance_id: serverId });
      } catch (error) {
        if (!stopped) onError(error);
      }
    };
    const started = start();
    const finish = async () => {
      // 可能还没登记完就停了，等登记完再取消
      await started;
      unlisten?.();
      if (watchId !== undefined) await tauriInvoke("unwatch_resources", { watch_id: watchId });
    };
    return () => {
      stopped = true;
      finish().catch((error: unknown) => console.warn("停止接收资源占用失败:", error));
    };
  },

  async pickJarFile(): Promise<string | null> {
    if (isUploadSupported()) {
      return this.pickAndUploadBrowserFile(".jar");
    }
    return tauriInvoke("desktop_pick_jar_file");
  },

  async pickArchiveFile(): Promise<string | null> {
    if (isUploadSupported()) {
      return this.pickAndUploadBrowserFile(".zip,.tar,.tar.gz,.tgz,.jar");
    }
    return tauriInvoke("desktop_pick_archive_file");
  },

  async pickStartupFile(mode: "jar" | "bat" | "sh"): Promise<string | null> {
    if (isUploadSupported()) {
      const acceptMap: Record<string, string> = {
        jar: ".jar",
        bat: ".bat",
        sh: ".sh",
      };
      const file = await pickFileFromBrowser({ accept: acceptMap[mode] || ".jar" });
      if (file && file instanceof File) {
        const result = await uploadFile(file);
        return result.saved_path;
      }
      return null;
    }
    return tauriInvoke("desktop_pick_startup_file", { mode });
  },

  async pickServerExecutable(): Promise<{ path: string; mode: "jar" | "bat" | "sh" } | null> {
    if (isUploadSupported()) {
      const file = await pickFileFromBrowser({ accept: ".jar,.bat,.sh" });
      if (file && file instanceof File) {
        const result = await uploadFile(file);
        const ext = file.name.split(".").pop()?.toLowerCase() || "jar";
        const mode = ext === "bat" ? "bat" : ext === "sh" ? "sh" : "jar";
        return { path: result.saved_path, mode };
      }
      return null;
    }
    const result = await tauriInvoke<[string, string] | null>("desktop_pick_server_executable");
    if (result) {
      return { path: result[0], mode: result[1] as "jar" | "bat" | "sh" };
    }
    return null;
  },

  async pickJavaFile(): Promise<string | null> {
    if (isUploadSupported()) {
      const file = await pickFileFromBrowser({ accept: ".exe" });
      if (file && file instanceof File) {
        const result = await uploadFile(file);
        return result.saved_path;
      }
      return null;
    }
    return tauriInvoke("desktop_pick_java_file");
  },

  async pickSaveFile(): Promise<string | null> {
    if (isUploadSupported()) {
      throw new Error("Docker环境不支持原生文件选择器，请使用文件上传功能");
    }
    return tauriInvoke("desktop_pick_save_file");
  },

  /**
   * 把文本存成文件：桌面端由后端弹出保存窗口并写入，网页端交给浏览器下载。
   * 返回 false 表示用户取消了保存。
   */
  async saveTextFile(fileName: string, content: string): Promise<boolean> {
    if (isUploadSupported()) {
      const url = URL.createObjectURL(new Blob([content], { type: "text/plain;charset=utf-8" }));
      const link = document.createElement("a");
      link.href = url;
      link.download = fileName;
      link.click();
      URL.revokeObjectURL(url);
      return true;
    }
    const path = await tauriInvoke<string | null>("desktop_save_text_file", {
      file_name: fileName,
      content,
    });
    return path !== null;
  },

  async pickFolder(): Promise<string | null> {
    if (isUploadSupported()) {
      throw new Error("Docker环境不支持原生文件选择器，请使用文件上传功能");
    }
    return tauriInvoke("desktop_pick_folder");
  },

  async pickImageFile(): Promise<string | null> {
    if (isUploadSupported()) {
      const file = await pickFileFromBrowser({ accept: ".png,.jpg,.jpeg,.webp,.gif,.bmp" });
      if (file && file instanceof File) {
        const result = await uploadFile(file);
        return result.saved_path;
      }
      return null;
    }
    return tauriInvoke("desktop_pick_image_file");
  },

  async openFile(path: string): Promise<void> {
    if (isUploadSupported()) {
      throw new Error("Docker环境不支持从浏览器直接打开本地文件");
    }
    return tauriInvoke("open_file", { path });
  },

  async openFolder(path: string): Promise<void> {
    if (isUploadSupported()) {
      throw new Error("Docker环境不支持从浏览器直接打开本地文件夹");
    }
    return tauriInvoke("desktop_open_folder", { path });
  },

  async getDefaultRunPath(): Promise<string> {
    return tauriInvoke("get_default_run_path");
  },

  /** 临时下载目录（主资源目录下的 `temp/`）——与实例容器分离，避免被实例发现层误识别 */
  async getTempDownloadDir(): Promise<string> {
    return tauriInvoke("get_temp_download_dir");
  },

  async getSafeModeStatus(): Promise<boolean> {
    return tauriInvoke("get_safe_mode_status");
  },

  async testIPv6Connectivity(): Promise<IPv6TestResult> {
    return tauriInvoke("test_ipv6_connectivity");
  },

  /** 删除指定文件 */
  async removeFile(path: string): Promise<void> {
    return tauriInvoke("remove_file", { path });
  },
};
