<script setup lang="ts">
/**
 * 任务球面板里的一行下载任务：状态图标、文件名、进度条、状态文字和操作。
 */
import { computed } from "vue";
import { Download, Clock, Check, AlertCircle, Ban, FolderOpen, X, CircleX } from "lucide-vue-next";
import SegmentedProgressBar from "@components/common/SegmentedProgressBar.vue";
import { describeDownloadError } from "@api/downloader";
import { isFailedEntry, isWaitingEntry, type TaskEntry } from "@stores/downloadStore";
import { i18n } from "@language";

const props = defineProps<{ task: TaskEntry }>();
const emit = defineEmits<{
  cancel: [];
  clear: [];
  openFolder: [];
}>();

/** 字节数转人话（TaskPill 里同样的写法，避免引入 serverUtils 的副作用） */
function formatBytes(bytes: number): string {
  if (bytes === 0) return "0 B";
  const k = 1024;
  const sizes = ["B", "KB", "MB", "GB", "TB", "PB"];
  const i = Math.min(Math.floor(Math.log(bytes) / Math.log(k)), sizes.length - 1);
  return parseFloat((bytes / Math.pow(k, i)).toFixed(2)) + " " + sizes[i];
}

type RowState = "waiting" | "downloading" | "completed" | "failed" | "cancelled";

const state = computed<RowState>(() => {
  const t = props.task;
  if (!t.is_finished) return isWaitingEntry(t) ? "waiting" : "downloading";
  if (t.status === "Completed") return "completed";
  if (isFailedEntry(t)) return "failed";
  return "cancelled";
});

/** 文件大小未知：没有百分比，进度条来回滚动 */
const sizeUnknown = computed(() => state.value === "downloading" && props.task.total_size === 0);

const icon = computed(
  () =>
    ({
      waiting: Clock,
      downloading: Download,
      completed: Check,
      failed: AlertCircle,
      cancelled: Ban,
    })[state.value],
);

const statusText = computed(() => {
  const t = props.task;
  switch (state.value) {
    case "waiting":
      return i18n.t("taskPill.waiting");
    case "downloading": {
      const size = sizeUnknown.value
        ? formatBytes(t.downloaded)
        : `${formatBytes(t.downloaded)} / ${formatBytes(t.total_size)}`;
      return t.speed > 0 ? `${size} · ${formatBytes(t.speed)}/s` : size;
    }
    case "completed":
      return `${i18n.t("taskPill.done")} · ${formatBytes(t.total_size || t.downloaded)}`;
    case "failed":
      return describeDownloadError(t) ?? i18n.t("taskPill.failed");
    default:
      return i18n.t("taskPill.cancelledStatus");
  }
});

const segmentState = computed(() =>
  state.value === "completed" ? "completed" : state.value === "failed" ? "error" : "downloading",
);
</script>

<template>
  <div class="task-row" :class="`state-${state}`">
    <div class="row-main">
      <span class="row-icon"><component :is="icon" :size="14" :stroke-width="2.2" /></span>
      <div class="row-body">
        <cmz-tooltip class="row-name-tip" :content="task.filename">
          <div class="row-name">{{ task.filename }}</div>
        </cmz-tooltip>
        <!-- 大小已知：直接画分段进度；大小未知：来回滚动的进度条 -->
        <SegmentedProgressBar
          v-if="state === 'downloading' && !sizeUnknown"
          class="row-segments"
          :segments="task.segments"
          :total="task.total_size"
          :progress="task.progress"
          :state="segmentState"
        />
        <div v-else-if="state === 'downloading'" class="row-bar indeterminate">
          <div class="row-bar-fill" />
        </div>
        <div class="row-status">{{ statusText }}</div>
      </div>
      <div class="row-actions">
        <cmz-tooltip
          v-if="state === 'waiting' || state === 'downloading'"
          :content="i18n.t('taskPill.cancel')"
        >
          <button
            class="row-btn row-btn-cancel"
            :aria-label="i18n.t('taskPill.cancel')"
            @click="emit('cancel')"
          >
            <CircleX :size="15" />
          </button>
        </cmz-tooltip>
        <template v-else>
          <cmz-tooltip v-if="state === 'completed'" :content="i18n.t('taskPill.openFolder')">
            <button
              class="row-btn"
              :aria-label="i18n.t('taskPill.openFolder')"
              @click="emit('openFolder')"
            >
              <FolderOpen :size="14" />
            </button>
          </cmz-tooltip>
          <cmz-tooltip :content="i18n.t('taskPill.clear')">
            <button class="row-btn" :aria-label="i18n.t('taskPill.clear')" @click="emit('clear')">
              <X :size="14" />
            </button>
          </cmz-tooltip>
        </template>
      </div>
    </div>
  </div>
