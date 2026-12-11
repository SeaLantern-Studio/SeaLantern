//! 下载中的临时文件，以及保存路径归哪个下载任务。
//!
//! 下载先写到 `<目标>.part`，完成后再改名成目标文件：下载中途失败、取消，
//! 或者软件被关掉、崩溃，目标路径上都不会出现大小完整、内容残缺的文件，
//! 原来的同名文件也保持不动。
//!
//! 改名和删除发生在后台收尾时：任务从管理器里移除之后，用户可能已经用
//! 同一个路径开始了新的下载。新任务在建文件前登记路径，旧任务改名或删除前
//! 确认路径仍归自己；两步都在同一把锁里，不会动到新任务的文件。
//!
//! 软件在下载途中崩溃或被关掉时，临时文件来不及删除。建临时文件前把路径
//! 记进数据目录下的清单，改名或删除后移除；软件启动时由
//! [`cleanup_stale_parts`] 删除清单里超过一天没修改的临时文件。只看清单，
//! 不扫描目录，不会删到不是本软件建的文件；按修改时间判断，正在下载的
//! 临时文件（包括另一个进程的）一直在被写入，不会被删。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use crate::observability;

static OWNERS: LazyLock<Mutex<HashMap<PathBuf, u64>>> = LazyLock::new(Default::default);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 下载中的临时文件的后缀。
const PART_SUFFIX: &str = ".part";

/// 超过多久没修改的临时文件视为上次运行中断留下的。
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// 临时文件清单的读写锁（同一进程内）。
static REGISTRY: Mutex<()> = Mutex::new(());

/// 改名遇到暂时性错误时，每次重试前等待的时间（共约 3 秒）。
const RENAME_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1600),
];

fn owners() -> std::sync::MutexGuard<'static, HashMap<PathBuf, u64>> {
    OWNERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 一个下载任务对保存路径的登记。
#[derive(Debug)]
pub(super) struct PathClaim {
    target: PathBuf,
    part: PathBuf,
    id: u64,
}

impl PathClaim {
    /// 把保存路径登记到新任务名下（之前的任务随之失去它）。
    pub fn take(target: &str) -> Self {
        let claim = Self {
            target: PathBuf::from(target),
            part: PathBuf::from(format!("{target}{PART_SUFFIX}")),
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        };
        owners().insert(claim.target.clone(), claim.id);
        record_part(&claim.part);
        claim
    }

    /// 下载过程中写入的临时文件。
    pub fn part_path(&self) -> String {
        self.part.to_string_lossy().into_owned()
    }

    /// 下载完成：把临时文件改名成目标文件（替换已有的同名文件）。
    ///
    /// Windows 上杀毒软件常在文件刚写完时扫描并短暂锁住它，改名会遇到暂时性
    /// 错误，此时等一会儿再试（见 [`is_transient_rename_error`]）。
    ///
    /// 路径已被新任务登记时不动任何文件，返回错误：临时文件已经归新任务，
    /// 这次下载的内容可能已被它覆盖。
    pub async fn commit(self) -> std::io::Result<()> {
        self.commit_with(
            |from, to| std::fs::rename(from, to),
            is_transient_rename_error,
            &RENAME_RETRY_DELAYS,
        )
        .await
    }

    async fn commit_with(
        self,
        mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
        is_transient: impl Fn(&std::io::Error) -> bool,
        delays: &[Duration],
    ) -> std::io::Result<()> {
        let mut delays = delays.iter();
        let result = loop {
            // 每次都持锁确认归属并改名：新任务要等这里结束才能登记、再建临时文件；
            // 等待重试时不持锁，期间路径被新任务登记就放弃。
            let error = {
                let mut owners = owners();
                if owners.get(&self.target) != Some(&self.id) {
                    return Err(std::io::Error::other(
                        "a newer download to the same path took over the file",
                    ));
                }
                match rename(&self.part, &self.target) {
                    Ok(()) => {
                        owners.remove(&self.target);
                        break Ok(());
                    }
                    Err(error) => error,
                }
            };
            match delays.next() {
                Some(delay) if is_transient(&error) => tokio::time::sleep(*delay).await,
                _ => {
                    let mut owners = owners();
                    if owners.get(&self.target) == Some(&self.id) {
                        owners.remove(&self.target);
                        let _ = std::fs::remove_file(&self.part);
                    }
                    break Err(error);
                }
            }
        };
        self.forget_if_gone();
        result
    }

