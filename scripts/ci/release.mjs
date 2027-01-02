import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { fileURLToPath } from "node:url";

const matrix = JSON.parse(readFileSync(".github/release-matrix.json", "utf8"));

function validateMatrix({ include }) {
  const keys = new Set();
  for (const row of include) {
    const { platform, name, args, rust_target, asset_os, asset_arch, asset_key } = row;
    if (
      !platform ||
      !name ||
      typeof args !== "string" ||
      typeof rust_target !== "string" ||
      !["linux", "macos", "windows"].includes(asset_os) ||
      !["x64", "arm64"].includes(asset_arch) ||
      asset_key !== `${asset_os}-${asset_arch}` ||
      keys.has(asset_key)
    ) {
      throw new Error(`构建矩阵配置无效或重复：${asset_key}`);
    }
    keys.add(asset_key);
  }
  if (!keys.has("linux-x64")) throw new Error("Arch 打包需要 Linux x64 产物");
}

function channelFor(tag, version) {
  if (tag.startsWith("nightly-")) return "nightly";
  if (tag !== `v${version}` && tag !== `sea-lantern-v${version}`) {
    throw new Error(`标签 ${tag} 与项目版本 ${version} 不一致`);
  }
  // 构建元数据中的连字符不代表预发布。
  return version.split("+")[0].includes("-") ? "prerelease" : "stable";
}

function verifyStable(tag, names) {
  const match = /^(?:sea-lantern-)?v(\d+\.\d+\.\d+(?:\+[0-9A-Za-z.-]+)?)$/.exec(tag);
  if (!match) throw new Error(`不是稳定版标签：${tag}`);
  const v = match[1];
  const required = [`sealantern-${v.replaceAll("-", ".")}-1-x86_64.pkg.tar.zst`];
  for (const { asset_os: os, asset_arch: arch } of matrix.include) {
    const prefix = `Sea.Lantern_${v}_`;
    if (os === "linux") {
      required.push(
        `${prefix}${arch === "x64" ? "amd64" : "arm64"}.deb`,
        `${prefix}${arch === "x64" ? "amd64" : "aarch64"}.AppImage`,
        `Sea.Lantern-${v}-1.${arch === "x64" ? "x86_64" : "aarch64"}.rpm`,
      );
    } else if (os === "macos") {
      required.push(
        `${prefix}${arch === "x64" ? "x64" : "aarch64"}.dmg`,
        `${prefix}macos_${arch}_portable.tar.gz`,
      );
    } else {
      required.push(`${prefix}${arch}-setup.exe`, `${prefix}windows_${arch}_portable.zip`);
      if (!names.some((name) => name.startsWith(`${prefix}${arch}_`) && name.endsWith(".msi"))) {
        throw new Error(`缺少 ${arch} MSI 安装包`);
      }
    }
  }
  const missing = required.filter((name) => !names.includes(name));
  if (missing.length) throw new Error(`缺少安装包：${missing.join(", ")}`);
}

function verifyStaged(tag, channel) {
  const root = "release-assets";
  const expected = matrix.include.map((row) => `release-assets-${row.asset_key}`);
  if (channel === "stable") expected.push("arch-package-linux-x64");
  const assets = new Map();
  if (readdirSync(root).length !== expected.length) throw new Error("构建产物目录数量不符");
  for (const dir of expected) {
    const files = readdirSync(`${root}/${dir}`);
    if (!files.length) throw new Error(`构建产物为空：${dir}`);
    for (const name of files) {
      const path = `${root}/${dir}/${name}`;
      const file = statSync(path);
      // Tauri 输出 "Sea Lantern"，GitHub 上传后文件名会变成 "Sea.Lantern"。
      const publishedName = name.replaceAll(" ", ".");
      if (!file.isFile() || !file.size || assets.has(publishedName)) {
        throw new Error(`产物无效或重名：${name}`);
      }
      assets.set(publishedName, path);
    }
  }
  if (channel === "stable") verifyStable(tag, [...assets.keys()]);
  return [...assets.values()];
}

function verifyPublished(tag, release) {
  if (release.tagName !== tag || release.isDraft !== false || release.isPrerelease !== false) {
    throw new Error(`不是已公开的稳定版：${tag}`);
  }
  verifyStable(
    tag,
    release.assets.filter((a) => a.size > 0 && a.state === "uploaded").map((a) => a.name),
  );
}

