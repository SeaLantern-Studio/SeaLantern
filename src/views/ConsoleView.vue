<script setup lang="ts">
import {
  ref,
  onMounted,
  onUnmounted,
  onActivated,
  onDeactivated,
  nextTick,
  computed,
  watch,
  reactive,
  shallowRef,
} from "vue";
import {
  ChevronDown,
  Download,
  LoaderCircle,
  OctagonX,
  Play,
  Power,
  Share2,
  Square,
  Trash2,
  WandSparkles,
  Zap,
} from "lucide-vue-next";
import { useToast } from "cmzya-modern-ui";
import SLConfirmDialog from "@components/common/SLConfirmDialog.vue";
import SLMenu from "@components/common/SLMenu.vue";
import SLPopover from "@components/common/SLPopover.vue";
import SLTooltip from "@components/common/SLTooltip.vue";
import CommandModal from "@components/console/CommandModal.vue";
import ConsoleLogFilter from "@components/console/ConsoleLogFilter.vue";
import ConsoleOutput from "@components/console/ConsoleOutput.vue";
import ConsoleResources from "@components/console/ConsoleResources.vue";
import ConsoleSearch from "@components/console/ConsoleSearch.vue";
import ConsoleSettingsMenu from "@components/console/ConsoleSettingsMenu.vue";
import { LogFeed } from "@components/console/logFeed";
import { emptyFilter, toQuery } from "@components/console/logFilter";
import type { ConsoleLine } from "@components/console/logLine";
import { useLogSearch } from "@components/console/useLogSearch";
import { useServerStore } from "@stores/serverStore";
import { serverApi } from "@api/server";
import { settingsApi, type ConsoleLogStyle, type PartialSettings } from "@api/settings";
import { systemApi } from "@api/system";
import { shareLogs } from "@api/logging";
import {
  serverSystemInfo,
  systemInfo,
  resetStatsHistory,
  startThemeObserver,
  stopThemeObserver,
} from "@utils/statsUtils";
import { i18n } from "@language";
import { useLoading } from "@composables/useAsync";
import { useResourceWatch } from "@composables/useResourceWatch";
import {
  dispatchSettingsUpdate,
  SETTINGS_UPDATE_EVENT,
  useSettingsStore,
  type SettingsUpdateEvent,
} from "@stores/settingsStore";
import { handleError } from "@utils/errorHandler";
import type { UnlistenFn } from "@tauri-apps/api/event";

const serverStore = useServerStore();
const settingsStore = useSettingsStore();
const toast = useToast();

const commandInput = ref("");
const consoleOutputRef = ref<InstanceType<typeof ConsoleOutput> | null>(null);
const userScrolledUp = ref(false);
const commandHistory = ref<string[]>([]);
const historyIndex = ref(-1);
const consoleFontSize = ref(13);
const consoleFontFamily = ref("");
const consoleLetterSpacing = ref(0);
const maxLogLines = ref(5000);
const showLineNumber = ref(false);
const resourceAlerts = ref({ cpu: 80, memory: 95, disk: 90 });
const logStyle = ref<ConsoleLogStyle>("tags");
/** 日志美化按钮每点一下加强一级，到标签后回到关闭。 */
const NEXT_LOG_STYLE: Record<ConsoleLogStyle, ConsoleLogStyle> = {
  raw: "colored",
  colored: "tags",
  tags: "raw",
};
const logStyleText = computed(
  () =>
    ({
      tags: i18n.t("console.log_style_tags"),
      colored: i18n.t("console.log_style_colored"),
      raw: i18n.t("console.log_style_raw"),
    })[logStyle.value],
);
const { loading: startLoading, start: startStartLoading, stop: stopStartLoading } = useLoading();
const { loading: stopLoading, start: startStopLoading, stop: stopStopLoading } = useLoading();
const {
  loading: forceStopLoading,
  start: startForceStopLoading,
  stop: stopForceStopLoading,
} = useLoading();
const {
  loading: downloadLoading,
  start: startDownloadLoading,
  stop: stopDownloadLoading,
} = useLoading();
const { loading: shareLoading, start: startShareLoading, stop: stopShareLoading } = useLoading();
let unlistenLogLine: UnlistenFn | null = null;
let statusTimer: ReturnType<typeof setInterval> | null = null;
const STATUS_POLL_INTERVAL_MS = 3000;
// 页面隐藏时暂停轮询,避免后台无意义 IPC 开销
let isPageVisible = true;

