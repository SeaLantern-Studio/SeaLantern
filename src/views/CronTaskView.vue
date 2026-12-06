<script setup lang="ts">
import { computed, onActivated, onDeactivated, onMounted, onUnmounted, ref, watch } from "vue";
import { useToast } from "cmzya-modern-ui";
import {
  CalendarClock,
  CircleAlert,
  CircleCheck,
  Clock,
  Pencil,
  Play,
  Plus,
  RotateCcw,
  SquareTerminal,
  Trash2,
} from "lucide-vue-next";
import { useServerStore } from "@stores/serverStore";
import { i18n } from "@language";
import { cronApi, cronErrorCode, type CronTask } from "@api/cron";
import { parseExpression } from "@utils/cronSchedule";
import SLConfirmDialog from "@components/common/SLConfirmDialog.vue";
import CronTaskEditor from "@components/views/cron/CronTaskEditor.vue";
import {
  describeSchedule,
  formatDateTime,
  formatRelative,
} from "@components/views/cron/scheduleText";
import "@styles/views/CronTaskView.css";

/** 后台调度会更新执行状态，页面打开期间定期刷新。 */
const REFRESH_INTERVAL = 30_000;

const serverStore = useServerStore();
const toast = useToast();

const allTasks = ref<CronTask[]>([]);
const loading = ref(false);
const loaded = ref(false);
const runningId = ref<string | null>(null);
const togglingId = ref<string | null>(null);
const now = ref(Date.now());

/** 当前打开的编辑面板：新建显示在列表上方，编辑时原地替换对应的卡片。 */
const editor = ref<{ mode: "create" } | { mode: "edit"; id: string } | null>(null);
const isCreating = computed(() => editor.value?.mode === "create");

function isEditing(task: CronTask): boolean {
  return editor.value?.mode === "edit" && editor.value.id === task.id;
}

const deleteTarget = ref<CronTask | null>(null);
const deleting = ref(false);

const serverId = computed(() => serverStore.currentServerId || "");
const serverName = computed(
  () => serverStore.servers.find((server) => server.id === serverId.value)?.name || "",
);

/** 当前服务器的任务：启用的在前，再按下次执行时间排序。 */
const tasks = computed(() =>
  allTasks.value
    .filter((task) => task.server_id === serverId.value)
    .toSorted((a, b) => {
      if (a.enabled !== b.enabled) return a.enabled ? -1 : 1;
      const left = a.next_run_at ? Date.parse(a.next_run_at) : Number.POSITIVE_INFINITY;
      const right = b.next_run_at ? Date.parse(b.next_run_at) : Number.POSITIVE_INFINITY;
      return left - right;
    }),
);

function scheduleText(task: CronTask): string {
  return describeSchedule(parseExpression(task.cron_expression));
}

function nextRunText(task: CronTask): string {
  if (!task.enabled) return i18n.t("cron.paused");
  if (!task.next_run_at) return i18n.t("cron.not_scheduled");
  const date = new Date(task.next_run_at);
  return `${formatDateTime(date)} · ${formatRelative(date, now.value)}`;
}

function lastRunText(task: CronTask): string {
  if (!task.last_run_at) return i18n.t("cron.never_run");
  return formatRelative(new Date(task.last_run_at), now.value);
}

function errorMessage(error: unknown): string {
  const code = cronErrorCode(error);
  return code ? i18n.t(`cron.err_${code}`) : String(error);
}

async function loadTasks(options: { silent?: boolean } = {}) {
  if (!options.silent) loading.value = true;
  try {
    allTasks.value = await cronApi.list();
    now.value = Date.now();
  } catch (error) {
    if (!options.silent) toast.error(`${i18n.t("cron.load_failed")}：${errorMessage(error)}`);
  } finally {
    loading.value = false;
    loaded.value = true;
  }
}

function replaceTask(task: CronTask) {
  const index = allTasks.value.findIndex((item) => item.id === task.id);
  if (index >= 0) allTasks.value.splice(index, 1, task);
  else allTasks.value.push(task);
}

function openCreate() {
  editor.value = { mode: "create" };
}

function openEdit(task: CronTask) {
  editor.value = { mode: "edit", id: task.id };
}

