<script setup lang="ts">
import type { PanelSnapshot } from "@api/pluginV2";
import { i18n } from "@language";
import { Puzzle } from "lucide-vue-next";

defineProps<{ snapshot: PanelSnapshot; pending: boolean; failed: boolean }>();
const emit = defineEmits<{ action: [id: string, value?: boolean] }>();
</script>

<template>
  <cmz-card class="plugin-panel">
    <header class="heading">
      <strong>{{ snapshot.panel.title }}</strong>
      <span class="source" :title="snapshot.pluginId">
        <Puzzle :size="13" aria-hidden="true" />{{ snapshot.pluginName }}
      </span>
    </header>
    <div class="items">
      <template v-for="(item, index) in snapshot.panel.items" :key="index">
        <div v-if="item.type === 'metric' || item.type === 'text'" class="field">
          <span class="label">{{ item.label }}</span>
          <span :class="{ metric: item.type === 'metric' }">{{
            snapshot.state[item.bind] ?? "—"
          }}</span>
        </div>
        <cmz-button
          v-else-if="item.type === 'button'"
          size="sm"
          variant="outline"
          :disabled="pending || !snapshot.actions.includes(item.action)"
          @click="emit('action', item.action)"
          >{{ item.label }}</cmz-button
        >
        <label v-else-if="item.type === 'toggle'" class="toggle">
          <span>{{ item.label }}</span>
          <cmz-switch
            :aria-label="item.label"
            :model-value="snapshot.state[item.bind] === true"
            :disabled="pending || !snapshot.actions.includes(item.action)"
            @update:model-value="emit('action', item.action, $event)"
          />
        </label>
      </template>
    </div>
    <p v-if="failed" role="alert" class="error">{{ i18n.t("plugin_v2.action_failed") }}</p>
  </cmz-card>
</template>

<style scoped>
.plugin-panel {
  min-width: 0;
  overflow-wrap: anywhere;
}
.heading,
.items,
.source,
.toggle {
  display: flex;
  align-items: center;
  gap: var(--sl-space-sm);
}
.heading,
.items {
  justify-content: space-between;
  flex-wrap: wrap;
}
.source,
.label {
  font-size: var(--sl-font-size-sm, 13px);
  color: var(--sl-text-secondary);
}
.items {
  margin-top: var(--sl-space-md);
  gap: var(--sl-space-md);
}
.field {
  display: grid;
  gap: 4px;
  min-width: 0;
}
.metric {
  font-size: 24px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
.toggle {
  flex: 1;
  justify-content: space-between;
}
.error {
  color: var(--sl-error);
}
</style>
