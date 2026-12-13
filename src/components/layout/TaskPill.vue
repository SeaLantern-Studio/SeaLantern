<script setup lang="ts">
/**
 * TaskPill —— 顶栏状态指示器 + 任务球，双态
 *
 * 复用顶栏 .header-status 位置：
 * - 没活儿的时候：绿点脉冲 + "SeaLantern"，跟原来状态指示器一个样
 * - 来活儿了：变形进度球，SVG 主题色环形进度条裹着胶囊，左小胶囊放图标和百分比，右边放文件名
 *
 * 有多个任务时，任务球显示最新的在下载的那个；没有进行中的任务时显示最近结束的结果。
 * 有失败的任务没看过、别的还在下时，右上角加红点。点一下展开任务列表面板。
 */
import { ref, reactive, computed, watch, nextTick, onMounted, onUnmounted } from "vue";
import { useRouter } from "vue-router";
import { Download, Check, AlertCircle, Clock, Ban, ExternalLink } from "lucide-vue-next";
import { useDownloadStore, isFailedEntry, isWaitingEntry } from "@stores/downloadStore";
import DownloadTaskRow from "@components/layout/DownloadTaskRow.vue";
import { useToast } from "cmzya-modern-ui";
import { systemApi } from "@api/system";
import { i18n } from "@language";
import { handleError } from "@utils/errorHandler";

const store = useDownloadStore();
const toast = useToast();
const router = useRouter();

// 胶囊根元素，含面板，量尺寸给 SVG 进度环用，也用来判断点击是不是在外面
const rootRef = ref<HTMLElement>();
// 文件名容器，用来检测要不要 marquee 滚
const nameWrapRef = ref<HTMLElement>();
const needsMarquee = ref(false);

/** 任务球显示的任务：进行中的优先，否则是还没收起的结束结果 */
const shown = computed(() => store.focusTask ?? store.resultTask);
const hasTask = computed(() => !!shown.value);
/** 空闲时列表里还有任务，也能点开面板 */
const idleClickable = computed(() => !hasTask.value && store.tasks.length > 0);

type PillState = "waiting" | "downloading" | "unknown" | "completed" | "error" | "cancelled";
const pillState = computed<PillState>(() => {
  const t = shown.value;
  if (!t) return "downloading";
  if (!t.is_finished) {
    if (isWaitingEntry(t)) return "waiting";
    return t.total_size === 0 ? "unknown" : "downloading";
  }
  if (t.status === "Completed") return "completed";
  return isFailedEntry(t) ? "error" : "cancelled";
});

const showRedDot = computed(() => !!store.focusTask && store.hasUnseenFailure);

// 闲着的时候显示的品牌名
const appName = computed(() => i18n.t("common.app_name"));

// 胶囊的 class 绑定
const capsuleClass = computed(() => ({
  "has-task": hasTask.value,
  completed: hasTask.value && pillState.value === "completed",
  error: hasTask.value && pillState.value === "error",
  waiting: hasTask.value && pillState.value === "waiting",
  cancelled: hasTask.value && pillState.value === "cancelled",
  expanded: store.panelOpen,
}));

// SVG 进度环描边宽度
const STROKE_W = 2;
const ringSize = reactive({ w: 0, h: 0 });

// 显示用进度，rAF 缓动插值，避免 800ms 轮询跳变
const displayProgress = ref(0);
let progressRaf: number | null = null;

/** 用 rAF 把 displayProgress 从当前值缓动到目标值，duration 跟轮询间隔一致 */
function animateProgress(target: number) {
  if (progressRaf !== null) cancelAnimationFrame(progressRaf);
  const start = displayProgress.value;
  const startTime = performance.now();
  const duration = 800;
  const step = (now: number) => {
    const t = Math.min(1, (now - startTime) / duration);
    // easeOutQuad，开头快后面慢
    const eased = 1 - (1 - t) * (1 - t);
    displayProgress.value = start + (target - start) * eased;
    if (t < 1) {
      progressRaf = requestAnimationFrame(step);
    } else {
      progressRaf = null;
    }
  };
  progressRaf = requestAnimationFrame(step);
}

