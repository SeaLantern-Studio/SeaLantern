<script setup lang="ts">
/** 选中步骤的参数编辑（编辑页右栏）。 */
import { computed, nextTick, ref } from "vue";
import { ArrowDown, ArrowUp, Trash2 } from "lucide-vue-next";
import { i18n } from "@language";
import type { BackupContent } from "@api/automation";
import EventMatcherFields from "./EventMatcherFields.vue";
import { ACTION_ICONS, actionKindLabel } from "./automationText";
import { listensEarly, type ActionLocation } from "./actionTree";

/** 变量在命令里的写法，例如 {player}。 */
const varToken = (name: string) => `{${name}}`;

const props = defineProps<{
  location: ActionLocation;
  /** 这一步可以使用的变量。 */
  variables: string[];
  listenMaxSeconds: number;
  errors: Partial<Record<"command" | "pattern" | "timeout" | "title", string>>;
}>();

const emit = defineEmits<{ remove: []; move: [delta: -1 | 1] }>();

const action = computed(() => props.location.action);

const pathText = computed(() =>
  props.location.path
    .map((part) =>
      part === "match"
        ? i18n.t("automation.branch_match")
        : part === "timeout"
          ? i18n.t("automation.branch_timeout")
          : i18n.t("automation.step_n", { n: part }),
    )
    .join(" / "),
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
async function insertVariable(name: string) {
  if (action.value.kind !== "command") return;
  const textarea = commandBox.value?.querySelector("textarea");
  const token = `{${name}}`;
  const text = action.value.text;
  const start = textarea?.selectionStart ?? text.length;
  const end = textarea?.selectionEnd ?? text.length;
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

function numberInput(value: string, min: number, max: number): number {
  const parsed = Math.round(Number(value));
  if (!Number.isFinite(parsed)) return min;
  return Math.min(Math.max(parsed, min), max);
}
</script>

<template>
  <section class="auto-step-editor">
    <header class="auto-step-editor-header">
      <component :is="ACTION_ICONS[action.kind]" :size="18" class="auto-step-editor-icon" />
      <div class="auto-step-editor-title">
        <span class="auto-step-editor-kind">{{ actionKindLabel(action.kind) }}</span>
        <span class="auto-step-editor-path">{{ pathText }}</span>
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
        <cmz-tooltip :content="i18n.t('automation.remove_step')">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            class="auto-danger-btn"
            :aria-label="i18n.t('automation.remove_step')"
            @click="emit('remove')"
          >
            <Trash2 :size="15" />
          </cmz-button>
        </cmz-tooltip>
      </div>
    </header>

    <div class="auto-form auto-form-compact">
      <!-- 发送命令 -->
      <template v-if="action.kind === 'command'">
        <div class="auto-field">
          <span class="auto-field-label">
            {{ i18n.t("automation.field_command") }}<span class="auto-required">*</span>
          </span>
          <div ref="commandBox" class="auto-field-control">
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
          <span class="auto-field-label">{{ i18n.t("automation.unmet_command") }}</span>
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
          <cmz-input
            :model-value="String(action.seconds)"
            type="number"
            :min="1"
            class="auto-input-number"
            @update:model-value="
              (v: string) => action.kind === 'wait' && (action.seconds = numberInput(v, 1, 86400))
            "
          />
          <span>{{ i18n.t("automation.unit_seconds") }}</span>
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
            <cmz-input
              :model-value="String(action.timeout_seconds)"
              type="number"
              class="auto-input-number"
              @update:model-value="
                (v: string) =>
                  (action.kind === 'start' || action.kind === 'restart') &&
                  (action.timeout_seconds = numberInput(v, 10, 3600))
              "
            />
            <span>{{ i18n.t("automation.unit_seconds") }}</span>
          </div>
        </div>
        <div v-if="action.kind === 'start'" class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.unmet_start") }}</span>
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
            <template v-if="action.force_after_seconds !== null">
              <span>{{ i18n.t("automation.force_prefix") }}</span>
              <cmz-input
                :model-value="String(action.force_after_seconds)"
                type="number"
                class="auto-input-number"
                @update:model-value="
                  (v: string) =>
                    action.kind === 'stop' &&
                    (action.force_after_seconds = numberInput(v, 10, 3600))
                "
              />
              <span>{{ i18n.t("automation.force_suffix") }}</span>
            </template>
          </div>
        </div>
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.unmet_stop") }}</span>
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
          </div>
        </div>
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_backup_running") }}</span>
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
            <cmz-input v-model="action.message" multiline :rows="2" />
          </div>
        </div>
      </template>

      <!-- 监听 -->
      <template v-else-if="action.kind === 'listen'">
        <div class="auto-field">
          <span class="auto-field-label">{{ i18n.t("automation.field_timeout") }}</span>
          <div class="auto-field-control">
            <div class="auto-inline">
              <span>{{ i18n.t("automation.listen_within") }}</span>
              <cmz-input
                :model-value="String(action.timeout_seconds)"
                type="number"
                class="auto-input-number"
                :invalid="!!errors.timeout"
                @update:model-value="
                  (v: string) =>
                    action.kind === 'listen' && (action.timeout_seconds = numberInput(v, 1, 86400))
                "
              />
              <span>{{ i18n.t("automation.listen_within_suffix") }}</span>
            </div>
            <p v-if="errors.timeout" class="auto-error">{{ errors.timeout }}</p>
            <p v-if="listensEarly(location.list, location.index)" class="auto-hint">
              {{ i18n.t("automation.listen_early_hint") }}
            </p>
          </div>
        </div>
        <EventMatcherFields :matcher="action.matcher" :errors="{ pattern: errors.pattern }" />
      </template>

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
  </section>
</template>