// 行对象只读不改,每次更新替换整个数组,用 shallowRef 避免深度代理
const logLines = shallowRef<ConsoleLine[]>([]);
const logFilter = ref(emptyFilter());
const isFiltering = computed(() => toQuery(logFilter.value) !== undefined);
const logFeed = new LogFeed({
  fetch: (sid, since, limit, query) => serverApi.getLogs(sid, since, limit, query),
  query: () => toQuery(logFilter.value),
  limit: () => maxLogLines.value,
  onChange: (lines) => (logLines.value = lines),
  emptyNote: () => (isFiltering.value ? "" : i18n.t("console.no_logs_yet")),
  failedNote: () => i18n.t("console.logs_load_failed"),
});

/** “最近一小时”“今天”的起点会往后移，隔一会儿去掉过了时间的行。 */
const FILTER_REFRESH_MS = 10_000;
let filterTimer: ReturnType<typeof setInterval> | null = null;

function stopFilterTimer() {
  if (filterTimer !== null) clearInterval(filterTimer);
  filterTimer = null;
}

watch(logFilter, async (filter) => {
  stopFilterTimer();
  if (filter.time !== "any" && filter.time !== "custom") {
    filterTimer = setInterval(() => {
      const from = toQuery(logFilter.value)?.from;
      if (from !== undefined) logFeed.dropBefore(from);
    }, FILTER_REFRESH_MS);
  }
  if (!serverId.value) return;
  await logFeed.load(serverId.value);
  nextTick(() => doScroll());
});

const search = reactive(useLogSearch(logLines, (id) => consoleOutputRef.value?.revealLine(id)));
const searchRef = ref<InstanceType<typeof ConsoleSearch> | null>(null);

function handleSearchShortcut(event: KeyboardEvent) {
  if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return;
  if (event.key.toLowerCase() !== "f" || !searchRef.value) return;
  event.preventDefault();
  searchRef.value.focus();
}

const forceStopConfirmVisible = ref(false);
const pendingForceStopServerId = ref("");

const showCommandModal = ref(false);
const commandModalTitle = ref("");
const editingCommand = ref<import("@type/server").ServerCommand | null>(null);
const commandName = ref("");
const commandText = ref("");
const commandLoading = ref(false);

const quickCommandsOpen = ref(false);
const quickCommandGroups = computed(() => [
  [
    { label: i18n.t("common.command_day"), cmd: "time set day" },
    { label: i18n.t("common.command_night"), cmd: "time set night" },
    { label: i18n.t("common.command_clear"), cmd: "weather clear" },
    { label: i18n.t("common.command_rain"), cmd: "weather rain" },
  ],
  [
    { label: i18n.t("common.command_save"), cmd: "save-all" },
    { label: i18n.t("common.command_list"), cmd: "list" },
    { label: "TPS", cmd: "tps" },
  ],
  [
    { label: i18n.t("common.command_keep_inventory_on"), cmd: "gamerule keepInventory true" },
    { label: i18n.t("common.command_keep_inventory_off"), cmd: "gamerule keepInventory false" },
    { label: i18n.t("common.command_mob_griefing_on"), cmd: "gamerule mobGriefing true" },
    { label: i18n.t("common.command_mob_griefing_off"), cmd: "gamerule mobGriefing false" },
  ],
]);

/** 服务器在运行就直接发送，否则填进输入框，等用户自己发送。 */
function runQuickCommand(cmd: string) {
  quickCommandsOpen.value = false;
  if (isRunning.value) void sendCommand(cmd);
  else consoleOutputRef.value?.fillCommand(cmd);
}