</template>

<style scoped>
.task-row {
  border-radius: var(--sl-radius-md);
  transition: background-color var(--sl-transition-fast);
}

.task-row:hover {
  background: var(--sl-bg-secondary);
}

.row-main {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 8px;
}

.row-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  border-radius: 50%;
  flex-shrink: 0;
  background: var(--sl-primary-bg);
  color: var(--sl-primary-dark);
}

/* 灰色圆底用浅灰着色（和其他状态的 8%~12% 着色同一种做法），图标在三级和次要文字色之间取色，
   图标和圆底的对比度约 4:1 */
.state-waiting .row-icon,
.state-cancelled .row-icon {
  background: color-mix(in srgb, var(--sl-text-tertiary) 11%, transparent);
  color: color-mix(in srgb, var(--sl-text-secondary) 33%, var(--sl-text-tertiary));
}

/* 成功色本身太浅，图标和圆底只有约 2:1，稍微压暗到约 3.4:1 */
.state-completed .row-icon {
  background: var(--sl-success-bg);
  color: color-mix(in srgb, var(--sl-success) 78%, black);
}

.state-failed .row-icon {
  background: var(--sl-error-bg);
  color: var(--sl-error);
}

.row-body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

/* 提示组件外面包的是 inline-flex 的 span，要撑满一行，文件名过长时才会显示省略号 */
.row-name-tip {
  display: flex;
  min-width: 0;
}

.row-name {
  flex: 1;
  min-width: 0;
  font-size: var(--sl-font-size-sm);
  font-weight: 500;
  color: var(--sl-text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  line-height: 1.4;
}

.state-cancelled .row-name {
  color: var(--sl-text-tertiary);
}

.row-status {
  font-size: var(--sl-font-size-xs);
  color: var(--sl-text-tertiary);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  line-height: 1.4;
}

.state-failed .row-status {
  color: var(--sl-error);
}

.row-segments {
  height: 4px;
}

.row-bar {
  position: relative;
  height: 4px;
  border-radius: 2px;
  background: var(--sl-border-light);
  overflow: hidden;
}

.row-bar-fill {
  height: 100%;
  border-radius: 2px;
  background: var(--sl-primary);
  transition: width 0.6s ease;
}

/* 用 transform 移动（不改 left）：只在合成层上平移，不用每帧重绘圆角裁剪的边缘，
   避免 WebKit 在进度条左端留下没擦掉的像素 */
.row-bar.indeterminate .row-bar-fill {
  position: absolute;
  top: 0;
  left: 0;
  width: 30%;
  will-change: transform;
  animation: row-bar-slide 1.4s ease-in-out infinite;
}

/* 宽度是进度条的 30%，-100% 到 333% 正好从左外滑到右外 */
@keyframes row-bar-slide {
  0% {
    transform: translateX(-100%);
  }
  100% {
    transform: translateX(334%);
  }
}

.row-actions {
  display: flex;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}

.row-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 26px;
  height: 26px;
  padding: 0 6px;
  border: none;
  border-radius: var(--sl-radius-sm);
  background: transparent;
  color: var(--sl-text-tertiary);
  cursor: pointer;
  font-family: inherit;
  font-size: var(--sl-font-size-xs);
  transition:
    background-color var(--sl-transition-fast),
    color var(--sl-transition-fast);
}

.row-btn:hover {
  background: var(--sl-primary-bg);
  color: var(--sl-primary);
}

.row-btn-cancel:hover {
  background: var(--sl-error-bg);
  color: var(--sl-error);
}
</style>
