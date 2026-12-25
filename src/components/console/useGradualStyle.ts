import { nextTick, onUnmounted, shallowReactive, watch, type Ref } from "vue";
import type { ConsoleLogStyle } from "@api/settings";

/** 元素离可视区域有多远，看得见的是 0。 */
function distanceTo(viewport: DOMRect, element: Element): number {
  const { top, bottom } = element.getBoundingClientRect();
  return Math.max(viewport.top - bottom, top - viewport.bottom, 0);
}

/**
 * 切换日志样式时分批更新：看得见的块马上换，其余的按离可视区域的远近，每帧换一块，
 * 几千行日志也不会卡住界面。
 *
 * styleOf 给出每一块当前该用的样式；滚动时要调 reprioritize，先换滚到眼前的。
 * 块的元素要带 data-chunk，值是块的 key。
 */
export function useGradualStyle(
  target: () => ConsoleLogStyle,
  viewport: Readonly<Ref<HTMLElement | null>>,
  content: Readonly<Ref<HTMLElement | null>>,
) {
  /** 还没换的块和它们现在的样式；不在里面的都已经是目标样式。 */
  const outdated = shallowReactive(new Map<number, ConsoleLogStyle>());
  /** 等着换的块，近的在后面，从末尾取。 */
  let queue: number[] = [];
  let queueStale = false;
  let frame = 0;

  /** 量一遍所有块的位置。刚改完内容时量会触发排版，几千行要十几毫秒，所以只在必要时量。 */
  function measure() {
    const view = viewport.value?.getBoundingClientRect();
    if (!view || !content.value) return [];
    return Array.from(content.value.children, (element) => ({
      key: Number((element as HTMLElement).dataset.chunk),
      distance: distanceTo(view, element),
    }));
  }

  function refreshQueue() {
    const chunks = measure().filter(({ key }) => outdated.has(key));
    queue = chunks.toSorted((a, b) => b.distance - a.distance).map(({ key }) => key);
    queueStale = false;
  }

  function updateNext() {
    if (queueStale) refreshQueue();
    const key = queue.pop();
    if (key === undefined) {
      // 剩下的块已经不在列表里了（旧日志被裁掉）
      outdated.clear();
      return;
    }
    outdated.delete(key);
    void nextTick(() => (frame = requestAnimationFrame(updateNext)));
  }

  watch(target, (style, previous) => {
    cancelAnimationFrame(frame);
    for (const { key, distance } of measure()) {
      const current = outdated.get(key) ?? previous;
      if (distance === 0 || current === style) outdated.delete(key);
      else outdated.set(key, current);
    }
    refreshQueue();
    frame = requestAnimationFrame(updateNext);
  });

  onUnmounted(() => cancelAnimationFrame(frame));

  return {
    styleOf: (key: number) => outdated.get(key) ?? target(),
    reprioritize: () => (queueStale = true),
  };
}
