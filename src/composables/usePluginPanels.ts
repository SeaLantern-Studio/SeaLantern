import { onActivated, onDeactivated, onMounted, onUnmounted, shallowRef } from "vue";
import { pluginV2, type PanelSnapshot } from "@api/pluginV2";
import { isBrowserEnv } from "@api/tauri";

// Only the visible desktop slot reads snapshots. Do not overlap slow IPC calls or
// let an old response restore panels after a route change or action.
export function usePluginPanels() {
  const panels = shallowRef<PanelSnapshot[]>([]);
  const pending = shallowRef(false);
  const failed = shallowRef("");
  let timer: ReturnType<typeof setTimeout> | undefined;
  let active = false;
  let generation = 0;

  async function refresh() {
    if (!active) return;
    const current = ++generation;
    clearTimeout(timer);
    try {
      const next = await pluginV2.panels();
      if (current === generation) panels.value = next;
    } catch {
      if (current === generation) panels.value = [];
    } finally {
      if (current === generation) timer = setTimeout(refresh, panels.value.length ? 1500 : 5000);
    }
  }

  async function send(snapshot: PanelSnapshot, action: string, value?: boolean) {
    if (!active || pending.value) return;
    pending.value = true;
    failed.value = "";
    const current = ++generation;
    clearTimeout(timer);
    try {
      await pluginV2.action(snapshot, action, value);
    } catch {
      if (current === generation) failed.value = snapshot.session + snapshot.panel.id;
    } finally {
      pending.value = false;
      if (current === generation) await refresh();
    }
  }
  function start() {
    if (active || isBrowserEnv()) return;
    active = true;
    void refresh();
  }
  function stop() {
    active = false;
    generation++;
    clearTimeout(timer);
    panels.value = [];
    failed.value = "";
  }
  onMounted(start);
  onActivated(start);
  onDeactivated(stop);
  onUnmounted(stop);
  return { panels, pending, failed, send };
}
