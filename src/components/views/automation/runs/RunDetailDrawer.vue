<script setup lang="ts">
/** 日程视图里点一条记录（一次执行、一次未执行或计划中的一次）打开的详情抽屉。 */
import { computed } from "vue";
import { i18n } from "@language";
import SLDrawer from "@components/common/SLDrawer.vue";
import RunDetail from "./RunDetail.vue";
import { recordHead, type RunRecord } from "../runText";

const props = defineProps<{
  record: RunRecord | null;
  /** 抽屉遮住的区域，传给 SLDrawer。 */
  scope?: string | HTMLElement | null;
}>();
const open = defineModel<boolean>("open", { default: false });

const head = computed(() => (props.record ? recordHead(props.record) : null));
</script>

<template>
  <SLDrawer v-model:open="open" :title="head?.taskName ?? ''" width="580px" :scope="scope ?? null">
    <template #title>
      <div v-if="head" class="auto-run-drawer-title">
        <span class="auto-run-drawer-name">{{ head.taskName }}</span>
        <div class="auto-run-drawer-tags">
          <span class="auto-chip" :class="head.tone">{{ head.label }}</span>
          <span v-if="head.deleted" class="auto-tag">{{ i18n.t("automation.task_deleted") }}</span>
        </div>
      </div>
    </template>
    <RunDetail :record="record" />
  </SLDrawer>
</template>
