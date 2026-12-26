<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { AlertTriangle, ChevronDown, FolderOpen, Search } from "lucide-vue-next";
import { useToast } from "cmzya-modern-ui";
import {
  serverApi,
  type ClassifiedProblemEntry,
  type InstanceDiscoveryView,
  type TrustDraft,
  type TrustInspection,
} from "@api/server";
import { systemApi } from "@api/system";
import { isBrowserEnv } from "@api/tauri";
import { i18n } from "@language";
import { useLegacyMigration } from "@composables/useLegacyMigration";
import { useServerStore } from "@stores/serverStore";
import { handleError } from "@utils/errorHandler";
import LegacyMigrationDialog from "@components/instance/LegacyMigrationDialog.vue";
import TrustInspectionDialog from "@components/instance/TrustInspectionDialog.vue";

interface DirectoryView {
  name: string;
  path: string;
  descriptionKey?: string;
  reasonKey?: string;
}

interface ProblemView {
  kind: ClassifiedProblemEntry["problem"]["kind"];
  titleKey: string;
  messageKey: string;
  dirs: string[];
  aliasOf: string | null;
  id?: string;
}

const discovery = ref<InstanceDiscoveryView | null>(null);
const extraDirs = computed(() => discovery.value?.extra_server_dirs ?? []);
const ignoredDirs = computed(() => discovery.value?.ignored_dirs ?? []);
const discoveryLoading = ref(false);
const discoveryError = ref("");
const actionError = ref("");
const serverRefreshError = ref("");

// ── 旧版服务器配置迁移 ────────────────────────────────────────────────────────
const {
  status: legacyMigrationStatus,
  error: legacyMigrationError,
  dialogVisible: legacyMigrationDialogVisible,
  report: legacyMigrationReport,
  migrating: legacyMigrationMigrating,
  dismissing: legacyMigrationDismissing,
  available: legacyMigrationAvailable,
  migratableCount: legacyMigrationMigratableCount,
  openDialog: openLegacyMigrationDialog,
  closeDialog: closeLegacyMigrationDialog,
  refreshStatus: refreshLegacyMigrationStatus,
  migrate: migrateLegacyConfig,
  dismiss: dismissLegacyMigration,
} = useLegacyMigration();
const actionBusy = ref("");
const searchQuery = ref("");
const scanning = ref(false);
const filteredExtraDirs = computed(() => filterItems(extraDirs.value, (path) => [path]));

const trustedInstances = computed(() => discovery.value?.trusted ?? []);
const pendingInstances = computed(() => discovery.value?.pending ?? []);
const orphanTrustedIds = computed(() => {
  // 冲突 ID 可能因整个冲突组暂时无法纳管而出现在孤儿列表，不应因此清掉信任。
  const conflictingIds = new Set(
    discovery.value?.problems
      .filter(({ problem }) => problem.kind === "duplicate_id")
      .map(({ problem }) => problem.id),
  );
  return (discovery.value?.orphan_trusted_ids ?? []).filter((id) => !conflictingIds.has(id));
});
const activeProblems = computed(() =>
  (discovery.value?.problems ?? [])
    .filter((entry) => !entry.ignored && entry.problem.kind !== "missing_document")
    .map(toProblemView),
);
const unrecognizedDirs = computed<DirectoryView[]>(() =>
  Array.from(
    new Set(
      (discovery.value?.problems ?? [])
        .filter((entry) => !entry.ignored && entry.problem.kind === "missing_document")
        .flatMap(problemDirs),
    ),
    toUnrecognizedDirectory,
  ),
);
const ignoredDirectoryViews = computed<DirectoryView[]>(() =>
  ignoredDirs.value.map((path) => ({
    name: getDirectoryName(path),
    path,
    descriptionKey: "instance_management_page.ignored_description",
  })),
);

const filteredTrustedInstances = computed(() =>
  filterItems(trustedInstances.value, (item) => [
    item.id,
    item.name,
    item.path,
    instanceCoreLabel(item),
  ]),
);
const filteredPendingInstances = computed(() =>
  filterItems(pendingInstances.value, (item) => [item.instance_id, item.name, item.dir]),
);
const filteredIgnoredDirs = computed(() =>
  filterItems(ignoredDirectoryViews.value, (item) => [
    item.name,
    item.path,
    item.descriptionKey ? i18n.t(item.descriptionKey) : undefined,
  ]),
);
const filteredUnrecognizedDirs = computed(() =>
  filterItems(unrecognizedDirs.value, (item) => [
    item.name,
    item.path,
    item.reasonKey ? i18n.t(item.reasonKey) : undefined,
  ]),
);
const filteredProblems = computed(() =>
  filterItems(activeProblems.value, (problem) => [
    problem.kind,
    i18n.t(problem.titleKey, { id: problem.id }),
    i18n.t(problem.messageKey),
    problem.aliasOf ?? undefined,
    ...problem.dirs,
  ]),
);
const filteredOrphanTrustedIds = computed(() => filterItems(orphanTrustedIds.value, (id) => [id]));
const hasIssues = computed(
  () => activeProblems.value.length > 0 || orphanTrustedIds.value.length > 0,
);
const visibleIssueCount = computed(
  () => filteredProblems.value.length + filteredOrphanTrustedIds.value.length,
);
const isSearching = computed(() => searchQuery.value.trim().length > 0);

