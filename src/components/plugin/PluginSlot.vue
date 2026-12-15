<script setup lang="ts">
import { computed } from "vue";
import type { PanelSlot } from "@api/pluginV2";
import { usePluginPanels } from "@composables/usePluginPanels";
import PluginComponentRenderer from "./PluginComponentRenderer.vue";

const props = defineProps<{ placement: PanelSlot; serverId?: string }>();
const { panels, pending, failed, send } = usePluginPanels();
const visible = computed(() =>
  panels.value.filter(
    ({ panel }) =>
      panel.slot === props.placement &&
      (panel.slot !== "server" || (!!props.serverId && props.serverId === panel.serverId)),
  ),
);
</script>

<template>
  <div
    v-if="visible.length"
    class="plugin-slot"
    :class="{ 'server-panels': placement === 'server' }"
  >
    <PluginComponentRenderer
      v-for="entry in visible"
      :key="entry.session + entry.panel.id"
      :snapshot="entry"
      :pending="pending"
      :failed="failed === entry.session + entry.panel.id"
      @action="(action, value) => send(entry, action, value)"
    />
  </div>
</template>

<style scoped>
.plugin-slot {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 320px), 1fr));
  gap: var(--sl-space-md);
}
.server-panels {
  max-height: 28%;
  overflow: auto;
  flex-shrink: 0;
}
</style>
