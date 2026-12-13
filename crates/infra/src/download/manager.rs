//! 下载任务管理器。
//!
//! 整个软件共用一个下载管理器（[`DownloadManager::instance`]）、一张任务表。
//! 创建任务时当场处理目标路径冲突，然后立刻返回任务编号，下载在后台进行；
//! 其余失败（连不上、404 等）都表现为任务失败。通过 `get_progress()` /
//! `list()` / `cancel()` 查询和取消任务。结束的任务（完成、失败、取消）一直
//! 留在表里，直到调用 `clear()` 清除或软件重启。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use sealantern_contract::download::{
    DownloadConflict, DownloadConflictPolicy, MAX_TASK_CONNECTIONS,
};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::download::config::SegmentConfig;
use crate::download::limits::{ConnectionLimiter, global_limiter, server_key};
use crate::download::multi::{Downloader, TaskJob, file_matches};
use crate::download::paths::{self, Paths, Reservation, path_key};
use crate::download::status::{DownloadSnapshot, DownloadStatus};
use crate::download::tasks::finish;
use crate::net::client::NetClient;
use crate::net::{ClientProvider, global_client_provider};
use crate::observability;

/// 发起方标识的最大长度。
const MAX_ORIGIN_LEN: usize = 64;

/// 创建下载任务的参数。
#[derive(Debug, Clone)]
pub struct DownloadSpec {
    /// 下载地址（http / https）。
    pub url: String,
    /// 保存路径。
    pub save_path: PathBuf,
    /// 这个任务的连接数上限；为 `None` 时用设置里的单任务连接数。
    pub connections: Option<usize>,
    /// 目标路径冲突时的处理方式。
    pub on_conflict: DownloadConflictPolicy,
    /// 发起方标识：非空，只含小写字母、数字和 `_`、`.`、`-`。
    pub origin: String,
    /// 文件的 sha256（十六进制）；给出时下载完校验，磁盘上已有一致的文件时不再下载。
    pub sha256: Option<String>,
}

/// 创建任务时当场返回的错误：参数无效，或目标路径冲突。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateError {
    /// 参数无效（附带英文说明）。
    InvalidInput(&'static str),
    /// 目标路径冲突，冲突参数要求返回给调用方。
    Conflict(DownloadConflict),
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(reason) => write!(f, "invalid download request: {reason}"),
            Self::Conflict(DownloadConflict::InUse) => {
                write!(f, "another download is using this path")
            }
            Self::Conflict(DownloadConflict::FileExists) => {
                write!(f, "a file with this name already exists")
            }
        }
    }
}

impl std::error::Error for CreateError {}

/// 新建的任务。
#[derive(Debug, Clone)]
pub struct CreatedTask {
    pub id: Uuid,
    /// 任务状态，可直接查询进度或取消；实际保存路径见 `save_path()`。
    pub status: Arc<DownloadStatus>,
}

/// 检查过的创建参数。
struct Checked {
    url: String,
    server: Arc<str>,
    save_path: PathBuf,
    connections: Option<usize>,
    on_conflict: DownloadConflictPolicy,
    origin: String,
    sha256: Option<[u8; 32]>,
}

/// 下载任务管理器。
pub struct DownloadManager {
    downloader: Arc<Downloader>,
    /// 任务表：编号 → 任务。
    tasks: Arc<RwLock<HashMap<Uuid, TaskEntry>>>,
    /// 下一个任务的创建序号。
    next_seq: AtomicU64,
}

/// 任务表里的一项。
struct TaskEntry {
    /// 创建序号，越大越新；列表按它从新到旧排。
    seq: u64,
    status: Arc<DownloadStatus>,
}

/// 按发起方标识过滤任务列表时，标识的格式不合法（和创建任务时同一个检查）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidOrigin;

/// 清除任务失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearError {
    /// 任务不存在。
    NotFound,
    /// 任务还没结束（下载中或等待中），要先取消。
    NotFinished,
}

