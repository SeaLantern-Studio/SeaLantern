<script setup lang="ts">
/** 一次执行记录的完整详情：概要、触发变量、错误、步骤轨迹和记录的控制台输出。抽屉里用。 */
import { computed } from "vue";
import { CircleAlert, CircleCheck, Loader, SkipForward } from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationRun, RunStep } from "@api/automation";
import { eventLabel } from "./automationText";
import { fullTime } from "./runText";

const props = defineProps<{ run: AutomationRun | null }>();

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
  const run = props.run;
  if (!run) return [];
  const trigger =
    run.trigger.kind === "event" && run.trigger.event
      ? eventLabel(run.trigger.event)
      : i18n.t(`automation.trigger_${run.trigger.kind}`);
  if (run.status === "missed") {
    return [
      { label: i18n.t("automation.run_detail_trigger"), value: trigger },
      { label: i18n.t("automation.run_detail_planned_at"), value: fullTime(run.started_at) },
    ];
  }
  if (run.status === "queued") {
    return [
      { label: i18n.t("automation.run_detail_trigger"), value: trigger },
      { label: i18n.t("automation.run_detail_triggered_at"), value: fullTime(run.started_at) },
      { label: i18n.t("automation.run_detail_started"), value: i18n.t("automation.detail_queued") },
    ];
  }
  const rows = [{ label: i18n.t("automation.run_detail_trigger"), value: trigger }];
  // 排过队的：分开写触发时间和真正开始的时间，再写排了多久
  if (run.queued_at) {
    rows.push(
      { label: i18n.t("automation.run_detail_triggered_at"), value: fullTime(run.queued_at) },
      {
        label: i18n.t("automation.run_detail_queued_for"),
        value: duration(new Date(run.started_at).getTime() - new Date(run.queued_at).getTime()),
      },
    );
  }
  rows.push({ label: i18n.t("automation.run_detail_started"), value: fullTime(run.started_at) });
  if (run.finished_at) {
    rows.push(
      { label: i18n.t("automation.run_detail_finished"), value: fullTime(run.finished_at) },
      {
        label: i18n.t("automation.run_detail_duration"),
        value: duration(new Date(run.finished_at).getTime() - new Date(run.started_at).getTime()),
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

const variables = computed(() => Object.entries(props.run?.trigger.variables ?? {}));

const error = computed(() => {
  const run = props.run;
  if (!run) return null;
  if (run.status === "missed") return i18n.t("automation.detail_missed");
  return run.error;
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
  <div v-if="run" class="auto-run-drawer">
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

    <section v-if="error" class="auto-run-drawer-section">
      <h4 class="auto-run-drawer-heading">
        {{
          i18n.t(
            run.status === "missed"
              ? "automation.run_detail_reason"
              : "automation.run_detail_error",
          )
        }}
      </h4>
      <p class="auto-run-drawer-error">{{ error }}</p>
    </section>

    <section
      v-if="run.status !== 'missed' && run.status !== 'queued'"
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
              <span class="auto-run-drawer-step-path">{{ step.path }}</span>
              <span class="auto-run-drawer-step-label">{{ step.label }}</span>
              <span class="auto-run-drawer-step-time">{{ stepTime(step.at) }}</span>
            </div>
            <p v-if="step.message" class="auto-run-drawer-step-message">{{ step.message }}</p>
          </div>
        </li>
      </ol>
    </section>

    <section v-if="run.recordings.length > 0" class="auto-run-drawer-section">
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
