<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, useTemplateRef, watch } from "vue";
import { ChevronDown } from "lucide-vue-next";
import type { ConsoleLogStyle } from "@api/settings";
import ConsoleLogChunk from "@components/console/ConsoleLogChunk.vue";
import { chunkLines, type ConsoleLine, type LogChunk } from "@components/console/logLine";
import { useGradualStyle } from "@components/console/useGradualStyle";
import { useSearchHighlight } from "@components/console/useSearchHighlight";
import { i18n } from "@language";

const props = defineProps<{
  lines: ConsoleLine[];
  logStyle: ConsoleLogStyle;
  /** 每行左边显示后端的日志编号。 */
  showLineNumber: boolean;
  placeholder: string;
  /** 要高亮的搜索关键字。 */
  query: string;
  /** 搜索停在哪一行。 */
  currentMatch: number | null;
}>();

const emit = defineEmits<{
  /** 点了日志区（不是在选文字）。 */
  (e: "activate"): void;
}>();

let lastChunks: LogChunk[] = [];
const chunks = computed(() => (lastChunks = chunkLines(props.lines, lastChunks)));

/** 编号栏按最大的编号留宽度；编号递增，最后一行的最大。 */
const lineNumberWidth = computed(() => {
  const last = props.lines.findLast((line) => line.sequence !== undefined)?.sequence ?? 0;
  return `${String(last).length}ch`;
});

/** 离底部不到这么多像素就算在底部。 */
const BOTTOM_TOLERANCE = 30;

const bodyRef = useTemplateRef<HTMLElement>("body");
const contentRef = useTemplateRef<HTMLElement>("content");
const { styleOf, reprioritize } = useGradualStyle(() => props.logStyle, bodyRef, contentRef);
const repaintSearch = useSearchHighlight(
  () => props.query,
  () => props.currentMatch,
  bodyRef,
  contentRef,
);
/** 停在底部时，新日志进来自动往下滚。 */
const pinned = ref(true);
let lastScrollTop = 0;

function isAtBottom(body: HTMLElement): boolean {
  return body.scrollHeight - body.scrollTop - body.clientHeight < BOTTOM_TOLERANCE;
}

function scrollToBottom(behavior: "instant" | "smooth" = "instant") {
  pinned.value = true;
  const body = bodyRef.value;
  body?.scrollTo({ top: body.scrollHeight, behavior });
}

/** 滚轮、触摸、按键停下后，惯性和平滑滚动还会持续一小会儿。 */
const USER_SCROLL_MS = 300;
let lastUserInput = -Infinity;
let pointerHeld = false;

function onUserInput() {
  lastUserInput = performance.now();
}

// 往上滚马上离开底部，不等 scroll 事件：它晚一帧才来，这期间来了新日志会把人拉回底部
function onWheel(event: WheelEvent) {
  onUserInput();
  if (event.deltaY < 0 && (bodyRef.value?.scrollTop ?? 0) > 0) pinned.value = false;
}

// 拖滚动条、拖选文字时滚动。有的浏览器松开滚动条不发 pointerup，靠下一次移动时没有按键来判断
function onPointer(event: PointerEvent) {
  pointerHeld = event.type === "pointerdown" || (pointerHeld && event.buttons !== 0);
}

function onScroll() {
  reprioritize();
  repaintSearch();
  const body = bodyRef.value;
  if (!body) return;
  // 内容高度变化时浏览器也会改滚动位置，用户自己往上滚的才算离开底部
  const userActive = pointerHeld || performance.now() - lastUserInput < USER_SCROLL_MS;
  if (userActive && body.scrollTop < lastScrollTop) {
    pinned.value = false;
  } else if (isAtBottom(body)) {
    pinned.value = true;
  }
  lastScrollTop = body.scrollTop;
}

watch(
  () => props.lines,
  (lines, previous) => {
    const last = lines.at(-1);
    const sentCommand = last?.type === "input" && last !== previous.at(-1);
    if (pinned.value || sentCommand || lines.length === 0) scrollToBottom();
  },
  { flush: "post" },
);

// 屏幕外的块高度是估算的，滚过去画出来以后才准。换内容后等它画完再贴一次底：
// 不能只靠下面的 ResizeObserver，最终高度和换之前一样时它不会通知
let settleFrame = 0;

function settleAtBottom() {
  if (settleFrame !== 0) return;
  settleFrame = requestAnimationFrame(() => {
    settleFrame = requestAnimationFrame(() => {
      settleFrame = 0;
      if (pinned.value) scrollToBottom();
    });
  });
}

watch(
  [() => props.lines, () => props.logStyle, () => props.showLineNumber],
  () => {
    settleAtBottom();
    repaintSearch();
  },
  { flush: "post" },
);

// 窗口大小、字号变化时也留在底部
const observer = new ResizeObserver(() => {
  if (pinned.value) scrollToBottom();
});

onMounted(() => {
  if (bodyRef.value) observer.observe(bodyRef.value);
  if (contentRef.value) observer.observe(contentRef.value);
});

onUnmounted(() => {
  observer.disconnect();
  cancelAnimationFrame(settleFrame);
  cancelAnimationFrame(revealFrame);
});

function onClick() {
  if (!window.getSelection()?.toString()) emit("activate");
}

let revealFrame = 0;

/** 把一行滚到中间。 */
function revealLine(id: number) {
  cancelAnimationFrame(revealFrame);
  const center = () => {
    const body = bodyRef.value;
    const line = contentRef.value?.querySelector(`[data-line="${id}"]`);
    if (!body || !line) return;
    const offset = line.getBoundingClientRect().top - body.getBoundingClientRect().top;
    body.scrollTo({ top: body.scrollTop + offset - body.clientHeight / 2, behavior: "instant" });
    pinned.value = isAtBottom(body);
  };
  center();
  // 滚过去以后附近的块才画出来，高度和估算的不一样，画完再对准一次
  revealFrame = requestAnimationFrame(() => {
    revealFrame = requestAnimationFrame(center);
  });
}

defineExpose({ scrollToBottom, revealLine });
</script>

<template>
  <div
    class="console-log"
    :class="{ 'console-log--numbered': showLineNumber }"
    :style="{ '--line-number-width': lineNumberWidth }"
  >
    <div
      ref="body"
      class="console-log-body"
      tabindex="-1"
      @scroll.passive="onScroll"
      @wheel.passive="onWheel"
      @touchmove.passive="onUserInput"
      @keydown="onUserInput"
      @pointerdown.passive="onPointer"
      @pointermove.passive="onPointer"
      @pointerup.passive="onPointer"
      @click="onClick"
    >
      <div ref="content">
        <ConsoleLogChunk
          v-for="chunk in chunks"
          :key="chunk.key"
          :lines="chunk.lines"
          :data-chunk="chunk.key"
          :log-style="styleOf(chunk.key)"
        />
      </div>
      <div v-if="placeholder" class="console-log-placeholder">{{ placeholder }}</div>
    </div>
    <button
      v-if="!pinned && lines.length > 0"
      type="button"
      class="console-back-to-bottom"
      @click="scrollToBottom('smooth')"
    >
      <ChevronDown :size="14" />
      {{ i18n.t("console.back_to_bottom") }}
    </button>
  </div>
</template>
