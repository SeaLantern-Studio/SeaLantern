<script setup lang="ts">
/**
 * 信任确认对话框。
 *
 * 信任的语义是「确认配置正确后完成托管」：对话框先展示后端预检结果
 * （`inspect_trust`），允许用户在草案里修正明显错误的字段，再把确认后的
 * 配置交给 `trust_instance` 写回并登记信任。
 *
 * 信息架构沿用自动任务系列弹窗的做法：header / body / footer 三段、body 内滚动、
 * footer 只放取消与主操作、主按钮在阻断问题存在时禁用。外壳使用 `SLDialog`，
 * 由它负责焦点移入/归还、Esc 关闭与进出过渡。
 */
import { computed, ref, watch } from "vue";
import {
  AlertTriangle,
  Ban,
  CheckCircle2,
  ClipboardCheck,
  FileCode2,
  Server,
  Settings2,
  ShieldCheck,
} from "lucide-vue-next";
import { i18n } from "@language";
import SLDialog from "@components/common/SLDialog.vue";
import {
  isBlockingTrustIssue,
  type TrustDraft,
  type TrustInspection,
  type TrustIssue,
} from "@api/server";

const props = defineProps<{
  /** 是否显示。 */
  visible: boolean;
  /** 预检结果；为 null 时显示加载态。 */
  inspection: TrustInspection | null;
  /** 提交中：禁用编辑与按钮。 */
  submitting?: boolean;
  /** 提交失败的原因，直接显示在弹窗内，不关闭。 */
  error?: string;
}>();

const emit = defineEmits<{
  close: [];
  /** 携带用户确认后的配置草案；未改动时也照常提交。 */
  trust: [draft: TrustDraft];
  /** 加载预检失败后重试。 */
  retry: [];
}>();

/** 本地编辑副本：点「信任」才写回。 */
const draft = ref<TrustDraft | null>(null);
/** JVM 参数按每行一个编辑，提交时再拆开。 */
const jvmArgsText = ref("");

watch(
  () => props.inspection,
  (inspection) => {
    if (!inspection) {
      draft.value = null;
      jvmArgsText.value = "";
      return;
    }
    // `inspection` 来自响应式对象，直接 structuredClone 会因 Proxy 抛错；
    // 字段都是原始值，展开一份浅拷贝即可。
    draft.value = { ...inspection.draft, jvm_arguments: [...inspection.draft.jvm_arguments] };
    jvmArgsText.value = inspection.draft.jvm_arguments.join("\n");
  },
  { immediate: true },
);

const issues = computed<TrustIssue[]>(() => props.inspection?.issues ?? []);
const blockingIssues = computed(() =>
  issues.value.filter((issue) => isBlockingTrustIssue(issue.code)),
);
const warningIssues = computed(() =>
  issues.value.filter((issue) => !isBlockingTrustIssue(issue.code)),
);
const hasBlocking = computed(() => blockingIssues.value.length > 0);
const canSubmit = computed(() => !props.submitting && draft.value !== null);
const inspectionState = computed(() => {
  if (hasBlocking.value) return "blocking";
  if (warningIssues.value.length > 0) return "warning";
  return "ready";
});
const inspectionStateLabel = computed(() => {
  if (inspectionState.value === "blocking") return i18n.t("trust_dialog.summary_status_blocking");
  if (inspectionState.value === "warning") return i18n.t("trust_dialog.summary_status_warning");
  return i18n.t("trust_dialog.summary_status_ready");
});
const inspectionStepDescription = computed(() => {
  if (hasBlocking.value) {
    return i18n.t("trust_dialog.section_blocking", { count: String(blockingIssues.value.length) });
  }
  if (warningIssues.value.length > 0) {
    return i18n.t("trust_dialog.section_issues", { count: String(warningIssues.value.length) });
  }
  return i18n.t("trust_dialog.section_ok");
});

const startupModes = computed(() => [
  { label: "JAR", value: "jar" },
  { label: "BAT", value: "bat" },
  { label: "SH", value: "sh" },
  { label: "PS1", value: "ps1" },
  { label: "Starter", value: "starter" },
  { label: i18n.t("trust_dialog.mode_custom"), value: "custom" },
]);