    /// 下载失败或取消：删除临时文件；路径已被新任务登记时什么也不做。
    pub fn discard(self) {
        {
            let mut owners = owners();
            if owners.get(&self.target) != Some(&self.id) {
                return;
            }
            owners.remove(&self.target);
            let _ = std::fs::remove_file(&self.part);
        }
        self.forget_if_gone();
    }

    /// 临时文件已不存在时从清单移除；删不掉的留在清单里，下次启动再清理。
    fn forget_if_gone(&self) {
        if !self.part.exists() {
            forget_part(&self.part);
        }
    }
}

/// 改名失败是否可能是暂时的：文件正被其他进程（通常是杀毒软件）占用。
///
/// 只认 Windows 上的拒绝访问（5）、共享冲突（32）、锁冲突（33）；其他平台
/// 改名不会因为别的进程打开着文件而失败。拒绝访问也可能是真的没有权限，
/// 那样重试约 3 秒后照样失败。
#[cfg(windows)]
fn is_transient_rename_error(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(not(windows))]
fn is_transient_rename_error(_error: &std::io::Error) -> bool {
    false
}

/// 删除上次运行中断时留下、超过一天没修改的临时文件，返回删除的个数。
///
/// 应在软件启动时调用一次；涉及文件读写，宜放在阻塞线程里。
pub fn cleanup_stale_parts() -> usize {
    cleanup_registry(&registry_path(), SystemTime::now())
}

#[cfg(not(test))]
fn registry_path() -> PathBuf {
    crate::platform::get_app_data_dir().join("download-parts.json")
}

/// 测试不碰真实的数据目录。
#[cfg(test)]
fn registry_path() -> PathBuf {
    std::env::temp_dir().join(format!("sl-download-parts-{}.json", std::process::id()))
}

fn load_registry(path: &Path) -> BTreeSet<PathBuf> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(
                target: observability::DOWNLOAD_TARGET,
                path = %path.display(),
                error = %error,
                "download temp file list is unreadable; starting a new one"
            );
            BTreeSet::new()
        }),
        Err(_) => BTreeSet::new(),
    }
}

fn save_registry(path: &Path, parts: &BTreeSet<PathBuf>) {
    if parts.is_empty() {
        // 没有要记的临时文件时不留空清单。
        let _ = std::fs::remove_file(path);
        return;
    }
    if let Ok(json) = serde_json::to_vec_pretty(parts) {
        // 写入失败已由 write_atomic_blocking 记录；清单只影响之后的清理，不影响下载。
        let _ = crate::fs::write_atomic_blocking(path, &json);
    }
}

fn update_registry(change: impl FnOnce(&mut BTreeSet<PathBuf>) -> bool) {
    let _guard = REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
    let path = registry_path();
    let mut parts = load_registry(&path);
    if change(&mut parts) {
        save_registry(&path, &parts);
    }
}

fn record_part(part: &Path) {
    update_registry(|parts| parts.insert(part.to_path_buf()));
}

fn forget_part(part: &Path) {
    update_registry(|parts| parts.remove(part));
}

