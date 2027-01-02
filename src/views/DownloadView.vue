<script setup lang="ts">
import { ref, computed, watch, onMounted, onActivated } from "vue";
import { useRouter } from "vue-router";
import DownloadForm from "@components/views/download/DownloadForm.vue";
import DownloadServerForm from "@components/views/download/DownloadServerForm.vue";
import DownloadConflictModal from "@components/views/download/DownloadConflictModal.vue";
import { useToast } from "cmzya-modern-ui";
import { useLoading } from "@composables/useAsync";
import {
  downloadServerApi,
  DownloadConflictError,
  type DownloadConflict,
  type DownloadConflictPolicy,
  type DownloadLink,
  type DownloadOptions,
} from "@api/downloader";
import { settingsApi } from "@api/settings";
import { systemApi } from "@api/system";
import { useCreateServerDraftStore } from "@stores/createServerDraft.ts";
import { useDownloadStore } from "@stores/downloadStore";
import { i18n } from "@language";
import { handleError } from "@utils/errorHandler";

const router = useRouter();
const createServerDraftStore = useCreateServerDraftStore();
const downloadStore = useDownloadStore();
const toast = useToast();
const { loading: submitting, start: startLoading, stop: stopLoading } = useLoading();

/** 单任务连接数的取值上限，与后端 MAX_TASK_CONNECTIONS 一致。 */
const MAX_TASK_CONNECTIONS = 64;

/** 下载页的两个标签：下载服务端、自定义下载 */
type Tab = "server" | "file";

/** 发起方标识：页面主文件加标签。 */
const ORIGINS: Record<Tab, string> = {
  file: "download_view.file",
  server: "download_view.server",
};

type ThreadCountValidationResult =
  | { valid: true; value: number }
  | { valid: false; error: "empty" | "invalid" | "non_positive" | "too_large" };

// File download state
const url = ref("");
const savePath = ref("");
const filename = ref("");
// 初始值取设置里的单任务连接数（加载设置后填入）
const threadCount = ref("8");
// 这里填的连接数不能超过设置里的总连接数
const totalConnections = ref(MAX_TASK_CONNECTIONS);
const maxThreads = computed(() => Math.min(MAX_TASK_CONNECTIONS, totalConnections.value));
let connectionDefaultsApplied = false;

// Server download state
const serverTypes = ref<string[]>([]);
const versions = ref<string[]>([]);
const selectedType = ref("");
const selectedVersion = ref("");
const serverSaveDir = ref("");
const serverFilename = ref("server.jar");
const serverThreadCount = ref("8");
const info = ref<DownloadLink | null>(null);

// 目标路径冲突时的弹窗：冲突种类、路径和按用户选择重新创建的办法
const conflict = ref<DownloadConflict | null>(null);
const conflictPath = ref("");
let resolveConflict: ((policy: DownloadConflictPolicy | null) => void) | null = null;

const loadingTypes = ref(false);
const loadingVersions = ref(false);
const loadingInfo = ref(false);
const threadCountInvalid = ref(false);
const serverThreadCountInvalid = ref(false);

// 正在发创建请求的标签：下载按钮只在这一下转圈，建好就恢复，进度看任务球
const creatingTab = ref<Tab | null>(null);
const loadingAny = computed(() => loadingTypes.value || loadingVersions.value || loadingInfo.value);
const combinedLoading = computed(() => submitting.value || loadingAny.value);

// File download computed properties
const canFileDownload = computed(() => {
  if (
    url.value.trim() === "" ||
    savePath.value.trim() === "" ||
    filename.value.trim() === "" ||
    threadCount.value.trim() === ""
  ) {
    return false;
  }

  if (!validateThreadCount(threadCount.value).valid) return false;

  return parseDownloadUrl(url.value) !== null;
});

// Server download computed properties
const serverTypeOptions = computed(() =>
  serverTypes.value.map((type) => ({ label: type, value: type })),
);

