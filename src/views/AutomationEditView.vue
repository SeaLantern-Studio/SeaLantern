<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, provide, reactive, ref, toRaw, watch } from "vue";
import { onBeforeRouteLeave, useRoute, useRouter } from "vue-router";
import { useToast } from "cmzya-modern-ui";
import {
  ArrowLeft,
  CalendarClock,
  ChevronDown,
  LayoutTemplate,
  ListPlus,
  Zap,
} from "lucide-vue-next";
import { i18n } from "@language";
import { useServerStore } from "@stores/serverStore";
import { TASK_SERVER } from "@components/views/automation/editor/taskServer";
import { serviceErrorCode, serviceErrorText } from "@components/views/automation/automationText";
import {
  automationApi,
  type AutomationAction,
  type AutomationSettings,
  type AutomationTask,
  type AutomationTaskDraft,
  type DraftInspection,
  type DraftIssue,
  type EventMatcher,
  type IssueField,
  isFileChangedError,
} from "@api/automation";
import {
  buildExpression,
  defaultScheduleForm,
  parseExpression,
  validateSchedule,
  type ScheduleForm,
} from "@components/views/automation/cronSchedule";
import SLConfirmDialog from "@components/common/SLConfirmDialog.vue";
import ScheduleFields from "@components/views/automation/editor/ScheduleFields.vue";
import TaskIconPicker from "@components/views/automation/editor/TaskIconPicker.vue";
import EventMatcherFields from "@components/views/automation/editor/EventMatcherFields.vue";
import ActionList from "@components/views/automation/editor/ActionList.vue";
import ActionStepEditor from "@components/views/automation/editor/ActionStepEditor.vue";
import AdvancedSettings from "@components/views/automation/editor/AdvancedSettings.vue";
import {
  createAction,
  flatten,
  locate,
  stepNumbers,
  type StepErrors,
} from "@components/views/automation/actionTree";
import "@styles/views/automation/index.css";

const route = useRoute();
const router = useRouter();
const toast = useToast();
const serverStore = useServerStore();

const taskId = computed(() => (route.name === "automation-edit" ? String(route.params.id) : null));
const isNew = computed(() => taskId.value === null);

interface FormState {
  name: string;
  icon: string | null;
  iconColor: string | null;
  enabled: boolean;
  triggerKind: "schedule" | "event";
  schedule: ScheduleForm;
  matcher: EventMatcher;
  actions: AutomationAction[];
  settings: AutomationSettings;
}

/**
 * 新任务的默认执行规则，由后端给（规则只在后端一份）。新建页加载完之前表单不显示，
 * 在那之前这里是空对象，不会被用到。
 */
let defaultSettings = {} as AutomationSettings;

function emptyForm(): FormState {
  return {
    name: "",
    icon: null,
    iconColor: null,
    enabled: true,
    triggerKind: "schedule",
    schedule: defaultScheduleForm(),
    matcher: {
      event: "player_join",
      players: [],
      keyword: "",
      prefix_pattern: "",
      body_pattern: "",
    },
    actions: [],
    settings: structuredClone(defaultSettings),
  };
}

const form = reactive<FormState>(emptyForm());
const snapshot = ref("");
/** 打开编辑时任务文件的版本号，保存时带回去（见 `AutomationTask.revision`）。 */
const loadedRevision = ref<string | null>(null);
/** 正在读任务（编辑、复制）或新任务的默认设置，读完才显示表单。 */
const loading = ref(true);
const saving = ref(false);
/** 表单滚动后在工具栏下面显示分隔线。 */
const scrolled = ref(false);
const saved = ref(false);
const selectedId = ref<string | null>(null);
const advancedOpen = ref(false);
/** 任务所属的服务器：编辑看地址，复制看来源任务所在的（?server=），新建用当前选中的。 */
const serverId = ref(
  route.name === "automation-edit"
    ? String(route.params.serverId)
    : typeof route.query.server === "string"
      ? route.query.server
      : serverStore.currentServerId || "",
);
provide(TASK_SERVER, serverId);

function takeSnapshot() {
  snapshot.value = JSON.stringify(form);
}

const dirty = computed(() => JSON.stringify(form) !== snapshot.value);

function fill(next: FormState) {
  Object.assign(form, structuredClone(next));
  selectedId.value = form.actions[0]?.id ?? null;
}

// ---------------------------------------------------------------- 模板

