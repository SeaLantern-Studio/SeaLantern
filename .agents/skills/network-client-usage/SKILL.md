---
name: network-client-usage
description: 引导在 crates/application 层统一使用进程级全局网络客户端（global_client / ClientProvider）与下载管理器（DownloadManager / CoreDownloadService）的规范。使用场景：新增联网的业务服务、改造现有服务使其跟随全局代理、需要创建/查询/取消下载任务、判断某个位置应该直接获取客户端还是注入 provider、审查是否违反“请求时获取、不缓存固定客户端、插件客户端独立”等约定。Also use when writing or reviewing Rust code that touches sealantern_infra::net or sealantern_infra::download so the producer stays on the global proxy path.
description_en: Guidance for uniformly using the process-level global network client (global_client / ClientProvider) and download manager (DownloadManager / CoreDownloadService) at the crates/application layer. Use when adding network-facing services, migrating existing services to follow the global proxy, creating/querying/canceling download tasks, deciding whether to fetch a client directly or inject a provider, or reviewing code for the "fetch-per-request, never cache a fixed client, plugin client stays separate" conventions. Also use when writing or reviewing Rust code that touches sealantern_infra::net or sealantern_infra::download so the producer stays on the global proxy path.
---

# Global Network Client & Download Manager Usage Guide

The repository's process-level networking is managed by `crates/infra`. Proxy policies
(Adaptive / Preserve / Manual / Disabled) are written into the process-level global network
runtime by the settings layer and the system-proxy polling service. Business code is only
responsible for reading the _current_ global client and issuing requests against it.

## Core Principles

1. **Single source of truth**: production code only obtains a client from `global_client()` or
   `global_client_provider()`. Never call `NetClient::from_config` / `reqwest::Client::builder`
   yourself.
2. **Fetch per request**: obtain a client right before each request (or before each download
   task). Services must not cache a fixed `NetClient` at construction time.
3. **Inject a provider, not a client**: for dependency injection, pass a `ClientProvider`
   (a functional fetcher). Tests can inject fake providers.
4. **Plugin exception**: plugin networking must keep using the standalone `PluginNetworkClient`
   (DNS/IP pinning, SSRF protection, request-header allowlist). Do not migrate it to the global client.
5. **Error propagation**: `global_client()` returns `Result<NetClient, NetError>`. Propagate with
   `?`; never use `unwrap`/`expect`.

## 1. How to Use the Global Client

### Direct Access (simple call sites)

```rust
use sealantern_infra::net::global_client;

async fn fetch_text(url: &str) -> Result<String, NetError> {
    let client = global_client()?; // fetch the current global client before each request
    let response = client.get(url)?.send().await?;
    let body = response
        .text()
        .await
        .map_err(|error| NetError::Request(format!("failed to read response body: {error}")))?;
    Ok(body)
}
```

Key types and functions:

```rust
// crates/infra/src/net/runtime.rs
pub fn global_client() -> Result<NetClient, NetError>;                    // current global client
pub type ClientProvider = Box<dyn Fn() -> Result<NetClient, NetError> + Send + Sync>;
pub fn global_client_provider() -> ClientProvider;                         // default provider
```

`NetClient` is a cheap clone (it wraps a `reqwest::Client` plus a retry policy). Every call
returns the client that matches the _current_ proxy policy. After the proxy settings or the
system proxy change and the runtime rebuilds the client, the next `global_client()` call
automatically returns the new client.

### Inject a Provider (recommended for long-lived services)

```rust
use std::sync::Arc;
use sealantern_infra::net::{global_client_provider, ClientProvider, NetClient, NetError};

struct MarketService {
    client_provider: ClientProvider,   // inject the provider, do not store a fixed client
}

impl MarketService {
    fn new() -> Self {
        Self { client_provider: global_client_provider() }
    }

    fn with_provider(client_provider: ClientProvider) -> Self {
        Self { client_provider }
    }

    async fn search(&self, query: &str) -> Result<String, NetError> {
        let client = (self.client_provider)()?; // fetch per request
        // ... issue the request
        Ok(String::new())
    }
}
```

Inject a fake provider in tests:

```rust
let provider: ClientProvider = Box::new(|| {
    let client = NetClient::from_config(&ClientConfig::default())?; // test-only construction
    Ok(client)
});
let service = MarketService::with_provider(provider);
```

### Anti-Patterns

```rust
// ❌ Cache a fixed client at construction time; proxy updates will not take effect.
struct BadService {
    client: NetClient, // do not do this
}
fn new() -> Self {
    Self { client: global_client().expect("...") } // do not unwrap
}
```

## 2. How to Use the Download Manager

### infra layer: `DownloadManager`

```rust
use sealantern_infra::download::{DownloadManager, DownloadSpec};
use sealantern_contract::download::DownloadConflictPolicy;

// production: the one process-wide manager. It fetches the current global client
// before every request, so retries and new connections follow proxy changes (a failure
// on the old client gets one immediate, uncounted retry); all tasks share the
// connection limits from the settings (`apply_connection_limits`).
let manager = DownloadManager::instance();

// tests only: a separate manager with its own connection limiter (default limits)
let manager = DownloadManager::with_provider(provider);
let manager = DownloadManager::new(client);
```

