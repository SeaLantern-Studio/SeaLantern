<script setup lang="ts">
/** 执行详情里的步骤列表（递归）：循环下面按轮折叠，失败的那一轮默认展开。 */
import { ref } from "vue";
import { CircleAlert, CircleCheck, Loader, SkipForward } from "lucide-vue-next";
import { i18n } from "@language";
import type { RunStep } from "@api/automation";
import { actionLabel, checksText, hasFailedStep, messageText, type StepNode } from "../runText";

defineProps<{ nodes: StepNode[] }>();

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

/**
 * 每一轮展开了没有（点过的记在这里，没点过的按“失败的那一轮展开”）。收起的轮不渲染里面的
 * 步骤：几万步的循环全渲染出来，打开详情要卡很久。
 */
const openRounds = ref(new Map<string, boolean>());

function roundKey(index: number, round: number): string {
  return `${index}-${round}`;
}

function roundOpen(index: number, group: { round: number; nodes: StepNode[] }): boolean {
  return openRounds.value.get(roundKey(index, group.round)) ?? hasFailedStep(group.nodes);
}

function onToggle(index: number, round: number, event: Event) {
  const open = (event.target as HTMLDetailsElement).open;
  openRounds.value = new Map(openRounds.value).set(roundKey(index, round), open);
}

/** 步骤编号，在循环里时带上第几轮，例如“4（第 2 轮）”。 */
function numberText(step: RunStep): string {
  const round = step.rounds[step.rounds.length - 1];
  return round === undefined
    ? String(step.number)
    : i18n.t("automation.step_round", { step: step.number, round });
}
</script>

<template>
  <ol class="auto-run-drawer-steps">
    <li
      v-for="(node, index) in nodes"
      :key="index"
      class="auto-run-drawer-step"
      :class="`is-${node.step.status}`"
    >
      <component
        :is="STEP_ICONS[node.step.status]"
        :size="15"
        class="auto-run-drawer-step-icon"
        :class="{ 'auto-spin': node.step.status === 'running' }"
      />
      <div class="auto-run-drawer-step-main">
        <div class="auto-run-drawer-step-line">
          <span class="auto-run-drawer-step-number">{{ numberText(node.step) }}</span>
          <span class="auto-run-drawer-step-label">{{ actionLabel(node.step.action) }}</span>
          <span class="auto-run-drawer-step-time">{{ stepTime(node.step.at) }}</span>
        </div>
        <p v-if="node.step.message" class="auto-run-drawer-step-message">
          {{ messageText(node.step.message) }}
        </p>
        <p v-if="node.step.checks.length > 0" class="auto-run-drawer-step-message">
          {{ checksText(node.step.checks) }}
        </p>
        <div v-if="node.kind === 'loop' && node.rounds.length > 0" class="auto-run-rounds">
          <details
            v-for="group in node.rounds"
            :key="group.round"
            class="auto-run-round"
            :open="roundOpen(index, group)"
            @toggle="onToggle(index, group.round, $event)"
          >
            <summary>{{ i18n.t("automation.round_n", { n: group.round }) }}</summary>
            <RunStepList v-if="roundOpen(index, group)" :nodes="group.nodes" />
          </details>
        </div>
      </div>
    </li>
  </ol>
</template>
