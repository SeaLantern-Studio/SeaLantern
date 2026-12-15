import assert from "node:assert/strict";
import { test } from "node:test";
import { createServer } from "vite";
import { createSSRApp, h } from "vue";
import { renderToString } from "vue/server-renderer";

test("插件面板按纯文本渲染，只有注册过的动作可用", async (t) => {
  const vite = await createServer({
    server: { middlewareMode: true, hmr: false, watch: null },
    optimizeDeps: { noDiscovery: true },
    appType: "custom",
  });
  t.after(() => vite.close());
  const { default: Renderer } = await vite.ssrLoadModule(
    "/src/components/plugin/PluginComponentRenderer.vue",
  );
  const snapshot = {
    pluginName: "Sample",
    pluginId: "example.test",
    session: "session",
    panel: {
      id: "a",
      slot: "dashboard",
      title: "<script>test</script>",
      items: [
        { type: "metric", label: "Count", bind: "count" },
        { type: "text", label: "Note", bind: "text" },
        { type: "button", label: "Show", action: "show" },
        { type: "button", label: "Missing", action: "unknown" },
        { type: "toggle", label: "Pause", bind: "paused", action: "pause" },
      ],
    },
    state: { count: 0, paused: true, text: "<img src=x>" },
    actions: ["show", "pause"],
  };
  const app = createSSRApp(Renderer, { snapshot, pending: false, failed: false });
  app.component("cmz-card", (_, { slots }) => h("section", slots.default()));
  app.component("cmz-button", ({ disabled }, { slots }) =>
    h("button", { disabled }, slots.default()),
  );
  app.component("cmz-switch", (props) =>
    h("input", { type: "checkbox", checked: props["model-value"] }),
  );
  const html = await renderToString(app);
  assert.match(html, /<input[^>]*checked/);
  assert.match(html, /&lt;script&gt;test&lt;\/script&gt;/);
  assert.match(html, /&lt;img src=x&gt;/);
  assert.match(html, />0<\/span>/);
  assert.match(html, /<button(?![^>]*disabled)[^>]*>Show<\/button>/);
  assert.match(html, /<button[^>]*disabled[^>]*>Missing<\/button>/);
});
