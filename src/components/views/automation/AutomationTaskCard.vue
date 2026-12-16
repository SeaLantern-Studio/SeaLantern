<script setup lang="ts">
import { computed } from "vue";
import {
  ChevronRight,
  CircleAlert,
  CircleCheck,
  CircleSlash2,
  CircleStop,
  Clock,
  Copy,
  History,
  Hourglass,
  Loader,
  Pencil,
  Play,
  Repeat,
  SkipForward,
  Trash2,
} from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationTask } from "@api/automation";
import { parseExpression } from "@utils/cronSchedule";
import { formatDateTime, formatRelative } from "./scheduleText";
import { ACTION_ICONS, actionKindLabel, describeTrigger } from "./automationText";
import SLTooltip from "@components/common/SLTooltip.vue";
import TaskIcon from "./TaskIcon.vue";
import { errorText, fullTime, runningText, RUN_STATUS_ICONS } from "./runText";

export type CardAction = "toggle" | "run" | "cancel";

const props = defineProps<{
  task: AutomationTask;
  now: number;
  busy: boolean;
  toggling: boolean;
  /** 正在取消：取消按钮先不能再点。 */
  cancelling: boolean;
  highlighted: boolean;
  /** 上次在这张卡片上的操作失败了：那个控件标红，悬停提示里显示原因。 */
  error: { action: CardAction; message: string } | null;
}>();

