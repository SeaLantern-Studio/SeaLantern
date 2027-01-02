<script setup lang="ts">
import { computed, ref, onMounted, onUnmounted } from "vue";
import { useRoute } from "vue-router";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  Minus,
  Square,
  X,
  ChevronDown,
  ChevronUp,
  Copy,
  Check,
  Sun,
  Moon,
  Monitor,
  Languages,
} from "lucide-vue-next";
import { useI18nStore } from "@stores/i18nStore";
import { i18n } from "@language";
import TaskPill from "@components/layout/TaskPill.vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { settingsApi, type AppSettings } from "@api/settings";
import { desktopApi } from "@api/desktop";
import { Menu, MenuButton, MenuItems, MenuItem } from "@headlessui/vue";
import { isMacOSPlatform } from "@utils/platform";
import { applyThemeWithReveal, applyColors } from "@utils/theme";
import {
  dispatchSettingsUpdate,
  SETTINGS_UPDATE_EVENT,
  type SettingsUpdateEvent,
} from "@stores/settingsStore";

const route = useRoute();
const appWindow = getCurrentWindow();
const i18nStore = useI18nStore();
const showCloseModal = ref(false);
const settings = ref<AppSettings | null>(null);
const closeAction = ref<string>("ask"); // ask, minimize, close
const rememberChoice = ref(false);
const isMaximized = ref(false);
const isMacOS = isMacOSPlatform();

const pageTitle = computed(() => {
  const titleKey = route.meta?.titleKey as string;
  if (titleKey) {
    return i18n.t(titleKey);
  }
  return i18n.t("common.app_name");
});

const primaryLanguages = computed(() => {
  const primaryCodes = ["zh-CN", "zh-TW", "en-US", "ja-JP"];

  return primaryCodes.map((code) => {
    // 尝试从语言文件中获取 languageName
    const translations = i18n.getTranslations();
    const languageName = translations[code as keyof typeof translations]?.languageName;

    // 如果有 languageName，直接使用；否则使用原来的标签键
    let label = "";
    if (languageName) {
      label = languageName;
    } else {
      const labelKey = {
        "zh-CN": "header.chinese",
        "en-US": "header.english",
        "zh-TW": "header.chinese_tw",
        "ja-JP": "header.japanese",
      }[code];
      label = i18n.t(labelKey || "header.english");
    }

    return {
      code,
      label,
    };
  });
});

const otherLanguages = computed(() => {
  const primaryCodes = new Set(["zh-CN", "zh-TW", "en-US", "ja-JP"]);
  const allLocales = i18n.getAvailableLocales();

  return allLocales
    .filter((code) => !primaryCodes.has(code))
    .map((code) => {
      // 尝试从语言文件中获取 languageName
      const translations = i18n.getTranslations();
      const languageName = translations[code as keyof typeof translations]?.languageName;

      // 如果有 languageName，直接使用；否则使用原来的标签键
      let label = "";
      if (languageName) {
        label = languageName;
      } else {
        const labelKey = {
          "de-DE": "header.deutsch",
          "es-ES": "header.spanish",
          "ru-RU": "header.russian",
          "vi-VN": "header.vietnamese",
          "ko-KR": "header.korean",
          "fr-FA": "header.french",
        }[code];
        label = i18n.t(labelKey || code);
      }

      return {
        code,
        label,
      };
    });
});

const showMoreLanguages = ref(false);
let unlistenResize: (() => void) | null = null;
let unlistenCloseRequested: UnlistenFn | null = null;
let isUnmounted = false;

function toggleMoreLanguages() {
  showMoreLanguages.value = !showMoreLanguages.value;
}

onMounted(async () => {
  isUnmounted = false;

  try {
    // 先注册关闭请求监听器，避免后续设置加载期间丢失原生窗口关闭事件。
    const unlisten = await listen("close-requested", () => {
      showCloseModal.value = true;
    });
    if (isUnmounted) {
      unlisten();
      return;
    }
    unlistenCloseRequested = unlisten;
    await desktopApi.setCloseRequestListenerReady(true);
    if (isUnmounted) {
      unlisten();
      unlistenCloseRequested = null;
      void desktopApi.setCloseRequestListenerReady(false).catch((error) => {
        console.error("Failed to clear close request listener state:", error);
      });
      return;
    }
  } catch (error) {
    console.error("Failed to register close request listener:", error);
  }

  await loadSettings();

  // 初始化最大化状态
  isMaximized.value = await appWindow.isMaximized();

  // 监听窗口大小变化
  unlistenResize = await appWindow.onResized(async () => {
    isMaximized.value = await appWindow.isMaximized();
  });

  window.addEventListener(SETTINGS_UPDATE_EVENT, handleSettingsUpdateEvent as EventListener);
});