function downloadNotes(channel, sha) {
  const lines = [
    "## 下载说明",
    "",
    "- Windows：选择 setup.exe 或 MSI 安装包，免安装请选择 windows_x64_portable.zip 或 windows_arm64_portable.zip。",
    "- macOS：Intel 选择 x64.dmg，Apple 芯片选择 aarch64.dmg。免安装版解压 macos_x64_portable.tar.gz 或 macos_arm64_portable.tar.gz 后打开 .app。",
    "- Linux：选择 deb 或 rpm 安装包，也可为 AppImage 添加执行权限后直接运行。",
  ];
  if (channel === "nightly") {
    lines.unshift(
      `基于 main 提交 ${sha.slice(0, 7)} 的预览版，仅在 GitHub 发布，不保证稳定性。`,
      "",
    );
  } else if (channel === "stable") {
    lines.push("- Arch Linux x86_64：下载 *.pkg.tar.zst 后用 `sudo pacman -U <文件名>` 安装。");
  }
  return lines.join("\n");
}

function readRelease(gh, tag) {
  try {
    return JSON.parse(gh("release", "view", tag, "--json", "isDraft,name,body"));
  } catch (error) {
    // 查询失败时不能把网络或权限错误当成「尚未创建」。
    if (error.status === 1 && error.stderr?.trim() === "release not found") return null;
    throw error;
  }
}

export function publish(gh, { tag, version, sha, files }) {
  const channel = channelFor(tag, version);
  const nightly = channel === "nightly";
  if (!nightly) {
    // 构建可能耗时数小时，上传前再次核对远端标签。
    const remote = gh("api", `repos/{owner}/{repo}/commits/refs/tags/${tag}`, "--jq", ".sha");
    if (remote !== sha) throw new Error(`标签已移动：${tag}`);
  }

  const current = readRelease(gh, tag);
  if (current && !current.isDraft) throw new Error(`拒绝覆盖已公开的 Release：${tag}`);
  const flags = [`--prerelease=${channel !== "stable"}`];
  if (!current?.name) {
    const label = nightly ? `Nightly ${tag.slice("nightly-".length)}` : `v${version}`;
    flags.push("--title", `Sea Lantern ${label}`);
  }
  if (!current?.body) flags.push("--notes", downloadNotes(channel, sha));
  if (current) {
    gh("release", "edit", tag, ...flags);
  } else {
    const target = nightly ? ["--target", sha] : ["--verify-tag"];
    gh("release", "create", tag, "--draft", ...flags, ...target);
  }

  try {
    gh("release", "upload", tag, ...files, "--clobber");
  } catch (error) {
    // 保留已有草稿和版本标签，只回收本次创建且仍未公开的草稿。
    if (!current && readRelease(gh, tag)?.isDraft) {
      gh("release", "delete", tag, "-y", ...(nightly ? ["--cleanup-tag"] : []));
    }
    throw error;
  }
  if (nightly) gh("release", "edit", tag, "--draft=false", "--prerelease", "--latest=false");
}

function run(binary, ...args) {
  return execFileSync(binary, args, { encoding: "utf8", stdio: "pipe" }).trim();
}

function main([command, tag, value]) {
  validateMatrix(matrix);
  switch (command) {
    case "plan":
      console.log(`channel=${channelFor(tag, value)}`);
      console.log(`version=${value}`);
      console.log(`matrix=${JSON.stringify(matrix)}`);
      break;
    case "verify-staged":
      verifyStaged(tag, value);
      break;
    case "verify-assets":
      verifyPublished(tag, JSON.parse(readFileSync(0, "utf8")));
      break;
    case "publish": {
      const version = run(process.execPath, "scripts/version.mjs", "verify");
      const files = verifyStaged(tag, channelFor(tag, version));
      const sha = run("git", "rev-parse", "HEAD");
      publish((...args) => run("gh", ...args), { tag, version, sha, files });
      break;
    }
    default:
      throw new Error(
        "用法：release.mjs plan <tag> <version> | verify-staged <tag> <channel> | verify-assets <tag> | publish <tag>",
      );
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main(process.argv.slice(2));
