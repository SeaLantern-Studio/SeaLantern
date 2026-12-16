<script setup lang="ts">
/**
 * 时间输入：输入框可以直接输入（4:30、0430、16.30 都认），上下方向键按光标所在的
 * 时或分加减 1；下拉面板是并排的“时”“分”两列，点一下立即生效，选中项滚到列顶。
 * 值用 "HH:MM" 表示。
 */
import { computed, nextTick, ref, watch } from "vue";
import { Clock } from "lucide-vue-next";
import { i18n } from "@language";
import SLPopover from "./SLPopover.vue";

const model = defineModel<string>({ required: true });

withDefaults(defineProps<{ invalid?: boolean }>(), { invalid: false });

const pad = (value: number) => String(value).padStart(2, "0");
const HOURS = Array.from({ length: 24 }, (_, h) => h);
const MINUTES = Array.from({ length: 60 }, (_, m) => m);

/** 把各种写法整理成 "HH:MM"，认不出来时返回 null。 */
function normalize(text: string): string | null {
  const value = text.trim().replace(/[：.\s]/g, ":");
  const match = /^(\d{1,2})(?::(\d{1,2}))?$/.exec(value) ?? /^(\d{1,2})(\d{2})$/.exec(value);
  if (!match) return null;
  const hours = Number(match[1]);
  const minutes = Number(match[2] ?? 0);
  if (hours > 23 || minutes > 59) return null;
  return `${pad(hours)}:${pad(minutes)}`;
}

/**
 * 当前值的本地副本：v-model 写回要等父组件下一轮渲染才生效，
 * 连着点“时”和“分”时第二下要基于第一下的结果。
 */
const current = ref(model.value);
watch(model, (value) => (current.value = value));

const parts = computed(() => {
  const [hours, minutes] = (normalize(current.value) ?? "00:00").split(":").map(Number);
  return { hours, minutes };
});

function emitValue(value: string) {
  current.value = value;
  model.value = value;
}

const open = ref(false);
const draft = ref(model.value);
const inputRef = ref<HTMLInputElement>();
const hourList = ref<HTMLElement>();
const minuteList = ref<HTMLElement>();

watch(model, (value) => {
  if (document.activeElement !== inputRef.value) draft.value = value;
});

/** 选中项滚到列顶，和 Ant Design、MUI 的多列时间面板一致。 */
function scrollColumns(smooth: boolean) {
  for (const [list, value] of [
    [hourList.value, parts.value.hours],
    [minuteList.value, parts.value.minutes],
  ] as const) {
    const item = list?.children[value] as HTMLElement | undefined;
    if (list && item) {
      list.scrollTo({ top: item.offsetTop - 4, behavior: smooth ? "smooth" : "auto" });
    }
  }
}

watch(open, async (value) => {
  if (!value) return;
  await nextTick();
  scrollColumns(false);
});

function set(hours: number, minutes: number) {
  const value = `${pad(hours)}:${pad(minutes)}`;
  emitValue(value);
  draft.value = value;
  nextTick(() => scrollColumns(true));
}

function commit() {
  const value = normalize(draft.value);
  if (value) emitValue(value);
  draft.value = value ?? current.value;
}

function onInput() {
  const value = normalize(draft.value);
  if (value && value !== current.value) {
    emitValue(value);
    nextTick(() => scrollColumns(true));
  }
}

function onKeydown(event: KeyboardEvent) {
  if (event.key === "ArrowUp" || event.key === "ArrowDown") {
    event.preventDefault();
    commit();
    const delta = event.key === "ArrowUp" ? 1 : -1;
    const caret = inputRef.value?.selectionStart ?? 0;
    const { hours, minutes } = parts.value;
    // 光标在冒号前改小时，在冒号后改分钟，到头循环
    if (caret <= 2) set((hours + delta + 24) % 24, minutes);
    else set(hours, (minutes + delta + 60) % 60);
    nextTick(() => inputRef.value?.setSelectionRange(caret, caret));
  } else if (event.key === "Enter") {
    event.preventDefault();
    commit();
    open.value = false;
  }
  // Esc 由 SLPopover 接住并收起面板（不往外传），这里收不到
}

