import { computed, nextTick, ref, watch, type Ref } from "vue";
import type { ConsoleLine } from "@components/console/logLine";

/** 在日志里按关键字查找（不分大小写），在匹配的行之间跳转。 */
export function useLogSearch(
  lines: Readonly<Ref<ConsoleLine[]>>,
  /** 把这一行滚到眼前。 */
  reveal: (id: number) => void,
) {
  const query = ref("");
  /** 当前匹配行的 id。 */
  const current = ref<number | null>(null);

  const matches = computed(() => {
    const keyword = query.value.toLowerCase();
    if (!keyword.trim()) return [];
    return lines.value
      .filter((line) => line.text.toLowerCase().includes(keyword))
      .map((line) => line.id);
  });
  /** 当前是第几条，从 1 开始；没有匹配时是 0。 */
  const position = computed(() =>
    current.value === null ? 0 : matches.value.indexOf(current.value) + 1,
  );

  function select(id: number | undefined) {
    current.value = id ?? null;
    if (id !== undefined) void nextTick(() => reveal(id));
  }

  // 改关键字：原来那条还匹配就留在那条，否则从最新的一条开始
  watch(query, () => {
    const kept = matches.value.find((id) => id === current.value);
    select(kept ?? matches.value.at(-1));
  });

  // 当前行被裁掉或筛掉了：换成后面最近的一条，不主动滚动，免得打断正在看的内容
  watch(matches, (ids) => {
    const old = current.value;
    if (old === null || ids.includes(old)) return;
    current.value = ids.find((id) => id > old) ?? ids.at(-1) ?? null;
  });

  function step(offset: 1 | -1) {
    const count = matches.value.length;
    if (count === 0) return;
    // 还没有当前行时（先输入，后来才有匹配），从最新的一条开始
    const index = position.value === 0 ? count - 1 : position.value - 1 + offset;
    select(matches.value[(index + count) % count]);
  }

  return {
    query,
    current,
    position,
    total: computed(() => matches.value.length),
    previous: () => step(-1),
    next: () => step(1),
  };
}