onUnmounted(() => {
  isUnmounted = true;
  void desktopApi.setCloseRequestListenerReady(false).catch((error) => {
    console.error("Failed to clear close request listener state:", error);
  });
  window.removeEventListener(SETTINGS_UPDATE_EVENT, handleSettingsUpdateEvent as EventListener);
  if (unlistenResize) {
    unlistenResize();
  }
  if (unlistenCloseRequested) {
    unlistenCloseRequested();
    unlistenCloseRequested = null;
  }
});

function handleSettingsUpdateEvent(e: CustomEvent<SettingsUpdateEvent>) {
  const { settings: newSettings } = e.detail;
  settings.value = newSettings;
  closeAction.value = newSettings.close_action || "ask";
}

async function loadSettings() {
  try {
    const s = await settingsApi.get();
    settings.value = s;
    closeAction.value = s.close_action || "ask";
  } catch (e) {
    console.error("Failed to load settings:", e);
  }
}

async function minimizeWindow() {
  await appWindow.minimize();
}

async function toggleMaximize() {
  await appWindow.toggleMaximize();
}

async function closeWindow() {
  if (closeAction.value === "ask") {
    showCloseModal.value = true;
  } else if (closeAction.value === "minimize") {
    await minimizeToTray();
  } else {
    await exitApplication();
  }
}

async function exitApplication() {
  const { exit } = await import("@tauri-apps/plugin-process");
  await exit(0);
}

async function handleCloseOption(option: string) {
  if (rememberChoice.value && settings.value) {
    settings.value.close_action = option === "minimize" ? "minimize" : "close";
    closeAction.value = settings.value.close_action;
    try {
      const result = await settingsApi.updatePartial({ close_action: settings.value.close_action });
      dispatchSettingsUpdate(result.changed_groups, result.settings);
    } catch (e) {
      console.error("Failed to save settings:", e);
    }
  }

  if (option === "minimize") {
    await minimizeToTray();
  } else {
    await exitApplication();
  }
  showCloseModal.value = false;
  rememberChoice.value = false;
}

async function minimizeToTray() {
  try {
    await desktopApi.hideMainWindow();
  } catch (e) {
    console.warn("Failed to hide window for tray minimize:", e);
    await appWindow.minimize();
  }
}
function setLanguage(locale: string) {
  i18nStore.setLocale(locale);
}

const isChangingLanguage = ref(false);

async function handleLanguageClick(locale: string, close?: () => void) {
  if (isChangingLanguage.value) return;

  isChangingLanguage.value = true;
  try {
    // For local languages we can just switch immediately
    if (locale === "zh-CN" || locale === "en-US") {
      setLanguage(locale);
      close?.();
      return;
    }

    // trigger download and then switch (downloadLocale logs errors internally)
    await i18nStore.downloadLocale(locale);
    setLanguage(locale);
    close?.();
  } finally {
    isChangingLanguage.value = false;
  }
}

function isActive(code: string) {
  return i18nStore.currentLocale == code;
}

const currentTheme = computed(() => settings.value?.theme || "auto");

const themeIndicatorOffset = computed(() => {
  const themeOrder = ["auto", "light", "dark"];
  const idx = themeOrder.indexOf(currentTheme.value);
  return idx >= 0 ? idx * 26 : 0;
});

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

function setTheme(theme: string, e?: MouseEvent) {
  if (!settings.value) return;
  settings.value.theme = theme;
  // 以点击按钮中心为圆心做圆形扩散,拿不到坐标时回退到视口中心
  const el = e?.currentTarget as HTMLElement | undefined;
  const rect = el?.getBoundingClientRect();
  const x = rect ? rect.left + rect.width / 2 : window.innerWidth / 2;
  const y = rect ? rect.top + rect.height / 2 : window.innerHeight / 2;
  applyThemeWithReveal(theme, x, y, () => {
    applyTheme(theme);
    applyColors(settings.value as AppSettings);
    saveThemeDebounced();
  });
}

let themeSaveTimer: ReturnType<typeof setTimeout> | null = null;
function saveThemeDebounced() {
  if (themeSaveTimer) clearTimeout(themeSaveTimer);
  themeSaveTimer = setTimeout(async () => {
    if (settings.value) {
      const result = await settingsApi.updatePartial({ theme: settings.value.theme });
      dispatchSettingsUpdate(result.changed_groups, result.settings);
    }
    themeSaveTimer = null;
  }, 300);
}
</script>