const artifact = computed(() => props.inspection?.artifact ?? null);

function startupModeLabel(mode: string): string {
  switch (mode) {
    case "jar":
      return "JAR";
    case "bat":
      return "BAT";
    case "sh":
      return "SH";
    case "ps1":
      return "PS1";
    case "starter":
      return "Starter";
    default:
      return i18n.t("trust_dialog.mode_custom");
  }
}

/** 检查项涉及的字段集合，用于高亮对应输入框。 */
const flaggedFields = computed(() => {
  const fields = new Set<string>();
  for (const issue of issues.value) {
    if (issue.field) fields.add(issue.field);
  }
  return fields;
});

/** 某一项字段是否有警告（用于输入框红框）。 */
function isFlagged(field: string): boolean {
  return flaggedFields.value.has(field);
}

/** 检查项标题与说明。走 i18n，detail 为空时说明里不带占位符。 */
function issueTitle(issue: TrustIssue): string {
  return i18n.t(`trust_issue.${issue.code}.title`);
}

function issueMessage(issue: TrustIssue): string {
  const key = `trust_issue.${issue.code}.message`;
  switch (issue.detail?.kind) {
    case "path":
      return i18n.t(key, { path: issue.detail.path });
    case "memory_range":
      return i18n.t(key, {
        min: String(issue.detail.min_memory_mib),
        max: String(issue.detail.max_memory_mib),
      });
    case "java_version":
      return i18n.t(key, {
        required: String(issue.detail.required),
        actual: String(issue.detail.actual),
      });
    case "core_type":
      return i18n.t(key, {
        configured: issue.detail.configured,
        detected: issue.detail.detected,
      });
    case "invalid_configuration":
      return i18n.t(key, { message: issue.detail.message });
    default:
      return i18n.t(key);
  }
}

/** 采用某个启动候选：写回启动方式与目标（相对实例目录）。 */
function setStartupMode(mode: string, target: string | null = null) {
  if (!draft.value) return;
  draft.value.startup_mode = mode;
  draft.value.startup_target = mode === "custom" ? null : target;
  if (mode !== "custom") {
    draft.value.custom_command = null;
    draft.value.custom_executable = null;
    draft.value.custom_arguments = [];
  }
}

function applyCandidate(candidatePath: string, mode: string) {
  if (!props.inspection) return;
  const base = props.inspection.directory.replace(/\\/g, "/");
  const normalized = candidatePath.replace(/\\/g, "/");
  const target = normalized.startsWith(base)
    ? normalized.slice(base.length).replace(/^\/+/, "")
    : candidatePath;
  setStartupMode(mode, target);
}

function submit() {
  if (!canSubmit.value || !draft.value || hasBlocking.value) return;
  const payload: TrustDraft = { ...draft.value };
  payload.jvm_arguments = jvmArgsText.value
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  emit("trust", payload);
}

/** 受控关闭：提交期间忽略关闭请求，避免写入进行中弹窗消失。 */
function handleOpenChange(open: boolean) {
  if (!open && !props.submitting) emit("close");
}
</script>