function sectionOpen(matchCount: number, defaultOpen: boolean) {
  return isSearching.value ? matchCount > 0 : defaultOpen;
}

function filterItems<T>(items: T[], getSearchValues: (item: T) => Array<string | undefined>) {
  const query = searchQuery.value.trim().toLocaleLowerCase();
  if (!query) return items;
  return items.filter((item) =>
    getSearchValues(item).some((value) => value?.toLocaleLowerCase().includes(query)),
  );
}

function problemDirs(entry: ClassifiedProblemEntry): string[] {
  return Array.from(
    new Set(
      [entry.problem.dir, ...entry.problem.dirs].filter((dir): dir is string => Boolean(dir)),
    ),
  );
}

function toProblemView(entry: ClassifiedProblemEntry): ProblemView {
  const problem = entry.problem;
  const keys = {
    duplicate_id: ["duplicate_id_title", "duplicate_id_message"],
    duplicate_dir_alias: ["duplicate_dir_alias_title", "duplicate_dir_alias_message"],
    invalid_document: ["invalid_document_title", "invalid_document_message"],
    unsupported_schema_version: ["unsupported_schema_title", "unsupported_schema_message"],
    unreadable_dir: ["unreadable_title", "unreadable_message"],
    missing_document: ["invalid_document_title", "invalid_document_message"],
  } as const;
  const [title, message] = keys[problem.kind];
  return {
    kind: problem.kind,
    titleKey: `instance_management_page.problem.${title}`,
    messageKey: `instance_management_page.problem.${message}`,
    dirs: problemDirs(entry),
    aliasOf: problem.alias_of,
    id: problem.id ?? undefined,
  };
}

function toUnrecognizedDirectory(path: string): DirectoryView {
  return {
    name: getDirectoryName(path),
    path,
    reasonKey: "instance_management_page.unrecognized_missing_document",
  };
}

function instanceCoreLabel(instance: (typeof trustedInstances.value)[number]): string {
  return [instance.core_type, instance.core_version].filter(Boolean).join(" ");
}

function isActionBusy(key: string) {
  return actionBusy.value === key;
}

async function loadDiscovery() {
  if (discoveryLoading.value) return;
  discoveryLoading.value = true;
  discoveryError.value = "";
  try {
    const view = await serverApi.discoverInstances();
    if (!Array.isArray(view.extra_server_dirs) || !Array.isArray(view.ignored_dirs)) {
      throw new Error("The instance discovery response is missing registry fields.");
    }
    discovery.value = view;
  } catch (error) {
    discoveryError.value = i18n.t("instance_management_page.error.load_discovery", {
      reason: handleError(error, i18n.t("instance_management_page.error_context.load_discovery")),
    });
  } finally {
    discoveryLoading.value = false;
  }
}

async function rescan() {
  if (pageBusy.value) return;
  scanning.value = true;
  try {
    await Promise.all([loadDiscovery(), refreshServerList(false)]);
  } finally {
    scanning.value = false;
  }
}

async function runAction(key: string, action: () => Promise<unknown>) {
  if (pageBusy.value) return;
  actionBusy.value = key;
  actionError.value = "";
  try {
    await action();
    await refreshAfterChange();
  } catch (error) {
    actionError.value = i18n.t("instance_management_page.error.operation_failed", {
      reason: handleError(error, i18n.t("instance_management_page.error_context.operation")),
    });
  } finally {
    actionBusy.value = "";
  }
}

async function untrustInstance(instanceId: string) {
  await runAction(`untrust:${instanceId}`, () => serverApi.untrustInstance(instanceId));
}

async function ignoreDirectory(path: string) {
  await runAction(`ignore:${path}`, () => serverApi.ignoreInstanceDir(path));
}

async function unignoreDirectory(path: string) {
  await runAction(`unignore:${path}`, () => serverApi.unignoreInstanceDir(path));
}

async function reassignDirectory(path: string) {
  await runAction(`reassign:${path}`, () => serverApi.reassignInstanceId(path));
}

async function importDirectory(path: string) {
  await runAction(`import:${path}`, () =>
    serverApi.importExistingServer({ source_directory: path }),
  );
}

async function clearOrphanTrustedId(id: string) {
  await runAction(`clear-orphan:${id}`, () => serverApi.untrustInstance(id));
}

function getDirectoryName(path: string) {
  return path.split(/[\\/]/).findLast(Boolean) ?? path;
}