impl DownloadManager {
    /// 从既有客户端构造一个独立的管理器（测试用）。
    pub fn new(client: NetClient) -> Self {
        Self::with_provider(Box::new(move || Ok(client.clone())))
    }

    /// 从客户端获取器构造一个独立的管理器，使用自己的连接数限制器（默认上限）。
    ///
    /// 软件里应使用 [`Self::instance`]；这个构造方式供测试注入。
    pub fn with_provider(client_provider: ClientProvider) -> Self {
        Self::with_parts(
            client_provider,
            SegmentConfig::default(),
            Arc::new(ConnectionLimiter::new(Default::default())),
        )
    }

    fn with_parts(
        client_provider: ClientProvider,
        config: SegmentConfig,
        limiter: Arc<ConnectionLimiter>,
    ) -> Self {
        Self {
            downloader: Arc::new(Downloader::new(client_provider, config, limiter)),
            tasks: Arc::new(RwLock::new(HashMap::new())),
            next_seq: AtomicU64::new(0),
        }
    }

    /// 使用自定义调度参数（场景测试用较短的超时与退避）。
    #[cfg(test)]
    pub(crate) fn with_config(client_provider: ClientProvider, config: SegmentConfig) -> Self {
        Self::with_parts(
            client_provider,
            config,
            Arc::new(ConnectionLimiter::new(Default::default())),
        )
    }

    #[cfg(test)]
    pub(crate) fn limiter(&self) -> &Arc<ConnectionLimiter> {
        &self.downloader.limiter
    }

