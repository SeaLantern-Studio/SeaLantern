<script setup lang="ts">
/**
 * 通用抽屉：从右侧滑出，用来展示一条记录的完整详情。
 *
 * 遮罩和抽屉只盖住 `scope` 指定的区域（CSS 选择器或元素），区域外的界面照常可用；
 * 不指定时盖住整个窗口。点遮罩、按 Esc 或点关闭按钮都会关闭。
 *
 * 实现上挂到 body 并按区域的可见矩形 fixed 定位，所以区域本身滚动或裁剪都不影响。
 */
import { computed, nextTick, onUnmounted, ref, watch } from "vue";
import { X } from "lucide-vue-next";
import { i18n } from "@language";

const props = withDefaults(
  defineProps<{
    title?: string;
    width?: string;
    scope?: string | HTMLElement | null;
  }>(),
  { title: "", width: "460px", scope: null },
);

const open = defineModel<boolean>("open", { default: false });

/** 遮罩层的位置和圆角，跟随区域。 */
const rect = ref<{ top: number; left: number; width: number; height: number; radius: string }>();

let scopeEl: HTMLElement | null = null;
let observer: ResizeObserver | null = null;

function resolveScope(): HTMLElement | null {
  if (!props.scope) return null;
  if (typeof props.scope === "string") return document.querySelector<HTMLElement>(props.scope);
  return props.scope;
}

function measure() {
  if (!scopeEl) {
    rect.value = undefined;
    return;
  }
  const box = scopeEl.getBoundingClientRect();
  rect.value = {
    top: box.top,
    left: box.left,
    width: box.width,
    height: box.height,
    radius: getComputedStyle(scopeEl).borderRadius,
  };
}

const layerStyle = computed(() =>
  rect.value
    ? {
        top: `${rect.value.top}px`,
        left: `${rect.value.left}px`,
        width: `${rect.value.width}px`,
        height: `${rect.value.height}px`,
        borderRadius: rect.value.radius,
      }
    : { inset: "0" },
);

function onKeydown(event: KeyboardEvent) {
  if (event.key === "Escape") open.value = false;
}

function start() {
  scopeEl = resolveScope();
  measure();
  if (scopeEl) {
    observer = new ResizeObserver(measure);
    observer.observe(scopeEl);
  }
  window.addEventListener("resize", measure);
  document.addEventListener("keydown", onKeydown);
}

function stop() {
  observer?.disconnect();
  observer = null;
  scopeEl = null;
  window.removeEventListener("resize", measure);
  document.removeEventListener("keydown", onKeydown);
}

watch(
  open,
  async (value) => {
    if (value) {
      await nextTick();
      start();
    } else {
      stop();
    }
  },
  { immediate: true },
);

onUnmounted(stop);
</script>

<template>
  <Teleport to="body">
    <Transition name="sl-drawer" :duration="220">
      <div v-if="open" class="sl-drawer-layer" :style="layerStyle">
        <div class="sl-drawer-mask" @click="open = false"></div>
        <aside
          class="sl-drawer"
          :style="{ width: `min(${width}, calc(100% - 16px))` }"
          role="dialog"
          :aria-label="title"
        >
          <header class="sl-drawer-header">
            <div class="sl-drawer-title">
              <slot name="title">{{ title }}</slot>
            </div>
            <cmz-button
              variant="ghost"
              size="sm"
              icon-only
              :aria-label="i18n.t('common.close')"
              @click="open = false"
            >
              <X :size="16" />
            </cmz-button>
          </header>
          <div class="sl-drawer-body">
            <slot />
          </div>
        </aside>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.sl-drawer-layer {
  position: fixed;
  z-index: 8000;
  overflow: hidden;
}

.sl-drawer-mask {
  position: absolute;
  inset: 0;
  background: color-mix(in srgb, var(--sl-overlay, rgba(0, 0, 0, 0.4)) 50%, transparent);
}

.sl-drawer {
  position: absolute;
  top: var(--sl-space-sm);
  right: var(--sl-space-sm);
  bottom: var(--sl-space-sm);
  display: flex;
  flex-direction: column;
  background: var(--sl-surface);
  border: 1px solid var(--sl-border);
  border-radius: var(--sl-radius-lg);
  box-shadow: var(--sl-shadow-lg);
  overflow: hidden;
}

/* 高级材质下 --sl-surface 是半透明的，抽屉换近实底，和其他浮层一致 */
[data-acrylic="on"] .sl-drawer {
  background: var(--sl-acrylic-bg-strong);
  border-color: var(--sl-acrylic-border);
  backdrop-filter: blur(var(--sl-blur-xl, 32px)) saturate(var(--sl-saturate-normal, 180%));
  -webkit-backdrop-filter: blur(var(--sl-blur-xl, 32px)) saturate(var(--sl-saturate-normal, 180%));
}

.sl-drawer-header {
  display: flex;
  align-items: flex-start;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-md) var(--sl-space-sm) var(--sl-space-md) var(--sl-space-lg);
  border-bottom: 1px solid var(--sl-border-light);
}

.sl-drawer-title {
  flex: 1;
  min-width: 0;
}

.sl-drawer-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: var(--sl-space-md) var(--sl-space-lg) var(--sl-space-lg);
}

/* 进出动画：遮罩淡入淡出，抽屉从右侧滑入 */
.sl-drawer-enter-active .sl-drawer-mask,
.sl-drawer-leave-active .sl-drawer-mask {
  transition: opacity 0.2s ease;
}

.sl-drawer-enter-from .sl-drawer-mask,
.sl-drawer-leave-to .sl-drawer-mask {
  opacity: 0;
}

.sl-drawer-enter-active .sl-drawer,
.sl-drawer-leave-active .sl-drawer {
  transition:
    transform 0.22s cubic-bezier(0.2, 0.8, 0.2, 1),
    opacity 0.22s ease;
}

.sl-drawer-enter-from .sl-drawer,
.sl-drawer-leave-to .sl-drawer {
  transform: translateX(24px);
  opacity: 0;
}
</style>