<template>
  <SLDialog
    class="trust-dialog-host"
    :open="visible"
    :title="i18n.t('trust_dialog.title')"
    width="820px"
    height="760px"
    :close-on-mask="false"
    @update:open="handleOpenChange"
  >
    <div class="trust-dialog">
      <!-- 加载态 / 加载失败 -->
      <div v-if="!inspection" class="trust-dialog-loading">
        <template v-if="error">
          <AlertTriangle :size="20" />
          <p class="trust-dialog-error-text" role="alert">{{ error }}</p>
          <cmz-button variant="outline" size="sm" :disabled="submitting" @click="emit('retry')">
            {{ i18n.t("trust_dialog.action_retry") }}
          </cmz-button>
        </template>
        <template v-else>
          <cmz-spinner />
          <p>{{ i18n.t("trust_dialog.loading") }}</p>
          <p class="trust-dialog-hint">{{ i18n.t("trust_dialog.loading_hint") }}</p>
        </template>
      </div>

      <template v-else>
        <section class="trust-summary">
          <div class="trust-summary-icon" aria-hidden="true">
            <Server :size="20" />
          </div>
          <div class="trust-summary-main">
            <div class="trust-summary-heading">
              <div class="trust-summary-title-group">
                <span class="trust-summary-eyebrow">{{
                  i18n.t("trust_dialog.summary_label")
                }}</span>
                <h3>{{ draft?.name || inspection.id }}</h3>
              </div>
              <span
                class="trust-summary-status"
                :class="`trust-summary-status--${inspectionState}`"
              >
                {{ inspectionStateLabel }}
              </span>
            </div>
            <code class="trust-summary-path">{{ inspection.directory }}</code>
            <div class="trust-summary-tags">
              <span v-if="draft?.core_type">{{ draft.core_type }}</span>
              <span v-if="draft?.startup_mode">{{ startupModeLabel(draft.startup_mode) }}</span>
            </div>
          </div>
        </section>

        <ol class="trust-stepper" :aria-label="i18n.t('trust_dialog.title')">
          <li class="trust-step trust-step--active" :class="`trust-step--${inspectionState}`">
            <span class="trust-step-indicator">
              <CheckCircle2 v-if="inspectionState === 'ready'" :size="15" />
              <Ban v-else-if="inspectionState === 'blocking'" :size="15" />
              <AlertTriangle v-else :size="15" />
            </span>
            <span class="trust-step-copy">
              <strong>{{ i18n.t("trust_dialog.step_inspection") }}</strong>
              <small>{{ inspectionStepDescription }}</small>
            </span>
          </li>
          <li class="trust-step trust-step--active">
            <span class="trust-step-indicator"><Settings2 :size="15" /></span>
            <span class="trust-step-copy">
              <strong>{{ i18n.t("trust_dialog.step_config") }}</strong>
              <small>{{ i18n.t("trust_dialog.section_config") }}</small>
            </span>
          </li>
          <li class="trust-step trust-step--active">
            <span class="trust-step-indicator"><ShieldCheck :size="15" /></span>
            <span class="trust-step-copy">
              <strong>{{ i18n.t("trust_dialog.step_trust") }}</strong>
              <small>{{ i18n.t("trust_dialog.action_trust") }}</small>
            </span>
          </li>
        </ol>

        <!-- 阻断问题 -->
        <section v-if="hasBlocking" class="trust-dialog-section trust-dialog-section--inspection">
          <div class="trust-dialog-section-heading">
            <ClipboardCheck :size="17" aria-hidden="true" />
            <h4 class="trust-dialog-section-title">{{ i18n.t("trust_dialog.step_inspection") }}</h4>
          </div>
          <h4 class="trust-dialog-section-title">
            {{ i18n.t("trust_dialog.section_blocking", { count: String(blockingIssues.length) }) }}
          </h4>
          <ul class="trust-dialog-issues trust-dialog-issues--blocking">
            <li v-for="issue in blockingIssues" :key="issue.code" class="trust-dialog-issue">
              <div class="trust-dialog-issue-head">
                <Ban :size="14" />
                <span class="trust-dialog-issue-title">{{ issueTitle(issue) }}</span>
                <span class="trust-dialog-issue-badge trust-dialog-issue-badge--blocking">
                  {{ i18n.t("trust_dialog.severity_blocking") }}
                </span>
              </div>
              <p class="trust-dialog-issue-message">{{ issueMessage(issue) }}</p>
            </li>
          </ul>
        </section>

        <!-- 警告 -->
        <section
          v-if="warningIssues.length > 0"
          class="trust-dialog-section trust-dialog-section--inspection"
        >
          <div class="trust-dialog-section-heading">
            <ClipboardCheck :size="17" aria-hidden="true" />
            <h4 class="trust-dialog-section-title">{{ i18n.t("trust_dialog.step_inspection") }}</h4>
          </div>
          <h4 class="trust-dialog-section-title">
            {{ i18n.t("trust_dialog.section_issues", { count: String(warningIssues.length) }) }}
          </h4>
          <ul class="trust-dialog-issues">
            <li v-for="issue in warningIssues" :key="issue.code" class="trust-dialog-issue">
              <div class="trust-dialog-issue-head">
                <AlertTriangle :size="14" />
                <span class="trust-dialog-issue-title">{{ issueTitle(issue) }}</span>
                <span class="trust-dialog-issue-badge">
                  {{ i18n.t("trust_dialog.severity_warning") }}
                </span>
              </div>
              <p class="trust-dialog-issue-message">{{ issueMessage(issue) }}</p>
            </li>
          </ul>
        </section>

        <!-- 全通过 -->
        <section
          v-if="issues.length === 0"
          class="trust-dialog-section trust-dialog-section--inspection"
        >
          <div class="trust-dialog-section-heading">
            <ClipboardCheck :size="17" aria-hidden="true" />
            <h4 class="trust-dialog-section-title">{{ i18n.t("trust_dialog.step_inspection") }}</h4>
          </div>
          <div class="trust-dialog-ok">
            <CheckCircle2 :size="16" />
            <div>
              <p class="trust-dialog-ok-title">{{ i18n.t("trust_dialog.section_ok") }}</p>
              <p class="trust-dialog-hint">{{ i18n.t("trust_dialog.ok_hint") }}</p>
            </div>
          </div>
        </section>

        <!-- 配置 -->
        <section class="trust-dialog-section trust-dialog-section--config">
          <div class="trust-dialog-section-heading">
            <Settings2 :size="17" aria-hidden="true" />
            <h4 class="trust-dialog-section-title">{{ i18n.t("trust_dialog.step_config") }}</h4>
          </div>
          <div v-if="draft" class="trust-dialog-form">
            <section class="trust-config-group">
              <h5>{{ i18n.t("trust_dialog.section_basic") }}</h5>
              <div class="trust-config-panel">
                <div class="trust-dialog-field">
                  <span class="trust-dialog-label">{{ i18n.t("trust_dialog.field_name") }}</span>
                  <cmz-input v-model="draft.name" :disabled="submitting" />
                </div>

                <div class="trust-dialog-field-row trust-dialog-field-row--two">
                  <div class="trust-dialog-field">
                    <span class="trust-dialog-label">{{
                      i18n.t("trust_dialog.field_core_type")
                    }}</span>
                    <div class="trust-dialog-field-control">
                      <cmz-input
                        v-model="draft.core_type"
                        :invalid="isFlagged('core_type')"
                        :disabled="submitting"
                      />
                      <span v-if="artifact?.detected_core_type" class="trust-dialog-detected">
                        {{
                          i18n.t("trust_dialog.detected_value", {
                            value: artifact.detected_core_type,
                          })
                        }}
                      </span>
                    </div>
                  </div>

                  <div class="trust-dialog-field">
                    <span class="trust-dialog-label">{{
                      i18n.t("trust_dialog.field_game_version")
                    }}</span>
                    <div class="trust-dialog-field-control">
                      <cmz-input v-model="draft.game_version" :disabled="submitting" />
                      <span v-if="artifact?.detected_mc_version" class="trust-dialog-detected">
                        {{
                          i18n.t("trust_dialog.detected_value", {
                            value: artifact.detected_mc_version,
                          })
                        }}
                      </span>
                    </div>
                  </div>
                </div>
              </div>
            </section>

            <section class="trust-config-group">
              <h5>{{ i18n.t("trust_dialog.section_runtime") }}</h5>
              <div class="trust-config-panel">
                <div class="trust-dialog-field-row">
                  <div class="trust-dialog-field">
                    <span class="trust-dialog-label">{{ i18n.t("trust_dialog.field_port") }}</span>
                    <cmz-input
                      :model-value="draft.port"
                      type="number"
                      :invalid="isFlagged('port')"
                      :disabled="submitting"
                      @update:model-value="
                        (v: string) => {
                          if (draft) draft.port = Number(v) || 0;
                        }
                      "
                    />
                  </div>
                  <div class="trust-dialog-field">
                    <span class="trust-dialog-label">
                      {{ i18n.t("trust_dialog.field_max_memory") }}
                    </span>
                    <cmz-input
                      :model-value="draft.max_memory_mib"
                      type="number"
                      :invalid="isFlagged('max_memory_mib')"
                      :disabled="submitting"
                      @update:model-value="
                        (v: string) => {
                          if (draft) draft.max_memory_mib = Number(v) || 0;
                        }
                      "
                    />
                  </div>
                  <div class="trust-dialog-field">
                    <span class="trust-dialog-label">
                      {{ i18n.t("trust_dialog.field_min_memory") }}
                    </span>
                    <cmz-input
                      :model-value="draft.min_memory_mib"
                      type="number"
                      :invalid="isFlagged('min_memory_mib')"
                      :disabled="submitting"
                      @update:model-value="
                        (v: string) => {
                          if (draft) draft.min_memory_mib = Number(v) || 0;
                        }
                      "
                    />
                  </div>
                </div>

                <div class="trust-dialog-field">
                  <span class="trust-dialog-label">{{ i18n.t("trust_dialog.field_java") }}</span>
                  <cmz-input
                    :model-value="draft.java_executable ?? ''"
                    :invalid="isFlagged('java_executable')"
                    :disabled="submitting"
                    @update:model-value="
                      (v: string) => draft && (draft.java_executable = v || null)
                    "
                  />
                </div>

                <div class="trust-dialog-field">
                  <span class="trust-dialog-label">
                    {{ i18n.t("trust_dialog.field_jvm_args") }}
                    <span class="trust-dialog-label-hint">
                      {{ i18n.t("trust_dialog.field_jvm_args_hint") }}
                    </span>
                  </span>
                  <cmz-textarea v-model="jvmArgsText" rows="3" :disabled="submitting" />
                </div>
              </div>
            </section>

            <section class="trust-config-group">
              <h5>{{ i18n.t("trust_dialog.section_startup") }}</h5>
              <div class="trust-config-panel">
                <div class="trust-dialog-field-row trust-dialog-field-row--two">
                  <div class="trust-dialog-field">
                    <span class="trust-dialog-label">
                      {{ i18n.t("trust_dialog.field_startup_mode") }}
                    </span>
                    <cmz-select
                      :model-value="draft.startup_mode"
                      :options="startupModes"
                      :disabled="submitting"
                      @update:model-value="setStartupMode"
                    />
                  </div>
                  <div class="trust-dialog-field">
                    <span class="trust-dialog-label">
                      {{ i18n.t("trust_dialog.field_startup_target") }}
                    </span>
                    <cmz-input
                      :model-value="draft.startup_target ?? ''"
                      :invalid="isFlagged('startup_target')"
                      :disabled="submitting"
                      @update:model-value="
                        (v: string) => draft && (draft.startup_target = v || null)
                      "
                    />
                  </div>
                </div>

                <div v-if="draft.startup_mode === 'custom'" class="trust-dialog-field">
                  <span class="trust-dialog-label">
                    {{ i18n.t("trust_dialog.field_custom_command") }}
                  </span>
                  <cmz-input
                    :model-value="draft.custom_command ?? ''"
                    :invalid="isFlagged('custom_command')"
                    :disabled="submitting"
                    @update:model-value="(v: string) => draft && (draft.custom_command = v || null)"
                  />
                </div>
              </div>
            </section>
          </div>
        </section>

        <!-- 启动候选 -->
        <section
          v-if="artifact && artifact.launch_candidates.length > 0"
          class="trust-dialog-section trust-dialog-section--candidates"
        >
          <div class="trust-dialog-section-heading">
            <Server :size="17" aria-hidden="true" />
            <h4 class="trust-dialog-section-title">
              {{ i18n.t("trust_dialog.section_candidates") }}
            </h4>
          </div>
          <ul class="trust-dialog-candidates">
            <li
              v-for="candidate in artifact.launch_candidates"
              :key="candidate.id"
              class="trust-dialog-candidate"
            >
              <span class="trust-dialog-candidate-icon" aria-hidden="true">
                <FileCode2 :size="15" />
              </span>
              <div class="trust-dialog-candidate-info">
                <span class="trust-dialog-candidate-label">{{ candidate.label }}</span>
                <span class="trust-dialog-hint">{{ candidate.detail }}</span>
              </div>
              <cmz-button
                variant="outline"
                size="sm"
                :disabled="submitting"
                @click="applyCandidate(candidate.path, candidate.mode)"
              >
                {{ i18n.t("trust_dialog.apply_candidate") }}
              </cmz-button>
            </li>
          </ul>
        </section>

        <p v-if="error" class="trust-dialog-error" role="alert">{{ error }}</p>
      </template>
    </div>

    <template #footer>
      <cmz-button variant="outline" :disabled="submitting" @click="emit('close')">
        {{ i18n.t("trust_dialog.action_cancel") }}
      </cmz-button>
      <cmz-button
        v-if="!hasBlocking"
        variant="solid"
        :color="warningIssues.length > 0 ? 'var(--sl-warning)' : undefined"
        :loading="submitting"
        :disabled="!canSubmit"
        @click="submit"
      >
        {{
          warningIssues.length > 0
            ? i18n.t("trust_dialog.action_trust_anyway")
            : i18n.t("trust_dialog.action_trust")
        }}
      </cmz-button>
      <cmz-button v-else variant="solid" disabled>
        {{ i18n.t("trust_dialog.action_trust") }}
      </cmz-button>
    </template>
  </SLDialog>
