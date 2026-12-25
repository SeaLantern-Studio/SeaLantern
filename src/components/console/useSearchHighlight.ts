import { onUnmounted, watch, type Ref } from "vue";

const MATCH = "console-search";
const CURRENT = "console-search-current";
/** 可视区域上下多高亮这么高，滚动时不会先看到没高亮的。 */
const MARGIN = 200;

/** 元素里的文字节点，以及它们拼起来的文字。 */
function textOf(element: Element): { nodes: Text[]; text: string } {
  const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
  const nodes: Text[] = [];
  let text = "";
  while (walker.nextNode()) {
    const node = walker.currentNode as Text;
    nodes.push(node);
    text += node.data;
  }
  return { nodes, text };
}

/** 拼起来的文字里 [start, end) 对应的范围，可能跨好几个文字节点。 */
function rangeAt(nodes: Text[], start: number, end: number): Range {
  const range = new Range();
  let offset = 0;
  for (const node of nodes) {
    const next = offset + node.length;
    if (start >= offset && start < next) range.setStart(node, start - offset);
    if (end > offset && end <= next) {
      range.setEnd(node, end - offset);
      break;
    }
    offset = next;
  }
  return range;
}

/**
 * 高亮看得见的匹配文字，返回重新高亮的函数，滚动和内容变化后要调它。
 *
 * 用 CSS 自定义高亮登记文字范围，不改动日志的元素，所以边输入边搜也不用重新渲染几千行。
 * 浏览器不支持时没有高亮，跳转照常能用。
 */
export function useSearchHighlight(
  query: () => string,
  current: () => number | null,
  viewport: Readonly<Ref<HTMLElement | null>>,
  content: Readonly<Ref<HTMLElement | null>>,
): () => void {
  if (typeof Highlight === "undefined" || !CSS.highlights) return () => {};

  let frame = 0;

  function clear() {
    CSS.highlights.delete(MATCH);
    CSS.highlights.delete(CURRENT);
  }

  function paint() {
    frame = 0;
    const view = viewport.value?.getBoundingClientRect();
    if (!query().trim() || !view || !content.value) {
      clear();
      return;
    }
    const pattern = new RegExp(query().replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "gi");
    const matches = new Highlight();
    const currentMatches = new Highlight();
    // 当前这条和其他匹配重叠时，显示当前的颜色
    currentMatches.priority = 1;

    const visible = (element: Element) => {
      const { top, bottom } = element.getBoundingClientRect();
      return bottom >= view.top - MARGIN && top <= view.bottom + MARGIN;
    };
    for (const chunk of content.value.children) {
      if (!visible(chunk)) continue;
      for (const line of chunk.children) {
        if (!visible(line)) continue;
        const target =
          Number((line as HTMLElement).dataset.line) === current() ? currentMatches : matches;
        // 标签和正文是分开的文字，不跨着匹配
        for (const element of line.children) {
          const { nodes, text } = textOf(element);
          for (const match of text.matchAll(pattern)) {
            target.add(rangeAt(nodes, match.index, match.index + match[0].length));
          }
        }
      }
    }
    CSS.highlights.set(MATCH, matches);
    CSS.highlights.set(CURRENT, currentMatches);
  }

  function repaint() {
    if (frame === 0) frame = requestAnimationFrame(paint);
  }

  watch([query, current], repaint, { flush: "post" });
  onUnmounted(() => {
    cancelAnimationFrame(frame);
    clear();
  });

  // 没在搜索时不用跟着滚动和新日志跑
  return () => {
    if (query().trim()) repaint();
  };
}
