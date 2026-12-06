<script setup lang="ts">
import { computed, nextTick, onMounted, reactive, ref, watch } from "vue";
import { useToast } from "cmzya-modern-ui";
import { CalendarClock, RotateCcw, SquareTerminal, X } from "lucide-vue-next";
import { i18n } from "@language";
import { cronApi, cronErrorCode, type CronTask, type CronTaskDraft } from "@api/cron";
import {
  INTERVAL_OPTIONS,
  buildExpression,
  defaultScheduleForm,
  parseExpression,
  previewNextRun,
  validateSchedule,
  type ScheduleForm,
  type ScheduleKind,
} from "@utils/cronSchedule";
import { describeSchedule, formatDateTime } from "./scheduleText";

const props = defineProps<{
  serverId: string;
  /** 传入时为编辑，否则为新建。 */
  task: CronTask | null;
}>();

const emit = defineEmits<{
  close: [];
  saved: [task: CronTask];
}>();

const toast = useToast();

type ActionKind = "restart" | "command";

const name = ref("");
const actionKind = ref<ActionKind>("restart");
const command = ref("");
const enabled = ref(true);
const schedule = reactive<ScheduleForm>(defaultScheduleForm());
const saving = ref(false);

const FIELD_KEYS = ["name", "command", "time", "weekdays", "expression"] as const;
type FieldKey = (typeof FIELD_KEYS)[number];

/**
 * 已经可以显示错误的字段：点保存时全部显示；表达式输入后离开输入框也会显示。
 * 切换调度方式或动作时，新出现的字段先不报错，等用户填写或再次保存。
 */
const revealed = reactive(new Set<FieldKey>());

const isEdit = computed(() => props.task !== null);

const kinds: { value: ScheduleKind; labelKey: string }[] = [
  { value: "interval", labelKey: "cron.kind_interval" },
  { value: "hourly", labelKey: "cron.kind_hourly" },
  { value: "daily", labelKey: "cron.kind_daily" },
  { value: "weekly", labelKey: "cron.kind_weekly" },
  { value: "custom", labelKey: "cron.kind_custom" },
];

const actions: { value: ActionKind; labelKey: string; icon: typeof RotateCcw }[] = [
  { value: "restart", labelKey: "cron.action_restart", icon: RotateCcw },
  { value: "command", labelKey: "cron.action_command", icon: SquareTerminal },
];

/** 周一在前、周日在后。 */
const weekdayOrder = [1, 2, 3, 4, 5, 6, 0];

const pad = (value: number) => String(value).padStart(2, "0");
const hourOptions = Array.from({ length: 24 }, (_, h) => ({ value: pad(h), label: pad(h) }));
const minuteOptions = Array.from({ length: 60 }, (_, m) => ({ value: pad(m), label: pad(m) }));
const intervalOptions = INTERVAL_OPTIONS.map((n) => ({ value: n, label: String(n) }));
const hourlyMinuteOptions = Array.from({ length: 60 }, (_, m) => ({ value: m, label: pad(m) }));

const timeHour = computed({
  get: () => schedule.time.split(":")[0] ?? "00",
  set: (value: string) => (schedule.time = `${value}:${timeMinute.value}`),
});
const timeMinute = computed({
  get: () => schedule.time.split(":")[1] ?? "00",
  set: (value: string) => (schedule.time = `${timeHour.value}:${value}`),
});

function reset() {
  revealed.clear();
  saving.value = false;
  const task = props.task;
  Object.assign(schedule, defaultScheduleForm());
  if (!task) {
    name.value = "";
    actionKind.value = "restart";
    command.value = "";
    enabled.value = true;
    return;
  }
  name.value = task.name;
  actionKind.value = task.action.kind;
  command.value = task.action.kind === "command" ? task.action.command : "";
  enabled.value = task.enabled;
  Object.assign(schedule, parseExpression(task.cron_expression));
}

// 切换到另一个任务时重新填充表单
watch(() => props.task?.id, reset, { immediate: true });

watch(
  () => schedule.kind,
  () => ["time", "weekdays", "expression"].forEach((key) => revealed.delete(key as FieldKey)),
);
watch(actionKind, () => revealed.delete("command"));

/** 输入过表达式再离开输入框时开始校验，没填之前不提示格式问题。 */
function revealExpression() {
  if (schedule.expression.trim()) revealed.add("expression");
}

const panelRef = ref<HTMLElement>();
onMounted(async () => {
  await nextTick();
  panelRef.value?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  panelRef.value?.querySelector<HTMLInputElement>("input")?.focus({ preventScroll: true });
});

function toggleWeekday(day: number) {
  const index = schedule.weekdays.indexOf(day);
  if (index >= 0) schedule.weekdays.splice(index, 1);
  else schedule.weekdays.push(day);
}