</template>

<style scoped>
.trust-dialog {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-md);
}

/* 信任弹窗沿用创建页的「步骤 + 配置面板」视觉，但仍保持单页编辑。 */
.trust-dialog-host :deep(.sl-dialog) {
  width: min(820px, calc(100vw - 32px)) !important;
  max-height: calc(100vh - 48px);
}

.trust-dialog-host :deep(.sl-dialog-body) {
  padding: var(--sl-space-lg);
  background: color-mix(in srgb, var(--sl-bg-secondary) 28%, var(--sl-surface));
}

.trust-summary {
  display: flex;
  align-items: flex-start;
  gap: var(--sl-space-md);
  padding: var(--sl-space-md);
  border: 1px solid var(--sl-border-light);
  border-radius: var(--sl-radius-md);
  background: var(--sl-surface);
  box-shadow: var(--sl-shadow-sm);
}

.trust-summary-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: 0 0 38px;
  width: 38px;
  height: 38px;
  border-radius: var(--sl-radius-md);
  background: var(--sl-primary-bg);
  color: var(--sl-primary);
}

.trust-summary-main {
  display: flex;
  flex: 1;
  flex-direction: column;
  gap: var(--sl-space-xs);
  min-width: 0;
}

.trust-summary-heading {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--sl-space-md);
}

