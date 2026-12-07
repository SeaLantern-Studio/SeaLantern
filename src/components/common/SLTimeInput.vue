<script setup lang="ts">
/**
 * 时间输入：可以直接输入（4:30、0430、16.30 都认），也可以从下拉列表里选。
 * 列表每 30 分钟一项，打开时滚到当前值附近；当前值不在整半点上时也插进列表里，
 * 方便看出选中的是哪一项。值用 "HH:MM" 表示。
 */
import { computed, nextTick, ref, watch } from "vue";
import { Check, Clock } from "lucide-vue-next";
import SLPopover from "./SLPopover.vue";

const model = defineModel<string>({ required: true });

const props = withDefaults(defineProps<{ step?: number; invalid?: boolean }>(), {
  step: 30,
  invalid: false,
});

const pad = (value: number) => String(value).padStart(2, "0");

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

const options = computed(() => {
  const list: string[] = [];
  for (let minutes = 0; minutes < 1440; minutes += props.step) {
    list.push(`${pad(Math.floor(minutes / 60))}:${pad(minutes % 60)}`);
  }
  if (normalize(model.value) && !list.includes(model.value)) {
    return [...list, model.value].toSorted();
  }
  return list;
});

const open = ref(false);
const draft = ref(model.value);
/** 键盘上下移动时高亮的那一项。 */
const active = ref(-1);
const listRef = ref<HTMLElement>();

watch(model, (value) => {
  if (!open.value) draft.value = value;
});

/** 输入框里的值对应列表里最接近的一项。 */
function nearestIndex(text: string): number {
  const value = normalize(text) ?? model.value;
  const index = options.value.findIndex((option) => option >= value);
  return index < 0 ? options.value.length - 1 : index;
}

function scrollToActive(center: boolean) {
  const list = listRef.value;
  const item = list?.children[active.value] as HTMLElement | undefined;
  if (!list || !item) return;
  if (center) {
    list.scrollTop = item.offsetTop - list.clientHeight / 2 + item.offsetHeight / 2;
  } else {
    item.scrollIntoView({ block: "nearest" });
  }
}

watch(open, async (value) => {
  if (!value) return;
  active.value = nearestIndex(draft.value);
  await nextTick();
  scrollToActive(true);
});

function commit() {
  const value = normalize(draft.value);
  if (value) model.value = value;
  draft.value = value ?? model.value;
}

function choose(option: string) {
  model.value = option;
  draft.value = option;
  open.value = false;
}

function onInput() {
  // 边输入边把列表滚到对应位置
  active.value = nearestIndex(draft.value);
  if (!open.value) open.value = true;
  else nextTick(() => scrollToActive(true));
}

function onKeydown(event: KeyboardEvent) {
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    if (!open.value) {
      open.value = true;
      return;
    }
    const delta = event.key === "ArrowDown" ? 1 : -1;
    active.value = Math.min(Math.max(active.value + delta, 0), options.value.length - 1);
    scrollToActive(false);
  } else if (event.key === "Enter") {
    event.preventDefault();
    // 输入了能认出来的时间就用输入的，否则用高亮的那一项
    if (normalize(draft.value) && draft.value !== model.value) {
      commit();
      open.value = false;
    } else if (open.value && options.value[active.value]) {
      choose(options.value[active.value]);
    }
  } else if (event.key === "Escape") {
    draft.value = model.value;
    open.value = false;
  }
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
    <ul ref="listRef" class="sl-time-list" role="listbox">
      <li
        v-for="(option, index) in options"
        :key="option"
        role="option"
        class="sl-time-option"
        :class="{ 'is-active': index === active, 'is-selected': option === model }"
        :aria-selected="option === model"
        @mousedown.prevent="choose(option)"
        @mouseenter="active = index"
      >
        <span>{{ option }}</span>
        <Check v-if="option === model" :size="14" class="sl-time-check" />
      </li>
    </ul>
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

/* 列表和输入框同宽，一屏显示约 7 项 */
.sl-time-list {
  width: 120px;
  max-height: 220px;
  margin: 0;
  padding: 4px;
  overflow-y: auto;
  list-style: none;
  scrollbar-width: thin;
}

.sl-time-option {
  display: flex;
  align-items: center;
  justify-content: space-between;
  height: 28px;
  padding: 0 8px;
  border-radius: var(--sl-radius-sm);
  font-size: var(--sl-font-size-sm);
  font-variant-numeric: tabular-nums;
  color: var(--sl-text-primary);
  cursor: pointer;
}

.sl-time-option.is-active {
  background: var(--sl-bg-secondary);
}

.sl-time-option.is-selected {
  color: var(--sl-primary);
  font-weight: 500;
}

.sl-time-check {
  flex-shrink: 0;
}
</style>
