import { tauriInvoke } from "@api/tauri";

export type PanelSlot = "dashboard" | "settings" | "server";
export type PanelItem =
  | { type: "text" | "metric"; label: string; bind: string }
  | { type: "button"; label: string; action: string }
  | { type: "toggle"; label: string; bind: string; action: string };

export interface PanelSnapshot {
  pluginId: string;
  pluginName: string;
  session: string;
  panel: { id: string; title: string; slot: PanelSlot; serverId?: string; items: PanelItem[] };
  state: Record<string, string | number | boolean>;
  actions: string[];
}

export interface PluginServer {
  id: string;
  name: string;
}
export interface Capability {
  scopeKind?: "server_instance";
  id: string;
  scope?: { kind: string; value: string } | null;
}
export interface LocalPlugin {
  path: string;
  state: "Loaded" | "Enabled";
  manifest: { id: string; name: string; version: string; capabilities: Capability[] };
}
export interface Permissions {
  trusted: boolean;
  grants: Capability[];
}

export const pluginV2 = {
  servers: () => tauriInvoke<PluginServer[]>("plugin_v2_servers"),
  bindServer: (id: string, serverId: string | null) =>
    tauriInvoke<void>("plugin_v2_bind_server", { plugin_id: id, server_id: serverId }),
  discover: () => tauriInvoke<string[]>("plugin_v2_discover"),
  list: () => tauriInvoke<LocalPlugin[]>("plugin_v2_plugins"),
  load: (path: string) => tauriInvoke<LocalPlugin>("plugin_v2_load", { plugin_dir: path }),
  lifecycle: (id: string, operation: "enable" | "disable" | "unload") =>
    tauriInvoke<void>(`plugin_v2_${operation}`, { plugin_id: id }),
  permissions: (id: string) =>
    tauriInvoke<Permissions>("plugin_v2_ui_permissions", { plugin_id: id }),
  trust: (id: string, trusted: boolean) =>
    tauriInvoke<void>("plugin_v2_set_trust", {
      plugin_id: id,
      trust_source: trusted ? "locally_trusted" : "untrusted_local",
    }),
  grant: (id: string, capability: Capability, enabled: boolean) =>
    tauriInvoke<void>(enabled ? "plugin_v2_grant_persistent" : "plugin_v2_revoke_persistent", {
      plugin_id: id,
      capability_id: capability.id,
      scope: capability.scope ?? null,
    }),
  panels: () => tauriInvoke<PanelSnapshot[]>("plugin_v2_ui_panels"),
  action: (snapshot: PanelSnapshot, action: string, value?: boolean) =>
    tauriInvoke<void>("plugin_v2_ui_action", {
      request: {
        pluginId: snapshot.pluginId,
        session: snapshot.session,
        panelId: snapshot.panel.id,
        action,
        value,
      },
    }),
};
