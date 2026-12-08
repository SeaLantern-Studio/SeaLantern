<script setup lang="ts">
/**
 * 一条记录的完整详情：概要、触发变量、错误或原因、步骤轨迹和记录的控制台输出。抽屉里用。
 * 记录可以是一次执行，也可以是一次没执行的触发（只有概要、变量和原因）。
 * 错过的记录是一段时间里错过的所有时间点，按时间段列出。
 * 日程里计划中的一次只有概要和到时要执行的步骤。
 */
import { computed } from "vue";
import { CircleAlert, CircleCheck, CircleDashed, Loader, SkipForward } from "lucide-vue-next";
import { i18n } from "@language";
import type { RunStep } from "@api/automation";
import { eventLabel } from "./automationText";
import {
  actionLabel,
  errorText,
  fullTime,
  isPlanned,
  isSkip,
  messageText,
  plannedSteps,
  stepPathText,
  type RunRecord,
} from "./runText";
import { MISSED_SEGMENTS_SHOWN, missedCount, missedSegments, segmentText } from "./missedTimes";
import type { MissedSegment } from "@api/automation";

const props = defineProps<{ record: RunRecord | null }>();

/** 执行记录；没执行的触发、计划中的为 null。 */
const run = computed(() =>
  props.record && !isSkip(props.record) && !isPlanned(props.record) ? props.record : null,
);
const skip = computed(() => (props.record && isSkip(props.record) ? props.record : null));
const planned = computed(() => (props.record && isPlanned(props.record) ? props.record : null));

/** 计划中的那次到时要执行的动作。 */
const steps = computed(() => (planned.value ? plannedSteps(planned.value.actions) : []));

const STEP_ICONS = {
  succeeded: CircleCheck,
  skipped: SkipForward,
  failed: CircleAlert,
  running: Loader,
} as const;

