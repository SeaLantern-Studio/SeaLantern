use crate::{JavaError, JavaInfo};
#[cfg(target_os = "windows")]
use std::collections::VecDeque;
use std::env;
#[cfg(target_os = "windows")]
use std::fs;
#[cfg(any(target_os = "windows", target_os = "linux"))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(target_os = "windows")]
const MAX_SEARCH_DEPTH: usize = 6;

#[cfg(target_os = "windows")]
const JAVA_KEYWORDS: &[&str] = &["java", "jdk", "jre", "jvm", "openjdk", "graalvm"];

#[cfg(target_os = "windows")]
const EXCLUDE_FOLDERS: &[&str] = &[
    "node_modules",
    ".git",
    "__pycache__",
    "vendor",
    "cache",
    "temp",
    "tmp",
    "logs",
    "log",
];

/// 全局搜索的遍历策略。
#[derive(Debug, Clone, Copy)]
pub struct GlobalSearchOptions {
    /// 最大目录深度；`None` 表示不限制深度。
    pub max_depth: Option<usize>,
    /// 单次搜索允许检查的最大目录数。
    pub max_directories: usize,
    /// 是否跟随目录符号链接。
    pub follow_links: bool,
}

impl GlobalSearchOptions {
    /// 面向交互式调用的快速扫描策略。
    pub const fn fast() -> Self {
        Self {
            max_depth: Some(8),
            max_directories: 32_768,
            follow_links: false,
        }
    }

    /// 面向后台任务的完整扫描策略。
    pub const fn complete() -> Self {
        Self {
            max_depth: None,
            max_directories: usize::MAX,
            follow_links: false,
        }
    }
}

impl Default for GlobalSearchOptions {
    fn default() -> Self {
        Self::fast()
    }
}

/// 全局搜索目录的增量索引条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalSearchDirectory {
    pub path: PathBuf,
    pub modified_ns: u64,
    pub len: u64,
}

/// 全局搜索使用的目录和候选路径索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalSearchIndex {
    pub roots: Vec<PathBuf>,
    pub directories: Vec<GlobalSearchDirectory>,
    pub candidates: Vec<PathBuf>,
    pub max_depth: Option<usize>,
    pub max_directories: usize,
    pub truncated: bool,
}

impl Default for GlobalSearchIndex {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            directories: Vec::new(),
            candidates: Vec::new(),
            max_depth: None,
            max_directories: usize::MAX,
            truncated: false,
        }
    }
}

/// 自动发现结果，以及可继续处理的候选和来源错误。
#[derive(Debug, Default)]
pub struct SearchReport {
    pub installations: Vec<JavaInfo>,
    pub errors: Vec<SearchError>,
    pub index: Option<GlobalSearchIndex>,
    source_failed: bool,
}

/// 与发现来源或候选路径关联的错误。
#[derive(Debug)]
pub struct SearchError {
    pub path: Option<PathBuf>,
    pub error: JavaError,
}

impl SearchError {
    pub(crate) fn source(error: JavaError) -> Self {
        Self { path: None, error }
    }

    pub(crate) fn candidate(path: PathBuf, error: JavaError) -> Self {
        Self { path: Some(path), error }
    }
}

