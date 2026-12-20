// 用法（在仓库根目录）：
//   node scripts/seed-legacy-migration-test.cjs
//   $env:SEALANTERN_DATA_DIR="..." ; node scripts/seed-legacy-migration-test.cjs
// 该脚本会修改目标数据目录，执行前请先退出 Tauri。
// 为真实后端生成一套旧版服务器列表 + 测试实例目录（便携版数据目录 target\debug）
const fs = require("fs");
const path = require("path");

const dataDir = process.env.SEALANTERN_DATA_DIR
  ? path.resolve(process.env.SEALANTERN_DATA_DIR)
  : path.resolve(__dirname, "..", "target", "debug");
const serversRoot = path.join(dataDir, "test_legacy_servers");
const legacyFile = path.join(dataDir, "sea_lantern_servers.json");
const settingsFile = path.join(dataDir, "settings.json");

// 先把上次测试写入 settings 的信任/附加目录，以及归档后的旧文件清掉
function cleanupSettings() {
  const fixtureIds = new Set(["11111111-2222-4333-8444-555555555555"]);
  if (fs.existsSync(serversRoot)) {
    const walk = (dir) => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) walk(full);
        else if (entry.name === "sl.json") {
          try {
            const doc = JSON.parse(fs.readFileSync(full, "utf8"));
            if (typeof doc.id === "string") fixtureIds.add(doc.id);
          } catch {
            // 损坏文档忽略
          }
        }
      }
    };
    walk(serversRoot);
  }
  if (!fs.existsSync(settingsFile)) return;
  const settings = JSON.parse(fs.readFileSync(settingsFile, "utf8"));
  if (settings.registry) {
    settings.registry.trusted_instances = (settings.registry.trusted_instances || []).filter(
      (id) => !fixtureIds.has(id),
    );
    settings.registry.extra_server_dirs = (settings.registry.extra_server_dirs || []).filter(
      (dir) => {
        const normalized = path.resolve(dir);
        return !(
          normalized === path.resolve(serversRoot) ||
          normalized.startsWith(path.resolve(serversRoot) + path.sep)
        );
      },
    );
  }
  delete settings.legacy_migration_dismissed;
  fs.writeFileSync(settingsFile, JSON.stringify(settings, null, 2));
}

cleanupSettings();
for (const name of fs.readdirSync(dataDir)) {
  if (name.startsWith("sea_lantern_servers.json.migrated")) {
    fs.rmSync(path.join(dataDir, name), { recursive: true, force: true });
  }
}

// 清掉上次生成的测试目录，避免旧的 sl.json 干扰状态检测
fs.rmSync(serversRoot, { recursive: true, force: true });

function ensureDir(p) {
  fs.mkdirSync(p, { recursive: true });
}

function writeText(p, content) {
  ensureDir(path.dirname(p));
  fs.writeFileSync(p, content);
}

function documentJson({ id, name, mode = "jar", target = "server.jar", command = null }) {
  return JSON.stringify(
    {
      schema_version: 1,
      id,
      name,
      aliases: [],
      core: { type: "paper", version: "" },
      mc_version: "",
      required_java: null,
      startup: {
        mode,
        target: mode === "custom" ? null : target,
        custom_command: command,
        custom_executable: null,
        custom_arguments: [],
        java_path: null,
        jvm_args: [],
        memory_mib: { min: 512, max: 2048 },
        port: 25566,
      },
      cron: [],
      server_metadata: null,
      created_at_unix_secs: null,
      last_started_at_unix_secs: null,
    },
    null,
    2,
  );
}

// 1) 可迁移：Paper 服务端（jar 在子目录内）
const paperDir = path.join(serversRoot, "paper");
writeText(path.join(paperDir, "libs", "paper-1.20.4.jar"), "fake-jar");

// 2) 可迁移：Fabric 服务端（目录内 jar）
const fabricDir = path.join(serversRoot, "fabric");
writeText(path.join(fabricDir, "server.jar"), "fake-jar");

// 3) 可迁移：自定义启动命令
const customDir = path.join(serversRoot, "custom-start");
writeText(path.join(customDir, "start.bat"), "@echo off\r\njava -jar server.jar\r\n");

// 4) 可迁移：id 与现有受信任实例冲突（迁移时应重新分配）
const conflictDir = path.join(serversRoot, "id-conflict");
writeText(path.join(conflictDir, "server.jar"), "fake-jar");

// 5) 已迁移且已受信任：使用现有真实实例目录，迁移时跳过 already_migrated
const instancesDir = path.join(dataDir, "instances");
const existingInstanceDir = fs
  .readdirSync(instancesDir)
  .map((name) => path.join(instancesDir, name))
  .find((dir) => fs.existsSync(path.join(dir, "sl.json")));
if (!existingInstanceDir) throw new Error("找不到现有实例目录（instances/*/sl.json）");
const existingDocument = JSON.parse(
  fs.readFileSync(path.join(existingInstanceDir, "sl.json"), "utf8"),
);
const existingId = existingDocument.id;

// 6) 目录内已有 sl.json 但尚未受信任：迁移时补登记并计入 migrated（中断恢复）
const recoverDir = path.join(serversRoot, "recover-untrusted");
const recoverId = "11111111-2222-4333-8444-555555555555";
writeText(path.join(recoverDir, "server.jar"), "fake-jar");
writeText(
  path.join(recoverDir, "sl.json"),
  documentJson({ id: recoverId, name: "Recovered Server" }),
);

