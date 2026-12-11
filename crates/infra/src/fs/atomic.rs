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
        match operation() {
            Err(error) if is_locked(&error) => match delays.next() {
                Some(delay) => tokio::time::sleep(*delay).await,
                None => return Err(error),
            },
            result => return result,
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
        match operation() {
            Err(error) if is_locked(&error) => match delays.next() {
                Some(delay) => std::thread::sleep(*delay),
                None => return Err(error),
            },
            result => return result,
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