const serverStore = useServerStore();
const showDirectoryPicker = !isBrowserEnv();
const extraDirBusy = ref(false);
const showAddExtraDir = ref(false);
const extraDirDraft = ref("");
const addExtraDirError = ref("");
const pickingExtraDir = ref(false);
const pageBusy = computed(
  () => Boolean(actionBusy.value) || discoveryLoading.value || scanning.value || extraDirBusy.value,
);
const normalizedExtraDirDraft = computed(() => extraDirDraft.value.trim());
const extraDirPathIsAbsolute = computed(() => {
  const path = normalizedExtraDirDraft.value;
  if (!path) return false;

  // 接受当前主机常见的绝对路径格式；目录是否存在由后端按运行平台校验。
  return path.startsWith("/") || /^[a-zA-Z]:[\\/]/.test(path) || /^\\\\[^\\]+\\[^\\]+/.test(path);
});
const extraDirPathError = computed(() => {
  if (!normalizedExtraDirDraft.value || extraDirPathIsAbsolute.value) return "";
  return i18n.t("instance_management_page.error.absolute_path_required");
});

function openAddExtraDir() {
  extraDirDraft.value = "";
  addExtraDirError.value = "";
  showAddExtraDir.value = true;
}

function closeAddExtraDir() {
  if (!extraDirBusy.value && !pickingExtraDir.value) showAddExtraDir.value = false;
}

async function pickExtraDir() {
  if (pickingExtraDir.value || extraDirBusy.value) return;
  pickingExtraDir.value = true;
  try {
    const path = await systemApi.pickFolder();
    if (path) {
      extraDirDraft.value = path;
      addExtraDirError.value = "";
    }
  } catch (error) {
    addExtraDirError.value = i18n.t("instance_management_page.error.pick_directory", {
      reason: handleError(error, i18n.t("instance_management_page.error_context.pick_directory")),
    });
  } finally {
    pickingExtraDir.value = false;
  }
}

async function refreshServerList(afterChange: boolean) {
  serverRefreshError.value = "";
  try {
    await serverStore.refreshList();
  } catch (error) {
    const reason = handleError(
      error,
      i18n.t("instance_management_page.error_context.refresh_servers"),
    );
    serverRefreshError.value = afterChange
      ? i18n.t("instance_management_page.error.refresh_list", { reason })
      : i18n.t("instance_management_page.error.operation_failed", { reason });
  }
}

async function refreshAfterChange() {
  // 先更新当前页，再同步全局服务器列表；刷新失败不等于写操作失败。
  await loadDiscovery();
  await refreshServerList(true);
}

async function addExtraDir() {
  if (pageBusy.value || pickingExtraDir.value || !extraDirPathIsAbsolute.value) return;
  extraDirBusy.value = true;
  addExtraDirError.value = "";
  try {
    await serverApi.addExtraInstanceDir(normalizedExtraDirDraft.value);
    showAddExtraDir.value = false;
    await refreshAfterChange();
  } catch (error) {
    addExtraDirError.value = i18n.t("instance_management_page.error.add_extra_dir", {
      reason: handleError(error, i18n.t("instance_management_page.error_context.add_extra_dir")),
    });
  } finally {
    extraDirBusy.value = false;
  }
}

async function removeExtraDir(path: string) {
  if (pageBusy.value) return;
  extraDirBusy.value = true;
  actionError.value = "";
  try {
    await serverApi.removeExtraInstanceDir(path);
    await refreshAfterChange();
  } catch (error) {
    actionError.value = i18n.t("instance_management_page.error.remove_extra_dir", {
      reason: handleError(error, i18n.t("instance_management_page.error_context.remove_extra_dir")),
    });
  } finally {
    extraDirBusy.value = false;
  }
}

// ── 信任确认对话框 ──────────────────────────────────────────────────────────

const toast = useToast();
const trustDialogVisible = ref(false);
const trustDialogTargetId = ref<string | null>(null);
const trustInspection = ref<TrustInspection | null>(null);
const trustSubmitting = ref(false);
const trustError = ref("");
let trustInspectSeq = 0;

const unverifiedTrustById = computed(() => {
  const map = new Map<string, InstanceDiscoveryView["unverified_trust"][number]>();
  for (const entry of discovery.value?.unverified_trust ?? []) {
    map.set(entry.id, entry);
  }
  return map;
});

/** 未通过预检的检查项标题，用顿号连接后展示在已管理列表里。 */
function unverifiedIssueTitles(instanceId: string): string {
  const entry = unverifiedTrustById.value.get(instanceId);
  if (!entry) return "";
  return entry.issues
    .map((code) => i18n.t(`trust_issue.${code}.title`))
    .join(i18n.t("trust_dialog.list_separator"));
}

async function loadTrustInspection() {
  const id = trustDialogTargetId.value;
  if (!id) return;
  const seq = ++trustInspectSeq;
  trustInspection.value = null;
  trustError.value = "";
  try {
    const result = await serverApi.inspectTrust(id);
    if (seq !== trustInspectSeq) return;
    trustInspection.value = result;
  } catch (error) {
    if (seq !== trustInspectSeq) return;
    trustError.value = i18n.t("trust_dialog.error_load", {
      reason: handleError(error, i18n.t("trust_dialog.error_context.load")),
    });
  }
}

function openTrustDialog(id: string) {
  trustDialogTargetId.value = id;
  trustDialogVisible.value = true;
  void loadTrustInspection();
}

function closeTrustDialog() {
  trustDialogVisible.value = false;
  trustInspectSeq += 1;
  trustDialogTargetId.value = null;
  trustInspection.value = null;
  trustSubmitting.value = false;
  trustError.value = "";
}

