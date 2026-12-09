<script setup lang="ts">
/**
 * 日程视图的时间筛选：左边快捷区间，右边双月区间日历，底部显示选中的区间并确认。
 * 按钮上直接显示当前区间。
 */
import { computed, reactive, ref, watch } from "vue";
import { CalendarDays } from "lucide-vue-next";
import { i18n } from "@language";
import SLPopover from "@components/common/SLPopover.vue";
import SLDateRangeCalendar from "@components/common/SLDateRangeCalendar.vue";
import { toDateKey } from "@utils/dateKey";
import { rangeBounds, type DateRange, type RangePreset } from "./filters";

const PRESETS: RangePreset[] = [
  "recent",
  "today",
  "yesterday",
  "last7",
  "last30",
  "next7",
  "custom",
];

const model = defineModel<DateRange>({ required: true });
const open = ref(false);
const calendar = ref<InstanceType<typeof SLDateRangeCalendar>>();

/** 打开期间的草稿，点“确定”才写回。 */
const draft = reactive<DateRange>({ ...model.value });

/** 快捷区间对应的起止日期（含首尾两天）。 */
function presetDays(preset: RangePreset): { from: string; to: string } {
  const bounds = rangeBounds({ ...draft, preset });
  const last = new Date(bounds.to);
  last.setDate(last.getDate() - 1);
  return { from: toDateKey(bounds.from), to: toDateKey(last) };
}

watch(open, (value) => {
  if (!value) return;
  Object.assign(draft, model.value);
  if (draft.preset !== "custom") Object.assign(draft, presetDays(draft.preset));
});

/** 在日历上点日期就变成自定义区间。 */
const draftFrom = computed({
  get: () => draft.from,
  set: (value: string) => {
    draft.from = value;
    draft.preset = "custom";
  },
});
const draftTo = computed({
  get: () => draft.to,
  set: (value: string) => {
    draft.to = value;
    draft.preset = "custom";
  },
});

function choose(preset: RangePreset) {
  draft.preset = preset;
  if (preset !== "custom") Object.assign(draft, presetDays(preset));
}

function formatDay(value: string, withYear = false): string {
  return new Date(`${value}T00:00:00`).toLocaleDateString(i18n.getLocale(), {
    year: withYear ? "numeric" : undefined,
    month: withYear ? "long" : "numeric",
    day: "numeric",
  });
}

const label = computed(() =>
  model.value.preset === "custom"
    ? i18n.t("automation.range_custom_label", {
        from: formatDay(model.value.from),
        to: formatDay(model.value.to),
      })
    : i18n.t(`automation.range_${model.value.preset}`),
);

const picking = computed(() => calendar.value?.picking ?? false);

const summary = computed(() => {
  if (picking.value) return i18n.t("automation.range_pick_end");
  if (draft.from === draft.to) return formatDay(draft.from, true);
  return i18n.t("automation.range_custom_label", {
    from: formatDay(draft.from, true),
    to: formatDay(draft.to, true),
  });
});

function apply() {
  if (picking.value) return;
  model.value = { ...draft };
  open.value = false;
}
</script>

<template>
  <SLPopover v-model:open="open">
    <template #trigger="{ toggle }">
      <button
        type="button"
        class="auto-tool-btn"
        :class="{ 'is-open': open }"
        :aria-expanded="open"
        @click="toggle"
      >
        <CalendarDays :size="15" />
        {{ label }}
      </button>
    </template>

    <div class="auto-range">
      <div class="auto-range-body">
        <div class="auto-range-presets" role="listbox">
          <button
            v-for="preset in PRESETS"
            :key="preset"
            type="button"
            role="option"
            class="auto-range-preset"
            :class="{ 'is-active': draft.preset === preset }"
            :aria-selected="draft.preset === preset"
            @click="choose(preset)"
          >
            {{ i18n.t(`automation.range_${preset}`) }}
          </button>
        </div>
        <SLDateRangeCalendar
          ref="calendar"
          v-model:from="draftFrom"
          v-model:to="draftTo"
          :months="2"
          class="auto-range-calendar"
        />
      </div>
      <div class="auto-range-footer">
        <span class="auto-range-summary" :class="{ 'is-hint': picking }">{{ summary }}</span>
        <cmz-button size="sm" variant="secondary" @click="open = false">
          {{ i18n.t("common.cancel") }}
        </cmz-button>
        <cmz-button size="sm" :disabled="picking" @click="apply">
          {{ i18n.t("automation.range_apply") }}
        </cmz-button>
      </div>
    </div>
  </SLPopover>
</template>