fn cleanup_registry(registry: &Path, now: SystemTime) -> usize {
    let _guard = REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
    let mut parts = load_registry(registry);
    if parts.is_empty() {
        return 0;
    }
    // 持锁检查和删除：新任务要等这里结束才能登记、再建同名临时文件。
    let owners = owners();
    let active: BTreeSet<PathBuf> = owners
        .keys()
        .map(|target| PathBuf::from(format!("{}{PART_SUFFIX}", target.to_string_lossy())))
        .collect();
    let before = parts.len();
    let mut removed = 0;
    parts.retain(|part| {
        if active.contains(part) {
            return true;
        }
        let modified = match std::fs::metadata(part).and_then(|meta| meta.modified()) {
            Ok(modified) => modified,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        // 修改时间在将来（时钟被调过）时按刚修改处理。
        let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
        if age < STALE_AFTER {
            return true;
        }
        match std::fs::remove_file(part) {
            Ok(()) => {
                removed += 1;
                false
            }
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        }
    });
    drop(owners);
    if parts.len() != before {
        save_registry(registry, &parts);
    }
    if removed > 0 {
        tracing::info!(
            target: observability::DOWNLOAD_TARGET,
            removed,
            "removed download temp files left by an interrupted run"
        );
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn temp_target() -> String {
        let path = std::env::temp_dir().join(format!("sl-claim-{}.bin", uuid::Uuid::new_v4()));
        path.to_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn commit_replaces_the_target_with_the_part_file() {
        let target = temp_target();
        std::fs::write(&target, b"old").unwrap();
        let claim = PathClaim::take(&target);
        std::fs::write(claim.part_path(), b"new").unwrap();
        let part = claim.part_path();
        claim.commit().await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(!Path::new(&part).exists());
        std::fs::remove_file(&target).unwrap();
    }

    #[test]
    fn discard_removes_only_the_part_file() {
        let target = temp_target();
        std::fs::write(&target, b"old").unwrap();
        let claim = PathClaim::take(&target);
        let part = claim.part_path();
        std::fs::write(&part, b"partial").unwrap();
        claim.discard();
        assert!(!Path::new(&part).exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"old", "原来的文件应保持不动");
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn a_previous_task_leaves_the_new_tasks_file_alone() {
        let target = temp_target();
        let cancelled = PathClaim::take(&target);
        let finishing = PathClaim::take(&target);
        let new = PathClaim::take(&target);
        let part = new.part_path();
        std::fs::write(&part, b"new task").unwrap();

        cancelled.discard();
        assert!(Path::new(&part).exists(), "旧任务不应删掉新任务的临时文件");
        assert!(finishing.commit().await.is_err(), "旧任务不应把新任务的临时文件改名");
        assert!(Path::new(&part).exists());
        assert!(!Path::new(&target).exists());

        new.discard();
        assert!(!Path::new(&part).exists());
    }

    #[tokio::test]
    async fn finished_downloads_leave_the_list() {
        let target = temp_target();
        let claim = PathClaim::take(&target);
        let part = PathBuf::from(claim.part_path());
        assert!(load_registry(&registry_path()).contains(&part));
        std::fs::write(&part, b"done").unwrap();
        claim.commit().await.unwrap();
        assert!(!load_registry(&registry_path()).contains(&part));
        std::fs::remove_file(&target).unwrap();
    }

    /// 模拟 Windows 上被占用时的改名错误。
    fn locked() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked by another process")
    }

    const FAST: [Duration; 3] = [Duration::from_millis(1); 3];

    #[tokio::test]
    async fn transient_rename_errors_are_retried() {
        let target = temp_target();
        let claim = PathClaim::take(&target);
        std::fs::write(claim.part_path(), b"done").unwrap();
        let mut attempts = 0;
        let rename = |from: &Path, to: &Path| {
            attempts += 1;
            if attempts < 3 {
                Err(locked())
            } else {
                std::fs::rename(from, to)
            }
        };
        claim.commit_with(rename, |_| true, &FAST).await.unwrap();
        assert_eq!(attempts, 3);
        assert_eq!(std::fs::read(&target).unwrap(), b"done");
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn other_rename_errors_fail_at_once_and_drop_the_part() {
        let target = temp_target();
        let claim = PathClaim::take(&target);
        let part = PathBuf::from(claim.part_path());
        std::fs::write(&part, b"done").unwrap();
        let mut attempts = 0;
        let rename = |_: &Path, _: &Path| {
            attempts += 1;
            Err(locked())
        };
        assert!(claim.commit_with(rename, |_| false, &FAST).await.is_err());
        assert_eq!(attempts, 1);
        assert!(!part.exists());
    }

    #[tokio::test]
    async fn rename_gives_up_after_the_last_retry() {
        let target = temp_target();
        let claim = PathClaim::take(&target);
        let part = PathBuf::from(claim.part_path());
        std::fs::write(&part, b"done").unwrap();
        let mut attempts = 0;
        let rename = |_: &Path, _: &Path| {
            attempts += 1;
            Err(locked())
        };
        assert!(claim.commit_with(rename, |_| true, &FAST).await.is_err());
        assert_eq!(attempts, FAST.len() + 1);
        assert!(!part.exists());
        assert!(!Path::new(&target).exists());
    }

    #[tokio::test]
    async fn a_newer_task_during_the_retry_wait_keeps_its_file() {
        let target = temp_target();
        let claim = PathClaim::take(&target);
        let part = PathBuf::from(claim.part_path());
        std::fs::write(&part, b"old task").unwrap();
        // 等待重试时（不持锁）同一路径开始了新下载。
        let newer = std::cell::RefCell::new(None);
        let is_transient = |_: &std::io::Error| {
            newer.borrow_mut().get_or_insert_with(|| {
                let newer = PathClaim::take(&target);
                std::fs::write(newer.part_path(), b"new task").unwrap();
                newer
            });
            true
        };
        let rename = |_: &Path, _: &Path| Err(locked());
        assert!(
            claim
                .commit_with(rename, is_transient, &FAST)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&part).unwrap(), b"new task", "不应动新任务的临时文件");
        assert!(!Path::new(&target).exists());
        newer.into_inner().unwrap().discard();
    }

    #[test]
    fn only_listed_parts_untouched_for_a_day_are_removed() {
        let registry = std::env::temp_dir().join(format!("sl-parts-{}.json", uuid::Uuid::new_v4()));
        let part_of = |target: &str| PathBuf::from(format!("{target}{PART_SUFFIX}"));
        let stale = part_of(&temp_target());
        let fresh = part_of(&temp_target());
        let missing = part_of(&temp_target());
        let unlisted = part_of(&temp_target());
        let active = PathClaim::take(&temp_target());
        let in_use = PathBuf::from(active.part_path());

        let a_day_ago = SystemTime::now() - STALE_AFTER - Duration::from_secs(60);
        for file in [&stale, &fresh, &unlisted, &in_use] {
            std::fs::write(file, b"partial").unwrap();
        }
        for file in [&stale, &unlisted, &in_use] {
            let handle = std::fs::File::options().write(true).open(file).unwrap();
            handle.set_modified(a_day_ago).unwrap();
        }
        let listed: BTreeSet<PathBuf> = [&stale, &fresh, &missing, &in_use]
            .into_iter()
            .cloned()
            .collect();
        save_registry(&registry, &listed);

        assert_eq!(cleanup_registry(&registry, SystemTime::now()), 1);
        assert!(!stale.exists(), "超过一天没修改的应删除");
        assert!(fresh.exists(), "一天内修改过的应保留");
        assert!(in_use.exists(), "正在下载的不应删除");
        assert!(unlisted.exists(), "不在清单里的文件不应被删");
        let left = load_registry(&registry);
        let expected: BTreeSet<PathBuf> = [&fresh, &in_use].into_iter().cloned().collect();
        assert_eq!(left, expected, "删掉的和已不存在的从清单移除");

        active.discard();
        for file in [&fresh, &unlisted] {
            std::fs::remove_file(file).unwrap();
        }
        std::fs::remove_file(&registry).unwrap();
    }
}
