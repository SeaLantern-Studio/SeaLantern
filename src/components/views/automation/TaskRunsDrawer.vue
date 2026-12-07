<script setup lang="ts">
/**
 * 某个任务的执行记录：按天分组的列表，点一条进入详情，左上角返回列表。
 * 详情和列表在同一个抽屉里切换，不叠第二层抽屉。
 * 任务正在执行时，最上面固定一组“执行队列”：正在执行的一次和排队中的几次，
 * 按执行顺序排列，可以取消或移出队列。
 */
import { computed, ref, watch } from "vue";
import { ArrowLeft, X } from "lucide-vue-next";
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
const emit = defineEmits<{
  /** 队列有变化（取消、移出），列表页需要刷新任务状态。 */
  changed: [];
}>();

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

/** 正在执行和排队中的几次，按执行顺序。 */
const active = ref<AutomationRun[]>([]);
let activeToken = 0;

async function loadActive() {
  const task = props.task;
  if (!task) return;
  const current = ++activeToken;
  const list = task.running ? await automationApi.activeRuns(task.id) : [];
  if (current === activeToken) active.value = list;
}

watch(open, async (value) => {
  if (!value) return;
  runs.value = [];
  active.value = [];
  selected.value = null;
  await Promise.all([load(true), loadActive()]);
  if (props.focusAt) {
    selected.value = runs.value.find((run) => run.started_at === props.focusAt) ?? null;
  }
});

// 列表页定时刷新任务状态，执行进度或队列变了就跟着更新
watch(
  () => {
    const running = props.task?.running;
    return running ? `${running.step}/${running.label}/${running.queued}` : "";
  },
  () => {
    if (open.value) loadActive();
  },
);

const queuedCount = computed(() => active.value.filter((run) => run.status === "queued").length);

/** 正在处理的操作：某一次的 id，或清空队列的 "all"。 */
const busy = ref<string | null>(null);

async function act(key: string, action: () => Promise<void>) {
  if (busy.value) return;
  busy.value = key;
  try {
    await action();
    emit("changed");
    await Promise.all([load(true), loadActive()]);
  } finally {
    busy.value = null;
  }
}

function cancelRunning(run: AutomationRun) {
  return act(run.id, () => automationApi.cancel(run.task_id));
}

function dequeue(runIds: string[] | "all") {
  const key = runIds === "all" ? "all" : (runIds[0] ?? "");
  return act(key, () => automationApi.dequeue(props.task?.id ?? "", runIds));
}

function activeText(run: AutomationRun): string {
  return describeRun(run, false) || i18n.t(`automation.status_${run.status}`);
}

/** 正在执行的那一次走到第几步，取自任务状态。 */
const runningStep = computed(() => {
  const running = props.task?.running;
  if (!running) return "";
  return i18n.t("automation.running_step", {
    step: running.step,
    total: running.total,
    label: running.label,
  });
});

interface Day {
  key: string;
  date: Date;
  runs: AutomationRun[];
}

const days = computed<Day[]>(() => {
  const groups: Day[] = [];
  for (const run of runs.value) {
    // 正在执行和排队中的放在上面的队列里
    if (run.status === "running" || run.status === "queued") continue;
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
      <div v-if="loading && runs.length === 0 && active.length === 0" class="auto-loading">
        <cmz-spinner size="md" />
      </div>
      <p v-else-if="runs.length === 0 && active.length === 0" class="auto-runs-empty">
        {{ i18n.t("automation.runs_empty") }}
      </p>
      <div v-else class="auto-runs">
        <section v-if="active.length > 0" class="auto-runs-day">
          <h4 class="auto-runs-day-title">
            <span class="auto-day-name">{{ i18n.t("automation.queue_title") }}</span>
            <span class="auto-day-date">{{ i18n.t("automation.queued_hint") }}</span>
            <cmz-button
              v-if="queuedCount > 1"
              variant="ghost"
              size="sm"
              class="auto-runs-queue-clear auto-danger-btn"
              :loading="busy === 'all'"
              :disabled="busy !== null && busy !== 'all'"
              @click="dequeue('all')"
            >
              {{ i18n.t("automation.queue_clear") }}
            </cmz-button>
          </h4>
          <ol class="auto-runs-list">
            <li v-for="run in active" :key="run.id" class="auto-runs-row">
              <button
                type="button"
                class="auto-runs-item"
                :class="`is-${run.status}`"
                @click="selected = run"
              >
                <span class="auto-runs-time">{{
                  clock(new Date(run.queued_at ?? run.started_at))
                }}</span>
                <cmz-tooltip :content="i18n.t(`automation.status_${run.status}`)">
                  <component
                    :is="RUN_STATUS_ICONS[run.status]"
                    :size="15"
                    class="auto-row-status"
                    :class="{ 'auto-spin': run.status === 'running' }"
                  />
                </cmz-tooltip>
                <span class="auto-runs-detail">
                  <span class="auto-runs-detail-text">{{ activeText(run) }}</span>
                  <span v-if="run.status === 'running' && runningStep" class="auto-runs-step">
                    {{ runningStep }}
                  </span>
                </span>
              </button>
              <cmz-tooltip
                :content="
                  i18n.t(
                    run.status === 'running'
                      ? 'automation.queue_cancel'
                      : 'automation.queue_remove',
                  )
                "
                placement="left"
              >
                <cmz-button
                  variant="ghost"
                  size="sm"
                  icon-only
                  class="auto-runs-row-action auto-danger-btn"
                  :loading="busy === run.id"
                  :disabled="busy !== null && busy !== run.id"
                  :aria-label="
                    i18n.t(
                      run.status === 'running'
                        ? 'automation.queue_cancel'
                        : 'automation.queue_remove',
                    )
                  "
                  @click="run.status === 'running' ? cancelRunning(run) : dequeue([run.id])"
                >
                  <X :size="15" />
                </cmz-button>
              </cmz-tooltip>
            </li>
          </ol>
        </section>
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
                <span class="auto-runs-detail">
                  <span class="auto-runs-detail-text">{{
                    describeRun(run, false) || i18n.t(`automation.status_${run.status}`)
                  }}</span>
                  <span
                    v-if="run.status === 'queued' && describeRun(run, false)"
                    class="auto-tag"
                    >{{ i18n.t("automation.status_queued") }}</span
                  >
                </span>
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