function onBlur() {
  commit();
  open.value = false;
}
</script>

<template>
  <SLPopover v-model:open="open">
    <template #trigger>
      <label class="sl-time-input" :class="{ 'is-open': open, 'is-invalid': invalid }">
        <Clock :size="15" class="sl-time-input-icon" />
        <input
          ref="inputRef"
          v-model="draft"
          type="text"
          inputmode="numeric"
          maxlength="5"
          autocomplete="off"
          spellcheck="false"
          @focus="open = true"
          @click="open = true"
          @input="onInput"
          @keydown="onKeydown"
          @blur="onBlur"
        />
      </label>
    </template>
    <!-- mousedown 阻止默认行为：点面板时输入框不失焦，面板不会被关掉 -->
    <div class="sl-time-panel" @mousedown.prevent>
      <ul
        ref="hourList"
        class="sl-time-column"
        :aria-label="i18n.t('automation.time_input_hour')"
        role="listbox"
      >
        <li
          v-for="hour in HOURS"
          :key="hour"
          role="option"
          class="sl-time-cell"
          :class="{ 'is-selected': hour === parts.hours }"
          :aria-selected="hour === parts.hours"
          @click="set(hour, parts.minutes)"
        >
          {{ pad(hour) }}
        </li>
      </ul>
      <ul
        ref="minuteList"
        class="sl-time-column"
        :aria-label="i18n.t('automation.time_input_minute')"
        role="listbox"
      >
        <li
          v-for="minute in MINUTES"
          :key="minute"
          role="option"
          class="sl-time-cell"
          :class="{ 'is-selected': minute === parts.minutes }"
          :aria-selected="minute === parts.minutes"
          @click="set(parts.hours, minute)"
        >
          {{ pad(minute) }}
        </li>
      </ul>
    </div>
  </SLPopover>
</template>

<style scoped>
.sl-time-input {
  display: inline-flex;
  align-items: center;
  gap: var(--sl-space-sm);
  width: 120px;
  height: 36px;
  padding: 0 12px;
  border: 1px solid var(--sl-border);
  border-radius: var(--sl-radius-md);
  background: var(--sl-surface);
  cursor: text;
  transition: border-color 0.15s ease;
}

.sl-time-input:hover,
.sl-time-input.is-open {
  border-color: var(--sl-primary);
}

.sl-time-input.is-invalid {
  border-color: var(--sl-error);
}

.sl-time-input-icon {
  flex-shrink: 0;
  color: var(--sl-text-tertiary);
}

.sl-time-input input {
  flex: 1;
  min-width: 0;
  padding: 0;
  border: none;
  outline: none;
  background: transparent;
  font: inherit;
  font-size: var(--sl-font-size-sm);
  font-variant-numeric: tabular-nums;
  color: var(--sl-text-primary);
}

/* 两列并排，每列显示约 7 项；列尾留白，最后几项也能滚到列顶 */
.sl-time-panel {
  --cell: 28px;
  display: flex;
  height: calc(var(--cell) * 7 + 8px);
}

.sl-time-column {
  width: 60px;
  margin: 0;
  padding: 4px;
  overflow-y: auto;
  list-style: none;
  scrollbar-width: none;
}

.sl-time-column::-webkit-scrollbar {
  display: none;
}

.sl-time-column::after {
  content: "";
  display: block;
  height: calc(var(--cell) * 6);
}

.sl-time-column + .sl-time-column {
  border-left: 1px solid var(--sl-border-light);
}

.sl-time-cell {
  display: flex;
  align-items: center;
  justify-content: center;
  height: var(--cell);
  border-radius: var(--sl-radius-sm);
  font-size: var(--sl-font-size-sm);
  font-variant-numeric: tabular-nums;
  color: var(--sl-text-primary);
  cursor: pointer;
}

.sl-time-cell:hover {
  background: var(--sl-bg-secondary);
}

.sl-time-cell.is-selected {
  background: var(--sl-primary-bg);
  color: var(--sl-primary);
  font-weight: 600;
}
</style>
