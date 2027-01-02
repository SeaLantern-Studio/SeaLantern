use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sysinfo::{Disks, Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// 全局共享的 `System` 实例。
///
/// `sysinfo` 的 CPU 使用率是「上次刷新到本次刷新」的增量值，必须在**同一个**
/// 实例上连续采样才能得到真实使用率。若每次调用都新建 `System`，两次采样间
/// 没有共享状态，拿到的始终是首次刷新的基线值（部分平台表现为 100%）。
/// 所有采集函数共用此实例以保持采样连续性。
fn shared_system() -> &'static Mutex<System> {
    static SYSTEM: OnceLock<Mutex<System>> = OnceLock::new();
    SYSTEM.get_or_init(|| Mutex::new(System::new()))
}

/// 获取共享 `System` 实例的锁；忽略 poison 状态（采集场景容忍此前 panic）。
fn lock_system() -> std::sync::MutexGuard<'static, System> {
    shared_system()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 当前机器的稳定系统信息快照。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SystemInfo {
    pub operating_system: &'static str,
    pub architecture: &'static str,
    pub family: &'static str,
    pub name: Option<String>,
    pub version: Option<String>,
    pub kernel_version: Option<String>,
    pub host_name: Option<String>,
    pub logical_cpu_count: usize,
    pub physical_cpu_count: Option<usize>,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub uptime_seconds: u64,
}

/// 采集当前机器的系统信息。
///
/// `sysinfo` 在无法取得某项操作系统元数据时返回 `None`，因此采集不会因单个
/// 信息缺失而失败。
pub fn collect_system_info() -> SystemInfo {
    let mut system = System::new();
    system.refresh_memory();
    system.refresh_cpu_all();

    SystemInfo {
        operating_system: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
        family: std::env::consts::FAMILY,
        name: System::name(),
        version: System::os_version(),
        kernel_version: System::kernel_version(),
        host_name: System::host_name(),
        logical_cpu_count: system.cpus().len(),
        physical_cpu_count: system.physical_core_count(),
        total_memory_bytes: system.total_memory(),
        available_memory_bytes: system.available_memory(),
        uptime_seconds: System::uptime(),
    }
}

/// 单次采样的 CPU / 内存 / 交换用量快照。
///
/// `cpu_usage` 为采样时刻的瞬时值：`sysinfo` 的 CPU 使用率是「上次刷新到本次
/// 刷新」之间的增量，因此需要调用方在两次采样后自行取差值（通常间隔数百毫秒）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ResourceSnapshot {
    /// CPU 使用率（0.0 - 100.0，瞬时采样值）。
    pub cpu_usage: f32,
    /// 物理内存总量（字节）。
    pub total_memory_bytes: u64,
    /// 已用物理内存（字节）。
    pub used_memory_bytes: u64,
    /// 可用物理内存（字节）。
    pub available_memory_bytes: u64,
    /// 交换分区总量（字节）。
    pub total_swap_bytes: u64,
    /// 已用交换分区（字节）。
    pub used_swap_bytes: u64,
}

/// 采集一次 CPU / 内存 / 交换用量快照。
///
/// 调用方如需平滑的 CPU 使用率，应间隔一段时间连续调用两次并取后一次的
/// `cpu_usage`（或自行做差值计算）。两次调用共享同一个底层 `System` 实例，
/// 因此第二次调用能拿到真实差值。
pub fn collect_resource_snapshot() -> ResourceSnapshot {
    let mut system = lock_system();
    system.refresh_memory();
    system.refresh_cpu_usage();

    ResourceSnapshot {
        cpu_usage: system.global_cpu_usage(),
        total_memory_bytes: system.total_memory(),
        used_memory_bytes: system.used_memory(),
        available_memory_bytes: system.available_memory(),
        total_swap_bytes: system.total_swap(),
        used_swap_bytes: system.used_swap(),
    }
}

/// 单个磁盘分区的用量信息。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DiskUsage {
    /// 磁盘名称（如 `C:`、`/dev/sda1`）。
    pub name: String,
    /// 挂载点路径。
    pub mount_point: std::path::PathBuf,
    /// 文件系统类型（如 `NTFS`、`ext4`）。
    pub file_system: String,
    /// 总容量（字节）。
    pub total_bytes: u64,
    /// 已用容量（字节）。
    pub used_bytes: u64,
    /// 可用容量（字节）。
    pub available_bytes: u64,
    /// 是否为可移动磁盘。
    pub is_removable: bool,
}