type TemplateKey = "safe_backup" | "daily_restart" | "crash_restart" | "player_welcome";
const TEMPLATES: TemplateKey[] = [
  "safe_backup",
  "daily_restart",
  "crash_restart",
  "player_welcome",
];
const TEMPLATE_ICONS: Record<TemplateKey, string> = {
  safe_backup: "archive",
  daily_restart: "rotate-cw",
  crash_restart: "heart-pulse",
  player_welcome: "hand",
};

function command(text: string): AutomationAction {
  return { ...(createAction("command") as Extract<AutomationAction, { kind: "command" }>), text };
}

function applyTemplate(key: TemplateKey) {
  const next = emptyForm();
  next.name = i18n.t(`automation.template_${key}`);
  next.icon = TEMPLATE_ICONS[key];
  if (key === "safe_backup") {
    next.schedule = { ...defaultScheduleForm(), kind: "weekly", time: "05:00", weekdays: [1, 4] };
    next.actions = [
      command(i18n.t("automation.template_backup_say")),
      { ...(createAction("wait") as Extract<AutomationAction, { kind: "wait" }>), seconds: 300 },
      createAction("stop"),
      createAction("backup"),
      createAction("start"),
    ];
  } else if (key === "daily_restart") {
    next.schedule = { ...defaultScheduleForm(), kind: "daily", time: "04:00" };
    next.actions = [
      command(i18n.t("automation.template_restart_say")),
      createAction("wait"),
      createAction("restart"),
    ];
  } else if (key === "player_welcome") {
    next.triggerKind = "event";
    next.matcher = {
      event: "player_join",
      players: [],
      keyword: "",
      prefix_pattern: "",
      body_pattern: "",
    };
    // 等玩家加载完再发，不然消息会被进服时的刷屏盖掉
    next.actions = [
      { ...(createAction("wait") as Extract<AutomationAction, { kind: "wait" }>), seconds: 3 },
      command(i18n.t("automation.template_welcome_say")),
    ];
    // 几个人同时进服时排队依次欢迎，不漏掉任何人
    next.settings.when_running = "queue";
    next.settings.queue_limit = 20;
    next.settings.rate_limit_per_minute = 30;
  } else {
    next.triggerKind = "event";
    next.matcher = {
      event: "server_crashed",
      players: [],
      keyword: "",
      prefix_pattern: "",
      body_pattern: "",
    };
    next.settings.rate_limit_per_minute = 2;
    next.actions = [createAction("record_start"), createAction("start"), createAction("notify")];
    const notify = next.actions[2];
    if (notify.kind === "notify") notify.title = i18n.t("automation.template_crash_notify");
  }
  fill(next);
}

// ---------------------------------------------------------------- 加载

/** 复制任务时的来源任务 id（新建页带 ?from=，来源所在的服务器在 ?server=）。 */
const copyFrom = computed(() =>
  isNew.value && typeof route.query.from === "string" ? route.query.from : null,
);

function formFromTask(task: AutomationTask): FormState {
  const next = emptyForm();
  next.name = task.name;
  next.icon = task.icon;
  next.iconColor = task.icon_color;
  next.enabled = task.enabled;
  next.actions = task.actions;
  next.settings = task.settings;
  if (task.trigger.kind === "schedule") {
    next.schedule = parseExpression(task.trigger.cron_expression);
  } else {
    const { kind: _kind, ...matcher } = task.trigger;
    next.triggerKind = "event";
    next.matcher = matcher;
  }
  return next;
}

onMounted(async () => {
  if (isNew.value && !copyFrom.value) {
    try {
      defaultSettings = await automationApi.defaultSettings();
      fill(emptyForm());
      takeSnapshot();
    } catch (error) {
      toast.error(i18n.t("automation.load_task_failed", { error: serviceErrorText(error) }));
      saved.value = true;
      router.replace({ name: "automation" });
    } finally {
      loading.value = false;
    }
    return;
  }
  try {
    const task = await automationApi.get(serverId.value, copyFrom.value ?? taskId.value!);
    if (!task) {
      toast.error(i18n.t("automation.not_found"));
      saved.value = true;
      router.replace({ name: "automation" });
      return;
    }
    if (copyFrom.value) {
      // 副本默认停用：事件任务和原任务同时开着会重复执行，保存后再打开
      takeSnapshot();
      const next = formFromTask(task);
      next.name = i18n.t("automation.duplicate_name", { name: task.name });
      next.enabled = false;
      fill(next);
      return;
    }
    fill(formFromTask(task));
    loadedRevision.value = task.revision;
    takeSnapshot();
  } catch (error) {
    // 读不到任务时回列表，不留一张空表单（那时点保存会用空内容覆盖原任务）
    saved.value = true;
    if (serviceErrorCode(error) === "file_invalid") {
      // 任务文件有误：原因写在列表里那张「文件有误」卡片上，回去定位到它
      toast.error(i18n.t("automation.service_error_file_invalid"));
      router.replace({
        name: "automation",
        query: { highlight: copyFrom.value ?? taskId.value! },
      });
      return;
    }
    toast.error(i18n.t("automation.load_task_failed", { error: serviceErrorText(error) }));
    router.replace({ name: "automation" });
  } finally {
    loading.value = false;
  }
});

