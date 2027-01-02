/**
 * 只盖住某个区域的浮层（抽屉、弹窗）共用的定位逻辑。
 *
 * 浮层挂到 body，按区域的可见矩形 fixed 定位，所以区域本身滚动或裁剪都不影响；
 * 区域大小变化或窗口缩放时跟着更新。没有指定区域时盖住整个窗口。
 * 打开期间按 Esc 调用 `onEscape`；叠着打开好几层时（弹窗里再打开弹窗）只关最上面那层。
 */
import { computed, nextTick, onUnmounted, ref, watch, type Ref } from "vue";

export type LayerScope = string | HTMLElement | null | undefined;

/** 正在打开的浮层，后打开的在后面。Esc 只交给最后一个。 */
const openLayers: symbol[] = [];

export function useScopedLayer(scope: () => LayerScope, open: Ref<boolean>, onEscape: () => void) {
  /** 浮层的位置和圆角，跟随区域。 */
  const rect = ref<{ top: number; left: number; width: number; height: number; radius: string }>();

  let scopeEl: HTMLElement | null = null;
  let observer: ResizeObserver | null = null;
  const layer = Symbol("layer");

  function resolveScope(): HTMLElement | null {
    const target = scope();
    if (!target) return null;
    if (typeof target === "string") return document.querySelector<HTMLElement>(target);
    return target;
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
    // 输入法组字时的 Esc 是取消组字，不关弹窗
    if (event.isComposing) return;
    if (event.key === "Escape" && openLayers.at(-1) === layer) onEscape();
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
    openLayers.push(layer);
  }

  function stop() {
    observer?.disconnect();
    observer = null;
    scopeEl = null;
    window.removeEventListener("resize", measure);
    document.removeEventListener("keydown", onKeydown);
    const index = openLayers.indexOf(layer);
    if (index >= 0) openLayers.splice(index, 1);
  }

  watch(
    open,
    async (value) => {
      if (value) {
        await nextTick();
        // 等的这一下里可能已经关上了；重复打开时先把上一次的清掉
        stop();
        if (open.value) start();
      } else {
        stop();
      }
    },
    { immediate: true },
  );

  onUnmounted(stop);

  return { layerStyle };
}
