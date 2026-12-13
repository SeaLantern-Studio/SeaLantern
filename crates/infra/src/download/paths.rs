//! 目标路径归哪个下载任务。
//!
//! 每个目标路径同一时间只归一个任务（持有者）。持有者从创建起占着路径，
//! 直到它收尾结束（临时文件改名或删除完）。
//!
//! 持有者被取消后，收尾完之前这个路径上不能开始新的下载：这期间到来的
//! 创建登记为唯一的“等待者”，不建文件、不发请求；收尾结束时等待者接手
//! 并开始下载。取消等待者直接撤掉它。
//!
//! 路径比较在 Windows 和 macOS 上不分大小写，在 Linux 上区分。登记只在本
//! 进程内有效。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use tokio::sync::oneshot;
use uuid::Uuid;

use crate::download::status::DownloadStatus;

static PATHS: LazyLock<Mutex<HashMap<String, Entry>>> = LazyLock::new(Default::default);

/// 改名时最多尝试多少个序号。
const MAX_RENAME_ATTEMPTS: u32 = 9999;

#[derive(Debug, Clone)]
struct Slot {
    id: Uuid,
    status: Arc<DownloadStatus>,
}

#[derive(Debug)]
struct Waiter {
    slot: Slot,
    /// 持有者收尾结束时发出，等待者收到后开始下载。
    start: oneshot::Sender<()>,
}

#[derive(Debug, Default)]
struct Entry {
    holder: Option<Slot>,
    waiter: Option<Waiter>,
}

impl Entry {
    /// 当前占着路径、还没被取消的任务。
    fn occupant(&self) -> Option<&Slot> {
        if let Some(waiter) = &self.waiter
            && !waiter.slot.status.cancelled()
        {
            return Some(&waiter.slot);
        }
        self.holder.as_ref().filter(|h| !h.status.cancelled())
    }
}

/// 路径登记表的锁；检查和登记在同一次加锁里完成。
pub(super) struct Paths {
    guard: std::sync::MutexGuard<'static, HashMap<String, Entry>>,
}

/// 登记的结果：路径的键，以及要不要等前一个任务收尾。
#[derive(Debug)]
pub(super) struct Reservation {
    pub key: String,
    /// 为 `Some` 时要等它收到信号才能开始；发送端被丢弃表示被撤掉了。
    pub start: Option<oneshot::Receiver<()>>,
}

impl Paths {
    pub fn lock() -> Self {
        Self {
            guard: PATHS.lock().unwrap_or_else(|p| p.into_inner()),
        }
    }

    /// 路径是否正被一个没取消的任务（持有者或等待者）占着。
    pub fn in_use(&self, key: &str) -> bool {
        self.guard.get(key).is_some_and(|e| e.occupant().is_some())
    }

    /// 把路径登记给任务 `id`。
    ///
    /// 占着路径的任务（如有）会被取消（“替换”）；调用方应先用 [`Self::in_use`]
    /// 判断是否允许替换。前一个持有者被取消、还没收尾完时，新任务成为等待者。
    pub fn reserve(&mut self, key: String, id: Uuid, status: Arc<DownloadStatus>) -> Reservation {
        let entry = self.guard.entry(key.clone()).or_default();
        if let Some(waiter) = entry.waiter.take() {
            // 被替换或已取消的等待者直接撤掉（丢弃它的开始信号）。
            waiter.slot.status.cancel();
        }
        let slot = Slot { id, status };
        match &entry.holder {
            None => {
                entry.holder = Some(slot);
                Reservation { key, start: None }
            }
            Some(holder) => {
                holder.status.cancel();
                let (start, wait) = oneshot::channel();
                entry.waiter = Some(Waiter { slot, start });
                Reservation { key, start: Some(wait) }
            }
        }
    }

    /// 在 `path` 所在目录里找一个没被登记、磁盘上也不存在的名字：
    /// `name (1).ext`、`name (2).ext`……
    pub fn free_name(&self, path: &Path) -> Option<PathBuf> {
        let stem = path.file_stem()?.to_string_lossy().into_owned();
        let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
        (1..=MAX_RENAME_ATTEMPTS)
            .map(|n| {
                let name = match &ext {
                    Some(ext) => format!("{stem} ({n}).{ext}"),
                    None => format!("{stem} ({n})"),
                };
                path.with_file_name(name)
            })
            .find(|candidate| !self.guard.contains_key(&path_key(candidate)) && !exists(candidate))
    }
}

/// 任务结束（收尾完）或被撤掉时注销登记。
///
/// 注销的是持有者时，等待者（如有且没被取消）接手路径并收到开始信号。
pub(super) fn release(key: &str, id: Uuid) {
    let mut paths = PATHS.lock().unwrap_or_else(|p| p.into_inner());
    let Some(entry) = paths.get_mut(key) else {
        return;
    };
    if entry.waiter.as_ref().is_some_and(|w| w.slot.id == id) {
        entry.waiter = None;
    } else if entry.holder.as_ref().is_some_and(|h| h.id == id) {
        entry.holder = None;
        if let Some(waiter) = entry.waiter.take()
            && !waiter.slot.status.cancelled()
            && waiter.start.send(()).is_ok()
        {
            entry.holder = Some(waiter.slot);
        }
    }
    if entry.holder.is_none() && entry.waiter.is_none() {
        paths.remove(key);
    }
}

