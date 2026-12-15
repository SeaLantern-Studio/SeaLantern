<script setup lang="ts">
import { computed, onMounted, shallowRef } from "vue";
import { pluginV2, type LocalPlugin, type Permissions, type PluginServer } from "@api/pluginV2";
import { i18n } from "@language";
import LocalPluginEntry from "./LocalPluginEntry.vue";
import PluginSlot from "./PluginSlot.vue";

const entries = shallowRef<{ plugin: LocalPlugin; permissions: Permissions }[]>([]);
const servers = shallowRef<PluginServer[]>([]);
const paths = shallowRef<string[]>([]);
const busy = shallowRef(false);
const error = shallowRef("");
const revision = shallowRef(0);
const available = computed(() =>
  paths.value.filter((path) => !entries.value.some(({ plugin }) => plugin.path === path)),
);

async function refresh(operation?: () => Promise<unknown>) {
  if (busy.value) return;
  busy.value = true;
  error.value = "";
  try {
    await operation?.();
  } catch (reason) {
    error.value = String(reason);
  }
  // A failed enable can also remove the runtime entry.
  try {
    const [plugins, discovered] = await Promise.all([pluginV2.list(), pluginV2.discover()]);
    entries.value = await Promise.all(
      plugins.map(async (plugin) => ({
        plugin,
        permissions: await pluginV2.permissions(plugin.manifest.id),
      })),
    );
    paths.value = discovered;
    servers.value = [];
    // Listing failures must not prevent disabling a plugin or revoking its old selection.
    if (
      plugins.some(({ manifest }) =>
        manifest.capabilities.some((c) => c.scopeKind === "server_instance"),
      )
    ) {
      try {
        servers.value = await pluginV2.servers();
      } catch (reason) {
        error.value = String(reason);
      }
    }
  } catch (reason) {
    entries.value = [];
    paths.value = [];
    error.value = String(reason);
  } finally {
    revision.value++;
    busy.value = false;
  }
}
onMounted(() => refresh());
</script>

<template>
  <section class="local-plugins">
    <header>
      <span>{{ i18n.t("plugin_v2.notice") }}</span>
      <cmz-button size="sm" :disabled="busy" @click="refresh()">{{
        i18n.t("plugins.refresh")
      }}</cmz-button>
    </header>
    <p v-if="error" class="error" role="alert">{{ error }}</p>
    <p v-else-if="!busy && !available.length && !entries.length">
      {{ i18n.t("plugins.no_plugins_desc") }}
    </p>
    <LocalPluginEntry
      v-for="entry in entries"
      :key="entry.plugin.manifest.id"
      :plugin="entry.plugin"
      :permissions="entry.permissions"
      :servers="servers"
      :busy="busy"
      @run="refresh"
    />
    <cmz-card v-for="path in available" :key="path">
      <div class="candidate">
        <code>{{ path }}</code>
        <cmz-button size="sm" :disabled="busy" @click="refresh(() => pluginV2.load(path))">
          {{ i18n.t("plugin_v2.load") }}
        </cmz-button>
      </div>
    </cmz-card>
    <PluginSlot :key="revision" placement="settings" />
  </section>
</template>

<style scoped>
.local-plugins {
  display: grid;
  gap: var(--sl-space-md);
  overflow-wrap: anywhere;
}
header,
.candidate {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--sl-space-sm);
  flex-wrap: wrap;
}
header {
  font-size: 13px;
  color: var(--sl-text-secondary);
}
header span {
  flex: 1;
}
.error {
  color: var(--sl-error);
}
</style>
