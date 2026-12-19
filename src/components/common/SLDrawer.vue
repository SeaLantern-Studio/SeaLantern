<script setup lang="ts">
/**
 * 通用抽屉：从右侧滑出，用来展示一条记录的完整详情。
 *
 * 遮罩和抽屉只盖住 `scope` 指定的区域（CSS 选择器或元素），区域外的界面照常可用；
 * 不指定时盖住整个窗口。点遮罩、按 Esc 或点关闭按钮都会关闭。
 *
 * 定位见 useScopedLayer。
 */
import { X } from "lucide-vue-next";
import { i18n } from "@language";
import { useScopedLayer, type LayerScope } from "@composables/useScopedLayer";

const props = withDefaults(
  defineProps<{
    title?: string;
    width?: string;
    scope?: LayerScope;
  }>(),
  { title: "", width: "460px", scope: null },
);

const open = defineModel<boolean>("open", { default: false });

const { layerStyle } = useScopedLayer(
  () => props.scope,
  open,
  () => (open.value = false),
);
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
          aria-modal="true"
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
  /*
   * 放在组件库的遮罩层级：组件库的下拉框、弹窗（--cmz-z-modal）、提示、toast 都挂在 body 上，
   * 层级都比它高，在这里面打开时才显示在上面
   */
  z-index: var(--cmz-z-modal-backdrop);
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
