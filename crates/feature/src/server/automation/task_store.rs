//! 任务文件的读写：实例目录 `.sealantern/automation/` 下，`tasks/*.yaml` 一个文件一个任务，
//! `settings.yaml` 放跨任务的设置。格式见 [`super::task_file`]。
//!
//! - 只认 `tasks/` 下扩展名是 `.yaml` 的文件；文件名不可靠，任务靠文件里的 `id` 区分。
//! - 写文件用原子写入（先写临时文件再改名）。只在实例目录存在时建 `.sealantern/automation/tasks`，
//!   不会建出实例目录本身。
//! - 软件新建的任务按任务名起文件名（去掉不能用的字符，重名加 `-2`），改名时文件跟着改名。
//! - 永远不改、不删、不覆盖写坏的文件（读不出来的文件只报告）。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, FixedOffset, Local, Utc};
use sha2::{Digest, Sha256};

use super::task_file::{
    self, AutomationFileSettings, AutomationTaskEntry, FileProblem, TaskDocument,
};

/// 自动任务文件夹（相对实例目录）。
pub const AUTOMATION_DIR: &str = ".sealantern/automation";
const TASKS_DIR: &str = "tasks";
const SETTINGS_FILE: &str = "settings.yaml";
const EXTENSION: &str = "yaml";
/// 文件名里任务名部分最多多少个字符。
const NAME_MAX_CHARS: usize = 60;
/// 单个文件最大字节数，超过的当作文件有误（不读进内存）；写出来会超过的不写。
pub const FILE_MAX_BYTES: u64 = 1024 * 1024;

pub fn tasks_dir(instance_dir: &Path) -> PathBuf {
    instance_dir.join(AUTOMATION_DIR).join(TASKS_DIR)
}

pub fn settings_path(instance_dir: &Path) -> PathBuf {
    instance_dir.join(AUTOMATION_DIR).join(SETTINGS_FILE)
}

/// 读写失败（文件系统层面的）。
#[derive(Debug, thiserror::Error)]
pub enum TaskStoreError {
    #[error("instance directory {0} does not exist")]
    InstanceMissing(PathBuf),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{0}")]
    Write(#[from] sealantern_infra::fs::FsError),
    /// 写出来的文件会超过 [`FILE_MAX_BYTES`]：重新读时会当成文件有误，所以不写。
    #[error("{0}: task file would exceed the 1 MiB size limit")]
    TooLarge(PathBuf),
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> TaskStoreError + '_ {
    move |source| TaskStoreError::Io { path: path.to_path_buf(), source }
}

/// 读到的一个任务文件。
#[derive(Debug, Clone)]
pub struct TaskFile {
    pub path: PathBuf,
    /// 文件内容的哈希：内容没变就不重新处理；保存前用它确认文件没被外面改过。
    pub revision: String,
    /// 文件系统记的创建时间（读不到用修改时间），文件里没写 `created` 时用。
    pub file_created: DateTime<Utc>,
    pub parsed: Result<TaskDocument, FileProblem>,
    /// 读成功时的原文：内容检查报错时用它找出第几步在哪一行（[`task_file::step_position`]）。
    pub source: Option<String>,
    /// 读不出来时尽量找出的 id 和名字。
    pub fallback_id: Option<String>,
    pub fallback_name: Option<String>,
}

impl TaskFile {
    /// 文件名（显示用）。
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// 任务 id：读出来的，或者从坏文件里尽量找出的。
    pub fn id(&self) -> Option<&str> {
        match &self.parsed {
            Ok(document) => Some(&document.entry.id),
            Err(_) => self.fallback_id.as_deref(),
        }
    }