// 7) 目录缺失：不创建 missingDir
const missingDir = path.join(serversRoot, "missing-dir");

// 8) 无效：目录存在，但 jar 模式没有可用启动目标
const invalidDir = path.join(serversRoot, "invalid-no-jar");
writeText(path.join(invalidDir, "README.txt"), "no jar here\n");

// 9) 创建失败：sl.json 被一个同名目录占住，写入文档时失败
const createFailedDir = path.join(serversRoot, "create-failed");
writeText(path.join(createFailedDir, "server.jar"), "fake-jar");
ensureDir(path.join(createFailedDir, "sl.json"));

const servers = [
  {
    id: "aaaaaaaa-0000-4000-8000-000000000001",
    name: "Paper Server",
    core_type: "paper",
    core_version: "1.20.4",
    mc_version: "1.20.4",
    path: paperDir,
    jar_path: path.join(paperDir, "libs", "paper-1.20.4.jar"),
    startup_mode: "jar",
    custom_command: null,
    java_path: "D:\\Java\\jdk-17\\bin\\java.exe",
    max_memory: 2048,
    min_memory: 512,
    jvm_args: ["-XX:+UseG1GC"],
    port: 25565,
    created_at: 1700000000,
    last_started_at: null,
  },
  {
    id: "aaaaaaaa-0000-4000-8000-000000000002",
    name: "Fabric Survival",
    core_type: "fabric",
    core_version: "0.15.0",
    mc_version: "1.20.1",
    path: fabricDir,
    jar_path: path.join(fabricDir, "server.jar"),
    startup_mode: "jar",
    custom_command: null,
    java_path: "D:\\Java\\jdk-17\\bin\\java.exe",
    max_memory: 4096,
    min_memory: 1024,
    jvm_args: [],
    port: 25567,
    created_at: 1700000100,
    last_started_at: null,
  },
  {
    id: "aaaaaaaa-0000-4000-8000-000000000003",
    name: "Custom Start Script",
    core_type: "",
    core_version: "",
    mc_version: "",
    path: customDir,
    jar_path: "",
    startup_mode: "custom",
    custom_command: "start.bat",
    java_path: "",
    max_memory: 0,
    min_memory: 0,
    jvm_args: [],
    port: 0,
    created_at: 0,
    last_started_at: null,
  },
  {
    id: existingId,
    name: "ID Conflict With Existing Instance",
    core_type: "paper",
    core_version: "",
    mc_version: "",
    path: conflictDir,
    jar_path: path.join(conflictDir, "server.jar"),
    startup_mode: "jar",
    custom_command: null,
    java_path: "",
    max_memory: 2048,
    min_memory: 512,
    jvm_args: [],
    port: 25570,
    created_at: 0,
    last_started_at: null,
  },
  {
    id: existingId,
    name: `${existingDocument.name} (已迁移)`,
    core_type: existingDocument.core?.type || "",
    core_version: existingDocument.core?.version || "",
    mc_version: existingDocument.mc_version || "",
    path: existingInstanceDir,
    jar_path: path.join(existingInstanceDir, "server.jar"),
    startup_mode: "jar",
    custom_command: null,
    java_path: "",
    max_memory: 2048,
    min_memory: 512,
    jvm_args: [],
    port: existingDocument.startup?.port || 25565,
    created_at: 0,
    last_started_at: null,
  },
  {
    id: recoverId,
    name: "Recovered Server",
    core_type: "paper",
    core_version: "",
    mc_version: "",
    path: recoverDir,
    jar_path: path.join(recoverDir, "server.jar"),
    startup_mode: "jar",
    custom_command: null,
    java_path: "",
    max_memory: 2048,
    min_memory: 512,
    jvm_args: [],
    port: 25566,
    created_at: 0,
    last_started_at: null,
  },
  {
    id: "aaaaaaaa-0000-4000-8000-000000000007",
    name: "Old Test Server",
    core_type: "vanilla",
    core_version: "1.19.2",
    mc_version: "1.19.2",
    path: missingDir,
    jar_path: path.join(missingDir, "server.jar"),
    startup_mode: "jar",
    custom_command: null,
    java_path: "",
    max_memory: 1024,
    min_memory: 512,
    jvm_args: [],
    port: 25568,
    created_at: 0,
    last_started_at: null,
  },
  {
    id: "aaaaaaaa-0000-4000-8000-000000000008",
    name: "Broken Project",
    core_type: "forge",
    core_version: "1.20.1",
    mc_version: "1.20.1",
    path: invalidDir,
    jar_path: "",
    startup_mode: "jar",
    custom_command: null,
    java_path: "",
    max_memory: 2048,
    min_memory: 512,
    jvm_args: [],
    port: 25569,
    created_at: 0,
    last_started_at: null,
  },
  {
    id: "aaaaaaaa-0000-4000-8000-000000000009",
    name: "Create Failed Project",
    core_type: "paper",
    core_version: "1.20.4",
    mc_version: "1.20.4",
    path: createFailedDir,
    jar_path: path.join(createFailedDir, "server.jar"),
    startup_mode: "jar",
    custom_command: null,
    java_path: "",
    max_memory: 2048,
    min_memory: 512,
    jvm_args: [],
    port: 25571,
    created_at: 0,
    last_started_at: null,
  },
];

writeText(legacyFile, JSON.stringify(servers, null, 2));

console.log("legacy list:", legacyFile);
console.log("servers root:", serversRoot);
console.log("existing trusted instance:", existingInstanceDir, "id:", existingId);
console.log("entries:", servers.length);