.trust-summary-title-group {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.trust-summary-eyebrow {
  color: var(--sl-text-tertiary);
  font-size: var(--sl-font-size-xs);
}

.trust-summary-title-group h3 {
  margin: 1px 0 0;
  color: var(--sl-text-primary);
  font-size: var(--sl-font-size-lg);
  font-weight: 600;
  overflow-wrap: anywhere;
}

.trust-summary-status,
.trust-summary-tags span {
  display: inline-flex;
  align-items: center;
  width: fit-content;
  padding: 3px 8px;
  border-radius: var(--sl-radius-full);
  background: var(--sl-bg-tertiary);
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-xs);
  line-height: 1.4;
  white-space: nowrap;
}

.trust-summary-status--ready {
  background: var(--sl-success-bg);
  color: var(--sl-success);
}

.trust-summary-status--warning {
  background: var(--sl-warning-bg);
  color: var(--sl-warning);
}

.trust-summary-status--blocking {
  background: var(--sl-error-bg);
  color: var(--sl-error);
}

.trust-summary-path {
  display: block;
  max-width: 100%;
  color: var(--sl-text-tertiary);
  font-family: var(--sl-font-mono);
  font-size: var(--sl-font-size-xs);
  overflow-wrap: anywhere;
}

.trust-summary-tags {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sl-space-xs);
}