// 命令补全 MD（Minecraft 原版常用命令）
const commandCompletionsMd = `
advancement
  grant
    <targets>
      everything
      only
        <advancement>
          <criterion>
      from
        <advancement>
      until
        <advancement>
      through
        <advancement>
  revoke
    <targets>
      everything
      only
        <advancement>
          <criterion>
      from
        <advancement>
      until
        <advancement>
      through
        <advancement>
attribute
  <target>
    <attribute>
      get
        <scale>
      base
        get
          <scale>
        set
          <value>
      modifier
        add
          <id> <name> <value> <operation>
        remove
          <id>
        get
          <id>
            <scale>
ban
  <targets>
    <reason>
ban-ip
  <target>
    <reason>
banlist
  ips
  players
bossbar
  add
    <id> <name>
  get
    <id>
      max
      players
      value
      visible
      name
      color
      style
  list
  remove
    <id>
  set
    <id>
      color
        <color>
      max
        <max>
      name
        <name>
      players
        <players>
      style
        <style>
      value
        <value>
      visible
        <visible>
clear
  <targets>
    <item>
      <max_count>
clone
  <begin> <end> <destination>
    replace
    masked
    filtered
      <block>
        force
        move
        normal
data
  get
    block <targetPos> <path> <scale>
    entity <target> <path> <scale>
    storage <source> <path> <scale>
  merge
    block <targetPos> <nbt>
    entity <target> <nbt>
    storage <target> <nbt>
  modify
    block <targetPos> <path> append <value>
    block <targetPos> <path> insert <index> <value>
    block <targetPos> <path> merge <value>
    block <targetPos> <path> prepend <value>
    block <targetPos> <path> set <value>
    block <targetPos> <path> remove
    entity <target> <path> append <value>
    entity <target> <path> insert <index> <value>
    entity <target> <path> merge <value>
    entity <target> <path> prepend <value>
    entity <target> <path> set <value>
    entity <target> <path> remove
    storage <target> <path> append <value>
    storage <target> <path> insert <index> <value>
    storage <target> <path> merge <value>
    storage <target> <path> prepend <value>
    storage <target> <path> set <value>
    storage <target> <path> remove
  remove
    block <targetPos> <path>
    entity <target> <path>
    storage <target> <path>
datapack
  list
    available
    enabled
  enable
    <name>
      after <existing>
      before <existing>
      last
      first
  disable
    <name>
debug
  start
  stop
  function
    <name>
  report
  clear
defaultgamemode
  survival
  creative
  adventure
  spectator
deop
  <players>
difficulty
  peaceful
  easy
  normal
  hard
effect
  clear
    <targets>
  give
    <targets> <effect>
      <seconds>
        <amplifier>
          <hideParticles>
enchant
  <targets> <enchantment>
    <level>
execute
  align <axes>
  anchored eyes
  anchored feet
  as <targets>
  at <targets>
  facing entity <entity>
  facing <pos>
  in <dimension>
  positioned <pos>
  rotated <rot>
  if block <pos> <block>
  if blocks <start> <end> <destination> all
  if blocks <start> <end> <destination> masked
  if entity <targets>
  if predicate <predicate>
  if score <target> <targetObjective> <=> <source> <sourceObjective>
  if score <target> <targetObjective> matches <range>
  unless block <pos> <block>
  unless blocks <start> <end> <destination> all
  unless blocks <start> <end> <destination> masked
  unless entity <targets>
  unless predicate <predicate>
  unless score <target> <targetObjective> <=> <source> <sourceObjective>
  unless score <target> <targetObjective> matches <range>
  run <command>
experience
  add <targets> <amount>
    points
    levels
  set <targets> <amount>
    points
    levels
  query <targets>
    points
    levels
fill
  <from> <to> <block>
    destroy
    hollow
    keep
    outline
    replace
      <filter>
fillbiome
  <from> <to> <biome>
forceload
  add
    <from>
      <to>
  remove
    <from>
      <to>
    all
  query
    <pos>
function
  <name>
gamemode
  survival
    <player>
  creative
    <player>
  adventure
    <player>
  spectator
    <player>
gamerule
  announceAdvancements
    true
    false
  commandBlockOutput
    true
    false
  disableElytraMovementCheck
    true
    false
  disableRaids
    true
    false
  doDaylightCycle
    true
    false
  doEntityDrops
    true
    false
  doFireTick
    true
    false
  doImmediateRespawn
    true
    false
  doInsomnia
    true
    false
  doLimitedCrafting
    true
    false
  doMobLoot
    true
    false
  doMobSpawning
    true
    false
  doPatrolSpawning
    true
    false
  doTileDrops
    true
    false
  doTraderSpawning
    true
    false
  doWeatherCycle
    true
    false
  doVinesSpread
    true
    false
  doWardenSpawning
    true
    false
  drowningDamage
    true
    false
  fallDamage
    true
    false
  fireDamage
    true
    false
  freezeDamage
    true
    false
  keepInventory
    true
    false
  logAdminCommands
    true
    false
  maxCommandChainLength
    <value>
  maxEntityCramming
    <value>
  mobGriefing
    true
    false
  naturalRegeneration
    true
    false
  playersSleepingPercentage
    <value>
  randomTickSpeed
    <value>
  reducedDebugInfo
    true
    false
  sendCommandFeedback
    true
    false
  showDeathMessages
    true
    false
  spawnRadius
    <value>
  spectatorsGenerateChunks
    true
    false
give
  <targets> <item>
    <count>
help
  <command>
item
  replace
    entity <targets> <slot> <item>
      <count>
    block <pos> <slot> <item>
      <count>
  modify
    entity <targets> <slot> <modifier>
    block <pos> <slot> <modifier>
jfr
  start
  stop
kick
  <targets>
    <reason>
kill
  <targets>
list
  uuids
locate
  biome <biome>
  structure <structure>
  poi <poi_type>
loot
  give <targets> <loot_table>
  fish <loot_table> <pos> <tool>
  kill <targets>
  mine <pos> <tool>
  insert <targetPos> <loot_table>
  replace entity <targets> <slot> <loot_table>
  replace block <pos> <slot> <loot_table>
me
  <action>
msg
  <target>
    <message>
particle
  <name> <pos>
    <delta_x> <delta_y> <delta_z> <speed> <count>
      force
      normal
      <viewers>
playsound
  <sound>
    master
    music
    record
    weather
    block
    hostile
    neutral
    player
    ambient
    voice
    <targets>
      <pos>
        <volume>
          <pitch>
            <minimum_volume>
publish
  <port>
recipe
  give
    <targets> <recipe>
  take
    <targets> <recipe>
reload
ride
  <target>
    mount
      <vehicle>
    dismount
    spawn_ride
      <entity>
say
  <message>
schedule
  function <function> <time>
    append
    replace
  clear
    <function>
scoreboard
  objectives
    list
    add <name> <criteria>
      <display_name>
    remove <name>
    setdisplay <slot> <objective>
    modify <name> displayname <name>
    modify <name> rendertype <type>
  players
    list
      <target>
    set <target> <objective> <score>
    add <target> <objective> <score>
    remove <target> <objective> <score>
    reset <target>
      <objective>
    enable <target> <trigger>
    operation <target> <targetObjective> <operation> <source> <sourceObjective>
  teams
    list
      <team>
    add <team>
      <display_name>
    remove <team>
    empty <team>
    join <team> <members>
    leave <members>
    modify <team>
      displayname <name>
      color <color>
      friendlyfire <allowed>
      seeFriendlyInvisibles <visible>
      nametagVisibility <visibility>
      deathMessageVisibility <visibility>
      collisionRule <rule>
      prefix <prefix>
      suffix <suffix>
      seeFriendlyInvisibles <enabled>
seed
setblock
  <pos> <block>
    destroy
    keep
    replace
setworldspawn
  <pos>
    <angle>
spawnpoint
  <targets>
    <pos>
      <angle>
spectate
  <target>
    <player>
spreadplayers
  <center> <spread_distance> <max_range> <max_teams>
    <teams>
      <respect_teams>
stop
stopsound
  <targets>
    *
    master
    music
    record
    weather
    block
    hostile
    neutral
    player
    ambient
    voice
    <sound>
summon
  <entity>
    <pos>
      <nbt>
tag
  <targets>
    add <name>
    remove <name>
    list
team
  list
    <team>
  add <team>
    <display_name>
  remove <team>
  empty <team>
  join <team> <members>
  leave <members>
  modify <team>
    displayname <name>
    color <color>
    friendlyfire <allowed>
    seeFriendlyInvisibles <visible>
    nametagVisibility <visibility>
    deathMessageVisibility <visibility>
    collisionRule <rule>
    prefix <prefix>
    suffix <suffix>
teammsg
  <message>
teleport
  <destination>
  <targets> <destination>
  <targets> <x> <y> <z>
    <yaw> <pitch>
tell
  <target>
    <message>
tellraw
  <targets>
    <message>
time
  set
    day
    night
    midnight
    noon
    <time>
  add
    <time>
  query
    daytime
    gametime
    day
title
  <targets>
    title <title>
    subtitle <subtitle>
    actionbar <actionbar>
    times <fadeIn> <stay> <fadeOut>
    clear
    reset
tm
  <message>
tp
  <destination>
  <targets> <destination>
  <targets> <x> <y> <z>
trigger
  <objective>
    <value>
    add <value>
weather
  clear
    <duration>
  rain
    <duration>
  thunder
    <duration>
w
  <target>
    <message>
whitelist
  on
  off
  list
  add <players>
  remove <players>
  reload
worldborder
  add <distance>
    <time>
  set <distance>
    <time>
  center <pos>
  damage
    buffer <distance>
    amount <damage_per_block>
  warning
    distance <distance>
    time <time>
  get
xp
  add <targets> <amount>
    points
    levels
  set <targets> <amount>
    points
    levels
  query <targets>
    points
    levels
save-all
  flush
save-on
save-off
stop
restart
list
tps
help
`;