    /// 创建下载任务。
    ///
    /// 当场处理目标路径冲突（见 [`DownloadConflictPolicy`]），然后立刻返回；
    /// 下载在后台进行，任务先处于等待中。任务带了 sha256、磁盘上已有一致的
    /// 文件时，返回一个已经完成的任务，不再下载。
    ///
    /// 只有参数无效和路径冲突在这里返回错误，其余失败都表现为任务失败。
    pub async fn create(&self, spec: DownloadSpec) -> Result<CreatedTask, CreateError> {
        let spec = self.check(spec)?;
        let id = Uuid::new_v4();
        let (status, reservation) = match claim_path(&spec, id).await? {
            Claimed::Reserved { status, reservation } => (status, reservation),
            Claimed::AlreadyDone { status } => {
                self.insert(id, &status).await;
                observability::task_created(&id, &spec.url);
                return Ok(CreatedTask { id, status });
            }
        };
        self.insert(id, &status).await;
        observability::task_created(&id, &spec.url);

        let job = TaskJob {
            url: spec.url,
            server: spec.server,
            target: status.save_path().to_path_buf(),
            status: Arc::clone(&status),
            connections: spec.connections,
            sha256: spec.sha256,
        };
        let downloader = Arc::clone(&self.downloader);
        tokio::spawn(async move {
            let Reservation { key, start } = reservation;
            // 前一个任务还在收尾：等它结束再开始；等待中被取消就直接撤掉。
            if let Some(start) = start {
                let cancel = job.status.cancel_token.clone();
                let go = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => false,
                    signal = start => signal.is_ok(),
                };
                if !go {
                    paths::release(&key, id);
                    return;
                }
            }
            let started = Instant::now();
            let result = downloader.run(&job).await;
            finish(&job.status, &job.url, started, result).await;
            // 收尾完才注销：等在这个路径上的任务这时才开始。
            paths::release(&key, id);
        });
        Ok(CreatedTask { id, status })
    }

    fn check(&self, spec: DownloadSpec) -> Result<Checked, CreateError> {
        let invalid = CreateError::InvalidInput;
        let url = url::Url::parse(spec.url.trim()).map_err(|_| invalid("url is not valid"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(invalid("url must be http or https"));
        }
        let server = server_key(&url).ok_or(invalid("url has no host"))?;
        if spec
            .save_path
            .file_name()
            .is_none_or(|name| name.is_empty())
        {
            return Err(invalid("save path has no file name"));
        }
        if spec.save_path.is_dir() {
            return Err(invalid("save path is a directory"));
        }
        if let Some(connections) = spec.connections {
            let total = self.downloader.limiter.limits().total;
            if connections == 0 || connections > MAX_TASK_CONNECTIONS {
                return Err(invalid("connection count is out of range"));
            }
            if connections > total {
                return Err(invalid("connection count exceeds the total connection limit"));
            }
        }
        if !is_valid_origin(&spec.origin) {
            return Err(invalid("origin must be lowercase letters, digits, '_', '.' or '-'"));
        }
        let sha256 = match spec.sha256.as_deref().map(str::trim) {
            None => None,
            Some(hex) => Some(parse_sha256(hex).ok_or(invalid("sha256 is not 64 hex digits"))?),
        };
        Ok(Checked {
            url: url.to_string(),
            server,
            save_path: spec.save_path,
            connections: spec.connections,
            on_conflict: spec.on_conflict,
            origin: spec.origin,
            sha256,
        })
    }

    async fn insert(&self, id: Uuid, status: &Arc<DownloadStatus>) {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let entry = TaskEntry { seq, status: Arc::clone(status) };
        self.tasks.write().await.insert(id, entry);
    }

    /// 查询单个任务的进度；任务不存在（或已被清除）时返回 `None`。
    pub async fn get_progress(&self, id: Uuid) -> Option<DownloadSnapshot> {
        let status = {
            let tasks = self.tasks.read().await;
            Arc::clone(&tasks.get(&id)?.status)
        };
        Some(status.snapshot().await)
    }

    /// 查询任务列表，从新到旧排；给了发起方标识时只返回这个标识的任务。
    pub async fn list(
        &self,
        origin: Option<&str>,
    ) -> Result<Vec<(Uuid, DownloadSnapshot)>, InvalidOrigin> {
        if origin.is_some_and(|origin| !is_valid_origin(origin)) {
            return Err(InvalidOrigin);
        }
        let mut entries: Vec<(u64, Uuid, Arc<DownloadStatus>)> = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .map(|(id, entry)| (entry.seq, *id, Arc::clone(&entry.status)))
                .collect()
        };
        entries.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
        let mut results = Vec::with_capacity(entries.len());
        for (_, id, status) in entries {
            let snap = status.snapshot().await;
            if origin.is_none_or(|origin| snap.origin == origin) {
                results.push((id, snap));
            }
        }
        Ok(results)
    }

    /// 取消一个下载任务，返回任务最终的快照；任务不存在时返回 `None`。
    /// 取消后任务留在表里（状态为已取消），要删掉用 [`Self::clear`]。
    ///
    /// 等待中的任务直接撤掉；进行中的任务停止各连接、删除临时文件，收尾
    /// 完之前同一路径上的新任务会等它。正在改名时等这次改名的结果：改名
    /// 成功就来不及取消，返回的是已完成的任务。已经结束的任务原样返回。
    pub async fn cancel(&self, id: Uuid) -> Option<DownloadSnapshot> {
        let status = {
            let tasks = self.tasks.read().await;
            Arc::clone(&tasks.get(&id)?.status)
        };
        if status.cancel() {
            observability::task_cancelled(&id);
        }
        status.finished().await;
        Some(status.snapshot().await)
    }

    /// 从表里删掉一个已结束的任务（完成、失败、取消），不动磁盘上的文件。
    /// 还没结束的任务不能清除，要先取消。
    pub async fn clear(&self, id: Uuid) -> Result<(), ClearError> {
        let mut tasks = self.tasks.write().await;
        let entry = tasks.get(&id).ok_or(ClearError::NotFound)?;
        if !entry.status.snapshot().await.is_finished {
            return Err(ClearError::NotFinished);
        }
        tasks.remove(&id);
        Ok(())
    }

    /// 返回当前管理的任务数量。
    pub async fn task_count(&self) -> usize {
        self.tasks.read().await.len()
    }
}

