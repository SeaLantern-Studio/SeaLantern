import assert from "node:assert/strict";
import { readFile, readdir } from "node:fs/promises";
import test from "node:test";

const directory = new URL("../src/language/", import.meta.url);

function flatten(source) {
  const result = new Map();
  const visit = (node, prefix) => {
    for (const [key, value] of Object.entries(node)) {
      if (value && typeof value === "object") visit(value, [...prefix, key]);
      else if (typeof value === "string") result.set([...prefix, key].join("."), value);
    }
  };
  if (source.sealantern && typeof source.sealantern === "object") {
    visit(source.sealantern, []);
  }
  visit(source, []);
  return result;
}

test("信任服务器和迁移新增文案在所有语言中齐全", async () => {
  const files = (await readdir(directory)).filter((name) => name.endsWith(".json"));
  const locales = await Promise.all(
    files.map(async (file) => {
      const source = JSON.parse(await readFile(new URL(file, directory), "utf8"));
      return [file, flatten(source)];
    }),
  );
  const required = [
    "trust_dialog.summary_label",
    "trust_dialog.summary_status_ready",
    "trust_dialog.summary_status_warning",
    "trust_dialog.summary_status_blocking",
    "trust_dialog.step_inspection",
    "trust_dialog.step_config",
    "trust_dialog.step_trust",
    "trust_dialog.section_basic",
    "trust_dialog.section_runtime",
    "trust_dialog.section_startup",
    "legacy_migration.summary_registration_incomplete",
    "legacy_migration.summary_id_conflict",
    "legacy_migration.summary_ignored",
    "legacy_migration.state_registration_incomplete",
    "legacy_migration.state_id_conflict",
    "legacy_migration.state_ignored",
    "legacy_migration.skip_id_conflict",
  ];

  for (const [locale, entries] of locales) {
    for (const key of required) {
      assert.ok(entries.get(key)?.trim(), `${locale} 缺少或留空 ${key}`);
    }
  }
});
