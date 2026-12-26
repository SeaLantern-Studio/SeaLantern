<script setup lang="ts">
// 设置中心:个性化(外观/控制台)与系统设置(通用/服务器/网络/开发者)合并为单页
// 左侧竖向 tabbar 使用 cmzya 0.6.2 的 scrollSpy 联动:点击滚动到区块,滚动更新指示
import { ref, computed, onMounted, onUnmounted, onActivated, onDeactivated, toRaw } from "vue";
import AppearanceCard from "@components/views/paint/AppearanceCard.vue";
import AutomationSettingsCard from "@components/views/settings/AutomationSettingsCard.vue";
import ConsoleSettingsCard from "@components/views/settings/ConsoleSettingsCard.vue";
import GeneralSettingsCard from "@components/views/settings/GeneralSettingsCard.vue";
import ServerDefaultsCard from "@components/views/settings/ServerDefaultsCard.vue";
import NetworkSettingsCard from "@components/views/settings/NetworkSettingsCard.vue";
import DeveloperModeCard from "@components/views/settings/DeveloperModeCard.vue";
import SettingsActions from "@components/views/settings/SettingsActions.vue";
import LegacyMigrationCard from "@components/views/settings/LegacyMigrationCard.vue";
import LegacyMigrationDialog from "@components/instance/LegacyMigrationDialog.vue";
import ImportSettingsModal from "@components/views/settings/ImportSettingsModal.vue";
import ResetConfirmModal from "@components/views/settings/ResetConfirmModal.vue";
import {
  settingsApi,
  getSystemFonts,
  type AppPreferences,
  type NumberLimit,
  type PartialSettings,
} from "@api/settings";
import { systemApi } from "@api/system";
import { i18n } from "@language";
import { handleError } from "@utils/errorHandler";
import {
  applyThemeWithReveal,
  themeRevealTransition,
  applyColors,
  applyMinimalMode,
} from "@utils/theme";
import { usePluginStore } from "@stores/pluginStore";
import { useToast } from "cmzya-modern-ui";
import { useLoading } from "@composables/useAsync";
import { useLegacyMigration } from "@composables/useLegacyMigration";
import { useServerStore } from "@stores/serverStore";
import {
  dispatchSettingsUpdate,
  SETTINGS_UPDATE_EVENT,
  type SettingsUpdateEvent,
} from "@stores/settingsStore";

const toast = useToast();
const { loading, start: startLoading, stop: stopLoading } = useLoading();

const settings = ref<AppPreferences | null>(null);
const basePreferences = ref<AppPreferences | null>(null);
let savePromise: Promise<void> | null = null;
let saveRequested = false;

// 外观/控制台本地值(字符串输入框)
const fontSize = ref("14");
const consoleFontSize = ref("13");
const consoleFontFamily = ref("");
const consoleLetterSpacing = ref("0");
const maxLogLines = ref("5000");
const skipKeep = ref("500");
const bgOpacity = ref("0.3");
const bgBlur = ref("0");
const bgBrightness = ref("1.0");
const bgSettingsExpanded = ref(false);

// 服务器默认值本地值
const maxMem = ref("2048");
const minMem = ref("512");
const port = ref("25565");
const defaultRunPath = ref("");

type LocalSettingsInputs = {
  fontSize: string;
  consoleFontSize: string;
  consoleFontFamily: string;
  consoleLetterSpacing: string;
  maxLogLines: string;
  skipKeep: string;
  bgOpacity: string;
  bgBlur: string;
  bgBrightness: string;
  maxMem: string;
  minMem: string;
  port: string;
  defaultRunPath: string;
};

function clonePreferences(value: AppPreferences): AppPreferences {
  const unwrap = (item: unknown): unknown => {
    const raw = toRaw(item);
    if (Array.isArray(raw)) return raw.map(unwrap);
    if (raw && typeof raw === "object") {
      return Object.fromEntries(Object.entries(raw).map(([key, nested]) => [key, unwrap(nested)]));
    }
    return raw;
  };
  return structuredClone(unwrap(value) as AppPreferences);
}