/** 目标进度：完成是 100，等待中是 0 */
const targetProgress = computed(() => {
  const t = shown.value;
  if (!t) return 0;
  if (pillState.value === "completed") return 100;
  if (pillState.value === "waiting") return 0;
  return t.progress;
});

// SVG 圆角矩形的周长，dasharray 用
const ringRadius = computed(() => Math.max(0, (ringSize.h - STROKE_W) / 2));
const perimeter = computed(() => {
  const w = Math.max(0, ringSize.w - STROKE_W);
  const h = Math.max(0, ringSize.h - STROKE_W);
  const r = Math.min(ringRadius.value, w / 2, h / 2);
  return 2 * (w - 2 * r) + 2 * (h - 2 * r) + 2 * Math.PI * r;
});

// 进度映射到 stroke 偏移量，用 displayProgress 做平滑
const dashOffset = computed(() => {
  const p = perimeter.value;
  if (p === 0) return 0;
  const prog = Math.min(100, Math.max(0, displayProgress.value));
  return p * (1 - prog / 100);
});

// 完成/出错时改成实心描边，不然 dash 浮点缝隙看着膈应
const isSolidRing = computed(() => ["completed", "error", "cancelled"].includes(pillState.value));

const ringColor = computed(() => {
  if (pillState.value === "error") return "var(--sl-error)";
  if (pillState.value === "cancelled") return "var(--sl-text-tertiary)";
  if (pillState.value === "completed") return "var(--sl-success)";
  return "var(--sl-primary)";
});

// 状态图标：下载中是下载图标，等待中是时钟，完成是 ✓，出错是 ⚠
const statusIcon = computed(
  () =>
    ({
      waiting: Clock,
      downloading: Download,
      unknown: Download,
      completed: Check,
      error: AlertCircle,
      cancelled: Ban,
    })[pillState.value],
);

/** 百分比：等待中、大小未知、已取消和失败时不显示 */
const showPercent = computed(
  () => !["waiting", "unknown", "cancelled", "error"].includes(pillState.value),
);

// 胶囊右边显示的文本
const displayName = computed(() => {
  return shown.value?.filename || i18n.t("download-file.downloading");
});

const hasFinished = computed(() => store.tasks.some((t) => t.is_finished));

/** 点一下开/关面板 */
function togglePanel() {
  if (store.panelOpen) {
    store.setPanelOpen(false);
    return;
  }
  store.setPanelOpen(true);
}

/** 清除任务；出错时弹提示（任务已经不在的 store 当清除成功） */
async function clearTasks(id?: string) {
  try {
    if (id) await store.clearEntry(id);
    else await store.clearFinished();
  } catch (e) {
    toast.error(handleError(e));
  }
}

/** 打开保存路径所在的文件夹 */
async function openFolder(path: string) {
  try {
    const dir = path.replace(/[\\/][^\\/]+$/, "");
    if (dir) await systemApi.openFolder(dir);
  } catch (e) {
    toast.error(handleError(e));
  }
}

/** 关面板，跳转到下载页 */
function gotoDownloadPage() {
  store.setPanelOpen(false);
  router.push("/download");
}

/** 点面板外面时收起，document 级 mousedown 监听 */
function onDocMouseDown(e: MouseEvent) {
  if (!store.panelOpen) return;
  if (rootRef.value && !rootRef.value.contains(e.target as Node)) {
    store.setPanelOpen(false);
  }
}

/** 检测文件名溢没溢出，溢出了就开 marquee 滚动，顺便设滚动距离 */
function checkMarquee() {
  const wrap = nameWrapRef.value;
  if (!wrap) return;
  const span = wrap.querySelector(".task-name") as HTMLElement | null;
  if (!span) return;
  const overflow = span.scrollWidth - wrap.clientWidth;
  if (overflow > 2) {
    needsMarquee.value = true;
    span.style.setProperty("--marquee-distance", `-${overflow}px`);
  } else {
    needsMarquee.value = false;
  }
}

