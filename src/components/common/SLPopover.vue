<script setup lang="ts">
/**
 * 通用下拉面板：点击触发元素弹出任意内容，点外部或按 Esc 关闭。
 *
 * 面板挂到 body 上并用 fixed 定位，避免被滚动容器裁剪；空间不足时向上翻转。
 */
import { nextTick, onUnmounted, ref, watch } from "vue";

const props = withDefaults(
  defineProps<{
    align?: "start" | "end";
    offset?: number;
  }>(),
  { align: "start", offset: 6 },
);

const open = defineModel<boolean>("open", { default: false });

const triggerRef = ref<HTMLElement>();
const panelRef = ref<HTMLElement>();
const style = ref<Record<string, string>>({ visibility: "hidden" });

function position() {
  const trigger = triggerRef.value?.getBoundingClientRect();
  const panel = panelRef.value?.getBoundingClientRect();
  if (!trigger || !panel) return;
  const margin = 8;
  let left = props.align === "end" ? trigger.right - panel.width : trigger.left;
  left = Math.min(Math.max(left, margin), window.innerWidth - panel.width - margin);
  let top = trigger.bottom + props.offset;
  if (top + panel.height > window.innerHeight - margin && trigger.top > window.innerHeight - top) {
    top = Math.max(margin, trigger.top - props.offset - panel.height);
  }
  style.value = { top: `${top}px`, left: `${left}px`, visibility: "visible" };
}

function onPointerDown(event: PointerEvent) {
  const target = event.target as Node;
  if (triggerRef.value?.contains(target) || panelRef.value?.contains(target)) return;
  open.value = false;
}

function onKeydown(event: KeyboardEvent) {
  if (event.key === "Escape") open.value = false;
}

let observer: ResizeObserver | null = null;

watch(open, async (value) => {
  if (value) {
    style.value = { visibility: "hidden" };
    await nextTick();
    position();
    observer = new ResizeObserver(position);
    if (panelRef.value) observer.observe(panelRef.value);
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeydown);
    window.addEventListener("resize", position);
  } else {
    cleanup();
  }
});

function cleanup() {
  observer?.disconnect();
  observer = null;
  document.removeEventListener("pointerdown", onPointerDown, true);
  document.removeEventListener("keydown", onKeydown);
  window.removeEventListener("resize", position);
}

onUnmounted(cleanup);

function toggle() {
  open.value = !open.value;
}

defineExpose({ close: () => (open.value = false) });
</script>

<template>
  <div ref="triggerRef" class="sl-popover-trigger">
    <slot name="trigger" :open="open" :toggle="toggle" />
  </div>
  <Teleport to="body">
    <Transition name="sl-popover">
      <div v-if="open" ref="panelRef" class="sl-popover-panel" :style="style" role="dialog">
        <slot :close="() => (open = false)" />
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.sl-popover-trigger {
  display: inline-flex;
}

.sl-popover-panel {
  position: fixed;
  z-index: 9000;
  background: var(--sl-surface);
  border: 1px solid var(--sl-border);
  border-radius: var(--sl-radius-lg);
  box-shadow: var(--sl-shadow-lg);
  overflow: hidden;
}

/* 高级材质下 --sl-surface 是半透明的，浮层换近实底，和 SLMenuBase 一致 */
[data-acrylic="on"] .sl-popover-panel {
  background: var(--sl-acrylic-bg-strong);
  border-color: var(--sl-acrylic-border);
  backdrop-filter: blur(var(--sl-blur-xl, 32px)) saturate(var(--sl-saturate-normal, 180%));
  -webkit-backdrop-filter: blur(var(--sl-blur-xl, 32px)) saturate(var(--sl-saturate-normal, 180%));
}

.sl-popover-enter-active,
.sl-popover-leave-active {
  transition:
    opacity 0.14s ease,
    transform 0.14s ease;
}

.sl-popover-enter-from,
.sl-popover-leave-to {
  opacity: 0;
  transform: translateY(-4px);
}

@media (prefers-reduced-motion: reduce) {
  .sl-popover-enter-active,
  .sl-popover-leave-active {
    transition: none;
  }
}
</style>