async function handleTrust(draft: TrustDraft) {
  const id = trustDialogTargetId.value;
  if (!id || trustSubmitting.value) return;
  trustSubmitting.value = true;
  trustError.value = "";
  try {
    await serverApi.trustInstance(id, draft);
    toast.success(i18n.t("trust_dialog.success"));
    closeTrustDialog();
    await refreshAfterChange();
  } catch (error) {
    trustSubmitting.value = false;
    trustError.value = i18n.t("trust_dialog.error_trust", {
      reason: handleError(error, i18n.t("trust_dialog.error_context.trust")),
    });
  }
}

async function loadLegacyMigrationStatus() {
  const succeeded = await refreshLegacyMigrationStatus();
  if (!succeeded && legacyMigrationError.value) {
    toast.error(legacyMigrationError.value);
  }
}

async function handleLegacyMigrationDismiss() {
  const succeeded = await dismissLegacyMigration();
  // 弹窗内的失败由弹窗自己展示；顶部提示条的失败用 toast 提示。
  if (!succeeded && !legacyMigrationDialogVisible.value && legacyMigrationError.value) {
    toast.error(legacyMigrationError.value);
  }
}

async function handleLegacyMigration() {
  const succeeded = await migrateLegacyConfig();
  if (succeeded) await refreshAfterChange();
}

onMounted(() => {
  void loadDiscovery();
  void loadLegacyMigrationStatus();
});
</script>

