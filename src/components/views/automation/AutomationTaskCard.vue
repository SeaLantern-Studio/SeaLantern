<script setup lang="ts">
import { computed } from "vue";
import {
  ChevronRight,
  CircleAlert,
  CircleCheck,
  Clock,
  History,
  Loader,
  Pencil,
  Play,
  ShieldAlert,
  SkipForward,
  Trash2,
} from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationTask } from "@api/automation";
import { formatDateTime, formatRelative } from "@components/views/cron/scheduleText";
import { ACTION_ICONS, actionKindLabel, describeTrigger } from "./automationText";
import TaskIcon from "./TaskIcon.vue";

const props = defineProps<{
  task: AutomationTask;
  now: number;
  busy: boolean;
  toggling: boolean;
  highlighted: boolean;
}>();

const emit = defineEmits<{
  toggle: [enabled: boolean];
  run: [];
  cancel: [];
  edit: [];
  remove: [];
  history: [];
  openLast: [];
}>();

const MAX_STEPS = 5;
const DAY = 86_400_000;

const steps = computed(() => props.task.actions.slice(0, MAX_STEPS));
const hiddenSteps = computed(() => Math.max(0, props.task.actions.length - MAX_STEPS));

/** 24 小时内显示相对时间，更远显示具体时间；完整时间放在悬停提示里。 */
function timeText(iso: string): string {
  const date = new Date(iso);
  return Math.abs(date.getTime() - props.now) < DAY
    ? formatRelative(date, props.now)
    : formatDateTime(date);
}

function fullTime(iso: string): string {
  return new Date(iso).toLocaleString(i18n.getLocale());
}

const lastRun = computed(() => props.task.last_run);
</script>

<template>
  <li
    class="auto-card"
    :class="{ 'is-paused': !task.enabled, 'is-highlighted': highlighted }"
    :data-task-id="task.id"
  >
    <TaskIcon
      :icon="task.icon"
      :color="task.icon_color"
      :kind="task.trigger.kind"
      class="auto-card-icon"
    />

    <div class="auto-card-main">
      <span class="auto-card-name">{{ task.name }}</span>
      <span class="auto-card-trigger">{{ describeTrigger(task.trigger) }}</span>

      <div class="auto-card-steps">
        <template v-for="(action, index) in steps" :key="action.id">
          <ChevronRight v-if="index > 0" :size="12" class="auto-card-step-arrow" />
          <span class="auto-card-step">
            <component :is="ACTION_ICONS[action.kind]" :size="12" />
            {{ actionKindLabel(action.kind) }}
          </span>
        </template>
        <span v-if="hiddenSteps > 0" class="auto-card-step-more">
          {{ i18n.t("automation.more_steps", { n: hiddenSteps }) }}
        </span>
      </div>

      <div class="auto-card-meta">
        <span v-if="task.running" class="auto-chip is-running">
          <Loader :size="12" class="auto-spin" />
          {{
            i18n.t("automation.running_step", {
              step: task.running.step,
              total: task.running.total,
              label: task.running.label,
            })
          }}
          <button type="button" class="auto-chip-action" @click="emit('cancel')">
            {{ i18n.t("automation.cancel_run") }}
          </button>
        </span>

        <cmz-tooltip v-else-if="task.next_run_at" :content="fullTime(task.next_run_at)">
          <span class="auto-chip">
            <Clock :size="12" />
            <span class="auto-chip-label">{{ i18n.t("automation.next_run") }}</span>
            {{ timeText(task.next_run_at) }}
          </span>
        </cmz-tooltip>

        <template v-if="lastRun">
          <cmz-tooltip
            v-if="lastRun.status === 'failed'"
            :content="lastRun.error ?? fullTime(lastRun.at)"
          >
            <button type="button" class="auto-chip is-error is-clickable" @click="emit('openLast')">
              <CircleAlert :size="12" />
              <span class="auto-chip-label">{{ i18n.t("automation.last_failed") }}</span>
              {{ timeText(lastRun.at) }}
            </button>
          </cmz-tooltip>
          <cmz-tooltip
            v-else-if="lastRun.status === 'succeeded_with_skips'"
            :content="fullTime(lastRun.at)"
          >
            <button
              type="button"
              class="auto-chip is-warning is-clickable"
              @click="emit('openLast')"
            >
              <SkipForward :size="12" />
              <span class="auto-chip-label">{{ i18n.t("automation.last_skipped") }}</span>
              {{ timeText(lastRun.at) }}
            </button>
          </cmz-tooltip>
          <cmz-tooltip v-else :content="fullTime(lastRun.at)">
            <button
              type="button"
              class="auto-chip is-success is-clickable"
              @click="emit('openLast')"
            >
              <CircleCheck :size="12" />
              <span class="auto-chip-label">{{ i18n.t("automation.last_succeeded") }}</span>
              {{ timeText(lastRun.at) }}
            </button>
          </cmz-tooltip>
        </template>
        <span v-else-if="!task.running" class="auto-chip is-muted">
          {{ i18n.t("automation.never_run") }}
        </span>

        <cmz-tooltip v-if="task.rate_limited > 0" :content="i18n.t('automation.rate_limited_hint')">
          <span class="auto-chip is-warning">
            <ShieldAlert :size="12" />
            {{ i18n.t("automation.rate_limited", { n: task.rate_limited }) }}
          </span>
        </cmz-tooltip>
      </div>
    </div>

    <div class="auto-card-side">
      <cmz-switch
        :model-value="task.enabled"
        :disabled="toggling"
        :aria-label="task.name"
        @update:model-value="(v: boolean) => emit('toggle', v)"
      />
      <div class="auto-card-actions">
        <cmz-tooltip :content="i18n.t('automation.run_now')" placement="bottom">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            :loading="busy"
            :disabled="!!task.running"
            :aria-label="i18n.t('automation.run_now')"
            @click="emit('run')"
          >
            <Play :size="15" />
          </cmz-button>
        </cmz-tooltip>
        <cmz-tooltip :content="i18n.t('automation.runs_open')" placement="bottom">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            :aria-label="i18n.t('automation.runs_open')"
            @click="emit('history')"
          >
            <History :size="15" />
          </cmz-button>
        </cmz-tooltip>
        <cmz-tooltip :content="i18n.t('automation.edit')" placement="bottom">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            :aria-label="i18n.t('automation.edit')"
            @click="emit('edit')"
          >
            <Pencil :size="15" />
          </cmz-button>
        </cmz-tooltip>
        <cmz-tooltip :content="i18n.t('automation.delete')" placement="bottom">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            class="auto-danger-btn"
            :aria-label="i18n.t('automation.delete')"
            @click="emit('remove')"
          >
            <Trash2 :size="15" />
          </cmz-button>
        </cmz-tooltip>
      </div>
    </div>
  </li>
</template>
