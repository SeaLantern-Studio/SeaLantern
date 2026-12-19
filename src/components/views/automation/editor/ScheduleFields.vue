<script setup lang="ts">
/** 定时触发的表单行（嵌在编辑页的两列表单网格里）。 */
import { computed, ref } from "vue";
import { CalendarClock, CalendarDays, ChevronDown } from "lucide-vue-next";
import { i18n } from "@language";
import {
  validateSchedule,
  type ScheduleForm,
  type ScheduleKind,
} from "@components/views/automation/cronSchedule";
import { toDateKey } from "@utils/dateKey";
import {
  describeSchedule,
  formatDateTime,
  formatLongDate,
  scheduleTimeZone,
  zoneLabel,
} from "../scheduleText";
import SLPopover from "@components/common/SLPopover.vue";
import SLDateRangeCalendar from "@components/common/SLDateRangeCalendar.vue";
import SLTimeInput from "@components/common/SLTimeInput.vue";
import NumberField from "./NumberField.vue";

const props = defineProps<{
  schedule: ScheduleForm;
  errors: Partial<
    Record<"date" | "time" | "weekdays" | "expression" | "interval" | "minute", string>
  >;
  /** 下次执行时间，后端按正在编辑的内容算的；算不出来（写法有误、时间已过）时为空。 */
  nextRunAt: string | null;
  /** 定时按哪个时区算（后端本机的）；取不到时为空。 */
  timeZone: string | null;
  /** 「每隔几分钟」的上限（后端给的）；还没查到时为 0，不显示说明。 */
  intervalMax: number;
}>();

const emit = defineEmits<{ expressionBlur: [] }>();

const KINDS: ScheduleKind[] = ["interval", "hourly", "daily", "weekly", "once", "custom"];
const kindTabs = computed(() =>
  KINDS.map((kind) => ({ key: kind, label: i18n.t(`automation.schedule_kind_${kind}`) })),
);

/** 周一在前、周日在后。 */
const weekdayOrder = [1, 2, 3, 4, 5, 6, 0];

/** 单次执行的日期：日历只有一个日期，from 和 to 都指向它。 */
const dateOpen = ref(false);
/** 定时按后端的时区算：网页端浏览器在别的时区时按后端的显示（见 scheduleTimeZone）。 */
const zone = computed(() => scheduleTimeZone(props.timeZone));
/** 后端那边的今天（单次执行最早能选的日期）。每次打开日期选择时重算：页面可能开着过了午夜。 */
const todayKey = computed(() =>
  dateOpen.value !== undefined && zone.value
    ? new Intl.DateTimeFormat("en-CA", { timeZone: zone.value }).format(new Date())
    : toDateKey(new Date()),
);
const dateModel = computed({
  get: () => props.schedule.date,
  set: (value: string) => (props.schedule.date = value),
});
const dateLabel = computed(() => {
  const [year, month, day] = props.schedule.date.split("-").map(Number);
  return year && month && day ? formatLongDate(new Date(year, month - 1, day)) : "";
});

function toggleWeekday(day: number) {
  const index = props.schedule.weekdays.indexOf(day);
  if (index >= 0) props.schedule.weekdays.splice(index, 1);
  else props.schedule.weekdays.push(day);
}

const summary = computed(() =>
  validateSchedule(props.schedule) === null ? describeSchedule(props.schedule) : "",
);
const nextRun = computed(() =>
  summary.value && props.nextRunAt ? new Date(props.nextRunAt) : null,
);
/** 时间都按本机时区；偏移取下次执行那一刻的（跨夏令时切换时和现在不同）。 */
const preview = computed(() => {
  if (!nextRun.value) return "";
  return i18n.t("automation.schedule_preview_next", {
    time: formatDateTime(nextRun.value, zone.value),
    zone: zoneLabel(nextRun.value, zone.value),
  });
});
</script>

