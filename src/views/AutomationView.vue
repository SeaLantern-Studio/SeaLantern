<script setup lang="ts">
import {
  computed,
  nextTick,
  onActivated,
  onDeactivated,
  onMounted,
  reactive,
  ref,
  watch,
} from "vue";
import { useRoute, useRouter } from "vue-router";
import { useToast } from "cmzya-modern-ui";
import { CalendarClock, Plus, Search, SearchX, X } from "lucide-vue-next";
import { i18n } from "@language";
import { useServerStore } from "@stores/serverStore";
import { isBrowserEnv } from "@api/tauri";
import {
  automationApi,
  type AutomationFileProblem,
  type AutomationPlannedRun,
  type AutomationRun,
  type AutomationTask,
  type SkippedTrigger,
} from "@api/automation";
import SLConfirmDialog from "@components/common/SLConfirmDialog.vue";
import AutomationTaskCard, {
  type CardAction,
} from "@components/views/automation/list/AutomationTaskCard.vue";
import AutomationFilterMenu from "@components/views/automation/list/AutomationFilterMenu.vue";
import FileProblemCard from "@components/views/automation/list/FileProblemCard.vue";
import { mergeUpdates } from "@components/views/automation/mergeUpdates";
import DateRangeMenu from "@components/views/automation/list/DateRangeMenu.vue";
import ScheduleTimeline from "@components/views/automation/runs/ScheduleTimeline.vue";
import RunDetailDrawer from "@components/views/automation/runs/RunDetailDrawer.vue";
import TaskRunsDrawer from "@components/views/automation/runs/TaskRunsDrawer.vue";
import {
  ACTION_KINDS,
  EVENT_GROUPS,
  actionKindLabel,
  describeTrigger,
  eventLabel,
  labelValue,
  serviceErrorCode,
  serviceErrorText,
} from "@components/views/automation/automationText";
import { flatten } from "@components/views/automation/actionTree";
import { isPlanned, isSkip, type RunRecord } from "@components/views/automation/runText";
import {
  defaultRange,
  rangeBounds,
  type DateRange,
  type FilterCategory,
  type FilterOption,
} from "@components/views/automation/list/filters";
import "@styles/views/automation/index.css";

const route = useRoute();
const router = useRouter();
const toast = useToast();
const serverStore = useServerStore();

type Tab = "tasks" | "schedule";
const tab = ref<Tab>("tasks");
const tabs = computed(() =>
  (["tasks", "schedule"] as const).map((key) => ({
    key,
    label: i18n.t(`automation.tab_${key}`),
  })),
);
const search = ref("");

// ---- 执行记录详情抽屉 ----
const detailOpen = ref(false);
/** 日程里点开的那条记录（一次执行或一次未执行）。 */
const detailRecord = ref<RunRecord | null>(null);

// ---- 单个任务的执行记录抽屉 ----
const historyOpen = ref(false);
const historyTaskId = ref<string | null>(null);
/** 从“上次执行”标签打开时，直接进入那次执行的详情。 */
const historyFocusRunId = ref<string | null>(null);
const historyFocusSkipId = ref<string | null>(null);

const tasks = ref<AutomationTask[]>([]);
/** 读不出来、不会运行的任务文件。 */
const fileProblems = ref<AutomationFileProblem[]>([]);
const runs = ref<AutomationRun[]>([]);
const skipped = ref<SkippedTrigger[]>([]);
const planned = ref<AutomationPlannedRun[]>([]);
const loading = ref(false);
const loaded = ref(false);
const now = ref(Date.now());
/**
 * 卡片的键：服务器加任务 ID。复制过的实例里任务 ID 相同，只按 ID 记的话，切到另一台服务器后
 * 上一台还没回来的操作会把状态、失败提示记到这台同 ID 的卡片上。
 */
const cardKey = (task: { server_id: string; id: string }) => `${task.server_id}/${task.id}`;
// 正在处理的任务（按 cardKey）：几张卡片可以同时在处理，各记各的（只记一个的话，先完成的会把
// 后点的那张的状态清掉）
const busyIds = reactive(new Set<string>());
const togglingIds = reactive(new Set<string>());
const cancellingIds = reactive(new Set<string>());
const deleteTarget = ref<AutomationTask | null>(null);

