<script setup lang="ts">
/** 每个任务的执行规则（编辑页底部「高级」，默认折叠）。 */
import { computed } from "vue";
import { i18n } from "@language";
import type { AutomationSettings } from "@api/automation";

const props = defineProps<{
  settings: AutomationSettings;
  isSchedule: boolean;
  /** 单次执行：总执行次数固定为 1，不能改。 */
  isOnce: boolean;
}>();

function clamp(value: string, min: number, max: number): number {
  const parsed = Math.round(Number(value));
  if (!Number.isFinite(parsed)) return min;
  return Math.min(Math.max(parsed, min), max);
}

const whenRunningOptions = computed(() => [
  { value: "skip", label: i18n.t("automation.when_running_skip") },
  { value: "queue", label: i18n.t("automation.when_running_queue") },
]);

const noticeOptions = computed(() => [
  { value: "page", label: i18n.t("automation.notice_page") },
  { value: "system", label: i18n.t("automation.notice_system") },
]);

const runsLimited = computed({
  get: () => props.settings.max_runs !== null,
  set: (value: boolean) => (props.settings.max_runs = value ? 10 : null),
});

const failureNoticeOptions = computed(() => [
  { value: "off", label: i18n.t("automation.failure_notice_off") },
  { value: "page", label: i18n.t("automation.failure_notice_page") },
  { value: "system", label: i18n.t("automation.notice_system") },
]);

const keepLimited = computed({
  get: () => props.settings.keep_runs !== null,
  set: (value: boolean) => (props.settings.keep_runs = value ? 500 : null),
});
</script>

<template>
  <div class="auto-form">
    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_when_running") }}</span>
      <div class="auto-field-control">
        <div class="auto-inline">
          <cmz-select
            v-model="settings.when_running"
            :options="whenRunningOptions"
            class="auto-select-mid"
          />
          <template v-if="settings.when_running === 'queue'">
            <span>{{ i18n.t("automation.queue_limit_prefix") }}</span>
            <cmz-input
              :model-value="String(settings.queue_limit)"
              type="number"
              class="auto-input-number"
              @update:model-value="(v: string) => (settings.queue_limit = clamp(v, 1, 100))"
            />
            <span>{{ i18n.t("automation.queue_limit_suffix") }}</span>
          </template>
        </div>
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_rate_limit") }}</span>
      <div class="auto-field-control">
        <div class="auto-inline">
          <span>{{ i18n.t("automation.rate_limit_prefix") }}</span>
          <cmz-input
            :model-value="String(settings.rate_limit_per_minute)"
            type="number"
            class="auto-input-number"
            @update:model-value="(v: string) => (settings.rate_limit_per_minute = clamp(v, 1, 600))"
          />
          <span>{{ i18n.t("automation.rate_limit_suffix") }}</span>
        </div>
        <p class="auto-hint">{{ i18n.t("automation.rate_limit_hint") }}</p>
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_notice") }}</span>
      <div class="auto-field-control">
        <cmz-select
          v-model="settings.skip_notice"
          :options="noticeOptions"
          class="auto-select-mid"
        />
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_failure_notice") }}</span>
      <div class="auto-field-control">
        <cmz-select
          v-model="settings.failure_notice"
          :options="failureNoticeOptions"
          class="auto-select-mid"
        />
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_max_runs") }}</span>
      <div class="auto-field-control">
        <div class="auto-inline">
          <cmz-switch v-model="runsLimited" :disabled="isOnce" />
          <span v-if="!runsLimited">{{ i18n.t("automation.max_runs_unlimited") }}</span>
          <template v-else>
            <span>{{ i18n.t("automation.max_runs_prefix") }}</span>
            <cmz-input
              :model-value="String(settings.max_runs)"
              type="number"
              class="auto-input-number"
              :disabled="isOnce"
              @update:model-value="(v: string) => (settings.max_runs = clamp(v, 1, 100000))"
            />
            <span>{{ i18n.t("automation.max_runs_suffix") }}</span>
          </template>
        </div>
        <p v-if="isOnce" class="auto-hint">{{ i18n.t("automation.max_runs_once_hint") }}</p>
        <p v-else-if="runsLimited" class="auto-hint">{{ i18n.t("automation.max_runs_hint") }}</p>
      </div>
    </div>

    <div v-if="isSchedule" class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_catch_up") }}</span>
      <div class="auto-field-control">
        <div class="auto-inline">
          <cmz-switch v-model="settings.catch_up" />
          <template v-if="settings.catch_up">
            <span>{{ i18n.t("automation.catch_up_prefix") }}</span>
            <cmz-input
              :model-value="String(settings.catch_up_limit)"
              type="number"
              class="auto-input-number"
              @update:model-value="(v: string) => (settings.catch_up_limit = clamp(v, 1, 50))"
            />
            <span>{{ i18n.t("automation.catch_up_suffix") }}</span>
          </template>
        </div>
        <p class="auto-hint">{{ i18n.t("automation.catch_up_hint") }}</p>
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_max_depth") }}</span>
      <div class="auto-field-control auto-inline">
        <cmz-input
          :model-value="String(settings.max_depth)"
          type="number"
          class="auto-input-number"
          @update:model-value="(v: string) => (settings.max_depth = clamp(v, 1, 10))"
        />
        <span>{{ i18n.t("automation.unit_levels") }}</span>
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_listen_max") }}</span>
      <div class="auto-field-control auto-inline">
        <cmz-input
          :model-value="String(settings.listen_max_seconds)"
          type="number"
          class="auto-input-number"
          @update:model-value="(v: string) => (settings.listen_max_seconds = clamp(v, 1, 86400))"
        />
        <span>{{ i18n.t("automation.unit_seconds") }}</span>
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_keep_runs") }}</span>
      <div class="auto-field-control">
        <div class="auto-inline">
          <cmz-switch v-model="keepLimited" />
          <span v-if="!keepLimited">{{ i18n.t("automation.keep_runs_all") }}</span>
          <template v-else>
            <span>{{ i18n.t("automation.keep_runs_prefix") }}</span>
            <cmz-input
              :model-value="String(settings.keep_runs)"
              type="number"
              class="auto-input-number"
              @update:model-value="(v: string) => (settings.keep_runs = clamp(v, 1, 100000))"
            />
            <span>{{ i18n.t("automation.keep_runs_suffix") }}</span>
          </template>
        </div>
      </div>
    </div>
  </div>
</template>