impl SearchReport {
    /// 返回发现来源本身是否无法查询。
    pub fn source_failed(&self) -> bool {
        self.source_failed
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn source_error(error: JavaError) -> Self {
        Self {
            installations: Vec::new(),
            errors: vec![SearchError::source(error)],
            index: None,
            source_failed: true,
        }
    }

    pub(crate) fn add_source_error(&mut self, error: JavaError, source_failed: bool) {
        self.errors.push(SearchError::source(error));
        self.source_failed |= source_failed;
    }

    pub(crate) fn add_candidate_error(&mut self, path: PathBuf, error: JavaError) {
        self.errors.push(SearchError::candidate(path, error));
    }

    pub(crate) fn merge_without_source_failure(&mut self, mut other: SearchReport) {
        self.installations.append(&mut other.installations);
        self.errors.append(&mut other.errors);
    }

    pub(crate) fn merge_with_source_failure(&mut self, other: SearchReport) {
        self.source_failed |= other.source_failed;
        self.merge_without_source_failure(other);
    }

    fn into_result(self) -> Result<Vec<JavaInfo>, JavaError> {
        if self.installations.is_empty()
            && let Some(error) = self.errors.into_iter().next()
        {
            return Err(error.error);
        }

        Ok(self.installations)
    }
}

fn collect_candidate(report: &mut SearchReport, path: PathBuf) {
    match JavaInfo::from_discovered_path(path.to_string_lossy().into_owned()) {
        Ok(info) => report.installations.push(info),
        Err(error) => report.errors.push(SearchError::candidate(path, error)),
    }
}

pub fn quick_search() -> Result<Vec<JavaInfo>, JavaError> {
    quick_search_with_diagnostics().into_result()
}

/// 搜索 PATH，但不执行候选二进制，并保留候选错误。
pub fn quick_search_with_diagnostics() -> SearchReport {
    let mut report = SearchReport::default();

    if let Some(paths) = env::var_os("PATH") {
        for path in env::split_paths(&paths) {
            let java_exe = if cfg!(windows) { "java.exe" } else { "java" };
            let java_path = path.join(java_exe);

            if java_path.is_file() {
                collect_candidate(&mut report, java_path);
            }
        }
    }

    report
}

pub fn deep_search() -> Result<Vec<JavaInfo>, JavaError> {
    deep_search_with_diagnostics().into_result()
}

/// 执行平台相关的深度搜索，但不执行候选二进制。
pub fn deep_search_with_diagnostics() -> SearchReport {
    #[cfg(target_os = "windows")]
    {
        deep_search_everything()
    }

    #[cfg(target_os = "linux")]
    {
        full_search_with_diagnostics()
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        SearchReport::default()
    }
}

pub fn full_search() -> Result<Vec<JavaInfo>, JavaError> {
    full_search_with_diagnostics().into_result()
}

/// 执行完整的平台搜索，并保留候选错误。
pub fn full_search_with_diagnostics() -> SearchReport {
    let mut paths: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        paths.extend(scan_registry());
        paths.extend(scan_default_paths());
        paths.extend(scan_microsoft_store());
        paths.extend(scan_where_command());
    }

    #[cfg(target_os = "linux")]
    {
        paths.extend(scan_linux());
    }

    paths.sort();
    paths.dedup();

    let mut report = SearchReport::default();
    for path in paths {
        collect_candidate(&mut report, path);
    }
    report
}

#[cfg(target_os = "windows")]
fn deep_search_everything() -> SearchReport {
    use everything_sdk::*;

    let mut everything = match global().try_lock() {
        Ok(everything) => everything,
        Err(_) => {
            return SearchReport::source_error(JavaError::RuntimeError(
                "Failed to lock Everything global state".to_string(),
            ));
        }
    };

    match everything.is_db_loaded() {
        Ok(false) => {
            return SearchReport::source_error(JavaError::ExecuteError(
                "Everything database is not fully loaded".to_string(),
            ));
        }
        Err(EverythingError::Ipc) => {
            return SearchReport::source_error(JavaError::ExecuteError(
                "Everything is not running in the background. Please start Everything.exe"
                    .to_string(),
            ));
        }
        _ => {}
    }

    let mut searcher = everything.searcher();
    searcher.set_search("\"java.exe\" !C:\\Windows\\");
    searcher.set_request_flags(
        RequestFlags::EVERYTHING_REQUEST_FILE_NAME
            | RequestFlags::EVERYTHING_REQUEST_PATH
            | RequestFlags::EVERYTHING_REQUEST_SIZE,
    );
    searcher.set_sort(SortType::EVERYTHING_SORT_NAME_ASCENDING);

    if searcher.get_match_case() {
        return SearchReport::source_error(JavaError::RuntimeError(
            "Everything searcher unexpectedly uses case-sensitive matching".to_string(),
        ));
    }

    let query_results = searcher.query();
    let mut report = SearchReport::default();

    for item in query_results.iter() {
        match item.filepath() {
            Ok(path) => collect_candidate(&mut report, path),
            Err(error) => report
                .errors
                .push(SearchError::source(JavaError::RuntimeError(format!(
                    "Failed to read Everything result path: {error}"
                )))),
        }
    }

    report
}