const emit = defineEmits<{
  toggle: [enabled: boolean];
  run: [];
  cancel: [];
  edit: [];
  remove: [];
  history: [];
  openLast: [];
  openQueue: [];
  openSkipped: [];
  duplicate: [];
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

const lastRun = computed(() => props.task.last_run);

/** 单次执行的定时任务。 */
const isOnce = computed(
  () =>
    props.task.trigger.kind === "schedule" &&
    parseExpression(props.task.trigger.cron_expression).kind === "once",
);

/** 停用中的单次任务时间已经过了：打开也不会执行，开关不让打开，要先改时间。 */
const oncePassed = computed(() => !props.task.enabled && props.task.once_passed);

/** 设置了总执行次数时还剩几次；不限时为 null。 */
const runsLeft = computed(() => {
  const max = props.task.settings.max_runs;
  return max === null ? null : Math.max(0, max - props.task.run_count);
});

/** 标签行有没有内容，没有就整行不占高度。条件和模板里各个标签一致。 */
const hasMeta = computed(() => {
  const task = props.task;
  return (
    !!task.running ||
    (!task.enabled && runsLeft.value === 0) ||
    !!task.next_run_at ||
    (task.enabled && runsLeft.value !== null && !isOnce.value) ||
    !!task.last_run ||
    task.skipped_unseen > 0
  );
});

/** 正在执行时，设置了排队且队列没满才能再点“立即执行”，点了就排到后面。 */
const canQueue = computed(
  () =>
    props.task.settings.when_running === "queue" &&
    (props.task.running?.queued ?? 0) < props.task.settings.queue_limit,
);

/** 这个控件上次操作失败的原因；没有失败时为空，提示框就不显示。 */
function errorOf(action: CardAction): string {
  return props.error?.action === action ? props.error.message : "";
}

const runLabel = computed(() =>
  i18n.t(props.task.running && canQueue.value ? "automation.run_enqueue" : "automation.run_now"),
);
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
      <span class="auto-card-trigger">{{ describeTrigger(task.trigger, task.time_zone) }}</span>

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

      <div v-if="hasMeta" class="auto-card-meta">
        <template v-if="task.running">
          <span class="auto-chip is-running">
            <Loader :size="12" class="auto-spin" />
            {{ runningText(task.running) }}
            <SLTooltip
              :content="errorOf('cancel')"
              :class="{ 'auto-action-error': errorOf('cancel') }"
            >
              <button
                type="button"
                class="auto-chip-action"
                :disabled="cancelling"
                @click="emit('cancel')"
              >
                {{ i18n.t("automation.cancel_run") }}
              </button>
            </SLTooltip>
          </span>
          <cmz-tooltip v-if="task.running.queued > 0" :content="i18n.t('automation.queue_open')">
            <button type="button" class="auto-chip is-clickable" @click="emit('openQueue')">
              <Hourglass :size="12" />
              {{ i18n.t("automation.queued_count", { n: task.running.queued }) }}
            </button>
          </cmz-tooltip>
        </template>

        <cmz-tooltip
          v-else-if="!task.enabled && runsLeft === 0"
          :content="
            isOnce
              ? i18n.t('automation.once_done_hint')
              : i18n.t('automation.max_runs_reached_hint', { n: task.settings.max_runs })
          "
        >
          <span class="auto-chip is-muted">
            <CircleStop :size="12" />
            {{
              isOnce
                ? i18n.t("automation.once_done")
                : i18n.t("automation.max_runs_reached", { n: task.settings.max_runs })
            }}
          </span>
        </cmz-tooltip>

        <cmz-tooltip v-else-if="task.next_run_at" :content="fullTime(task.next_run_at)">
          <span class="auto-chip">
            <Clock :size="12" />
            <span class="auto-chip-label">{{ i18n.t("automation.next_run") }}</span>
            {{ timeText(task.next_run_at) }}
          </span>
        </cmz-tooltip>

        <cmz-tooltip
          v-if="task.enabled && runsLeft !== null && !isOnce"
          :content="
            i18n.t('automation.max_runs_progress_hint', {
              max: task.settings.max_runs,
              left: runsLeft,
            })
          "
        >
          <span class="auto-chip">
            <Repeat :size="12" />
            <span class="auto-chip-label">{{ i18n.t("automation.max_runs_progress") }}</span>
            {{ task.run_count }}/{{ task.settings.max_runs }}
          </span>
        </cmz-tooltip>

        <template v-if="lastRun">
          <cmz-tooltip
            v-if="lastRun.status === 'failed'"
            :content="lastRun.error ? errorText(lastRun.error) : fullTime(lastRun.at)"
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
          <cmz-tooltip
            v-else-if="lastRun.status === 'cancelled' || lastRun.status === 'interrupted'"
            :content="lastRun.error ? errorText(lastRun.error) : fullTime(lastRun.at)"
          >
            <button
              type="button"
              class="auto-chip is-clickable"
              :class="lastRun.status === 'interrupted' ? 'is-error' : 'is-muted'"
              @click="emit('openLast')"
            >
              <component :is="RUN_STATUS_ICONS[lastRun.status]" :size="12" />
              <span class="auto-chip-label">{{ i18n.t(`automation.last_${lastRun.status}`) }}</span>
              {{ timeText(lastRun.at) }}
            </button>
          </cmz-tooltip>
          <cmz-tooltip v-else-if="lastRun.status === 'missed'" :content="fullTime(lastRun.at)">
            <!-- 错过不是执行出错（软件没在运行），用警告色 -->
            <button
              type="button"
              class="auto-chip is-warning is-clickable"
              @click="emit('openLast')"
            >
              <component :is="RUN_STATUS_ICONS.missed" :size="12" />
              <span class="auto-chip-label">{{ i18n.t("automation.last_missed") }}</span>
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

        <cmz-tooltip v-if="task.skipped_unseen > 0" :content="i18n.t('automation.skipped_hint')">
          <button
            type="button"
            class="auto-chip is-warning is-clickable"
            @click="emit('openSkipped')"
          >
            <CircleSlash2 :size="12" />
            {{ i18n.t("automation.skipped_count", { n: task.skipped_unseen }) }}
          </button>
        </cmz-tooltip>
      </div>
    </div>

    <div class="auto-card-side">
      <!-- 开关贴着卡片右边，提示框往左展开，箭头仍指着开关 -->
      <SLTooltip
        v-if="oncePassed"
        :content="i18n.t('automation.once_passed_hint')"
        placement="bottom"
        align="end"
      >
        <cmz-switch :model-value="false" disabled :aria-label="task.name" />
      </SLTooltip>
      <SLTooltip
        v-else
        :content="errorOf('toggle')"
        placement="bottom"
        align="end"
        :class="{ 'auto-action-error': errorOf('toggle') }"
      >
        <cmz-switch
          :model-value="task.enabled"
          :disabled="toggling"
          :invalid="!!errorOf('toggle')"
          :aria-label="task.name"
          @update:model-value="(v: boolean) => emit('toggle', v)"
        />
      </SLTooltip>
      <div class="auto-card-actions">
        <SLTooltip
          :content="errorOf('run') || runLabel"
          placement="bottom"
          :class="{ 'auto-action-error': errorOf('run') }"
        >
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            :loading="busy"
            :disabled="!!task.running && !canQueue"
            :aria-label="runLabel"
            @click="emit('run')"
          >
            <Play :size="15" />
          </cmz-button>
        </SLTooltip>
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
        <cmz-tooltip :content="i18n.t('automation.duplicate')" placement="bottom">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            :aria-label="i18n.t('automation.duplicate')"
            @click="emit('duplicate')"
          >
            <Copy :size="15" />
          </cmz-button>
        </cmz-tooltip>
        <!-- 正在执行（包括还有排队）时不能删除；按钮在最右边，提示框往左展开 -->
        <SLTooltip
          :content="
            task.running ? i18n.t('automation.delete_running_hint') : i18n.t('automation.delete')
          "
          placement="bottom"
          align="end"
        >
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            class="auto-danger-btn"
            :disabled="!!task.running"
            :aria-label="i18n.t('automation.delete')"
            @click="emit('remove')"
          >
            <Trash2 :size="15" />
          </cmz-button>
        </SLTooltip>
      </div>
    </div>
  </li>
</template>