    /// 创建时间：文件里写的，没写就用文件系统的。
    pub fn created(&self) -> DateTime<FixedOffset> {
        self.parsed
            .as_ref()
            .ok()
            .and_then(|document| document.created)
            .unwrap_or_else(|| self.file_created.with_timezone(&Local).fixed_offset())
    }
}

pub fn revision_of(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest
        .iter()
        .take(12)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 读这个实例的所有任务文件（按文件名排序）。没有文件夹时为空。
pub async fn scan(instance_dir: &Path) -> Result<Vec<TaskFile>, TaskStoreError> {
    let dir = tasks_dir(instance_dir);
    let mut entries = match tokio::fs::read_dir(&dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(&dir)(error)),
    };
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(io_error(&dir))? {
        let path = entry.path();
        let is_yaml = path.extension().is_some_and(|ext| ext == EXTENSION);
        let is_file = entry.file_type().await.is_ok_and(|kind| kind.is_file());
        if is_yaml && is_file {
            paths.push(path);
        }
    }
    paths.sort();
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        match read_file(path.clone()).await {
            Ok(file) => files.push(file),
            // 列出来之后、读之前被删了：当它不在
            Err(TaskStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound => {}
            // 一个文件读不了（没有权限、被占用）只影响它自己，别的任务照常读
            Err(error) => files.push(unreadable(path, &error)),
        }
    }
    Ok(files)
}

/// 只读文件开头一段，尽量认出任务 ID 和名字。
async fn read_head(path: &Path) -> (Option<String>, Option<String>) {
    use tokio::io::AsyncReadExt;
    const HEAD_BYTES: u64 = 64 * 1024;
    let mut head = Vec::new();
    let read = async {
        tokio::fs::File::open(path)
            .await?
            .take(HEAD_BYTES)
            .read_to_end(&mut head)
            .await
    };
    if read.await.is_err() {
        return (None, None);
    }
    task_file::lenient_identity(&String::from_utf8_lossy(&head))
}

/// 读不了的文件：列为文件有误，拿不到任务 ID。
fn unreadable(path: PathBuf, error: &TaskStoreError) -> TaskFile {
    TaskFile {
        revision: format!("unreadable-{error}"),
        file_created: Utc::now(),
        parsed: Err(FileProblem {
            line: None,
            column: None,
            message: sealantern_contract::automation::RunMessage::new("file_unreadable"),
        }),
        source: None,
        fallback_id: None,
        fallback_name: None,
        path,
    }
}

/// 读一个任务文件。
pub async fn read_file(path: PathBuf) -> Result<TaskFile, TaskStoreError> {
    let metadata = tokio::fs::metadata(&path).await.map_err(io_error(&path))?;
    let file_created = metadata
        .created()
        .or_else(|_| metadata.modified())
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(|_| Utc::now());
    if metadata.len() > FILE_MAX_BYTES {
        // 太大的不整个读进来，只看开头认出是哪个任务（id、name 在文件开头）
        let (fallback_id, fallback_name) = read_head(&path).await;
        return Ok(TaskFile {
            revision: format!("size-{}", metadata.len()),
            file_created,
            parsed: Err(FileProblem {
                line: None,
                column: None,
                message: sealantern_contract::automation::RunMessage::new("file_too_large"),
            }),
            source: None,
            fallback_id,
            fallback_name,
            path,
        });
    }
    let bytes = tokio::fs::read(&path).await.map_err(io_error(&path))?;
    let revision = revision_of(&bytes);
    let mut source = None;
    let (parsed, fallback_id, fallback_name) = match String::from_utf8(bytes) {
        Ok(text) => {
            let parsed = task_file::parse(&text);
            let (id, name) = if parsed.is_err() {
                task_file::lenient_identity(&text)
            } else {
                (None, None)
            };
            if parsed.is_ok() {
                source = Some(text);
            }
            (parsed, id, name)
        }
        Err(error) => {
            // 编码不对（比如记事本存成了 GBK）也尽量认出是哪个任务：不然会当成文件没了，
            // 执行记录标成已删除、次数清零
            let (id, name) =
                task_file::lenient_identity(&String::from_utf8_lossy(error.as_bytes()));
            // 名字里的字认不出来（乱码）时不用，界面上显示文件名
            let name = name.filter(|name| !name.contains(char::REPLACEMENT_CHARACTER));
            (
                Err(FileProblem {
                    line: None,
                    column: None,
                    message: sealantern_contract::automation::RunMessage::new("file_not_utf8"),
                }),
                id,
                name,
            )
        }
    };
    Ok(TaskFile {
        path,
        revision,
        file_created,
        parsed,
        source,
        fallback_id,
        fallback_name,
    })
}

/// 判断文件有没有变化用的「指纹」：每个文件的名字、大小、修改时间。
pub type Fingerprint = Vec<(String, u64, Option<SystemTime>)>;

/// 这个实例的任务文件夹和设置文件的指纹（每隔两秒比一次，变了才读内容）。
pub async fn fingerprint(instance_dir: &Path) -> Fingerprint {
    let mut out = Vec::new();
    let settings = settings_path(instance_dir);
    if let Ok(metadata) = tokio::fs::metadata(&settings).await {
        out.push((SETTINGS_FILE.to_owned(), metadata.len(), metadata.modified().ok()));
    }
    let dir = tasks_dir(instance_dir);
    if let Ok(mut entries) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if let Ok(metadata) = entry.metadata().await {
                out.push((
                    entry.file_name().to_string_lossy().into_owned(),
                    metadata.len(),
                    metadata.modified().ok(),
                ));
            }
        }
    }
    out.sort();
    out
}

