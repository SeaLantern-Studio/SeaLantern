<script setup lang="ts">
/**
 * 某个任务的执行记录：按天分组的列表，点一条进入详情，左上角返回列表。
 * 详情和列表在同一个抽屉里切换，不叠第二层抽屉。
 * 任务正在执行时，最上面固定一组“执行队列”：正在执行的一次和排队中的几次，
 * 按执行顺序排列，可以取消或移出队列。
 * 第二个标签页“未执行”列出触发了但没执行的记录（次数保护拦截、执行中跳过、队列已满），
 * 打开后卡片上的未执行次数清零。
 */
import { computed, ref, watch } from "vue";
import { ArrowLeft, X } from "lucide-vue-next";
import { i18n } from "@language";
import {
  automationApi,
  type AutomationRun,
  type AutomationTask,
  type SkippedTrigger,
} from "@api/automation";
import SLDrawer from "@components/common/SLDrawer.vue";
import RunDetail from "./RunDetail.vue";
import TaskIcon from "./TaskIcon.vue";
import { serviceErrorText, skippedTrigger } from "./automationText";
import {
  RUN_STATUS_ICONS,
  SKIP_REASON_ICONS,
  recordHead,
  type RunRecord,
  clock,
  dayDate,
  dayName,
  runningText,
  describeRun,
  fullTime,
  isPlanned,
  isSkip,
} from "./runText";
import { mergeUpdates } from "./mergeUpdates";
import { missedCount, missedOver, missedRangeText } from "./missedTimes";

const props = defineProps<{
  task: AutomationTask | null;
  /** 打开时直接进入这次执行的详情（按编号匹配），返回后是列表。 */
  focusRunId?: string | null;
  now: number;
  scope?: string | HTMLElement | null;
  /** 打开时显示哪个标签页。 */
  tab?: "runs" | "skipped";
  /** 打开时直接进入这次未执行的详情（按编号匹配），返回后是“未执行”列表。 */
  focusSkipId?: string | null;
}>();
const open = defineModel<boolean>("open", { default: false });
const emit = defineEmits<{
  /** 队列有变化（取消、移出），列表页需要刷新任务状态。 */
  changed: [];
}>();

const runs = ref<AutomationRun[]>([]);
const hasMore = ref(false);
const loading = ref(false);
/** 正在看详情的那条记录（一次执行或一次未执行）。 */
const selected = ref<RunRecord | null>(null);
const selectedHead = computed(() => (selected.value ? recordHead(selected.value) : null));
/** 防止切换任务后，上一个任务的请求结果覆盖进来。 */
let token = 0;

/** 加载或操作失败的原因，显示在抽屉顶部。 */
const failure = ref("");

function failed(key: "runs_load_failed" | "runs_action_failed", error: unknown) {
  failure.value = i18n.t(`automation.${key}`, { error: serviceErrorText(error) });
}

