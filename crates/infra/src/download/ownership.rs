//! 保存路径归哪个下载任务。
//!
//! 下载失败或取消后要删除没下完的文件，但删除发生在后台收尾时：任务从
//! 管理器里移除之后，用户可能已经用同一个路径开始了新的下载。新任务在
//! 建文件前登记路径，旧任务删除前确认路径仍归自己；两步都在同一把锁里，
//! 不会删掉新任务的文件。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

static OWNERS: LazyLock<Mutex<HashMap<PathBuf, u64>>> = LazyLock::new(Default::default);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn owners() -> std::sync::MutexGuard<'static, HashMap<PathBuf, u64>> {
    OWNERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 一个下载任务对保存路径的登记。
#[derive(Debug)]
pub(super) struct PathClaim {
    path: PathBuf,
    id: u64,
}

impl PathClaim {
    /// 把路径登记到新任务名下（之前的任务随之失去它）。
    pub fn take(path: &str) -> Self {
        let claim = Self {
            path: PathBuf::from(path),
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        };
        owners().insert(claim.path.clone(), claim.id);
        claim
    }

    /// 任务结束时注销；`remove_file` 为真且路径仍归这个任务时删除文件。
    pub fn release(self, remove_file: bool) {
        let mut owners = owners();
        if owners.get(&self.path) != Some(&self.id) {
            return;
        }
        if remove_file {
            // 持锁删除：新任务要等这里结束才能登记、再建文件。
            let _ = std::fs::remove_file(&self.path);
        }
        owners.remove(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file() -> String {
        let path = std::env::temp_dir().join(format!("sl-claim-{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"partial").unwrap();
        path.to_str().unwrap().to_string()
    }

    #[test]
    fn owner_removes_its_unfinished_file() {
        let path = temp_file();
        PathClaim::take(&path).release(true);
        assert!(!std::path::Path::new(&path).exists());
    }

    #[test]
    fn a_previous_task_does_not_remove_the_new_tasks_file() {
        let path = temp_file();
        let old = PathClaim::take(&path);
        let new = PathClaim::take(&path);
        old.release(true);
        assert!(std::path::Path::new(&path).exists());
        new.release(true);
        assert!(!std::path::Path::new(&path).exists());
    }

    #[test]
    fn finished_tasks_keep_the_file() {
        let path = temp_file();
        PathClaim::take(&path).release(false);
        assert!(std::path::Path::new(&path).exists());
        std::fs::remove_file(&path).unwrap();
    }
}