<template>
  <div class="instance-management">
    <div class="instance-card-list animate-stagger-in">
      <p v-if="discoveryLoading" role="status">
        {{ i18n.t("instance_management_page.loading_discovery") }}
      </p>
      <div v-if="discoveryError || serverRefreshError" class="instance-row">
        <div class="instance-path-error" role="alert">
          <p v-if="discoveryError">{{ discoveryError }}</p>
          <p v-if="serverRefreshError">{{ serverRefreshError }}</p>
        </div>
        <cmz-button variant="outline" size="sm" :disabled="pageBusy" @click="rescan">
          {{ i18n.t("instance_management_page.action.retry_load") }}
        </cmz-button>
      </div>
      <p v-if="actionError" class="instance-path-error" role="alert">{{ actionError }}</p>
      <!-- 旧版服务器配置迁移提示条（仅存在可迁移旧配置且用户未关闭提示时显示） -->
      <cmz-card
        v-if="legacyMigrationAvailable && legacyMigrationStatus"
        class="instance-legacy-banner"
        variant="solid"
      >
        <div class="legacy-banner">
          <span class="legacy-banner__icon" aria-hidden="true">
            <AlertTriangle :size="20" />
          </span>
          <div class="legacy-banner__body">
            <h3>{{ i18n.t("legacy_migration.banner_title") }}</h3>
            <p>
              {{
                i18n.t("legacy_migration.banner_summary", {
                  count: String(legacyMigrationMigratableCount),
                })
              }}
            </p>
          </div>
          <div class="instance-actions">
            <cmz-button
              variant="ghost"
              size="sm"
              :loading="legacyMigrationDismissing"
              :disabled="legacyMigrationDismissing || legacyMigrationMigrating"
              @click="handleLegacyMigrationDismiss"
            >
              {{ i18n.t("legacy_migration.action_dismiss") }}
            </cmz-button>
            <cmz-button
              size="sm"
              :disabled="legacyMigrationDismissing || legacyMigrationMigrating"
              @click="openLegacyMigrationDialog"
            >
              {{ i18n.t("legacy_migration.action_review") }}
            </cmz-button>
          </div>
        </div>
      </cmz-card>
      <cmz-card v-if="hasIssues" class="instance-issues-card" variant="solid" padding="none">
        <details class="instance-card" :open="sectionOpen(visibleIssueCount, true)">
          <summary class="instance-card__summary">
            <span class="instance-card__heading">
              {{ i18n.t("instance_management_page.section.issues") }}
              <cmz-badge :text="String(visibleIssueCount)" size="small" color="var(--sl-warning)" />
            </span>
            <ChevronDown class="instance-card__chevron" :size="18" aria-hidden="true" />
          </summary>
          <div class="instance-card__content instance-issues-content">
            <p v-if="visibleIssueCount === 0" class="instance-empty-state">
              {{ i18n.t("instance_management_page.empty.issues_search") }}
            </p>
            <article
              v-for="problem in filteredProblems"
              :key="JSON.stringify([problem.kind, problem.id, problem.dirs])"
              class="instance-issue"
            >
              <div class="instance-row">
                <div class="instance-row__details">
                  <h3>
                    {{ i18n.t(problem.titleKey, { id: problem.id }) }}
                  </h3>
                  <p>{{ i18n.t(problem.messageKey) }}</p>
                  <ul class="instance-paths">
                    <li v-for="dir in problem.dirs" :key="dir" class="instance-row">
                      <code>{{ dir }}</code>
                      <cmz-button
                        v-if="problem.kind === 'duplicate_id'"
                        variant="outline"
                        size="sm"
                        :loading="isActionBusy(`reassign:${dir}`)"
                        :disabled="pageBusy"
                        @click="reassignDirectory(dir)"
                      >
                        {{ i18n.t("instance_management_page.action.reassign_id") }}
                      </cmz-button>
                      <cmz-button
                        v-else
                        variant="outline"
                        size="sm"
                        :loading="isActionBusy(`ignore:${dir}`)"
                        :disabled="pageBusy"
                        @click="ignoreDirectory(dir)"
                      >
                        {{ i18n.t("instance_management_page.action.ignore_directory") }}
                      </cmz-button>
                    </li>
                    <li v-if="problem.aliasOf">
                      <code>{{ problem.aliasOf }}</code>
                    </li>
                  </ul>
                </div>
              </div>
            </article>
            <article v-for="id in filteredOrphanTrustedIds" :key="id" class="instance-issue">
              <div class="instance-row">
                <div class="instance-row__details">
                  <h3>{{ i18n.t("instance_management_page.problem.orphan_title") }}</h3>
                  <p>{{ i18n.t("instance_management_page.problem.orphan_message") }}</p>
                  <code>{{ id }}</code>
                </div>
                <cmz-button
                  variant="outline"
                  size="sm"
                  :disabled="pageBusy"
                  :loading="isActionBusy(`clear-orphan:${id}`)"
                  @click="clearOrphanTrustedId(id)"
                >
                  {{ i18n.t("instance_management_page.action.clear_record") }}
                </cmz-button>
              </div>
            </article>
          </div>
        </details>
      </cmz-card>

      <div
        class="instance-toolbar"
        role="search"
        :aria-label="i18n.t('instance_management_page.search_aria')"
      >
        <label class="instance-search-label" for="instance-search">
          {{ i18n.t("instance_management_page.search_label") }}
        </label>
        <cmz-input
          id="instance-search"
          class="instance-search"
          type="search"
          v-model="searchQuery"
          :placeholder="i18n.t('instance_management_page.search_placeholder')"
        >
          <template #prefix>
            <Search :size="16" aria-hidden="true" />
          </template>
        </cmz-input>
        <div class="instance-actions">
          <cmz-button
            variant="outline"
            size="sm"
            :loading="scanning"
            :disabled="pageBusy"
            @click="rescan"
          >
            {{ i18n.t("instance_management_page.action.rescan") }}
          </cmz-button>
          <cmz-button size="sm" :disabled="pageBusy" @click="openAddExtraDir">
            {{ i18n.t("instance_management_page.action.add_extra_dir") }}
          </cmz-button>
        </div>
      </div>

      <cmz-card variant="solid" padding="none">
        <details class="instance-card" :open="sectionOpen(filteredTrustedInstances.length, true)">
          <summary class="instance-card__summary">
            <span class="instance-card__heading">
              {{ i18n.t("instance_management_page.section.trusted") }}
              <cmz-badge
                v-if="discovery"
                :text="String(filteredTrustedInstances.length)"
                size="small"
                color="var(--sl-text-secondary)"
              />
            </span>
            <ChevronDown class="instance-card__chevron" :size="18" aria-hidden="true" />
          </summary>
          <div class="instance-card__content">
            <div
              v-for="instance in filteredTrustedInstances"
              :key="instance.id"
              class="instance-row instance-list-row"
            >
              <div class="instance-row__details">
                <h3>{{ instance.name }}</h3>
                <p>
                  {{
                    i18n.t("instance_management_page.instance_core_id", {
                      core: instanceCoreLabel(instance),
                      id: instance.id,
                    })
                  }}
                </p>
                <code>{{ instance.path }}</code>
                <p v-if="unverifiedTrustById.has(instance.id)" class="instance-warning">
                  <AlertTriangle :size="14" aria-hidden="true" />
                  {{
                    i18n.t("instance_management_page.unverified_trust", {
                      issues: unverifiedIssueTitles(instance.id),
                    })
                  }}
                </p>
              </div>
              <div class="instance-actions">
                <cmz-button
                  variant="outline"
                  size="sm"
                  :disabled="pageBusy"
                  @click="openTrustDialog(instance.id)"
                >
                  {{ i18n.t("instance_management_page.action.reinspect") }}
                </cmz-button>
                <cmz-button
                  variant="outline"
                  size="sm"
                  :disabled="pageBusy"
                  :loading="isActionBusy(`untrust:${instance.id}`)"
                  @click="untrustInstance(instance.id)"
                >
                  {{ i18n.t("instance_management_page.action.untrust") }}
                </cmz-button>
              </div>
            </div>
            <p
              v-if="discovery && filteredTrustedInstances.length === 0"
              class="instance-empty-state"
            >
              {{
                i18n.t(
                  isSearching
                    ? "instance_management_page.empty.trusted_search"
                    : "instance_management_page.empty.trusted",
                )
              }}
            </p>
          </div>
        </details>
      </cmz-card>

      <cmz-card variant="solid" padding="none">
        <details class="instance-card" :open="sectionOpen(filteredPendingInstances.length, true)">
          <summary class="instance-card__summary">
            <span class="instance-card__heading">
              {{ i18n.t("instance_management_page.section.pending") }}
              <cmz-badge
                v-if="discovery"
                :text="String(filteredPendingInstances.length)"
                size="small"
                color="var(--sl-text-secondary)"
              />
            </span>
            <ChevronDown class="instance-card__chevron" :size="18" aria-hidden="true" />
          </summary>
          <div class="instance-card__content">
            <div
              v-for="instance in filteredPendingInstances"
              :key="instance.instance_id"
              class="instance-row instance-list-row"
            >
              <div class="instance-row__details">
                <h3>{{ instance.name }}</h3>
                <p>{{ i18n.t("instance_management_page.pending_description") }}</p>
                <code>{{ instance.dir }}</code>
              </div>
              <div class="instance-actions">
                <cmz-button
                  size="sm"
                  :disabled="pageBusy"
                  @click="openTrustDialog(instance.instance_id)"
                >
                  {{ i18n.t("instance_management_page.action.trust") }}
                </cmz-button>
                <cmz-button
                  variant="outline"
                  size="sm"
                  :disabled="pageBusy"
                  :loading="isActionBusy(`ignore:${instance.dir}`)"
                  @click="ignoreDirectory(instance.dir)"
                >
                  {{ i18n.t("instance_management_page.action.ignore_directory") }}
                </cmz-button>
              </div>
            </div>
            <p
              v-if="discovery && filteredPendingInstances.length === 0"
              class="instance-empty-state"
            >
              {{
                i18n.t(
                  isSearching
                    ? "instance_management_page.empty.pending_search"
                    : "instance_management_page.empty.pending",
                )
              }}
            </p>
          </div>
        </details>
      </cmz-card>

      <cmz-card variant="solid" padding="none">
        <details class="instance-card" :open="sectionOpen(filteredExtraDirs.length, true)">
          <summary class="instance-card__summary">
            <span class="instance-card__heading">
              {{ i18n.t("instance_management_page.section.extra_dirs") }}
              <cmz-badge
                v-if="discovery"
                :text="String(extraDirs.length)"
                size="small"
                color="var(--sl-text-secondary)"
              />
            </span>
            <ChevronDown class="instance-card__chevron" :size="18" aria-hidden="true" />
          </summary>
          <div class="instance-card__content">
            <p v-if="discovery && extraDirs.length === 0">
              {{ i18n.t("instance_management_page.empty.extra_dirs") }}
            </p>
            <div
              v-for="path in filteredExtraDirs"
              :key="path"
              class="instance-row instance-extra-dir"
            >
              <code class="instance-row__details">{{ path }}</code>
              <cmz-button
                variant="outline"
                size="sm"
                :disabled="pageBusy"
                @click="removeExtraDir(path)"
              >
                {{ i18n.t("instance_management_page.action.remove_path") }}
              </cmz-button>
            </div>
            <p
              v-if="discovery && extraDirs.length && filteredExtraDirs.length === 0"
              class="instance-empty-state"
            >
              {{ i18n.t("instance_management_page.empty.extra_dirs_search") }}
            </p>
          </div>
        </details>
      </cmz-card>

      <cmz-card variant="solid" padding="none">
        <details class="instance-card" :open="sectionOpen(filteredIgnoredDirs.length, false)">
          <summary class="instance-card__summary">
            <span class="instance-card__heading">
              {{ i18n.t("instance_management_page.section.ignored") }}
              <cmz-badge
                v-if="discovery"
                :text="String(filteredIgnoredDirs.length)"
                size="small"
                color="var(--sl-text-secondary)"
              />
            </span>
            <ChevronDown class="instance-card__chevron" :size="18" aria-hidden="true" />
          </summary>
          <div class="instance-card__content">
            <div
              v-for="directory in filteredIgnoredDirs"
              :key="directory.path"
              class="instance-row instance-list-row"
            >
              <div class="instance-row__details">
                <h3>{{ directory.name }}</h3>
                <p v-if="directory.descriptionKey">{{ i18n.t(directory.descriptionKey) }}</p>
                <code>{{ directory.path }}</code>
              </div>
              <cmz-button
                variant="outline"
                size="sm"
                :disabled="pageBusy"
                :loading="isActionBusy(`unignore:${directory.path}`)"
                @click="unignoreDirectory(directory.path)"
              >
                {{ i18n.t("instance_management_page.action.unignore") }}
              </cmz-button>
            </div>
            <p v-if="discovery && filteredIgnoredDirs.length === 0" class="instance-empty-state">
              {{
                i18n.t(
                  isSearching
                    ? "instance_management_page.empty.ignored_search"
                    : "instance_management_page.empty.ignored",
                )
              }}
            </p>
          </div>
        </details>
      </cmz-card>

      <cmz-card variant="solid" padding="none">
        <details class="instance-card" :open="sectionOpen(filteredUnrecognizedDirs.length, false)">
          <summary class="instance-card__summary">
            <span class="instance-card__heading">
              {{ i18n.t("instance_management_page.section.unrecognized") }}
              <cmz-badge
                v-if="discovery"
                :text="String(filteredUnrecognizedDirs.length)"
                size="small"
                color="var(--sl-text-secondary)"
              />
            </span>
            <ChevronDown class="instance-card__chevron" :size="18" aria-hidden="true" />
          </summary>
          <div class="instance-card__content">
            <div
              v-for="directory in filteredUnrecognizedDirs"
              :key="directory.path"
              class="instance-row instance-list-row"
            >
              <div class="instance-row__details">
                <h3>{{ directory.name }}</h3>
                <p v-if="directory.reasonKey">{{ i18n.t(directory.reasonKey) }}</p>
                <code>{{ directory.path }}</code>
              </div>
              <div class="instance-actions">
                <cmz-button
                  variant="outline"
                  size="sm"
                  :disabled="pageBusy"
                  :loading="isActionBusy(`import:${directory.path}`)"
                  @click="importDirectory(directory.path)"
                >
                  {{ i18n.t("instance_management_page.action.import_server") }}
                </cmz-button>
                <cmz-button
                  variant="outline"
                  size="sm"
                  :disabled="pageBusy"
                  :loading="isActionBusy(`ignore:${directory.path}`)"
                  @click="ignoreDirectory(directory.path)"
                >
                  {{ i18n.t("instance_management_page.action.ignore_directory") }}
                </cmz-button>
              </div>
            </div>
            <p
              v-if="discovery && filteredUnrecognizedDirs.length === 0"
              class="instance-empty-state"
            >
              {{
                i18n.t(
                  isSearching
                    ? "instance_management_page.empty.unrecognized_search"
                    : "instance_management_page.empty.unrecognized",
                )
              }}
            </p>
          </div>
        </details>
      </cmz-card>
    </div>
    <cmz-modal
      :visible="showAddExtraDir"
      :title="i18n.t('instance_management_page.add_extra_dir_title')"
      width="560px"
      :close-on-overlay="!extraDirBusy && !pickingExtraDir"
      :show-close-button="!extraDirBusy && !pickingExtraDir"
      @close="closeAddExtraDir"
    >
      <form class="instance-extra-dir-form" @submit.prevent="addExtraDir">
        <label class="instance-extra-dir-label" for="instance-extra-dir-input">
          {{ i18n.t("instance_management_page.server_directory") }}
        </label>
        <div class="instance-extra-dir-field">
          <cmz-input
            id="instance-extra-dir-input"
            v-model="extraDirDraft"
            class="instance-extra-dir-input"
            :placeholder="i18n.t('instance_management_page.path_placeholder')"
            :disabled="extraDirBusy || pickingExtraDir"
            :invalid="Boolean(extraDirPathError)"
            :aria-describedby="extraDirPathError ? 'instance-extra-dir-path-error' : undefined"
            required
          />
          <cmz-button
            v-if="showDirectoryPicker"
            type="button"
            variant="solid"
            class="instance-directory-picker"
            :disabled="extraDirBusy || pickingExtraDir"
            :loading="pickingExtraDir"
            @click="pickExtraDir"
          >
            <FolderOpen :size="16" aria-hidden="true" />
            {{ i18n.t("instance_management_page.action.choose_directory") }}
          </cmz-button>
        </div>
        <p
          v-if="extraDirPathError"
          id="instance-extra-dir-path-error"
          class="instance-path-error"
          role="alert"
        >
          {{ extraDirPathError }}
        </p>
        <p v-if="addExtraDirError" class="instance-path-error" role="alert">
          {{ addExtraDirError }}
        </p>
      </form>
      <template #footer>
        <cmz-button
          variant="outline"
          :disabled="extraDirBusy || pickingExtraDir"
          @click="closeAddExtraDir"
        >
          {{ i18n.t("instance_management_page.action.cancel") }}
        </cmz-button>
        <cmz-button
          :loading="extraDirBusy"
          :disabled="pageBusy || pickingExtraDir || !extraDirPathIsAbsolute"
          @click="addExtraDir"
        >
          {{ i18n.t("instance_management_page.action.add") }}
        </cmz-button>
      </template>
    </cmz-modal>

    <!-- 信任确认对话框 -->
    <TrustInspectionDialog
      :visible="trustDialogVisible"
      :inspection="trustInspection"
      :submitting="trustSubmitting"
      :error="trustError"
      @close="closeTrustDialog"
      @retry="loadTrustInspection"
      @trust="handleTrust"
    />

    <!-- 旧版服务器配置迁移对话框 -->
    <LegacyMigrationDialog
      :visible="legacyMigrationDialogVisible"
      :status="legacyMigrationStatus"
      :report="legacyMigrationReport"
      :migrating="legacyMigrationMigrating"
      :dismissing="legacyMigrationDismissing"
      :error="legacyMigrationError"
      @close="closeLegacyMigrationDialog"
      @retry="refreshLegacyMigrationStatus"
      @migrate="handleLegacyMigration"
      @dismiss="handleLegacyMigrationDismiss"
    />
  </div>