function snapshotLocalSettingsInputs(): LocalSettingsInputs {
  return {
    fontSize: fontSize.value,
    consoleFontSize: consoleFontSize.value,
    consoleFontFamily: consoleFontFamily.value,
    consoleLetterSpacing: consoleLetterSpacing.value,
    maxLogLines: maxLogLines.value,
    skipKeep: skipKeep.value,
    bgOpacity: bgOpacity.value,
    bgBlur: bgBlur.value,
    bgBrightness: bgBrightness.value,
    maxMem: maxMem.value,
    minMem: minMem.value,
    port: port.value,
    defaultRunPath: defaultRunPath.value,
  };
}

// 直接输入数字的几项：范围由后端给（保存时后端按同一份检查），这里输入时就提示
const numberLimits = ref<Record<string, NumberLimit>>({});

/** 输入框里的数字超出范围或不是整数时返回提示；拿不到范围（网页端）时不检查。 */
function rangeError(field: string, text: string): string | undefined {
  const limit = numberLimits.value[field];
  if (!limit) return undefined;
  const value = text.trim();
  if (/^\d+$/.test(value) && Number(value) >= limit.min && Number(value) <= limit.max) {
    return undefined;
  }
  return i18n.t("settings.number_range", { min: limit.min, max: limit.max });
}

const numberErrors = computed(() => ({
  maxMemory: rangeError("default_max_memory", maxMem.value),
  minMemory: rangeError("default_min_memory", minMem.value),
  port: rangeError("default_port", port.value),
  skipKeep: rangeError("automation_skip_keep", skipKeep.value),
}));

const fontFamilyOptions = ref<{ label: string; value: string }[]>([
  { label: i18n.t("settings.font_family_default"), value: "" },
]);
const fontsLoading = ref(false);

const showImportModal = ref(false);
const showResetConfirm = ref(false);

// ── 旧版服务器配置迁移 ────────────────────────────────────────────────────────
const {
  status: legacyMigrationStatus,
  error: legacyMigrationError,
  dialogVisible: legacyMigrationDialogVisible,
  report: legacyMigrationReport,
  migrating: legacyMigrationMigrating,
  dismissing: legacyMigrationDismissing,
  hasEntries: legacyMigrationHasEntries,
  openDialog: openLegacyMigrationDialog,
  closeDialog: closeLegacyMigrationDialog,
  refreshStatus: refreshLegacyMigrationStatus,
  migrate: migrateLegacyConfig,
  dismiss: dismissLegacyMigration,
} = useLegacyMigration();

const pluginStore = usePluginStore();
const serverStore = useServerStore();

async function handleLegacyMigration() {
  const succeeded = await migrateLegacyConfig();
  if (succeeded) {
    await serverStore.refreshList();
  }
}

// 主题被 theme-provider 插件接管时,颜色/主题选择项需要降级提示
const themeProxyPlugin = computed(() => {
  return pluginStore.plugins.find(
    (p) => p.state === "enabled" && pluginStore.hasCapability(p.manifest.id, "theme-provider"),
  );
});
const isThemeProxied = computed(() => !!themeProxyPlugin.value);
const themeProxyPluginName = computed(() => themeProxyPlugin.value?.manifest.name || "");

// 竖向 tabbar 区块定义,key 对应模板里的 data-settings-section
const activeSection = ref("general");

// close_action 在 AppSettings 里是 string,卡片组件要联合类型,这里收口转换
const closeActionModel = computed<"ask" | "minimize" | "close">({
  get: () => (settings.value?.close_action as "ask" | "minimize" | "close") ?? "ask",
  set: (v) => {
    if (settings.value) settings.value.close_action = v;
  },
});

