import type { CompletionNode } from "cmzya-modern-ui";

/** 把已经写完的参数和正在写的最后一段分开。 */
function splitCommand(text: string): { done: string[]; partial: string } {
  const space = text.lastIndexOf(" ");
  if (space === -1) return { done: [], partial: text };
  return {
    done: text.slice(0, space).split(/\s+/).filter(Boolean),
    partial: text.slice(space + 1),
  };
}

/** 光标在末尾时，下一段可以补全成什么。前面有不认识的参数时没有。 */
export function completionsFor(tree: CompletionNode[], text: string): CompletionNode[] {
  const { done, partial } = splitCommand(text);
  let nodes = tree;
  for (const token of done) {
    const node = nodes.find((item) => item.label.toLowerCase() === token.toLowerCase());
    if (!node?.children) return [];
    nodes = node.children;
  }
  const prefix = partial.toLowerCase();
  return nodes.filter((item) => item.label.toLowerCase().startsWith(prefix));
}

/** 把最后一段换成选中的补全项。 */
export function withCompletion(text: string, label: string): string {
  return [...splitCommand(text).done, label].join(" ");
}

/** 命令只有一行：粘贴进来的换行连同两边的缩进变成一个空格。 */
export function toSingleLine(text: string): string {
  return text.replace(/^[\r\n]+|[\r\n]+$/g, "").replace(/[ \t]*[\r\n]+\s*/g, " ");
}