/// 处理路径冲突的结果。
enum Claimed {
    /// 路径已登记给新任务（可能要等前一个任务收尾）。
    Reserved {
        status: Arc<DownloadStatus>,
        reservation: Reservation,
    },
    /// 磁盘上已有和 sha256 一致的文件，任务直接完成。
    AlreadyDone { status: Arc<DownloadStatus> },
}

/// 一次加锁检查的结论。
enum Step {
    /// 换一个路径再来（改名）。
    Retry(PathBuf),
    /// 已登记；`compare` 表示还要比对磁盘上已有文件的哈希。
    Reserved {
        status: Arc<DownloadStatus>,
        reservation: Reservation,
        compare: bool,
    },
}

/// 按冲突参数为新任务登记目标路径。
///
/// 判断顺序：
/// 1. 路径被进行中的任务占着：按冲突参数处理，不比哈希；
/// 2. 没被占着、磁盘上没有同名文件：直接登记；
/// 3. 磁盘上有同名文件且任务带了哈希：比对，一致就直接完成，不再看冲突参数；
///    不一致或没带哈希：按冲突参数处理。
async fn claim_path(spec: &Checked, id: Uuid) -> Result<Claimed, CreateError> {
    let policy = spec.on_conflict;
    let mut path = spec.save_path.clone();
    loop {
        let step = {
            let mut paths = Paths::lock();
            let key = path_key(&path);
            if paths.in_use(&key) {
                match policy {
                    DownloadConflictPolicy::Ask | DownloadConflictPolicy::Overwrite => {
                        return Err(CreateError::Conflict(DownloadConflict::InUse));
                    }
                    DownloadConflictPolicy::Rename => Step::Retry(free_name(&paths, &path)?),
                    // 取消占着路径的任务，等它收尾。
                    DownloadConflictPolicy::Replace => {
                        reserve(&mut paths, key, &path, spec, id, false)
                    }
                }
            } else {
                let exists = paths::exists(&path);
                if exists && spec.sha256.is_none() {
                    match policy {
                        DownloadConflictPolicy::Ask => {
                            return Err(CreateError::Conflict(DownloadConflict::FileExists));
                        }
                        DownloadConflictPolicy::Rename => Step::Retry(free_name(&paths, &path)?),
                        DownloadConflictPolicy::Overwrite | DownloadConflictPolicy::Replace => {
                            reserve(&mut paths, key, &path, spec, id, false)
                        }
                    }
                } else {
                    reserve(&mut paths, key, &path, spec, id, exists)
                }
            }
        };
        let (status, reservation) = match step {
            Step::Retry(next) => {
                path = next;
                continue;
            }
            Step::Reserved { status, reservation, compare: false } => {
                return Ok(Claimed::Reserved { status, reservation });
            }
            Step::Reserved { status, reservation, compare: true } => (status, reservation),
        };

        // 比对磁盘上已有的文件（在锁外进行，路径已经登记给这个任务）。
        let expected = spec.sha256.expect("compare only with a hash");
        if file_matches(path.clone(), expected).await {
            paths::release(&reservation.key, id);
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            status.complete_existing(size);
            return Ok(Claimed::AlreadyDone { status });
        }
        match policy {
            DownloadConflictPolicy::Ask => {
                paths::release(&reservation.key, id);
                return Err(CreateError::Conflict(DownloadConflict::FileExists));
            }
            DownloadConflictPolicy::Rename => {
                paths::release(&reservation.key, id);
                path = free_name(&Paths::lock(), &path)?;
            }
            DownloadConflictPolicy::Overwrite | DownloadConflictPolicy::Replace => {
                return Ok(Claimed::Reserved { status, reservation });
            }
        }
    }
}

fn reserve(
    paths: &mut Paths,
    key: String,
    path: &Path,
    spec: &Checked,
    id: Uuid,
    compare: bool,
) -> Step {
    let status = Arc::new(DownloadStatus::new(path.to_path_buf(), spec.origin.clone()));
    let reservation = paths.reserve(key, id, Arc::clone(&status));
    Step::Reserved { status, reservation, compare }
}

