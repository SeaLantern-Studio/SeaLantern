import { execFileSync } from "node:child_process";
import { copyFileSync, globSync, lstatSync, mkdirSync, readdirSync } from "node:fs";
import { basename, dirname, join, resolve, sep } from "node:path";

const [platform, version, arch] = process.argv.slice(2);
if (
  process.argv.length !== 5 ||
  !["linux", "macos", "windows"].includes(platform) ||
  !/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(version) ||
  !["x64", "arm64"].includes(arch)
) {
  throw new Error("用法：assets.mjs <linux|macos|windows> <version> <x64|arm64>");
}

const { RUNNER_TEMP } = process.env;
if (!RUNNER_TEMP) throw new Error("未设置 RUNNER_TEMP");
const key = `${platform}-${arch}`;
const assets = resolve(RUNNER_TEMP, `release-assets-${key}`);
const portable = resolve(RUNNER_TEMP, `portable-${key}`);
const portableName = join(assets, `Sea.Lantern_${version}_${platform}_${arch}_portable`);
const release = "{target,src-tauri/target}/{release,*/release}";
const bundle = `${release}/bundle`;
const tar = process.platform === "win32" ? join(process.env.SystemRoot, "System32/tar.exe") : "tar";

function unique(paths, label) {
  if (paths.length !== 1) {
    throw new Error(`${label} 应有一个匹配项，实际 ${paths.length} 个：${paths.join(", ")}`);
  }
  return paths[0];
}

function collect(dir, extension = dir) {
  // 以版本两端的分隔符匹配，避免把 1.4.00 或 1.4.0-rc.1 当成 1.4.0。
  const marker = dir === "rpm" ? `-${version}-1.` : `_${version}_`;
  const pattern = `${bundle}/${dir}/*${marker}*.${extension}`;
  const file = unique(globSync(pattern), pattern);
  const name = basename(file);
  const suffix = name.split(marker).at(-1);
  const expected = arch === "x64" ? /^(x64|amd64|x86_64)[_.-]/i : /^(arm64|aarch64)[_.-]/i;
  if (!expected.test(suffix)) throw new Error(`安装包架构与 ${arch} 不一致：${name}`);
  const stat = lstatSync(file);
  if (!stat.isFile() || !stat.size) throw new Error(`安装包无效：${file}`);
  copyFileSync(file, join(assets, name));
}

function windowsPortable() {
  const exe = unique(globSync(`${release}/sealantern.exe`), "sealantern.exe");
  const dir = dirname(exe);
  for (const file of [basename(exe), ...readdirSync(dir).filter((name) => /\.dll$/i.test(name))]) {
    copyFileSync(join(dir, file), join(portable, file));
  }
  for (const file of ["LICENSE", "NOTICE"]) copyFileSync(file, join(portable, file));
  // 系统通知按此相对路径查找图标。
  mkdirSync(join(portable, "icons"));
  copyFileSync("src-tauri/icons/128x128.png", join(portable, "icons/128x128.png"));

  const zip = `${portableName}.zip`;
  const files = readdirSync(portable);
  if (process.platform === "win32") {
    execFileSync(tar, ["-a", "-cf", zip, ...files], { cwd: portable });
  } else {
    execFileSync("zip", ["-rq", zip, ...files], { cwd: portable });
  }
}

function macosPortable() {
  let apps = globSync(`${bundle}/macos/*.app`);
  if (!apps.length) {
    const archive = unique(globSync(`${bundle}/macos/*.app.tar.gz`), "macOS .app.tar.gz");
    execFileSync(tar, ["-xzf", archive, "-C", portable]);
    apps = globSync("**/*.app", { cwd: portable })
      .filter(
        (file) =>
          !dirname(file)
            .split(sep)
            .some((part) => part.endsWith(".app")),
      )
      .map((file) => join(portable, file));
  }
  const app = unique(apps, "macOS .app");
  if (!lstatSync(app).isDirectory()) throw new Error(`无效应用目录：${app}`);
  // 从 .app 的父目录直接归档，保留内部符号链接和可执行权限。
  execFileSync(tar, [
    "-czf",
    `${portableName}.tar.gz`,
    "LICENSE",
    "NOTICE",
    "-C",
    dirname(app),
    basename(app),
  ]);
}

mkdirSync(assets);
mkdirSync(portable);
switch (platform) {
  case "linux":
    collect("appimage", "AppImage");
    collect("deb");
    collect("rpm");
    break;
  case "macos":
    collect("dmg");
    macosPortable();
    break;
  case "windows":
    collect("msi");
    collect("nsis", "exe");
    windowsPortable();
    break;
}
console.log(`${key} 构建产物：${readdirSync(assets).join(", ")}`);
