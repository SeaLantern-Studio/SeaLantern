<script setup lang="ts">
/**
 * 设置页网络一节里的下载连接数：总连接数、单任务、单服务器三项。
 * 本地编辑，三项一起检查、停止输入半秒后一起保存。
 */
import { ref, watch, onUnmounted } from "vue";
import { isServiceError } from "@api/invoke";
import { settingsApi, type DownloadConnectionLimits } from "@api/settings";
import { dispatchSettingsUpdate } from "@stores/settingsStore";
import { i18n } from "@language";
import { handleError } from "@utils/errorHandler";
import { useToast } from "cmzya-modern-ui";

const props = defineProps<{ connections: DownloadConnectionLimits }>();

/** 各项连接数的取值上限，与后端一致。 */
const CONNECTION_MAX = { total: 256, per_task: 64, per_server: 64 } as const;
type ConnectionField = keyof typeof CONNECTION_MAX;
const CONNECTION_FIELDS: ConnectionField[] = ["total", "per_task", "per_server"];

const toast = useToast();

// 下载连接数：本地编辑态，三项一起检查、一起保存
const connectionInputs = ref<Record<ConnectionField, string>>(toInputs(props.connections));
const connectionInvalid = ref<ConnectionField[]>([]);
let connectionSaveTimer: ReturnType<typeof setTimeout> | null = null;

function toInputs(limits: DownloadConnectionLimits): Record<ConnectionField, string> {
  return {
    total: String(limits.total),
    per_task: String(limits.per_task),
    per_server: String(limits.per_server),
  };
}

watch(
  () => props.connections,
  (limits) => {
    connectionInputs.value = toInputs(limits);
    connectionInvalid.value = [];
  },
  { deep: true },
);

onUnmounted(() => {
  if (connectionSaveTimer) clearTimeout(connectionSaveTimer);
});

/**
 * 检查三项连接数：各自在取值范围内，且 单任务 ≤ 单服务器 ≤ 总连接数。
 * 不满足时返回出错的项和提示。
 */
function checkConnections():
  | { ok: true; limits: DownloadConnectionLimits }
  | { ok: false; fields: ConnectionField[]; message: string } {
  const values = {} as Record<ConnectionField, number>;
  for (const field of CONNECTION_FIELDS) {
    const text = connectionInputs.value[field].trim();
    const value = Number(text);
    if (!/^\d+$/.test(text) || value < 1 || value > CONNECTION_MAX[field]) {
      return {
        ok: false,
        fields: [field],
        message: i18n.t("settings.download_connections_range", { max: CONNECTION_MAX[field] }),
      };
    }
    values[field] = value;
  }
  if (values.per_task > values.per_server) {
    return {
      ok: false,
      fields: ["per_task", "per_server"],
      message: i18n.t("settings.download_connections_task_over_server"),
    };
  }
  if (values.per_server > values.total) {
    return {
      ok: false,
      fields: ["per_server", "total"],
      message: i18n.t("settings.download_connections_server_over_total"),
    };
  }
  return { ok: true, limits: values };
}

function updateConnection(field: ConnectionField, value: string) {
  connectionInputs.value = { ...connectionInputs.value, [field]: value };
  if (connectionSaveTimer) clearTimeout(connectionSaveTimer);
  connectionSaveTimer = setTimeout(() => {
    connectionSaveTimer = null;
    void saveConnections();
  }, 500);
}

// 前端先检查，不满足就不发给后端；后端同样会检查并拒绝保存
async function saveConnections() {
  const checked = checkConnections();
  if (!checked.ok) {
    connectionInvalid.value = checked.fields;
    toast.error(checked.message);
    return;
  }
  connectionInvalid.value = [];
  const current = props.connections;
  const next = checked.limits;
  if (CONNECTION_FIELDS.every((field) => current[field] === next[field])) return;
  try {
    const res = await settingsApi.updatePartial({ download_connections: next });
    dispatchSettingsUpdate(res.changed_groups, res.settings);
  } catch (e) {
    const message = handleError(e);
    toast.error(
      isServiceError(e, "invalid_download_connections", "invalid download connection limits")
        ? i18n.t("settings.download_connections_rejected")
        : message,
    );
  }
}
</script>

<template>
  <div v-for="field in CONNECTION_FIELDS" :key="field" class="settings-entry">
    <div class="settings-entry-info">
      <span class="settings-entry-title">{{
        i18n.t(`settings.download_connections_${field}`)
      }}</span>
      <span class="settings-entry-desc">{{
        i18n.t(`settings.download_connections_${field}_desc`, { max: CONNECTION_MAX[field] })
      }}</span>
    </div>
    <div class="sl-input-sm">
      <cmz-input
        :class="{ 'connection-input--invalid': connectionInvalid.includes(field) }"
        :model-value="connectionInputs[field]"
        type="number"
        :aria-invalid="connectionInvalid.includes(field)"
        @update:model-value="(v: string) => updateConnection(field, v)"
      />
    </div>
  </div>
</template>

<style scoped>
.connection-input--invalid :deep(.cmz-input-container) {
  border-color: var(--sl-error);
}

.connection-input--invalid :deep(.cmz-input-container:focus-within) {
  border-color: var(--sl-error);
  box-shadow: 0 0 0 3px var(--sl-error-bg);
}
</style>