/// 磁盘上是否已有这个路径（文件、目录或链接）。
pub(super) fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// 路径登记用的键：转成绝对路径；Windows 和 macOS 上不分大小写。
pub(super) fn path_key(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let key = absolute.to_string_lossy().into_owned();
    if cfg!(any(windows, target_os = "macos")) {
        key.to_lowercase()
    } else {
        key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_target() -> PathBuf {
        std::env::temp_dir().join(format!("sl-path-{}.jar", uuid::Uuid::new_v4()))
    }

    fn status() -> Arc<DownloadStatus> {
        Arc::new(DownloadStatus::for_test(0))
    }

    #[test]
    fn first_task_holds_the_path() {
        let key = path_key(&temp_target());
        let mut paths = Paths::lock();
        assert!(!paths.in_use(&key));
        let reservation = paths.reserve(key.clone(), Uuid::new_v4(), status());
        assert!(reservation.start.is_none());
        assert!(paths.in_use(&key));
        drop(paths);
        let id = Uuid::new_v4();
        release(&key, id);
        assert!(Paths::lock().in_use(&key), "别的任务不能注销持有者");
    }

    #[tokio::test]
    async fn waiter_starts_after_the_cancelled_holder_finishes() {
        let key = path_key(&temp_target());
        let (holder, holder_status) = (Uuid::new_v4(), status());
        Paths::lock().reserve(key.clone(), holder, Arc::clone(&holder_status));
        holder_status.cancel();
        assert!(!Paths::lock().in_use(&key), "被取消的持有者不再占着路径");

        let waiter_status = status();
        let reservation =
            Paths::lock().reserve(key.clone(), Uuid::new_v4(), Arc::clone(&waiter_status));
        let start = reservation.start.expect("要等前一个任务收尾");
        assert!(Paths::lock().in_use(&key), "等待者占着路径");
        release(&key, holder);
        start.await.expect("收尾结束后开始");
        assert!(!waiter_status.cancelled());
    }

    #[tokio::test]
    async fn replacing_a_waiter_cancels_it_and_takes_its_place() {
        let key = path_key(&temp_target());
        let (holder, holder_status) = (Uuid::new_v4(), status());
        Paths::lock().reserve(key.clone(), holder, Arc::clone(&holder_status));
        holder_status.cancel();
        let first = status();
        let first_wait = Paths::lock()
            .reserve(key.clone(), Uuid::new_v4(), Arc::clone(&first))
            .start
            .unwrap();
        let second_wait = Paths::lock()
            .reserve(key.clone(), Uuid::new_v4(), status())
            .start
            .unwrap();
        assert!(first.cancelled(), "被替换的等待者被取消");
        assert!(first_wait.await.is_err(), "被替换的等待者不会开始");
        release(&key, holder);
        second_wait.await.expect("新的等待者开始");
    }

    #[tokio::test]
    async fn cancelled_waiter_is_skipped_when_the_holder_finishes() {
        let key = path_key(&temp_target());
        let (holder, holder_status) = (Uuid::new_v4(), status());
        Paths::lock().reserve(key.clone(), holder, Arc::clone(&holder_status));
        holder_status.cancel();
        let waiter_status = status();
        let wait = Paths::lock()
            .reserve(key.clone(), Uuid::new_v4(), Arc::clone(&waiter_status))
            .start
            .unwrap();
        waiter_status.cancel();
        release(&key, holder);
        assert!(wait.await.is_err());
        assert!(!Paths::lock().in_use(&key));
        assert!(!PATHS.lock().unwrap().contains_key(&key), "没人占着时登记被移除");
    }

    #[test]
    fn free_name_skips_registered_and_existing_names() {
        let target = temp_target();
        let first = Paths::lock().free_name(&target).unwrap();
        let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
        let stem = target.file_stem().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(&first), format!("{stem} (1).jar"));

        std::fs::write(&first, b"x").unwrap();
        let second = Paths::lock().free_name(&target).unwrap();
        assert_eq!(name(&second), format!("{stem} (2).jar"));
        let (id, key) = (Uuid::new_v4(), path_key(&second));
        Paths::lock().reserve(key.clone(), id, status());
        let third = Paths::lock().free_name(&target).unwrap();
        assert_eq!(name(&third), format!("{stem} (3).jar"));
        release(&key, id);
        std::fs::remove_file(&first).unwrap();

        let bare = std::env::temp_dir().join(format!("sl-path-{}", uuid::Uuid::new_v4()));
        assert!(name(&Paths::lock().free_name(&bare).unwrap()).ends_with(" (1)"));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn keys_ignore_case_on_windows_and_macos() {
        assert_eq!(path_key(Path::new("/Tmp/Server.JAR")), path_key(Path::new("/tmp/server.jar")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn keys_are_case_sensitive_on_linux() {
        assert_ne!(path_key(Path::new("/tmp/Server.jar")), path_key(Path::new("/tmp/server.jar")));
    }
}
