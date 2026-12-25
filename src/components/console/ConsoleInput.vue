<script setup lang="ts">
/**
 * 控制台的命令输入：↑↓ 翻历史，Tab 补全，回车发送。
 *
 * 平时固定一行，放不下就左右滚动，不会因为打了一半的长命令挤掉日志；放不下时右边出现
 * 展开按钮，展开后折行显示、随内容变高。组件库 cmz-console 的输入框只能单行，所以自己做。
 */
import {
  computed,
  nextTick,
  onMounted,
  onUnmounted,
  ref,
  shallowRef,
  useTemplateRef,
  watch,
} from "vue";
import { ChevronsDownUp, ChevronsUpDown } from "lucide-vue-next";
import { parseCompletionMd } from "cmzya-modern-ui";
import SLTooltip from "@components/common/SLTooltip.vue";
import { completionsFor, toSingleLine, withCompletion } from "@components/console/commandInput";
import { i18n } from "@language";

const props = defineProps<{
  /** 发送过的命令，旧的在前。 */
  history: string[];
  /** 补全用的命令树，缩进格式。 */
  completionMd: string;
}>();

const emit = defineEmits<{
  (e: "command", text: string): void;
  /** 没发送的内容被 fill 覆盖了，要记进历史，按 ↑ 才找得回。 */
  (e: "overwrite", text: string): void;
}>();

const rootRef = useTemplateRef<HTMLElement>("root");
const fieldRef = useTemplateRef<HTMLTextAreaElement>("field");
const listRef = useTemplateRef<HTMLElement>("list");
const text = ref("");
const focused = ref(false);

function focus() {
  fieldRef.value?.focus();
}

/** 换掉整条命令，光标放到末尾。 */
function replaceText(value: string) {
  text.value = value;
  void nextTick(() => {
    const field = fieldRef.value;
    if (!field) return;
    field.setSelectionRange(value.length, value.length);
    field.scrollLeft = field.scrollWidth;
  });
}

// —— 展开 ——

const expanded = ref(false);
/** 一行放不下。 */
const overflowing = ref(false);

function measure() {
  const field = fieldRef.value;
  if (!field) return;
  field.style.height = "";
  if (expanded.value) field.style.height = `${field.scrollHeight}px`;
  else overflowing.value = field.scrollWidth > field.clientWidth;
}

watch([text, expanded], measure, { flush: "post" });

function toggleExpanded() {
  expanded.value = !expanded.value;
  focus();
}

/** 单行时滚轮也能左右滚，和鼠标拖选一样看得到两头。 */
function onWheel(event: WheelEvent) {
  const field = fieldRef.value;
  if (!field || expanded.value || !overflowing.value || event.deltaX !== 0) return;
  event.preventDefault();
  field.scrollLeft += event.deltaY;
}

let width = 0;
const observer = new ResizeObserver(([entry]) => {
  // 高度是自己改的，只管宽度变化
  if (entry.contentRect.width === width) return;
  width = entry.contentRect.width;
  measure();
});

onMounted(() => {
  if (fieldRef.value) observer.observe(fieldRef.value);
  document.addEventListener("pointerdown", onPointerDown, true);
});
onUnmounted(() => {
  observer.disconnect();
  document.removeEventListener("pointerdown", onPointerDown, true);
});

// —— 历史 ——

/** 正在看第几条历史，null 是正在写的新命令。 */
let recalled: number | null = null;
/** 翻历史之前写了一半的命令。 */
let draft = "";

function recall(direction: "up" | "down") {
  const { history } = props;
  if (history.length === 0) return;
  if (direction === "up") {
    if (recalled === null) draft = text.value;
    recalled = Math.max(0, (recalled ?? history.length) - 1);
  } else {
    if (recalled === null) return;
    recalled = recalled + 1 < history.length ? recalled + 1 : null;
  }
  replaceText(recalled === null ? draft : (history[recalled] ?? ""));
}

/** 展开后折成多行时，↑↓ 先在行间移动，光标动不了了才翻历史。 */
function recallAtEdge(direction: "up" | "down") {
  const field = fieldRef.value;
  if (!field) return;
  const before = field.selectionStart;
  setTimeout(() => {
    if (field.selectionStart === before) recall(direction);
  });
}

// —— 补全 ——

const tree = computed(() => parseCompletionMd(props.completionMd));
const listOpen = ref(false);
const selected = ref(0);
/** 用 Tab、↑↓ 预览补全项时，原来输入的内容；没在预览时为 null。 */
const typed = shallowRef<string | null>(null);
const candidates = computed(() => completionsFor(tree.value, typed.value ?? text.value));

function preview(index: number) {
  typed.value ??= text.value;
  selected.value = (index + candidates.value.length) % candidates.value.length;
  replaceText(withCompletion(typed.value, candidates.value[selected.value].label));
  void nextTick(() =>
    listRef.value?.children[selected.value]?.scrollIntoView({ block: "nearest" }),
  );
}