.trust-stepper {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: var(--sl-space-sm);
  margin: 0;
  padding: 0;
  list-style: none;
}

.trust-step {
  position: relative;
  display: flex;
  align-items: flex-start;
  gap: var(--sl-space-xs);
  min-width: 0;
  padding: var(--sl-space-sm);
  border: 1px solid var(--sl-border-light);
  border-radius: var(--sl-radius-md);
  background: var(--sl-surface);
}

.trust-step:not(:last-child)::after {
  position: absolute;
  top: 50%;
  right: calc(var(--sl-space-sm) * -1 - 1px);
  width: var(--sl-space-sm);
  height: 1px;
  background: var(--sl-border);
  content: "";
}

.trust-step--active {
  border-color: color-mix(in srgb, var(--sl-primary) 24%, var(--sl-border-light));
  background: var(--sl-primary-bg);
}

.trust-step--blocking {
  border-color: color-mix(in srgb, var(--sl-error) 30%, var(--sl-border-light));
  background: var(--sl-error-bg);
}

.trust-step--warning {
  border-color: color-mix(in srgb, var(--sl-warning) 30%, var(--sl-border-light));
  background: var(--sl-warning-bg);
}

.trust-step-indicator {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: 0 0 26px;
  width: 26px;
  height: 26px;
  border-radius: var(--sl-radius-full);
  background: var(--sl-primary);
  color: var(--sl-text-inverse);
}