const versionOptions = computed(() => {
  return [...versions.value]
    .toSorted((a, b) => {
      const aParts = a.split(".").map(Number);
      const bParts = b.split(".").map(Number);
      for (let i = 0; i < Math.max(aParts.length, bParts.length); i++) {
        const aNum = aParts[i] || 0;
        const bNum = bParts[i] || 0;
        if (bNum - aNum !== 0) return bNum - aNum;
      }
      return 0;
    })
    .map((v) => ({ label: v, value: v }));
});

const canServerDownload = computed(() => {
  if (combinedLoading.value) return false;
  if (!selectedType.value || !selectedVersion.value) return false;
  if (!info.value?.url) return false;
  if (!serverSaveDir.value.trim() || !serverFilename.value.trim()) return false;
  return validateThreadCount(serverThreadCount.value).valid;
});

/** 下载服务端标签最新的那个任务；“前往创建”看它有没有完成 */
const latestServerTask = computed(() => downloadStore.latestOf(ORIGINS.server));

const canGoCreate = computed(() => latestServerTask.value?.status === "Completed");

const savePathPreview = computed(() => {
  if (!serverSaveDir.value.trim() || !serverFilename.value.trim()) return "";
  return buildServerSavePath();
});

// File download methods
function parseDownloadUrl(value: string): URL | null {
  try {
    const parsedUrl = new URL(value.trim());
    if (!["http:", "https:"].includes(parsedUrl.protocol) || !parsedUrl.hostname) return null;
    return parsedUrl;
  } catch {
    return null;
  }
}

