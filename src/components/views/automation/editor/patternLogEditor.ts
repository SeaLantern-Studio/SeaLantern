/**
 * 规则弹窗和前缀规则弹窗里的测试区域编辑器（CodeMirror）：可以直接改文字，
 * 后端测试结果作为背景高亮叠在文字上（前缀变淡、匹配、命名分组按颜色）。
 *
 * 高亮跟着编辑移动；新结果回来时，只有它测的正是当前文字才换上去。
 */
import { EditorState, StateEffect, StateField, type Range } from "@codemirror/state";
import {
  Decoration,
  EditorView,
  drawSelection,
  keymap,
  lineNumbers,
  type DecorationSet,
} from "@codemirror/view";
import type { PatternTest } from "@api/automation";

/** 跳到匹配位置时，匹配左边留出多少上下文。 */
const REVEAL_MARGIN_PX = 48;
/** 跳到的行闪一下的时长。 */
const FLASH_MS = 1200;

const setMarks = StateEffect.define<DecorationSet>();
const setFlash = StateEffect.define<number | null>();

/** 测试结果的高亮。 */
const marksField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(marks, tr) {
    let next = marks.map(tr.changes);
    for (const effect of tr.effects) if (effect.is(setMarks)) next = effect.value;
    return next;
  },
  provide: (field) => EditorView.decorations.from(field),
});

/** 从匹配结果跳过来时闪一下的那一行（文档里的位置）。 */
const flashField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(flash, tr) {
    let next = flash.map(tr.changes);
    for (const effect of tr.effects) {
      if (!effect.is(setFlash)) continue;
      next =
        effect.value === null
          ? Decoration.none
          : Decoration.set([Decoration.line({ class: "is-flash" }).range(effect.value)]);
    }
    return next;
  },
  provide: (field) => EditorView.decorations.from(field),
});

/**
 * 回车由编辑器自己换行，不交给浏览器：没有按键绑定时回车走浏览器原生编辑，
 * WebKitGTK 在非空行末尾回车会插入两个换行（CodeMirror 只对 Chrome 做了修正）。
 */
function insertNewline(view: EditorView): boolean {
  view.dispatch({
    ...view.state.replaceSelection("\n"),
    scrollIntoView: true,
    userEvent: "input",
  });
  return true;
}

const theme = EditorView.theme({
  "&": {
    flex: "1",
    minHeight: "0",
    borderRadius: "var(--sl-radius-sm)",
    backgroundColor: "var(--auto-editor-bg)",
    border: "1px solid var(--sl-border-light)",
    // 行号列是不透明的方角，裁到圆角边框里，不然会盖住左上、左下的边框
    overflow: "hidden",
  },
  "&.cm-focused": {
    outline: "none",
    borderColor: "var(--sl-primary)",
  },
  ".cm-scroller": {
    fontFamily: "var(--sl-font-mono)",
    fontSize: "var(--sl-font-size-xs)",
    lineHeight: "1.7",
  },
  // 行号单占一列：横向滚动时正文从行号下面经过，所以要用不透明底色盖住
  ".cm-gutters": {
    backgroundColor: "var(--auto-editor-bg)",
    color: "var(--sl-text-tertiary)",
    borderRight: "1px solid var(--sl-border-light)",
  },
  ".cm-lineNumbers .cm-gutterElement": {
    minWidth: "2.5em",
    padding: "0 var(--sl-space-sm)",
  },
  ".cm-content": {
    color: "var(--sl-text-secondary)",
    padding: "var(--sl-space-xs) 0",
  },
  // 选区由 drawSelection 画：跨行时中间连成一块，不用浏览器自带的选区
  ".cm-selectionBackground": {
    background: "color-mix(in srgb, var(--sl-primary) 16%, transparent)",
  },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground": {
    background: "color-mix(in srgb, var(--sl-primary) 28%, transparent)",
  },
  ".cm-cursor": {
    borderLeftColor: "var(--sl-primary)",
  },
  ".cm-line": {
    paddingRight: "var(--sl-space-md)",
  },
});