Task lifecycle:

```rust
let task = manager.create(DownloadSpec {
    url: "https://example.com/file.zip".into(),
    save_path: "./download/file.zip".into(),
    connections: None,                          // None: per-task limit from the settings
    on_conflict: DownloadConflictPolicy::Ask,   // what to do when the target path is taken
    origin: "my_feature".into(),                // who started it; lowercase, digits, `_` `.` `-`
    sha256: None,                               // Some(hex): verify, reuse a matching file
}).await?;                                      // Result<CreatedTask, CreateError>
// task.id: Uuid; task.status: Arc<DownloadStatus> (snapshot(), finished(), save_path())

let snapshot = manager.get_progress(task.id).await;  // Option<DownloadSnapshot>
let all = manager.list(Some("my_feature")).await?;   // newest first; None = all origins
let last = manager.cancel(task.id).await;            // final snapshot; the task stays listed
manager.clear(task.id).await?;                       // remove a finished task (file untouched)
task.status.finished().await;                        // wait until completed/failed/cancelled
```

Notes:

- `create` returns at once; the download runs in the background and starts as "waiting". Only
  invalid input (`CreateError::InvalidInput`) and a path conflict (`CreateError::Conflict`) are
  returned here; every other failure (404, network, checksum, ...) shows up as a failed task with
  a failure category (`DownloadSnapshot::failure`).
- Conflict policies: `Ask` returns the conflict; `Rename` picks a free name like
  `file (1).zip` (the real path is in the snapshot); `Overwrite` replaces an existing file but
  still returns a conflict if another task is using the path; `Replace` also cancels that task and
  waits for it to clean up.
- `connections` must be 1..=`MAX_TASK_CONNECTIONS` (64, in the contract) and not above the total
  limit; otherwise `InvalidInput`.
- Finished tasks (completed, failed, cancelled) stay in the manager until `clear` or restart;
  `clear` on an unfinished task returns `ClearError::NotFinished`.
- When the server does not support Range, gives no validator (ETag / old enough
  Last-Modified) and the task has no sha256, or gives no Content-Length, the manager uses a
  single connection and restarts from the beginning after an interruption.
- `Downloader` is `pub(crate)`; business code only talks to `DownloadManager`.

### application layer: `CoreDownloadService`

```rust
use sealantern_application::service::CoreDownloadService;

// production: wraps the global download manager
let service = CoreDownloadService::new();

// test injection:
let service = CoreDownloadService::with_provider(provider);
let service = CoreDownloadService::with_manager(manager);
```

It implements the `sealantern_application::port::DownloadService` contract:

```rust
let id = service.create(DownloadRequest {
    url: "...".into(),
    save_path: "...".into(),
    thread_count: None,                         // None: per-task limit from the settings (default 8)
    on_conflict: DownloadConflictPolicy::Ask,
    origin: "my_feature".into(),
    sha256: None,
}).await?;                                      // Result<String, DownloadServiceError>

let info = service.poll(&id).await?;             // Result<Option<DownloadTaskInfo>, ...>
let tasks = service.list(Some("my_feature")).await?; // newest first, finished ones included
let last = service.cancel(&id).await?;           // final DownloadTaskInfo; stays listed
service.clear(&id).await?;                       // remove a finished task
```

Note: `thread_count` is checked by the download manager: 0, values above `MAX_TASK_CONNECTIONS`
(64) or above the total connection limit return `InvalidInput`. Path conflicts return
`PathInUse` / `FileExists`; clearing an unfinished task returns `TaskNotFinished`; an unknown id
returns `TaskNotFound`.

## 3. Usage Conventions (Checklist)

Verify each item when writing or reviewing code:

- [ ] Does production code obtain clients only through `global_client()` / `global_client_provider()`?
- [ ] Do services inject a `ClientProvider` instead of caching a fixed `NetClient`?
- [ ] Is a new client fetched before every request/download?
- [ ] Are there remaining production calls to `NetClient::from_config` / `reqwest::Client::builder`
      (excluding tests and infra-internal construction)?
- [ ] Do plugin capabilities still use the standalone `PluginNetworkClient` and were not migrated?
- [ ] Is the `global_client()` result propagated with `?` instead of `unwrap`/`expect`?
- [ ] Do new log statements avoid recording proxy usernames, passwords, or fully-qualified
      credential-bearing URLs?
- [ ] Do platform-specific code paths carry `#[cfg(...)]` (avoiding Linux/Windows dead-code warnings)?

## References

- Global network runtime: `crates/infra/src/net/runtime.rs`
- Download engine: `crates/infra/src/download/` (`manager.rs` task table and public API, `task.rs` one task from first request to rename, `scheduler.rs` segment scheduling, `connection.rs` one connection, `paths.rs` target paths and conflicts, `fetch.rs` one-shot fetches)
- Application download service: `application/src/service/download.rs`
- Plugin secure client (stays standalone): `crates/infra/src/net/plugin/`

---

中文原版：`references/zh-CN.md`
