<script setup lang="ts">
/**
 * 旧版服务器配置迁移对话框。
 *
 * 展示加载、条目列表、迁移中、迁移报告与错误态；数据与请求由
 * `useLegacyMigration` 提供，组件只负责展示与发出动作。
 */
import { computed } from "vue";
import { AlertTriangle, CheckCircle2, MinusCircle, XCircle } from "lucide-vue-next";
import { i18n } from "@language";
import SLDialog from "@components/common/SLDialog.vue";
import {
  countLegacyMigrationEntries,
  LEGACY_SERVERS_FILE_NAME,
  type LegacyMigrationEntryState,
  type LegacyMigrationReport,
  type LegacyMigrationSkipReason,
  type LegacyMigrationStatus,
} from "@api/legacyMigration";

const props = defineProps<{
  /** 是否显示。 */
  visible: boolean;
  /** 迁移状态；为 null 时显示加载态或加载失败。 */
  status: LegacyMigrationStatus | null;
  /** 迁移结果；存在时展示报告视图。 */
  report?: LegacyMigrationReport | null;
  /** 迁移请求进行中。 */
  migrating?: boolean;
  /** 「不再提示」请求进行中。 */
  dismissing?: boolean;
  /** 加载或操作失败原因，直接显示在弹窗内。 */
  error?: string;
}>();

const emit = defineEmits<{
  close: [];
  /** 加载失败后重试。 */
  retry: [];
  /** 开始迁移。 */
  migrate: [];
  /** 记录不再提示。 */
  dismiss: [];
}>();

const result = computed(() => props.report ?? null);
const busy = computed(() => Boolean(props.migrating || props.dismissing));
const entries = computed(() => props.status?.entries ?? []);
const counts = computed(() => countLegacyMigrationEntries(entries.value));
const migratableCount = computed(() => counts.value.migratable);
const actionableCount = computed(
  () => migratableCount.value + counts.value.registration_incomplete,
);
const hasMigratable = computed(() => actionableCount.value > 0);

const stateLabelKeys: Record<LegacyMigrationEntryState, string> = {
  migratable: "legacy_migration.state_migratable",
  already_migrated: "legacy_migration.state_already_migrated",
  registration_incomplete: "legacy_migration.state_registration_incomplete",
  id_conflict: "legacy_migration.state_id_conflict",
  ignored: "legacy_migration.state_ignored",
  missing_directory: "legacy_migration.state_missing_directory",
  invalid: "legacy_migration.state_invalid",
};

const skipLabelKeys: Record<LegacyMigrationSkipReason, string> = {
  already_migrated: "legacy_migration.state_already_migrated",
  ignored: "legacy_migration.state_ignored",
  id_conflict: "legacy_migration.skip_id_conflict",
  missing_directory: "legacy_migration.state_missing_directory",
  invalid: "legacy_migration.state_invalid",
  create_failed: "legacy_migration.skip_create_failed",
};

function stateLabel(state: LegacyMigrationEntryState): string {
  return i18n.t(stateLabelKeys[state]);
}

function skipReasonLabel(reason: LegacyMigrationSkipReason): string {
  return i18n.t(skipLabelKeys[reason]);
}

/** 受控关闭：请求进行中不允许关闭弹窗。 */
function handleOpenChange(open: boolean): void {
  if (!open && !busy.value) emit("close");
}
</script>

