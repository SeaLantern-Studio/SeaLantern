---
name: network-client-usage
description: 引导在 crates/application 层统一使用进程级全局网络客户端（global_client / ClientProvider）与下载管理器（DownloadManager / CoreDownloadService）的规范。使用场景：新增联网的业务服务、改造现有服务使其跟随全局代理、需要创建/查询/取消下载任务、判断某个位置应该直接获取客户端还是注入 provider、审查是否违反“请求时获取、不缓存固定客户端、插件客户端独立”等约定。Also use when writing or reviewing Rust code that touches sealantern_infra::net or sealantern_infra::download so the producer stays on the global proxy path.
---

# 全局网络客户端与下载管理器使用指南（中文版）

> 本文件为中文参考版，主入口见 `../SKILL.md`（英文版）。

本仓库的进程级网络能力由 `crates/infra` 统一管理。代理策略（Adaptive / Preserve / Manual / Disabled）由
上层设置与系统代理轮询写入全局网络运行时，业务层只负责“读取当时的全局客户端”并发起请求。

## 核心原则

1. **唯一来源**：生产代码只从 `global_client()` 或 `global_client_provider()` 获取客户端，禁止自行
   `NetClient::from_config` / `reqwest::Client::builder`。
2. **请求时获取**：每次发请求（或每次创建下载任务）前获取一次客户端；服务构造时不得缓存固定 `NetClient`。
3. **注入 provider，不注入 client**：需要依赖注入的服务，传入 `ClientProvider`（函数式获取器），由测试注入假 provider。
4. **插件例外**：插件专用网络必须使用独立 `PluginNetworkClient`（DNS/IP 固定、SSRF 防护、请求头白名单），不要迁移到全局客户端。
5. **错误传播**：`global_client()` 返回 `Result<NetClient, NetError>`，用 `?` 传播，禁止 `unwrap`/`expect`。

## 1. 如何使用全局客户端

### 直接获取（简单调用）

```rust
use sealantern_infra::net::global_client;

async fn fetch_text(url: &str) -> Result<String, NetError> {
    let client = global_client()?; // 每次请求前获取当前全局客户端
    let response = client.get(url)?.send().await?;
    let body = response
        .text()
        .await
        .map_err(|error| NetError::Request(format!("读取响应正文失败: {error}")))?;
    Ok(body)
}
```

关键类型与函数：

```rust
// crates/infra/src/net/runtime.rs
pub fn global_client() -> Result<NetClient, NetError>;                    // 获取当前全局客户端
pub type ClientProvider = Box<dyn Fn() -> Result<NetClient, NetError> + Send + Sync>;
pub fn global_client_provider() -> ClientProvider;                         // 默认 provider
```

`NetClient` 是廉价 clone（内部持有 `reqwest::Client` 与重试策略），每次返回的都是“当前代理策略”对应的客户端。
代理设置或系统代理变化导致运行时重建客户端后，下一次 `global_client()` 自动拿到新客户端。

### 服务注入 provider（推荐用于长生命周期服务）

```rust
use std::sync::Arc;
use sealantern_infra::net::{global_client_provider, ClientProvider, NetClient, NetError};

struct MarketService {
    client_provider: ClientProvider,
}

impl MarketService {
    fn new() -> Self {
        Self { client_provider: global_client_provider() }
    }

    fn with_provider(client_provider: ClientProvider) -> Self {
        Self { client_provider }
    }

    async fn search(&self, query: &str) -> Result<String, NetError> {
        let client = (self.client_provider)()?; // 每次请求时获取
        // ... 发起请求
        Ok(String::new())
    }
}
```

测试时注入假 provider：

```rust
let provider: ClientProvider = Box::new(|| {
    let client = NetClient::from_config(&ClientConfig::default())?; // 测试专用构造
    Ok(client)
});
let service = MarketService::with_provider(provider);
```

### 禁止的做法

```rust
// ❌ 构造时缓存固定客户端，代理更新后不生效
struct BadService {
    client: NetClient, // 不要这样做
}
fn new() -> Self {
    Self { client: global_client().expect("...") } // 不要 unwrap
}
```

## 2. 如何使用下载管理器

### crates/infra 层：DownloadManager

```rust
use sealantern_infra::download::{DownloadManager, DownloadSpec};
use sealantern_contract::download::DownloadConflictPolicy;

// 生产：整个进程只用这一个管理器。每次发请求前获取当前的全局客户端，改了代理
// 之后重试和新连接走新代理（旧客户端上的失败马上重试一次、不计数）；所有任务
// 共用设置里的连接数上限（`apply_connection_limits`）。
let manager = DownloadManager::instance();

// 只给测试用：独立的管理器，自带一份连接数限制（默认上限）
let manager = DownloadManager::with_provider(provider);
let manager = DownloadManager::new(client);
```

任务生命周期：

