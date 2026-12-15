<script setup lang="ts">
import { computed } from "vue";
import { useRoute, useRouter } from "vue-router";
import { i18n } from "@language";
import { isBrowserEnv } from "@api/tauri";
import LocalPluginList from "@components/plugin/LocalPluginList.vue";
import PluginsView from "@components/views/plugins/PluginsView.vue";
import MarketView from "@components/views/plugins/MarketView.vue";

const route = useRoute();
const router = useRouter();

const tabs = computed(() => [
  ...(isBrowserEnv() ? [] : [{ key: "local", label: i18n.t("plugin_v2.title") }]),
  { key: "plugins", label: i18n.t("plugins.title") },
  { key: "market", label: i18n.t("market.title") },
]);
const activeTab = computed(
  () => tabs.value.find(({ key }) => key === route.query.tab)?.key ?? tabs.value[0].key,
);

function handleTabChange(tab: string | null) {
  if (tab && tab !== activeTab.value) {
    void router.replace({ query: { ...route.query, tab } });
  }
}
</script>

<template>
  <div class="plugins-page animate-stagger-in">
    <div class="plugins-page-layout">
      <cmz-tab-bar
        :model-value="activeTab"
        :tabs="tabs"
        :level="1"
        vertical
        @update:model-value="handleTabChange"
      />
      <div class="tab-content">
        <LocalPluginList v-if="activeTab === 'local'" />
        <PluginsView v-else-if="activeTab === 'plugins'" />
        <MarketView v-else-if="activeTab === 'market'" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.plugins-page {
  display: flex;
  flex-direction: column;
  gap: var(--sl-space-md);
  height: 100%;
}

.plugins-page-layout {
  display: flex;
  align-items: flex-start;
  flex: 1;
  min-height: 0;
}

/* 竖向选项卡宽度由 app.css 全局统一 */

.tab-content {
  flex: 1;
  align-self: stretch;
  overflow: auto;
  min-width: 0;
}
</style>