/** ResizeObserver 实例，盯着胶囊尺寸变没变，变了就同步 SVG 进度环 */
let roCapsule: ResizeObserver | null = null;

/** 量一下胶囊实际尺寸，更新 ringSize，驱动 SVG 进度环重绘 */
function measureCapsule() {
  if (rootRef.value) {
    ringSize.w = rootRef.value.offsetWidth;
    ringSize.h = rootRef.value.offsetHeight;
  }
}

/** 绑定 ResizeObserver 到 rootRef */
function bindObserver() {
  roCapsule?.disconnect();
  roCapsule = null;
  if (rootRef.value) {
    roCapsule = new ResizeObserver(measureCapsule);
    roCapsule.observe(rootRef.value);
    measureCapsule();
  }
}

onMounted(() => {
  document.addEventListener("mousedown", onDocMouseDown);
  // 胶囊始终渲染，直接绑
  nextTick(() => {
    bindObserver();
    checkMarquee();
  });
});

onUnmounted(() => {
  roCapsule?.disconnect();
  if (progressRaf !== null) cancelAnimationFrame(progressRaf);
  document.removeEventListener("mousedown", onDocMouseDown);
});

// 进度变了，缓动到目标值
watch(targetProgress, (v) => animateProgress(v));

// 换了显示的任务，或者结束了，直接跳到目标值，不缓动
watch(
  () => `${shown.value?.id}:${pillState.value}`,
  () => {
    if (progressRaf !== null) cancelAnimationFrame(progressRaf);
    displayProgress.value = targetProgress.value;
    nextTick(() => {
      bindObserver();
      measureCapsule();
      checkMarquee();
    });
  },
);

// 文件名、百分比位数变了，重测
watch(
  () => `${displayName.value}:${Math.round(targetProgress.value)}:${showPercent.value}`,
  () =>
    nextTick(() => {
      measureCapsule();
      checkMarquee();
    }),
);

// 面板开/关，只重测 marquee
watch(
  () => store.panelOpen,
  () => nextTick(checkMarquee),
);
</script>

