//! 原子写入：先写同目录的临时文件，再改名替换目标文件。
//!
//! Windows 上杀毒软件常在文件刚写完时扫描并短暂锁住它，这时改名会失败。
//! 本模块的改名一律经过 [`retry_if_locked`] / [`retry_if_locked_blocking`]：
//! 遇到文件被占用的错误时等一会儿再试，其他错误照常返回。

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use cap_std::fs::{Dir, OpenOptions};
use uuid::Uuid;

use crate::observability;

use super::{FsError, SafeRelativePath, ensure_parent};

/// 文件被占用时，每次重试前等待的时间（共约 3 秒）。
pub(crate) const LOCKED_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1600),
];

/// 文件操作失败是否因为文件正被其他进程（通常是杀毒软件）占用。
///
/// 只认 Windows 上的拒绝访问（5）、共享冲突（32）、锁冲突（33）；其他平台
/// 不会因为别的进程打开着文件而改名失败。拒绝访问也可能是真的没有权限，
/// 那样重试约 3 秒后照样失败。
#[cfg(windows)]
pub fn is_locked_error(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// 文件操作失败是否因为文件正被其他进程占用；非 Windows 平台恒为否。
#[cfg(not(windows))]
pub fn is_locked_error(_error: &std::io::Error) -> bool {
    false
}

/// 执行 `operation`，遇到文件被占用（[`is_locked_error`]）时等待后重试，
/// 间隔从 100 ms 起逐次翻倍，最多 5 次。
///
/// 每次尝试都会重新调用 `operation`，等待期间不持有它内部的任何状态，
/// 调用方可以在每次尝试前重新检查条件。
pub async fn retry_if_locked<T>(
    operation: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    retry_if_locked_with(operation, is_locked_error, &LOCKED_RETRY_DELAYS).await
}

/// [`retry_if_locked`] 的同步版本，等待时阻塞当前线程；只在阻塞线程中使用。
pub fn retry_if_locked_blocking<T>(
    operation: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    retry_if_locked_blocking_with(operation, is_locked_error, &LOCKED_RETRY_DELAYS)
}

/// 可注入判断和间隔的 [`retry_if_locked`]，供测试模拟 Windows 的占用错误。
pub(crate) async fn retry_if_locked_with<T>(
    mut operation: impl FnMut() -> std::io::Result<T>,
    is_locked: impl Fn(&std::io::Error) -> bool,
    delays: &[Duration],
) -> std::io::Result<T> {
    let mut delays = delays.iter();
    loop {
        // 先取出错误再等待：等待期间不持有 `operation` 的任何返回值（它可能是一把锁）。
        let error = match operation() {
            Err(error) if is_locked(&error) => error,
            result => return result,
        };
        match delays.next() {
            Some(delay) => tokio::time::sleep(*delay).await,
            None => return Err(error),
        }
    }
}

fn retry_if_locked_blocking_with<T>(
    mut operation: impl FnMut() -> std::io::Result<T>,
    is_locked: impl Fn(&std::io::Error) -> bool,
    delays: &[Duration],
) -> std::io::Result<T> {
    let mut delays = delays.iter();
    loop {
        let error = match operation() {
            Err(error) if is_locked(&error) => error,
            result => return result,
        };
        match delays.next() {
            Some(delay) => std::thread::sleep(*delay),
            None => return Err(error),
        }
    }
}

/// 边写边落盘的暂存文件：先写到目标旁边的临时文件，完成后改名替换目标，
/// 失败或放弃时删除临时文件。
///
/// 适合内容大、需要边生成边写（或多个句柄同时写）的文件；内容已经整份在内存里
/// 时用 [`write_atomic`]。临时文件的名字由调用方决定（各模块的清理逻辑靠名字
/// 识别临时文件），必须和目标在同一个目录，改名才是原子的。
///
/// 既没有 [`commit`](Self::commit) 也没有 [`discard`](Self::discard) 就被释放
/// 时（中途出错、提前返回），同样删除临时文件，不会留下半截内容。
#[derive(Debug)]
pub struct StagedFile {
    target: std::path::PathBuf,
    temp: std::path::PathBuf,
    /// 已提交或已交出临时文件，释放时不再删除。
    settled: bool,
}

impl StagedFile {
    /// 准备把内容写到 `temp`，完成后替换 `target`。不会创建任何文件。
    pub fn new(target: impl Into<std::path::PathBuf>, temp: impl Into<std::path::PathBuf>) -> Self {
        Self {
            target: target.into(),
            temp: temp.into(),
            settled: false,
        }
    }

    /// 最终的目标文件。
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// 写入用的临时文件。
    pub fn temp_path(&self) -> &Path {
        &self.temp
    }

    /// 把临时文件改名替换目标；文件被占用时按 [`retry_if_locked`] 重试，
    /// 仍失败则删除临时文件。
    pub async fn commit(self) -> std::io::Result<()> {
        self.commit_guarded(|| Ok(())).await
    }

    /// [`commit`](Self::commit) 的同步版本，等待重试时阻塞当前线程；只在阻塞线程中使用。
    pub fn commit_blocking(mut self) -> std::io::Result<()> {
        let result = retry_if_locked_blocking(|| std::fs::rename(&self.temp, &self.target));
        if result.is_err() {
            let _ = std::fs::remove_file(&self.temp);
        }
        self.settled = true;
        result
    }

    /// 带检查的提交：每次改名前调用 `guard`，并在这次改名期间持有它的返回值
    /// （比如一把锁）；成功时把最后一次的返回值交回给调用方。
    ///
    /// `guard` 返回错误表示临时文件已经不归这次写入（比如同一路径开始了新的
    /// 写入），此时放弃提交、也不删除临时文件。改名最终失败时，删除临时文件前
    /// 同样先通过 `guard`。重试等待期间不持有 `guard` 的返回值。
    pub async fn commit_guarded<G>(
        self,
        guard: impl FnMut() -> std::io::Result<G>,
    ) -> std::io::Result<G> {
        self.commit_guarded_with(
            guard,
            |from, to| std::fs::rename(from, to),
            is_locked_error,
            &LOCKED_RETRY_DELAYS,
        )
        .await
    }

    /// 可注入改名、占用判断和间隔的 [`commit_guarded`](Self::commit_guarded)，供测试使用。
    pub(crate) async fn commit_guarded_with<G>(
        mut self,
        mut guard: impl FnMut() -> std::io::Result<G>,
        mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
        is_locked: impl Fn(&std::io::Error) -> bool,
        delays: &[Duration],
    ) -> std::io::Result<G> {
        self.settled = true;
        let mut released = false;
        let attempt = || {
            let held = guard().inspect_err(|_| released = true)?;
            rename(&self.temp, &self.target)?;
            Ok(held)
        };
        let result = retry_if_locked_with(attempt, &is_locked, delays).await;
        // 持有 guard 的返回值直到删除结束，期间临时文件不会换主。
        if result.is_err()
            && !released
            && let Ok(_held) = guard()
        {
            let _ = std::fs::remove_file(&self.temp);
        }
        result
    }

    /// 放弃这次写入：删除临时文件。
    pub fn discard(mut self) {
        self.settled = true;
        let _ = std::fs::remove_file(&self.temp);
    }

    /// 不再管理临时文件：释放时不删除，交给调用方处理。
    pub fn release(mut self) {
        self.settled = true;
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.settled {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

/// 通过同级临时文件原子性地替换整个文件。
///
/// 替换操作委托给平台特定的实现。它提供
/// 原子可见性，但不保证在所有支持的文件系统上父目录项的崩溃持久性。
pub async fn write_atomic(path: impl AsRef<Path>, contents: &[u8]) -> Result<(), FsError> {
    let path = path.as_ref();
    let result = write_atomic_inner(path, contents).await;
    if let Err(error) = &result {
        observability::atomic_write_failed(path, error);
    }
    result
}

/// 通过同级临时文件同步原子性地替换整个文件。
///
/// 此入口适用于不能等待异步 future 的受限运行时回调。调用方应仅写入小而有界的数据，
/// 避免在交互线程上执行长时间磁盘操作；文件被占用时最多会阻塞约 3 秒重试。
pub fn write_atomic_blocking(path: impl AsRef<Path>, contents: &[u8]) -> Result<(), FsError> {
    let path = path.as_ref();
    let result = write_atomic_blocking_inner(path, contents);
    if let Err(error) = &result {
        observability::atomic_write_failed(path, error);
    }
    result
}

async fn write_atomic_inner(path: &Path, contents: &[u8]) -> Result<(), FsError> {
    ensure_parent(path).await?;
    let destination = path.to_path_buf();
    let contents = contents.to_vec();
    tokio::task::spawn_blocking(move || write_atomic_blocking_inner(&destination, &contents))
        .await
        .map_err(|error| FsError::task("atomically replace file", error.to_string()))?
}

fn write_atomic_blocking_inner(path: &Path, contents: &[u8]) -> Result<(), FsError> {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    if !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent)
            .map_err(|error| FsError::io("create parent directory", parent, error))?;
    }

    // 以下照搬 atomicwrites 0.4.4 的 `AtomicFile::write_with_options`（配合
    // `AtomicFile::new(path, AllowOverwrite)`）：在目标所在目录建前缀为
    // `.atomicwrite` 的临时目录，以 `File::create` 的选项打开其中的
    // `tmpfile.tmp`，写入后 `sync_all`，再用 `atomicwrites::replace_atomic`
    // 改名替换目标；临时目录随 `TempDir` 释放而删除。唯一的不同是改名经过
    // `retry_if_locked_blocking`。atomicwrites 没有提供在写入和改名之间插入
    // 逻辑的接口，所以只能复制这几步；升级 atomicwrites 时请对照它的源码同步。
    let tmpdir_parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let tmpdir = tempfile::Builder::new()
        .prefix(".atomicwrite")
        .tempdir_in(tmpdir_parent)
        .map_err(|error| FsError::io("create temporary directory", tmpdir_parent, error))?;
    let tmppath = tmpdir.path().join("tmpfile.tmp");
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmppath)
            .map_err(|error| FsError::io("create temporary file", &tmppath, error))?;
        file.write_all(contents)
            .and_then(|()| file.sync_all())
            .map_err(|error| FsError::io("write temporary file", &tmppath, error))?;
    }
    retry_if_locked_blocking(|| atomicwrites::replace_atomic(&tmppath, path))
        .map_err(|error| FsError::io("atomically replace file", path, error))
}