/// 写一个任务。`existing` 是它现在的文件（新建时为空）：任务名对应的文件名没变就原地写；
/// 变了就写到新文件名再删掉旧文件。返回写到的文件和新内容的版本号。
pub async fn save(
    instance_dir: &Path,
    existing: Option<&Path>,
    entry: &AutomationTaskEntry,
    created: DateTime<FixedOffset>,
) -> Result<(PathBuf, String), TaskStoreError> {
    if !instance_dir.is_dir() {
        return Err(TaskStoreError::InstanceMissing(instance_dir.to_path_buf()));
    }
    let dir = tasks_dir(instance_dir);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(io_error(&dir))?;
    let path = match existing {
        Some(path) if file_matches_name(path, &entry.name) => path.to_path_buf(),
        _ => free_path(&dir, &entry.name, existing).await,
    };
    let text = task_file::write(entry, created);
    // 太大的文件重新读时会当成文件有误：不写，原来的文件保持能用（编辑页的检查会先拦下）
    if text.len() as u64 > FILE_MAX_BYTES {
        return Err(TaskStoreError::TooLarge(path));
    }
    sealantern_infra::fs::write_atomic(&path, text.as_bytes()).await?;
    if let Some(old) = existing.filter(|old| *old != path) {
        match tokio::fs::remove_file(old).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(old)(error)),
        }
    }
    Ok((path, revision_of(text.as_bytes())))
}

/// 删掉一个任务文件。
pub async fn remove(path: &Path) -> Result<(), TaskStoreError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(path)(error)),
    }
}

/// 删除时暂放任务文件的地方（相对实例目录）：应用自己的文件夹，用户的文件不会放在这里，
/// 读任务时也不会读到。
const REMOVING_DIR: &str = "removing";

/// 暂放文件的名字：`原文件名.8 位十六进制`（原文件名以 `.yaml` 结尾）。只认这个样子的。
fn staged_name(original: &str) -> String {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("{original}.{}", &suffix[..8])
}

/// 暂放的文件名对应的原文件名；不是应用生成的暂放文件名时为空。
fn original_of_staged(name: &str) -> Option<&str> {
    let (original, suffix) = name.rsplit_once('.')?;
    let ours = suffix.len() == 8
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && original.len() > EXTENSION.len() + 1
        && original.ends_with(&format!(".{EXTENSION}"))
        && !original.contains(['/', '\\']);
    ours.then_some(original)
}

fn removing_dir(instance_dir: &Path) -> PathBuf {
    instance_dir.join(AUTOMATION_DIR).join(REMOVING_DIR)
}

/// [`remove_if_unchanged`] 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// 是确认时的那个版本，删掉了。
    Removed,
    /// 文件已经不在这里了（被删、被移走）：什么都没删。
    Missing,
    /// 内容已经不是确认时的版本（软件外面刚改过、换过）：没删，放回去了。
    Changed,
    /// 内容不是确认时的版本，但原处已经有了别的文件，不能不覆盖地放回去：没删，留在
    /// 这个暂放的地方（下次读任务时列成文件问题）。
    LeftAt(PathBuf),
}

/// 只在文件还是 `revision` 那个版本时删掉它。
///
/// 不能先读、对上了再按路径删：读完到删之间软件外面可能刚好换了文件，删掉的就是新的。
/// 所以先改名挪到应用自己的暂放文件夹（同一个实例目录里，改名是原子的，之后外面再写到原来
/// 的位置也不会被删），读挪过去的这份对版本：对上了才删；对不上就放回去。放回去不覆盖：
/// 原处已经有了新文件时留在暂放的地方。软件在这期间退出，下次读任务前放回去
/// （[`recover_removals`]）。
pub async fn remove_if_unchanged(
    instance_dir: &Path,
    path: &Path,
    revision: &str,
) -> Result<Removal, TaskStoreError> {
    let Some(name) = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return Ok(Removal::Missing);
    };
    let dir = removing_dir(instance_dir);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(io_error(&dir))?;
    let staged = dir.join(staged_name(&name));
    match tokio::fs::rename(path, &staged).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Removal::Missing),
        Err(error) => return Err(io_error(path)(error)),
    }
    let current = match tokio::fs::metadata(&staged).await {
        Ok(metadata) if metadata.len() > FILE_MAX_BYTES => Ok(None),
        Ok(_) => tokio::fs::read(&staged)
            .await
            .map(|bytes| Some(revision_of(&bytes))),
        Err(error) => Err(error),
    };
    if let Ok(Some(found)) = &current
        && found == revision
    {
        match tokio::fs::remove_file(&staged).await {
            Ok(()) => return Ok(Removal::Removed),
            Err(error) => {
                put_back(&staged, path).await;
                return Err(io_error(&staged)(error));
            }
        }
    }
    let placed = put_back(&staged, path).await;
    match current {
        Err(error) => Err(io_error(&staged)(error)),
        Ok(_) if placed => Ok(Removal::Changed),
        Ok(_) => Ok(Removal::LeftAt(staged)),
    }
}