</template>

<style scoped>
.instance-management {
  --instance-drawer-transition: 133ms cubic-bezier(0.4, 0, 0.2, 1);
}

:global([data-animation="off"] .instance-management),
:global([data-minimal="true"] .instance-management) {
  --instance-drawer-transition: 0s;
}

.instance-management p {
  margin: 0;
}

.instance-extra-dir + .instance-extra-dir {
  margin-top: var(--sl-space-sm);
}

.instance-extra-dir-form {
  display: grid;
  gap: var(--sl-space-sm);
}

.instance-management :deep(.cmz-modal-header) {
  min-height: 64px;
  box-sizing: border-box;
}

.instance-extra-dir-label {
  color: var(--sl-text-primary);
  font-size: var(--sl-font-size-sm);
  font-weight: 500;
}

.instance-extra-dir-field {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--sl-space-sm);
}

.instance-extra-dir-input {
  flex: 1 1 220px;
  min-width: 0;
}

.instance-directory-picker {
  flex: 0 0 122px;
  min-width: 122px;
  justify-content: center;
  white-space: nowrap;
}

.instance-path-error {
  color: var(--sl-error);
}

.instance-card-list {
  display: grid;
  gap: 12px;
}

.instance-management :deep(.instance-issues-card.cmz-card--solid) {
  border-color: color-mix(in srgb, var(--sl-warning) 35%, var(--sl-border));
  background: var(--sl-warning-bg);
}