const serverId = computed(() => serverStore.currentServerId || "");
const currentServer = computed(
  () => serverStore.servers.find((server) => server.id === serverId.value) || null,
);
useResourceWatch(() => serverId.value || null);
/** 切换服务器后，新的还没取到时不拿上一台的顶替。 */
const serverUsage = computed(() =>
  serverSystemInfo.value?.server_id === serverId.value ? serverSystemInfo.value : null,
);

const serverStatus = computed(() => serverStore.statuses[serverId.value]?.status || "Stopped");

const isRunning = computed(() => serverStatus.value === "Running");
/** 进程还在，包括启动中、停止中。这期间要一直刷新状态，否则会停在过渡状态上。 */
const isActive = computed(() => serverStatus.value !== "Stopped");
const isStopping = computed(() => serverStatus.value === "Stopping");
const isStarting = computed(() => serverStatus.value === "Starting");

/** 本页发起的操作还没完成。后端同一台服务器的操作要排队，这时再点也得等它结束。 */
const powerPending = computed(
  () => startLoading.value || stopLoading.value || forceStopLoading.value,
);

const powerText = computed(() => {
  if (stopLoading.value || forceStopLoading.value || isStopping.value) {
    return i18n.t("console.stopping");
  }
  if (startLoading.value || isStarting.value) return i18n.t("console.starting");
  return i18n.t(isRunning.value ? "home.stop" : "home.start");
});

