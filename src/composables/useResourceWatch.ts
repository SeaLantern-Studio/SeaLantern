import {
  onActivated,
  onDeactivated,
  onMounted,
  onUnmounted,
  ref,
  toValue,
  watch,
  type MaybeRefOrGetter,
} from "vue";
import { watchResources } from "@utils/statsUtils";

/**
 * 页面显示着的时候接收资源占用，结果在 statsUtils 里。
 * 切到别的页面、最小化或离开时停下，后端没人看就不再采样。
 */
export function useResourceWatch(serverId: MaybeRefOrGetter<string | null>) {
  const active = ref(false);
  const visible = ref(!document.hidden);

  const onVisibilityChange = () => (visible.value = !document.hidden);
  onMounted(() => {
    active.value = true;
    document.addEventListener("visibilitychange", onVisibilityChange);
  });
  onUnmounted(() => document.removeEventListener("visibilitychange", onVisibilityChange));
  // keep-alive 缓存的页面离开时不会卸载
  onActivated(() => (active.value = true));
  onDeactivated(() => (active.value = false));

  watch(
    [() => active.value && visible.value, () => toValue(serverId)] as const,
    ([shown, id], _previous, onCleanup) => {
      if (shown) onCleanup(watchResources(id));
    },
  );
}