// ---------------------------------------------------------------- 动作

const selected = computed(() => (selectedId.value ? locate(form.actions, selectedId.value) : null));
const numbers = computed(() => stepNumbers(form.actions));

/** 选中步骤能用的变量（后端按执行时的规则算）：触发事件的、外面的监听和循环带出的、前面设置过的。 */
const stepVariables = computed(() =>
  selectedId.value ? (inspection.value.variables.steps[selectedId.value] ?? []) : [],
);

function removeSelected() {
  const loc = selected.value;
  if (!loc) return;
  loc.list.splice(loc.index, 1);
  selectedId.value = loc.list[Math.min(loc.index, loc.list.length - 1)]?.id ?? null;
}

function moveSelected(delta: -1 | 1) {
  const loc = selected.value;
  if (!loc) return;
  const target = loc.index + delta;
  if (target < 0 || target >= loc.list.length) return;
  const [item] = loc.list.splice(loc.index, 1);
  loc.list.splice(target, 0, item);
}

// ---------------------------------------------------------------- 校验

const submitted = ref(false);
const expressionTouched = ref(false);

/**
 * 点过保存之后新出现的输入框（新加的步骤、换了定时方式或事件后的输入框）先不报错，
 * 填过或再点一次保存才报（12-06 定的规则）。这里记下点保存那一刻已经在的。
 */
const submittedSteps = ref(new Set<string>());
const submittedTrigger = ref("");
/** 点保存之后改过内容的新步骤。 */
const touchedSteps = ref(new Set<string>());

const triggerShape = () =>
  form.triggerKind === "schedule"
    ? `schedule:${form.schedule.kind}`
    : `event:${form.matcher.event}`;

const BRANCH_KEYS = new Set([
  "on_match",
  "on_timeout",
  "on_true",
  "on_false",
  "body",
  "on_exit_unmet",
]);
/** 一步自己的内容（不含分支里的步骤，改分支里的步骤不算改了这一步）。 */
const ownContent = (action: AutomationAction) =>
  JSON.stringify(action, (key, value) => (BRANCH_KEYS.has(key) ? undefined : value));

function markSubmitted() {
  submitted.value = true;
  submittedSteps.value = new Set(flatten(form.actions).map((action) => action.id));
  submittedTrigger.value = triggerShape();
  touchedSteps.value = new Set();
}

/** 这一步的问题现在显示不显示。 */
const stepShown = (id: string) =>
  submitted.value && (submittedSteps.value.has(id) || touchedSteps.value.has(id));
/** 触发方式的问题现在显示不显示：换了定时方式或事件后，新出现的输入框等再点保存。 */
const triggerShown = computed(() => submitted.value && submittedTrigger.value === triggerShape());

// 新步骤填过就开始报错（见 stepShown）：选中的步骤内容变了就记下
watch(
  () => (selected.value ? [selected.value.action.id, ownContent(selected.value.action)] : null),
  (now, before) => {
    if (submitted.value && now && before && now[0] === before[0] && now[1] !== before[1]) {
      touchedSteps.value.add(now[0]);
    }
  },
);

watch(
  () => form.schedule.kind,
  () => (expressionTouched.value = false),
);

/** 现在填的内容拼成的任务（保存和后端查询都用）。 */
function buildDraft(): AutomationTaskDraft {
  return {
    server_id: serverId.value,
    name: form.name.trim(),
    icon: form.icon,
    icon_color: form.iconColor,
    enabled: form.enabled,
    trigger:
      form.triggerKind === "schedule"
        ? { kind: "schedule", cron_expression: buildExpression(form.schedule) }
        : { kind: "event", ...clone(form.matcher) },
    actions: clone(form.actions),
    settings: clone(form.settings),
  };
}

