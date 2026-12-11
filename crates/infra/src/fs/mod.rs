//! 文件系统基础组件。
//!
//! 该模块有意将策略与基础设施层分离。它
//! 提供安全的路径处理、有界读取、原子写入、持久化
//! 格式以及可供上层组合的维护辅助工具。

mod atomic;
mod cache;
mod cleanup;
mod dir;
mod error;
mod hash;
mod lock;
mod metadata;
mod path;
mod persist;
mod read;

pub(crate) use atomic::{LOCKED_RETRY_DELAYS, retry_if_locked_with};
pub use atomic::{
    is_locked_error, retry_if_locked, retry_if_locked_blocking, write_atomic, write_atomic_blocking,
};
pub use cache::FileCache;
pub use cleanup::{clear_directory, remove_if_exists};
pub use dir::{ensure_dir, ensure_parent};
pub use error::FsError;
pub use hash::{
    digest_to_hex, find_sha256_in_line, is_sha256_hex, parse_sha256_from_checksum_content,
    sha256_file, sha256_hex,
};
pub use lock::FileLock;
pub use metadata::{FileMetadata, describe, file_size};
pub use path::SafeRelativePath;
pub use persist::{
    read_json, read_toml, read_yaml, write_json_atomic, write_toml_atomic, write_yaml_atomic,
};
pub use read::{DataLimit, read_limited, read_string_limited};

#[cfg(test)]
pub(crate) fn test_dir(label: &str) -> std::path::PathBuf {
    let path =
        std::env::temp_dir().join(format!("sealantern-infra-fs-{label}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).expect("create test directory");
    path
}