/** 启动中、停止中也能打开，服务器卡在这两个状态时还可以强制关停。 */
const stopMenuItems = computed(() => [
  {
    id: "normal",
    label: i18n.t("console.normal_stop"),
    icon: Power,
    disabled: !isRunning.value,
  },
  { id: "force", label: i18n.t("console.force_stop"), icon: OctagonX, danger: true },
]);

function handleStopMenu(item: { id: string | number }) {
  if (item.id === "force") handleForceStop();
  else void handleStop();
}

// 点快捷指令是发送还是填入取决于是否在运行，状态变了就收起面板，免得本想填入却发了出去
watch(isRunning, () => {
  quickCommandsOpen.value = false;
});

async function refreshServerStatus() {
  const sid = serverId.value;
  if (sid) await serverStore.refreshStatus(sid);
}

function startStatusPolling() {
  stopStatusPolling();
  void refreshServerStatus();
  statusTimer = setInterval(() => {
    if (!isPageVisible) return;
    void refreshServerStatus();
  }, STATUS_POLL_INTERVAL_MS);
}

function stopStatusPolling() {
  if (statusTimer) {
    clearInterval(statusTimer);
    statusTimer = null;
  }
}

function handleVisibilityChange() {
  const visible = document.visibilityState === "visible";
  if (visible === isPageVisible) return;
  isPageVisible = visible;
  if (visible) {
    if (isActive.value) startStatusPolling();
  } else {
    stopStatusPolling();
  }
}

onMounted(async () => {
  await loadConsoleSettings();
  startThemeObserver();
  window.addEventListener(SETTINGS_UPDATE_EVENT, handleSettingsUpdate as EventListener);

  try {
    await serverStore.refreshList();
  } catch (e) {
    console.warn("Failed to load servers:", e);
  }
  if (!serverStore.currentServerId && serverStore.servers.length > 0) {
    serverStore.setCurrentServer(serverStore.servers[0].id);
  }
  if (serverId.value) {
    await serverStore.refreshStatus(serverId.value);
    await logFeed.sync(serverId.value);
    if (isActive.value) startStatusPolling();
  }
  unlistenLogLine = await serverApi.onLogLine(({ instance_id, line }) => {
    logFeed.receive(instance_id, line);
  });
  nextTick(() => doScroll());
});

onUnmounted(() => {
  stopFilterTimer();
  window.removeEventListener(SETTINGS_UPDATE_EVENT, handleSettingsUpdate as EventListener);
  stopThemeObserver();
  stopStatusPolling();
  if (unlistenLogLine) {
    unlistenLogLine();
    unlistenLogLine = null;
  }
});

onActivated(async () => {
  await loadConsoleSettings();
  startThemeObserver();
  if (isActive.value) startStatusPolling();
  document.addEventListener("visibilitychange", handleVisibilityChange);
  window.addEventListener("keydown", handleSearchShortcut);
  // 重新激活时重新加载当前服务器日志（可能在其它页面已启动服务器）
  const sid = serverId.value;
  if (sid) {
    await logFeed.sync(sid);
    nextTick(() => doScroll());
  }
});

// keep-alive 缓存时 onUnmounted 不会触发,需在 onDeactivated 中暂停资源
// (unlistenLogLine 与 SETTINGS_UPDATE_EVENT 监听保留,切回时仍可用)
onDeactivated(() => {
  stopThemeObserver();
  stopStatusPolling();
  document.removeEventListener("visibilitychange", handleVisibilityChange);
  window.removeEventListener("keydown", handleSearchShortcut);
});