```rust
let task = manager.create(DownloadSpec {
    url: "https://example.com/file.zip".into(),
    save_path: "./download/file.zip".into(),
    connections: None,                          // None：用设置里的单任务连接数
    on_conflict: DownloadConflictPolicy::Ask,   // 目标路径冲突时怎么办
    origin: "my_feature".into(),                // 发起方标识：小写字母、数字和 `_` `.` `-`
    sha256: None,                               // Some(十六进制)：下载完校验，已有一致的文件直接用
}).await?;                                      // Result<CreatedTask, CreateError>
// task.id: Uuid；task.status: Arc<DownloadStatus>（snapshot()、finished()、save_path()）

let snapshot = manager.get_progress(task.id).await;  // Option<DownloadSnapshot>
let all = manager.list(Some("my_feature")).await?;   // 从新到旧；None 为全部
let last = manager.cancel(task.id).await;            // 返回最终快照；任务留在列表里
manager.clear(task.id).await?;                       // 删掉已结束的任务（不动文件）
task.status.finished().await;                        // 等到任务结束（完成、失败或取消）
```

说明：

- `create` 立刻返回，下载在后台进行，任务先处于等待中。只有参数无效
  （`CreateError::InvalidInput`）和路径冲突（`CreateError::Conflict`）在这里返回；其余失败
  （404、网络、校验不通过等）都表现为任务失败，带失败类别（`DownloadSnapshot::failure`）。
- 冲突参数：`Ask` 返回冲突；`Rename` 换一个没被占用的名字（如 `file (1).zip`，实际路径见快照）；
  `Overwrite` 换掉已有文件，路径被进行中的任务占着时仍返回冲突；`Replace` 还会取消占着路径的
  任务，等它收尾完再开始。
- `connections` 必须在 1 到 `MAX_TASK_CONNECTIONS`（64，在契约里）之间，且不超过总连接数，
  否则返回 `InvalidInput`。
- 结束的任务（完成、失败、取消）一直留在管理器里，直到调用 `clear` 或软件重启；还没结束的
  任务 `clear` 返回 `ClearError::NotFinished`。
- 服务器不支持 Range、没有校验信息（ETag 或够老的 Last-Modified）且任务没给 sha256，或没有
  Content-Length 时，只用一条连接，断线从头重下。
- `Downloader` 是 `pub(crate)`，业务代码只与 `DownloadManager` 打交道。

### application 层：CoreDownloadService

```rust
use sealantern_application::service::CoreDownloadService;

// 生产：包着全局下载管理器
let service = CoreDownloadService::new();

// 测试注入：
let service = CoreDownloadService::with_provider(provider);
let service = CoreDownloadService::with_manager(manager);
```

它实现 `sealantern_application::port::DownloadService` 契约：

```rust
let id = service.create(DownloadRequest {
    url: "...".into(),
    save_path: "...".into(),
    thread_count: None,                         // None：用设置里的单任务连接数（默认 8）
    on_conflict: DownloadConflictPolicy::Ask,
    origin: "my_feature".into(),
    sha256: None,
}).await?;                                      // Result<String, DownloadServiceError>

let info = service.poll(&id).await?;             // Result<Option<DownloadTaskInfo>, ...>
let tasks = service.list(Some("my_feature")).await?; // 从新到旧，含已结束的
let last = service.cancel(&id).await?;           // 返回最终的 DownloadTaskInfo；任务留在列表里
service.clear(&id).await?;                       // 删掉已结束的任务
```

注意：连接数由下载管理器校验：0、超过 `MAX_TASK_CONNECTIONS`（64）或超过总连接数时返回
`InvalidInput`。路径冲突返回 `PathInUse` / `FileExists`；清除还没结束的任务返回
`TaskNotFinished`；任务不存在返回 `TaskNotFound`。

## 3. 使用规范（Checklist）

代码审查与编写时逐条核对：

- [ ] 生产路径是否只通过 `global_client()` / `global_client_provider()` 获取客户端？
- [ ] 服务是否注入 `ClientProvider` 而非缓存固定 `NetClient`？
- [ ] 每次请求/下载是否在发起前重新获取客户端？
- [ ] 是否仍存在 `NetClient::from_config`、`reqwest::Client::builder` 的生产调用（测试与 infra 内部构建除外）？
- [ ] 插件能力是否仍使用独立的 `PluginNetworkClient`，没有被迁移？
- [ ] `global_client()` 返回值是否用 `?` 传播而不是 `unwrap`/`expect`？
- [ ] 新增日志是否避免记录代理用户名、密码或完整含凭据 URL？
- [ ] 平台相关代码是否带 `#[cfg(...)]`（避免 Linux/Windows 死代码告警）？

## 参考

- 全局网络运行时：`crates/infra/src/net/runtime.rs`
- 下载引擎：`crates/infra/src/download/`（`manager.rs` 任务表和对外接口，`task.rs` 一个任务从第一条请求到改名的全过程，`scheduler.rs` 分段调度，`connection.rs` 一条连接，`paths.rs` 目标路径和冲突，`fetch.rs` 一次性读取）
- 应用下载服务：`application/src/service/download.rs`
- 插件安全客户端（保持独立）：`crates/infra/src/net/plugin/`
