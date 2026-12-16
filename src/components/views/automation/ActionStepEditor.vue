<script setup lang="ts">
/** 选中步骤的参数编辑（编辑页右栏）。 */
import { computed, nextTick, ref, toRaw } from "vue";
import { ArrowDown, ArrowUp, Pencil, Trash2 } from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationAction, BackupContent, ConditionGroup } from "@api/automation";
import EventMatcherFields from "./EventMatcherFields.vue";
import ConditionEditorDialog from "./ConditionEditorDialog.vue";
import NumberField from "./NumberField.vue";
import FieldLabel from "./FieldLabel.vue";
import { ACTION_ICONS, actionKindLabel, describeConditions } from "./automationText";
import SLPopover from "@components/common/SLPopover.vue";
import {
  branchesOf,
  emptyConditionGroup,
  flatten,
  stashedExits,
  type ActionLocation,
  type StepErrors,
  varToken,
} from "./actionTree";

const props = defineProps<{
  location: ActionLocation;
  /** 从上往下数是第几步。 */
  number: number;
  /** 这一步可以使用的变量。 */
  variables: string[];
  /** 监听步骤等到的事件带出的变量（后端算的）。 */
  listenVariables: string[];
  errors: StepErrors;
  /** 会在命令发出前就开始监听（后端算的）。 */
  listensEarly: boolean;
}>();

const emit = defineEmits<{ remove: []; move: [delta: -1 | 1] }>();

const action = computed(() => props.location.action);

const stepText = computed(() => i18n.t("automation.step_n", { n: props.number }));

/** 这一步有可以写变量的输入框。 */
const usesVariables = computed(() =>
  ["notify", "if", "loop", "set_variable"].includes(action.value.kind),
);

const BACKUP_CONTENTS: BackupContent[] = ["world", "config", "plugins", "core", "logs"];

function toggleContent(item: BackupContent) {
  if (action.value.kind !== "backup") return;
  const index = action.value.contents.indexOf(item);
  if (index >= 0) action.value.contents.splice(index, 1);
  else action.value.contents.push(item);
}

const commandBox = ref<HTMLElement>();

/** 在命令输入框的光标处插入变量。 */
/** 命令框点过没有：没点过时光标位置不可信（WebKitGTK 里是 0），插到末尾。 */
let caretKnown = false;
function markCaret() {
  caretKnown = true;
}

async function insertVariable(name: string) {
  if (action.value.kind !== "command") return;
  const textarea = commandBox.value?.querySelector("textarea");
  const token = varToken(name);
  const text = action.value.text;
  const start = caretKnown ? (textarea?.selectionStart ?? text.length) : text.length;
  const end = caretKnown ? (textarea?.selectionEnd ?? text.length) : text.length;
  caretKnown = true;
  action.value.text = text.slice(0, start) + token + text.slice(end);
  await nextTick();
  textarea?.focus();
  textarea?.setSelectionRange(start + token.length, start + token.length);
}

const endTabs = computed(() => [
  { key: "success", label: i18n.t("automation.end_success") },
  { key: "failure", label: i18n.t("automation.end_failure") },
]);

const unmetOptions = computed(() => [
  { value: "fail", label: i18n.t("automation.unmet_fail") },
  { value: "skip", label: i18n.t("automation.unmet_skip") },
]);

const backupRunningOptions = computed(() => [
  { value: "skip", label: i18n.t("automation.backup_running_skip") },
  { value: "fail", label: i18n.t("automation.backup_running_fail") },
  { value: "stop_and_resume", label: i18n.t("automation.backup_running_stop") },
]);

const exitCheckOptions = computed(() => [
  { value: "before_round", label: i18n.t("automation.exit_before_round") },
  { value: "after_round", label: i18n.t("automation.exit_after_round") },
]);

/**
 * 打开或关掉循环的退出条件。打开时默认每轮开始前判断（和任务文件里不写 `check` 时一样）。
 * 关掉时“跑满仍未满足退出条件”分支里的步骤留着（列表里灰显、执行时不会走到），重新打开就恢复。
 */
function toggleExit(on: boolean) {
  const current = action.value;
  if (current.kind !== "loop") return;
  if (on) {
    // 关掉又打开：恢复刚才的条件（在这次编辑里记着）
    current.exit = stashedExits.get(toRaw(current)) ?? {
      check: "before_round",
      condition: emptyConditionGroup(),
    };
  } else {
    if (current.exit) stashedExits.set(toRaw(current), current.exit);
    current.exit = null;
  }
}