/** 确认弹窗的说明按 HTML 显示（v-html），任务名是用户填的，要转义。 */
function escapeHtml(text: string): string {
  return text.replace(
    /[&<>"']/g,
    (char) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[char]!,
  );
}
/** 删除失败的原因，显示在确认弹窗里。 */
const deleteError = ref("");
watch(deleteTarget, () => (deleteError.value = ""));
/**
 * 卡片上的开关、立即执行、取消失败了：那个控件标红，原因在悬停提示里（不弹 toast）。
 * 下次在卡片上操作或列表刷新后清掉。
 */
/**
 * 卡片上的失败提示，每张卡片各自记（按 cardKey）。只有再操作这张卡片时才清掉，任务没了时
 * 跟着去掉；数据更新、操作别的卡片都不碰它。
 */
const cardErrors = ref(new Map<string, { action: CardAction; message: string }>());
const deleting = ref(false);
const highlightId = ref<string | null>(null);

const serverId = computed(() => serverStore.currentServerId || "");

// ---------------------------------------------------------------- 筛选

const taskFilters = ref<Record<string, string[]>>({ triggers: [], statuses: [], actions: [] });
const runFilters = ref<Record<string, string[]>>({ tasks: [], results: [], triggers: [] });
const range = ref<DateRange>(defaultRange());

const filters = computed({
  get: () => (tab.value === "tasks" ? taskFilters.value : runFilters.value),
  set: (value) => {
    if (tab.value === "tasks") taskFilters.value = value;
    else runFilters.value = value;
  },
});

function eventOptions(extra: FilterOption[]): FilterOption[] {
  return [
    ...extra,
    ...EVENT_GROUPS.flatMap((group) =>
      group.events.map((event) => ({
        value: event,
        label: eventLabel(event),
        group: i18n.t(`automation.event_group_${group.key}`),
      })),
    ),
  ];
}

const categories = computed<FilterCategory[]>(() => {
  const triggerGroup = i18n.t("automation.filter_group_basic");
  if (tab.value === "tasks") {
    return [
      {
        key: "triggers",
        label: i18n.t("automation.filter_trigger"),
        options: eventOptions([
          { value: "schedule", label: i18n.t("automation.trigger_schedule"), group: triggerGroup },
        ]),
      },
      {
        key: "statuses",
        label: i18n.t("automation.filter_status"),
        options: ["enabled", "paused", "running", "failed"].map((value) => ({
          value,
          label: i18n.t(`automation.task_status_${value}`),
        })),
      },
      {
        key: "actions",
        label: i18n.t("automation.filter_action"),
        options: ACTION_KINDS.map((kind) => ({ value: kind, label: actionKindLabel(kind) })),
      },
    ];
  }
  const deleted = new Map<string, string>();
  for (const item of [...runs.value, ...skipped.value]) {
    if (item.task_deleted) deleted.set(item.task_id, item.task_name);
  }
  // 选着的已删除任务在新区间里没有记录时也留在选项里，筛选标签才有名字（不显示成 ID）
  for (const id of runFilters.value.tasks ?? []) {
    const name = seenTaskNames.get(id);
    if (!deleted.has(id) && name !== undefined && !tasks.value.some((task) => task.id === id)) {
      deleted.set(id, name);
    }
  }
  return [
    {
      key: "tasks",
      label: i18n.t("automation.filter_task"),
      options: [
        ...tasks.value.map((task) => ({ value: task.id, label: task.name })),
        ...[...deleted].map(([value, label]) => ({
          value,
          label,
          group: i18n.t("automation.task_deleted"),
        })),
      ],
    },
    {
      key: "results",
      label: i18n.t("automation.filter_result"),
      options: [
        "succeeded",
        "succeeded_with_skips",
        "failed",
        "interrupted",
        "missed",
        "skipped",
        "cancelled",
        "running",
        "queued",
        "planned",
      ].map((value) => ({ value, label: i18n.t(`automation.status_${value}`) })),
    },
    {
      key: "triggers",
      label: i18n.t("automation.filter_trigger"),
      options: eventOptions([
        { value: "schedule", label: i18n.t("automation.trigger_schedule"), group: triggerGroup },
        { value: "manual", label: i18n.t("automation.trigger_manual"), group: triggerGroup },
      ]),
    },
  ];
});

/** 见过的已删除任务的名字：换了区间后记录里没有它了，筛选标签仍显示名字。 */
const seenTaskNames = reactive(new Map<string, string>());
watch([runs, skipped], () => {
  for (const item of [...runs.value, ...skipped.value]) {
    if (item.task_deleted) seenTaskNames.set(item.task_id, item.task_name);
  }
});

/** 已生效的筛选条件，显示成可以单独删除的小标签。 */
const chips = computed(() =>
  categories.value.flatMap((category) =>
    (filters.value[category.key] ?? []).map((value) => ({
      category: category.key,
      value,
      text: labelValue(
        category.label,
        category.options.find((option) => option.value === value)?.label ?? value,
      ),
    })),
  ),
);

function removeChip(category: string, value: string) {
  filters.value = {
    ...filters.value,
    [category]: filters.value[category].filter((item) => item !== value),
  };
}

function clearFilters() {
  filters.value = Object.fromEntries(Object.keys(filters.value).map((key) => [key, []]));
}

const visibleTasks = computed(() => {
  const { triggers = [], statuses = [], actions = [] } = taskFilters.value;
  const query = search.value.trim().toLowerCase();
  return tasks.value
    .filter((task) => {
      if (triggers.length === 0) return true;
      const key = task.trigger.kind === "schedule" ? "schedule" : task.trigger.event;
      return triggers.includes(key);
    })
    .filter((task) => {
      if (statuses.length === 0) return true;
      return statuses.some((status) => {
        if (status === "enabled") return task.enabled;
        if (status === "paused") return !task.enabled;
        if (status === "running") return task.running !== null;
        return task.last_run?.status === "failed";
      });
    })
    .filter((task) => {
      if (actions.length === 0) return true;
      const kinds = new Set(flatten(task.actions).map((action) => action.kind));
      return actions.some((kind) => kinds.has(kind as never));
    })
    .filter((task) => {
      if (!query) return true;
      const texts = [
        task.name,
        describeTrigger(task.trigger),
        task.trigger.kind === "event" ? task.trigger.prefix_pattern : "",
        task.trigger.kind === "event" ? task.trigger.body_pattern : "",
        ...flatten(task.actions).map((action) => (action.kind === "command" ? action.text : "")),
      ];
      return texts.join("\n").toLowerCase().includes(query);
    })
    .toSorted(
      (a, b) =>
        (order.value.get(a.id) ?? Number.POSITIVE_INFINITY) -
          (order.value.get(b.id) ?? Number.POSITIVE_INFINITY) || compareTasks(a, b),
    );
});

/** 启用的在前，按下次执行时间排。 */
function compareTasks(a: AutomationTask, b: AutomationTask): number {
  if (a.enabled !== b.enabled) return a.enabled ? -1 : 1;
  const left = a.next_run_at ? Date.parse(a.next_run_at) : Number.POSITIVE_INFINITY;
  const right = b.next_run_at ? Date.parse(b.next_run_at) : Number.POSITIVE_INFINITY;
  return left - right;
}

/**
 * 列表顺序只在完整加载时排一次（进入页面、切换服务器、从编辑页回来）。
 * 开关、立即执行和后台刷新都不挪动卡片，免得刚操作的那张卡片从鼠标下跑掉。
 */
const order = ref(new Map<string, number>());

function resort() {
  order.value = new Map(tasks.value.toSorted(compareTasks).map((task, index) => [task.id, index]));
}

const bounds = computed(() => rangeBounds(range.value, new Date(now.value)));

// ---------------------------------------------------------------- 数据

// 下面几种请求各自编号：切换服务器、筛选时旧请求可能比新的晚回来，只用最后发出的那次
let tasksSeq = 0;
let runsSeq = 0;
let plannedSeq = 0;

async function loadTasks(silent = false, reorder = !silent) {
  if (!serverId.value) return;
  const seq = ++tasksSeq;
  if (!silent) loading.value = true;
  try {
    const [list, problems] = await Promise.all([
      automationApi.list(serverId.value),
      automationApi.fileProblems(serverId.value),
    ]);
    if (seq !== tasksSeq) return;
    // 按差异更新：内容没变的卡片沿用原来的对象，界面上完全不动
    tasks.value = mergeUpdates(tasks.value, list, (task) => task.id);
    fileProblems.value = mergeUpdates(fileProblems.value, problems, (problem) => problem.file);
    // 任务没了，它卡片上的失败提示也去掉
    for (const key of cardErrors.value.keys()) {
      if (!list.some((task) => cardKey(task) === key)) cardErrors.value.delete(key);
    }
    now.value = Date.now();
    if (reorder) resort();
  } catch (error) {
    if (seq === tasksSeq && !silent)
      toast.error(i18n.t("automation.load_failed_reason", { error: serviceErrorText(error) }));
  } finally {
    if (seq === tasksSeq) {
      loading.value = false;
      loaded.value = true;
    }
  }
}

async function loadRuns() {
  if (!serverId.value || tab.value !== "schedule") return;
  const seq = ++runsSeq;
  // 计划时间也在这里取：之前单独取的作废，之后单独取的比这次新
  const plannedAt = ++plannedSeq;
  const { from, to } = bounds.value;
  let runList, skippedList, plannedList;
  try {
    [runList, skippedList, plannedList] = await Promise.all([
      automationApi.runs(serverId.value, from, to),
      automationApi.skippedBetween(serverId.value, from, to),
      automationApi.plannedBetween(serverId.value, from, to),
    ]);
  } catch (error) {
    console.warn("[automation] failed to load runs", error);
    return;
  }
  if (seq !== runsSeq) return;
  runs.value = mergeUpdates(runs.value, runList, (run) => run.id);
  skipped.value = mergeUpdates(skipped.value, skippedList, (skip) => skip.id);
  if (plannedAt === plannedSeq)
    planned.value = mergeUpdates(planned.value, plannedList, (item) => item.task_id);
  // 正在看的那次执行还在跑：详情跟着换成最新的
  const open = detailRecord.value;
  if (detailOpen.value && open && !isSkip(open) && !isPlanned(open)) {
    const latest = runList.find((run) => run.id === open.id);
    if (latest) detailRecord.value = latest;
  }
}

// 区间起止也算进来：页面开着过了午夜，「最近」「今天」这类区间往后挪一天，要重新取
watch(
  [
    tab,
    () => range.value,
    serverId,
    () => bounds.value.from.getTime(),
    () => bounds.value.to.getTime(),
  ],
  () => loadRuns(),
);

// 计划时间由后端按任务定义算：启停、改定时、改次数、删除任务后要重新取。
// 桌面端这些变化后端都会推送，收到后连同计划时间一起刷新（watchChanges）；
// 网页模式还没有推送，改成任务数据一变就重新取。
if (isBrowserEnv()) {
  const plannedKey = computed(() =>
    JSON.stringify(
      tasks.value.map((task) => [
        task.id,
        task.name,
        task.enabled,
        task.trigger,
        task.settings.max_runs,
        task.run_count,
      ]),
    ),
  );
  watch(plannedKey, async () => {
    if (!serverId.value || tab.value !== "schedule") return;
    const seq = ++plannedSeq;
    const { from, to } = bounds.value;
    try {
      const result = await automationApi.plannedBetween(serverId.value, from, to);
      if (seq === plannedSeq)
        planned.value = mergeUpdates(planned.value, result, (item) => item.task_id);
    } catch (error) {
      console.warn("[automation] failed to load planned runs", error);
    }
  });
}

watch(serverId, () => {
  taskFilters.value = { triggers: [], statuses: [], actions: [] };
  runFilters.value = { tasks: [], results: [], triggers: [] };
  detailOpen.value = false;
  historyOpen.value = false;
  // 删除确认、卡片上的失败提示都是上一台服务器的任务的
  deleteTarget.value = null;
  cardErrors.value.clear();
  // 上一台服务器的任务和记录不能留着：新的还没回来或加载失败时，会被当成这台的来操作
  tasks.value = [];
  fileProblems.value = [];
  runs.value = [];
  skipped.value = [];
  planned.value = [];
  seenTaskNames.clear();
  loaded.value = false;
  loadTasks();
});

/** 同一个任务：复制过的实例里任务 ID 会相同，要连服务器一起比（操作返回时可能已经切到别的服务器）。 */
const sameTask = (a: AutomationTask, b: AutomationTask) =>
  a.id === b.id && a.server_id === b.server_id;

function replaceTask(task: AutomationTask) {
  const index = tasks.value.findIndex((item) => sameTask(item, task));
  if (index >= 0) tasks.value.splice(index, 1, task);
}

function cardFailed(task: AutomationTask, action: CardAction, error: unknown) {
  // 回来时已经切到别的服务器：那台的卡片不在了，不记
  if (task.server_id !== serverId.value) return;
  cardErrors.value.set(cardKey(task), {
    action,
    message: i18n.t(`automation.${action}_failed`, { error: serviceErrorText(error) }),
  });
}

async function toggleEnabled(task: AutomationTask, enabled: boolean) {
  const key = cardKey(task);
  togglingIds.add(key);
  cardErrors.value.delete(key);
  const queued = task.running?.queued ?? 0;
  try {
    replaceTask(await automationApi.setEnabled(task.server_id, task.id, enabled));
    // 正在执行时停用：这次照常执行完，排队的移出，说清楚
    if (!enabled && task.running) {
      toast.info(
        queued > 0
          ? i18n.t("automation.disable_running_queue", { name: task.name, n: queued })
          : i18n.t("automation.disable_running", { name: task.name }),
      );
    }
  } catch (error) {
    cardFailed(task, "toggle", error);
  } finally {
    togglingIds.delete(key);
  }
}

async function runNow(task: AutomationTask) {
  const key = cardKey(task);
  busyIds.add(key);
  cardErrors.value.delete(key);
  try {
    const result = await automationApi.run(task.server_id, task.id);
    toast.success(
      i18n.t(result === "queued" ? "automation.run_queued" : "automation.run_started", {
        name: task.name,
      }),
    );
    await loadTasks(true);
  } catch (error) {
    cardFailed(task, "run", error);
  } finally {
    busyIds.delete(key);
  }
}

async function cancelRun(task: AutomationTask) {
  const running = task.running;
  if (!running) return;
  const key = cardKey(task);
  cancellingIds.add(key);
  cardErrors.value.delete(key);
  try {
    await automationApi.cancel(task.server_id, task.id, running.run_id);
    await loadTasks(true);
  } catch (error) {
    cardFailed(task, "cancel", error);
  } finally {
    cancellingIds.delete(key);
  }
}

async function confirmDelete() {
  const task = deleteTarget.value;
  if (!task) return;
  deleting.value = true;
  try {
    // 带上确认框打开时看到的版本：之后文件在软件外被改过（不管页面刷新没有）都不删
    await automationApi.delete(task.server_id, task.id, task.revision);
    tasks.value = tasks.value.filter((item) => !sameTask(item, task));
    toast.success(i18n.t("automation.delete_success", { name: task.name }));
    deleteTarget.value = null;
  } catch (error) {
    // 框里的任务已经不是现在的样子了：关掉这个框、刷新列表，让用户看清再决定，
    // 不留着让人再点一次就删掉改过的任务
    const code = serviceErrorCode(error);
    if (code === "file_changed" || code === "task_not_found") {
      deleteTarget.value = null;
      toast.error(
        i18n.t(
          code === "file_changed" ? "automation.delete_file_changed" : "automation.delete_gone",
          {
            name: task.name,
          },
        ),
      );
      await loadTasks(true);
      return;
    }
    deleteError.value = i18n.t("automation.delete_failed", { error: serviceErrorText(error) });
  } finally {
    deleting.value = false;
  }
}

const historyTask = computed(
  () => tasks.value.find((task) => task.id === historyTaskId.value) ?? null,
);

const historyTab = ref<"runs" | "skipped">("runs");

function openHistory(
  task: AutomationTask,
  focusLast = false,
  drawerTab: "runs" | "skipped" = "runs",
) {
  historyTaskId.value = task.id;
  historyFocusRunId.value = focusLast ? (task.last_run?.id ?? null) : null;
  historyFocusSkipId.value = null;
  historyTab.value = drawerTab;
  historyOpen.value = true;
}

/** 复制：打开新建页，表单按这个任务预填。 */
function duplicateTask(task: AutomationTask) {
  router.push({ name: "automation-new", query: { server: task.server_id, from: task.id } });
}

function openRecord(record: RunRecord) {
  detailRecord.value = record;
  detailOpen.value = true;
}

function openEditor(task?: AutomationTask) {
  router.push(
    task
      ? { name: "automation-edit", params: { serverId: task.server_id, id: task.id } }
      : { name: "automation-new" },
  );
}

/** 从编辑页保存回来时定位并短暂高亮刚保存的任务。 */
async function applyHighlight() {
  const id = route.query.highlight;
  if (typeof id !== "string") return;
  router.replace({ name: "automation" });
  tab.value = "tasks";
  await loadTasks(true, true);
  highlightId.value = id;
  await nextTick();
  document
    .querySelector(`[data-task-id="${CSS.escape(id)}"]`)
    ?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  setTimeout(() => {
    if (highlightId.value === id) highlightId.value = null;
  }, 1600);
}

/**
 * 从提醒点“查看”过来：切到任务所在的服务器，打开提醒说的那条记录的详情。
 * 任务还在时在任务的记录抽屉里打开（返回后是执行记录或“未执行”列表）；
 * 任务已经删除时记录还在，直接用详情抽屉打开。
 */
async function applyOpenQuery() {
  const { open, server, view, at, run, skip } = route.query;
  if (typeof open !== "string") return;
  router.replace({ name: "automation" });
  if (typeof server === "string" && server !== serverId.value) {
    serverStore.setCurrentServer(server);
    // 等切换服务器的 watch 先跑完（清筛选、关抽屉、清列表），不然它会把下面打开的抽屉关掉
    await nextTick();
  }
  await loadTasks(true, true);
  const task = tasks.value.find((item) => item.id === open);
  if (!task) {
    await openDeletedRecord(run, skip, at);
    return;
  }
  tab.value = "tasks";
  // 抽屉开着（比如刚从另一条提醒点进来）时先关掉，重新打开才会按新任务加载
  if (historyOpen.value) {
    historyOpen.value = false;
    await nextTick();
  }
  openHistory(task, false, view === "skipped" ? "skipped" : "runs");
  if (typeof run === "string") historyFocusRunId.value = run;
  if (typeof skip === "string") historyFocusSkipId.value = skip;
}

async function openDeletedRecord(runId: unknown, skipId: unknown, at: unknown) {
  try {
    await findDeletedRecord(runId, skipId, at);
  } catch (error) {
    console.warn("[automation] failed to open the record of a deleted task", error);
  }
}

async function findDeletedRecord(runId: unknown, skipId: unknown, at: unknown) {
  if (typeof runId === "string") {
    const record = await automationApi.getRun(serverId.value, runId);
    if (record) openRecord(record);
    return;
  }
  if (typeof skipId !== "string" || typeof at !== "string") return;
  // 未执行记录按那一天取出来再找
  const day = new Date(at);
  day.setHours(0, 0, 0, 0);
  const next = new Date(day);
  next.setDate(day.getDate() + 1);
  const items = await automationApi.skippedBetween(serverId.value, day, next);
  const record = items.find((item) => item.id === skipId);
  if (record) openRecord(record);
}

// 页面缓存着时从别处跳过来也会触发
watch(
  () => route.query.open,
  (open) => {
    if (open) applyOpenQuery();
  },
);

let timer: ReturnType<typeof setInterval> | null = null;

function startClock() {
  stopClock();
  timer = setInterval(() => {
    now.value = Date.now();
    // 桌面端有推送，状态变了会通知；网页端没有推送通道，靠这里定时刷新任务和日程
    if (isBrowserEnv()) {
      loadTasks(true);
      loadRuns();
    }
  }, 30_000);
  watchChanges();
}

function stopClock() {
  if (timer) clearInterval(timer);
  timer = null;
  if (changeTimer) clearTimeout(changeTimer);
  changeTimer = null;
  stopChanges?.();
  stopChanges = null;
}

// 后端推送任务状态变化时刷新；一次执行会连续推好几条，合并成一次刷新
let stopChanges: (() => void) | null = null;
let changeTimer: ReturnType<typeof setTimeout> | null = null;

function watchChanges() {
  stopChanges?.();
  stopChanges = automationApi.onChanged((change) => {
    if (change.server_id !== serverId.value || changeTimer) return;
    changeTimer = setTimeout(() => {
      changeTimer = null;
      loadTasks(true);
      loadRuns();
    }, 300);
  });
}

onMounted(async () => {
  try {
    await serverStore.refreshList();
  } catch (error) {
    if (import.meta.env.DEV) console.warn("Failed to load servers:", error);
  }
  if (!serverStore.currentServerId && serverStore.servers.length > 0) {
    serverStore.setCurrentServer(serverStore.servers[0].id);
  }
  await loadTasks();
  await applyHighlight();
  await applyOpenQuery();
  startClock();
});

onActivated(() => {
  if (loaded.value) {
    loadTasks(true, true);
    loadRuns();
    applyHighlight();
  }
  startClock();
});
onDeactivated(() => {
  stopClock();
  // 离开页面时收起抽屉，它挂在 body 上，不会跟着页面一起隐藏
  detailOpen.value = false;
  historyOpen.value = false;
});
</script>

<template>
  <div class="auto-view">
    <div class="auto-toolbar">
      <cmz-tab-bar
        :model-value="tab"
        :tabs="tabs"
        :level="2"
        class="auto-tabs"
        @update:model-value="tab = $event === 'schedule' ? 'schedule' : 'tasks'"
      />

      <label class="auto-search">
        <Search :size="15" />
        <input
          v-model="search"
          :placeholder="
            i18n.t(tab === 'tasks' ? 'automation.search_tasks' : 'automation.search_runs')
          "
        />
        <button
          v-if="search"
          type="button"
          class="auto-search-clear"
          :aria-label="i18n.t('automation.clear')"
          @click="search = ''"
        >
          <X :size="14" />
        </button>
      </label>

      <AutomationFilterMenu v-model="filters" :categories="categories" />
      <DateRangeMenu v-if="tab === 'schedule'" v-model="range" />

      <div class="auto-toolbar-spacer"></div>

      <cmz-button
        v-if="serverId"
        class="auto-toolbar-btn"
        :aria-label="i18n.t('automation.create')"
        @click="openEditor()"
      >
        <Plus :size="16" />
        <span class="auto-create-label">{{ i18n.t("automation.create") }}</span>
      </cmz-button>
    </div>

    <div v-if="chips.length > 0" class="auto-chips">
      <span v-for="chip in chips" :key="`${chip.category}:${chip.value}`" class="auto-filter-chip">
        {{ chip.text }}
        <button
          type="button"
          :aria-label="i18n.t('automation.clear')"
          @click="removeChip(chip.category, chip.value)"
        >
          <X :size="12" />
        </button>
      </span>
      <button type="button" class="auto-link-btn" @click="clearFilters">
        {{ i18n.t("automation.filter_clear_all") }}
      </button>
    </div>

    <div v-if="!serverId" class="auto-empty">
      <div class="auto-empty-icon"><CalendarClock :size="28" /></div>
      <div class="auto-empty-title">{{ i18n.t("automation.no_server") }}</div>
    </div>

    <div v-else-if="loading && !loaded" class="auto-loading">
      <cmz-spinner size="md" />
    </div>

    <template v-else-if="tab === 'tasks'">
      <!-- 写坏了的任务文件：改好之前不运行，改好后自动恢复 -->
      <ul v-if="fileProblems.length > 0" class="auto-list auto-broken-list">
        <FileProblemCard
          v-for="problem in fileProblems"
          :key="problem.file"
          :problem="problem"
          :highlighted="highlightId !== null && problem.task_id === highlightId"
        />
      </ul>

      <div v-if="tasks.length === 0 && fileProblems.length === 0" class="auto-empty">
        <div class="auto-empty-icon"><CalendarClock :size="28" /></div>
        <div class="auto-empty-title">{{ i18n.t("automation.empty_title") }}</div>
        <div class="auto-empty-desc">{{ i18n.t("automation.empty_desc") }}</div>
        <cmz-button @click="openEditor()">
          <Plus :size="16" />
          {{ i18n.t("automation.create") }}
        </cmz-button>
      </div>

      <div v-else-if="tasks.length > 0 && visibleTasks.length === 0" class="auto-empty">
        <div class="auto-empty-icon"><SearchX :size="26" /></div>
        <div class="auto-empty-title">{{ i18n.t("automation.no_match") }}</div>
        <cmz-button variant="outline" @click="((search = ''), clearFilters())">
          {{ i18n.t("automation.filter_clear_all") }}
        </cmz-button>
      </div>

      <ul v-else class="auto-list">
        <AutomationTaskCard
          v-for="task in visibleTasks"
          :key="task.id"
          :task="task"
          :now="now"
          :busy="busyIds.has(cardKey(task))"
          :toggling="togglingIds.has(cardKey(task))"
          :cancelling="cancellingIds.has(cardKey(task))"
          :highlighted="highlightId === task.id"
          :error="cardErrors.get(cardKey(task)) ?? null"
          @toggle="(v: boolean) => toggleEnabled(task, v)"
          @run="runNow(task)"
          @cancel="cancelRun(task)"
          @edit="openEditor(task)"
          @remove="deleteTarget = task"
          @history="openHistory(task)"
          @open-last="openHistory(task, true)"
          @open-skipped="openHistory(task, false, 'skipped')"
          @duplicate="duplicateTask(task)"
        />
      </ul>
    </template>

    <ScheduleTimeline
      v-else
      :tasks="tasks"
      :runs="runs"
      :skipped="skipped"
      :planned="planned"
      :from="bounds.from"
      :to="bounds.to"
      :now="now"
      :filters="runFilters"
      :search="search"
      :selected-id="detailOpen ? (detailRecord?.id ?? null) : null"
      @open="openRecord"
    />

    <!-- 抽屉只遮住内容区，侧边栏和顶栏照常可用 -->
    <RunDetailDrawer v-model:open="detailOpen" :record="detailRecord" scope=".app-content" />
    <TaskRunsDrawer
      v-model:open="historyOpen"
      :task="historyTask"
      :focus-run-id="historyFocusRunId"
      :focus-skip-id="historyFocusSkipId"
      :tab="historyTab"
      :now="now"
      scope=".app-content"
      @changed="loadTasks(true)"
    />

    <SLConfirmDialog
      :visible="deleteTarget !== null"
      :title="i18n.t('automation.delete_title')"
      :message="i18n.t('automation.delete_message', { name: escapeHtml(deleteTarget?.name ?? '') })"
      :confirm-text="i18n.t('automation.delete')"
      :loading="deleting"
      :error="deleteError"
      dangerous
      @confirm="confirmDelete"
      @cancel="deleteTarget = null"
      @close="deleteTarget = null"
    />
  </div>
</template>
