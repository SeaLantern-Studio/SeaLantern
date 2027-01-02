/**
 * 旧版服务器配置迁移状态管理。
 *
 * 状态放在模块级，让实例管理页和设置页共享同一份检测结果、弹窗状态与
 * 迁移报告：关闭提示或迁移后两处同步变化。
 */
import { computed, ref } from "vue";
import { i18n } from "@language";
import { handleError } from "@utils/errorHandler";
import {
  countLegacyMigrationEntries,
  legacyMigrationApi,
  type LegacyMigrationReport,
  type LegacyMigrationStatus,
} from "@api/legacyMigration";

const status = ref<LegacyMigrationStatus | null>(null);
const loading = ref(false);
const error = ref("");
const dialogVisible = ref(false);
const report = ref<LegacyMigrationReport | null>(null);
const migrating = ref(false);
const dismissing = ref(false);

let refreshInFlight: Promise<boolean> | null = null;

const available = computed(() => status.value?.available === true);
const hasEntries = computed(() => (status.value?.entries.length ?? 0) > 0);
const counts = computed(() => countLegacyMigrationEntries(status.value?.entries ?? []));
const migratableCount = computed(
  () => counts.value.migratable + counts.value.registration_incomplete,
);

/** 读取迁移状态；并发调用共享同一次请求。返回是否成功。 */
async function refreshStatus(): Promise<boolean> {
  if (refreshInFlight) return refreshInFlight;
  loading.value = true;
  error.value = "";
  refreshInFlight = (async () => {
    try {
      status.value = await legacyMigrationApi.status();
      return true;
    } catch (reason) {
      error.value = i18n.t("legacy_migration.error_load", {
        reason: handleError(reason, i18n.t("legacy_migration.error_context.load")),
      });
      return false;
    } finally {
      loading.value = false;
      refreshInFlight = null;
    }
  })();
  return refreshInFlight;
}

function openDialog(): void {
  if (migrating.value || dismissing.value) return;
  error.value = "";
  report.value = null;
  status.value = null;
  dialogVisible.value = true;
  // 旧版配置文件可能在应用外被测试脚本或用户修改；每次打开都重新读取，
  // 避免弹窗沿用过期的「可迁移」状态。
  void refreshStatus();
}

function closeDialog(): void {
  if (migrating.value || dismissing.value) return;
  dialogVisible.value = false;
  report.value = null;
  error.value = "";
}

/** 执行迁移；失败时错误写入弹窗内提示，返回是否成功。 */
async function migrate(): Promise<boolean> {
  if (migrating.value || dismissing.value || !status.value) return false;
  const current = status.value;
  const entryCounts = countLegacyMigrationEntries(current.entries);
  if (entryCounts.migratable + entryCounts.registration_incomplete === 0) return false;
  migrating.value = true;
  error.value = "";
  try {
    const result = await legacyMigrationApi.migrate();
    report.value = result;
    try {
      status.value = await legacyMigrationApi.status();
    } catch (refreshReason) {
      // 迁移已经成功，报告必须保留；状态刷新失败时本地收敛已迁移条目，
      // 避免关闭报告后重复提示同一批实例。
      if (import.meta.env.DEV) {
        console.warn(
          "[legacy_migration] 迁移成功但刷新状态失败:",
          handleError(refreshReason, i18n.t("legacy_migration.error_context.load")),
        );
      }
      status.value = {
        ...current,
        available: false,
        entries: current.entries.map((entry) =>
          entry.state === "migratable" ? { ...entry, state: "already_migrated" as const } : entry,
        ),
      };
    }
    return true;
  } catch (reason) {
    error.value = i18n.t("legacy_migration.error_operation", {
      reason: handleError(reason, i18n.t("legacy_migration.error_context.migrate")),
    });
    // 后端会在真正执行时再次检查目录，期间状态可能已经变化。
    // 迁移失败后同步一次，避免错误提示和列表/按钮状态互相矛盾。
    try {
      status.value = await legacyMigrationApi.status();
    } catch {
      // 保留原始迁移错误；状态刷新失败不应覆盖更有用的错误信息。
    }
    return false;
  } finally {
    migrating.value = false;
  }
}

/** 记录「不再提示」；成功时关闭弹窗并清除报告。返回是否成功。 */
async function dismiss(): Promise<boolean> {
  if (dismissing.value || migrating.value || !status.value) return false;
  dismissing.value = true;
  error.value = "";
  try {
    await legacyMigrationApi.dismiss();
    status.value = { ...status.value, available: false, dismissed: true };
    dialogVisible.value = false;
    report.value = null;
    return true;
  } catch (reason) {
    error.value = i18n.t("legacy_migration.error_operation", {
      reason: handleError(reason, i18n.t("legacy_migration.error_context.dismiss")),
    });
    return false;
  } finally {
    dismissing.value = false;
  }
}

export function useLegacyMigration() {
  return {
    status,
    loading,
    error,
    dialogVisible,
    report,
    migrating,
    dismissing,
    available,
    hasEntries,
    counts,
    migratableCount,
    refreshStatus,
    openDialog,
    closeDialog,
    migrate,
    dismiss,
  };
}