function stepTime(iso: string): string {
  return new Date(iso).toLocaleTimeString(i18n.getLocale(), {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function duration(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  if (hours > 0) return i18n.t("automation.duration_hours", { h: hours, m: minutes });
  if (minutes > 0) return i18n.t("automation.duration_minutes", { m: minutes, s: seconds });
  return i18n.t("automation.duration_seconds", { n: seconds });
}

const summary = computed(() => {
  const record = props.record;
  if (!record) return [];
  if (isPlanned(record)) {
    const rows = [
      {
        label: i18n.t("automation.run_detail_trigger"),
        value: i18n.t("automation.trigger_schedule"),
      },
    ];
    // 合并的多次，时间在下面按时间段列
    if (plannedCount(record.times) <= 1) {
      rows.push({ label: i18n.t("automation.run_detail_planned_at"), value: fullTime(record.at) });
    }
    return rows;
  }
  const trigger =
    record.trigger.kind === "event" && record.trigger.event
      ? eventLabel(record.trigger.event)
      : i18n.t(`automation.trigger_${record.trigger.kind}`);
  if (isSkip(record)) {
    return [
      { label: i18n.t("automation.run_detail_trigger"), value: trigger },
      { label: i18n.t("automation.run_detail_triggered_at"), value: fullTime(record.at) },
    ];
  }
  if (record.status === "missed") {
    // 错过多次的，时间在下面按时间段列
    if (missedCount(record) > 1) {
      return [{ label: i18n.t("automation.run_detail_trigger"), value: trigger }];
    }
    return [
      { label: i18n.t("automation.run_detail_trigger"), value: trigger },
      { label: i18n.t("automation.run_detail_planned_at"), value: fullTime(record.started_at) },
    ];
  }
  // 补跑的触发时间是原定的那个时间点
  const scheduledAt = record.trigger.scheduled_at;
  if (record.status === "queued") {
    return [
      { label: i18n.t("automation.run_detail_trigger"), value: trigger },
      {
        label: i18n.t("automation.run_detail_triggered_at"),
        value: fullTime(scheduledAt ?? record.started_at),
      },
      { label: i18n.t("automation.run_detail_started"), value: i18n.t("automation.detail_queued") },
    ];
  }
  const rows = [{ label: i18n.t("automation.run_detail_trigger"), value: trigger }];
  // 补跑或排过队的：分开写触发时间和真正开始的时间；排过队的再写排了多久
  const triggeredAt = scheduledAt ?? record.queued_at;
  if (triggeredAt) {
    rows.push({
      label: i18n.t("automation.run_detail_triggered_at"),
      value: fullTime(triggeredAt),
    });
  }
  if (record.queued_at) {
    rows.push({
      label: i18n.t("automation.run_detail_queued_for"),
      value: duration(new Date(record.started_at).getTime() - new Date(record.queued_at).getTime()),
    });
  }
  rows.push({ label: i18n.t("automation.run_detail_started"), value: fullTime(record.started_at) });
  if (record.finished_at) {
    rows.push(
      { label: i18n.t("automation.run_detail_finished"), value: fullTime(record.finished_at) },
      {
        label: i18n.t("automation.run_detail_duration"),
        value: duration(
          new Date(record.finished_at).getTime() - new Date(record.started_at).getTime(),
        ),
      },
    );
  } else {
    rows.push({
      label: i18n.t("automation.run_detail_finished"),
      value: i18n.t("automation.run_detail_still_running"),
    });
  }
  return rows;
});

const variables = computed(() =>
  Object.entries((run.value ?? skip.value)?.trigger.variables ?? {}),
);

function plannedCount(times: MissedSegment[]): number {
  return times.reduce((sum, segment) => sum + segment.count, 0);
}

/**
 * 错过多次、合并的计划中多次：时间按时间段列出，段太多时只列前几段。
 * 两者写法一样，只是标题不同。
 */
const timeList = computed(() => {
  let heading: string;
  let segments: MissedSegment[];
  const current = run.value;
  if (current && current.status === "missed" && missedCount(current) > 1) {
    heading = i18n.t("automation.run_detail_missed_times");
    segments = missedSegments(current);
  } else if (planned.value && plannedCount(planned.value.times) > 1) {
    heading = i18n.t("automation.run_detail_planned_times");
    segments = planned.value.times;
  } else {
    return null;
  }
  return {
    heading,
    lines: segments.slice(0, MISSED_SEGMENTS_SHOWN).map(segmentText),
    more: Math.max(0, segments.length - MISSED_SEGMENTS_SHOWN),
  };
});

/** 失败的错误，或者错过、没执行的原因。原因用警告色，错误用红色。 */
const problem = computed(() => {
  if (skip.value) {
    return {
      heading: i18n.t("automation.run_detail_reason"),
      text: i18n.t(`automation.skip_explain_${skip.value.reason}`, { n: skip.value.limit }),
      hint: skip.value.task_deleted ? "" : i18n.t(`automation.skip_adjust_${skip.value.reason}`),
      warning: true,
    };
  }
  const current = run.value;
  if (!current) return null;
  if (current.status === "missed") {
    return {
      heading: i18n.t("automation.run_detail_reason"),
      text: i18n.t("automation.detail_missed"),
      hint: "",
      warning: false,
    };
  }
  if (!current.error) return null;
  return {
    heading: i18n.t("automation.run_detail_error"),
    text: errorText(current.error),
    hint: "",
    warning: false,
  };
});

/** 按日志级别给控制台行上色。 */
function consoleLines(lines: string[]) {
  return lines.map((text) => ({
    text,
    type: /\/(ERROR|FATAL)\]/.test(text)
      ? ("error" as const)
      : /\/WARN\]/.test(text)
        ? ("warning" as const)
        : ("output" as const),
  }));
}

function stepIcon(step: RunStep) {
  return STEP_ICONS[step.status];
}
</script>

<template>
  <div v-if="record" class="auto-run-drawer">
    <section class="auto-run-drawer-section">
      <h4 class="auto-run-drawer-heading">{{ i18n.t("automation.run_detail_summary") }}</h4>
      <dl class="auto-run-drawer-fields">
        <template v-for="row in summary" :key="row.label">
          <dt>{{ row.label }}</dt>
          <dd>{{ row.value }}</dd>
        </template>
      </dl>
    </section>

    <section v-if="variables.length > 0" class="auto-run-drawer-section">
      <h4 class="auto-run-drawer-heading">{{ i18n.t("automation.run_detail_variables") }}</h4>
      <dl class="auto-run-drawer-fields">
        <template v-for="[name, value] in variables" :key="name">
          <dt class="auto-mono-text">{{ name }}</dt>
          <dd class="auto-mono-text">{{ value }}</dd>
        </template>
      </dl>
    </section>

    <section v-if="problem" class="auto-run-drawer-section">
      <h4 class="auto-run-drawer-heading">{{ problem.heading }}</h4>
      <p class="auto-run-drawer-error" :class="{ 'is-warning': problem.warning }">
        {{ problem.text }}
      </p>
      <p v-if="problem.hint" class="auto-hint">{{ problem.hint }}</p>
    </section>

    <section v-if="timeList" class="auto-run-drawer-section">
      <h4 class="auto-run-drawer-heading">{{ timeList.heading }}</h4>
      <ul class="auto-run-drawer-missed">
        <li v-for="(line, index) in timeList.lines" :key="index">{{ line }}</li>
        <li v-if="timeList.more > 0" class="auto-hint">
          {{ i18n.t("automation.missed_more", { n: timeList.more }) }}
        </li>
      </ul>
    </section>

    <section
      v-if="run && run.status !== 'missed' && run.status !== 'queued'"
      class="auto-run-drawer-section"
    >
      <h4 class="auto-run-drawer-heading">{{ i18n.t("automation.run_detail_steps") }}</h4>
      <p v-if="run.steps.length === 0" class="auto-hint">
        {{ i18n.t("automation.run_detail_no_steps") }}
      </p>
      <ol v-else class="auto-run-drawer-steps">
        <li
          v-for="(step, index) in run.steps"
          :key="index"
          class="auto-run-drawer-step"
          :class="`is-${step.status}`"
        >
          <component
            :is="stepIcon(step)"
            :size="15"
            class="auto-run-drawer-step-icon"
            :class="{ 'auto-spin': step.status === 'running' }"
          />
          <div class="auto-run-drawer-step-main">
            <div class="auto-run-drawer-step-line">
              <span class="auto-run-drawer-step-path">{{ stepPathText(step.path) }}</span>
              <span class="auto-run-drawer-step-label">{{ actionLabel(step.action) }}</span>
              <span class="auto-run-drawer-step-time">{{ stepTime(step.at) }}</span>
            </div>
            <p v-if="step.message" class="auto-run-drawer-step-message">
              {{ messageText(step.message) }}
            </p>
          </div>
        </li>
      </ol>
    </section>

    <section v-if="planned" class="auto-run-drawer-section">
      <h4 class="auto-run-drawer-heading">{{ i18n.t("automation.run_detail_steps") }}</h4>
      <p v-if="steps.length === 0" class="auto-hint">
        {{ i18n.t("automation.run_detail_no_steps") }}
      </p>
      <ol v-else class="auto-run-drawer-steps">
        <li v-for="(step, index) in steps" :key="index" class="auto-run-drawer-step is-planned">
          <CircleDashed :size="15" class="auto-run-drawer-step-icon" />
          <div class="auto-run-drawer-step-main">
            <div class="auto-run-drawer-step-line">
              <span class="auto-run-drawer-step-path">{{ stepPathText(step.path) }}</span>
              <span class="auto-run-drawer-step-label">{{ actionLabel(step.action) }}</span>
            </div>
          </div>
        </li>
      </ol>
    </section>

    <section v-if="run && run.recordings.length > 0" class="auto-run-drawer-section">
      <h4 class="auto-run-drawer-heading">{{ i18n.t("automation.run_detail_recordings") }}</h4>
      <div v-for="(lines, segment) in run.recordings" :key="segment" class="auto-run-recording">
        <span v-if="run.recordings.length > 1" class="auto-hint">{{
          i18n.t("automation.run_detail_recording_segment", { n: segment + 1 })
        }}</span>
        <cmz-console
          :lines="consoleLines(lines)"
          :show-timestamps="false"
          :auto-scroll="false"
          readonly
          :enable-completion="false"
          :enable-history="false"
          height="240px"
          class="auto-run-console"
        />
      </div>
    </section>
  </div>
</template>
