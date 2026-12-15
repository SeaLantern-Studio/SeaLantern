<script setup lang="ts">
import { computed } from "vue";
import {
  pluginV2,
  type LocalPlugin,
  type Capability,
  type Permissions,
  type PluginServer,
} from "@api/pluginV2";
import ServerBinding from "./ServerBinding.vue";
import { i18n } from "@language";

const props = defineProps<{
  plugin: LocalPlugin;
  permissions: Permissions;
  servers: PluginServer[];
  busy: boolean;
}>();
const emit = defineEmits<{ run: [operation: () => Promise<unknown>] }>();
const manifest = computed(() => props.plugin.manifest);
const enabled = computed(() => props.plugin.state === "Enabled");
const dynamic = computed(() =>
  manifest.value.capabilities.filter((c) => c.scopeKind === "server_instance"),
);
const current = computed(
  () =>
    props.permissions.grants.find(
      (grant) =>
        grant.scope?.kind === "server_instance" && dynamic.value.some((c) => c.id === grant.id),
    )?.scope?.value,
);
const needsServer = computed(
  () => dynamic.value.length > 0 && !props.servers.some((s) => s.id === current.value),
);
const capabilities = computed(() =>
  manifest.value.capabilities
    .filter((c) => !c.scopeKind)
    .map((capability) => {
      const { id, scope } = capability;
      const storage =
        (id === "plugin.storage.read" || id === "plugin.storage.write") &&
        scope?.kind === "plugin_data" &&
        scope.value === manifest.value.id;
      const server =
        (id === "server.lifecycle.subscribe" || id === "server.status.read") &&
        scope?.kind === "server_instance";
      const granted = props.permissions.grants.some(
        (grant) =>
          grant.id === id &&
          grant.scope?.kind === scope?.kind &&
          grant.scope?.value === scope?.value,
      );
      return { capability, storage, grantable: storage || server, granted };
    }),
);

function setGrant(capability: Capability, grant: boolean) {
  emit("run", () => pluginV2.grant(manifest.value.id, capability, grant));
}
function lifecycle(operation: "enable" | "disable" | "unload") {
  emit("run", () => pluginV2.lifecycle(manifest.value.id, operation));
}
</script>

<template>
  <cmz-card>
    <div class="row">
      <div class="identity">
        <strong>{{ manifest.name }} · {{ manifest.version }}</strong>
        <code>{{ manifest.id }}</code>
        <small>{{ plugin.path }}</small>
      </div>
      <cmz-button
        size="sm"
        :disabled="busy || (!enabled && needsServer)"
        @click="lifecycle(enabled ? 'disable' : 'enable')"
      >
        {{ i18n.t(enabled ? "plugin_v2.disable" : "plugin_v2.enable") }}
      </cmz-button>
      <cmz-button
        size="sm"
        variant="ghost"
        :disabled="busy || enabled"
        @click="lifecycle('unload')"
      >
        {{ i18n.t("plugin_v2.unload") }}
      </cmz-button>
    </div>
    <ServerBinding
      v-if="dynamic.length"
      :key="current"
      :servers="servers"
      :current="current"
      :capabilities="dynamic"
      :busy="busy"
      :enabled="enabled"
      @bind="(server) => emit('run', () => pluginV2.bindServer(manifest.id, server))"
    />
    <div v-if="permissions.trusted || capabilities.some((c) => c.storage)" class="row">
      <span>{{ i18n.t("plugin_v2.storage") }}</span>
      <cmz-button
        size="sm"
        variant="outline"
        :disabled="busy"
        @click="emit('run', () => pluginV2.trust(manifest.id, !permissions.trusted))"
      >
        {{ i18n.t(permissions.trusted ? "plugin_v2.untrust" : "plugin_v2.trust") }}
      </cmz-button>
    </div>
    <div
      v-for="{ capability, grantable, granted } in capabilities"
      :key="JSON.stringify(capability)"
      class="row"
    >
      <code
        >{{ capability.id }}
        <small v-if="capability.scope"
          >{{ capability.scope.kind }} · {{ capability.scope.value }}</small
        ></code
      >
      <cmz-button
        v-if="grantable || granted"
        size="sm"
        variant="outline"
        :disabled="busy"
        @click="setGrant(capability, !granted)"
      >
        {{ i18n.t(granted ? "plugin_v2.revoke" : "plugin_v2.grant") }}
      </cmz-button>
    </div>
  </cmz-card>
</template>

<style scoped>
.row {
  display: flex;
  align-items: center;
  gap: var(--sl-space-sm);
  flex-wrap: wrap;
  font-size: 13px;
}
.row + .row {
  margin-top: var(--sl-space-sm);
  padding-top: var(--sl-space-sm);
  border-top: 1px solid var(--sl-border);
}
.row > :first-child {
  flex: 1;
  min-width: 0;
}
.identity {
  display: grid;
  gap: 4px;
}
strong {
  font-size: 16px;
}
small {
  color: var(--sl-text-secondary);
  font-size: 12px;
}
</style>