function closeEditor() {
  editor.value = null;
}

function onSaved(task: CronTask) {
  replaceTask(task);
  closeEditor();
}

async function toggleEnabled(task: CronTask, enabled: boolean) {
  togglingId.value = task.id;
  try {
    replaceTask(await cronApi.setEnabled(task.id, enabled));
    toast.success(i18n.t(enabled ? "cron.enabled_on" : "cron.enabled_off", { name: task.name }));
  } catch (error) {
    toast.error(`${i18n.t("cron.toggle_failed")}：${errorMessage(error)}`);
  } finally {
    togglingId.value = null;
  }
}

async function runNow(task: CronTask) {
  runningId.value = task.id;
  try {
    const run = await cronApi.run(task.id);
    if (run.succeeded) toast.success(i18n.t("cron.run_success", { name: task.name }));
    else toast.error(i18n.t("cron.run_failed", { name: task.name, error: run.error ?? "" }));
  } catch (error) {
    toast.error(i18n.t("cron.run_failed", { name: task.name, error: errorMessage(error) }));
  } finally {
    runningId.value = null;
    // 执行失败时后端也会写回上次执行时间和错误。
    await loadTasks({ silent: true });
  }
}

async function confirmDelete() {
  const task = deleteTarget.value;
  if (!task) return;
  deleting.value = true;
  try {
    await cronApi.delete(task.id);
    allTasks.value = allTasks.value.filter((item) => item.id !== task.id);
    toast.success(i18n.t("cron.delete_success", { name: task.name }));
    deleteTarget.value = null;
  } catch (error) {
    toast.error(`${i18n.t("cron.delete_failed")}：${errorMessage(error)}`);
  } finally {
    deleting.value = false;
  }
}

let timer: ReturnType<typeof setInterval> | null = null;

function startRefresh() {
  stopRefresh();
  timer = setInterval(() => loadTasks({ silent: true }), REFRESH_INTERVAL);
}

function stopRefresh() {
  if (timer) clearInterval(timer);
  timer = null;
}

onMounted(async () => {
  try {
    await serverStore.refreshList();
  } catch (error) {
    if (import.meta.env.DEV) console.warn("Failed to load servers:", error);
  }
  if (!serverStore.currentServerId && serverStore.servers.length > 0) {
    serverStore.setCurrentServer(serverStore.servers[0].id);
  }
  await loadTasks();
  startRefresh();
});

onActivated(() => {
  if (loaded.value) loadTasks({ silent: true });
  startRefresh();
});
onDeactivated(stopRefresh);
onUnmounted(stopRefresh);

watch(serverId, closeEditor);
</script>