/**
 * 后端对整个任务的查询结果（规则只在后端一份）：所有问题、下次执行时间等。
 * 每次修改停顿 0.3 秒再查。问题在第一次点保存之后才显示；下次执行时间一直显示。
 */
const inspection = ref<DraftInspection>({
  issues: [],
  next_run_at: null,
  time_zone: null,
  is_once: false,
  interval_max_minutes: 0,
  variables: { trigger: [], steps: {}, listens: {} },
  loops_without_wait: [],
});
let inspectToken = 0;
let inspectTimer: ReturnType<typeof setTimeout> | undefined;

/** 查 `draft`（默认是现在填的内容）；查不到时返回空。 */
async function inspect(draft: AutomationTaskDraft = buildDraft()): Promise<DraftInspection | null> {
  // 表单还没读好（新建页的默认设置、编辑页的任务）时不查，读好后再查
  if (loading.value) return null;
  const token = ++inspectToken;
  let result: DraftInspection;
  try {
    result = await automationApi.inspectDraft(draft);
  } catch {
    // 查不到时不拦着，保存时后端还会再检查一次
    return null;
  }
  if (token === inspectToken) inspection.value = result;
  return result;
}

watch(
  form,
  () => {
    // 一改就作废已经发出去的：等 0.3 秒期间它回来，查的是改之前的内容
    inspectToken++;
    clearTimeout(inspectTimer);
    inspectTimer = setTimeout(() => void inspect(), 300);
  },
  { deep: true, immediate: true },
);
watch(loading, (now) => {
  if (!now) void inspect();
});
onBeforeUnmount(() => clearTimeout(inspectTimer));

/** 单次执行的定时（后端按表达式判断，自定义表达式写成单次的也算）。 */
const isOnce = computed(() => form.triggerKind === "schedule" && inspection.value.is_once);

// 单次执行只会执行一次，总执行次数固定为 1；换回周期时恢复原来的设置
let maxRunsBeforeOnce: number | null = null;
watch(isOnce, (once, was) => {
  // 打开任务后第一次查询才知道是单次：这时改总次数不算用户改了内容，不提示未保存
  const wasClean = !dirty.value;
  if (once) {
    if (form.settings.max_runs !== 1) maxRunsBeforeOnce = form.settings.max_runs;
    form.settings.max_runs = 1;
  } else if (was) {
    form.settings.max_runs = maxRunsBeforeOnce;
  }
  if (wasClean) takeSnapshot();
});

const issueText = (issue: DraftIssue) =>
  i18n.t(`automation.error_${issue.message.code}`, issue.message.params);

/** 任务本身某一项的第一个问题。 */
function taskIssue(field: IssueField): DraftIssue | undefined {
  return inspection.value.issues.find((issue) => issue.action_id === null && issue.field === field);
}

/** 定时表单本身没填对（日期、时间等）时还拼不出表达式，这时只提示表单的问题。 */
const scheduleFormError = computed(() =>
  form.triggerKind === "schedule" ? validateSchedule(form.schedule) : null,
);

const scheduleErrors = computed(() => {
  if (form.triggerKind !== "schedule") return {};
  const formError = scheduleFormError.value;
  if (formError) {
    return triggerShown.value
      ? {
          [formError]: i18n.t(`automation.schedule_error_${formError}`, {
            max: inspection.value.interval_max_minutes,
          }),
        }
      : {};
  }
  const issue = taskIssue("schedule");
  if (!issue) return {};
  const custom = form.schedule.kind === "custom";
  // 单次时间已过一直提示；自定义表达式写错了离开输入框就提示（没填在点保存之后）；其他在点保存之后
  const code = issue.message.code;
  const show =
    triggerShown.value ||
    code === "once_passed" ||
    (custom && expressionTouched.value && code !== "schedule_required");
  // 问题显示在哪个输入框下：自定义的在表达式框，每隔几分钟的在间隔框，其他在时间框
  const field = custom ? "expression" : form.schedule.kind === "interval" ? "interval" : "time";
  return show ? { [field]: issueText(issue) } : {};
});

const matcherErrors = computed(() => {
  if (!triggerShown.value || form.triggerKind !== "event") return {};
  const errors: Partial<Record<"prefix_pattern" | "body_pattern", string>> = {};
  for (const field of ["prefix_pattern", "body_pattern"] as const) {
    const issue = taskIssue(field);
    if (issue) errors[field] = issueText(issue);
  }
  return errors;
});

