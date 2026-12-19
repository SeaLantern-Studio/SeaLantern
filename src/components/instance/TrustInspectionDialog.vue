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
import { AlertTriangle, Ban, CheckCircle2 } from "lucide-vue-next";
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

const startupModes = computed(() => [
  { label: "JAR", value: "jar" },
  { label: "BAT", value: "bat" },
  { label: "SH", value: "sh" },
  { label: "PS1", value: "ps1" },
  { label: "Starter", value: "starter" },
  { label: i18n.t("trust_dialog.mode_custom"), value: "custom" },
]);

const artifact = computed(() => props.inspection?.artifact ?? null);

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
function applyCandidate(candidatePath: string, mode: string) {
  if (!draft.value || !props.inspection) return;
  draft.value.startup_mode = mode;
  const base = props.inspection.directory.replace(/\\/g, "/");
  const normalized = candidatePath.replace(/\\/g, "/");
  draft.value.startup_target = normalized.startsWith(base)
    ? normalized.slice(base.length).replace(/^\/+/, "")
    : candidatePath;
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
    :open="visible"
    :title="i18n.t('trust_dialog.title')"
    width="760px"
    height="720px"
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
        <!-- 目录 -->
        <section class="trust-dialog-section">
          <h4 class="trust-dialog-section-title">{{ i18n.t("trust_dialog.section_directory") }}</h4>
          <code class="trust-dialog-path">{{ inspection.directory }}</code>
        </section>

        <!-- 阻断问题 -->
        <section v-if="hasBlocking" class="trust-dialog-section">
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
        <section v-if="warningIssues.length > 0" class="trust-dialog-section">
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
        <section v-if="issues.length === 0" class="trust-dialog-section">
          <div class="trust-dialog-ok">
            <CheckCircle2 :size="16" />
            <div>
              <p class="trust-dialog-ok-title">{{ i18n.t("trust_dialog.section_ok") }}</p>
              <p class="trust-dialog-hint">{{ i18n.t("trust_dialog.ok_hint") }}</p>
            </div>
          </div>
        </section>

        <!-- 配置 -->
        <section class="trust-dialog-section">
          <h4 class="trust-dialog-section-title">{{ i18n.t("trust_dialog.section_config") }}</h4>
          <div v-if="draft" class="trust-dialog-form">
            <div class="trust-dialog-field">
              <span class="trust-dialog-label">{{ i18n.t("trust_dialog.field_name") }}</span>
              <cmz-input v-model="draft.name" :disabled="submitting" />
            </div>

            <div class="trust-dialog-field-row trust-dialog-field-row--two">
              <div class="trust-dialog-field">
                <span class="trust-dialog-label">{{ i18n.t("trust_dialog.field_core_type") }}</span>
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
                <span class="trust-dialog-label">
                  {{ i18n.t("trust_dialog.field_game_version") }}
                </span>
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
                @update:model-value="(v: string) => draft && (draft.java_executable = v || null)"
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

            <div class="trust-dialog-field-row trust-dialog-field-row--two">
              <div class="trust-dialog-field">
                <span class="trust-dialog-label">
                  {{ i18n.t("trust_dialog.field_startup_mode") }}
                </span>
                <cmz-select
                  :model-value="draft.startup_mode"
                  :options="startupModes"
                  :disabled="submitting"
                  @update:model-value="(v: string) => draft && (draft.startup_mode = v)"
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
                  @update:model-value="(v: string) => draft && (draft.startup_target = v || null)"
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

        <!-- 启动候选 -->
        <section
          v-if="artifact && artifact.launch_candidates.length > 0"
          class="trust-dialog-section"
        >
          <h4 class="trust-dialog-section-title">
            {{ i18n.t("trust_dialog.section_candidates") }}
          </h4>
          <ul class="trust-dialog-candidates">
            <li
              v-for="candidate in artifact.launch_candidates"
              :key="candidate.id"
              class="trust-dialog-candidate"
            >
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
  background: var(--sl-bg-primary);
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
  border-radius: var(--sl-radius-sm);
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
</style>