const errors = computed(() => {
  const result: Partial<Record<FieldKey, string>> = {};
  if (!name.value.trim()) result.name = i18n.t("cron.error_name");
  if (actionKind.value === "command" && !command.value.trim()) {
    result.command = i18n.t("cron.error_command");
  }
  const scheduleError = validateSchedule(schedule);
  if (scheduleError === "expression" && !schedule.expression.trim()) {
    result.expression = i18n.t("cron.error_expression_required");
  } else if (scheduleError) {
    result[scheduleError] = i18n.t(`cron.error_${scheduleError}`);
  }
  return result;
});

const visibleErrors = computed(() => {
  const result: Partial<Record<FieldKey, string>> = {};
  for (const [key, message] of Object.entries(errors.value) as [FieldKey, string][]) {
    if (revealed.has(key)) result[key] = message;
  }
  return result;
});

const summary = computed(() =>
  validateSchedule(schedule) === null ? describeSchedule(schedule) : "",
);
const preview = computed(() => {
  if (schedule.kind === "custom") return i18n.t("cron.preview_custom");
  const next = previewNextRun(schedule);
  return next ? i18n.t("cron.preview_next", { time: formatDateTime(next) }) : "";
});

function errorMessage(error: unknown): string {
  const code = cronErrorCode(error);
  return code ? i18n.t(`cron.err_${code}`) : String(error);
}

