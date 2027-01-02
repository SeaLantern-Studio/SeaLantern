import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { publish } from "../scripts/ci/release.mjs";

function run(args, { cwd, input } = {}) {
  return spawnSync(process.execPath, [resolve("scripts/ci/release.mjs"), ...args], {
    cwd,
    input,
    encoding: "utf8",
  });
}

test("release requires matching versions and preserves prerelease suffixes", () => {
  const rc = run(["plan", "sea-lantern-v1.4.0-rc.1", "1.4.0-rc.1"]);
  assert.equal(rc.status, 0, rc.stderr);
  assert.match(rc.stdout, /channel=prerelease\nversion=1\.4\.0-rc\.1\n/);
  assert.equal(run(["plan", "v1.4.0", "1.3.1"]).status, 1);
  assert.match(run(["plan", "v1.4.0+build-1", "1.4.0+build-1"]).stdout, /channel=stable/);
  assert.match(run(["plan", "nightly-20270101-abc1234", "1.4.0"]).stdout, /channel=nightly/);
});

const bundles = {
  "release-assets-linux-x64": ["_amd64.deb", "_amd64.AppImage", "-1.x86_64.rpm"],
  "release-assets-linux-arm64": ["_arm64.deb", "_aarch64.AppImage", "-1.aarch64.rpm"],
  "release-assets-macos-x64": ["_x64.dmg", "_macos_x64_portable.tar.gz"],
  "release-assets-macos-arm64": ["_aarch64.dmg", "_macos_arm64_portable.tar.gz"],
  "release-assets-windows-x64": ["_x64-setup.exe", "_x64_zh-CN.msi", "_windows_x64_portable.zip"],
  "release-assets-windows-arm64": [
    "_arm64-setup.exe",
    "_arm64_zh-CN.msi",
    "_windows_arm64_portable.zip",
  ],
};

test("staging and distribution agree on GitHub asset names", (t) => {
  const cwd = mkdtempSync(join(tmpdir(), "sealantern-ci-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  mkdirSync(join(cwd, ".github"));
  copyFileSync(".github/release-matrix.json", join(cwd, ".github/release-matrix.json"));
  const assets = [];
  function add(dir, name) {
    const folder = join(cwd, "release-assets", dir);
    mkdirSync(folder, { recursive: true });
    writeFileSync(join(folder, name), "bundle");
    assets.push({ name: name.replaceAll(" ", "."), size: 6, state: "uploaded" });
  }

  for (const [dir, suffixes] of Object.entries(bundles)) {
    for (const suffix of suffixes) {
      const prefix = suffix.includes("portable") ? "Sea.Lantern" : "Sea Lantern";
      add(dir, `${prefix}${suffix.endsWith(".rpm") ? "-" : "_"}1.4.0${suffix}`);
    }
  }
  const tagName = "v1.4.0";
  const staged = () => run(["verify-staged", tagName, "stable"], { cwd });
  const published = (overrides = {}) =>
    run(["verify-assets", tagName], {
      input: JSON.stringify({ tagName, isDraft: false, isPrerelease: false, assets, ...overrides }),
    });

  assert.equal(staged().status, 1);
  assert.equal(published().status, 1);
  add("arch-package-linux-x64", "sealantern-1.4.0-1-x86_64.pkg.tar.zst");
  assert.equal(staged().status, 0);
  assert.equal(published().status, 0);
  assert.equal(published({ isDraft: true }).status, 1);
  assert.equal(published({ isPrerelease: true }).status, 1);
  assets[0].state = "starter";
  assert.equal(published().status, 1);
  add("release-assets-linux-x64", "Sea.Lantern_1.4.0_amd64.deb");
  assert.match(staged().stderr, /重名/);
});

const release = { tag: "v1.4.0", version: "1.4.0", sha: "abc1234", files: ["Sea Lantern.deb"] };

function github({ current, remote = release.sha, failUpload = false } = {}) {
  const writes = [];
  function gh(command, action, tag, ...args) {
    if (command === "api") return remote;
    if (action === "view") {
      if (current) return JSON.stringify(current);
      throw Object.assign(new Error("missing"), { status: 1, stderr: "release not found\n" });
    }
    writes.push([action, tag, ...args]);
    if (action === "create") current = { isDraft: true };
    if (action === "upload" && failUpload) throw new Error("upload failed");
  }
  return { gh, writes };
}

test("stable release stays a draft and retries preserve notes", () => {
  const fresh = github();
  publish(fresh.gh, release);
  const [create, upload] = fresh.writes;
  assert.ok(create.includes("--draft") && create.includes("--verify-tag"));
  assert.deepEqual(upload, ["upload", release.tag, ...release.files, "--clobber"]);
  assert.equal(fresh.writes.length, 2);

  const retry = github({ current: { isDraft: true, name: "Title", body: "Notes" } });
  publish(retry.gh, release);
  assert.deepEqual(retry.writes[0], ["edit", release.tag, "--prerelease=false"]);
});

test("moved tags and public releases block uploads", () => {
  for (const client of [github({ remote: "old" }), github({ current: { isDraft: false } })]) {
    assert.throws(() => publish(client.gh, release), /标签已移动|拒绝覆盖/);
    assert.deepEqual(client.writes, []);
  }
});

test("nightly goes public only after upload", () => {
  const nightly = { ...release, tag: "nightly-20270101-abc1234" };
  const { gh, writes } = github();
  publish(gh, nightly);
  assert.deepEqual(
    writes.map(([action]) => action),
    ["create", "upload", "edit"],
  );
  assert.ok(writes[0].includes("--draft") && writes[0].includes(nightly.sha));
  assert.ok(writes[2].includes("--draft=false") && writes[2].includes("--latest=false"));
});

test("failed uploads clean up new drafts only", () => {
  for (const current of [undefined, { isDraft: true }]) {
    const { gh, writes } = github({ current, failUpload: true });
    assert.throws(() => publish(gh, release), /upload failed/);
    const removed = writes.filter(([action]) => action === "delete");
    assert.deepEqual(removed, current ? [] : [["delete", release.tag, "-y"]]);
  }
});