/** 每一步的问题：同一个输入项只显示第一个。 */
const stepProblems = computed(() => {
  const result = new Map<string, StepErrors>();
  for (const issue of inspection.value.issues) {
    if (issue.action_id === null) continue;
    const errors = result.get(issue.action_id) ?? {};
    errors[issue.field] ??= issueText(issue);
    result.set(issue.action_id, errors);
  }
  return result;
});

const invalidIds = computed(() => new Set([...stepProblems.value.keys()].filter(stepShown)));

const selectedErrors = computed(() =>
  selectedId.value && stepShown(selectedId.value)
    ? (stepProblems.value.get(selectedId.value) ?? {})
    : {},
);

const nameError = computed(() => {
  const issue = taskIssue("name");
  return submitted.value && issue ? issueText(issue) : "";
});
const actionsError = computed(() => {
  const issue = taskIssue("actions");
  return submitted.value && issue ? issueText(issue) : "";
});
/** 执行规则里超出范围的数值，按设置项名，显示在对应的输入框下面。 */
const settingErrors = computed(() => {
  const errors: Partial<Record<string, string>> = {};
  if (!submitted.value) return errors;
  for (const issue of inspection.value.issues) {
    if (issue.action_id === null && issue.field === "settings") {
      errors[String(issue.message.params.setting)] = issueText(issue);
    }
  }
  return errors;
});

/**
 * 要保存的内容有没有问题。`formError` 是点保存那一刻定时表单的问题（前端表单还拼不成表达式的，
 * 如时间没填）；`checked` 是对要保存的内容查的结果，查不到（为空）时不拦着，后端保存时还会检查。
 */
function hasProblems(formError: string | null, checked: DraftInspection | null): boolean {
  if (formError !== null) return true;
  return (checked?.issues.length ?? 0) > 0;
}

// ---------------------------------------------------------------- 保存与离开

/** 深拷贝表单里的值。structuredClone 不认 Vue 的响应式代理，要先取原始对象。 */
function clone<T>(value: T): T {
  return structuredClone(toRaw(value));
}

/**
 * 保存途中已经离开了编辑页：保存照样进行，结束后不再跳回列表（不把用户从别的页面拉回来），
 * 结果用提示说（带任务名，因为用户已经不在这一页）。
 */
let leftWhileSaving = false;

async function save() {
  // 检查要等后端回来：等的期间再点保存不能再发一次（否则新建出两个任务）
  if (saving.value) return;
  saving.value = true;
  markSubmitted();
  // 点保存这一刻就定下存什么、存到哪：检查要等后端回来，这期间可以离开编辑页（地址变了，
  // 不能再按地址判断是新建还是修改），表单也可能还在改。检查和保存用同一份内容
  const draft = buildDraft();
  const formError = scheduleFormError.value;
  const target = isNew.value ? null : taskId.value;
  const server = serverId.value;
  const revision = loadedRevision.value;
  clearTimeout(inspectTimer);
  const checked = await inspect(draft);
  if (hasProblems(formError, checked)) {
    saving.value = false;
    if (leftWhileSaving) {
      toast.error(i18n.t("automation.save_left_invalid", { name: draft.name }));
      return;
    }
    const first = [...stepProblems.value.keys()][0];
    if (first) selectedId.value = first;
    // 执行规则默认收起，有问题时展开，不然看不到是哪一项
    if (Object.keys(settingErrors.value).length > 0) advancedOpen.value = true;
    toast.error(i18n.t("automation.save_invalid"));
    return;
  }
  try {
    const task =
      target === null
        ? await automationApi.create(draft)
        : await automationApi.update(server, target, draft, revision);
    // 正在执行的那一次按旧配置跑完；同时停用的话排队的移出。保存时说清楚
    const key = !task.running
      ? "automation.save_success"
      : task.enabled
        ? "automation.save_success_running"
        : "automation.save_success_running_disabled";
    toast.success(i18n.t(key, { name: task.name }));
    saved.value = true;
    if (!leftWhileSaving) router.push({ name: "automation", query: { highlight: task.id } });
  } catch (error) {
    if (leftWhileSaving) {
      const reason = isFileChangedError(error)
        ? i18n.t("automation.service_error_file_changed")
        : serviceErrorText(error);
      toast.error(i18n.t("automation.save_left_failed", { name: draft.name, error: reason }));
    } else if (isFileChangedError(error)) {
      // 软件外面改过任务文件：不覆盖，回列表重新打开
      toast.error(i18n.t("automation.save_file_changed"));
    } else {
      toast.error(i18n.t("automation.save_failed_reason", { error: serviceErrorText(error) }));
    }
  } finally {
    saving.value = false;
  }
}