.trust-step--blocking .trust-step-indicator {
  background: var(--sl-error);
}

.trust-step--warning .trust-step-indicator {
  background: var(--sl-warning);
}

.trust-step-copy {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 2px;
}

.trust-step-copy strong {
  color: var(--sl-text-primary);
  font-size: var(--sl-font-size-xs);
  font-weight: 600;
}

.trust-step-copy small {
  color: var(--sl-text-tertiary);
  font-size: 11px;
  line-height: 1.35;
  overflow-wrap: anywhere;
}

.trust-dialog-loading {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-xl) 0;
  color: var(--sl-text-secondary);
}

.trust-dialog-section {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-xs);
}

.trust-dialog-section--inspection,
.trust-dialog-section--config,
.trust-dialog-section--candidates {
  padding: var(--sl-space-md);
  border: 1px solid var(--sl-border-light);
  border-radius: var(--sl-radius-md);
  background: var(--sl-surface);
}

.trust-dialog-section-heading {
  display: flex;
  align-items: center;
  gap: var(--sl-space-xs);
  color: var(--sl-text-secondary);
}

.trust-dialog-section-heading svg {
  flex-shrink: 0;
  color: var(--sl-primary);
}

.trust-dialog-section--inspection .trust-dialog-section-heading {
  margin-bottom: var(--sl-space-xs);
}

.trust-dialog-section--inspection:has(.trust-dialog-issues--blocking)
  .trust-dialog-section-heading
  svg {
  color: var(--sl-error);
}

.trust-dialog-section--inspection:has(.trust-dialog-issue:not(.trust-dialog-issues--blocking))
  .trust-dialog-section-heading
  svg {
  color: var(--sl-warning);
}

.trust-dialog-section-title {
  margin: 0;
  font-size: var(--sl-font-size-sm);
  font-weight: 600;
  color: var(--sl-text-secondary);
}

.trust-dialog-path {
  display: block;
  padding: var(--sl-space-xs) var(--sl-space-sm);
  border-radius: var(--sl-radius-sm);
  background: var(--sl-bg-tertiary);
  font-size: var(--sl-font-size-xs);
  color: var(--sl-text-secondary);
  word-break: break-all;
}

.trust-dialog-issues {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-xs);
  margin: 0;
  padding: 0;
  list-style: none;
}

.trust-dialog-issue {
  padding: var(--sl-space-sm);
  border-left: 3px solid var(--sl-warning);
  border-radius: var(--sl-radius-sm);
  background: var(--sl-warning-bg, var(--sl-bg-tertiary));
}

.trust-dialog-issues--blocking .trust-dialog-issue {
  border-left-color: var(--sl-error);
  background: var(--sl-error-bg, var(--sl-bg-tertiary));
}

.trust-dialog-issue-head {
  display: flex;
  align-items: center;
  gap: var(--sl-space-xs);
  color: var(--sl-text-primary);
}

.trust-dialog-issue-title {
  font-size: var(--sl-font-size-sm);
  font-weight: 600;
}

.trust-dialog-issue-badge {
  margin-left: auto;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--sl-bg-tertiary);
  font-size: 11px;
  color: var(--sl-warning, var(--sl-text-secondary));
}

.trust-dialog-issue-badge--blocking {
  color: var(--sl-error);
}

