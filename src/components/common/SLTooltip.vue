<script setup lang="ts">
/**
 * 可以和箭头不对齐的悬停提示：外观同 cmz-tooltip，箭头始终指着触发元素的中心，
 * 提示框本身按 align 摆放。触发元素靠右边缘时用 align="end"，提示框往左展开，
 * 不会因为右侧空间不够被挤成一条窄列。
 *
 * 内容为空时不显示，可以只在需要时才有提示（比如操作失败的原因）；
 * 鼠标停在上面或焦点在里面时内容才出现，直接显示出来，不用移开再移回来。
 */
import { nextTick, onUnmounted, ref, useId, watch } from "vue";

const props = withDefaults(
  defineProps<{
    content: string;
    placement?: "top" | "bottom";
    align?: "start" | "center" | "end";
  }>(),
  { placement: "top", align: "center" },
);

const MARGIN = 8;
const GAP = 8;
/** 箭头离提示框边缘至少留这么多，不压到圆角上。 */
const ARROW_INSET = 14;

const id = `sl-tooltip-${useId()}`;
const visible = ref(false);
const side = ref(props.placement);
const triggerRef = ref<HTMLElement>();
const contentRef = ref<HTMLElement>();
const style = ref<Record<string, string>>({ visibility: "hidden" });

function position() {
  const trigger = triggerRef.value?.getBoundingClientRect();
  const box = contentRef.value?.getBoundingClientRect();
  if (!trigger || !box) return;
  const center = trigger.left + trigger.width / 2;

  let left =
    props.align === "start"
      ? trigger.left
      : props.align === "end"
        ? trigger.right - box.width
        : center - box.width / 2;
  left = Math.min(Math.max(left, MARGIN), window.innerWidth - box.width - MARGIN);

  const roomAbove = trigger.top - GAP - box.height >= MARGIN;
  const roomBelow = trigger.bottom + GAP + box.height <= window.innerHeight - MARGIN;
  side.value =
    props.placement === "top"
      ? roomAbove || !roomBelow
        ? "top"
        : "bottom"
      : roomBelow || !roomAbove
        ? "bottom"
        : "top";
  const top = side.value === "top" ? trigger.top - GAP - box.height : trigger.bottom + GAP;

  const arrow = Math.min(Math.max(center - left, ARROW_INSET), box.width - ARROW_INSET);
  style.value = { left: `${left}px`, top: `${top}px`, "--sl-tooltip-arrow": `${arrow}px` };
}

let hideTimer: ReturnType<typeof setTimeout> | undefined;
/** 鼠标在上面、焦点在里面。 */
let hovered = false;
let focused = false;

async function show() {
  clearTimeout(hideTimer);
  if (visible.value || !props.content) return;
  style.value = { visibility: "hidden" };
  visible.value = true;
  await nextTick();
  position();
  window.addEventListener("scroll", position, true);
  window.addEventListener("resize", position);
}

function hide() {
  clearTimeout(hideTimer);
  hideTimer = setTimeout(() => {
    visible.value = false;
    removeListeners();
  }, 80);
}

function onEnter(event: Event) {
  if (event.type === "mouseenter") hovered = true;
  else focused = true;
  void show();
}

function onLeave(event: Event) {
  if (event.type === "mouseleave") hovered = false;
  else focused = false;
  hide();
}

watch(
  () => props.content,
  async (content) => {
    if (!content) {
      visible.value = false;
      removeListeners();
    } else if (visible.value) {
      // 内容变了，尺寸跟着变
      await nextTick();
      position();
    } else if (hovered || focused) {
      void show();
    }
  },
);

function removeListeners() {
  window.removeEventListener("scroll", position, true);
  window.removeEventListener("resize", position);
}

onUnmounted(() => {
  clearTimeout(hideTimer);
  removeListeners();
});
</script>

<template>
  <span
    ref="triggerRef"
    class="sl-tooltip"
    :aria-describedby="visible ? id : undefined"
    @mouseenter="onEnter"
    @mouseleave="onLeave"
    @focusin="onEnter"
    @focusout="onLeave"
  >
    <slot />
    <Teleport to="body">
      <Transition name="sl-tooltip-fade">
        <span
          v-if="visible"
          :id="id"
          ref="contentRef"
          role="tooltip"
          class="sl-tooltip-content"
          :class="`is-${side}`"
          :style="style"
        >
          {{ content }}
        </span>
      </Transition>
    </Teleport>
  </span>
</template>

<style>
/* 外观和 cmz-tooltip 一致；材质开启时的底色和噪声在 cmz-fallback.css 里和 cmz-tooltip 一起设置 */
.sl-tooltip {
  position: relative;
  display: inline-flex;
  align-items: center;
}

.sl-tooltip-content {
  --sl-tooltip-arrow: 50%;
  position: fixed;
  width: max-content;
  max-width: min(360px, calc(100vw - 16px));
  padding: 8px 12px;
  border: 1px solid var(--cmz-acrylic-border, rgba(255, 255, 255, 0.35));
  border-radius: var(--cmz-radius-md, 10px);
  background: var(--cmz-acrylic-bg, rgba(255, 255, 255, 0.55));
  backdrop-filter: blur(var(--cmz-acrylic-blur, 24px)) saturate(var(--cmz-acrylic-saturate, 180%));
  -webkit-backdrop-filter: blur(var(--cmz-acrylic-blur, 24px))
    saturate(var(--cmz-acrylic-saturate, 180%));
  box-shadow: var(--cmz-shadow-md, 0 4px 12px rgba(0, 0, 0, 0.06));
  font-size: 12px;
  line-height: 1.45;
  color: var(--cmz-text-primary, #0f172a);
  white-space: normal;
  word-break: break-word;
  z-index: var(--cmz-z-tooltip, 9999);
  pointer-events: none;
}

.sl-tooltip-content::before,
.sl-tooltip-content::after {
  content: "";
  position: absolute;
  left: var(--sl-tooltip-arrow);
  border-style: solid;
  transform: translateX(-50%);
}

.sl-tooltip-content::after {
  border-width: 5px;
}

.sl-tooltip-content::before {
  border-width: 6px;
}

.sl-tooltip-content.is-bottom::after {
  bottom: 100%;
  border-color: transparent transparent var(--cmz-acrylic-bg, rgba(255, 255, 255, 0.55));
}

.sl-tooltip-content.is-bottom::before {
  bottom: calc(100% + 1px);
  border-color: transparent transparent var(--cmz-acrylic-border, rgba(255, 255, 255, 0.35));
}

.sl-tooltip-content.is-top::after {
  top: 100%;
  border-color: var(--cmz-acrylic-bg, rgba(255, 255, 255, 0.55)) transparent transparent;
}

.sl-tooltip-content.is-top::before {
  top: calc(100% + 1px);
  border-color: var(--cmz-acrylic-border, rgba(255, 255, 255, 0.35)) transparent transparent;
}

.sl-tooltip-fade-enter-active,
.sl-tooltip-fade-leave-active {
  transition:
    opacity var(--cmz-transition-fast, 0.15s ease),
    translate var(--cmz-transition-fast, 0.15s ease);
}

.sl-tooltip-fade-enter-from,
.sl-tooltip-fade-leave-to {
  opacity: 0;
}

.sl-tooltip-fade-enter-from.is-bottom,
.sl-tooltip-fade-leave-to.is-bottom {
  translate: 0 -4px;
}

.sl-tooltip-fade-enter-from.is-top,
.sl-tooltip-fade-leave-to.is-top {
  translate: 0 4px;
}
</style>