watch(
  () => serverId.value,
  async (sid) => {
    resetStatsHistory();
    stopStatusPolling();
    if (!sid) return;
    await serverStore.refreshStatus(sid);
    await logFeed.sync(sid);
    userScrolledUp.value = false;
    if (isActive.value) startStatusPolling();
    nextTick(() => doScroll());
  },
);

// 服务器启动、停止时启停轮询,停止后不再消耗 CPU/IO
watch(isActive, (active) => {
  if (active) {
    startStatusPolling();
  } else {
    stopStatusPolling();
  }
});

async function loadConsoleSettings() {
  try {
    const settings = await settingsApi.get();
    applyConsoleSettings(settings);
  } catch (e) {
    console.error("Failed to load settings:", e);
  }
}

function applyConsoleSettings(settings: PartialSettings) {
  consoleFontSize.value = settings.console_font_size ?? consoleFontSize.value;
  consoleFontFamily.value = settings.console_font_family ?? consoleFontFamily.value;
  consoleLetterSpacing.value = settings.console_letter_spacing ?? consoleLetterSpacing.value;
  maxLogLines.value = Math.max(100, settings.max_log_lines ?? maxLogLines.value);
  logStyle.value = settings.console_log_style ?? logStyle.value;
  showLineNumber.value = settings.console_show_line_number ?? showLineNumber.value;
  resourceAlerts.value = {
    cpu: settings.resource_alert_cpu ?? resourceAlerts.value.cpu,
    memory: settings.resource_alert_memory ?? resourceAlerts.value.memory,
    disk: settings.resource_alert_disk ?? resourceAlerts.value.disk,
  };
}

function handleSettingsUpdate(event: CustomEvent<SettingsUpdateEvent>) {
  // 还没保存的改动以界面上的为准,拖动滑块时不会被上一次保存的结果拉回去
  applyConsoleSettings({ ...event.detail.settings, ...unsavedSettings });
}

const SETTINGS_SAVE_DELAY_MS = 300;
let unsavedSettings: PartialSettings = {};
let settingsSaveTimer: ReturnType<typeof setTimeout> | null = null;

/** 在控制台页改设置:界面马上生效,停下来后再保存。 */
function changeConsoleSettings(partial: PartialSettings) {
  unsavedSettings = { ...unsavedSettings, ...partial };
  applyConsoleSettings(partial);
  // 日志行数变了,按新的行数重新读一遍
  if (partial.max_log_lines !== undefined && serverId.value) void logFeed.load(serverId.value);
  if (settingsSaveTimer != null) clearTimeout(settingsSaveTimer);
  settingsSaveTimer = setTimeout(() => void saveConsoleSettings(), SETTINGS_SAVE_DELAY_MS);
}

async function saveConsoleSettings() {
  settingsSaveTimer = null;
  const partial = unsavedSettings;
  unsavedSettings = {};
  try {
    const changedGroups = await settingsStore.updatePartial(partial);
    dispatchSettingsUpdate(changedGroups, settingsStore.settings);
  } catch (e) {
    toast.error(handleError(e));
    await loadConsoleSettings();
  }
}

/**
 * 操作失败的原因由后端写进控制台日志。日志里没有的才弹出提示：
 * 实例不存在，或者请求没有到达对应的服务（这时错误不是后端的错误码）。
 */
function showUnloggedError(error: unknown) {
  const logged =
    typeof error === "string" && /^[a-z_]+$/.test(error) && error !== "instance_not_found";
  if (!logged) toast.error(handleError(error));
}

function rememberCommand(command: string) {
  commandHistory.value.push(command);
  if (commandHistory.value.length > 500) {
    commandHistory.value.splice(0, commandHistory.value.length - 500);
  }
}

/** 被快捷指令覆盖的内容；刚从历史里翻出来的最后一条不重复记。 */
function rememberOverwritten(text: string) {
  if (commandHistory.value.at(-1) !== text) rememberCommand(text);
}

async function sendCommand(cmd?: string) {
  const command = (cmd || commandInput.value).trim();
  const sid = serverId.value;
  if (!command || !sid) return;
  rememberCommand(command);
  historyIndex.value = -1;
  try {
    await serverApi.sendCommand(sid, command);
    commandInput.value = "";
  } catch (e) {
    showUnloggedError(e);
  }
  userScrolledUp.value = false;
  doScroll();
}

function doScroll() {
  consoleOutputRef.value?.doScroll();
}

