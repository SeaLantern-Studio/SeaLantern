<script setup lang="ts">
/**
 * 通用弹窗：居中显示，用来专门编辑某一项。
 *
 * 和 SLDrawer 一样，遮罩和弹窗只盖住 `scope` 指定的区域（CSS 选择器或元素），
 * 区域外的界面照常可用；不指定时盖住整个窗口。定位见 useScopedLayer。
 * 按 Esc 或点关闭按钮关闭；点遮罩是否关闭由 `closeOnMask` 决定（有未保存的编辑时应关掉）。
 */
import { nextTick, ref, watch } from "vue";
import { X } from "lucide-vue-next";
import { i18n } from "@language";
import { useScopedLayer, type LayerScope } from "@composables/useScopedLayer";

const props = withDefaults(
  defineProps<{
    title?: string;
    width?: string;
    /** 固定高度（超出区域时按区域缩小），内容可以用 height: 100% 撑满；不给时按内容。 */
    height?: string;
    scope?: LayerScope;
    closeOnMask?: boolean;
  }>(),
  { title: "", width: "560px", height: undefined, scope: null, closeOnMask: true },
);

const open = defineModel<boolean>("open", { default: false });

function close() {
  open.value = false;
}

const { layerStyle } = useScopedLayer(() => props.scope, open, close);

/**
 * 焦点：打开时移进弹窗（键盘和读屏从弹窗开始，Tab 不会落在被遮住的界面上），
 * 关闭时还给打开前的元素。弹窗里已经有元素自己拿了焦点（autofocus）就不抢。
 */
const dialogRef = ref<HTMLElement>();
let returnFocus: HTMLElement | null = null;
watch(
  open,
  async (value) => {
    if (value) {
      returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      await nextTick();
      if (dialogRef.value && !dialogRef.value.contains(document.activeElement)) {
        dialogRef.value.focus({ preventScroll: true });
      }
    } else {
      if (returnFocus?.isConnected) returnFocus.focus({ preventScroll: true });
      returnFocus = null;
    }
  },
  { immediate: true },
);
</script>

<template>
  <Teleport to="body">
    <Transition name="sl-dialog" :duration="200">
      <div v-if="open" class="sl-dialog-layer" :style="layerStyle">
        <div class="sl-dialog-mask" @click="closeOnMask && close()"></div>
        <section
          ref="dialogRef"
          tabindex="-1"
          class="sl-dialog"
          :style="{
            width: `min(${width}, calc(100% - 32px))`,
            height: height ? `min(${height}, calc(100% - 32px))` : undefined,
          }"
          role="dialog"
          aria-modal="true"
          :aria-label="title"
        >
          <header class="sl-dialog-header">
            <h3 class="sl-dialog-title">
              <slot name="title">{{ title }}</slot>
            </h3>
            <div v-if="$slots.headerTools" class="sl-dialog-header-tools">
              <slot name="headerTools" />
            </div>
            <cmz-button
              variant="ghost"
              size="sm"
              icon-only
              :aria-label="i18n.t('common.close')"
              @click="close"
            >
              <X :size="16" />
            </cmz-button>
          </header>
          <div class="sl-dialog-body">
            <slot />
          </div>
          <footer v-if="$slots.footer" class="sl-dialog-footer">
            <slot name="footer" />
          </footer>
        </section>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.sl-dialog-layer {
  position: fixed;
  /*
   * 放在组件库的遮罩层级：组件库的下拉框、弹窗（--cmz-z-modal）、提示、toast 都挂在 body 上，
   * 层级都比它高，在这里面打开时才显示在上面
   */
  z-index: var(--cmz-z-modal-backdrop);
  overflow: hidden;
  display: flex;
  align-items: center;
  justify-content: center;
}

.sl-dialog-mask {
  position: absolute;
  inset: 0;
  background: color-mix(in srgb, var(--sl-overlay, rgba(0, 0, 0, 0.4)) 50%, transparent);
}

.sl-dialog {
  position: relative;
  display: flex;
  flex-direction: column;
  max-height: calc(100% - 32px);
  background: var(--sl-surface);
  border: 1px solid var(--sl-border);
  border-radius: var(--sl-radius-lg);
  box-shadow: var(--sl-shadow-lg);
  overflow: hidden;
}

/* 焦点只是放在弹窗上作为起点，不画焦点框 */
.sl-dialog:focus {
  outline: none;
}

/* 高级材质下 --sl-surface 是半透明的，弹窗换近实底，和其他浮层一致 */
[data-acrylic="on"] .sl-dialog {
  background: var(--sl-acrylic-bg-strong);
  border-color: var(--sl-acrylic-border);
  backdrop-filter: blur(var(--sl-blur-xl, 32px)) saturate(var(--sl-saturate-normal, 180%));
  -webkit-backdrop-filter: blur(var(--sl-blur-xl, 32px)) saturate(var(--sl-saturate-normal, 180%));
}

.sl-dialog-header {
  display: flex;
  align-items: center;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-sm) var(--sl-space-sm) var(--sl-space-sm) var(--sl-space-lg);
  border-bottom: 1px solid var(--sl-border-light);
}

.sl-dialog-header-tools {
  display: flex;
  flex-shrink: 0;
  align-items: center;
  gap: var(--sl-space-sm);
}

.sl-dialog-title {
  flex: 1;
  min-width: 0;
  margin: 0;
  font-size: var(--sl-font-size-base);
  font-weight: 600;
  color: var(--sl-text-primary);
}

.sl-dialog-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: var(--sl-space-md) var(--sl-space-lg);
}

.sl-dialog-footer {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-sm) var(--sl-space-lg);
  border-top: 1px solid var(--sl-border-light);
}

/* 进出动画：遮罩淡入淡出，弹窗轻微放大 */
.sl-dialog-enter-active .sl-dialog-mask,
.sl-dialog-leave-active .sl-dialog-mask {
  transition: opacity 0.2s ease;
}

.sl-dialog-enter-from .sl-dialog-mask,
.sl-dialog-leave-to .sl-dialog-mask {
  opacity: 0;
}

.sl-dialog-enter-active .sl-dialog,
.sl-dialog-leave-active .sl-dialog {
  transition:
    transform 0.2s cubic-bezier(0.2, 0.8, 0.2, 1),
    opacity 0.2s ease;
}

.sl-dialog-enter-from .sl-dialog,
.sl-dialog-leave-to .sl-dialog {
  transform: scale(0.97);
  opacity: 0;
}
</style>