/// 在基于能力的目录根内原子性地写入字节。
pub(crate) fn write_atomic_in(
    root: &Dir,
    path: &SafeRelativePath,
    contents: &[u8],
) -> Result<(), FsError> {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    if !parent.as_os_str().is_empty() {
        root.create_dir_all(parent)
            .map_err(|error| FsError::io("create cache directory", path.as_path(), error))?;
    }

    let file_name = path.file_name().ok_or_else(|| FsError::InvalidPath {
        path: path.to_path_buf(),
        reason: "destination has no file name",
    })?;
    let temporary = parent.join(format!(".{}.{}.tmp", file_name.to_string_lossy(), Uuid::new_v4()));

    let write_result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = root
            .open_with(&temporary, &options)
            .map_err(|error| FsError::io("create cache temporary file", &temporary, error))?;
        file.write_all(contents)
            .map_err(|error| FsError::io("write cache temporary file", &temporary, error))?;
        file.sync_all()
            .map_err(|error| FsError::io("sync cache temporary file", &temporary, error))?;
        retry_if_locked_blocking(|| root.rename(&temporary, root, path)).map_err(|error| {
            FsError::io("atomically replace cache entry", path.as_path(), error)
        })?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = root.remove_file(&temporary);
    }
    write_result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replaces_existing_file() {
        let root = crate::fs::test_dir("atomic");
        let target = root.join("settings.json");
        tokio::fs::write(&target, b"old").await.unwrap();

        write_atomic(&target, b"new").await.unwrap();

        assert_eq!(tokio::fs::read(&target).await.unwrap(), b"new");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 模拟 Windows 上文件被占用时的错误。
    fn locked() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked by another process")
    }

    const FAST: [Duration; 3] = [Duration::from_millis(1); 3];

    #[tokio::test]
    async fn locked_errors_are_retried_until_success() {
        let mut attempts = 0;
        let result = retry_if_locked_with(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(locked())
                } else {
                    Ok(attempts)
                }
            },
            |_| true,
            &FAST,
        )
        .await;
        assert_eq!(result.unwrap(), 3);
    }

    #[test]
    fn blocking_retry_gives_up_after_the_last_delay() {
        let mut attempts = 0;
        let result: std::io::Result<()> = retry_if_locked_blocking_with(
            || {
                attempts += 1;
                Err(locked())
            },
            |_| true,
            &FAST,
        );
        assert!(result.is_err());
        assert_eq!(attempts, FAST.len() + 1);
    }

    #[test]
    fn other_errors_are_returned_at_once() {
        let mut attempts = 0;
        let result: std::io::Result<()> = retry_if_locked_blocking_with(
            || {
                attempts += 1;
                Err(std::io::Error::other("disk full"))
            },
            |error| error.kind() == std::io::ErrorKind::PermissionDenied,
            &FAST,
        );
        assert!(result.is_err());
        assert_eq!(attempts, 1);
    }

    #[test]
    fn only_windows_lock_codes_count_as_locked() {
        let code = |code| std::io::Error::from_raw_os_error(code);
        let expected = cfg!(windows);
        assert_eq!(is_locked_error(&code(5)), expected);
        assert_eq!(is_locked_error(&code(32)), expected);
        assert_eq!(is_locked_error(&code(33)), expected);
        assert!(!is_locked_error(&code(2)));
        assert!(!is_locked_error(&std::io::Error::other("other")));
    }

    fn staged_in(name: &str) -> (std::path::PathBuf, StagedFile) {
        let root = crate::fs::test_dir(name);
        let staged = StagedFile::new(root.join("r.0.0.png"), root.join("r.0.0.42.png.part"));
        std::fs::write(staged.target(), b"old").unwrap();
        std::fs::write(staged.temp_path(), b"new").unwrap();
        (root, staged)
    }

    #[tokio::test]
    async fn staged_commit_replaces_the_target() {
        let (root, staged) = staged_in("staged-commit");
        let (target, temp) = (staged.target().to_path_buf(), staged.temp_path().to_path_buf());
        staged.commit().await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(!temp.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staged_commit_blocking_replaces_the_target() {
        let (root, staged) = staged_in("staged-commit-blocking");
        let (target, temp) = (staged.target().to_path_buf(), staged.temp_path().to_path_buf());
        staged.commit_blocking().unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(!temp.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unfinished_staged_file_is_removed_when_dropped() {
        let (root, staged) = staged_in("staged-drop");
        let (target, temp) = (staged.target().to_path_buf(), staged.temp_path().to_path_buf());
        drop(staged);
        assert!(!temp.exists(), "半截文件应删除");
        assert_eq!(std::fs::read(&target).unwrap(), b"old", "目标保持不动");

        let staged = StagedFile::new(&target, &temp);
        std::fs::write(&temp, b"kept").unwrap();
        staged.release();
        assert!(temp.exists(), "交出后不应删除");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn guarded_commit_leaves_a_taken_over_file_alone() {
        let (root, staged) = staged_in("staged-guard");
        let (target, temp) = (staged.target().to_path_buf(), staged.temp_path().to_path_buf());
        let refused = staged
            .commit_guarded(|| Err::<(), _>(std::io::Error::other("taken over")))
            .await;
        assert!(refused.is_err());
        assert!(temp.exists(), "临时文件已不归这次写入，不应删除");
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn failed_guarded_commit_removes_the_temp_only_while_still_owned() {
        let fail = |_: &Path, _: &Path| Err(std::io::Error::other("disk error"));

        let (root, staged) = staged_in("staged-fail-owned");
        let temp = staged.temp_path().to_path_buf();
        let result = staged
            .commit_guarded_with(|| Ok(()), fail, |_| false, &FAST)
            .await;
        assert!(result.is_err());
        assert!(!temp.exists(), "改名失败后应删除临时文件");
        std::fs::remove_dir_all(root).unwrap();

        // 改名失败后、删除前临时文件换了主：不删。
        let (root, staged) = staged_in("staged-fail-taken");
        let temp = staged.temp_path().to_path_buf();
        let mut calls = 0;
        let guard = || {
            calls += 1;
            if calls == 1 {
                Ok(())
            } else {
                Err(std::io::Error::other("taken over"))
            }
        };
        let result = staged
            .commit_guarded_with(guard, fail, |_| false, &FAST)
            .await;
        assert!(result.is_err());
        assert!(temp.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn blocking_write_leaves_no_temporary_directory() {
        let root = crate::fs::test_dir("atomic-temporary");
        let target = root.join("settings.json");

        write_atomic_blocking(&target, b"new").unwrap();

        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name != "settings.json")
            .collect();
        assert!(leftovers.is_empty(), "不应残留临时目录: {leftovers:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn blocking_replaces_existing_file() {
        let root = crate::fs::test_dir("atomic-blocking");
        let target = root.join("settings.json");
        std::fs::write(&target, b"old").unwrap();

        write_atomic_blocking(&target, b"new").unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        std::fs::remove_dir_all(root).unwrap();
    }
}