<template>
  <div class="cron-view animate-stagger-in">
    <header class="cron-header">
      <div class="cron-header-text">
        <h1 class="cron-title">
          {{ i18n.t("cron.title") }}
          <span v-if="serverName" class="cron-server-name">{{ serverName }}</span>
        </h1>
        <p class="cron-subtitle">{{ i18n.t("cron.subtitle") }}</p>
      </div>
      <cmz-button v-if="serverId && tasks.length > 0 && !isCreating" @click="openCreate">
        <Plus :size="16" />
        {{ i18n.t("cron.create") }}
      </cmz-button>
    </header>

    <CronTaskEditor
      v-if="serverId && isCreating"
      :server-id="serverId"
      :task="null"
      @close="closeEditor"
      @saved="onSaved"
    />

    <div v-if="!serverId" class="cron-empty">
      <div class="cron-empty-icon"><CalendarClock :size="28" /></div>
      <div class="cron-empty-title">{{ i18n.t("cron.no_server") }}</div>
    </div>

    <div v-else-if="loading && !loaded" class="cron-loading">
      <cmz-spinner size="md" />
    </div>

    <div v-else-if="tasks.length === 0 && !isCreating" class="cron-empty">
      <div class="cron-empty-icon"><CalendarClock :size="28" /></div>
      <div class="cron-empty-title">{{ i18n.t("cron.empty_title") }}</div>
      <div class="cron-empty-desc">{{ i18n.t("cron.empty_desc") }}</div>
      <cmz-button @click="openCreate">
        <Plus :size="16" />
        {{ i18n.t("cron.create") }}
      </cmz-button>
    </div>

    <ul v-else class="cron-list">
      <template v-for="task in tasks" :key="task.id">
        <li v-if="isEditing(task)">
          <CronTaskEditor
            :server-id="serverId"
            :task="task"
            @close="closeEditor"
            @saved="onSaved"
          />
        </li>
        <li v-else class="cron-card" :class="{ 'is-paused': !task.enabled }">
          <div class="cron-card-icon" :class="`is-${task.action.kind}`">
            <RotateCcw v-if="task.action.kind === 'restart'" :size="18" />
            <SquareTerminal v-else :size="18" />
          </div>

          <div class="cron-card-main">
            <div class="cron-card-title-row">
              <span class="cron-card-name">{{ task.name }}</span>
              <span class="cron-card-action">
                {{
                  i18n.t(
                    task.action.kind === "restart" ? "cron.action_restart" : "cron.action_command",
                  )
                }}
              </span>
            </div>
            <div class="cron-card-schedule">{{ scheduleText(task) }}</div>
            <code v-if="task.action.kind === 'command'" class="cron-card-command">
              &gt; {{ task.action.command }}
            </code>

            <div class="cron-card-meta">
              <span class="cron-chip" :class="{ 'is-muted': !task.enabled }">
                <Clock :size="12" />
                <span class="cron-chip-label">{{ i18n.t("cron.next_run") }}</span>
                {{ nextRunText(task) }}
              </span>

              <cmz-tooltip v-if="task.last_error" :content="task.last_error">
                <span class="cron-chip is-error">
                  <CircleAlert :size="12" />
                  <span class="cron-chip-label">{{ i18n.t("cron.last_failed") }}</span>
                  {{ lastRunText(task) }}
                </span>
              </cmz-tooltip>
              <span v-else-if="task.last_run_at" class="cron-chip is-success">
                <CircleCheck :size="12" />
                <span class="cron-chip-label">{{ i18n.t("cron.last_succeeded") }}</span>
                {{ lastRunText(task) }}
              </span>
              <span v-else class="cron-chip is-muted">
                <span class="cron-chip-label">{{ i18n.t("cron.last_run") }}</span>
                {{ i18n.t("cron.never_run") }}
              </span>
            </div>
          </div>

          <div class="cron-card-side">
            <cmz-switch
              :model-value="task.enabled"
              :disabled="togglingId === task.id"
              :aria-label="task.name"
              @update:model-value="(v: boolean) => toggleEnabled(task, v)"
            />
            <div class="cron-card-actions">
              <cmz-tooltip :content="i18n.t('cron.run_now')">
                <cmz-button
                  variant="ghost"
                  size="sm"
                  icon-only
                  :loading="runningId === task.id"
                  :disabled="runningId !== null"
                  :aria-label="i18n.t('cron.run_now')"
                  @click="runNow(task)"
                >
                  <Play :size="15" />
                </cmz-button>
              </cmz-tooltip>
              <cmz-tooltip :content="i18n.t('cron.edit')">
                <cmz-button
                  variant="ghost"
                  size="sm"
                  icon-only
                  :aria-label="i18n.t('cron.edit')"
                  @click="openEdit(task)"
                >
                  <Pencil :size="15" />
                </cmz-button>
              </cmz-tooltip>
              <cmz-tooltip :content="i18n.t('cron.delete')">
                <cmz-button
                  variant="ghost"
                  size="sm"
                  icon-only
                  class="cron-delete-btn"
                  :aria-label="i18n.t('cron.delete')"
                  @click="deleteTarget = task"
                >
                  <Trash2 :size="15" />
                </cmz-button>
              </cmz-tooltip>
            </div>
          </div>
        </li>
      </template>
    </ul>

    <SLConfirmDialog
      :visible="deleteTarget !== null"
      :title="i18n.t('cron.delete_title')"
      :message="i18n.t('cron.delete_message', { name: deleteTarget?.name ?? '' })"
      :confirm-text="i18n.t('cron.delete')"
      :loading="deleting"
      dangerous
      @confirm="confirmDelete"
      @cancel="deleteTarget = null"
      @close="deleteTarget = null"
    />
  </div>
</template>