/// 采集全部磁盘分区的用量信息。
pub fn collect_disks() -> Vec<DiskUsage> {
    Disks::new_with_refreshed_list()
        .iter()
        .map(|disk| {
            let total = disk.total_space();
            let available = disk.available_space();
            DiskUsage {
                name: disk.name().to_string_lossy().into_owned(),
                mount_point: disk.mount_point().to_path_buf(),
                file_system: disk.file_system().to_string_lossy().into_owned(),
                total_bytes: total,
                used_bytes: total.saturating_sub(available),
                available_bytes: available,
                is_removable: disk.is_removable(),
            }
        })
        .collect()
}

/// 单个网络接口的累计收发字节数。
#[derive(Debug, Clone, serde::Serialize)]
pub struct NetworkUsage {
    /// 接口名（如 `eth0`、`Wi-Fi`）。
    pub interface: String,
    /// 累计接收字节数。
    pub received_bytes: u64,
    /// 累计发送字节数。
    pub transmitted_bytes: u64,
}

/// 采集全部网络接口的累计收发字节数。
///
/// 返回值为接口上电以来的累计值；如需速率，调用方应间隔采样后做差值。
pub fn collect_networks() -> Vec<NetworkUsage> {
    Networks::new_with_refreshed_list()
        .iter()
        .map(|(interface, data)| NetworkUsage {
            interface: interface.clone(),
            received_bytes: data.total_received(),
            transmitted_bytes: data.total_transmitted(),
        })
        .collect()
}

/// 单个进程（或进程树）的资源使用（瞬时采样值）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProcessUsage {
    /// 进程 ID。
    pub pid: u32,
    /// CPU 使用率（0.0 - 100.0，整机占比，瞬时采样值，需二次采样取差值）。
    pub cpu_usage: f32,
    /// 进程（树）占用的物理内存（字节）。
    pub memory_bytes: u64,
}

/// 会被启动流程当作「外壳」的进程名。
///
/// 自定义命令与 `bat`/`sh`/`ps1` 启动方式都会先起这些进程，Java 是它们的子进程。
const SHELL_WRAPPER_NAMES: &[&str] = &[
    "cmd",
    "cmd.exe",
    "sh",
    "bash",
    "dash",
    "zsh",
    "powershell",
    "powershell.exe",
    "pwsh",
    "pwsh.exe",
];

/// 判断根进程是不是启动外壳（大小写不敏感）。
fn is_shell_wrapper(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    SHELL_WRAPPER_NAMES.contains(&name.as_str())
}

/// 逻辑 CPU 数，用于把 sysinfo 的「按核百分比」换算成整机占比。
fn logical_cpu_count() -> f32 {
    static COUNT: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *COUNT.get_or_init(|| {
        std::thread::available_parallelism().map_or(1.0, |count| count.get() as f32)
    })
}

/// 把 sysinfo 的按核百分比（可能超过 100）换算成 0.0 - 100.0 的整机占比。
fn machine_cpu_percent(cpu_usage: f32, cpu_count: f32) -> f32 {
    (cpu_usage / cpu_count).clamp(0.0, 100.0)
}