<template>
  <SLDialog
    :open="visible"
    :title="i18n.t('legacy_migration.dialog_title')"
    width="720px"
    height="600px"
    :close-on-mask="false"
    @update:open="handleOpenChange"
  >
    <div class="legacy-dialog">
      <!-- 加载 / 加载失败 -->
      <div v-if="!status" class="legacy-dialog-loading">
        <template v-if="error">
          <AlertTriangle
            :size="22"
            class="legacy-dialog-loading-icon legacy-dialog-loading-icon--error"
            aria-hidden="true"
          />
          <p class="legacy-dialog-error-text" role="alert">{{ error }}</p>
          <cmz-button variant="outline" size="sm" @click="emit('retry')">
            {{ i18n.t("legacy_migration.action_retry") }}
          </cmz-button>
        </template>
        <template v-else>
          <cmz-spinner />
          <p>{{ i18n.t("legacy_migration.loading") }}</p>
        </template>
      </div>

      <!-- 迁移结果 -->
      <template v-else-if="result">
        <div class="legacy-result-hero">
          <CheckCircle2 :size="28" class="legacy-result-hero-icon" aria-hidden="true" />
          <div class="legacy-result-hero-text">
            <h4 class="legacy-result-title">
              {{
                i18n.t("legacy_migration.result_title", {
                  count: String(result.migrated.length),
                })
              }}
            </h4>
            <p v-if="result.skipped.length > 0" class="legacy-result-skip-count">
              {{
                i18n.t("legacy_migration.result_skipped", {
                  count: String(result.skipped.length),
                })
              }}
            </p>
          </div>
        </div>

        <section v-if="result.migrated.length > 0" class="legacy-result-section">
          <h5 class="legacy-dialog-section-title">
            {{
              i18n.t("legacy_migration.result_migrated_section", {
                count: String(result.migrated.length),
              })
            }}
          </h5>
          <ul class="legacy-entry-list">
            <li
              v-for="item in result.migrated"
              :key="item.instance_id"
              class="legacy-entry legacy-entry--result"
            >
              <span class="legacy-entry-icon legacy-entry-icon--migratable" aria-hidden="true">
                <CheckCircle2 :size="16" />
              </span>
              <div class="legacy-entry-info">
                <span class="legacy-entry-name">{{ item.name }}</span>
                <code class="legacy-entry-path">{{ item.directory }}</code>
                <code class="legacy-entry-id">{{
                  i18n.t("legacy_migration.result_id", { id: item.instance_id })
                }}</code>
              </div>
            </li>
          </ul>
        </section>

        <section v-if="result.skipped.length > 0" class="legacy-result-section">
          <h5 class="legacy-dialog-section-title">
            {{
              i18n.t("legacy_migration.result_skipped_section", {
                count: String(result.skipped.length),
              })
            }}
          </h5>
          <ul class="legacy-entry-list">
            <li
              v-for="(item, index) in result.skipped"
              :key="`${item.name}-${item.directory}-${index}`"
              class="legacy-entry legacy-entry--result"
            >
              <span class="legacy-entry-icon legacy-entry-icon--skipped" aria-hidden="true">
                <MinusCircle :size="16" />
              </span>
              <div class="legacy-entry-info">
                <span class="legacy-entry-name">{{ item.name }}</span>
                <code class="legacy-entry-path">{{ item.directory }}</code>
              </div>
              <span class="legacy-entry-badge legacy-entry-badge--skipped">
                {{ skipReasonLabel(item.reason) }}
              </span>
            </li>
          </ul>
        </section>

        <p
          class="legacy-dialog-archive"
          :class="{ 'legacy-dialog-archive--kept': !result.legacy_file_archived }"
        >
          <span class="legacy-dialog-archive-icon-wrap" aria-hidden="true">
            <AlertTriangle
              v-if="!result.legacy_file_archived"
              :size="14"
              class="legacy-dialog-archive-icon"
            />
            <CheckCircle2 v-else :size="14" class="legacy-dialog-archive-icon" />
          </span>
          <span class="legacy-dialog-archive-text">{{
            i18n.t(
              result.legacy_file_archived
                ? "legacy_migration.result_archived"
                : "legacy_migration.result_kept",
            )
          }}</span>
        </p>
      </template>

      <!-- 就绪 -->
      <template v-else>
        <p class="legacy-dialog-file">
          {{
            i18n.t("legacy_migration.intro", {
              file: LEGACY_SERVERS_FILE_NAME,
            })
          }}
        </p>

        <div class="legacy-dialog-summary" role="status">
          <span class="legacy-summary-chip legacy-summary-chip--migratable">
            {{
              i18n.t("legacy_migration.summary_migratable", {
                count: String(actionableCount),
              })
            }}
          </span>
          <span class="legacy-summary-chip legacy-summary-chip--already_migrated">
            {{
              i18n.t("legacy_migration.summary_already_migrated", {
                count: String(counts.already_migrated),
              })
            }}
          </span>
          <span
            v-if="counts.registration_incomplete"
            class="legacy-summary-chip legacy-summary-chip--migratable"
          >
            {{
              i18n.t("legacy_migration.summary_registration_incomplete", {
                count: String(counts.registration_incomplete),
              })
            }}
          </span>
          <span v-if="counts.ignored" class="legacy-summary-chip">
            {{ i18n.t("legacy_migration.summary_ignored", { count: String(counts.ignored) }) }}
          </span>
          <span v-if="counts.id_conflict" class="legacy-summary-chip legacy-summary-chip--invalid">
            {{
              i18n.t("legacy_migration.summary_id_conflict", { count: String(counts.id_conflict) })
            }}
          </span>
          <span class="legacy-summary-chip legacy-summary-chip--missing_directory">
            {{
              i18n.t("legacy_migration.summary_missing_directory", {
                count: String(counts.missing_directory),
              })
            }}
          </span>
          <span class="legacy-summary-chip legacy-summary-chip--invalid">
            {{
              i18n.t("legacy_migration.summary_invalid", {
                count: String(counts.invalid),
              })
            }}
          </span>
        </div>

        <template v-if="entries.length > 0">
          <ul class="legacy-entry-list">
            <li
              v-for="(entry, index) in entries"
              :key="`${entry.name}-${entry.directory}-${index}`"
              class="legacy-entry"
              :class="`legacy-entry--${entry.state}`"
            >
              <span
                class="legacy-entry-icon"
                :class="`legacy-entry-icon--${entry.state}`"
                aria-hidden="true"
              >
                <CheckCircle2
                  v-if="entry.state === 'migratable' || entry.state === 'registration_incomplete'"
                  :size="16"
                />
                <MinusCircle v-else-if="entry.state === 'ignored'" :size="16" />
                <MinusCircle v-else-if="entry.state === 'already_migrated'" :size="16" />
                <AlertTriangle v-else-if="entry.state === 'missing_directory'" :size="16" />
                <XCircle v-else :size="16" />
              </span>
              <div class="legacy-entry-info">
                <span class="legacy-entry-name">{{ entry.name }}</span>
                <code class="legacy-entry-path">{{
                  entry.directory || i18n.t("legacy_migration.unknown_directory")
                }}</code>
              </div>
              <span class="legacy-entry-badge" :class="`legacy-entry-badge--${entry.state}`">
                {{ stateLabel(entry.state) }}
              </span>
            </li>
          </ul>
        </template>
        <div v-else class="legacy-dialog-empty">
          {{ i18n.t("legacy_migration.empty") }}
        </div>

        <p v-if="entries.length > 0 && !hasMigratable" class="legacy-dialog-note">
          {{ i18n.t("legacy_migration.no_migratable") }}
        </p>
        <p class="legacy-dialog-hint">{{ i18n.t("legacy_migration.hint") }}</p>

        <p v-if="migrating" class="legacy-dialog-migrating" role="status">
          <cmz-spinner />
          <span>{{ i18n.t("legacy_migration.migrating") }}</span>
        </p>
        <p v-if="error" class="legacy-dialog-error" role="alert">{{ error }}</p>
      </template>
    </div>

    <template #footer>
      <template v-if="result">
        <cmz-button variant="solid" @click="emit('close')">
          {{ i18n.t("legacy_migration.action_done") }}
        </cmz-button>
      </template>
      <template v-else-if="status">
        <div v-if="!status.dismissed" class="legacy-dialog-footer-left">
          <cmz-button
            variant="ghost"
            size="sm"
            :loading="dismissing"
            :disabled="busy"
            @click="emit('dismiss')"
          >
            {{ i18n.t("legacy_migration.action_dismiss") }}
          </cmz-button>
        </div>
        <cmz-button variant="outline" :disabled="busy" @click="emit('close')">
          {{
            i18n.t(
              hasMigratable ? "legacy_migration.action_cancel" : "legacy_migration.action_close",
            )
          }}
        </cmz-button>
        <cmz-button
          v-if="hasMigratable"
          variant="solid"
          :loading="migrating"
          :disabled="busy"
          @click="emit('migrate')"
        >
          {{
            i18n.t("legacy_migration.action_migrate_count", {
              count: String(actionableCount),
            })
          }}
        </cmz-button>
      </template>
      <template v-else>
        <cmz-button variant="outline" @click="emit('close')">
          {{ i18n.t("legacy_migration.action_close") }}
        </cmz-button>
      </template>
    </template>
  </SLDialog>