function leave() {
  router.push({ name: "automation" });
}

const leaveConfirm = ref<((ok: boolean) => void) | null>(null);

onBeforeRouteLeave(() => {
  if (saved.value) return true;
  // 正在保存时可以离开（不弹「放弃修改？」：修改没有放弃，正在保存）；结果见 `save`。
  // 不拦着：网页端请求没有超时，网络卡住时保存可能一直不结束
  if (saving.value) {
    leftWhileSaving = true;
    return true;
  }
  if (!dirty.value) return true;
  return new Promise<boolean>((resolve) => {
    leaveConfirm.value = resolve;
  });
});

function answerLeave(ok: boolean) {
  leaveConfirm.value?.(ok);
  leaveConfirm.value = null;
}

// 切换服务器：任务属于原来的服务器，回到列表（有修改时先确认）
watch(
  () => serverStore.currentServerId,
  (id) => {
    if (id && id !== serverId.value) leave();
  },
);
</script>

<template>
  <div class="auto-edit">
    <div class="auto-edit-toolbar" :class="{ 'is-scrolled': scrolled }">
      <cmz-button variant="ghost" size="sm" @click="leave">
        <ArrowLeft :size="16" />
        {{ i18n.t("automation.back") }}
      </cmz-button>
      <div class="auto-toolbar-spacer"></div>
      <cmz-button variant="outline" @click="leave">
        {{ i18n.t("automation.cancel") }}
      </cmz-button>
      <cmz-button :loading="saving" @click="save">{{ i18n.t("automation.save") }}</cmz-button>
    </div>

    <!-- 工具栏固定在顶部，只有下面这块滚动，内容不会从工具栏底下穿过 -->
    <div class="auto-edit-body" @scroll="scrolled = ($event.target as HTMLElement).scrollTop > 0">
      <div v-if="loading" class="auto-loading"><cmz-spinner size="md" /></div>

      <template v-else>
        <div v-if="isNew && !copyFrom" class="auto-templates">
          <LayoutTemplate :size="16" class="auto-templates-icon" />
          <span class="auto-templates-label">{{ i18n.t("automation.from_template") }}</span>
          <button
            v-for="key in TEMPLATES"
            :key="key"
            type="button"
            class="auto-toggle-chip"
            @click="applyTemplate(key)"
          >
            {{ i18n.t(`automation.template_${key}`) }}
          </button>
        </div>

        <section class="auto-section">
          <h3 class="auto-section-title">{{ i18n.t("automation.section_basic") }}</h3>
          <div class="auto-form">
            <div class="auto-field">
              <span class="auto-field-label">
                {{ i18n.t("automation.field_name") }}<span class="auto-required">*</span>
              </span>
              <div class="auto-field-control">
                <div class="auto-name-row">
                  <TaskIconPicker
                    v-model:icon="form.icon"
                    v-model:color="form.iconColor"
                    :kind="form.triggerKind"
                  />
                  <cmz-input
                    v-model="form.name"
                    :placeholder="i18n.t('automation.field_name_placeholder')"
                    :invalid="!!nameError"
                  />
                </div>
                <p v-if="nameError" class="auto-error">{{ nameError }}</p>
              </div>
            </div>
            <div class="auto-field">
              <span class="auto-field-label">{{ i18n.t("automation.field_enabled") }}</span>
              <div class="auto-field-control">
                <label class="auto-switch-row">
                  <cmz-switch v-model="form.enabled" />
                  <span>{{
                    i18n.t(form.enabled ? "automation.enabled_on" : "automation.enabled_off")
                  }}</span>
                </label>
              </div>
            </div>
          </div>
        </section>

        <section class="auto-section">
          <h3 class="auto-section-title">{{ i18n.t("automation.section_trigger") }}</h3>
          <div class="auto-form">
            <div class="auto-field">
              <span class="auto-field-label">{{ i18n.t("automation.field_trigger") }}</span>
              <div class="auto-field-control">
                <div class="auto-trigger-cards">
                  <button
                    type="button"
                    class="auto-trigger-card"
                    :class="{ 'is-active': form.triggerKind === 'schedule' }"
                    :aria-pressed="form.triggerKind === 'schedule'"
                    @click="form.triggerKind = 'schedule'"
                  >
                    <CalendarClock :size="18" />
                    <span class="auto-trigger-card-text">
                      <span class="auto-trigger-card-title">{{
                        i18n.t("automation.trigger_schedule")
                      }}</span>
                      <span class="auto-trigger-card-desc">{{
                        i18n.t("automation.trigger_schedule_desc")
                      }}</span>
                    </span>
                  </button>
                  <button
                    type="button"
                    class="auto-trigger-card"
                    :class="{ 'is-active': form.triggerKind === 'event' }"
                    :aria-pressed="form.triggerKind === 'event'"
                    @click="form.triggerKind = 'event'"
                  >
                    <Zap :size="18" />
                    <span class="auto-trigger-card-text">
                      <span class="auto-trigger-card-title">{{
                        i18n.t("automation.trigger_event")
                      }}</span>
                      <span class="auto-trigger-card-desc">{{
                        i18n.t("automation.trigger_event_desc")
                      }}</span>
                    </span>
                  </button>
                </div>
              </div>
            </div>
            <ScheduleFields
              v-if="form.triggerKind === 'schedule'"
              :schedule="form.schedule"
              :errors="scheduleErrors"
              :next-run-at="scheduleFormError ? null : inspection.next_run_at"
              :time-zone="inspection.time_zone"
              :interval-max="inspection.interval_max_minutes"
              @expression-blur="expressionTouched = !!form.schedule.expression.trim()"
            />
            <EventMatcherFields
              v-else
              :matcher="form.matcher"
              :variables="inspection.variables.trigger"
              :errors="matcherErrors"
            />
          </div>
        </section>

        <section class="auto-section">
          <h3 class="auto-section-title">{{ i18n.t("automation.section_actions") }}</h3>
          <div class="auto-actions-pane">
            <div class="auto-actions-tree">
              <ActionList
                :actions="form.actions"
                :selected-id="selectedId"
                :depth="0"
                :max-depth="form.settings.max_depth"
                :invalid-ids="invalidIds"
                :numbers="numbers"
                :in-loop="false"
                @select="(id: string) => (selectedId = id)"
              />
              <p v-if="actionsError" class="auto-error">{{ actionsError }}</p>
            </div>
            <div class="auto-actions-detail">
              <ActionStepEditor
                v-if="selected"
                :key="selected.action.id"
                :location="selected"
                :number="numbers.get(selected.action.id) ?? 0"
                :variables="stepVariables"
                :listen-variables="inspection.variables.listens[selected.action.id] ?? []"
                :loop-without-wait="inspection.loops_without_wait.includes(selected.action.id)"
                :errors="selectedErrors"
                @remove="removeSelected"
                @move="moveSelected"
              />
              <div v-else class="auto-actions-placeholder">
                <ListPlus :size="22" />
                <span>{{
                  i18n.t(form.actions.length ? "automation.select_step" : "automation.no_steps")
                }}</span>
              </div>
            </div>
          </div>
        </section>

        <section class="auto-section">
          <button
            type="button"
            class="auto-section-toggle"
            :aria-expanded="advancedOpen"
            @click="advancedOpen = !advancedOpen"
          >
            <span class="auto-section-title">{{ i18n.t("automation.section_advanced") }}</span>
            <span class="auto-section-toggle-desc">{{
              i18n.t("automation.section_advanced_desc")
            }}</span>
            <ChevronDown
              :size="16"
              class="auto-section-chevron"
              :class="{ 'is-open': advancedOpen }"
            />
          </button>
          <AdvancedSettings
            v-if="advancedOpen"
            :settings="form.settings"
            :is-schedule="form.triggerKind === 'schedule'"
            :is-once="isOnce"
            :errors="settingErrors"
          />
        </section>
      </template>

      <SLConfirmDialog
        :visible="leaveConfirm !== null"
        :title="i18n.t('automation.discard_title')"
        :message="i18n.t('automation.discard_message')"
        :confirm-text="i18n.t('automation.discard')"
        dangerous
        @confirm="answerLeave(true)"
        @cancel="answerLeave(false)"
        @close="answerLeave(false)"
      />
    </div>
  </div>
</template>
