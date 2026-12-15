import assert from "node:assert/strict";
import { test } from "node:test";
import { createServer } from "vite";
import { createSSRApp, h } from "vue";
import { renderToString } from "vue/server-renderer";

async function startVite(t) {
  const vite = await createServer({
    server: { middlewareMode: true, hmr: false, watch: null },
    optimizeDeps: { noDiscovery: true },
    appType: "custom",
  });
  t.after(() => vite.close());
  return vite;
}

test("插件面板按纯文本渲染，只有注册过的动作可用", async (t) => {
  const vite = await startVite(t);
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

test("动态插件只允许启用已授权且仍可用的实例，固定清单无需选服", async (t) => {
  const vite = await startVite(t);
  const { default: Entry } = await vite.ssrLoadModule(
    "/src/components/plugin/LocalPluginEntry.vue",
  );
  const { i18n } = await vite.ssrLoadModule("/src/language/index.ts");
  i18n.setLocale("zh-CN");
  const id = "server.status.read";
  const dynamic = { id, scopeKind: "server_instance" };
  const fixed = { id, scope: { kind: "server_instance", value: "one" } };
  const inventory = [{ id: "one", name: "<b>Local</b>" }];
  async function render(capability, grants, servers) {
    const app = createSSRApp(Entry, {
      plugin: {
        manifest: { id: "example.test", name: "Test", version: "1", capabilities: [capability] },
        path: "sample",
        state: "Loaded",
      },
      permissions: { trusted: false, grants },
      servers,
      busy: false,
    });
    app.component("cmz-card", (_, { slots }) => h("section", slots.default()));
    app.component("cmz-button", ({ disabled }, { slots }) =>
      h("button", { disabled }, slots.default()),
    );
    return renderToString(app);
  }
  const pending = await render(dynamic, [], inventory);
  assert.match(pending, /<button[^>]*disabled[^>]*>启用<\/button>/);
  assert.match(pending, /&lt;b&gt;Local&lt;\/b&gt;/);
  assert.doesNotMatch(pending, />持久授权</);
  const granted = await render(dynamic, [fixed], inventory);
  assert.match(granted, /<button(?![^>]*disabled)[^>]*>启用<\/button>/);
  const missing = await render(dynamic, [fixed], []);
  assert.match(missing, /<button[^>]*disabled[^>]*>启用<\/button>/);
  assert.match(missing, /<button(?![^>]*disabled)[^>]*>撤销服务器授权<\/button>/);
  const legacy = await render(fixed, [], inventory);
  assert.doesNotMatch(legacy, /<select/);
  assert.match(legacy, />持久授权</);
});
