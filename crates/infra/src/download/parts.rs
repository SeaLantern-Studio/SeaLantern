//! 下载中的临时文件。
//!
//! 每个任务的每一轮下载都写自己独占的临时文件 `<目标>.<随机>.part`，完成后
//! 再改名成目标文件：下载中途失败、取消，或者软件被关掉、崩溃，目标路径上
//! 都不会出现大小完整、内容残缺的文件，原来的同名文件也保持不动。临时文件
//! 用独占方式新建，不会打开、清空或删除别人（包括目录里原本就有的
//! `.part` 文件）的文件。
//!
//! 软件在下载途中崩溃或被关掉时，临时文件来不及删除。建临时文件前把路径
//! 记进数据目录下的清单，改名或删除后移除；软件启动时由
//! [`cleanup_stale_parts`] 删除清单里超过一天没修改的临时文件。只看清单，
//! 不扫描目录，不会删到不是本软件建的文件；按修改时间判断，正在下载的
//! 临时文件（包括另一个进程的）一直在被写入，不会被删。

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use crate::fs::StagedFile;
use crate::observability;

/// 下载中的临时文件的后缀。
const PART_SUFFIX: &str = ".part";

/// 超过多久没修改的临时文件视为上次运行中断留下的。
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// 临时文件清单的读写锁（同一进程内）。
static REGISTRY: Mutex<()> = Mutex::new(());

/// 本进程正在使用的临时文件，启动清理时跳过。
static ACTIVE: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

fn active() -> std::sync::MutexGuard<'static, HashSet<PathBuf>> {
    ACTIVE.lock().unwrap_or_else(|p| p.into_inner())
}

/// 一轮下载独占的临时文件。
///
/// 既没有 [`commit`](Self::commit) 也没有 [`discard`](Self::discard) 就被释放时
/// 同样删除临时文件。
#[derive(Debug)]
pub(super) struct PartFile {
    staged: Option<StagedFile>,
    path: PathBuf,
}

impl PartFile {
    /// 在目标文件旁边新建一个独占的临时文件；`size` 已知时预分配到完整大小。
    pub async fn create(target: &Path, size: Option<u64>) -> std::io::Result<Self> {
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent).await?;
        }
        let name = target
            .file_name()
            .ok_or_else(|| std::io::Error::other("save path has no file name"))?
            .to_string_lossy()
            .into_owned();
        let mut attempts = 0;
        let (path, file) = loop {
            let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
            let path = target.with_file_name(format!("{name}.{suffix}{PART_SUFFIX}"));
            record_part(&path);
            match tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .await
            {
                Ok(file) => break (path, file),
                Err(error) => {
                    forget_part(&path);
                    attempts += 1;
                    if error.kind() != std::io::ErrorKind::AlreadyExists || attempts >= 8 {
                        return Err(error);
                    }
                }
            }
        };
        active().insert(path.clone());
        let part = Self {
            staged: Some(StagedFile::new(target, &path)),
            path,
        };
        if let Some(size) = size
            && size > 0
        {
            file.set_len(size).await?;
        }
        Ok(part)
    }

    /// 临时文件的路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 改名成目标文件（替换已有的同名文件）。文件被占用时等待后重试。
    ///
    /// 每次改名前调用 `guard`，并在这次改名期间持有它的返回值；`guard`
    /// 返回错误（比如任务已被取消）就不再改名。成功时交回最后一次的返回值；
    /// 没改成时删除临时文件。
    pub async fn commit_guarded<G>(
        mut self,
        guard: impl FnMut() -> std::io::Result<G>,
    ) -> std::io::Result<G> {
        let staged = self.staged.take().expect("part file settled once");
        let result = staged.commit_guarded(guard).await;
        if result.is_err() {
            // 临时文件只归这个任务，`guard` 拒绝时也由这里删除。
            let _ = std::fs::remove_file(&self.path);
        }
        self.forget();
        result
    }

    /// 删除临时文件。
    pub fn discard(mut self) {
        if let Some(staged) = self.staged.take() {
            staged.discard();
        }
        self.forget();
    }

    fn forget(&self) {
        active().remove(&self.path);
        if !self.path.exists() {
            forget_part(&self.path);
        }
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if let Some(staged) = self.staged.take() {
            staged.discard();
            self.forget();
        }
    }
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
    let active = active().clone();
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

    fn temp_target() -> PathBuf {
        std::env::temp_dir().join(format!("sl-part-{}.bin", uuid::Uuid::new_v4()))
    }

    #[tokio::test]
    async fn commit_replaces_the_target_with_the_part_file() {
        let target = temp_target();
        std::fs::write(&target, b"old").unwrap();
        let part = PartFile::create(&target, None).await.unwrap();
        let path = part.path().to_path_buf();
        assert!(path.to_string_lossy().ends_with(PART_SUFFIX));
        std::fs::write(&path, b"new").unwrap();
        part.commit_guarded(|| Ok(())).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(!path.exists());
        assert!(!load_registry(&registry_path()).contains(&path));
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn a_refused_commit_keeps_the_target_and_removes_the_part_file() {
        let target = temp_target();
        std::fs::write(&target, b"old").unwrap();
        let part = PartFile::create(&target, None).await.unwrap();
        let path = part.path().to_path_buf();
        std::fs::write(&path, b"new").unwrap();
        let refused = part
            .commit_guarded(|| Err::<(), _>(std::io::Error::other("cancelled")))
            .await;
        assert!(refused.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"old", "没改名，目标文件不动");
        assert!(!path.exists());
        std::fs::remove_file(&target).unwrap();
    }

    #[tokio::test]
    async fn each_part_file_is_new_and_leaves_existing_ones_alone() {
        let target = temp_target();
        // 目录里原本就有的 `.part` 文件（别的软件或用户的）不能被动到。
        let foreign = PathBuf::from(format!("{}{PART_SUFFIX}", target.display()));
        std::fs::write(&foreign, b"someone else's").unwrap();

        let first = PartFile::create(&target, Some(4)).await.unwrap();
        let second = PartFile::create(&target, None).await.unwrap();
        assert_ne!(first.path(), second.path());
        assert_eq!(std::fs::metadata(first.path()).unwrap().len(), 4, "预分配到完整大小");
        let (a, b) = (first.path().to_path_buf(), second.path().to_path_buf());
        first.discard();
        drop(second);
        assert!(!a.exists() && !b.exists());
        assert_eq!(std::fs::read(&foreign).unwrap(), b"someone else's");
        assert!(!target.exists(), "没提交时不应出现目标文件");
        std::fs::remove_file(&foreign).unwrap();
    }

    #[test]
    fn only_listed_parts_untouched_for_a_day_are_removed() {
        let registry = std::env::temp_dir().join(format!("sl-parts-{}.json", uuid::Uuid::new_v4()));
        let part_of = |target: PathBuf| PathBuf::from(format!("{}{PART_SUFFIX}", target.display()));
        let stale = part_of(temp_target());
        let fresh = part_of(temp_target());
        let missing = part_of(temp_target());
        let unlisted = part_of(temp_target());
        let in_use = part_of(temp_target());
        active().insert(in_use.clone());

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

        active().remove(&in_use);
        for file in [&fresh, &unlisted, &in_use] {
            std::fs::remove_file(file).unwrap();
        }
        std::fs::remove_file(&registry).unwrap();
    }
}