<template>
  <div class="auto-field">
    <span class="auto-field-label">{{ i18n.t("automation.schedule_field_schedule") }}</span>
    <div class="auto-field-control">
      <cmz-tab-bar
        :model-value="schedule.kind"
        :tabs="kindTabs"
        class="auto-fit"
        :level="2"
        @update:model-value="schedule.kind = $event as ScheduleKind"
      />
    </div>
  </div>

  <div v-if="schedule.kind === 'interval'" class="auto-field">
    <span class="auto-field-label">{{ i18n.t("automation.schedule_interval_label") }}</span>
    <div class="auto-field-control">
      <div class="auto-inline">
        <span>{{ i18n.t("automation.schedule_interval_every") }}</span>
        <NumberField v-model="schedule.intervalMinutes" :invalid="!!errors.interval" />
        <span>{{ i18n.t("automation.schedule_interval_unit") }}</span>
        <p v-if="errors.interval" class="auto-error">{{ errors.interval }}</p>
      </div>
      <p v-if="intervalMax > 0" class="auto-hint">
        {{ i18n.t("automation.schedule_interval_hint", { max: intervalMax }) }}
      </p>
    </div>
  </div>

  <div v-else-if="schedule.kind === 'hourly'" class="auto-field">
    <span class="auto-field-label">{{ i18n.t("automation.schedule_time_at") }}</span>
    <div class="auto-field-control auto-inline">
      <span>{{ i18n.t("automation.schedule_hourly_at") }}</span>
      <NumberField v-model="schedule.minute" :invalid="!!errors.minute" />
      <span>{{ i18n.t("automation.schedule_hourly_unit") }}</span>
      <p v-if="errors.minute" class="auto-error">{{ errors.minute }}</p>
    </div>
  </div>

  <template
    v-else-if="schedule.kind === 'daily' || schedule.kind === 'weekly' || schedule.kind === 'once'"
  >
    <div v-if="schedule.kind === 'once'" class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.schedule_date") }}</span>
      <div class="auto-field-control">
        <SLPopover v-model:open="dateOpen">
          <template #trigger="{ toggle }">
            <button
              type="button"
              class="auto-date-trigger"
              :class="{ 'is-open': dateOpen }"
              :aria-expanded="dateOpen"
              @click="toggle"
            >
              <CalendarDays :size="15" class="auto-date-trigger-icon" />
              <span class="auto-date-trigger-text">{{ dateLabel }}</span>
              <ChevronDown :size="15" class="auto-date-trigger-chevron" />
            </button>
          </template>
          <div class="auto-date-panel">
            <SLDateRangeCalendar
              v-model:from="dateModel"
              v-model:to="dateModel"
              single
              :min="todayKey"
              @pick="dateOpen = false"
            />
          </div>
        </SLPopover>
        <p v-if="errors.date" class="auto-error">{{ errors.date }}</p>
      </div>
    </div>
    <div v-if="schedule.kind === 'weekly'" class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.schedule_weekdays") }}</span>
      <div class="auto-field-control">
        <div class="auto-weekdays">
          <button
            v-for="day in weekdayOrder"
            :key="day"
            type="button"
            class="auto-weekday"
            :class="{ 'is-active': schedule.weekdays.includes(day) }"
            :aria-pressed="schedule.weekdays.includes(day)"
            @click="toggleWeekday(day)"
          >
            {{ i18n.t(`automation.schedule_weekday_${day}`) }}
          </button>
        </div>
        <p v-if="errors.weekdays" class="auto-error">{{ errors.weekdays }}</p>
      </div>
    </div>
    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.schedule_time_at") }}</span>
      <div class="auto-field-control">
        <SLTimeInput v-model="schedule.time" :invalid="!!errors.time" />
        <p v-if="errors.time" class="auto-error">{{ errors.time }}</p>
      </div>
    </div>
  </template>

  <div v-else class="auto-field">
    <span class="auto-field-label">
      {{ i18n.t("automation.schedule_expression") }}<span class="auto-required">*</span>
    </span>
    <div class="auto-field-control" @focusout="emit('expressionBlur')">
      <cmz-input
        v-model="schedule.expression"
        placeholder="0 0 4 * * *"
        class="auto-mono"
        :invalid="!!errors.expression"
      />
      <p v-if="errors.expression" class="auto-error">{{ errors.expression }}</p>
      <p class="auto-hint">
        {{ i18n.t("automation.schedule_expression_hint", { zone: zoneLabel(undefined, zone) }) }}
      </p>
    </div>
  </div>

  <div v-if="summary" class="auto-field">
    <span class="auto-field-label" aria-hidden="true"></span>
    <div class="auto-field-control">
      <div class="auto-summary" aria-live="polite">
        <CalendarClock :size="16" class="auto-summary-icon" />
        <span class="auto-summary-text">{{ summary }}</span>
        <span v-if="preview" class="auto-summary-preview">{{ preview }}</span>
      </div>
    </div>
  </div>
</template>