async function save() {
  for (const key of FIELD_KEYS) revealed.add(key);
  if (Object.keys(errors.value).length > 0) return;

  // 命令去掉前导 /：服务器控制台直接接收命令名。
  const commandText = command.value.trim().replace(/^\/+/, "");
  const draft: CronTaskDraft = {
    name: name.value.trim(),
    server_id: props.serverId,
    cron_expression: buildExpression(schedule),
    action:
      actionKind.value === "command"
        ? { kind: "command", command: commandText }
        : { kind: "restart" },
    enabled: enabled.value,
  };

  saving.value = true;
  try {
    const task = props.task
      ? await cronApi.update(props.task.id, draft)
      : await cronApi.create(draft);
    toast.success(i18n.t("cron.save_success", { name: task.name }));
    emit("saved", task);
  } catch (error) {
    toast.error(`${i18n.t("cron.save_failed")}：${errorMessage(error)}`);
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <section
    ref="panelRef"
    class="cron-editor"
    :aria-label="i18n.t(isEdit ? 'cron.editor_edit_title' : 'cron.editor_create_title')"
    @keydown.esc="emit('close')"
  >
    <header class="cron-editor-header">
      <h2 class="cron-editor-title">
        {{ i18n.t(isEdit ? "cron.editor_edit_title" : "cron.editor_create_title") }}
      </h2>
      <cmz-button
        variant="ghost"
        size="sm"
        icon-only
        :aria-label="i18n.t('common.close')"
        @click="emit('close')"
      >
        <X :size="16" />
      </cmz-button>
    </header>

    <form class="cron-editor-form" @submit.prevent="save">
      <div class="cron-field">
        <span class="cron-field-label">
          {{ i18n.t("cron.field_name") }}<span class="cron-required">*</span>
        </span>
        <div class="cron-field-control">
          <cmz-input
            v-model="name"
            :placeholder="i18n.t('cron.field_name_placeholder')"
            :maxlength="60"
            :invalid="!!visibleErrors.name"
          />
          <p v-if="visibleErrors.name" class="cron-error">{{ visibleErrors.name }}</p>
        </div>
      </div>

      <div class="cron-field">
        <span class="cron-field-label">{{ i18n.t("cron.field_action") }}</span>
        <div class="cron-field-control">
          <div class="cron-action-cards" role="radiogroup">
            <button
              v-for="option in actions"
              :key="option.value"
              type="button"
              role="radio"
              class="cron-action-card"
              :class="{ 'is-active': actionKind === option.value }"
              :aria-checked="actionKind === option.value"
              @click="actionKind = option.value"
            >
              <component :is="option.icon" :size="16" />
              <span>{{ i18n.t(option.labelKey) }}</span>
            </button>
          </div>
        </div>
      </div>

      <div v-if="actionKind === 'command'" class="cron-field">
        <span class="cron-field-label">
          {{ i18n.t("cron.field_command") }}<span class="cron-required">*</span>
        </span>
        <div class="cron-field-control">
          <div class="cron-command-input">
            <span class="cron-command-prompt">&gt;</span>
            <cmz-input
              v-model="command"
              :placeholder="i18n.t('cron.field_command_placeholder')"
              :invalid="!!visibleErrors.command"
            />
          </div>
          <p v-if="visibleErrors.command" class="cron-error">{{ visibleErrors.command }}</p>
        </div>
      </div>

      <div class="cron-field">
        <span class="cron-field-label">{{ i18n.t("cron.field_schedule") }}</span>
        <div class="cron-field-control">
          <div class="cron-segmented" role="radiogroup">
            <button
              v-for="option in kinds"
              :key="option.value"
              type="button"
              role="radio"
              class="cron-segmented-item"
              :class="{ 'is-active': schedule.kind === option.value }"
              :aria-checked="schedule.kind === option.value"
              @click="schedule.kind = option.value"
            >
              {{ i18n.t(option.labelKey) }}
            </button>
          </div>
        </div>
      </div>

      <div v-if="schedule.kind === 'interval'" class="cron-field">
        <span class="cron-field-label">{{ i18n.t("cron.interval_label") }}</span>
        <div class="cron-field-control cron-inline">
          <span>{{ i18n.t("cron.interval_every") }}</span>
          <cmz-select
            :model-value="schedule.intervalMinutes"
            :options="intervalOptions"
            class="cron-select-narrow"
            @update:model-value="(v: string | number) => (schedule.intervalMinutes = Number(v))"
          />
          <span>{{ i18n.t("cron.interval_unit") }}</span>
        </div>
      </div>

      <div v-else-if="schedule.kind === 'hourly'" class="cron-field">
        <span class="cron-field-label">{{ i18n.t("cron.time_at") }}</span>
        <div class="cron-field-control cron-inline">
          <span>{{ i18n.t("cron.hourly_at") }}</span>
          <cmz-select
            :model-value="schedule.minute"
            :options="hourlyMinuteOptions"
            max-height="220px"
            class="cron-select-narrow"
            @update:model-value="(v: string | number) => (schedule.minute = Number(v))"
          />
          <span>{{ i18n.t("cron.hourly_unit") }}</span>
        </div>
      </div>

      <template v-else-if="schedule.kind === 'daily' || schedule.kind === 'weekly'">
        <div v-if="schedule.kind === 'weekly'" class="cron-field">
          <span class="cron-field-label">{{ i18n.t("cron.weekdays") }}</span>
          <div class="cron-field-control">
            <div class="cron-weekdays">
              <button
                v-for="day in weekdayOrder"
                :key="day"
                type="button"
                class="cron-weekday"
                :class="{ 'is-active': schedule.weekdays.includes(day) }"
                :aria-pressed="schedule.weekdays.includes(day)"
                @click="toggleWeekday(day)"
              >
                {{ i18n.t(`cron.weekday_${day}`) }}
              </button>
            </div>
            <p v-if="visibleErrors.weekdays" class="cron-error">{{ visibleErrors.weekdays }}</p>
          </div>
        </div>
        <div class="cron-field">
          <span class="cron-field-label">{{ i18n.t("cron.time_at") }}</span>
          <div class="cron-field-control">
            <div class="cron-inline">
              <cmz-select
                :model-value="timeHour"
                :options="hourOptions"
                max-height="220px"
                class="cron-select-narrow"
                @update:model-value="(v: string | number) => (timeHour = String(v))"
              />
              <span class="cron-time-colon">:</span>
              <cmz-select
                :model-value="timeMinute"
                :options="minuteOptions"
                max-height="220px"
                class="cron-select-narrow"
                @update:model-value="(v: string | number) => (timeMinute = String(v))"
              />
            </div>
            <p v-if="visibleErrors.time" class="cron-error">{{ visibleErrors.time }}</p>
          </div>
        </div>
      </template>

      <div v-else class="cron-field">
        <span class="cron-field-label">
          {{ i18n.t("cron.expression") }}<span class="cron-required">*</span>
        </span>
        <div class="cron-field-control" @focusout="revealExpression">
          <cmz-input
            v-model="schedule.expression"
            placeholder="0 0 4 * * *"
            class="cron-mono"
            :invalid="!!visibleErrors.expression"
          />
          <p v-if="visibleErrors.expression" class="cron-error">{{ visibleErrors.expression }}</p>
          <p class="cron-hint">{{ i18n.t("cron.expression_hint") }}</p>
        </div>
      </div>

      <div v-if="summary" class="cron-field">
        <span class="cron-field-label" aria-hidden="true"></span>
        <div class="cron-field-control">
          <div class="cron-summary" aria-live="polite">
            <CalendarClock :size="16" class="cron-summary-icon" />
            <span class="cron-summary-text">{{ summary }}</span>
            <span v-if="preview" class="cron-summary-preview">{{ preview }}</span>
          </div>
        </div>
      </div>

      <!-- 回车提交 -->
      <button type="submit" hidden></button>
    </form>

    <footer class="cron-editor-footer">
      <label v-if="!isEdit" class="cron-enable-row">
        <cmz-switch v-model="enabled" />
        <span>{{ i18n.t("cron.field_enabled") }}</span>
      </label>
      <div class="cron-editor-actions">
        <cmz-button variant="outline" :disabled="saving" @click="emit('close')">
          {{ i18n.t("cron.cancel") }}
        </cmz-button>
        <cmz-button :loading="saving" @click="save">{{ i18n.t("cron.save") }}</cmz-button>
      </div>
    </footer>
  </section>
</template>