#[cfg(target_os = "windows")]
fn scan_registry() -> Vec<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::*;

    let mut results = Vec::new();

    let javasoft_paths = [
        r"SOFTWARE\JavaSoft\Java Development Kit",
        r"SOFTWARE\JavaSoft\Java Runtime Environment",
        r"SOFTWARE\WOW6432Node\JavaSoft\Java Development Kit",
        r"SOFTWARE\WOW6432Node\JavaSoft\Java Runtime Environment",
    ];

    for reg_path in &javasoft_paths {
        if let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(reg_path) {
            for subkey_name in key.enum_keys().filter_map(|k| k.ok()) {
                if let Ok(subkey) = key.open_subkey(subkey_name)
                    && let Ok(java_home) = subkey.get_value::<String, _>("JavaHome")
                {
                    let java_exe = Path::new(&java_home).join("bin").join("java.exe");
                    if java_exe.exists() {
                        results.push(java_exe);
                    }
                }
            }
        }
    }

    let brand_paths = [
        (r"SOFTWARE\Azul Systems\Zulu", "InstallationPath"),
        (r"SOFTWARE\BellSoft\Liberica", "InstallationPath"),
    ];

    for (reg_path, value_name) in &brand_paths {
        if let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(reg_path) {
            for subkey_name in key.enum_keys().filter_map(|k| k.ok()) {
                if let Ok(subkey) = key.open_subkey(subkey_name)
                    && let Ok(install_path) = subkey.get_value::<String, _>(value_name)
                {
                    let java_exe = Path::new(&install_path).join("bin").join("java.exe");
                    if java_exe.exists() {
                        results.push(java_exe);
                    }
                }
            }
        }
    }

    results
}

#[cfg(target_os = "windows")]
fn scan_default_paths() -> Vec<PathBuf> {
    let mut results = Vec::new();
    let roots = default_path_roots();

    for root in roots {
        if !root.exists() {
            continue;
        }

        let mut queue = VecDeque::new();
        queue.push_back((root, 0));

        while let Some((current, depth)) = queue.pop_front() {
            if depth > MAX_SEARCH_DEPTH {
                continue;
            }

            if let Ok(entries) = fs::read_dir(&current) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }

                    let java_exe = path.join("java.exe");
                    if java_exe.exists() {
                        results.push(java_exe);
                        continue;
                    }

                    if should_explore_deeper(&path) {
                        queue.push_back((path, depth + 1));
                    }
                }
            }
        }
    }

    results
}

#[cfg(target_os = "windows")]
fn default_path_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Some(appdata) = env::var_os("APPDATA") {
        roots.push(Path::new(&appdata).join(".minecraft").join("runtime"));
    }

    if let Some(localappdata) = env::var_os("LOCALAPPDATA") {
        roots.push(Path::new(&localappdata).to_path_buf());
    }

    if let Some(profile) = env::var_os("USERPROFILE") {
        roots.push(Path::new(&profile).to_path_buf());
    }

    for drive in fixed_drives() {
        let prog_files = Path::new(&drive).join("Program Files");
        if prog_files.exists() {
            roots.push(prog_files);
        }

        let prog_files_x86 = Path::new(&drive).join("Program Files (x86)");
        if prog_files_x86.exists() {
            roots.push(prog_files_x86);
        }

        if let Ok(entries) = fs::read_dir(&drive) {
            for entry in entries.flatten() {
                let dir_name = entry.file_name().to_string_lossy().to_lowercase();
                if JAVA_KEYWORDS.iter().any(|kw| dir_name.contains(kw)) {
                    roots.push(entry.path());
                }
            }
        }
    }

    roots
}