<template>
  <!-- 胶囊根元素，始终渲染，没活儿是状态指示器，来活儿了变进度球 -->
  <div ref="rootRef" class="task-capsule" :class="capsuleClass">
    <!-- SVG 进度环，只有任务态才画，裹着整个胶囊外轮廓 -->
    <svg
      v-if="hasTask"
      class="progress-ring"
      :class="{ indeterminate: pillState === 'unknown' }"
      :width="ringSize.w"
      :height="ringSize.h"
      aria-hidden="true"
    >
      <rect
        :x="STROKE_W / 2"
        :y="STROKE_W / 2"
        :width="Math.max(0, ringSize.w - STROKE_W)"
        :height="Math.max(0, ringSize.h - STROKE_W)"
        :rx="ringRadius"
        :ry="ringRadius"
        fill="none"
        :stroke="ringColor"
        :stroke-width="STROKE_W"
        :stroke-dasharray="
          isSolidRing
            ? undefined
            : pillState === 'unknown'
              ? `${perimeter * 0.25} ${perimeter * 0.75}`
              : perimeter
        "
        :stroke-dashoffset="isSolidRing ? 0 : pillState === 'unknown' ? undefined : dashOffset"
        :style="{ '--ring-perimeter': `${perimeter}px` }"
        stroke-linecap="round"
      />
    </svg>

    <!-- 有任务没看过就失败了、别的还在下：红点 -->
    <span v-if="hasTask && showRedDot" class="failure-dot" aria-hidden="true"></span>

    <!-- 没活儿：绿点脉冲 + SeaLantern；列表里还有任务时可以点开面板 -->
    <component
      :is="idleClickable ? 'button' : 'div'"
      v-if="!hasTask"
      class="capsule-idle"
      :class="{ clickable: idleClickable }"
      @click="idleClickable && togglePanel()"
    >
      <span class="status-dot"></span>
      <span class="status-text">{{ appName }}</span>
    </component>

    <!-- 来活儿了：左小胶囊放图标和百分比，右边放文件名 -->
    <button v-else class="capsule-task" :aria-expanded="store.panelOpen" @click="togglePanel">
      <div class="task-badge">
        <component :is="statusIcon" :size="12" class="badge-icon" :stroke-width="2.2" />
        <span v-if="showPercent" class="badge-percent">{{ Math.round(displayProgress) }}%</span>
        <span v-else-if="pillState === 'cancelled'" class="badge-percent">
          {{ i18n.t("taskPill.cancelledStatus") }}
        </span>
        <span v-else-if="pillState === 'error'" class="badge-percent">
          {{ i18n.t("taskPill.failedShort") }}
        </span>
      </div>
      <div ref="nameWrapRef" class="task-name-wrap">
        <span class="task-name" :class="{ marquee: needsMarquee }">{{ displayName }}</span>
      </div>
    </button>

    <!-- 任务列表面板，从胶囊底下 absolute 浮出来 -->
    <Transition name="pill-expand">
      <div v-if="store.panelOpen && store.tasks.length > 0" class="pill-panel">
        <div class="panel-head">
          <span class="panel-title">{{ i18n.t("taskPill.title") }}</span>
          <button v-if="hasFinished" class="panel-link" @click="clearTasks()">
            {{ i18n.t("taskPill.clearFinished") }}
          </button>
        </div>

        <div class="panel-list">
          <DownloadTaskRow
            v-for="task in store.tasks"
            :key="task.id"
            :task="task"
            @cancel="store.cancelEntry(task.id)"
            @clear="clearTasks(task.id)"
            @open-folder="openFolder(task.save_path)"
          />
        </div>

        <div class="panel-actions">
          <button class="pill-btn" @click="gotoDownloadPage">
            <ExternalLink :size="14" class="btn-icon" />
            <span>{{ i18n.t("taskPill.gotoDownload") }}</span>
          </button>
        </div>
      </div>
    </Transition>
  </div>
</template>

<style scoped>
/* ===================== 胶囊本体，复用 .header-status 样式 =====================
   始终渲染，没活儿是状态指示器，来活儿了变进度球
   32px 高、full 圆角、白底、细边框、轻阴影，跟顶栏其他控件视觉一致 */
.task-capsule {
  position: relative;
  display: flex;
  align-items: center;
  height: 32px;
  background: var(--sl-surface);
  border: 1px solid var(--sl-border-light);
  border-radius: var(--sl-radius-full);
  box-shadow: var(--sl-shadow-sm);
  -webkit-app-region: no-drag;
  cursor: default;
  user-select: none;
  -webkit-user-select: none;
  flex-shrink: 0;
  z-index: 200;
  transition:
    border-color var(--sl-transition-normal),
    box-shadow var(--sl-transition-normal);
}

/* 任务态：border 撅掉用 SVG 进度环代替，阴影加强 */
.task-capsule.has-task {
  border-color: transparent;
  box-shadow: var(--sl-shadow-md);
  cursor: pointer;
}

/* 胶囊始终保持 full 圆角，面板跟胶囊之间留 6px 间距 */

/* SVG 进度环，绝对贴合整个胶囊外轮廓 */
.progress-ring {
  position: absolute;
  top: -1px; /* 补偿原 border 的 1px，让描边贴在原 border 位置 */
  left: -1px;
  pointer-events: none;
  z-index: 2;
  transition: stroke var(--sl-transition-fast);
}

/* 文件大小未知：一小段描边绕着胶囊跑 */
.progress-ring.indeterminate rect {
  animation: ring-run 1.6s linear infinite;
}

