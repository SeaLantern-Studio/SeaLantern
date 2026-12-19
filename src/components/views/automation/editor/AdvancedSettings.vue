<script setup lang="ts">
/** 每个任务的执行规则（编辑页底部「高级」，默认折叠）。 */
import { computed } from "vue";
import { i18n } from "@language";
import type { AutomationSettings } from "@api/automation";
import NumberField from "./NumberField.vue";
import FieldLabel from "./FieldLabel.vue";

const props = defineProps<{
  settings: AutomationSettings;
  isSchedule: boolean;
  /** 单次执行：总执行次数固定为 1，不能改。 */
  isOnce: boolean;
  /** 后端查出的超出范围，按设置项名（如 queue_limit）。 */
  errors: Partial<Record<string, string>>;
}>();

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
      <FieldLabel
        :label="i18n.t('automation.field_when_running')"
        :tip="i18n.t('automation.field_when_running_tip')"
      />
      <div class="auto-field-control">
        <div class="auto-inline">
          <cmz-select
            v-model="settings.when_running"
            :options="whenRunningOptions"
            class="auto-select-mid"
          />
          <template v-if="settings.when_running === 'queue'">
            <span>{{ i18n.t("automation.queue_limit_prefix") }}</span>
            <NumberField v-model="settings.queue_limit" :invalid="!!errors.queue_limit" />
            <span>{{ i18n.t("automation.queue_limit_suffix") }}</span>
            <p v-if="errors.queue_limit" class="auto-error">{{ errors.queue_limit }}</p>
          </template>
        </div>
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_rate_limit") }}</span>
      <div class="auto-field-control">
        <div class="auto-inline">
          <span>{{ i18n.t("automation.rate_limit_prefix") }}</span>
          <NumberField
            v-model="settings.rate_limit_per_minute"
            :invalid="!!errors.rate_limit_per_minute"
          />
          <span>{{ i18n.t("automation.rate_limit_suffix") }}</span>
          <p v-if="errors.rate_limit_per_minute" class="auto-error">
            {{ errors.rate_limit_per_minute }}
          </p>
        </div>
        <p class="auto-hint">{{ i18n.t("automation.rate_limit_hint") }}</p>
      </div>
    </div>

    <div class="auto-field">
      <FieldLabel
        :label="i18n.t('automation.field_notice')"
        :tip="i18n.t('automation.field_notice_tip')"
      />
      <div class="auto-field-control">
        <cmz-select
          v-model="settings.skip_notice"
          :options="noticeOptions"
          class="auto-select-mid"
        />
      </div>
    </div>

    <div class="auto-field">
      <FieldLabel
        :label="i18n.t('automation.field_failure_notice')"
        :tip="i18n.t('automation.field_failure_notice_tip')"
      />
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
            <NumberField
              :model-value="settings.max_runs ?? 0"
              :disabled="isOnce"
              :invalid="!!errors.max_runs"
              @update:model-value="(v: number) => (settings.max_runs = v)"
            />
            <span>{{ i18n.t("automation.max_runs_suffix") }}</span>
            <p v-if="errors.max_runs" class="auto-error">{{ errors.max_runs }}</p>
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
            <NumberField v-model="settings.catch_up_limit" :invalid="!!errors.catch_up_limit" />
            <span>{{ i18n.t("automation.catch_up_suffix") }}</span>
            <p v-if="errors.catch_up_limit" class="auto-error">{{ errors.catch_up_limit }}</p>
          </template>
        </div>
        <p class="auto-hint">{{ i18n.t("automation.catch_up_hint") }}</p>
      </div>
    </div>

    <div class="auto-field">
      <span class="auto-field-label">{{ i18n.t("automation.field_max_depth") }}</span>
      <div class="auto-field-control auto-inline">
        <NumberField v-model="settings.max_depth" :invalid="!!errors.max_depth" />
        <span>{{ i18n.t("automation.unit_levels") }}</span>
        <p v-if="errors.max_depth" class="auto-error">{{ errors.max_depth }}</p>
      </div>
    </div>

    <div class="auto-field">
      <FieldLabel
        :label="i18n.t('automation.field_listen_max')"
        :tip="i18n.t('automation.field_listen_max_tip')"
      />
      <div class="auto-field-control auto-inline">
        <NumberField v-model="settings.listen_max_seconds" :invalid="!!errors.listen_max_seconds" />
        <span>{{ i18n.t("automation.unit_seconds") }}</span>
        <p v-if="errors.listen_max_seconds" class="auto-error">{{ errors.listen_max_seconds }}</p>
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
            <NumberField
              :model-value="settings.keep_runs ?? 0"
              :invalid="!!errors.keep_runs"
              @update:model-value="(v: number) => (settings.keep_runs = v)"
            />
            <span>{{ i18n.t("automation.keep_runs_suffix") }}</span>
            <p v-if="errors.keep_runs" class="auto-error">{{ errors.keep_runs }}</p>
          </template>
        </div>
      </div>
    </div>
  </div>
</template>
