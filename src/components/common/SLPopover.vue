<script lang="ts">
import type { InjectionKey } from "vue";

interface NestedPopover {
  isOpen: () => boolean;
  contains: (node: Node) => boolean;
}

/** 面板里再开的面板都挂在 body 上，向外层登记，外层才知道点它、按 Esc 不是冲自己来的。 */
const PARENT_POPOVER: InjectionKey<Set<NestedPopover>> = Symbol("parent-popover");
</script>

<script setup lang="ts">
/**
 * 通用下拉面板：点击触发元素弹出任意内容，点外部或按 Esc 关闭。
 *
 * 面板挂到 body 上并用 fixed 定位，避免被滚动容器裁剪；空间不足时向上翻转。
 */
import { inject, nextTick, onUnmounted, provide, ref, watch } from "vue";

const props = withDefaults(
  defineProps<{
    align?: "start" | "end";
  }>(),
  { align: "start" },
);

/** 面板和触发元素之间的间距。 */
const OFFSET = 6;

const open = defineModel<boolean>("open", { default: false });

const triggerRef = ref<HTMLElement>();
const panelRef = ref<HTMLElement>();
const style = ref<Record<string, string>>({ visibility: "hidden" });

const nested = new Set<NestedPopover>();
provide(PARENT_POPOVER, nested);
const siblings = inject(PARENT_POPOVER, null);
const self: NestedPopover = {
  isOpen: () => open.value,
  contains: (node) =>
    !!panelRef.value?.contains(node) || [...nested].some((child) => child.contains(node)),
};
siblings?.add(self);

function position() {
  const trigger = triggerRef.value?.getBoundingClientRect();
  const panel = panelRef.value?.getBoundingClientRect();
  if (!trigger || !panel) return;
  const margin = 8;
  let left = props.align === "end" ? trigger.right - panel.width : trigger.left;
  left = Math.min(Math.max(left, margin), window.innerWidth - panel.width - margin);
  let top = trigger.bottom + OFFSET;
  if (top + panel.height > window.innerHeight - margin && trigger.top > window.innerHeight - top) {
    top = Math.max(margin, trigger.top - OFFSET - panel.height);
  }
  style.value = { top: `${top}px`, left: `${left}px`, visibility: "visible" };
}

function onPointerDown(event: PointerEvent) {
  const target = event.target as Node;
  if (triggerRef.value?.contains(target) || self.contains(target)) return;
  // 面板里的 cmz-select 把选项列表挂在 body 上，点选项不算点外部
  if (target instanceof Element && target.closest(".cmz-select-dropdown")) return;
  open.value = false;
}

/**
 * Esc 只收起面板，不再往外传：面板常在弹窗、抽屉里，它们也按 Esc 关闭，
 * 一起响应的话会把整个弹窗关掉、丢掉里面没应用的修改。
 * 在 window 的捕获阶段先接住，弹窗挂在 document 上的处理就收不到了。
 */
function onKeydown(event: KeyboardEvent) {
  // 输入法组字时的 Esc 是取消组字，不收面板
  if (event.key !== "Escape" || event.isComposing) return;
  // 里层的面板还开着，这次 Esc 归它
  if ([...nested].some((child) => child.isOpen())) return;
  event.stopPropagation();
  open.value = false;
}

let observer: ResizeObserver | null = null;
let unmounted = false;

watch(open, async (value) => {
  if (value) {
    style.value = { visibility: "hidden" };
    await nextTick();
    // 等的这一下里可能已经关上或卸载了（清理已经跑过）；重复打开时先把上一次的清掉
    cleanup();
    if (!open.value || unmounted) return;
    position();
    observer = new ResizeObserver(position);
    if (panelRef.value) observer.observe(panelRef.value);
    document.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeydown, true);
    window.addEventListener("resize", position);
    // 面板是 fixed 定位，触发元素所在的区域滚动时跟着重新定位（捕获阶段才收得到各层的滚动）
    window.addEventListener("scroll", position, true);
  } else {
    cleanup();
  }
});

function cleanup() {
  observer?.disconnect();
  observer = null;
  document.removeEventListener("pointerdown", onPointerDown, true);
  window.removeEventListener("keydown", onKeydown, true);
  window.removeEventListener("resize", position);
  window.removeEventListener("scroll", position, true);
}

onUnmounted(() => {
  unmounted = true;
  siblings?.delete(self);
  cleanup();
});

function toggle() {
  open.value = !open.value;
}
</script>

<template>
  <div ref="triggerRef" class="sl-popover-trigger">
    <slot name="trigger" :toggle="toggle" />
  </div>
  <Teleport to="body">
    <Transition name="sl-popover">
      <div v-if="open" ref="panelRef" class="sl-popover-panel" :style="style" role="dialog">
        <slot />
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
  /*
   * 在组件库的弹窗之上（SLDialog、cmz-modal 里也会打开），在 toast（--cmz-z-toast）之下，
   * 免得盖住提示
   */
  z-index: calc(var(--cmz-z-modal, 900) + 10);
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

/*
 * 面板自己已经模糊了背景。里面的下拉框再带一层模糊，WebKitGTK 会让面板的模糊失效，
 * 后面的文字就清楚地透上来
 */
.sl-popover-panel :deep(.cmz-select-trigger) {
  backdrop-filter: none;
  -webkit-backdrop-filter: none;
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