<template>
  <header class="app-header" :class="{ 'macos-overlay': isMacOS }" data-tauri-drag-region>
    <div class="header-left" v-if="!isMacOS">
      <h2 class="page-title" data-tauri-drag-region>{{ pageTitle }}</h2>
    </div>

    <div class="header-center" data-tauri-drag-region>
      <h2 class="page-title" v-if="isMacOS" data-tauri-drag-region>{{ pageTitle }}</h2>
    </div>

    <div class="header-right">
      <Menu as="div" class="language-selector">
        <MenuButton class="language-button">
          <Languages :size="16" />
        </MenuButton>
        <MenuItems class="language-menu">
          <!-- 主要语言 -->
          <MenuItem v-for="option in primaryLanguages" :key="option.code" v-slot="{ close }">
            <div
              class="language-item"
              :class="{ active: isActive(option.code) }"
              @click="() => handleLanguageClick(option.code, close)"
            >
              <div class="language-item-main">
                <span class="language-label">{{ option.label }}</span>
              </div>
              <Check v-if="isActive(option.code)" :size="16" aria-hidden="true" />
            </div>
          </MenuItem>

          <!-- 其他语言（仅在展开时显示） -->
          <Transition name="language-toggle">
            <div v-if="showMoreLanguages" id="language-more-list" class="language-more-list">
              <MenuItem v-for="option in otherLanguages" :key="option.code" v-slot="{ close }">
                <div
                  class="language-item"
                  :class="{ active: isActive(option.code) }"
                  @click="() => handleLanguageClick(option.code, close)"
                >
                  <div class="language-item-main">
                    <span class="language-label">{{ option.label }}</span>
                  </div>
                  <Check v-if="isActive(option.code)" :size="16" aria-hidden="true" />
                </div>
              </MenuItem>
            </div>
          </Transition>

          <!-- 更多语言选项（固定在最底部） -->
          <div class="language-item-full-width">
            <div
              class="language-item language-item-arrow"
              role="button"
              tabindex="0"
              :aria-expanded="showMoreLanguages"
              aria-controls="language-more-list"
              @click="toggleMoreLanguages"
              @keydown.enter.prevent="toggleMoreLanguages"
              @keydown.space.prevent="toggleMoreLanguages"
            >
              <div class="language-item-main">
                <ChevronUp v-if="showMoreLanguages" :size="16" class="arrow-icon" />
                <ChevronDown v-else :size="16" class="arrow-icon" />
              </div>
            </div>
          </div>
        </MenuItems>
      </Menu>

      <div class="theme-switcher">
        <div
          class="theme-indicator"
          :style="{ transform: `translateX(${themeIndicatorOffset}px)` }"
        ></div>
        <button
          class="theme-btn"
          :class="{ active: currentTheme === 'auto' }"
          @click="setTheme('auto', $event)"
          :title="i18n.t('settings.theme_options.auto')"
          data-theme-idx="0"
        >
          <Monitor :size="16" />
        </button>
        <button
          class="theme-btn"
          :class="{ active: currentTheme === 'light' }"
          @click="setTheme('light', $event)"
          :title="i18n.t('settings.theme_options.light')"
          data-theme-idx="1"
        >
          <Sun :size="16" />
        </button>
        <button
          class="theme-btn"
          :class="{ active: currentTheme === 'dark' }"
          @click="setTheme('dark', $event)"
          :title="i18n.t('settings.theme_options.dark')"
          data-theme-idx="2"
        >
          <Moon :size="16" />
        </button>
      </div>

      <!-- 任务球，复用原 .header-status 位置，没活儿显示状态指示器，然后变进度球 -->
      <TaskPill />

      <div v-if="!isMacOS" class="window-controls">
        <button class="win-btn" @click="minimizeWindow" :title="i18n.t('common.minimize')">
          <Minus :size="12" />
        </button>
        <button
          class="win-btn"
          @click="toggleMaximize"
          :title="isMaximized ? i18n.t('common.restore') : i18n.t('common.maximize')"
        >
          <Copy v-if="isMaximized" :size="12" />
          <Square v-else :size="12" />
        </button>
        <button class="win-btn win-btn-close" @click="closeWindow" :title="i18n.t('common.close')">
          <X :size="12" />
        </button>
      </div>
    </div>
  </header>

  <!-- 关闭窗口确认模态框 -->
  <cmz-modal
    :visible="showCloseModal"
    :title="i18n.t('home.close_window_title')"
    @close="showCloseModal = false"
  >
    <div class="close-modal-content">
      <p>{{ i18n.t("home.close_window_message") }}</p>
      <div class="remember-option">
        <cmz-checkbox v-model="rememberChoice" :label="i18n.t('home.remember_choice')" />
      </div>
      <div class="close-options">
        <cmz-button variant="outline" @click="handleCloseOption('minimize')">{{
          i18n.t("home.close_action_minimize")
        }}</cmz-button>
        <cmz-button variant="solid" color="var(--sl-error)" @click="handleCloseOption('close')">{{
          i18n.t("home.close_action_close")
        }}</cmz-button>
      </div>
    </div>
  </cmz-modal>
</template>
<style src="@styles/components/layout/AppHeader.css" scoped></style>