fn free_name(paths: &Paths, path: &Path) -> Result<PathBuf, CreateError> {
    paths
        .free_name(path)
        .ok_or(CreateError::InvalidInput("no free file name is available"))
}

/// 发起方标识：非空，最长 64 个字符，只含小写字母、数字和 `_`、`.`、`-`。
fn is_valid_origin(origin: &str) -> bool {
    !origin.is_empty()
        && origin.len() <= MAX_ORIGIN_LEN
        && origin.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    if !crate::fs::is_sha256_hex(hex) {
        return None;
    }
    let mut digest = [0u8; 32];
    for (byte, pair) in digest.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(digest)
}

static GLOBAL_DOWNLOAD_MANAGER: OnceLock<DownloadManager> = OnceLock::new();

impl DownloadManager {
    /// 获取全局下载管理器（懒加载），整个软件共用这一个。
    ///
    /// 每次发请求前取当前的全局客户端，与代理设置同步（改了代理之后，正在
    /// 传的连接照旧传完，之后的请求和重试走新代理）；连接数上限使用
    /// [`crate::download::apply_connection_limits`] 下发的设置。
    pub fn instance() -> &'static Self {
        GLOBAL_DOWNLOAD_MANAGER.get_or_init(|| {
            DownloadManager::with_parts(
                global_client_provider(),
                SegmentConfig::default(),
                global_limiter(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::failure::DownloadFailureKind;

    fn manager() -> DownloadManager {
        // 获取客户端时就失败：这些测试不应真的发出请求。
        DownloadManager::with_provider(Box::new(|| {
            Err(crate::net::NetError::Config("no network in tests".into()))
        }))
    }

    fn spec(path: PathBuf) -> DownloadSpec {
        DownloadSpec {
            url: "http://127.0.0.1:9/file.jar".into(),
            save_path: path,
            connections: None,
            on_conflict: DownloadConflictPolicy::Ask,
            origin: "test".into(),
            sha256: None,
        }
    }

    fn temp_target() -> PathBuf {
        std::env::temp_dir().join(format!("sl-manager-{}.jar", uuid::Uuid::new_v4()))
    }

    #[tokio::test]
    async fn new_manager_is_empty() {
        assert_eq!(manager().task_count().await, 0);
    }

    #[tokio::test]
    async fn cancel_nonexistent_task_does_nothing() {
        let manager = manager();
        assert!(manager.cancel(Uuid::nil()).await.is_none());
        assert_eq!(manager.task_count().await, 0);
    }

    #[tokio::test]
    async fn cancel_returns_the_final_state() {
        let manager = manager();
        let target = temp_target();
        // 进行中的任务：取消立即生效。
        let task = manager.create(spec(target.clone())).await.unwrap();
        let snap = manager.cancel(task.id).await.unwrap();
        assert!(snap.is_finished);
        assert_eq!(snap.failure.unwrap().kind, DownloadFailureKind::Cancelled);
        let kept = manager
            .get_progress(task.id)
            .await
            .expect("取消后任务留在表里");
        assert_eq!(kept.failure.unwrap().kind, DownloadFailureKind::Cancelled);

        // 已经完成的任务：取消来不及，原样返回完成。
        std::fs::write(&target, b"server jar").unwrap();
        let mut matching = spec(target.clone());
        matching.sha256 = Some(crate::fs::sha256_hex(b"server jar"));
        let task = manager.create(matching).await.unwrap();
        let snap = manager.cancel(task.id).await.unwrap();
        assert!(snap.is_finished && snap.error.is_none() && snap.failure.is_none());
        assert_eq!(snap.progress_percentage, 100.0);
        assert_eq!(std::fs::read(&target).unwrap(), b"server jar");
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn finished_tasks_stay_until_cleared() {
        let manager = manager();
        let target = temp_target();
        std::fs::write(&target, b"server jar").unwrap();
        let mut matching = spec(target.clone());
        matching.sha256 = Some(crate::fs::sha256_hex(b"server jar"));
        let done = manager.create(matching).await.unwrap();
        // 只监听、不应答的本地端口：请求一直等不到响应，任务停在进行中。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = NetClient::from_config(&crate::net::ClientConfig::default()).unwrap();
        let hanging = DownloadManager::new(client);
        let url = format!("http://{}/file.jar", listener.local_addr().unwrap());
        let running = hanging
            .create(DownloadSpec { url, ..spec(temp_target()) })
            .await
            .unwrap();

        // 查询不删除已结束的任务。
        for _ in 0..2 {
            assert!(manager.get_progress(done.id).await.unwrap().is_finished);
            assert_eq!(manager.list(None).await.unwrap().len(), 1);
        }

        // 进行中的任务不能清除；取消后留在表里，可以清除。
        assert_eq!(hanging.clear(running.id).await, Err(ClearError::NotFinished));
        hanging.cancel(running.id).await.unwrap();
        assert!(hanging.get_progress(running.id).await.unwrap().is_finished);
        assert_eq!(hanging.clear(running.id).await, Ok(()));
        assert_eq!(hanging.clear(running.id).await, Err(ClearError::NotFound));
        assert!(hanging.get_progress(running.id).await.is_none());
        assert!(hanging.cancel(running.id).await.is_none());
        drop(listener);

        // 清除不动磁盘上的文件。
        assert_eq!(manager.clear(done.id).await, Ok(()));
        assert_eq!(std::fs::read(&target).unwrap(), b"server jar");
        assert_eq!(manager.task_count().await, 0);
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn list_is_newest_first_and_filters_by_origin() {
        let manager = manager();
        let mut ids = Vec::new();
        for origin in ["download_view.file", "create_server_view", "download_view.file"] {
            let task = manager
                .create(DownloadSpec {
                    origin: origin.into(),
                    ..spec(temp_target())
                })
                .await
                .unwrap();
            ids.push(task.id);
        }
        let all: Vec<Uuid> = manager
            .list(None)
            .await
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(all, vec![ids[2], ids[1], ids[0]]);

        let files = manager.list(Some("download_view.file")).await.unwrap();
        assert_eq!(files.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![ids[2], ids[0]]);
        assert!(
            files
                .iter()
                .all(|(_, snap)| snap.origin == "download_view.file")
        );
        assert!(manager.list(Some("market")).await.unwrap().is_empty());
        assert!(matches!(manager.list(Some("Download View")).await, Err(InvalidOrigin)));
        for id in ids {
            manager.cancel(id).await;
        }
    }

    #[tokio::test]
    async fn get_progress_nonexistent_returns_none() {
        assert!(manager().get_progress(Uuid::nil()).await.is_none());
    }

    #[tokio::test]
    async fn invalid_requests_are_rejected_on_the_spot() {
        let manager = manager();
        let invalid = |result: Result<CreatedTask, CreateError>| {
            matches!(result, Err(CreateError::InvalidInput(_)))
        };
        let target = temp_target();
        let with = |f: fn(&mut DownloadSpec)| {
            let mut spec = spec(target.clone());
            f(&mut spec);
            spec
        };
        assert!(invalid(manager.create(with(|s| s.url = "ftp://x/a".into())).await));
        assert!(invalid(manager.create(with(|s| s.url = "not a url".into())).await));
        assert!(invalid(manager.create(with(|s| s.origin = String::new())).await));
        assert!(invalid(
            manager
                .create(with(|s| s.origin = "Download View".into()))
                .await
        ));
        assert!(invalid(manager.create(with(|s| s.connections = Some(0))).await));
        assert!(invalid(manager.create(with(|s| s.connections = Some(65))).await));
        assert!(invalid(
            manager
                .create(with(|s| s.sha256 = Some("abc".into())))
                .await
        ));
        assert!(invalid(
            manager
                .create(with(|s| s.save_path = std::env::temp_dir()))
                .await
        ));
        assert_eq!(manager.task_count().await, 0);
    }

    #[test]
    fn origins_follow_the_naming_rule() {
        assert!(is_valid_origin("create_server_view"));
        assert!(is_valid_origin("download_view.file"));
        assert!(is_valid_origin("market-v2"));
        assert!(!is_valid_origin(""));
        assert!(!is_valid_origin("DownloadView"));
        assert!(!is_valid_origin("download view"));
        assert!(!is_valid_origin(&"a".repeat(MAX_ORIGIN_LEN + 1)));
    }

    #[test]
    fn sha256_is_parsed_from_hex() {
        let hex = "42c4a0221eefa8fab57886ed71cafcf98b7a3156b2945bb5471469326cb6183f";
        assert_eq!(crate::fs::digest_to_hex(&parse_sha256(hex).unwrap()), hex);
        assert_eq!(parse_sha256(&hex.to_uppercase()).map(|d| d[0]), Some(0x42));
        assert!(parse_sha256(&hex[1..]).is_none());
    }

    #[tokio::test]
    async fn an_existing_file_is_a_conflict_when_asking() {
        let manager = manager();
        let target = temp_target();
        std::fs::write(&target, b"old").unwrap();
        let result = manager.create(spec(target.clone())).await;
        assert!(matches!(result, Err(CreateError::Conflict(DownloadConflict::FileExists))));
        assert_eq!(std::fs::read(&target).unwrap(), b"old", "询问时不动文件");
        assert_eq!(manager.task_count().await, 0, "询问时不建任务");
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn rename_picks_a_numbered_name() {
        let manager = manager();
        let target = temp_target();
        std::fs::write(&target, b"old").unwrap();
        let mut renamed = spec(target.clone());
        renamed.on_conflict = DownloadConflictPolicy::Rename;
        let task = manager.create(renamed).await.unwrap();
        let stem = target.file_stem().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            task.status
                .save_path()
                .file_name()
                .unwrap()
                .to_string_lossy(),
            format!("{stem} (1).jar")
        );
        manager.cancel(task.id).await;
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn a_matching_existing_file_completes_at_once() {
        let manager = manager();
        let target = temp_target();
        std::fs::write(&target, b"server jar").unwrap();
        let mut matching = spec(target.clone());
        matching.sha256 = Some(crate::fs::sha256_hex(b"server jar"));
        let task = manager.create(matching).await.unwrap();
        let snap = manager.get_progress(task.id).await.unwrap();
        assert!(snap.is_finished && snap.error.is_none(), "哈希一致直接完成");
        assert_eq!(snap.downloaded, 10);
        assert!(!Paths::lock().in_use(&path_key(&target)), "完成后不占着路径");

        // 不一致时按冲突参数处理。
        let mut different = spec(target.clone());
        different.sha256 = Some(crate::fs::sha256_hex(b"another jar"));
        let result = manager.create(different).await;
        assert!(matches!(result, Err(CreateError::Conflict(DownloadConflict::FileExists))));
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn a_path_in_use_is_a_conflict_unless_renamed_or_replaced() {
        // 服务器接受连接但从不回应：第一个任务一直在等第一条响应。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.jar", listener.local_addr().unwrap());
        let manager = DownloadManager::new(NetClient::from_config(&Default::default()).unwrap());
        let target = temp_target();
        let spec = |path: PathBuf| DownloadSpec { url: url.clone(), ..spec(path) };
        let mut first = spec(target.clone());
        first.on_conflict = DownloadConflictPolicy::Overwrite;
        let first = manager.create(first).await.unwrap();

        for policy in [DownloadConflictPolicy::Ask, DownloadConflictPolicy::Overwrite] {
            let mut again = spec(target.clone());
            again.on_conflict = policy;
            assert!(matches!(
                manager.create(again).await,
                Err(CreateError::Conflict(DownloadConflict::InUse))
            ));
        }
        let mut replace = spec(target.clone());
        replace.on_conflict = DownloadConflictPolicy::Replace;
        let second = manager.create(replace).await.unwrap();
        assert!(first.status.cancelled(), "替换会取消占着路径的任务");
        assert_eq!(second.status.save_path(), target.as_path());
        manager.cancel(second.id).await;
    }
}