async function load(reset: boolean) {
  const task = props.task;
  if (!task) return;
  const current = ++token;
  loading.value = true;
  try {
    const before = reset ? null : (runs.value.at(-1)?.started_at ?? null);
    const page = await automationApi.taskRuns(task.server_id, task.id, before);
    if (current !== token) return;
    runs.value = reset ? page.runs : [...runs.value, ...page.runs];
    hasMore.value = page.has_more;
  } catch (error) {
    if (current === token) failed("runs_load_failed", error);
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
  try {
    const list = task.running ? await automationApi.activeRuns(task.server_id, task.id) : [];
    if (current === activeToken) active.value = list;
  } catch (error) {
    if (current === activeToken) failed("runs_load_failed", error);
  }
}

type Tab = "runs" | "skipped";
const tab = ref<Tab>("runs");
const tabs = computed(() => [
  { key: "runs", label: i18n.t("automation.runs_tab_runs") },
  { key: "skipped", label: i18n.t("automation.runs_tab_skipped") },
]);

const skipped = ref<SkippedTrigger[]>([]);
const skippedHasMore = ref(false);
const skippedLoading = ref(false);
/** 这次打开后有没有加载过“未执行”，切过去才加载。 */
let skippedLoaded = false;
let skippedToken = 0;

async function loadSkipped(reset: boolean) {
  const task = props.task;
  if (!task) return;
  const current = ++skippedToken;
  skippedLoading.value = true;
  try {
    const before = reset ? null : (skipped.value.at(-1)?.at ?? null);
    const page = await automationApi.skippedTriggers(task.server_id, task.id, before);
    if (current !== skippedToken) return;
    skipped.value = reset ? page.items : [...skipped.value, ...page.items];
    skippedHasMore.value = page.has_more;
    skippedLoaded = true;
  } catch (error) {
    if (current === skippedToken) failed("runs_load_failed", error);
  } finally {
    if (current === skippedToken) skippedLoading.value = false;
  }
}

/** 打开时要直接进入的那次未执行；只在这次打开时用一次，之后切标签页不再跳进去。 */
let pendingSkipFocus: string | null = null;

/** 进入“未执行”：加载列表，并把卡片上的未执行次数清零。 */
async function enterSkipped() {
  selected.value = null;
  if (!skippedLoaded) await loadSkipped(true);
  if (pendingSkipFocus) {
    selected.value = skipped.value.find((item) => item.id === pendingSkipFocus) ?? null;
    pendingSkipFocus = null;
  }
  if (props.task && props.task.skipped_unseen > 0) {
    try {
      await automationApi.markSkippedSeen(props.task.server_id, props.task.id);
      emit("changed");
    } catch (error) {
      failed("runs_action_failed", error);
    }
  }
}

watch(tab, (value) => {
  if (open.value && value === "skipped") void enterSkipped();
});

// 每次打开先清空上一次的内容，再按要求的标签页加载
watch(open, async (value) => {
  if (!value) return;
  failure.value = "";
  runs.value = [];
  active.value = [];
  skipped.value = [];
  skippedLoaded = false;
  selected.value = null;
  pendingSkipFocus = props.focusSkipId ?? null;
  const initial = props.tab ?? "runs";
  // 标签页有变化时由上面的 watch 进入“未执行”；没变化（上次关闭时就停在这里）时直接进入
  if (tab.value !== initial) tab.value = initial;
  else if (initial === "skipped") void enterSkipped();
  await Promise.all([load(true), loadActive()]);
  const focusId = props.focusRunId;
  const task = props.task;
  if (focusId && task) {
    // 不在已加载的这一页时按编号单独取
    const found =
      runs.value.find((run) => run.id === focusId) ??
      (await automationApi.getRun(task.server_id, focusId));
    if (open.value && props.task?.id === task.id) selected.value = found;
  }
});

/**
 * 取最新一页并到已加载的前面（同一次换成新的）：不整个重载，「加载更多」加载过的
 * 旧记录和滚动位置都留着。
 */
async function refreshFirstPage() {
  const task = props.task;
  if (!task) return;
  const current = ++token;
  try {
    const page = await automationApi.taskRuns(task.server_id, task.id, null);
    if (current !== token) return;
    // 按差异更新：没变的记录沿用原来的对象（展开的详情、滚动位置都不动），变了的只换这一条，
    // 新的加在前面，已经加载的更早的记录留着
    const fresh = new Set(page.runs.map((run) => run.id));
    const older = runs.value.filter((run) => !fresh.has(run.id));
    runs.value = [...mergeUpdates(runs.value, page.runs, (run) => run.id), ...older];
  } catch (error) {
    if (current === token) failed("runs_load_failed", error);
  }
}

async function refreshSkippedFirstPage() {
  const task = props.task;
  if (!task || !skippedLoaded) return;
  const current = ++skippedToken;
  try {
    const page = await automationApi.skippedTriggers(task.server_id, task.id, null);
    if (current !== skippedToken) return;
    const fresh = new Set(page.items.map((item) => item.id));
    skipped.value = [
      ...mergeUpdates(skipped.value, page.items, (item) => item.id),
      ...skipped.value.filter((item) => !fresh.has(item.id)),
    ];
  } catch (error) {
    if (current === skippedToken) failed("runs_load_failed", error);
  }
}

// 执行进度、队列变了：只更新「正在执行」和正在看的那次
watch(
  () => {
    const running = props.task?.running;
    return running
      ? `${running.run_id}/${running.step}/${running.round?.current ?? 0}/${running.queued}`
      : "";
  },
  () => {
    if (!open.value) return;
    void loadActive().then(refreshSelected);
  },
);

// 又跑完了一次：刚跑完的那次从「正在执行」挪到记录里，不会消失
watch(
  () => `${props.task?.last_run?.id ?? ""}|${props.task?.last_run?.status ?? ""}`,
  () => {
    if (!open.value) return;
    void Promise.all([refreshFirstPage(), loadActive()]).then(refreshSelected);
  },
);

// 又有没执行的：看过的「未执行」页跟着更新；正开着这一页时算已经看到，卡片上不再计数
watch(
  () => props.task?.skipped_unseen,
  async (unseen) => {
    if (!open.value) return;
    await refreshSkippedFirstPage();
    const task = props.task;
    if (tab.value === "skipped" && task && (unseen ?? 0) > 0) {
      try {
        await automationApi.markSkippedSeen(task.server_id, task.id);
        emit("changed");
      } catch (error) {
        failed("runs_action_failed", error);
      }
    }
  },
);

/** 正在看的是一次执行时换成最新的（执行中的详情会一直变）。 */
async function refreshSelected() {
  const current = selected.value;
  const task = props.task;
  if (!current || !task || isSkip(current) || isPlanned(current)) return;
  const latest =
    runs.value.find((run) => run.id === current.id) ??
    active.value.find((run) => run.id === current.id) ??
    (await automationApi.getRun(task.server_id, current.id).catch(() => null));
  if (latest && selected.value?.id === current.id) selected.value = latest;
}

const queuedCount = computed(() => active.value.filter((run) => run.status === "queued").length);

/** 正在处理的操作：某一次的 id，或清空队列的 "all"。 */
const busy = ref<string | null>(null);

async function act(key: string, action: () => Promise<void>) {
  if (busy.value) return;
  busy.value = key;
  failure.value = "";
  try {
    await action();
    emit("changed");
    await Promise.all([load(true), loadActive()]);
  } catch (error) {
    failed("runs_action_failed", error);
  } finally {
    busy.value = null;
  }
}

/** 正在执行的这一次现在不能取消（最后一步正处在不能中途停的阶段，后端给的）。 */
function cancelBlocked(run: AutomationRun): boolean {
  const running = props.task?.running;
  return run.status === "running" && running?.run_id === run.id && !running.cancellable;
}

function cancelRunning(run: AutomationRun) {
  const task = props.task;
  if (!task) return;
  return act(run.id, () => automationApi.cancel(task.server_id, run.task_id, run.id));
}

function dequeue(runIds: string[] | "all") {
  const task = props.task;
  if (!task) return;
  const key = runIds === "all" ? "all" : (runIds[0] ?? "");
  return act(key, () => automationApi.dequeue(task.server_id, task.id, runIds));
}

function activeText(run: AutomationRun): string {
  return describeRun(run, false) || i18n.t(`automation.status_${run.status}`);
}

/** 正在执行的那一次走到第几步，取自任务状态。 */
const runningStep = computed(() => {
  const running = props.task?.running;
  if (!running) return "";
  return runningText(running);
});

interface Day<T> {
  key: string;
  date: Date;
  items: T[];
}

/** 按天分组，列表已经是从新到旧。 */
function groupByDay<T>(items: T[], at: (item: T) => string): Day<T>[] {
  const groups: Day<T>[] = [];
  for (const item of items) {
    const date = new Date(at(item));
    const key = date.toDateString();
    const last = groups.at(-1);
    if (last?.key === key) last.items.push(item);
    else groups.push({ key, date, items: [item] });
  }
  return groups;
}

// 正在执行和排队中的放在上面的队列里
const days = computed(() =>
  groupByDay(
    runs.value.filter((run) => run.status !== "running" && run.status !== "queued"),
    (run) => run.started_at,
  ),
);
const skippedDays = computed(() => groupByDay(skipped.value, (item) => item.at));

/** 错过多次的那一行写起止和次数（只错过一次的照常写原因）。 */
function missedMany(run: AutomationRun): number | null {
  if (run.status !== "missed") return null;
  const count = missedCount(run);
  return count > 1 ? count : null;
}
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
        <div v-if="selectedHead" class="auto-run-drawer-title">
          <span class="auto-run-drawer-name">{{ fullTime(selectedHead.at) }}</span>
          <div class="auto-run-drawer-tags">
            <span class="auto-chip" :class="selectedHead.tone">{{ selectedHead.label }}</span>
          </div>
        </div>
      </div>
      <div v-else-if="task" class="auto-runs-title">
        <TaskIcon :icon="task.icon" :color="task.icon_color" :kind="task.trigger.kind" :size="32" />
        <div class="auto-run-drawer-title">
          <span class="auto-run-drawer-name">{{ task.name }}</span>
        </div>
      </div>
    </template>

    <p v-if="failure" class="auto-error auto-runs-failure">{{ failure }}</p>
    <RunDetail v-if="selected" :record="selected" />

    <template v-else>
      <cmz-tab-bar
        :model-value="tab"
        :tabs="tabs"
        :level="2"
        class="auto-fit auto-runs-tabs"
        @update:model-value="tab = $event as Tab"
      />

      <template v-if="tab === 'skipped'">
        <div v-if="skippedLoading && skipped.length === 0" class="auto-loading">
          <cmz-spinner size="md" />
        </div>
        <p v-else-if="skipped.length === 0" class="auto-runs-empty">
          {{ i18n.t("automation.skipped_empty") }}
        </p>
        <div v-else class="auto-runs">
          <section v-for="day in skippedDays" :key="day.key" class="auto-runs-day">
            <h4 class="auto-runs-day-title">
              <span class="auto-day-name">{{ dayName(day.date, now) }}</span>
              <span class="auto-day-date">{{ dayDate(day.date, now) }}</span>
            </h4>
            <ol class="auto-runs-list">
              <li v-for="item in day.items" :key="item.id">
                <button type="button" class="auto-runs-item is-skipped" @click="selected = item">
                  <span class="auto-runs-time">{{ clock(new Date(item.at)) }}</span>
                  <component
                    :is="SKIP_REASON_ICONS[item.reason]"
                    :size="15"
                    class="auto-row-status"
                  />
                  <span class="auto-runs-detail">
                    <span class="auto-runs-detail-text">{{
                      i18n.t(`automation.skip_reason_${item.reason}`)
                    }}</span>
                    <span v-if="skippedTrigger(item)" class="auto-runs-step">{{
                      skippedTrigger(item)
                    }}</span>
                  </span>
                </button>
              </li>
            </ol>
          </section>
          <cmz-button
            v-if="skippedHasMore"
            variant="ghost"
            size="sm"
            class="auto-runs-more"
            :loading="skippedLoading"
            @click="loadSkipped(false)"
          >
            {{ i18n.t("automation.runs_more") }}
          </cmz-button>
        </div>
      </template>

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
                      run.status !== 'running'
                        ? 'automation.queue_remove'
                        : cancelBlocked(run)
                          ? 'automation.cancel_unavailable'
                          : 'automation.queue_cancel',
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
                    :disabled="(busy !== null && busy !== run.id) || cancelBlocked(run)"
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
              <li v-for="run in day.items" :key="run.id">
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
                    />
                  </cmz-tooltip>
                  <span v-if="missedMany(run)" class="auto-runs-detail">
                    <span class="auto-runs-detail-text"
                      >{{ missedRangeText(run) }} {{ i18n.t("automation.status_missed")
                      }}<span class="auto-row-count">{{
                        i18n.t(
                          missedOver(run) === null
                            ? "automation.row_times"
                            : "automation.row_times_over",
                          { n: missedMany(run)?.toLocaleString(i18n.getLocale()) },
                        )
                      }}</span></span
                    >
                  </span>
                  <span v-else class="auto-runs-detail">
                    <span class="auto-runs-detail-text">{{
                      describeRun(run, false) || i18n.t(`automation.status_${run.status}`)
                    }}</span>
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
    </template>
  </SLDrawer>
</template>
