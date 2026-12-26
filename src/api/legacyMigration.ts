/**
 * 旧版服务器配置迁移接口。
 *
 * 类型与 Rust 契约 `sealantern_contract::legacy_migration` 保持一致（snake_case）。
 * Tauri 模式调用同名命令，浏览器模式由 `@api/invoke` 的 axumRouteMap 转发到
 * `/api/legacy-migration` 系列路由。
 */
import { invoke } from "@api/invoke";

export type LegacyMigrationEntryState =
  | "migratable"
  | "already_migrated"
  | "registration_incomplete"
  | "id_conflict"
  | "ignored"
  | "missing_directory"
  | "invalid";

export type LegacyMigrationSkipReason =
  | "already_migrated"
  | "ignored"
  | "id_conflict"
  | "missing_directory"
  | "invalid"
  | "create_failed";

export interface LegacyMigrationEntry {
  name: string;
  directory: string;
  state: LegacyMigrationEntryState;
}

export interface LegacyMigrationStatus {
  /** 仅当存在可迁移条目且用户尚未关闭提示时为 true。 */
  available: boolean;
  /** 用户是否已明确选择「不再提示」。 */
  dismissed: boolean;
  entries: LegacyMigrationEntry[];
}

export interface MigratedLegacyInstance {
  instance_id: string;
  name: string;
  directory: string;
}

export interface SkippedLegacyInstance {
  name: string;
  directory: string;
  reason: LegacyMigrationSkipReason;
}

export interface LegacyMigrationReport {
  migrated: MigratedLegacyInstance[];
  skipped: SkippedLegacyInstance[];
  /** 旧配置文件是否已归档（重命名保留）；存在跳过项或归档失败时为 false。 */
  legacy_file_archived: boolean;
}

export interface LegacyMigrationCounts {
  total: number;
  migratable: number;
  already_migrated: number;
  registration_incomplete: number;
  id_conflict: number;
  ignored: number;
  missing_directory: number;
  invalid: number;
}

export const LEGACY_SERVERS_FILE_NAME = "sea_lantern_servers.json";

/** 统计旧配置条目各状态数量。 */
export function countLegacyMigrationEntries(
  entries: readonly LegacyMigrationEntry[],
): LegacyMigrationCounts {
  const counts: LegacyMigrationCounts = {
    total: entries.length,
    migratable: 0,
    already_migrated: 0,
    registration_incomplete: 0,
    id_conflict: 0,
    ignored: 0,
    missing_directory: 0,
    invalid: 0,
  };
  for (const entry of entries) {
    counts[entry.state] += 1;
  }
  return counts;
}

export const legacyMigrationApi = {
  /** 检测是否存在可迁移的旧版配置。 */
  status(): Promise<LegacyMigrationStatus> {
    return invoke<LegacyMigrationStatus>("legacy_migration_status");
  },

  /** 执行迁移：写 `sl.json` 并登记信任名单。 */
  migrate(): Promise<LegacyMigrationReport> {
    return invoke<LegacyMigrationReport>("migrate_legacy_config");
  },

  /** 记录用户「不再提示」的选择。 */
  dismiss(): Promise<void> {
    return invoke<void>("dismiss_legacy_migration");
  },
};
