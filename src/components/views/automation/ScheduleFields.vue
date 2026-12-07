<script setup lang="ts">
/** 定时触发的表单行（嵌在编辑页的两列表单网格里）。 */
import { computed, ref } from "vue";
import { CalendarClock, CalendarDays, ChevronDown } from "lucide-vue-next";
import { i18n } from "@language";
import {
  INTERVAL_OPTIONS,
  previewNextRun,
  toDateKey,
  validateSchedule,
  type ScheduleForm,
  type ScheduleKind,
} from "@utils/cronSchedule";
import {
  describeSchedule,
  formatDateTime,
  formatLongDate,
} from "@components/views/cron/scheduleText";
import SLPopover from "@components/common/SLPopover.vue";
import SLDateRangeCalendar from "@components/common/SLDateRangeCalendar.vue";
import SLTimeInput from "@components/common/SLTimeInput.vue";

const props = defineProps<{
  schedule: ScheduleForm;
  errors: Partial<Record<"date" | "time" | "weekdays" | "expression", string>>;
}>();

const emit = defineEmits<{ expressionBlur: [] }>();

const KINDS: ScheduleKind[] = ["interval", "hourly", "daily", "weekly", "once", "custom"];
const kindTabs = computed(() =>
  KINDS.map((kind) => ({ key: kind, label: i18n.t(`cron.kind_${kind}`) })),
);

/** 周一在前、周日在后。 */
const weekdayOrder = [1, 2, 3, 4, 5, 6, 0];

const pad = (value: number) => String(value).padStart(2, "0");
const intervalOptions = INTERVAL_OPTIONS.map((n) => ({ value: n, label: String(n) }));
const hourlyMinuteOptions = Array.from({ length: 60 }, (_, m) => ({ value: m, label: pad(m) }));

/** 单次执行的日期：日历只有一个日期，from 和 to 都指向它。 */
const dateOpen = ref(false);
const todayKey = toDateKey(new Date());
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
const preview = computed(() => {
  if (props.schedule.kind === "custom") return i18n.t("cron.preview_custom");
  const next = previewNextRun(props.schedule);
  return next ? i18n.t("cron.preview_next", { time: formatDateTime(next) }) : "";
});
</script>

<template>
  <div class="auto-field">
    <span class="auto-field-label">{{ i18n.t("cron.field_schedule") }}</span>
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
    <span class="auto-field-label">{{ i18n.t("cron.interval_label") }}</span>
    <div class="auto-field-control auto-inline">
      <span>{{ i18n.t("cron.interval_every") }}</span>
      <cmz-select
        :model-value="schedule.intervalMinutes"
        :options="intervalOptions"
        class="auto-select-narrow"
        @update:model-value="(v: string | number) => (schedule.intervalMinutes = Number(v))"
      />
      <span>{{ i18n.t("cron.interval_unit") }}</span>
    </div>
  </div>

  <div v-else-if="schedule.kind === 'hourly'" class="auto-field">
    <span class="auto-field-label">{{ i18n.t("cron.time_at") }}</span>
    <div class="auto-field-control auto-inline">
      <span>{{ i18n.t("cron.hourly_at") }}</span>
      <cmz-select
        :model-value="schedule.minute"
        :options="hourlyMinuteOptions"
        max-height="220px"
        class="auto-select-narrow"
        @update:model-value="(v: string | number) => (schedule.minute = Number(v))"
      />
      <span>{{ i18n.t("cron.hourly_unit") }}</span>
    </div>
  </div>

  <template
    v-else-if="schedule.kind === 'daily' || schedule.kind === 'weekly' || schedule.kind === 'once'"
  >
    <div v-if="schedule.kind === 'once'" class="auto-field">
      <span class="auto-field-label">{{ i18n.t("cron.date") }}</span>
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
      <span class="auto-field-label">{{ i18n.t("cron.weekdays") }}</span>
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
            {{ i18n.t(`cron.weekday_${day}`) }}
          </button>
        </div>
        <p v-if="errors.weekdays" class="auto-error">{{ errors.weekdays }}</p>
      </div>
    </div>
    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("cron.time_at") }}</span>
      <div class="auto-field-control">
        <SLTimeInput v-model="schedule.time" :invalid="!!errors.time" />
        <p v-if="errors.time" class="auto-error">{{ errors.time }}</p>
      </div>
    </div>
  </template>

  <div v-else class="auto-field">
    <span class="auto-field-label">
      {{ i18n.t("cron.expression") }}<span class="auto-required">*</span>
    </span>
    <div class="auto-field-control" @focusout="emit('expressionBlur')">
      <cmz-input
        v-model="schedule.expression"
        placeholder="0 0 4 * * *"
        class="auto-mono"
        :invalid="!!errors.expression"
      />
      <p v-if="errors.expression" class="auto-error">{{ errors.expression }}</p>
      <p class="auto-hint">{{ i18n.t("cron.expression_hint") }}</p>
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