.trust-dialog-issue-message {
  margin: var(--sl-space-xs) 0 0;
  font-size: var(--sl-font-size-xs);
  color: var(--sl-text-secondary);
  line-height: 1.6;
  word-break: break-all;
}

.trust-dialog-ok {
  display: flex;
  align-items: flex-start;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-sm);
  border-left: 3px solid var(--sl-success);
  border-radius: var(--sl-radius-sm);
  background: var(--sl-success-bg, var(--sl-bg-tertiary));
  color: var(--sl-success);
}

.trust-dialog-ok-title {
  margin: 0;
  font-size: var(--sl-font-size-sm);
  font-weight: 600;
  color: var(--sl-text-primary);
}

.trust-dialog-hint {
  margin: 0;
  font-size: var(--sl-font-size-xs);
  color: var(--sl-text-tertiary);
  line-height: 1.6;
}

.trust-dialog-form {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-sm);
}

.trust-dialog-section--config .trust-dialog-form {
  gap: var(--sl-space-md);
}

.trust-config-group {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-xs);
}

.trust-config-group h5 {
  margin: 0;
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-xs);
  font-weight: 600;
}

.trust-config-panel {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-sm);
  border: 1px solid var(--sl-border-light);
  border-radius: var(--sl-radius-md);
  background: color-mix(in srgb, var(--sl-bg-secondary) 44%, var(--sl-surface));
}

.trust-dialog-field {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.trust-dialog-field-row {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: var(--sl-space-sm);
}

.trust-dialog-field-row--two {
  grid-template-columns: repeat(2, minmax(0, 1fr));
}

.trust-dialog-label {
  display: flex;
  align-items: baseline;
  gap: var(--sl-space-xs);
  font-size: var(--sl-font-size-xs);
  color: var(--sl-text-secondary);
}

.trust-dialog-label-hint {
  color: var(--sl-text-tertiary);
}

.trust-dialog-field-control {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.trust-dialog-detected {
  font-size: 11px;
  color: var(--sl-text-tertiary);
}

.trust-dialog-candidates {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-xs);
  margin: 0;
  padding: 0;
  list-style: none;
}

.trust-dialog-candidate {
  display: flex;
  align-items: center;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-xs) var(--sl-space-sm);
  border: 1px solid var(--sl-border-light);
  border-radius: var(--sl-radius-md);
  background: var(--sl-surface);
  transition:
    border-color var(--sl-transition-fast),
    background-color var(--sl-transition-fast);
}

.trust-dialog-candidate:hover {
  border-color: color-mix(in srgb, var(--sl-primary) 30%, var(--sl-border));
  background: var(--sl-surface-hover);
}

.trust-dialog-candidate-info {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.trust-dialog-candidate-label {
  font-size: var(--sl-font-size-xs);
  color: var(--sl-text-primary);
  word-break: break-all;
}

.trust-dialog-candidate-info {
  flex: 1;
}

.trust-dialog-candidate-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: 0 0 24px;
  width: 24px;
  height: 24px;
  margin-right: var(--sl-space-xs);
  border-radius: var(--sl-radius-sm);
  background: var(--sl-primary-bg);
  color: var(--sl-primary);
  vertical-align: middle;
}

.trust-dialog-error {
  margin: 0;
  padding: var(--sl-space-sm);
  border-radius: var(--sl-radius-sm);
  background: var(--sl-error-bg, var(--sl-bg-tertiary));
  font-size: var(--sl-font-size-xs);
  color: var(--sl-error);
}

.trust-dialog-error-text {
  margin: 0;
  max-width: 420px;
  text-align: center;
  font-size: var(--sl-font-size-xs);
  color: var(--sl-error);
  line-height: 1.6;
  word-break: break-all;
}

@media (max-width: 640px) {
  .trust-stepper {
    grid-template-columns: 1fr;
  }

  .trust-step:not(:last-child)::after {
    top: auto;
    right: auto;
    bottom: calc(var(--sl-space-sm) * -1 - 1px);
    left: 21px;
    width: 1px;
    height: var(--sl-space-sm);
  }

  .trust-summary-heading {
    flex-direction: column;
    gap: var(--sl-space-xs);
  }

  .trust-dialog-field-row,
  .trust-dialog-field-row--two {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