async function handleStart() {
  const sid = serverId.value;
  if (!sid) return;
  startStartLoading();
  try {
    await serverApi.start(sid);
    // 启动后重新拉取日志（可能在启动瞬间已有初始日志写入）
    await logFeed.sync(sid);
    nextTick(() => doScroll());
  } catch (e) {
    showUnloggedError(e);
  } finally {
    await refreshServerStatus();
    stopStartLoading();
  }
}

async function handleStop() {
  const sid = serverId.value;
  if (!sid) return;
  startStopLoading();
  try {
    await serverApi.stop(sid);
  } catch (e) {
    showUnloggedError(e);
  } finally {
    await refreshServerStatus();
    stopStopLoading();
  }
}

function handleForceStop() {
  const sid = serverId.value;
  if (!sid || forceStopLoading.value) return;

  pendingForceStopServerId.value = sid;
  forceStopConfirmVisible.value = true;
}

function handleForceStopCancel() {
  forceStopConfirmVisible.value = false;
  pendingForceStopServerId.value = "";
}

async function confirmForceStop() {
  const sid = pendingForceStopServerId.value;
  if (!sid || forceStopLoading.value) {
    handleForceStopCancel();
    return;
  }

  startForceStopLoading();
  try {
    await serverApi.forceStop(sid);
  } catch (e) {
    showUnloggedError(e);
  } finally {
    await refreshServerStatus();
    stopForceStopLoading();
    handleForceStopCancel();
  }
}

async function downloadLogs() {
  const content = logFeed.text();
  if (!content.trim()) {
    toast.info(i18n.t("console.download_log_empty"));
    return;
  }
  startDownloadLoading();
  try {
    const fileName = `console-${serverId.value || "server"}.log`;
    if (await systemApi.saveTextFile(fileName, content)) {
      toast.success(i18n.t("console.download_log_saved"));
    }
  } catch (e) {
    toast.error(i18n.t("console.download_log_failed", { error: String(e) }));
  } finally {
    stopDownloadLoading();
  }
}

function handleClearLogs() {
  logFeed.clear();
}

async function handleShareLogs() {
  const sid = serverId.value;
  const text = logFeed.text();
  if (!sid || !text.trim()) {
    toast.info(i18n.t("console.share_log_empty"));
    return;
  }
  startShareLoading();
  try {
    const url = await shareLogs(sid, text);
    try {
      await navigator.clipboard.writeText(url);
      toast.success(i18n.t("console.share_log_success"));
    } catch (_e) {
      // 链接已经写在日志里，剪贴板不可用时提示用户从那里复制
      toast.info(i18n.t("console.share_log_success_manual_copy"));
    }
  } catch (e) {
    showUnloggedError(e);
  } finally {
    stopShareLoading();
  }
}

function saveCommand() {}
function deleteCommand() {}
</script>

