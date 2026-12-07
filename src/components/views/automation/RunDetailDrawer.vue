<script setup lang="ts">
/** 日程视图里点一次执行打开的详情抽屉。 */
import { i18n } from "@language";
import type { AutomationRun } from "@api/automation";
import SLDrawer from "@components/common/SLDrawer.vue";
import RunDetail from "./RunDetail.vue";
import { RUN_STATUS_TONE as STATUS_TONE } from "./runText";

defineProps<{
  run: AutomationRun | null;
  /** 抽屉遮住的区域，传给 SLDrawer。 */
  scope?: string | HTMLElement | null;
}>();
const open = defineModel<boolean>("open", { default: false });
</script>

<template>
  <SLDrawer v-model:open="open" :title="run?.task_name ?? ''" width="580px" :scope="scope ?? null">
    <template #title>
      <div v-if="run" class="auto-run-drawer-title">
        <span class="auto-run-drawer-name">{{ run.task_name }}</span>
        <div class="auto-run-drawer-tags">
          <span class="auto-chip" :class="STATUS_TONE[run.status]">
            {{ i18n.t(`automation.status_${run.status}`) }}
          </span>
          <span v-if="run.task_deleted" class="auto-tag">{{
            i18n.t("automation.task_deleted")
          }}</span>
        </div>
      </div>
    </template>
    <RunDetail :run="run" />
  </SLDrawer>
</template>