function parseFilenameFromUrl(value: string): string | null {
  const parsedUrl = parseDownloadUrl(value);
  if (!parsedUrl) return null;

  const encodedFilename = parsedUrl.pathname.match(/\/([^/]+)\/*$/)?.[1];
  if (!encodedFilename) return null;

  try {
    const decodedFilename = decodeURIComponent(encodedFilename);
    // 解码结果若包含路径分隔符，则保留编码形式，避免生成不安全的文件名。
    return /[\\/]/.test(decodedFilename) ? encodedFilename : decodedFilename;
  } catch {
    return encodedFilename;
  }
}

function handleUrlChange(value: string) {
  url.value = value;
  const parsedFilename = parseFilenameFromUrl(value);
  if (parsedFilename) filename.value = parsedFilename;
}

async function pickFileFolder() {
  try {
    const result = await systemApi.pickFolder();
    if (result) savePath.value = result;
  } catch (e) {
    console.error("Pick file error:", e);
  }
}

function validateThreadCount(value: string): ThreadCountValidationResult {
  const normalized = value.trim();
  if (!normalized) return { valid: false, error: "empty" };
  if (!/^-?\d+$/.test(normalized)) return { valid: false, error: "invalid" };
  if (!/^[1-9]\d*$/.test(normalized)) return { valid: false, error: "non_positive" };

  const parsed = Number(normalized);
  if (parsed > maxThreads.value) return { valid: false, error: "too_large" };

  return { valid: true, value: parsed };
}

/** 检查连接数输入，合法时返回数字，否则提示并返回 null。 */
function checkThreadCount(value = threadCount.value): number | null {
  const result = validateThreadCount(value);
  if (result.valid) return result.value;

  const messageKey = {
    empty: "download-file.thread_count_empty",
    invalid: "download-file.thread_count_invalid",
    non_positive: "download-file.thread_count_positive",
    too_large: "download-file.thread_count_too_big",
  }[result.error];
  toast.error(i18n.t(messageKey, { max: maxThreads.value }));
  return null;
}

/** 读取设置里的连接数：输入框初始值取单任务连接数，上限取总连接数。 */
async function loadConnectionLimits() {
  try {
    const limits = (await settingsApi.get()).download_connections;
    totalConnections.value = limits.total;
    if (!connectionDefaultsApplied) {
      connectionDefaultsApplied = true;
      threadCount.value = String(limits.per_task);
      serverThreadCount.value = String(limits.per_task);
    }
  } catch (e) {
    console.error("Failed to load connection limits:", e);
  }
}

function handleThreadCountChange(value: string) {
  threadCount.value = value;
  if (validateThreadCount(value).valid) threadCountInvalid.value = false;
}

function handleServerThreadCountChange(value: string) {
  serverThreadCount.value = value;
  if (validateThreadCount(value).valid) serverThreadCountInvalid.value = false;
}

function validateFileThreadCount() {
  threadCountInvalid.value = checkThreadCount(threadCount.value) === null;
}

function validateServerThreadCount() {
  serverThreadCountInvalid.value = checkThreadCount(serverThreadCount.value) === null;
}

// Server download methods
async function loadServerTypes() {
  loadingTypes.value = true;
  try {
    const types = await downloadServerApi.getServerTypes();
    serverTypes.value = types;
    if (types.length > 0) selectedType.value = types[0];
  } catch (e) {
    toast.error(handleError(e));
  } finally {
    loadingTypes.value = false;
  }
}

// 修复：默认选中 原始数组最后一个元素（最新版本）
async function loadVersionsByType(serverType: string) {
  if (!serverType) return;
  loadingVersions.value = true;
  versions.value = [];
  selectedVersion.value = "";
  info.value = null;

  try {
    const list = await downloadServerApi.getVersionsByType(serverType);
    versions.value = list;
    // 核心修复：后端返回数组升序，最后一个 = 最新版本
    if (list.length > 0) selectedVersion.value = list[list.length - 1];
  } catch (e) {
    toast.error(handleError(e));
  } finally {
    loadingVersions.value = false;
  }
}

async function loadDownloadInfo(serverType: string, version: string) {
  if (!serverType || !version) return;
  loadingInfo.value = true;
  info.value = null;
  serverFilename.value = "server.jar";

  try {
    const result = await downloadServerApi.getDownloadInfo(serverType, version);
    info.value = result;
    serverFilename.value = result.file_name;
  } catch (e) {
    toast.error(handleError(e));
  } finally {
    loadingInfo.value = false;
  }
}

async function pickServerFolder() {
  try {
    const result = await systemApi.pickFolder();
    if (result) serverSaveDir.value = result;
  } catch (e) {
    toast.error(handleError(e));
  }
}

function buildServerSavePath() {
  const dir = serverSaveDir.value.replace(/[\\/]+$/, "").replace(/\\/g, "/");
  const file = serverFilename.value.replace(/^[\\/]+/, "");
  return `${dir}/${file}`;
}

function gotoCreatePage(sourcePath: string) {
  createServerDraftStore.setDraft({
    sourcePath: sourcePath,
    sourceType: "archive",
  });
  router.push("/create");
}

// 发起下载：第一次传“询问”，有冲突就弹窗，按用户的选择再创建一次。
async function startDownload(
  options: Omit<DownloadOptions, "on_conflict" | "origin">,
  tab: Tab,
  policy: DownloadConflictPolicy = "ask",
): Promise<void> {
  creatingTab.value = tab;
  try {
    await downloadStore.startTask({ ...options, on_conflict: policy, origin: ORIGINS[tab] });
  } catch (e) {
    if (!(e instanceof DownloadConflictError)) throw e;
    creatingTab.value = null;
    const chosen = await askConflict(e.conflict, options.save_path);
    if (chosen) await startDownload(options, tab, chosen);
  } finally {
    creatingTab.value = null;
  }
}

/** 弹出冲突弹窗，返回用户的选择；取消时返回 null。 */
function askConflict(kind: DownloadConflict, path: string): Promise<DownloadConflictPolicy | null> {
  conflictPath.value = path;
  conflict.value = kind;
  return new Promise((resolve) => {
    resolveConflict = resolve;
  });
}

function chooseConflict(policy: DownloadConflictPolicy | null) {
  conflict.value = null;
  const resolve = resolveConflict;
  resolveConflict = null;
  resolve?.(policy);
}

async function handleFileDownload() {
  if (combinedLoading.value) return;

  const threadCountInt = checkThreadCount();
  if (threadCountInt === null) return;

  startLoading();

  const normalizedSavePath = savePath.value.replace(/\\/g, "/");
  const fullSavePath = normalizedSavePath + "/" + filename.value;

  try {
    await startDownload(
      { url: url.value, save_path: fullSavePath, thread_count: threadCountInt },
      "file",
    );
  } catch (e) {
    toast.error(handleError(e));
  } finally {
    stopLoading();
  }
}

async function handleServerDownload() {
  if (!info.value) return;
  const threadCountInt = checkThreadCount(serverThreadCount.value);
  if (threadCountInt === null) return;
  if (!canServerDownload.value) return;

  startLoading();

  const targetPath = buildServerSavePath();

  try {
    await startDownload(
      {
        url: info.value.url,
        save_path: targetPath,
        thread_count: threadCountInt,
        sha256: info.value.sha256,
      },
      "server",
    );
  } catch (e) {
    toast.error(handleError(e));
  } finally {
    stopLoading();
  }
}

// Watchers
watch(selectedType, (val) => {
  loadVersionsByType(val);
});

watch(selectedVersion, (val) => {
  if (selectedType.value && val) {
    loadDownloadInfo(selectedType.value, val);
  }
});

onMounted(() => {
  loadServerTypes();
  void loadConnectionLimits();
});

onActivated(() => {
  void loadConnectionLimits();
});
</script>

<template>
  <div class="download-view animate-stagger-in">
    <div class="download-cards">
      <cmz-card :title="i18n.t('downloadServerView.title')">
        <DownloadServerForm
          :server-type-options="serverTypeOptions"
          :version-options="versionOptions"
          :selected-type="selectedType"
          :selected-version="selectedVersion"
          :filename="serverFilename"
          :save-dir="serverSaveDir"
          :thread-count="serverThreadCount"
          :thread-count-invalid="serverThreadCountInvalid"
          :loading-types="loadingTypes"
          :loading-versions="loadingVersions"
          :save-path-preview="savePathPreview"
          :info-url="info?.url"
          @update:selected-type="selectedType = $event"
          @update:selected-version="selectedVersion = $event"
          @update:filename="serverFilename = $event"
          @update:save-dir="serverSaveDir = $event"
          @update:thread-count="handleServerThreadCountChange"
          @pickFolder="pickServerFolder"
          @checkThreadCount="validateServerThreadCount"
        />
        <div class="card-actions">
          <cmz-button
            :disabled="!canServerDownload"
            @click="handleServerDownload"
            :loading="creatingTab === 'server'"
          >
            {{ i18n.t("downloadServerView.actions.startDownload") }}
          </cmz-button>
          <cmz-button
            variant="outline"
            :disabled="!canGoCreate"
            @click="latestServerTask && gotoCreatePage(latestServerTask.save_path)"
          >
            {{ i18n.t("downloadServerView.actions.goCreatePage") }}
          </cmz-button>
        </div>
      </cmz-card>

      <cmz-card :title="i18n.t('download-file.title')">
        <DownloadForm
          :url="url"
          :save-path="savePath"
          :filename="filename"
          :thread-count="threadCount"
          :thread-count-invalid="threadCountInvalid"
          @update:url="handleUrlChange"
          @update:save-path="savePath = $event"
          @update:filename="filename = $event"
          @update:thread-count="handleThreadCountChange"
          @pickFolder="pickFileFolder"
          @checkThreadCount="validateFileThreadCount"
        />
        <div class="card-actions">
          <cmz-button
            :disabled="!canFileDownload"
            @click="handleFileDownload"
            :loading="creatingTab === 'file'"
          >
            {{ i18n.t("download-file.download") }}
          </cmz-button>
        </div>
      </cmz-card>
    </div>
    <DownloadConflictModal
      :conflict="conflict"
      :path="conflictPath"
      @overwrite="chooseConflict('overwrite')"
      @rename="chooseConflict('rename')"
      @close="chooseConflict(null)"
    />
  </div>
</template>

<style scoped>
.download-view {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-lg);
}

.download-cards {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--sl-space-lg);
}

.download-cards .card-actions {
  display: flex;
  gap: var(--sl-space-sm);
  margin-top: var(--sl-space-md);
}

@media (max-width: 780px) {
  .download-cards {
    grid-template-columns: 1fr;
  }
}
</style>
