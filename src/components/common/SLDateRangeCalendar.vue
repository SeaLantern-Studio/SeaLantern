<script setup lang="ts">
/**
 * 日期区间日历：点第一下定开始日期，再点一下定结束日期（点得比开始早会自动对调），
 * 选结束日期时悬停会预览区间。日期用 YYYY-MM-DD 字符串表示，含首尾两天。
 *
 * `months` 设为 2 时并排显示相邻两个月，左边的月份带“上个月”，右边的带“下个月”。
 * `single` 时只选一天（from 和 to 相同），点一下就选定并触发 `pick`；
 * `min` 之前的日期不能选。
 */
import { computed, ref, watch } from "vue";
import { ChevronLeft, ChevronRight } from "lucide-vue-next";
import { i18n } from "@language";

const from = defineModel<string>("from", { required: true });
const to = defineModel<string>("to", { required: true });

const props = withDefaults(
  defineProps<{ weekStartsOn?: 0 | 1; months?: 1 | 2; single?: boolean; min?: string }>(),
  { weekStartsOn: 1, months: 1, single: false, min: "" },
);

const emit = defineEmits<{
  /** single 模式下选定了一天。 */
  pick: [key: string];
}>();

const pad = (value: number) => String(value).padStart(2, "0");
const toKey = (date: Date) =>
  `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
const fromKey = (key: string) => new Date(`${key}T00:00:00`);
/** 从公元 0 年起的月序号，方便比较和加减。 */
const monthIndex = (date: Date) => date.getFullYear() * 12 + date.getMonth();
const monthFromIndex = (index: number) => new Date(Math.floor(index / 12), index % 12, 1);

/** 第一个显示的月份的序号。 */
const anchor = ref(fitAnchor());
/** 已点了开始、还没点结束。 */
const picking = ref(false);
const hovered = ref<string | null>(null);

/**
 * 让区间落在显示范围里：首尾都已可见就不动；否则尽量把结束日期放在最后一个月，
 * 区间太长放不下时从开始日期所在的月份显示。
 */
function fitAnchor(current?: number): number {
  const today = monthIndex(new Date());
  if (!from.value || !to.value) return today;
  const start = monthIndex(fromKey(from.value));
  const end = monthIndex(fromKey(to.value));
  const last = props.months - 1;
  if (current !== undefined && start >= current && end <= current + last) return current;
  return end - last <= start ? end - last : start;
}

// 外部改了区间（例如点了快捷区间）时，把它挪进视野
watch([from, to], () => {
  if (!picking.value) anchor.value = fitAnchor(anchor.value);
});

const todayKey = toKey(new Date());

const weekdays = computed(() =>
  Array.from({ length: 7 }, (_, index) =>
    // 2024-01-01 是周一，2023-12-31 是周日
    new Date(2024, 0, index + (props.weekStartsOn === 1 ? 1 : 0)).toLocaleDateString(
      i18n.getLocale(),
      { weekday: "narrow" },
    ),
  ),
);

/** 每个月 6 行 7 列，前后用相邻月份的日期补齐。 */
const panes = computed(() =>
  Array.from({ length: props.months }, (_, offset) => {
    const first = monthFromIndex(anchor.value + offset);
    const lead = (first.getDay() - props.weekStartsOn + 7) % 7;
    const daysInMonth = new Date(first.getFullYear(), first.getMonth() + 1, 0).getDate();
    return {
      key: monthIndex(first),
      title: first.toLocaleDateString(i18n.getLocale(), { year: "numeric", month: "long" }),
      days: Array.from({ length: 42 }, (_cell, index) => {
        const date = new Date(first.getFullYear(), first.getMonth(), index - lead + 1);
        const day = date.getDate();
        const outside = date.getMonth() !== first.getMonth();
        return {
          key: toKey(date),
          day,
          outside,
          // 区间底色在行首行尾、月初月末收成圆角
          edgeStart: index % 7 === 0 || (!outside && day === 1),
          edgeEnd: index % 7 === 6 || (!outside && day === daysInMonth),
        };
      }),
    };
  }),
);

/** 当前要高亮的区间：选结束日期时用悬停位置预览。 */
const span = computed(() => {
  if (picking.value) {
    const end = hovered.value ?? from.value;
    return end < from.value ? [end, from.value] : [from.value, end];
  }
  return [from.value, to.value];
});

function select(key: string) {
  if (props.min && key < props.min) return;
  if (props.single) {
    from.value = key;
    to.value = key;
    emit("pick", key);
    return;
  }
  if (!picking.value) {
    picking.value = true;
    from.value = key;
    to.value = key;
    return;
  }
  if (key < from.value) {
    to.value = from.value;
    from.value = key;
  } else {
    to.value = key;
  }
  picking.value = false;
  hovered.value = null;
}

function dayClass(cell: { key: string; outside: boolean; edgeStart: boolean; edgeEnd: boolean }) {
  const [start, end] = span.value;
  const inSpan = cell.key >= start && cell.key <= end;
  return {
    // 并排两个月时补位的日期会和隔壁重复，直接留空
    "is-hidden": cell.outside && props.months > 1,
    "is-outside": cell.outside,
    "is-today": cell.key === todayKey,
    "is-disabled": !!props.min && cell.key < props.min,
    "is-in-range": inSpan,
    "is-start": cell.key === start,
    "is-end": cell.key === end,
    "is-edge-start": inSpan && cell.edgeStart,
    "is-edge-end": inSpan && cell.edgeEnd,
  };
}

defineExpose({
  /** 只点了开始日期、还没点结束日期。 */
  picking,
});
</script>

<template>
  <div class="sl-calendar" @mouseleave="hovered = null">
    <div v-for="(pane, index) in panes" :key="pane.key" class="sl-calendar-month">
      <div class="sl-calendar-header">
        <button
          v-if="index === 0"
          type="button"
          class="sl-calendar-nav"
          :aria-label="i18n.t('common.prev_month')"
          @click="anchor -= 1"
        >
          <ChevronLeft :size="16" />
        </button>
        <span v-else class="sl-calendar-nav-space"></span>
        <span class="sl-calendar-title">{{ pane.title }}</span>
        <button
          v-if="index === panes.length - 1"
          type="button"
          class="sl-calendar-nav"
          :aria-label="i18n.t('common.next_month')"
          @click="anchor += 1"
        >
          <ChevronRight :size="16" />
        </button>
        <span v-else class="sl-calendar-nav-space"></span>
      </div>

      <div class="sl-calendar-grid" role="grid" :aria-label="pane.title">
        <span v-for="(name, i) in weekdays" :key="`w${i}`" class="sl-calendar-weekday">
          {{ name }}
        </span>
        <button
          v-for="cell in pane.days"
          :key="cell.key"
          type="button"
          class="sl-calendar-day"
          :class="dayClass(cell)"
          :tabindex="cell.outside && months > 1 ? -1 : 0"
          :aria-pressed="cell.key === span[0] || cell.key === span[1]"
          :disabled="!!min && cell.key < min"
          @click="select(cell.key)"
          @mouseenter="hovered = cell.key"
        >
          <span>{{ cell.day }}</span>
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.sl-calendar {
  --cal-band: color-mix(in srgb, var(--sl-primary) 14%, transparent);
  display: flex;
  gap: var(--sl-space-lg);
  user-select: none;
}

.sl-calendar-month {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-xs);
}

.sl-calendar-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.sl-calendar-title {
  font-size: var(--sl-font-size-sm);
  font-weight: 600;
  color: var(--sl-text-primary);
}

.sl-calendar-nav,
.sl-calendar-nav-space {
  width: 28px;
  height: 28px;
}

.sl-calendar-nav {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0;
  border: none;
  border-radius: var(--sl-radius-sm);
  background: transparent;
  color: var(--sl-text-secondary);
  cursor: pointer;
}

.sl-calendar-nav:hover {
  background: var(--sl-bg-secondary);
  color: var(--sl-text-primary);
}

.sl-calendar-grid {
  display: grid;
  grid-template-columns: repeat(7, 36px);
  row-gap: 2px;
}

.sl-calendar-weekday {
  padding: 4px 0;
  font-size: var(--sl-font-size-xs);
  color: var(--sl-text-tertiary);
  text-align: center;
}

/* 区间底色画在整格上，首尾两天是实心圆，中间连成一条 */
.sl-calendar-day {
  display: flex;
  align-items: center;
  justify-content: center;
  height: 32px;
  padding: 0;
  border: none;
  background: transparent;
  font: inherit;
  font-size: var(--sl-font-size-sm);
  font-variant-numeric: tabular-nums;
  color: var(--sl-text-primary);
  cursor: pointer;
}

.sl-calendar-day > span {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  border-radius: var(--sl-radius-full);
}

.sl-calendar-day:not(.is-start, .is-end):hover > span {
  background: var(--sl-bg-secondary);
}

.sl-calendar-day:focus-visible {
  outline: none;
}

.sl-calendar-day:focus-visible > span {
  box-shadow: 0 0 0 2px var(--sl-primary);
}

.sl-calendar-day.is-outside {
  color: var(--sl-text-tertiary);
}

.sl-calendar-day.is-disabled {
  color: var(--sl-text-tertiary);
  opacity: 0.45;
  cursor: default;
}

.sl-calendar-day.is-disabled:hover > span {
  background: transparent;
}

.sl-calendar-day.is-hidden {
  visibility: hidden;
  pointer-events: none;
}

.sl-calendar-day.is-today > span {
  box-shadow: inset 0 0 0 1px var(--sl-primary);
}

.sl-calendar-day.is-in-range {
  background: var(--cal-band);
}

.sl-calendar-day.is-in-range:not(.is-start, .is-end):hover > span {
  background: color-mix(in srgb, var(--sl-primary) 24%, transparent);
}

.sl-calendar-day.is-edge-start {
  border-top-left-radius: var(--sl-radius-full);
  border-bottom-left-radius: var(--sl-radius-full);
}

.sl-calendar-day.is-edge-end {
  border-top-right-radius: var(--sl-radius-full);
  border-bottom-right-radius: var(--sl-radius-full);
}

/* 首尾两天只在朝区间内侧的半边铺底色 */
.sl-calendar-day.is-start {
  background: linear-gradient(to right, transparent 50%, var(--cal-band) 50%);
}

.sl-calendar-day.is-end {
  background: linear-gradient(to left, transparent 50%, var(--cal-band) 50%);
}

.sl-calendar-day.is-start.is-end,
.sl-calendar-day.is-start.is-edge-end,
.sl-calendar-day.is-end.is-edge-start {
  background: transparent;
}

.sl-calendar-day.is-start > span,
.sl-calendar-day.is-end > span {
  background: var(--sl-primary);
  color: var(--sl-text-inverse, #fff);
  font-weight: 600;
}
</style>