/// 上次删除到一半（暂放之后、删掉或放回之前）软件退出了：暂放的文件放回任务文件夹，不丢。
/// 只动暂放文件夹里应用生成的名字的普通文件。原处已经有文件时不覆盖，留在暂放的地方，
/// 返回这些（调用方列成文件问题，写明在哪，由用户决定留哪份）。
pub async fn recover_removals(instance_dir: &Path) -> Vec<PathBuf> {
    let dir = removing_dir(instance_dir);
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return Vec::new();
    };
    let tasks = tasks_dir(instance_dir);
    let mut left = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(original) = original_of_staged(&name) else {
            continue;
        };
        let is_file = tokio::fs::symlink_metadata(entry.path())
            .await
            .is_ok_and(|metadata| metadata.is_file());
        if !is_file {
            continue;
        }
        if !put_back(&entry.path(), &tasks.join(original)).await {
            left.push(entry.path());
        }
    }
    left
}

/// 把暂放的文件放回 `original`，不覆盖：用硬链接放（目标已经存在时失败，Windows、Linux、
/// macOS 都一样），放好了再删暂放的。放不回去（原处已经有文件、文件系统不支持硬链接等）时
/// 留在原地，返回假。
async fn put_back(staged: &Path, original: &Path) -> bool {
    let (from, to) = (staged.to_path_buf(), original.to_path_buf());
    let placed = tokio::task::spawn_blocking(move || {
        std::fs::hard_link(&from, &to)?;
        std::fs::remove_file(&from)
    })
    .await;
    match placed {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            tracing::warn!(staged = %staged.display(), original = %original.display(), error = %error, "kept a task file aside because it could not be put back without overwriting");
            false
        }
        Err(_) => false,
    }
}

/// 读设置文件；没有文件时是默认设置。
pub async fn read_settings(
    instance_dir: &Path,
) -> Result<Result<AutomationFileSettings, FileProblem>, TaskStoreError> {
    let path = settings_path(instance_dir);
    match tokio::fs::read(&path).await {
        Ok(bytes) => Ok(match String::from_utf8(bytes) {
            Ok(text) => task_file::parse_settings(&text),
            Err(_) => Err(FileProblem {
                line: None,
                column: None,
                message: sealantern_contract::automation::RunMessage::new("file_not_utf8"),
            }),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(Ok(AutomationFileSettings::default()))
        }
        Err(error) => Err(io_error(&path)(error)),
    }
}

/// 写设置文件。
pub async fn save_settings(
    instance_dir: &Path,
    settings: &AutomationFileSettings,
) -> Result<(), TaskStoreError> {
    if !instance_dir.is_dir() {
        return Err(TaskStoreError::InstanceMissing(instance_dir.to_path_buf()));
    }
    let path = settings_path(instance_dir);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(io_error(parent))?;
    }
    sealantern_infra::fs::write_atomic(&path, task_file::write_settings(settings).as_bytes())
        .await?;
    Ok(())
}

/// 任务名换成文件名的主体：去掉文件名里不能用的字符，空的用 `task`。
fn base_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .take(NAME_MAX_CHARS)
        .collect();
    // Windows 不允许文件名以点或空格结尾
    let cleaned = cleaned
        .trim_end_matches(['.', ' '])
        .trim_start_matches('.')
        .to_owned();
    if cleaned.is_empty() || is_reserved_windows_name(&cleaned) {
        format!("task-{cleaned}").trim_end_matches('-').to_owned()
    } else {
        cleaned
    }
}