@keyframes ring-run {
  from {
    stroke-dashoffset: 0;
  }
  to {
    stroke-dashoffset: calc(-1 * var(--ring-perimeter, 0px));
  }
}

/* 有失败没看过：右上角红点 */
.failure-dot {
  position: absolute;
  top: -2px;
  right: 2px;
  width: 9px;
  height: 9px;
  border-radius: 50%;
  background: var(--sl-error);
  border: 2px solid var(--sl-surface);
  z-index: 3;
  pointer-events: none;
}

/* ===================== 没活儿：绿点 + SeaLantern ===================== */
.capsule-idle {
  display: flex;
  align-items: center;
  gap: var(--sl-space-xs);
  padding: 0 12px;
  height: 100%;
}

button.capsule-idle {
  background: transparent;
  border: none;
  font-family: inherit;
  color: inherit;
  border-radius: var(--sl-radius-full);
}

.capsule-idle.clickable {
  cursor: pointer;
}

.status-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--sl-primary);
  flex-shrink: 0;
  animation: dot-pulse 2s ease-in-out infinite;
}

@keyframes dot-pulse {
  0%,
  100% {
    opacity: 1;
    box-shadow: 0 0 0 0 color-mix(in srgb, var(--sl-primary) 40%, transparent);
  }
  50% {
    opacity: 0.85;
    box-shadow: 0 0 0 4px color-mix(in srgb, var(--sl-primary) 0%, transparent);
  }
}

.status-text {
  font-size: var(--sl-font-size-sm);
  color: var(--sl-text-primary);
  font-weight: 500;
  white-space: nowrap;
}

/* ===================== 来活儿了：图标+% + 文件名 ===================== */
.capsule-task {
  position: relative;
  z-index: 1;
  display: flex;
  align-items: center;
  gap: var(--sl-space-xs);
  padding: 2px 12px 2px 4px;
  height: 100%;
  background: transparent;
  border: none;
  cursor: pointer;
  min-width: 0;
  max-width: 320px;
  box-sizing: border-box;
  color: inherit;
  font-family: inherit;
  border-radius: var(--sl-radius-full);
}

.capsule-task:focus-visible {
  outline: 2px solid var(--sl-primary);
  outline-offset: 2px;
}

/* 左侧小胶囊，主题色浅调底，深色调图标和百分比 */
.task-badge {
  display: flex;
  align-items: center;
  gap: 3px;
  height: 24px;
  padding: 0 8px;
  background: var(--sl-primary-bg);
  border-radius: var(--sl-radius-full);
  color: var(--sl-primary-dark);
  font-size: var(--sl-font-size-xs);
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  flex-shrink: 0;
}

.badge-icon {
  flex-shrink: 0;
}

.task-capsule.completed .task-badge {
  background: var(--sl-success-bg);
  color: var(--sl-success);
}

.task-capsule.error .task-badge {
  background: var(--sl-error-bg);
  color: var(--sl-error);
}

.task-capsule.waiting .task-badge {
  background: var(--sl-bg-secondary);
  color: var(--sl-text-tertiary);
  padding: 0 6px;
}

/* 已取消：和面板里已取消的行同一套灰（圆底 11% 着色，图标在三级和次要文字色之间） */
.task-capsule.cancelled .task-badge {
  background: color-mix(in srgb, var(--sl-text-tertiary) 11%, transparent);
  color: color-mix(in srgb, var(--sl-text-secondary) 33%, var(--sl-text-tertiary));
}

.task-capsule.cancelled .task-name {
  color: var(--sl-text-secondary);
}

/* 右边文件名，溢出了就 marquee 滚 */
.task-name-wrap {
  overflow: hidden;
  flex: 1;
  min-width: 0;
  max-width: 200px;
}

.task-name {
  display: inline-block;
  white-space: nowrap;
  font-size: var(--sl-font-size-sm);
  color: var(--sl-text-primary);
  font-weight: 500;
}