</template>

<style scoped>
.legacy-dialog {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-md);
}

.legacy-dialog-loading {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-xl) 0;
  color: var(--sl-text-secondary);
}

.legacy-dialog-loading-icon--error {
  color: var(--sl-error);
}

.legacy-dialog-error-text {
  max-width: 460px;
  margin: 0;
  color: var(--sl-error);
  font-size: var(--sl-font-size-xs);
  line-height: 1.6;
  text-align: center;
  overflow-wrap: anywhere;
}

.legacy-dialog-file {
  margin: 0;
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-sm);
  overflow-wrap: anywhere;
}

.legacy-dialog-summary {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sl-space-xs);
}

.legacy-summary-chip {
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--sl-bg-tertiary);
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-xs);
  line-height: 1.5;
}

.legacy-summary-chip--migratable {
  background: var(--sl-success-bg, var(--sl-bg-tertiary));
  color: var(--sl-success);
}

.legacy-summary-chip--missing_directory {
  background: var(--sl-warning-bg, var(--sl-bg-tertiary));
  color: var(--sl-warning);
}

.legacy-summary-chip--invalid {
  background: var(--sl-error-bg, var(--sl-bg-tertiary));
  color: var(--sl-error);
}

.legacy-entry-list {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-xs);
  margin: 0;
  padding: 0;
  list-style: none;
}