#[cfg(target_os = "windows")]
fn fixed_drives() -> Vec<String> {
    let mut drives = Vec::new();
    for letter in 'A'..='Z' {
        let drive = format!("{letter}:\\");
        let p = Path::new(&drive);
        if p.exists() && fs::read_dir(p).is_ok() {
            drives.push(drive);
        }
    }
    drives
}

#[cfg(target_os = "windows")]
fn should_explore_deeper(path: &Path) -> bool {
    let name = match path.file_name() {
        Some(n) => n.to_string_lossy(),
        None => return false,
    };

    let lower = name.to_lowercase();

    for ex in EXCLUDE_FOLDERS {
        if lower.contains(ex) {
            return false;
        }
    }

    for kw in JAVA_KEYWORDS {
        if lower.contains(kw) {
            return true;
        }
    }

    is_version_like(&name)
}

#[cfg(target_os = "windows")]
fn is_version_like(name: &str) -> bool {
    if name.is_empty() || name.len() > 20 {
        return false;
    }

    let has_digit = name.chars().any(|c| c.is_ascii_digit());
    if !has_digit {
        return false;
    }

    name.chars()
        .all(|c| c.is_ascii_digit() || c == '.' || c == '_' || c == '-')
}

#[cfg(target_os = "windows")]
fn scan_microsoft_store() -> Vec<PathBuf> {
    let localappdata = match env::var_os("LOCALAPPDATA") {
        Some(v) => v,
        None => return Vec::new(),
    };

    let base = Path::new(&localappdata)
        .join(r"Packages\Microsoft.4297127D64EC6_8wekyb3d8bbwe\LocalCache\Local\runtime");

    if !base.exists() {
        return Vec::new();
    }

    let mut results = Vec::new();

    if let Ok(runtimes) = fs::read_dir(&base) {
        for runtime in runtimes.flatten() {
            let runtime_path = runtime.path();
            let name = runtime_path.file_name().map(|n| n.to_string_lossy());
            if !name
                .as_deref()
                .is_some_and(|n| n.starts_with("java-runtime"))
            {
                continue;
            }

            if let Ok(archs) = fs::read_dir(&runtime_path) {
                for arch in archs.flatten() {
                    let arch_path = arch.path();
                    if !arch_path.is_dir() {
                        continue;
                    }

                    if let Ok(versions) = fs::read_dir(&arch_path) {
                        for version in versions.flatten() {
                            let java_exe = version.path().join("bin").join("java.exe");
                            if java_exe.exists() {
                                results.push(java_exe);
                            }
                        }
                    }
                }
            }
        }
    }

    results
}

#[cfg(target_os = "windows")]
fn scan_where_command() -> Vec<PathBuf> {
    let mut results = Vec::new();

    if let Ok(output) = std::process::Command::new("where").arg("java").output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let p = Path::new(trimmed);
                if p.exists() {
                    results.push(p.to_path_buf());
                }
            }
        }
    }

    results
}

#[cfg(target_os = "linux")]
fn scan_linux() -> Vec<PathBuf> {
    let mut search_dirs: Vec<PathBuf> =
        vec!["/usr/lib/jvm".into(), "/usr/java".into(), "/opt".into(), "/usr/local".into()];

    if let Ok(home) = env::var("HOME") {
        let mc_runtime = Path::new(&home).join(".minecraft").join("runtime");
        if mc_runtime.exists() {
            search_dirs.push(mc_runtime);
        }
    }

    scan_linux_dirs(&search_dirs)
}

/// 在给定根目录下查找符合 Java 安装布局的 `java` 可执行文件。
#[cfg(target_os = "linux")]
fn scan_linux_dirs(search_dirs: &[PathBuf]) -> Vec<PathBuf> {
    use walkdir::WalkDir;

    let mut results = Vec::new();

    for dir in search_dirs {
        if !dir.exists() {
            continue;
        }

        for entry in WalkDir::new(dir)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let entry_path = entry.path();

            if entry_path.file_name() != Some(std::ffi::OsStr::new("java")) {
                continue;
            }
            if is_linux_java_home_executable(entry_path) {
                results.push(entry_path.to_path_buf());
            }
        }
    }

    results
}

