<script setup lang="ts">
import { computed, shallowRef } from "vue";
import type { Capability, PluginServer } from "@api/pluginV2";
import { i18n } from "@language";

const props = defineProps<{
  servers: PluginServer[];
  current?: string;
  enabled: boolean;
  busy: boolean;
  capabilities: Capability[];
}>();
defineEmits<{ bind: [id: string | null] }>();
const authorized = computed(() => props.servers.find((server) => server.id === props.current));
const draft = shallowRef("");
const canBind = computed(
  () => draft.value !== props.current && props.servers.some((server) => server.id === draft.value),
);
</script>

<template>
  <section class="binding">
    <div class="heading">
      <strong>{{ i18n.t("plugin_v2.server") }}</strong>
      <span v-if="current"
        >{{ authorized?.name }} <code>{{ current }}</code></span
      >
    </div>
    <p>{{ i18n.t(enabled ? "plugin_v2.change_notice" : "plugin_v2.binding_notice") }}</p>
    <ul>
      <li v-for="c in capabilities" :key="c.id">
        {{ i18n.t(c.id === "server.status.read" ? "plugin_v2.status" : "plugin_v2.subscribe") }}
        <code>{{ c.id }}</code>
      </li>
    </ul>
    <p v-if="current && !authorized" role="status">{{ i18n.t("plugin_v2.missing") }}</p>
    <p v-else-if="!servers.length" role="status">{{ i18n.t("plugin_v2.empty") }}</p>
    <div class="controls">
      <template v-if="servers.length">
        <select v-model="draft" :aria-label="i18n.t('plugin_v2.pick')" :disabled="busy">
          <option value="" disabled>{{ i18n.t("plugin_v2.pick") }}</option>
          <option
            v-for="server in servers"
            :key="server.id"
            :value="server.id"
            :disabled="server.id === current"
          >
            {{ server.name }} · {{ server.id }}
          </option>
        </select>
        <cmz-button
          size="sm"
          variant="outline"
          :disabled="busy || !canBind"
          @click="$emit('bind', draft)"
        >
          {{ i18n.t(current ? "plugin_v2.switch" : "plugin_v2.bind") }}
        </cmz-button>
      </template>
      <cmz-button
        v-if="current"
        size="sm"
        variant="ghost"
        :disabled="busy"
        @click="$emit('bind', null)"
      >
        {{ i18n.t("plugin_v2.clear") }}
      </cmz-button>
    </div>
  </section>
</template>

<style scoped>
.binding {
  margin-block: var(--sl-space-md);
  padding: var(--sl-space-md);
  background: var(--sl-bg-tertiary);
  border-radius: var(--sl-radius-md);
  font-size: 13px;
}
.heading,
.controls {
  display: flex;
  gap: var(--sl-space-sm);
  align-items: center;
  flex-wrap: wrap;
}
.heading span {
  font-weight: 500;
}
p,
code {
  color: var(--sl-text-secondary);
}
p,
ul {
  margin: var(--sl-space-sm) 0;
}
ul {
  padding-inline-start: 18px;
}
select {
  flex: 1;
  min-width: min(180px, 100%);
  padding: 6px;
  color: var(--sl-text-primary);
  background: var(--sl-bg-primary);
  border: 1px solid var(--sl-border);
  border-radius: var(--sl-radius-sm);
  font: inherit;
}
</style>