const sectionTabs = computed(() => [
  { key: "general", label: i18n.t("settings.general") },
  { key: "appearance", label: i18n.t("settings.appearance") },
  { key: "console", label: i18n.t("settings.console") },
  { key: "server", label: i18n.t("settings.server_defaults") },
  { key: "automation", label: i18n.t("settings.automation") },
  { key: "network", label: i18n.t("settings.network") },
  { key: "developer", label: i18n.t("settings.developer_mode") },
  { key: "actions", label: i18n.t("settings.actions") },
]);

async function loadLegacyMigrationStatus() {
  const succeeded = await refreshLegacyMigrationStatus();
  if (!succeeded && legacyMigrationError.value) {
    toast.error(legacyMigrationError.value);
  }
}

onMounted(async () => {
  void loadLegacyMigrationStatus();
  void settingsApi.numberLimits().then((limits) => (numberLimits.value = limits));
  await loadSettings();
  await loadSystemFonts();
});

// 监听器集中到 activated/deactivated 成对注册,避免 keep-alive 下重复监听
onActivated(() => {
  window.addEventListener(SETTINGS_UPDATE_EVENT, handleSettingsUpdateEvent as EventListener);
});

onDeactivated(() => {
  window.removeEventListener(SETTINGS_UPDATE_EVENT, handleSettingsUpdateEvent as EventListener);
});

onUnmounted(() => {
  // 未被 deactivated 直接销毁时的兜底清理
  window.removeEventListener(SETTINGS_UPDATE_EVENT, handleSettingsUpdateEvent as EventListener);
  if (saveTimeout) {
    clearTimeout(saveTimeout);
    saveTimeout = null;
  }
});

function handleSettingsUpdateEvent(e: CustomEvent<SettingsUpdateEvent>) {
  // 有提示的数字项没有保存：同步时保留输入框里的内容，提示不消失
  const errors = numberErrors.value;
  const typed = [maxMem.value, minMem.value, port.value, skipKeep.value];
  const next = e.detail.settings;
  const unsaved =
    settings.value && basePreferences.value
      ? buildPreferencePatch(settings.value, basePreferences.value)
      : {};
  basePreferences.value = clonePreferences(next);
  const merged = { ...clonePreferences(next), ...unsaved };
  settings.value = merged;
  syncLocalValues(merged);
  if (errors.maxMemory) maxMem.value = typed[0];
  if (errors.minMemory) minMem.value = typed[1];
  if (errors.port) port.value = typed[2];
  if (errors.skipKeep) skipKeep.value = typed[3];
}

function syncLocalValues(s: AppPreferences) {
  fontSize.value = String(s.font_size);
  consoleFontSize.value = String(s.console_font_size);
  consoleFontFamily.value = s.console_font_family || "";
  consoleLetterSpacing.value = String(s.console_letter_spacing ?? 0);
  maxLogLines.value = String(s.max_log_lines);
  skipKeep.value = String(s.automation_skip_keep ?? 500);
  bgOpacity.value = String(s.background_opacity);
  bgBlur.value = String(s.background_blur);
  bgBrightness.value = String(s.background_brightness);
  maxMem.value = String(s.default_max_memory);
  minMem.value = String(s.default_min_memory);
  port.value = String(s.default_port);
  defaultRunPath.value = s.last_run_path || "";
}

async function loadSystemFonts() {
  fontsLoading.value = true;
  try {
    const fonts = await getSystemFonts();
    fontFamilyOptions.value = [
      { label: i18n.t("settings.font_family_default"), value: "" },
      ...fonts.map((font) => ({ label: font, value: `'${font}'` })),
    ];
  } catch (e) {
    console.error("Failed to load system fonts:", e);
  } finally {
    fontsLoading.value = false;
  }
}