/// 采集指定进程及其后代进程的瞬时资源使用（进程树求和）。
///
/// 服务器的自定义命令、`bat`/`sh`/`ps1` 启动方式都会先拉起一个外壳进程
/// （`cmd`、`sh`、`powershell`）再启动 Java，真正吃内存的是它的子进程；只统计
/// 根进程会得到外壳的几 MB 内存。这里对外壳进程汇总整棵树，内存取各进程 RSS
/// 之和；直接由 `java` 启动（jar 模式）时只采集该进程本身，避免全表扫描。
///
/// `cpu_usage` 是「上次刷新到本次刷新」的增量值，单独一次采样意义有限；
/// 调用方应间隔一段时间连续调用两次并取后一次结果（与
/// [`collect_resource_snapshot`] 的 CPU 语义一致）。返回值已换算为整机占比
/// （0.0 - 100.0），不再需要调用方按核数折算。
///
/// 进程不存在或无权访问时返回 `None`。
pub fn collect_process_usage(pid: u32) -> Option<ProcessUsage> {
    let root = Pid::from_u32(pid);
    let mut system = lock_system();
    system.refresh_memory();

    // 先用「不刷新 CPU/内存」的轻量刷新拿进程名：不能带 CPU 刷新，否则会重置
    // 采样基线，把调用方两次采样的间隔打乱。
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[root]),
        true,
        ProcessRefreshKind::new(),
    );
    let root_name = system.process(root)?.name().to_string_lossy().to_string();
    let cpu_count = logical_cpu_count();

    if !is_shell_wrapper(&root_name) {
        // 直启：只刷新该进程，避免为一次采样枚举整张进程表。
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[root]),
            true,
            ProcessRefreshKind::new().with_cpu().with_memory(),
        );
        let process = system.process(root)?;
        return Some(ProcessUsage {
            pid,
            cpu_usage: machine_cpu_percent(process.cpu_usage(), cpu_count),
            memory_bytes: process.memory(),
        });
    }

    // 外壳进程：需要完整进程表才能找到子进程（秒级轮询，单次毫秒级）。
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::new().with_cpu().with_memory(),
    );
    system.process(root)?;

    let mut children: std::collections::HashMap<Pid, Vec<Pid>> = std::collections::HashMap::new();
    for (child, process) in system.processes() {
        if let Some(parent) = process.parent() {
            children.entry(parent).or_default().push(*child);
        }
    }

    let mut memory_bytes = 0u64;
    let mut cpu_usage = 0f32;
    let mut visited = std::collections::HashSet::new();
    let mut pending = vec![root];
    while let Some(current) = pending.pop() {
        if !visited.insert(current) {
            continue;
        }
        if let Some(process) = system.process(current) {
            memory_bytes = memory_bytes.saturating_add(process.memory());
            cpu_usage += process.cpu_usage();
        }
        if let Some(descendants) = children.get(&current) {
            pending.extend(descendants.iter().copied());
        }
    }

    Some(ProcessUsage {
        pid,
        cpu_usage: machine_cpu_percent(cpu_usage, cpu_count),
        memory_bytes,
    })
}

/// 计算目录（含子目录）占用的总字节数。
///
/// 递归遍历目录，累加所有常规文件的长度；符号链接与特殊文件按 0 计。
/// 路径不存在或不可读时返回 0。目录较大时遍历可能较慢，调用方应自行缓存。
pub fn directory_size(path: &Path) -> u64 {
    fn walk(path: &Path) -> u64 {
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            return 0;
        };

        if metadata.is_file() {
            return metadata.len();
        }
        if !metadata.is_dir() {
            return 0;
        }

        let Ok(entries) = std::fs::read_dir(path) else {
            return 0;
        };

        entries
            .filter_map(Result::ok)
            .map(|entry| walk(&entry.path()))
            .sum()
    }

    if !path.exists() {
        return 0;
    }
    walk(path)
}

/// 返回指定路径所在挂载点的磁盘容量 `(总量, 可用量)`。
///
/// 路径不匹配任何已知挂载点时返回 `(0, 0)`。
pub fn path_disk_capacity(path: &Path) -> (u64, u64) {
    let canonical_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    // Windows canonicalize 可能产生 \\?\C:\... verbatim 前缀，与 sysinfo 的
    // 挂载点（C:\）无法 starts_with 匹配，这里统一归一化。
    let match_path = normalize_for_mount_match(&canonical_path);
    let disks = Disks::new_with_refreshed_list();

    let mut best_match: Option<(usize, u64, u64)> = None;

    for disk in disks.iter() {
        let mount_point = disk.mount_point();
        if match_path.starts_with(mount_point) {
            let mount_len = mount_point.as_os_str().to_string_lossy().len();
            let candidate = (mount_len, disk.total_space(), disk.available_space());
            match best_match {
                Some((best_len, _, _)) if best_len >= mount_len => {}
                _ => best_match = Some(candidate),
            }
        }
    }

    best_match
        .map(|(_, total, available)| (total, available))
        .unwrap_or((0, 0))
}

/// 归一化路径以匹配挂载点前缀：Windows 上去掉 `\\?\` verbatim 前缀。
fn normalize_for_mount_match(path: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let as_str = path.to_string_lossy();
        let stripped = as_str.strip_prefix(r"\\?\").unwrap_or(&as_str);
        PathBuf::from(stripped)
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.to_path_buf()
    }
}

/// 采集 CPU 品牌与逻辑核心数。
///
/// 只刷新 CPU 信息（`refresh_cpu_all`），不枚举磁盘、网络或进程，适合需要
/// 轻量获取 CPU 静态信息的场景（如服务器资源占用查询）。返回 `(品牌, 逻辑
/// 核心数)`，品牌无法获取时为 `"Unknown"`。
pub fn collect_cpu_info() -> (String, usize) {
    let mut system = System::new();
    system.refresh_cpu_all();
    let brand = system
        .cpus()
        .first()
        .map(|cpu| cpu.brand().to_string())
        .unwrap_or_else(|| "Unknown".into());
    let count = system.cpus().len();
    (brand, count)
}

