import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";

// Git Bash 的 GNU tar 不支持 ZIP，Windows 使用系统自带的 bsdtar。
const tarPath =
  process.platform === "win32" ? join(process.env.SystemRoot, "System32/tar.exe") : "tar";
const script = resolve("scripts/ci/assets.mjs");

function fixture(t, platform, arch) {
  const cwd = mkdtempSync(join(tmpdir(), "sealantern-assets-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const output = `release-assets-${platform}-${arch}`;
  const tar = (...args) => execFileSync(tarPath, args, { cwd, encoding: "utf8" });

  function write(name) {
    const path = join(cwd, name);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, "fixture");
  }

  function run() {
    return spawnSync(process.execPath, [script, platform, "1.4.0", arch], {
      cwd,
      env: { ...process.env, RUNNER_TEMP: cwd },
      encoding: "utf8",
    });
  }

  function check(bundles, portable, contents) {
    const result = run();
    assert.equal(result.status, 0, result.stderr);
    const expected = portable ? [...bundles, portable] : bundles;
    assert.deepEqual(readdirSync(join(cwd, output)).toSorted(), expected.toSorted());
    if (portable) {
      const files = tar("-tf", join(output, portable))
        .trim()
        .split(/\r?\n/)
        .map((name) => name.replace(/^\.\//, ""))
        .filter((name) => !name.endsWith("/"));
      assert.deepEqual(files.toSorted(), ["LICENSE", "NOTICE", ...contents].toSorted());
    }
  }

  write("LICENSE");
  write("NOTICE");
  return { write, run, check, tar };
}

for (const arch of ["x64", "arm64"]) {
  test(`Linux ${arch} bundles`, (t) => {
    const { write, check } = fixture(t, "linux", arch);
    const deb = `Sea Lantern_1.4.0_${arch === "x64" ? "amd64" : "arm64"}.deb`;
    const image = `Sea Lantern_1.4.0_${arch === "x64" ? "amd64" : "aarch64"}.AppImage`;
    const rpm = `Sea Lantern-1.4.0-1.${arch === "x64" ? "x86_64" : "aarch64"}.rpm`;
    write(`target/release/bundle/deb/${deb}`);
    write(`target/release/bundle/appimage/${image}`);
    write(`target/release/bundle/rpm/${rpm}`);
    check([deb, image, rpm]);
  });
}

const deb = "target/release/bundle/deb/Sea Lantern_1.4.0_amd64.deb";
for (const [reason, files] of Object.entries({
  prerelease: [deb.replace("1.4.0", "1.4.0-rc.1")],
  ambiguous: [deb, `src-tauri/${deb}`],
  arm64: [deb.replace("amd64", "arm64")],
})) {
  test(`Linux x64 rejects ${reason} bundles`, (t) => {
    const { write, run } = fixture(t, "linux", "x64");
    files.forEach(write);
    write("target/release/bundle/appimage/Sea Lantern_1.4.0_amd64.AppImage");
    write("target/release/bundle/rpm/Sea Lantern-1.4.0-1.x86_64.rpm");
    const result = run();
    assert.equal(result.status, 1);
    assert.match(result.stderr, /\.deb/);
  });
}

for (const archive of [false, true]) {
  test(`macOS portable from ${archive ? ".app.tar.gz" : ".app"}`, (t) => {
    const { write, check, tar } = fixture(t, "macos", "arm64");
    const bundle = "target/aarch64-apple-darwin/release/bundle";
    const dmg = "Sea Lantern_1.4.0_aarch64.dmg";
    const binary = "Sea Lantern.app/Contents/MacOS/sealantern";
    write(`${bundle}/dmg/${dmg}`);
    if (archive) {
      const path = `${bundle}/macos/Sea Lantern.app.tar.gz`;
      write(path);
      write(`nested/${binary}`);
      tar("-czf", path, "nested");
    } else {
      write(`${bundle}/macos/${binary}`);
    }
    check([dmg], "Sea.Lantern_1.4.0_macos_arm64_portable.tar.gz", [binary]);
  });
}

test(
  "Windows portable includes runtime and notification icon",
  { skip: process.platform !== "win32" },
  (t) => {
    const { write, check } = fixture(t, "windows", "x64");
    const msi = "Sea Lantern_1.4.0_x64_zh-CN.msi";
    const setup = "Sea Lantern_1.4.0_x64-setup.exe";
    const dir = "src-tauri/target/release";
    write(`${dir}/bundle/msi/${msi}`);
    write(`${dir}/bundle/nsis/${setup}`);
    write(`${dir}/sealantern.exe`);
    write(`${dir}/WebView2Loader.dll`);
    write(`${dir}/sealantern.pdb`);
    write("src-tauri/icons/128x128.png");
    check([msi, setup], "Sea.Lantern_1.4.0_windows_x64_portable.zip", [
      "sealantern.exe",
      "WebView2Loader.dll",
      "icons/128x128.png",
    ]);
  },
);