async function loadSettings() {
  startLoading();
  try {
    const s = await settingsApi.get();
    settings.value = clonePreferences(s);
    basePreferences.value = clonePreferences(s);
    syncLocalValues(s);
    settings.value.color = s.color || "default";
    applyTheme(s.theme);
    applyFontSize(s.font_size);
    applyFontFamily(s.font_family);
  } catch (e) {
    toast.error(handleError(e));
  } finally {
    stopLoading();
  }
}

function markChanged() {
  debouncedSave();
}

let saveTimeout: ReturnType<typeof setTimeout> | null = null;

function debouncedSave() {
  if (saveTimeout) {
    clearTimeout(saveTimeout);
  }
  saveTimeout = setTimeout(() => {
    saveSettings();
    saveTimeout = null;
  }, 500);
}

function getEffectiveTheme(theme: string): "light" | "dark" {
  if (theme === "auto") {
    return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  return theme as "light" | "dark";
}

function applyTheme(theme: string) {
  const effectiveTheme = getEffectiveTheme(theme);
  document.documentElement.setAttribute("data-theme", effectiveTheme);
  return effectiveTheme;
}

function applyFontSize(size: number) {
  document.documentElement.style.fontSize = `${size}px`;
}

function handleFontSizeChange() {
  markChanged();
  const size = parseInt(fontSize.value) || 14;
  applyFontSize(size);
}

function applyFontFamily(fontFamily: string) {
  if (fontFamily) {
    document.documentElement.style.setProperty("--sl-font-sans", fontFamily);
    document.documentElement.style.setProperty("--sl-font-display", fontFamily);
  } else {
    document.documentElement.style.removeProperty("--sl-font-sans");
    document.documentElement.style.removeProperty("--sl-font-display");
  }
}

function handleFontFamilyChange() {
  markChanged();
  if (settings.value) {
    applyFontFamily(settings.value.font_family);
  }
}

function handleAcrylicChange() {
  if (saveTimeout) {
    clearTimeout(saveTimeout);
    saveTimeout = null;
  }
  void saveSettings();
}

function handleMinimalModeChange(enabled: boolean) {
  markChanged();
  applyMinimalMode(enabled);
}

function handleThemeChange(origin?: { x: number; y: number }) {
  markChanged();
  if (!settings.value) return;

  // 以下拉触发器为圆心做圆形扩散,主题没变时不播动画
  const x = origin?.x ?? window.innerWidth / 2;
  const y = origin?.y ?? window.innerHeight / 2;
  applyThemeWithReveal(settings.value.theme, x, y, () => {
    applyTheme(settings.value!.theme);
    applyColors(settings.value!);
  });
}

function handleColorChange(origin?: { x: number; y: number }) {
  markChanged();
  if (!settings.value) return;

  // 主题色切换同样以下拉触发器为圆心做圆形扩散
  const x = origin?.x ?? window.innerWidth / 2;
  const y = origin?.y ?? window.innerHeight / 2;
  themeRevealTransition(x, y, () => {
    applyColors(settings.value!);
  });
}

function handleJavaInstalled(path: string) {
  if (settings.value) {
    settings.value.default_java_path = path;
    markChanged();
  }
}

async function handleBrowseJavaPath() {
  const selected = await systemApi.pickJavaFile();
  if (selected && settings.value) {
    settings.value.default_java_path = selected;
    markChanged();
  }
}

async function handleBrowseRunPath() {
  const selected = await systemApi.pickFolder();
  if (selected) {
    defaultRunPath.value = selected;
    markChanged();
  }
}

async function pickBackgroundImage() {
  try {
    const result = await systemApi.pickImageFile();
    if (result && settings.value) {
      settings.value.background_image = result;
      markChanged();
    }
  } catch (e) {
    console.error("Pick image error:", e);
    toast.error(handleError(e));
  }
}

function clearBackgroundImage() {
  if (settings.value) {
    settings.value.background_image = "";
    markChanged();
  }
}

const preferencePatchKeys: (keyof AppPreferences)[] = [
  "close_servers_on_exit",
  "close_servers_on_update",
  "auto_accept_eula",
  "auto_lightweight_minutes",
  "default_max_memory",
  "default_min_memory",
  "default_port",
  "default_java_path",
  "default_jvm_args",
  "console_font_size",
  "console_font_family",
  "console_letter_spacing",
  "max_log_lines",
  "console_drop_empty_line",
  "automation_skip_keep",
  "background_image",
  "background_opacity",
  "background_blur",
  "background_brightness",
  "background_size",
  "acrylic_enabled",
  "acrylic_blur_level",
  "theme",
  "font_size",
  "font_family",
  "color",
  "language",
  "locales_base_url",
  "developer_mode",
  "close_action",
  "proxy",
  "last_run_path",
  "minimal_mode",
  "agreed_to_terms",
  "tunnel_relay_url",
  "tunnel_join_port",
  "tunnel_join_uri",
  "tunnel_host_link_lifetime",
  "tunnel_host_max_players",
];

function buildPreferencePatch(current: AppPreferences, base: AppPreferences): PartialSettings {
  const patch: PartialSettings = {};
  const target = patch as Record<string, unknown>;
  for (const key of preferencePatchKeys) {
    if (JSON.stringify(current[key]) !== JSON.stringify(base[key])) {
      target[key] = current[key];
    }
  }
  return patch;
}

function normalizeLocalValues() {
  if (!settings.value) return;
  // 字符串输入框回写数字字段。
  settings.value.console_font_size = parseInt(consoleFontSize.value) || 13;
  settings.value.console_font_family = consoleFontFamily.value;
  settings.value.console_letter_spacing = parseInt(consoleLetterSpacing.value) || 0;
  settings.value.max_log_lines = parseInt(maxLogLines.value) || 5000;
  // 有提示的数字项不写回，保留上次保存的值，其他设置照常保存
  const errors = numberErrors.value;
  if (!errors.skipKeep) settings.value.automation_skip_keep = parseInt(skipKeep.value) || 500;
  settings.value.background_opacity = parseFloat(bgOpacity.value) || 0.3;
  settings.value.background_blur = parseInt(bgBlur.value) || 0;
  settings.value.background_brightness = parseFloat(bgBrightness.value) || 1.0;
  settings.value.font_size = parseInt(fontSize.value) || 14;
  if (!errors.maxMemory) settings.value.default_max_memory = parseInt(maxMem.value) || 2048;
  if (!errors.minMemory) settings.value.default_min_memory = parseInt(minMem.value) || 512;
  if (!errors.port) settings.value.default_port = parseInt(port.value) || 25565;
  settings.value.last_run_path = defaultRunPath.value;
  settings.value.color = settings.value.color || "default";
  settings.value.developer_mode = settings.value.developer_mode || false;
}

/** 单轮保存：提交一次补丁并把请求期间的新编辑合并回草稿。 */
async function flushPreferenceRound(): Promise<void> {
  if (!settings.value || !basePreferences.value) return;

  normalizeLocalValues();
  const sent = clonePreferences(settings.value);
  const base = clonePreferences(basePreferences.value);
  const localInputsAtSend = snapshotLocalSettingsInputs();
  const numberErrorsAtSend = numberErrors.value;
  const patch = buildPreferencePatch(sent, base);
  if (Object.keys(patch).length === 0) return;

  const result = await settingsApi.updatePartial(patch);
  const editsMadeWhileSaving = settings.value ? buildPreferencePatch(settings.value, sent) : {};

  // 以服务端提交结果作为新基线，只把请求发出后的本地编辑合并回草稿。
  basePreferences.value = clonePreferences(result.settings);
  const merged = { ...clonePreferences(result.settings), ...editsMadeWhileSaving };
  const currentLocalInputs = snapshotLocalSettingsInputs();
  settings.value = merged;
  syncLocalValues(merged);
  for (const key of Object.keys(localInputsAtSend) as Array<keyof LocalSettingsInputs>) {
    const hadRangeError =
      (key === "maxMem" && Boolean(numberErrorsAtSend.maxMemory)) ||
      (key === "minMem" && Boolean(numberErrorsAtSend.minMemory)) ||
      (key === "port" && Boolean(numberErrorsAtSend.port)) ||
      (key === "skipKeep" && Boolean(numberErrorsAtSend.skipKeep));
    if (hadRangeError || currentLocalInputs[key] !== localInputsAtSend[key]) {
      switch (key) {
        case "fontSize":
          fontSize.value = currentLocalInputs[key];
          break;
        case "consoleFontSize":
          consoleFontSize.value = currentLocalInputs[key];
          break;
        case "consoleFontFamily":
          consoleFontFamily.value = currentLocalInputs[key];
          break;
        case "consoleLetterSpacing":
          consoleLetterSpacing.value = currentLocalInputs[key];
          break;
        case "maxLogLines":
          maxLogLines.value = currentLocalInputs[key];
          break;
        case "skipKeep":
          skipKeep.value = currentLocalInputs[key];
          break;
        case "bgOpacity":
          bgOpacity.value = currentLocalInputs[key];
          break;
        case "bgBlur":
          bgBlur.value = currentLocalInputs[key];
          break;
        case "bgBrightness":
          bgBrightness.value = currentLocalInputs[key];
          break;
        case "maxMem":
          maxMem.value = currentLocalInputs[key];
          break;
        case "minMem":
          minMem.value = currentLocalInputs[key];
          break;
        case "port":
          port.value = currentLocalInputs[key];
          break;
        case "defaultRunPath":
          defaultRunPath.value = currentLocalInputs[key];
          break;
      }
    }
  }
  normalizeLocalValues();
  if (hasUnsavedPreferences()) saveRequested = true;

  localStorage.setItem(
    "sl_theme_cache",
    JSON.stringify({
      theme: result.settings.theme || "auto",
      fontSize: result.settings.font_size || 14,
    }),
  );
  if (result.changed_groups.includes("Appearance")) {
    applyTheme(result.settings.theme);
    applyFontSize(result.settings.font_size);
    applyFontFamily(result.settings.font_family);
  }
  dispatchSettingsUpdate(result.changed_groups, result.settings);
}

function hasUnsavedPreferences(): boolean {
  if (!settings.value || !basePreferences.value) return false;
  return Object.keys(buildPreferencePatch(settings.value, basePreferences.value)).length > 0;
}

/**
 * 保存队列：同一时刻只允许一个请求在飞行中，避免两个补丁基于同一基线互相覆盖。
 *
 * 保存期间到达的新编辑会在本轮结束后继续下一轮，因此用递归而不是循环——
 * 每一轮都依赖上一轮返回的服务端状态，必须严格串行。
 */
async function saveSettings(): Promise<void> {
  if (savePromise) {
    saveRequested = true;
    return savePromise;
  }

  savePromise = (async () => {
    saveRequested = false;
    await flushPreferenceRound();
    if (!saveRequested && !hasUnsavedPreferences()) return;
    saveRequested = false;
    await saveSettingsNextRound();
  })();

  try {
    await savePromise;
  } catch (error) {
    toast.error(handleError(error));
  } finally {
    savePromise = null;
  }
}

/** 队列内部的后续轮次：沿用已存在的 savePromise，不再创建新的队列。 */
async function saveSettingsNextRound(): Promise<void> {
  saveRequested = false;
  await flushPreferenceRound();
  if (!saveRequested && !hasUnsavedPreferences()) return;
  saveRequested = false;
  await saveSettingsNextRound();
}

function applyAllAppearance(s: AppPreferences) {
  applyTheme(s.theme);
  applyFontSize(s.font_size);
  applyFontFamily(s.font_family);
}

function cacheTheme(s: AppPreferences) {
  localStorage.setItem(
    "sl_theme_cache",
    JSON.stringify({
      theme: s.theme || "auto",
      fontSize: s.font_size || 14,
    }),
  );
}

async function flushPendingSettingsSave() {
  if (saveTimeout) {
    clearTimeout(saveTimeout);
    saveTimeout = null;
  }
  await saveSettings();
}

async function resetSettings() {
  try {
    await flushPendingSettingsSave();
    const result = await settingsApi.resetPreferences();
    settings.value = clonePreferences(result.settings);
    basePreferences.value = clonePreferences(result.settings);
    syncLocalValues(result.settings);
    showResetConfirm.value = false;
    cacheTheme(result.settings);
    applyAllAppearance(result.settings);
    dispatchSettingsUpdate(result.changed_groups, result.settings);
  } catch (e) {
    toast.error(handleError(e));
  }
}

async function exportSettings() {
  try {
    const json = await settingsApi.exportPreferences();
    await navigator.clipboard.writeText(json);
    toast.success(i18n.t("settings.export_success"));
  } catch (e) {
    toast.error(handleError(e));
  }
}

async function handleImport(json: string) {
  if (!json.trim()) {
    toast.error(i18n.t("common.paste_json"));
    return;
  }
  try {
    await flushPendingSettingsSave();
    const result = await settingsApi.importPreferences(json);
    settings.value = clonePreferences(result.settings);
    basePreferences.value = clonePreferences(result.settings);
    syncLocalValues(result.settings);
    showImportModal.value = false;
    applyAllAppearance(result.settings);
    dispatchSettingsUpdate(result.changed_groups, result.settings);
  } catch (e) {
    toast.error(handleError(e));
  }
}
</script>

<template>
  <div class="settings-view animate-stagger-in">
    <div v-if="loading" class="loading-state">
      <cmz-spinner />
      <span>{{ i18n.t("settings.loading") }}</span>
    </div>

    <div v-else-if="settings" class="settings-layout">
      <!-- 竖向 tabbar:scrollSpy 指示随 .app-content 滚动联动,点击滚到对应区块 -->
      <div class="settings-tabbar-sticky">
        <cmz-tab-bar
          v-model="activeSection"
          :tabs="sectionTabs"
          :level="1"
          vertical
          scroll-spy
          scroll-container=".app-content"
          :scroll-offset="24"
          section-selector="[data-settings-section='{key}']"
        />
      </div>

      <div class="settings-main">
        <section data-settings-section="general" class="settings-section">
          <GeneralSettingsCard
            v-model:close-servers-on-exit="settings.close_servers_on_exit"
            v-model:close-servers-on-update="settings.close_servers_on_update"
            v-model:auto-accept-eula="settings.auto_accept_eula"
            v-model:auto-lightweight-minutes="settings.auto_lightweight_minutes"
            v-model:close-action="closeActionModel"
            @change="markChanged"
          />
        </section>

        <section data-settings-section="appearance" class="settings-section">
          <AppearanceCard
            :color="settings.color"
            :theme="settings.theme"
            :font-size="fontSize"
            :font-family="settings.font_family"
            :font-family-options="fontFamilyOptions"
            :fonts-loading="fontsLoading"
            :acrylic-enabled="settings.acrylic_enabled"
            :is-theme-proxied="isThemeProxied"
            :theme-proxy-plugin-name="themeProxyPluginName"
            :background-image="settings.background_image"
            :bg-opacity="bgOpacity"
            :bg-blur="bgBlur"
            :bg-brightness="bgBrightness"
            :background-size="settings.background_size"
            :bg-settings-expanded="bgSettingsExpanded"
            :minimal-mode="settings.minimal_mode"
            @update:color="settings.color = $event"
            @update:theme="settings.theme = $event"
            @update:font-size="fontSize = $event"
            @update:font-family="settings.font_family = $event"
            @update:acrylic-enabled="settings.acrylic_enabled = $event"
            @update:bg-settings-expanded="bgSettingsExpanded = $event"
            @update:bg-opacity="bgOpacity = $event"
            @update:bg-blur="bgBlur = $event"
            @update:bg-brightness="bgBrightness = $event"
            @update:background-size="settings.background_size = $event"
            @update:minimal-mode="settings.minimal_mode = $event"
            @theme-change="handleThemeChange"
            @color-change="handleColorChange"
            @font-size-change="handleFontSizeChange"
            @font-family-change="handleFontFamilyChange"
            @acrylic-change="handleAcrylicChange"
            @minimal-mode-change="handleMinimalModeChange"
            @pick-image="pickBackgroundImage"
            @clear-image="clearBackgroundImage"
            @change="markChanged"
          />
        </section>

        <section data-settings-section="console" class="settings-section">
          <ConsoleSettingsCard
            v-model:console-font-size="consoleFontSize"
            v-model:console-font-family="consoleFontFamily"
            v-model:console-letter-spacing="consoleLetterSpacing"
            v-model:max-log-lines="maxLogLines"
            :font-family-options="fontFamilyOptions"
            :fonts-loading="fontsLoading"
            @change="markChanged"
          />
        </section>

        <section data-settings-section="server" class="settings-section">
          <ServerDefaultsCard
            v-model:max-memory="maxMem"
            v-model:min-memory="minMem"
            v-model:port="port"
            :errors="numberErrors"
            v-model:default-java-path="settings.default_java_path"
            v-model:default-jvm-args="settings.default_jvm_args"
            v-model:default-run-path="defaultRunPath"
            @change="markChanged"
            @javaInstalled="handleJavaInstalled"
            @browseJavaPath="handleBrowseJavaPath"
            @browseRunPath="handleBrowseRunPath"
          />
        </section>

        <section data-settings-section="automation" class="settings-section">
          <AutomationSettingsCard
            v-model:skip-keep="skipKeep"
            :skip-keep-error="numberErrors.skipKeep"
            @change="markChanged"
          />
        </section>

        <section data-settings-section="network" class="settings-section">
          <NetworkSettingsCard
            :proxy="settings.proxy"
            :connections="settings.download_connections"
          />
        </section>

        <section data-settings-section="developer" class="settings-section">
          <DeveloperModeCard
            v-model:developer-mode="settings.developer_mode"
            @change="markChanged"
          />
        </section>

        <section data-settings-section="actions" class="settings-section">
          <LegacyMigrationCard
            v-if="legacyMigrationHasEntries && legacyMigrationStatus"
            :status="legacyMigrationStatus"
            @review="openLegacyMigrationDialog"
          />
          <SettingsActions
            @export="exportSettings"
            @import="showImportModal = true"
            @reset="showResetConfirm = true"
          />
        </section>
      </div>
    </div>

    <ImportSettingsModal v-model:visible="showImportModal" @import="handleImport" />

    <ResetConfirmModal v-model:visible="showResetConfirm" @confirm="resetSettings" />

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
      @dismiss="dismissLegacyMigration"
    />
  </div>
</template>

<style scoped>
.settings-view {
  padding-bottom: var(--sl-space-2xl);
}

.loading-state {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: var(--sl-space-sm);
  padding: var(--sl-space-2xl);
  color: var(--sl-text-tertiary);
}

.settings-layout {
  display: flex;
  align-items: flex-start;
  gap: 0;
}

/* 竖 tabbar 吸顶,跟随内容滚动;宽度由 app.css 全局统一 */
.settings-tabbar-sticky {
  position: sticky;
  top: var(--sl-space-md);
  flex-shrink: 0;
  z-index: 1;
}

.settings-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-lg);
}

.settings-section {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-lg);
  /* 点击 tab 滚动定位时与容器顶部留出呼吸空间 */
  scroll-margin-top: var(--sl-space-md);
}
</style>