fn is_reserved_windows_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or(&upper);
    matches!(stem, "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

/// 文件名是不是这个任务名对应的（`名字.yaml` 或 `名字-N.yaml`）。
fn file_matches_name(path: &Path, name: &str) -> bool {
    let Some(stem) = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
    else {
        return false;
    };
    let base = base_name(name);
    stem == base
        || stem
            .strip_prefix(&base)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|number| number.parse::<u32>().is_ok_and(|number| number >= 2))
}

/// 找一个没被占用的文件名：`名字.yaml`、`名字-2.yaml`……（`except` 是这个任务现在的文件，不算占用）。
async fn free_path(dir: &Path, name: &str, except: Option<&Path>) -> PathBuf {
    let base = base_name(name);
    for number in 1u32.. {
        let file = if number == 1 {
            format!("{base}.{EXTENSION}")
        } else {
            format!("{base}-{number}.{EXTENSION}")
        };
        let path = dir.join(file);
        if Some(path.as_path()) == except || !taken(&path).await {
            return path;
        }
    }
    unreachable!("ran out of file names")
}

/// 文件名被占用（不区分大小写，Windows 上 `A.yaml` 和 `a.yaml` 是同一个文件）。
async fn taken(path: &Path) -> bool {
    if tokio::fs::try_exists(path).await.unwrap_or(true) {
        return true;
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let wanted = name.to_string_lossy().to_lowercase();
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return false;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if entry.file_name().to_string_lossy().to_lowercase() == wanted {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只删确认时的那个版本：对上了删掉；内容已经换了的不删、放回原处；已经不在的什么都不删。
    #[tokio::test]
    async fn removal_only_takes_the_confirmed_version() {
        let instance = tempfile::tempdir().unwrap();
        let dir = tasks_dir(instance.path());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.yaml");
        std::fs::write(&path, "old").unwrap();
        let old = revision_of(b"old");

        std::fs::write(&path, "new").unwrap();
        assert_eq!(
            remove_if_unchanged(instance.path(), &path, &old)
                .await
                .unwrap(),
            Removal::Changed
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new");

        assert_eq!(
            remove_if_unchanged(instance.path(), &path, &revision_of(b"new"))
                .await
                .unwrap(),
            Removal::Removed
        );
        assert!(!path.exists());
        assert_eq!(
            remove_if_unchanged(instance.path(), &path, &old)
                .await
                .unwrap(),
            Removal::Missing
        );
        // 不留暂放的文件
        assert_eq!(
            std::fs::read_dir(removing_dir(instance.path()))
                .unwrap()
                .count(),
            0
        );
    }

    /// 放回去时原来的位置上已经有了新文件（暂放之后外面又写了一份）：不覆盖、不改名，留在暂放的
    /// 地方。
    #[tokio::test]
    async fn putting_back_never_overwrites_a_newer_file() {
        let instance = tempfile::tempdir().unwrap();
        let dir = tasks_dir(instance.path());
        std::fs::create_dir_all(&dir).unwrap();
        let removing = removing_dir(instance.path());
        std::fs::create_dir_all(&removing).unwrap();
        let path = dir.join("a.yaml");
        let staged = removing.join("a.yaml.0badf00d");
        std::fs::write(&staged, "staged").unwrap();
        std::fs::write(&path, "written meanwhile").unwrap();
        assert!(!put_back(&staged, &path).await);
        assert_eq!(std::fs::read(&path).unwrap(), b"written meanwhile");
        assert_eq!(std::fs::read(&staged).unwrap(), b"staged");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    /// 删除到一半软件退出，留下了暂放的文件：下次读之前放回去；原处有文件的留着并报出来。
    /// 只认暂放文件夹里应用生成的名字：任务文件夹里像暂放名字的用户文件、暂放文件夹里别的
    /// 名字的都不动。
    #[tokio::test]
    async fn files_left_by_an_interrupted_removal_are_put_back() {
        let instance = tempfile::tempdir().unwrap();
        let dir = tasks_dir(instance.path());
        let removing = removing_dir(instance.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&removing).unwrap();
        std::fs::write(removing.join("a.yaml.0badf00d"), "version: 1\nid: a\n").unwrap();
        std::fs::write(removing.join("b.yaml.12345678"), "staged b").unwrap();
        std::fs::write(dir.join("b.yaml"), "kept b").unwrap();
        // 不是应用生成的：不动
        std::fs::write(dir.join(".demo.yaml.deleting-backup"), "user").unwrap();
        std::fs::write(removing.join("notes.txt.0badf00d"), "user").unwrap();
        std::fs::write(removing.join("c.yaml.backup"), "user").unwrap();
        std::fs::create_dir(removing.join("d.yaml.abcdef01")).unwrap();

        let left = recover_removals(instance.path()).await;
        assert_eq!(left, vec![removing.join("b.yaml.12345678")]);
        assert!(dir.join("a.yaml").exists());
        assert_eq!(std::fs::read(dir.join("b.yaml")).unwrap(), b"kept b");
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [".demo.yaml.deleting-backup", "a.yaml", "b.yaml"]);
        assert!(removing.join("notes.txt.0badf00d").exists());
        assert!(removing.join("c.yaml.backup").exists());
        assert!(removing.join("d.yaml.abcdef01").is_dir());
        assert_eq!(original_of_staged("x.yaml.0badf00d"), Some("x.yaml"));
        assert_eq!(original_of_staged(".yaml.0badf00d"), None);
        assert_eq!(original_of_staged("x.yaml.0BADF00D"), None);
    }

    #[test]
    fn file_names_come_from_task_names() {
        assert_eq!(base_name("每日备份"), "每日备份");
        assert_eq!(base_name("  a/b:c*  "), "a_b_c_");
        assert_eq!(base_name("..."), "task");
        assert_eq!(base_name("CON"), "task-CON");
        assert!(file_matches_name(Path::new("/x/每日备份.yaml"), "每日备份"));
        assert!(file_matches_name(Path::new("/x/每日备份-3.yaml"), "每日备份"));
        assert!(!file_matches_name(Path::new("/x/每日备份-1.yaml"), "每日备份"));
        assert!(!file_matches_name(Path::new("/x/晚间.yaml"), "每日备份"));
    }

    /// 写出来会超过大小上限的不写，原来的文件不动（不然重新读时成了文件有误，原来的任务也没了）。
    #[tokio::test]
    async fn too_large_tasks_are_not_written() {
        use sealantern_contract::automation::{
            AutomationAction, AutomationSettings, AutomationTrigger, WhenUnmet,
        };
        let instance = tempfile::tempdir().unwrap();
        let entry = |text: String| AutomationTaskEntry {
            id: "t1".into(),
            name: "任务".into(),
            icon: None,
            icon_color: None,
            enabled: true,
            trigger: AutomationTrigger::Schedule { cron_expression: "0 0 4 * * *".into() },
            actions: vec![AutomationAction::Command {
                id: "a1".into(),
                text,
                when_unmet: WhenUnmet::Skip,
            }],
            settings: AutomationSettings::default(),
        };
        let created = Local::now().fixed_offset();
        let (path, _) = save(instance.path(), None, &entry("say hi".into()), created)
            .await
            .unwrap();
        let before = std::fs::read(&path).unwrap();

        let big = entry("x".repeat(FILE_MAX_BYTES as usize + 1));
        let result = save(instance.path(), Some(&path), &big, created).await;
        assert!(matches!(result, Err(TaskStoreError::TooLarge(_))));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// 编码不对、太大的文件也认出是哪个任务；一个文件读不了不影响别的文件。
    #[tokio::test]
    async fn bad_files_keep_their_identity_and_do_not_block_others() {
        let instance = tempfile::tempdir().unwrap();
        let dir = tasks_dir(instance.path());
        std::fs::create_dir_all(&dir).unwrap();
        // GBK 存的中文名
        let mut gbk = b"version: 1\nid: gbk-task\nname: '".to_vec();
        gbk.extend_from_slice(&[0xc3, 0xbf, 0xc8, 0xd5]);
        gbk.extend_from_slice(b"'\n");
        std::fs::write(dir.join("a.yaml"), gbk).unwrap();
        let mut big = b"version: 1\nid: big-task\nname: big\n#".to_vec();
        big.resize(FILE_MAX_BYTES as usize + 10, b'x');
        std::fs::write(dir.join("b.yaml"), big).unwrap();
        std::fs::create_dir(dir.join("c.yaml")).ok();
        std::fs::write(dir.join("d.yaml"), "version: 1\nid: locked\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("d.yaml"), std::fs::Permissions::from_mode(0o000))
                .unwrap();
        }

        let files = scan(instance.path()).await.unwrap();
        let ids: Vec<_> = files.iter().map(|file| file.fallback_id.clone()).collect();
        assert_eq!(ids[..2], [Some("gbk-task".into()), Some("big-task".into())]);
        #[cfg(unix)]
        {
            assert_eq!(files.len(), 3);
            let locked = files[2].parsed.as_ref().unwrap_err();
            assert_eq!(locked.message.code, "file_unreadable");
        }
    }
}