/// 获取 CPU 型号名称（如 `Intel(R) Core(TM) i7-9700K`）。
///
/// 无法获取时返回 `"Unknown"`。
pub fn cpu_brand_name() -> String {
    collect_cpu_info().0
}

/// 获取当前运行的进程数。
pub fn process_count() -> usize {
    System::new_all().processes().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_compile_target_and_runtime_memory() {
        let info = collect_system_info();

        assert_eq!(info.operating_system, std::env::consts::OS);
        assert_eq!(info.architecture, std::env::consts::ARCH);
        assert!(!info.family.is_empty());
        assert!(info.logical_cpu_count > 0);
        assert!(info.total_memory_bytes >= info.available_memory_bytes);
    }

    #[test]
    fn cpu_info_reports_brand_and_logical_count() {
        let (brand, count) = collect_cpu_info();

        assert!(count > 0, "logical cpu count must be positive");
        assert!(!brand.is_empty(), "cpu brand must not be empty");
        // 与既有 cpu_brand_name 保持一致（内部应复用同一采集路径）。
        assert_eq!(cpu_brand_name(), brand);
    }

    #[test]
    fn resource_snapshot_reports_usable_memory_values() {
        let snapshot = collect_resource_snapshot();

        assert!(snapshot.cpu_usage >= 0.0 && snapshot.cpu_usage <= 100.0);
        assert!(snapshot.total_memory_bytes > 0);
        assert!(snapshot.used_memory_bytes <= snapshot.total_memory_bytes);
        assert!(snapshot.available_memory_bytes <= snapshot.total_memory_bytes);
        assert!(snapshot.used_swap_bytes <= snapshot.total_swap_bytes);
    }

    #[test]
    fn disks_and_networks_are_serde_serializable() {
        let disks = collect_disks();
        let networks = collect_networks();

        // 结构与 serde 序列化兼容性验证：能序列化即满足契约层要求。
        for disk in &disks {
            serde_json::to_string(disk).expect("disk must serialize");
        }
        for network in &networks {
            serde_json::to_string(network).expect("network must serialize");
        }
    }

    #[test]
    fn current_process_usage_is_collectable() {
        let pid = std::process::id();
        let usage = collect_process_usage(pid);

        assert!(usage.is_some());
        let usage = usage.expect("current process must exist");
        assert_eq!(usage.pid, pid);
        assert!(usage.cpu_usage >= 0.0 && usage.cpu_usage <= 100.0);
        assert!(usage.memory_bytes > 0);
    }

    #[test]
    fn shell_wrapper_names_are_recognized_case_insensitively() {
        for name in ["cmd", "CMD.EXE", "powershell", "PowerShell.exe", " sh ", "bash", "pwsh"] {
            assert!(is_shell_wrapper(name), "{name} should be a shell wrapper");
        }
        for name in ["java", "java.exe", "server.jar", ""] {
            assert!(!is_shell_wrapper(name), "{name} should not be a shell wrapper");
        }
    }

    #[test]
    fn machine_cpu_percent_never_exceeds_one_hundred() {
        assert_eq!(machine_cpu_percent(0.0, 4.0), 0.0);
        assert_eq!(machine_cpu_percent(100.0, 4.0), 25.0);
        assert_eq!(machine_cpu_percent(400.0, 4.0), 100.0);
        // 除数异常时退化为 clamp，不产生 NaN / Inf。
        assert_eq!(machine_cpu_percent(50.0, 0.0), 100.0);
    }

    #[test]
    fn directory_size_counts_files_recursively() {
        let dir = std::env::temp_dir().join(format!("sl-dirsize-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).expect("create temp dir");
        std::fs::write(dir.join("a.txt"), vec![0u8; 10]).expect("write a");
        std::fs::write(dir.join("sub/b.txt"), vec![0u8; 20]).expect("write b");

        assert_eq!(directory_size(&dir), 30);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_path_has_zero_size() {
        let missing = Path::new("/nonexistent/sl-path");
        assert_eq!(directory_size(missing), 0);
    }

    #[test]
    fn existing_path_resolves_disk_capacity() {
        // 路径不存在时 canonicalize 回退原始路径，可能解析到根挂载点（Linux）；
        // 因此容量断言只针对真实存在的目录，保证跨平台稳定。
        let existing = std::env::temp_dir();
        let (total, available) = path_disk_capacity(&existing);

        assert!(total > 0);
        assert!(available <= total);
    }
}