.legacy-entry {
  display: flex;
  align-items: center;
  gap: var(--sl-space-sm);
  min-width: 0;
  padding: var(--sl-space-sm);
  border: 1px solid var(--sl-border-light);
  border-radius: var(--sl-radius-sm);
  background: var(--sl-bg-tertiary);
}

.legacy-entry-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  width: 24px;
  height: 24px;
  border-radius: 50%;
  background: var(--sl-bg-secondary, var(--sl-bg-tertiary));
  color: var(--sl-text-secondary);
}

.legacy-entry-icon--migratable {
  background: var(--sl-success-bg, var(--sl-bg-secondary));
  color: var(--sl-success);
}

.legacy-entry-icon--missing_directory {
  background: var(--sl-warning-bg, var(--sl-bg-secondary));
  color: var(--sl-warning);
}

.legacy-entry-icon--invalid {
  background: var(--sl-error-bg, var(--sl-bg-secondary));
  color: var(--sl-error);
}

.legacy-entry-icon--skipped {
  background: var(--sl-bg-secondary, var(--sl-bg-tertiary));
  color: var(--sl-text-tertiary);
}

.legacy-entry-info {
  display: flex;
  flex: 1;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.legacy-entry-name {
  color: var(--sl-text-primary);
  font-size: var(--sl-font-size-sm);
  font-weight: 500;
  overflow-wrap: anywhere;
}

.legacy-entry-path,
.legacy-entry-id {
  color: var(--sl-text-tertiary);
  font-family: var(--sl-font-mono);
  font-size: var(--sl-font-size-xs);
  overflow-wrap: anywhere;
}

.legacy-entry-badge {
  flex-shrink: 0;
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--sl-bg-secondary, var(--sl-bg-tertiary));
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-xs);
  line-height: 1.5;
}

