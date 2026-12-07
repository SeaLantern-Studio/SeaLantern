<script setup lang="ts">
/**
 * 某个任务的执行记录：按天分组的列表，点一条进入详情，左上角返回列表。
 * 详情和列表在同一个抽屉里切换，不叠第二层抽屉。
 */
import { computed, ref, watch } from "vue";
import { ArrowLeft } from "lucide-vue-next";
import { i18n } from "@language";
import { automationApi, type AutomationRun, type AutomationTask } from "@api/automation";
import SLDrawer from "@components/common/SLDrawer.vue";
import RunDetail from "./RunDetail.vue";
import TaskIcon from "./TaskIcon.vue";
import {
  RUN_STATUS_ICONS,
  RUN_STATUS_TONE,
  clock,
  dayDate,
  dayName,
  describeRun,
  fullTime,
} from "./runText";

const props = defineProps<{
  task: AutomationTask | null;
  /** 打开时直接进入这次执行的详情（按开始时间匹配），返回后是列表。 */
  focusAt?: string | null;
  now: number;
  scope?: string | HTMLElement | null;
}>();
const open = defineModel<boolean>("open", { default: false });

const runs = ref<AutomationRun[]>([]);
const hasMore = ref(false);
const loading = ref(false);
const selected = ref<AutomationRun | null>(null);
/** 防止切换任务后，上一个任务的请求结果覆盖进来。 */
let token = 0;

async function load(reset: boolean) {
  const task = props.task;
  if (!task) return;
  const current = ++token;
  loading.value = true;
  try {
    const before = reset ? null : (runs.value.at(-1)?.started_at ?? null);
    const page = await automationApi.taskRuns(task.id, before);
    if (current !== token) return;
    runs.value = reset ? page.runs : [...runs.value, ...page.runs];
    hasMore.value = page.has_more;
  } finally {
    if (current === token) loading.value = false;
  }
}

watch(open, async (value) => {
  if (!value) return;
  runs.value = [];
  selected.value = null;
  await load(true);
  if (props.focusAt) {
    selected.value = runs.value.find((run) => run.started_at === props.focusAt) ?? null;
  }
});

interface Day {
  key: string;
  date: Date;
  runs: AutomationRun[];
}

const days = computed<Day[]>(() => {
  const groups: Day[] = [];
  for (const run of runs.value) {
    const date = new Date(run.started_at);
    const key = date.toDateString();
    const last = groups.at(-1);
    if (last?.key === key) last.runs.push(run);
    else groups.push({ key, date, runs: [run] });
  }
  return groups;
});
</script>

<template>
  <SLDrawer v-model:open="open" :title="task?.name ?? ''" width="560px" :scope="scope ?? null">
    <template #title>
      <div v-if="selected" class="auto-runs-title">
        <cmz-button
          variant="ghost"
          size="sm"
          icon-only
          :aria-label="i18n.t('automation.runs_back')"
          @click="selected = null"
        >
          <ArrowLeft :size="16" />
        </cmz-button>
        <div class="auto-run-drawer-title">
          <span class="auto-run-drawer-name">{{ fullTime(selected.started_at) }}</span>
          <div class="auto-run-drawer-tags">
            <span class="auto-chip" :class="RUN_STATUS_TONE[selected.status]">
              {{ i18n.t(`automation.status_${selected.status}`) }}
            </span>
          </div>
        </div>
      </div>
      <div v-else-if="task" class="auto-runs-title">
        <TaskIcon :icon="task.icon" :color="task.icon_color" :kind="task.trigger.kind" :size="32" />
        <div class="auto-run-drawer-title">
          <span class="auto-run-drawer-name">{{ task.name }}</span>
          <span class="auto-runs-subtitle">{{ i18n.t("automation.runs_title") }}</span>
        </div>
      </div>
    </template>

    <RunDetail v-if="selected" :run="selected" />

    <template v-else>
      <div v-if="loading && runs.length === 0" class="auto-loading"><cmz-spinner size="md" /></div>
      <p v-else-if="runs.length === 0" class="auto-runs-empty">
        {{ i18n.t("automation.runs_empty") }}
      </p>
      <div v-else class="auto-runs">
        <section v-for="day in days" :key="day.key" class="auto-runs-day">
          <h4 class="auto-runs-day-title">
            <span class="auto-day-name">{{ dayName(day.date, now) }}</span>
            <span class="auto-day-date">{{ dayDate(day.date, now) }}</span>
          </h4>
          <ol class="auto-runs-list">
            <li v-for="run in day.runs" :key="run.id">
              <button
                type="button"
                class="auto-runs-item"
                :class="`is-${run.status}`"
                @click="selected = run"
              >
                <span class="auto-runs-time">{{ clock(new Date(run.started_at)) }}</span>
                <cmz-tooltip :content="i18n.t(`automation.status_${run.status}`)">
                  <component
                    :is="RUN_STATUS_ICONS[run.status]"
                    :size="15"
                    class="auto-row-status"
                    :class="{ 'auto-spin': run.status === 'running' }"
                  />
                </cmz-tooltip>
                <span class="auto-runs-detail">{{
                  describeRun(run, false) || i18n.t(`automation.status_${run.status}`)
                }}</span>
              </button>
            </li>
          </ol>
        </section>
        <cmz-button
          v-if="hasMore"
          variant="ghost"
          size="sm"
          class="auto-runs-more"
          :loading="loading"
          @click="load(false)"
        >
          {{ i18n.t("automation.runs_more") }}
        </cmz-button>
      </div>
    </template>
  </SLDrawer>
</template>