/** 分支里有步骤时，删除要先在气泡里确认（会连分支里的步骤一起删掉）。 */
const removeConfirmOpen = ref(false);
const hasBranchSteps = computed(() => branchesOf(action.value).some((list) => list.length > 0));

function requestRemove() {
  if (hasBranchSteps.value) removeConfirmOpen.value = !removeConfirmOpen.value;
  else emit("remove");
}

function confirmRemove() {
  removeConfirmOpen.value = false;
  emit("remove");
}

/** 正在用弹窗编辑的条件：判断的条件，或循环的退出条件。 */
const editingCondition = ref(false);

const editedGroup = computed<ConditionGroup | null>(() => {
  const current = action.value;
  if (current.kind === "if") return current.condition;
  if (current.kind === "loop") return current.exit?.condition ?? null;
  return null;
});

/** 弹窗里能用的变量：循环的退出条件还能用这个循环自己的轮次变量。 */
const conditionVariables = computed(() => {
  const current = action.value;
  const own = current.kind === "loop" ? current.variable.trim() : "";
  return own && !props.variables.includes(own) ? [...props.variables, own] : props.variables;
});

function applyCondition(group: ConditionGroup) {
  const current = action.value;
  if (current.kind === "if") current.condition = group;
  else if (current.kind === "loop" && current.exit) current.exit.condition = group;
}

/** 会停下来等的步骤：等待、监听，和等启动完成的启动 / 重启。循环里一个都没有时所有轮次会一口气跑完。 */
function waits(inner: AutomationAction): boolean {
  switch (inner.kind) {
    case "wait":
    case "listen":
      return true;
    case "start":
    case "restart":
      return inner.wait_ready;
    default:
      return false;
  }
}

const loopWithoutWait = computed(
  () => action.value.kind === "loop" && !flatten(action.value.body).some(waits),
);
</script>