.legacy-entry-badge--migratable {
  background: var(--sl-success-bg, var(--sl-bg-secondary));
  color: var(--sl-success);
}

.legacy-entry-badge--missing_directory {
  background: var(--sl-warning-bg, var(--sl-bg-secondary));
  color: var(--sl-warning);
}

.legacy-entry-badge--invalid {
  background: var(--sl-error-bg, var(--sl-bg-secondary));
  color: var(--sl-error);
}

.legacy-entry-badge--skipped {
  color: var(--sl-text-tertiary);
}

.legacy-dialog-empty,
.legacy-dialog-note {
  margin: 0;
  color: var(--sl-text-tertiary);
  font-size: var(--sl-font-size-xs);
  line-height: 1.6;
}

.legacy-dialog-empty {
  padding: var(--sl-space-xl) 0;
  text-align: center;
}

.legacy-dialog-hint {
  margin: 0;
  color: var(--sl-text-tertiary);
  font-size: var(--sl-font-size-xs);
  line-height: 1.6;
}

.legacy-dialog-migrating {
  display: flex;
  align-items: center;
  gap: var(--sl-space-xs);
  margin: 0;
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-xs);
}

.legacy-dialog-error {
  margin: 0;
  padding: var(--sl-space-sm);
  border-radius: var(--sl-radius-sm);
  background: var(--sl-error-bg, var(--sl-bg-tertiary));
  color: var(--sl-error);
  font-size: var(--sl-font-size-xs);
  line-height: 1.6;
  overflow-wrap: anywhere;
}

.legacy-result-hero {
  display: flex;
  align-items: center;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-sm);
  border-radius: var(--sl-radius-sm);
  background: var(--sl-success-bg, var(--sl-bg-tertiary));
}

.legacy-result-hero-icon {
  flex-shrink: 0;
  color: var(--sl-success);
}

.legacy-result-hero-text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.legacy-result-title {
  margin: 0;
  color: var(--sl-text-primary);
  font-size: var(--sl-font-size-base);
  font-weight: 600;
}

.legacy-result-skip-count {
  margin: 0;
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-xs);
}

.legacy-result-section {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-xs);
}

.legacy-dialog-section-title {
  margin: 0;
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-sm);
  font-weight: 600;
}

.legacy-dialog-archive {
  display: flex;
  align-items: flex-start;
  gap: var(--sl-space-xs);
  margin: 0;
  padding: 9px 12px;
  border: 1px solid color-mix(in srgb, var(--sl-success) 18%, var(--sl-border-light));
  border-radius: var(--sl-radius-md);
  background: color-mix(in srgb, var(--sl-success-bg) 52%, var(--sl-surface));
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-xs);
  line-height: 1.6;
}

.legacy-dialog-archive--kept {
  border-color: color-mix(in srgb, var(--sl-warning) 24%, var(--sl-border-light));
  background: color-mix(in srgb, var(--sl-warning-bg) 52%, var(--sl-surface));
}

.legacy-dialog-archive-icon-wrap {
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  margin-top: 0;
  border-radius: 50%;
  background: color-mix(in srgb, var(--sl-success) 14%, transparent);
}

.legacy-dialog-archive-icon {
  color: var(--sl-success);
}

.legacy-dialog-archive--kept .legacy-dialog-archive-icon {
  color: var(--sl-warning);
}

.legacy-dialog-archive--kept .legacy-dialog-archive-icon-wrap {
  background: color-mix(in srgb, var(--sl-warning) 14%, transparent);
}

.legacy-dialog-archive-text {
  min-width: 0;
  padding-top: 1px;
  overflow-wrap: anywhere;
}

.legacy-dialog-footer-left {
  display: flex;
  align-items: center;
  margin-right: auto;
}
</style>
