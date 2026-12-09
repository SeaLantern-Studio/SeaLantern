<script setup lang="ts">
import { computed, onMounted, reactive, ref, toRaw, watch } from "vue";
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
import {
  automationApi,
  defaultAutomationSettings,
  type AutomationAction,
  type AutomationSettings,
  type AutomationTask,
  type AutomationTaskDraft,
  type EventMatcher,
} from "@api/automation";
import {
  buildExpression,
  defaultScheduleForm,
  onceAt,
  parseExpression,
  validateSchedule,
  type ScheduleForm,
} from "@utils/cronSchedule";
import SLConfirmDialog from "@components/common/SLConfirmDialog.vue";
import ScheduleFields from "@components/views/automation/ScheduleFields.vue";
import TaskIconPicker from "@components/views/automation/TaskIconPicker.vue";
import EventMatcherFields from "@components/views/automation/EventMatcherFields.vue";
import ActionList from "@components/views/automation/ActionList.vue";
import ActionStepEditor from "@components/views/automation/ActionStepEditor.vue";
import AdvancedSettings from "@components/views/automation/AdvancedSettings.vue";
import { EVENT_VARIABLES } from "@components/views/automation/automationText";
import {
  createAction,
  flatten,
  locate,
  stepNumbers,
} from "@components/views/automation/actionTree";
import "@styles/views/AutomationView.css";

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

function emptyForm(): FormState {
  return {
    name: "",
    icon: null,
    iconColor: null,
    enabled: true,
    triggerKind: "schedule",
    schedule: defaultScheduleForm(),
    matcher: { event: "player_join", players: [], keyword: "", pattern: "" },
    actions: [],
    settings: defaultAutomationSettings(),
  };
}

const form = reactive<FormState>(emptyForm());
const snapshot = ref("");
const loading = ref(false);
const saving = ref(false);
/** 表单滚动后在工具栏下面显示分隔线。 */
const scrolled = ref(false);
const saved = ref(false);
const selectedId = ref<string | null>(null);
const advancedOpen = ref(false);
const serverId = ref(serverStore.currentServerId || "");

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
    next.matcher = { event: "player_join", players: [], keyword: "", pattern: "" };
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
    next.matcher = { event: "server_crashed", players: [], keyword: "", pattern: "" };
    next.settings.rate_limit_per_minute = 2;
    next.actions = [createAction("record_start"), createAction("start"), createAction("notify")];
    const notify = next.actions[2];
    if (notify.kind === "notify") notify.title = i18n.t("automation.template_crash_notify");
  }
  fill(next);
}

// ---------------------------------------------------------------- 加载

/** 复制任务时的来源任务 id（新建页带 ?from=）。 */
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
    takeSnapshot();
    return;
  }
  loading.value = true;
  try {
    const task = await automationApi.get(copyFrom.value ?? taskId.value!);
    if (!task) {
      toast.error(i18n.t("automation.not_found"));
      saved.value = true;
      router.replace({ name: "automation" });
      return;
    }
    serverId.value = task.server_id;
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
    takeSnapshot();
  } finally {
    loading.value = false;
  }
});

// ---------------------------------------------------------------- 动作

const selected = computed(() => (selectedId.value ? locate(form.actions, selectedId.value) : null));
const numbers = computed(() => stepNumbers(form.actions));

/** 选中步骤能用的变量：触发事件的变量，加上所在「监听到了」分支的变量。 */
const stepVariables = computed(() => {
  const names = new Set<string>();
  if (form.triggerKind === "event") {
    for (const name of matcherVariables(form.matcher)) names.add(name);
  }
  const loc = selected.value;
  if (loc) {
    let list = form.actions;
    for (let i = 0; i < loc.path.length - 1; i += 1) {
      const part = loc.path[i];
      if (typeof part !== "number") continue;
      const action = list[part - 1];
      const branch = loc.path[i + 1];
      if (action?.kind !== "listen") break;
      if (branch === "on_match") {
        for (const name of matcherVariables(action.matcher)) names.add(name);
      }
      list = branch === "on_match" ? action.on_match : action.on_timeout;
    }
  }
  return [...names];
});