.instance-management :deep(.instance-legacy-banner.cmz-card--solid) {
  border-color: color-mix(in srgb, var(--sl-warning) 35%, var(--sl-border));
  background: var(--sl-warning-bg);
}

.legacy-banner {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--sl-space-sm);
}

.legacy-banner__icon {
  display: inline-flex;
  flex-shrink: 0;
  color: var(--sl-warning);
}

.legacy-banner__body {
  display: flex;
  flex: 1 1 240px;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.legacy-banner__body h3 {
  margin: 0;
  color: var(--sl-text-primary);
  font-size: var(--sl-font-size-sm);
  font-weight: 600;
}

.legacy-banner__body p {
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-xs);
  line-height: 1.5;
  overflow-wrap: anywhere;
}

.instance-card__heading,
.instance-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.instance-issues-content {
  display: grid;
}

.instance-empty-state {
  padding: var(--sl-space-md) 0;
  color: var(--sl-text-tertiary);
  font-size: var(--sl-font-size-sm);
  text-align: center;
}

.instance-issue + .instance-issue {
  margin-top: var(--sl-space-sm);
  padding-top: var(--sl-space-sm);
  border-top: 1px solid color-mix(in srgb, var(--sl-warning) 20%, transparent);
}

.instance-warning {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  color: var(--sl-warning);
  font-size: var(--sl-font-size-xs);
  line-height: 1.5;
}