<template>
  <div class="console-view animate-stagger-in">
    <div class="console-toolbar">
      <div class="toolbar-left">
        <span class="server-name-display">
          {{ currentServer?.name || i18n.t("console.no_server") }}
        </span>
      </div>
      <div class="toolbar-right">
        <ConsoleResources
          v-if="serverId"
          :usage="serverUsage"
          :machine="systemInfo"
          :alerts="resourceAlerts"
          :running="isActive"
          :memory-limit="(currentServer?.max_memory ?? 0) * 1024 * 1024"
          @alert="(key, value) => changeConsoleSettings({ [`resource_alert_${key}`]: value })"
        />
        <div class="action-group primary-actions">
          <SLMenu
            v-if="isActive && !powerPending"
            :items="stopMenuItems"
            position="bottom-end"
            min-width="max-content"
            @select="handleStopMenu"
          >
            <cmz-button type="button" class="console-power" variant="outline" size="sm">
              <Square v-if="isRunning" :size="12" fill="currentColor" />
              <LoaderCircle v-else class="console-power__spinner" :size="14" />
              {{ powerText }}
              <ChevronDown :size="14" />
            </cmz-button>
          </SLMenu>
          <cmz-button
            v-else-if="serverId"
            type="button"
            class="console-power"
            :variant="isActive ? 'outline' : 'solid'"
            size="sm"
            :disabled="powerPending"
            :aria-busy="powerPending"
            @click="handleStart"
          >
            <LoaderCircle v-if="powerPending" class="console-power__spinner" :size="14" />
            <Play v-else :size="14" fill="currentColor" />
            {{ powerText }}
          </cmz-button>
        </div>
      </div>
    </div>

    <div v-if="!serverId" class="no-server">
      <p class="text-body">{{ i18n.t("console.create_server_first") }}</p>
    </div>

    <template v-else>
      <div class="console-terminal-shell">
        <div class="console-log-area">
          <div class="console-log-bar">
            <ConsoleSearch
              ref="searchRef"
              v-model="search.query"
              :position="search.position"
              :total="search.total"
              @previous="search.previous"
              @next="search.next"
            />
            <ConsoleLogFilter v-model="logFilter" />
            <SLTooltip :content="logStyleText">
              <cmz-button
                class="console-toggle"
                :class="`console-toggle--${logStyle}`"
                variant="ghost"
                size="sm"
                icon-only
                :aria-label="logStyleText"
                @click="changeConsoleSettings({ console_log_style: NEXT_LOG_STYLE[logStyle] })"
              >
                <WandSparkles :size="16" />
              </cmz-button>
            </SLTooltip>
            <ConsoleSettingsMenu
              :font-size="consoleFontSize"
              :font-family="consoleFontFamily"
              :letter-spacing="consoleLetterSpacing"
              :max-log-lines="maxLogLines"
              :show-line-number="showLineNumber"
              @change="changeConsoleSettings"
            />
            <SLTooltip :content="i18n.t('console.download_log')">
              <cmz-button
                variant="ghost"
                size="sm"
                icon-only
                :disabled="downloadLoading"
                :aria-label="i18n.t('console.download_log')"
                @click="downloadLogs"
              >
                <Download :size="16" />
              </cmz-button>
            </SLTooltip>
            <SLTooltip :content="i18n.t('console.share_log')">
              <cmz-button
                variant="ghost"
                size="sm"
                icon-only
                :loading="shareLoading"
                :disabled="shareLoading"
                :aria-label="i18n.t('console.share_log')"
                @click="handleShareLogs"
              >
                <Share2 :size="16" />
              </cmz-button>
            </SLTooltip>
            <SLTooltip :content="i18n.t('console.clear_log')" align="end">
              <cmz-button
                class="console-clear-btn"
                variant="ghost"
                size="sm"
                icon-only
                :aria-label="i18n.t('console.clear_log')"
                @click="handleClearLogs"
              >
                <Trash2 :size="16" />
              </cmz-button>
            </SLTooltip>
          </div>
          <ConsoleOutput
            ref="consoleOutputRef"
            :console-font-size="consoleFontSize"
            :console-font-family="consoleFontFamily"
            :console-letter-spacing="consoleLetterSpacing"
            :lines="logLines"
            :placeholder="
              i18n.t(isFiltering ? 'console.filter_empty' : 'console.waiting_for_output')
            "
            :query="search.query"
            :current-match="search.current"
            :history="commandHistory"
            :completion-md="commandCompletionsMd"
            :log-style="logStyle"
            :show-line-number="showLineNumber"
            @command="sendCommand"
            @overwrite="rememberOverwritten"
          >
            <template #input-prefix>
              <SLPopover v-model:open="quickCommandsOpen">
                <template #trigger="{ toggle }">
                  <button
                    type="button"
                    class="console-quick"
                    :aria-expanded="quickCommandsOpen"
                    @click="toggle"
                  >
                    <Zap :size="14" />
                    {{ i18n.t("console.quick_commands") }}
                    <ChevronDown :size="14" />
                  </button>
                </template>
                <div class="console-quick-panel">
                  <div v-for="(group, index) in quickCommandGroups" :key="index">
                    <button
                      v-for="item in group"
                      :key="item.cmd"
                      type="button"
                      class="console-quick"
                      :title="item.cmd"
                      @click="runQuickCommand(item.cmd)"
                    >
                      {{ item.label }}
                    </button>
                  </div>
                </div>
              </SLPopover>
            </template>
          </ConsoleOutput>
        </div>
      </div>

      <CommandModal
        :visible="showCommandModal"
        :title="commandModalTitle"
        :editing-command="editingCommand"
        :command-name="commandName"
        :command-text="commandText"
        :loading="commandLoading"
        @close="showCommandModal = false"
        @save="saveCommand"
        @delete="deleteCommand"
        @updateName="(value) => (commandName = value)"
        @updateText="(value) => (commandText = value)"
      />

      <SLConfirmDialog
        :visible="forceStopConfirmVisible"
        :title="i18n.t('console.force_stop')"
        :message="i18n.t('console.force_stop_confirm')"
        :confirm-text="i18n.t('common.confirm')"
        :cancel-text="i18n.t('common.cancel')"
        :dangerous="true"
        :loading="forceStopLoading"
        @confirm="confirmForceStop"
        @cancel="handleForceStopCancel"
        @close="handleForceStopCancel"
      />
    </template>
  </div>
</template>
