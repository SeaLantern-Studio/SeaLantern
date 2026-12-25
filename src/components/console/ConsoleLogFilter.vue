<script setup lang="ts">
import { computed, reactive, ref, watch } from "vue";
import { Filter } from "lucide-vue-next";
import type { ConsoleLogLevel } from "@api/server";
import SLDateRangeCalendar from "@components/common/SLDateRangeCalendar.vue";
import SLPopover from "@components/common/SLPopover.vue";
import SLTimeInput from "@components/common/SLTimeInput.vue";
import SLTooltip from "@components/common/SLTooltip.vue";
import {
  emptyFilter,
  rangeBounds,
  toQuery,
  type LogFilter,
  type LogTimePreset,
} from "@components/console/logFilter";
import { i18n } from "@language";

const LEVELS: ConsoleLogLevel[] = [
  "error",
  "warning",
  "success",
  "info",
  "notice",
  "debug",
  "none",
];
/** 来源标识见 docs/design/console-log.md。 */
const SOURCES = [
  { id: "server", label: "console.filter_source_server" },
  { id: "sealantern", label: "console.filter_source_app" },
  { id: "sealantern::user", label: "console.filter_source_user" },
  { id: "sealantern::automation", label: "console.filter_source_automation" },
];
const TIMES: LogTimePreset[] = ["any", "10m", "1h", "today", "custom"];

const filter = defineModel<LogFilter>({ required: true });
const open = ref(false);
const active = computed(() => toQuery(filter.value) !== undefined);

function toggled<T>(list: T[], item: T): T[] {
  return list.includes(item) ? list.filter((other) => other !== item) : [...list, item];
}

function toggleLevel(level: ConsoleLogLevel) {
  filter.value = { ...filter.value, levels: toggled(filter.value.levels, level) };
}

function toggleSource(source: string) {
  filter.value = { ...filter.value, sources: toggled(filter.value.sources, source) };
}

function chooseTime(time: LogTimePreset) {
  Object.assign(range, filter.value.range);
  filter.value = { ...filter.value, time };
}

// 自定义时间段先改草稿，选完结束日期、首尾没有颠倒时才生效
const calendar = ref<InstanceType<typeof SLDateRangeCalendar>>();
const range = reactive({ ...filter.value.range });
const rangeInvalid = computed(() => {
  const { from, to } = rangeBounds(range);
  return !calendar.value?.picking && from >= to;
});

watch(open, (value) => {
  if (value) Object.assign(range, filter.value.range);
});

watch([range, () => calendar.value?.picking], () => {
  if (filter.value.time !== "custom" || calendar.value?.picking || rangeInvalid.value) return;
  const current = filter.value.range;
  if (Object.entries(range).every(([key, value]) => current[key as keyof typeof range] === value)) {
    return;
  }
  filter.value = { ...filter.value, range: { ...range } };
});
</script>

<template>
  <SLPopover v-model:open="open" align="end">
    <template #trigger="{ toggle }">
      <SLTooltip :content="i18n.t('console.filter_log')">
        <cmz-button
          :class="{ 'console-filter-btn--active': active }"
          variant="ghost"
          size="sm"
          icon-only
          :aria-label="i18n.t('console.filter_log')"
          :aria-expanded="open"
          @click="toggle"
        >
          <Filter :size="16" />
        </cmz-button>
      </SLTooltip>
    </template>

    <div class="console-filter-panel">
      <div class="console-filter-main">
        <span class="console-filter-title">{{ i18n.t("console.filter_level") }}</span>
        <div class="console-filter-options">
          <button
            v-for="level in LEVELS"
            :key="level"
            type="button"
            class="console-filter-option"
            :class="[
              `console-filter-option--${level}`,
              { 'is-selected': filter.levels.includes(level) },
            ]"
            :aria-pressed="filter.levels.includes(level)"
            @click="toggleLevel(level)"
          >
            {{ level === "none" ? i18n.t("console.filter_level_none") : level.toUpperCase() }}
          </button>
        </div>

        <span class="console-filter-title">{{ i18n.t("console.filter_source") }}</span>
        <div class="console-filter-options">
          <button
            v-for="source in SOURCES"
            :key="source.id"
            type="button"
            class="console-filter-option"
            :class="{ 'is-selected': filter.sources.includes(source.id) }"
            :aria-pressed="filter.sources.includes(source.id)"
            @click="toggleSource(source.id)"
          >
            {{ i18n.t(source.label) }}
          </button>
        </div>

        <span class="console-filter-title">{{ i18n.t("console.filter_time") }}</span>
        <div class="console-filter-options">
          <button
            v-for="time in TIMES"
            :key="time"
            type="button"
            class="console-filter-option"
            :class="{ 'is-selected': filter.time === time }"
            :aria-pressed="filter.time === time"
            @click="chooseTime(time)"
          >
            {{ i18n.t(`console.filter_time_${time}`) }}
          </button>
        </div>

        <button
          type="button"
          class="console-filter-clear"
          :disabled="!active"
          @click="filter = emptyFilter()"
        >
          {{ i18n.t("console.clear_filter") }}
        </button>
      </div>

      <div v-if="filter.time === 'custom'" class="console-filter-custom">
        <SLDateRangeCalendar
          ref="calendar"
          v-model:from="range.fromDate"
          v-model:to="range.toDate"
        />
        <div class="console-filter-times">
          <div class="console-filter-time">
            {{ i18n.t("console.filter_time_from") }}
            <SLTimeInput v-model="range.fromTime" :invalid="rangeInvalid" />
          </div>
          <div class="console-filter-time">
            {{ i18n.t("console.filter_time_to") }}
            <SLTimeInput v-model="range.toTime" :invalid="rangeInvalid" />
          </div>
        </div>
        <span v-if="rangeInvalid" class="console-filter-error">
          {{ i18n.t("console.filter_time_invalid") }}
        </span>
      </div>
    </div>
  </SLPopover>
</template>
