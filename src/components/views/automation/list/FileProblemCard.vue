<script setup lang="ts">
import { computed } from "vue";
import { AlertTriangle, FileWarning } from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationFileProblem } from "@api/automation";

/**
 * 读不出来、不会运行的任务文件：文件名、哪里不对。没有操作，改好文件后自动恢复。
 * 正常卡片右上角是开关，这里放红色警告图标，一眼和正常任务区分开。
 */
const props = defineProps<{
  problem: AutomationFileProblem;
  /** 从编辑页回来时定位到这张卡片（打开的任务文件有误）。 */
  highlighted?: boolean;
}>();

const reason = computed(() => {
  const { code, params } = props.problem.message;
  // 文件格式的问题是 file_ 开头的代码；内容检查的问题和编辑页共用一套说明
  const key = code.startsWith("file_")
    ? `automation.file_problem_${code}`
    : `automation.error_${code}`;
  return i18n.t(key, params);
});

/** 删除时暂存、没能放回的文件不是写坏了，标题单独说。 */
const titleKey = computed(() =>
  props.problem.message.code === "file_left_after_delete"
    ? "automation.file_problem_left_title"
    : "automation.file_problem_title",
);

const place = computed(() => {
  const { line, column, step } = props.problem;
  // 内容检查的问题：后端按步数在原文里找出了行（第几步也写上，和编辑页的编号对得上）
  if (line !== null && step !== null)
    return i18n.t("automation.file_problem_at_step", { line, n: step });
  if (line !== null && column !== null)
    return i18n.t("automation.file_problem_at", { line, column });
  if (step !== null) return i18n.t("automation.file_problem_step", { n: step });
  return "";
});
</script>

<template>
  <li
    class="auto-card is-broken"
    :class="{ 'is-highlighted': highlighted }"
    :data-task-id="problem.task_id ?? undefined"
  >
    <span class="auto-task-icon auto-broken-icon"><FileWarning :size="18" /></span>
    <div class="auto-card-main">
      <span class="auto-card-name">{{ problem.task_name ?? problem.file }}</span>
      <span class="auto-card-trigger">
        {{ i18n.t(titleKey, { file: problem.file }) }}
      </span>
      <span class="auto-broken-reason">{{ place }}{{ reason }}</span>
    </div>
    <div class="auto-card-side">
      <span class="auto-broken-mark" aria-hidden="true"><AlertTriangle :size="20" /></span>
    </div>
  </li>
</template>