.task-name.marquee {
  animation: marquee-scroll 7s ease-in-out infinite;
}

@keyframes marquee-scroll {
  0%,
  18% {
    transform: translateX(0);
  }
  82%,
  100% {
    transform: translateX(var(--marquee-distance, 0));
  }
}

/* ===================== 详情面板，从胶囊底下 absolute 浮出来 ===================== */
.pill-panel {
  position: absolute;
  top: 100%;
  right: 0;
  margin-top: 6px;
  width: 380px;
  padding: var(--sl-space-md) var(--sl-space-md) var(--sl-space-md);
  /* 胶囊有任务时是 pointer，面板里不能点的地方不继承它 */
  cursor: default;
  box-sizing: border-box;
  background: var(--sl-surface);
  border-radius: var(--sl-radius-lg);
  box-shadow: 0 8px 28px rgba(0, 0, 0, 0.12);
  z-index: 1;
}

/* 高级材质下浮层换近实底(--sl-acrylic-bg-strong),
   否则会继承全局 --sl-surface(材质下仅 0.45)导致面板透底、字发灰 */
[data-acrylic="on"] .pill-panel {
  background: var(--sl-acrylic-bg-strong);
  backdrop-filter: blur(var(--sl-acrylic-blur)) saturate(var(--sl-saturate-normal));
  -webkit-backdrop-filter: blur(var(--sl-acrylic-blur)) saturate(var(--sl-saturate-normal));
}

[data-acrylic="off"] .pill-panel {
  backdrop-filter: none;
  -webkit-backdrop-filter: none;
}

[data-theme="dark"] .pill-panel {
  box-shadow: 0 8px 28px rgba(0, 0, 0, 0.5);
}

.panel-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 8px 8px;
  margin-bottom: 4px;
  border-bottom: 1px solid var(--sl-border-light);
}

.panel-title {
  font-size: var(--sl-font-size-base);
  font-weight: 600;
  color: var(--sl-text-primary);
  line-height: 1.5;
}

.panel-link {
  border: none;
  background: transparent;
  padding: 2px 4px;
  font-family: inherit;
  font-size: var(--sl-font-size-xs);
  color: var(--sl-text-secondary);
  cursor: pointer;
  border-radius: var(--sl-radius-sm);
}

.panel-link:hover {
  color: var(--sl-primary);
}

/* 约 5 行高，多了滚动 */
.panel-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
  max-height: 300px;
  overflow-y: auto;
  margin-bottom: var(--sl-space-sm);
}

.panel-actions {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sl-space-sm);
  padding-top: var(--sl-space-md);
  border-top: 1px solid var(--sl-border-light);
}

.pill-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 7px 14px;
  font-size: var(--sl-font-size-sm);
  color: var(--sl-text-secondary);
  background: var(--sl-bg-secondary);
  border: 1px solid var(--sl-border-light);
  border-radius: var(--sl-radius-md);
  cursor: pointer;
  transition:
    background-color var(--sl-transition-fast),
    color var(--sl-transition-fast),
    border-color var(--sl-transition-fast);
  font-family: inherit;
  line-height: 1.4;
}

.btn-icon {
  flex-shrink: 0;
  width: 15px;
  height: 15px;
  color: inherit;
}

.pill-btn:hover {
  background: var(--sl-primary-bg);
  color: var(--sl-primary);
  border-color: var(--sl-primary-border);
}

/* 面板开/关过渡 */
.pill-expand-enter-active,
.pill-expand-leave-active {
  transition:
    transform 0.25s cubic-bezier(0.4, 0, 0.2, 1),
    opacity 0.2s ease;
  transform-origin: top right;
  overflow: hidden;
}

.pill-expand-enter-from,
.pill-expand-leave-to {
  transform: scaleY(0.7) translateY(-8px);
  opacity: 0;
}

.pill-expand-enter-to,
.pill-expand-leave-from {
  transform: scaleY(1) translateY(0);
  opacity: 1;
}
</style>