.instance-warning svg {
  flex-shrink: 0;
  margin-top: 1px;
}

.instance-list-row + .instance-list-row {
  margin-top: var(--sl-space-md);
  padding-top: var(--sl-space-md);
  border-top: 1px solid var(--sl-border-light);
}

.instance-row h3 {
  margin: 0;
  color: var(--sl-text-primary);
  font-size: var(--sl-font-size-base);
  font-weight: 600;
}

.instance-toolbar,
.instance-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

.instance-search {
  flex: 1 1 240px;
  min-width: 0;
}

.instance-search-label {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}

.instance-row__details {
  flex: 1 1 240px;
  min-width: 0;
  display: grid;
  gap: 4px;
  color: var(--sl-text-secondary);
  font-size: var(--sl-font-size-sm);
  overflow-wrap: anywhere;
}

.instance-row code {
  font-family: var(--sl-font-mono);
}

.instance-paths {
  display: grid;
  gap: 4px;
  margin: 0;
  padding-inline-start: 0;
  list-style: none;
}

.instance-card__summary {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  min-height: 48px;
  padding: 0 16px;
  color: var(--sl-text-primary);
  font-weight: 600;
  list-style: none;
  cursor: pointer;
  transition: background-color var(--sl-transition-fast);
}

.instance-card__summary::-webkit-details-marker {
  display: none;
}

.instance-card__summary:hover {
  background: var(--sl-bg-hover);
}

.instance-management :deep(.instance-issues-card) .instance-card__summary:hover {
  background: color-mix(in srgb, var(--sl-warning) 16%, var(--sl-warning-bg));
}

.instance-card__summary:focus-visible {
  outline: 2px solid var(--sl-primary);
  outline-offset: -2px;
}

.instance-card__chevron {
  flex-shrink: 0;
  color: var(--sl-text-secondary);
  transition: transform var(--instance-drawer-transition);
}

.instance-card[open] .instance-card__chevron {
  transform: rotate(180deg);
}

.instance-card__content {
  margin: 0 16px;
  padding: 12px 0 16px;
  border-top: 1px solid var(--sl-border-light);
  color: var(--sl-text-secondary);
}

@supports (interpolate-size: allow-keywords) and selector(details::details-content) {
  .instance-card::details-content {
    /* 过渡实际高度，而不是只移动内容，让后面的卡片跟着平滑移动。 */
    interpolate-size: allow-keywords;
    block-size: 0;
    overflow: clip;
    transition:
      block-size var(--instance-drawer-transition),
      content-visibility var(--instance-drawer-transition) allow-discrete;
  }

  .instance-card[open]::details-content {
    block-size: auto;
  }
}
</style>