/** 在 `parent` 里建编辑器；文字改动时调 `onChange`。 */
export function createPatternLogEditor(
  parent: HTMLElement,
  doc: string,
  onChange: (text: string) => void,
): EditorView {
  return new EditorView({
    parent,
    state: EditorState.create({
      doc,
      extensions: [
        lineNumbers(),
        drawSelection(),
        keymap.of([
          { key: "Enter", run: insertNewline },
          { key: "Shift-Enter", run: insertNewline },
        ]),
        marksField,
        flashField,
        theme,
        EditorView.contentAttributes.of({ spellcheck: "false" }),
        EditorView.updateListener.of((update) => {
          if (update.docChanged) onChange(update.state.doc.toString());
        }),
      ],
    }),
  });
}

/** 整个替换文字（读取最近日志时）。 */
export function replaceText(view: EditorView, text: string) {
  if (view.state.doc.toString() === text) return;
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } });
}

/**
 * 换上测试结果的高亮。`testedText` 是这次送去测试的文字，和编辑器里的不一样（期间又改过）时不换，
 * 等下一次测试。`groupClass` 给命名分组配色。
 */
export function applyPatternTest(
  view: EditorView,
  testedText: string,
  result: PatternTest | null,
  groupClass: (name: string) => string,
  /** 把没有前缀的行标出来（前缀规则弹窗用：这些行不会触发内置日志事件）。 */
  markUnprefixed = false,
) {
  const doc = view.state.doc;
  if (doc.toString() !== testedText) return;
  const ranges: Range<Decoration>[] = [];
  (result?.lines ?? []).forEach((tested, index) => {
    if (index >= doc.lines) return;
    const line = doc.line(index + 1);
    // 空行执行时不会出现，不标
    if (!line.text.trim()) return;
    if (tested.variables) ranges.push(Decoration.line({ class: "is-matched" }).range(line.from));
    if (markUnprefixed && !tested.segments.some((part) => part.kind === "prefix")) {
      ranges.push(Decoration.line({ class: "is-unprefixed" }).range(line.from));
    }
    // 片段拼起来要和这一行一致才标（含颜色码或超长被截断的行对不上）
    if (tested.segments.map((part) => part.text).join("") !== line.text) return;
    let pos = line.from;
    for (const part of tested.segments) {
      const end = pos + part.text.length;
      if (part.kind !== "text" && end > pos) {
        const classes = [`is-${part.kind}`];
        if (part.kind === "group" && part.group) classes.push(groupClass(part.group));
        const attributes = part.group ? { title: part.group } : undefined;
        ranges.push(Decoration.mark({ class: classes.join(" "), attributes }).range(pos, end));
      }
      pos = end;
    }
  });
  view.dispatch({ effects: setMarks.of(Decoration.set(ranges, true)) });
}

let flashTimer: ReturnType<typeof setTimeout> | undefined;

/** 滚到第 `lineNumber` 行的匹配处并闪一下：竖直居中，水平方向匹配看不见时才滚。 */
export function revealLine(view: EditorView, lineNumber: number) {
  const doc = view.state.doc;
  if (lineNumber < 1 || lineNumber > doc.lines) return;
  const line = doc.line(lineNumber);
  let target = line.from;
  view.state.field(marksField).between(line.from, line.to, (from, to, value) => {
    const spec = value.spec as { class?: string };
    if (from < to && /\bis-(match|group)\b/.test(spec.class ?? "")) {
      target = from;
      return false;
    }
  });
  view.dispatch({
    effects: [
      EditorView.scrollIntoView(target, { y: "center", x: "nearest", xMargin: REVEAL_MARGIN_PX }),
      setFlash.of(line.from),
    ],
  });
  clearTimeout(flashTimer);
  flashTimer = setTimeout(() => {
    // 弹窗可能已经关了
    if (view.dom.isConnected) view.dispatch({ effects: setFlash.of(null) });
  }, FLASH_MS);
}