<template>
  <section class="auto-step-editor">
    <header class="auto-step-editor-header">
      <component :is="ACTION_ICONS[action.kind]" :size="18" class="auto-step-editor-icon" />
      <div class="auto-step-editor-title">
        <span class="auto-step-editor-kind">{{ actionKindLabel(action.kind) }}</span>
        <span class="auto-step-editor-path">{{ stepText }}</span>
      </div>
      <div class="auto-step-editor-tools">
        <cmz-tooltip :content="i18n.t('automation.move_up')">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            :disabled="location.index === 0"
            :aria-label="i18n.t('automation.move_up')"
            @click="emit('move', -1)"
          >
            <ArrowUp :size="15" />
          </cmz-button>
        </cmz-tooltip>
        <cmz-tooltip :content="i18n.t('automation.move_down')">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            :disabled="location.index === location.list.length - 1"
            :aria-label="i18n.t('automation.move_down')"
            @click="emit('move', 1)"
          >
            <ArrowDown :size="15" />
          </cmz-button>
        </cmz-tooltip>
        <SLPopover v-model:open="removeConfirmOpen" align="end">
          <template #trigger>
            <cmz-tooltip :content="i18n.t('automation.remove_step')">
              <cmz-button
                variant="ghost"
                size="sm"
                icon-only
                class="auto-danger-btn"
                :aria-label="i18n.t('automation.remove_step')"
                @click="requestRemove"
              >
                <Trash2 :size="15" />
              </cmz-button>
            </cmz-tooltip>
          </template>
          <div class="auto-confirm-bubble">
            <p>{{ i18n.t("automation.remove_step_with_branches") }}</p>
            <div class="auto-confirm-actions">
              <cmz-button size="sm" variant="outline" @click="removeConfirmOpen = false">
                {{ i18n.t("automation.cancel") }}
              </cmz-button>
              <cmz-button size="sm" variant="solid" color="var(--sl-error)" @click="confirmRemove">
                {{ i18n.t("automation.remove_step_confirm") }}
              </cmz-button>
            </div>
          </div>
        </SLPopover>
      </div>
    </header>

    <p v-if="errors.step" class="auto-error auto-step-editor-error">{{ errors.step }}</p>
    <div class="auto-form auto-form-compact">
      <!-- 能用的变量（发送命令另有可点击插入的一行）；不进标签列，免得长译名把整列撑宽 -->
      <div
        v-if="variables.length > 0 && usesVariables"
        class="auto-field-wide auto-inline auto-wrap"
      >
        <span class="auto-field-label">{{ i18n.t("automation.field_variables") }}</span>
        <code v-for="name in variables" :key="name" class="auto-var-chip">{{
          varToken(name)
        }}</code>
      </div>

      <!-- 发送命令 -->
      <template v-if="action.kind === 'command'">
        <div class="auto-field">
          <span class="auto-field-label">
            {{ i18n.t("automation.field_command") }}<span class="auto-required">*</span>
          </span>
          <div ref="commandBox" @focusin="markCaret" class="auto-field-control">
            <cmz-input
              v-model="action.text"
              multiline
              :rows="4"
              resize="vertical"
              class="auto-mono"
              :placeholder="i18n.t('automation.field_command_placeholder')"
              :invalid="!!errors.command"
            />
            <p v-if="errors.command" class="auto-error">{{ errors.command }}</p>
            <p class="auto-hint">{{ i18n.t("automation.command_hint") }}</p>
            <p class="auto-hint">{{ i18n.t("automation.expression_hint") }}</p>
            <div v-if="variables.length > 0" class="auto-inline auto-wrap">
              <span class="auto-hint">{{ i18n.t("automation.insert_variable") }}</span>
              <button
                v-for="name in variables"
                :key="name"
                type="button"
                class="auto-var-chip is-button"
                @click="insertVariable(name)"
              >
                {{ varToken(name) }}
              </button>
            </div>
          </div>
        </div>
        <div class="auto-field">
          <FieldLabel
            :label="i18n.t('automation.unmet_command')"
            :tip="i18n.t('automation.unmet_command_tip')"
          />
          <div class="auto-field-control">
            <cmz-select
              v-model="action.when_unmet"
              :options="unmetOptions"
              class="auto-select-mid"
            />
          </div>
        </div>
      </template>

      <!-- 等待 -->
      <div v-else-if="action.kind === 'wait'" class="auto-field">
        <span class="auto-field-label">{{ i18n.t("automation.field_wait") }}</span>
        <div class="auto-field-control auto-inline">
          <NumberField
            :model-value="action.seconds"
            :invalid="!!errors.seconds"
            @update:model-value="(v: number) => action.kind === 'wait' && (action.seconds = v)"
          />
          <span>{{ i18n.t("automation.unit_seconds") }}</span>
          <p v-if="errors.seconds" class="auto-error">{{ errors.seconds }}</p>
        </div>
      </div>

      <!-- 启动 / 重启 -->
      <template v-else-if="action.kind === 'start' || action.kind === 'restart'">
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_wait_ready") }}</span>
          <div class="auto-field-control">
            <label class="auto-switch-row">
              <cmz-switch v-model="action.wait_ready" />
              <span>{{ i18n.t("automation.wait_ready_desc") }}</span>
            </label>
          </div>
        </div>
        <div v-if="action.wait_ready" class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_timeout") }}</span>
          <div class="auto-field-control auto-inline">
            <NumberField
              :model-value="action.timeout_seconds"
              :invalid="!!errors.timeout"
              @update:model-value="
                (v: number) =>
                  (action.kind === 'start' || action.kind === 'restart') &&
                  (action.timeout_seconds = v)
              "
            />
            <span>{{ i18n.t("automation.unit_seconds") }}</span>
            <p v-if="errors.timeout" class="auto-error">{{ errors.timeout }}</p>
          </div>
        </div>
        <div v-if="action.kind === 'start'" class="auto-field">
          <FieldLabel
            :label="i18n.t('automation.unmet_start')"
            :tip="i18n.t('automation.unmet_start_tip')"
          />
          <div class="auto-field-control">
            <cmz-select
              v-model="action.when_unmet"
              :options="unmetOptions"
              class="auto-select-mid"
            />
          </div>
        </div>
      </template>

      <!-- 停止 -->
      <template v-else-if="action.kind === 'stop'">
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_force") }}</span>
          <div class="auto-field-control auto-inline">
            <cmz-switch
              :model-value="action.force_after_seconds !== null"
              @update:model-value="
                (v: boolean) =>
                  action.kind === 'stop' && (action.force_after_seconds = v ? 120 : null)
              "
            />
          </div>
        </div>
        <div v-if="action.force_after_seconds !== null" class="auto-field">
          <FieldLabel
            :label="i18n.t('automation.field_force_wait')"
            :tip="i18n.t('automation.field_force_wait_tip')"
          />
          <div class="auto-field-control auto-inline">
            <NumberField
              :model-value="action.force_after_seconds"
              :invalid="!!errors.timeout"
              @update:model-value="
                (v: number) => action.kind === 'stop' && (action.force_after_seconds = v)
              "
            />
            <span>{{ i18n.t("automation.unit_seconds") }}</span>
            <p v-if="errors.timeout" class="auto-error">{{ errors.timeout }}</p>
          </div>
        </div>
        <div class="auto-field">
          <FieldLabel
            :label="i18n.t('automation.unmet_stop')"
            :tip="i18n.t('automation.unmet_stop_tip')"
          />
          <div class="auto-field-control">
            <cmz-select
              v-model="action.when_unmet"
              :options="unmetOptions"
              class="auto-select-mid"
            />
          </div>
        </div>
      </template>

      <!-- 备份 -->
      <template v-else-if="action.kind === 'backup'">
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_backup_contents") }}</span>
          <div class="auto-field-control auto-inline auto-wrap">
            <button
              v-for="item in BACKUP_CONTENTS"
              :key="item"
              type="button"
              class="auto-toggle-chip"
              :class="{ 'is-active': action.contents.includes(item) }"
              :aria-pressed="action.contents.includes(item)"
              @click="toggleContent(item)"
            >
              {{ i18n.t(`automation.backup_${item}`) }}
            </button>
            <p v-if="errors.contents" class="auto-error">{{ errors.contents }}</p>
          </div>
        </div>
        <div class="auto-field">
          <FieldLabel
            :label="i18n.t('automation.field_backup_running')"
            :tip="i18n.t('automation.field_backup_running_tip')"
          />
          <div class="auto-field-control">
            <cmz-select
              v-model="action.when_running"
              :options="backupRunningOptions"
              class="auto-select-wide"
            />
            <p class="auto-hint">{{ i18n.t("automation.backup_hint") }}</p>
          </div>
        </div>
      </template>

      <!-- 桌面通知 -->
      <template v-else-if="action.kind === 'notify'">
        <div class="auto-field">
          <span class="auto-field-label">
            {{ i18n.t("automation.field_notify_title") }}<span class="auto-required">*</span>
          </span>
          <div class="auto-field-control">
            <cmz-input v-model="action.title" :invalid="!!errors.title" />
            <p v-if="errors.title" class="auto-error">{{ errors.title }}</p>
          </div>
        </div>
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_notify_message") }}</span>
          <div class="auto-field-control">
            <cmz-input v-model="action.message" multiline :rows="2" :invalid="!!errors.message" />
            <p v-if="errors.message" class="auto-error">{{ errors.message }}</p>
          </div>
        </div>
      </template>

      <!-- 监听 -->
      <template v-else-if="action.kind === 'listen'">
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_timeout") }}</span>
          <div class="auto-field-control">
            <div class="auto-inline">
              <NumberField
                :model-value="action.timeout_seconds"
                :invalid="!!errors.timeout"
                @update:model-value="
                  (v: number) => action.kind === 'listen' && (action.timeout_seconds = v)
                "
              />
              <span>{{ i18n.t("automation.unit_seconds") }}</span>
            </div>
            <p v-if="errors.timeout" class="auto-error">{{ errors.timeout }}</p>
            <p class="auto-hint">
              {{ i18n.t("automation.listen_timeout_hint", { n: action.timeout_seconds }) }}
            </p>
            <p v-if="listensEarly" class="auto-hint">
              {{ i18n.t("automation.listen_early_hint") }}
            </p>
          </div>
        </div>
        <EventMatcherFields
          :matcher="action.matcher"
          :variables="listenVariables"
          :errors="{ prefix_pattern: errors.prefix_pattern, body_pattern: errors.body_pattern }"
        />
      </template>

      <!-- 判断 -->
      <div v-else-if="action.kind === 'if'" class="auto-field">
        <span class="auto-field-label">{{ i18n.t("automation.field_condition") }}</span>
        <div class="auto-field-control">
          <div class="auto-inline">
            <div class="auto-cond-summary auto-mono" :class="{ 'is-invalid': !!errors.condition }">
              {{ describeConditions(action.condition) }}
            </div>
            <cmz-button
              variant="outline"
              size="sm"
              icon-only
              :aria-label="i18n.t('automation.condition_edit')"
              @click="editingCondition = true"
            >
              <Pencil :size="14" />
            </cmz-button>
          </div>
          <p v-if="errors.condition" class="auto-error">{{ errors.condition }}</p>
          <p class="auto-hint">{{ i18n.t("automation.if_hint") }}</p>
        </div>
      </div>

      <!-- 循环 -->
      <template v-else-if="action.kind === 'loop'">
        <div class="auto-field">
          <span class="auto-field-label">
            {{ i18n.t("automation.field_loop_times") }}<span class="auto-required">*</span>
          </span>
          <div class="auto-field-control">
            <cmz-input v-model="action.times" class="auto-mono" :invalid="!!errors.times" />
            <p v-if="errors.times" class="auto-error">{{ errors.times }}</p>
            <p class="auto-hint">{{ i18n.t("automation.loop_times_hint") }}</p>
            <p v-if="loopWithoutWait" class="auto-hint">
              {{ i18n.t("automation.loop_no_wait_hint") }}
            </p>
          </div>
        </div>
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_loop_variable") }}</span>
          <div class="auto-field-control">
            <cmz-input v-model="action.variable" class="auto-mono" :invalid="!!errors.variable" />
            <p v-if="errors.variable" class="auto-error">{{ errors.variable }}</p>
            <p class="auto-hint">
              {{ i18n.t("automation.loop_variable_hint", { name: varToken(action.variable) }) }}
            </p>
          </div>
        </div>
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_loop_exit") }}</span>
          <div class="auto-field-control">
            <label class="auto-switch-row">
              <cmz-switch :model-value="action.exit !== null" @update:model-value="toggleExit" />
              <span>{{ i18n.t("automation.loop_exit_desc") }}</span>
            </label>
            <template v-if="action.exit">
              <cmz-select
                v-model="action.exit.check"
                :options="exitCheckOptions"
                class="auto-select-wide"
              />
              <div class="auto-inline">
                <div
                  class="auto-cond-summary auto-mono"
                  :class="{ 'is-invalid': !!errors.condition }"
                >
                  {{ describeConditions(action.exit.condition) }}
                </div>
                <cmz-button
                  variant="outline"
                  size="sm"
                  icon-only
                  :aria-label="i18n.t('automation.condition_edit')"
                  @click="editingCondition = true"
                >
                  <Pencil :size="14" />
                </cmz-button>
              </div>
              <p v-if="errors.condition" class="auto-error">{{ errors.condition }}</p>
              <p class="auto-hint">{{ i18n.t("automation.loop_exit_hint") }}</p>
            </template>
          </div>
        </div>
      </template>

      <!-- 设置变量 -->
      <template v-else-if="action.kind === 'set_variable'">
        <div class="auto-field">
          <span class="auto-field-label">
            {{ i18n.t("automation.field_variable_name") }}<span class="auto-required">*</span>
          </span>
          <div class="auto-field-control">
            <cmz-input v-model="action.name" class="auto-mono" :invalid="!!errors.name" />
            <p v-if="errors.name" class="auto-error">{{ errors.name }}</p>
          </div>
        </div>
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_variable_value") }}</span>
          <div class="auto-field-control">
            <cmz-input v-model="action.value" class="auto-mono" :invalid="!!errors.value" />
            <p v-if="errors.value" class="auto-error">{{ errors.value }}</p>
            <p class="auto-hint">{{ i18n.t("automation.set_variable_hint") }}</p>
          </div>
        </div>
      </template>

      <!-- 跳出循环、下一轮 -->
      <p v-else-if="action.kind === 'break'" class="auto-step-editor-desc">
        {{ i18n.t("automation.break_desc") }}
      </p>
      <p v-else-if="action.kind === 'continue'" class="auto-step-editor-desc">
        {{ i18n.t("automation.continue_desc") }}
      </p>

      <!-- 记录 -->
      <p v-else-if="action.kind === 'record_start'" class="auto-step-editor-desc">
        {{ i18n.t("automation.record_start_desc") }}
      </p>
      <p v-else-if="action.kind === 'record_stop'" class="auto-step-editor-desc">
        {{ i18n.t("automation.record_stop_desc") }}
      </p>

      <!-- 结束任务 -->
      <div v-else-if="action.kind === 'end'" class="auto-field">
        <span class="auto-field-label">{{ i18n.t("automation.field_end_result") }}</span>
        <div class="auto-field-control">
          <cmz-tab-bar
            :model-value="action.success ? 'success' : 'failure'"
            :tabs="endTabs"
            class="auto-fit"
            :level="2"
            @update:model-value="action.success = $event === 'success'"
          />
        </div>
      </div>
    </div>

    <ConditionEditorDialog
      v-if="editedGroup"
      :visible="editingCondition"
      :group="editedGroup"
      :variables="conditionVariables"
      @close="editingCondition = false"
      @apply="applyCondition"
    />
  </section>
</template>