/// 按目录结构而非目录名判断 `path` 是否为 Java 安装中的启动器。
///
/// 要求 `<JAVA_HOME>/bin/java` 是可执行文件，且 `<JAVA_HOME>/release` 存在。
/// JDK 9+ 与 jlink 生成的运行时（含 Minecraft runtime）都带 `release`，
/// 自动发现阶段的 `JavaInfo::from_discovered_path` 也依赖它读取元数据，
/// 因此 JDK 目录可以任意命名（例如 `/opt/zulu21`）。`/usr/local/bin/java`
/// 这类不在 Java 安装内的包装脚本或符号链接会被跳过，它们由 PATH
/// 快速搜索覆盖。
#[cfg(target_os = "linux")]
fn is_linux_java_home_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    let Some(bin) = path.parent() else {
        return false;
    };
    if bin.file_name() != Some(std::ffi::OsStr::new("bin")) {
        return false;
    }
    let Some(java_home) = bin.parent() else {
        return false;
    };
    if !java_home.join("release").is_file() {
        return false;
    }

    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use super::{SearchReport, collect_candidate, scan_linux_dirs};

    const RELEASE: &str = "IMPLEMENTOR=\"Test JDK\"\nJAVA_VERSION=\"21.0.1\"\nOS_ARCH=\"amd64\"\n";

    fn write_java(java_home: &Path, mode: u32) -> PathBuf {
        let bin = java_home.join("bin");
        fs::create_dir_all(&bin).expect("bin directory should be created");
        let java = bin.join("java");
        fs::write(&java, []).expect("java placeholder should be written");
        fs::set_permissions(&java, fs::Permissions::from_mode(mode))
            .expect("java permissions should be set");
        java
    }

    fn write_jdk(java_home: &Path) -> PathBuf {
        let java = write_java(java_home, 0o755);
        fs::write(java_home.join("release"), RELEASE).expect("release should be written");
        java
    }

    #[test]
    fn finds_jdks_regardless_of_directory_name() {
        let root = tempfile::tempdir().expect("temporary root should be created");
        let distro_style = write_jdk(&root.path().join("zulu21.54.201-ca-jdk21.0.13.1-linux_x64"));
        let custom_name = write_jdk(&root.path().join("server-runtime"));
        let nested = write_jdk(&root.path().join("vendor").join("runtimes").join("current"));

        let mut found = scan_linux_dirs(&[root.path().to_path_buf()]);
        found.sort();
        let mut expected = vec![distro_style, custom_name, nested];
        expected.sort();

        assert_eq!(found, expected);
    }

    #[test]
    fn found_jdk_passes_discovery_validation() {
        let root = tempfile::tempdir().expect("temporary root should be created");
        write_jdk(&root.path().join("myjava"));

        let mut report = SearchReport::default();
        for path in scan_linux_dirs(&[root.path().to_path_buf()]) {
            collect_candidate(&mut report, path);
        }

        assert_eq!(report.installations.len(), 1, "errors: {:?}", report.errors);
        assert_eq!(report.installations[0].version, "21.0.1");
    }

    #[test]
    fn skips_executables_outside_a_java_home_layout() {
        let root = tempfile::tempdir().expect("temporary root should be created");
        // 没有 release 的 bin/java，例如 /usr/local/bin/java 包装脚本。
        write_java(&root.path().join("local"), 0o755);
        // 不在 bin 目录下的 java。
        let loose = root.path().join("tools");
        fs::create_dir_all(&loose).expect("tools directory should be created");
        fs::write(loose.join("java"), []).expect("loose java should be written");
        fs::write(loose.join("release"), RELEASE).expect("release should be written");
        // 布局正确但不可执行。
        let not_executable = root.path().join("broken-jdk");
        write_java(&not_executable, 0o644);
        fs::write(not_executable.join("release"), RELEASE).expect("release should be written");

        assert!(scan_linux_dirs(&[root.path().to_path_buf()]).is_empty());
    }
}