/** 选定一项，后面还能补全就接着列出来。 */
function accept(index: number) {
  const base = typed.value ?? text.value;
  const next = `${withCompletion(base, candidates.value[index].label)} `;
  typed.value = null;
  selected.value = 0;
  replaceText(next);
  listOpen.value = completionsFor(tree.value, next).length > 0;
}

function closeList(restore: boolean) {
  if (restore && typed.value !== null) replaceText(typed.value);
  typed.value = null;
  listOpen.value = false;
  selected.value = 0;
}

function onPointerDown(event: PointerEvent) {
  if (listOpen.value && !rootRef.value?.contains(event.target as Node)) closeList(true);
}

/** 补全列表打开时的按键，处理了返回 true。 */
function onListKey(event: KeyboardEvent): boolean {
  const step = { ArrowDown: 1, ArrowUp: -1, Tab: 1 }[event.key];
  if (step !== undefined && !event.shiftKey) {
    // 刚列出来时还没预览，第一下选中第一项
    preview(typed.value === null ? 0 : selected.value + step);
  } else if (event.key === " ") {
    accept(selected.value);
  } else if (event.key === "Escape") {
    closeList(true);
  } else {
    return false;
  }
  event.preventDefault();
  return true;
}

// —— 输入 ——

function send() {
  const command = toSingleLine(text.value).trim();
  closeList(false);
  if (!command) return;
  recalled = null;
  draft = "";
  text.value = "";
  expanded.value = false;
  emit("command", command);
}

/** 填入一条命令等用户发送，覆盖原来的内容。 */
function fill(command: string) {
  const previous = text.value;
  closeList(false);
  recalled = null;
  if (previous.trim() && previous !== command) emit("overwrite", previous);
  replaceText(command);
  focus();
}

function onKeydown(event: KeyboardEvent) {
  // 输入法组字时的按键是给输入法用的
  if (event.isComposing) return;
  if (listOpen.value && onListKey(event)) return;
  if (event.key === "Enter") {
    event.preventDefault();
    send();
  } else if (event.key === "Tab" && !event.shiftKey && candidates.value.length > 0) {
    event.preventDefault();
    listOpen.value = true;
    preview(0);
  } else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
    if (event.shiftKey || event.ctrlKey || event.altKey || event.metaKey) return;
    const direction = event.key === "ArrowUp" ? "up" : "down";
    if (expanded.value) {
      recallAtEdge(direction);
    } else {
      event.preventDefault();
      recall(direction);
    }
  }
}

function onInput() {
  recalled = null;
  closeList(false);
}

function onPaste(event: ClipboardEvent) {
  const pasted = event.clipboardData?.getData("text/plain") ?? "";
  if (!/[\r\n]/.test(pasted)) return;
  event.preventDefault();
  // 用 insertText 插入，Ctrl+Z 才撤销得掉
  document.execCommand("insertText", false, toSingleLine(pasted));
}

defineExpose({ focus, fill });
</script>

<template>
  <div
    ref="root"
    class="console-input"
    :class="{ 'is-focused': focused, 'is-expanded': expanded }"
    @click.self="focus"
  >
    <div class="console-input-prefix">
      <slot name="prefix" />
    </div>
    <span class="console-input-prompt" aria-hidden="true" @click="focus">&gt;&gt;&gt;</span>
    <textarea
      ref="field"
      v-model="text"
      class="console-input-field"
      rows="1"
      autocomplete="off"
      autocapitalize="off"
      spellcheck="false"
      :aria-label="i18n.t('console.enter_command')"
      @focus="focused = true"
      @blur="focused = false"
      @input="onInput"
      @keydown="onKeydown"
      @paste="onPaste"
      @wheel="onWheel"
    ></textarea>
    <SLTooltip
      v-if="expanded || overflowing"
      class="console-input-expand"
      align="end"
      :content="i18n.t(expanded ? 'console.collapse_input' : 'console.expand_input')"
    >
      <button
        type="button"
        :aria-label="i18n.t(expanded ? 'console.collapse_input' : 'console.expand_input')"
        :aria-expanded="expanded"
        @click="toggleExpanded"
      >
        <ChevronsDownUp v-if="expanded" :size="14" />
        <ChevronsUpDown v-else :size="14" />
      </button>
    </SLTooltip>

    <div v-if="listOpen && candidates.length > 0" class="console-completion">
      <!-- mousedown 阻止默认行为，点选时输入框不失焦 -->
      <div ref="list" class="console-completion-list" role="listbox" @mousedown.prevent>
        <div
          v-for="(item, index) in candidates"
          :key="item.label"
          role="option"
          class="console-completion-item"
          :class="{ 'is-selected': index === selected }"
          :aria-selected="index === selected"
          @click="accept(index)"
          @mouseenter="selected = index"
        >
          <span class="console-completion-label">{{ item.label }}</span>
          <span v-if="item.desc" class="console-completion-desc">{{ item.desc }}</span>
        </div>
      </div>
    </div>
  </div>
</template>