function matcherVariables(matcher: EventMatcher): string[] {
  if (matcher.event !== "custom") return EVENT_VARIABLES[matcher.event];
  return [...matcher.pattern.matchAll(/\(\?P?<([A-Za-z_]\w*)>/g)].map((match) => match[1]);
}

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

watch(
  () => form.schedule.kind,
  () => (expressionTouched.value = false),
);

/** 启用中的单次任务，时间已经过去就不会再执行了。 */
const oncePassed = computed(() => {
  if (form.triggerKind !== "schedule" || form.schedule.kind !== "once" || !form.enabled) {
    return false;
  }
  const at = onceAt(form.schedule);
  return at !== null && at.getTime() <= Date.now();
});

const isOnce = computed(() => form.triggerKind === "schedule" && form.schedule.kind === "once");

// 单次执行只会执行一次，总执行次数固定为 1；换回周期时恢复原来的设置
let maxRunsBeforeOnce: number | null = null;
watch(isOnce, (once, was) => {
  if (once) {
    if (form.settings.max_runs !== 1) maxRunsBeforeOnce = form.settings.max_runs;
    form.settings.max_runs = 1;
  } else if (was) {
    form.settings.max_runs = maxRunsBeforeOnce;
  }
});

const scheduleErrors = computed(() => {
  if (form.triggerKind !== "schedule") return {};
  const error = validateSchedule(form.schedule);
  if (!error) return oncePassed.value ? { time: i18n.t("automation.schedule_error_past") } : {};
  if (error === "expression") {
    if (!form.schedule.expression.trim()) {
      return submitted.value
        ? { expression: i18n.t("automation.schedule_error_expression_required") }
        : {};
    }
    return submitted.value || expressionTouched.value
      ? { expression: i18n.t("automation.schedule_error_expression") }
      : {};
  }
  return submitted.value ? { [error]: i18n.t(`automation.schedule_error_${error}`) } : {};
});

const matcherErrors = computed(() =>
  submitted.value &&
  form.triggerKind === "event" &&
  form.matcher.event === "custom" &&
  !form.matcher.pattern.trim()
    ? { pattern: i18n.t("automation.error_pattern") }
    : {},
);

/** 每个步骤的问题（不论是否已显示）。 */
const stepProblems = computed(() => {
  const result = new Map<
    string,
    Partial<Record<"command" | "pattern" | "timeout" | "title", string>>
  >();
  for (const action of flatten(form.actions)) {
    const problems: Partial<Record<"command" | "pattern" | "timeout" | "title", string>> = {};
    if (action.kind === "command" && !action.text.trim()) {
      problems.command = i18n.t("automation.error_command");
    }
    if (action.kind === "notify" && !action.title.trim()) {
      problems.title = i18n.t("automation.error_title");
    }
    if (action.kind === "listen") {
      if (action.matcher.event === "custom" && !action.matcher.pattern.trim()) {
        problems.pattern = i18n.t("automation.error_pattern");
      }
      if (action.timeout_seconds > form.settings.listen_max_seconds) {
        problems.timeout = i18n.t("automation.error_listen_timeout", {
          n: form.settings.listen_max_seconds,
        });
      }
    }
    if (Object.keys(problems).length > 0) result.set(action.id, problems);
  }
  return result;
});

const invalidIds = computed(() => new Set(submitted.value ? stepProblems.value.keys() : []));

const selectedErrors = computed(() =>
  submitted.value && selectedId.value ? (stepProblems.value.get(selectedId.value) ?? {}) : {},
);

const nameError = computed(() =>
  submitted.value && !form.name.trim() ? i18n.t("automation.error_name") : "",
);
const actionsError = computed(() =>
  submitted.value && form.actions.length === 0 ? i18n.t("automation.error_actions") : "",
);

function hasProblems(): boolean {
  return (
    !form.name.trim() ||
    form.actions.length === 0 ||
    (form.triggerKind === "schedule" && validateSchedule(form.schedule) !== null) ||
    oncePassed.value ||
    (form.triggerKind === "event" &&
      form.matcher.event === "custom" &&
      !form.matcher.pattern.trim()) ||
    stepProblems.value.size > 0
  );
}

// ---------------------------------------------------------------- 保存与离开

/** 深拷贝表单里的值。structuredClone 不认 Vue 的响应式代理，要先取原始对象。 */
function clone<T>(value: T): T {
  return structuredClone(toRaw(value));
}

async function save() {
  submitted.value = true;
  if (hasProblems()) {
    const first = [...stepProblems.value.keys()][0];
    if (first) selectedId.value = first;
    toast.error(i18n.t("automation.save_invalid"));
    return;
  }
  const draft: AutomationTaskDraft = {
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
  saving.value = true;
  try {
    const task = isNew.value
      ? await automationApi.create(draft)
      : await automationApi.update(taskId.value!, draft);
    // 正在执行的那一次按旧配置跑完；同时停用的话排队的移出。保存时说清楚
    const key = !task.running
      ? "automation.save_success"
      : task.enabled
        ? "automation.save_success_running"
        : "automation.save_success_running_disabled";
    toast.success(i18n.t(key, { name: task.name }));
    saved.value = true;
    router.push({ name: "automation", query: { highlight: task.id } });
  } catch (error) {
    toast.error(`${i18n.t("automation.save_failed")}：${String(error)}`);
  } finally {
    saving.value = false;
  }
}

function leave() {
  router.push({ name: "automation" });
}

const leaveConfirm = ref<((ok: boolean) => void) | null>(null);

onBeforeRouteLeave(() => {
  if (saved.value || !dirty.value) return true;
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
      <cmz-button variant="outline" :disabled="saving" @click="leave">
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
              @expression-blur="expressionTouched = !!form.schedule.expression.trim()"
            />
            <EventMatcherFields v-else :matcher="form.matcher" :errors="matcherErrors" />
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
                :listen-max-seconds="form.settings.listen_max_seconds"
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
