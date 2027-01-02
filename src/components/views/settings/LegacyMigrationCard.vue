<script setup lang="ts">
/**
 * 设置页的旧版服务器配置迁移入口卡片。
 *
 * 只要检测到旧配置条目（即使已关闭提示）就展示，保证用户仍能手动
 * 打开迁移弹窗；点击按钮后由父页面通过共享的迁移 composable 打开弹窗。
 */
import { computed } from "vue";
import { i18n } from "@language";
import {
  countLegacyMigrationEntries,
  LEGACY_SERVERS_FILE_NAME,
  type LegacyMigrationStatus,
} from "@api/legacyMigration";

const props = defineProps<{
  status: LegacyMigrationStatus;
}>();

const emit = defineEmits<{
  (e: "review"): void;
}>();

const counts = computed(() => countLegacyMigrationEntries(props.status.entries));
</script>

<template>
  <cmz-card
    :title="i18n.t('legacy_migration.card_title')"
    :subtitle="i18n.t('legacy_migration.card_subtitle')"
  >
    <div class="legacy-card">
      <div class="legacy-card-info">
        <p class="legacy-card-summary">
          {{
            i18n.t("legacy_migration.card_summary", {
              file: LEGACY_SERVERS_FILE_NAME,
              total: String(counts.total),
              migratable: String(counts.migratable + counts.registration_incomplete),
            })
          }}
        </p>
        <p v-if="status.dismissed" class="legacy-card-hint">
          {{ i18n.t("legacy_migration.card_dismissed_hint") }}
        </p>
      </div>
      <cmz-button variant="outline" size="sm" @click="emit('review')">
        {{ i18n.t("legacy_migration.action_review") }}
      </cmz-button>
    </div>
  </cmz-card>
</template>

<style scoped>
.legacy-card {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--sl-space-md);
}

.legacy-card-info {
  display: flex;
  flex: 1 1 260px;
  flex-direction: column;
  gap: var(--sl-space-xs);
  min-width: 0;
}

.legacy-card-summary {
  margin: 0;
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-sm);
  line-height: 1.6;
  overflow-wrap: anywhere;
}

.legacy-card-hint {
  margin: 0;
  color: var(--sl-text-tertiary);
  font-size: var(--sl-font-size-xs);
  line-height: 1.5;
}
</style>
