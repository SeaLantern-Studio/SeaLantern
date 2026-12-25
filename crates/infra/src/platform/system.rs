use std::collections::HashMap;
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

/// 单个进程的资源使用（瞬时采样值）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProcessUsage {
    /// 进程 ID。
    pub pid: u32,
    /// 占整台电脑的 CPU 使用率（0.0 - 100.0，瞬时采样值，需二次采样取差值）。
    pub cpu_usage: f32,
    /// 进程占用的物理内存（字节）。
    pub memory_bytes: u64,
}

/// 一起采集整机用量快照和这些进程的瞬时占用；不存在或无权访问的进程不在结果里。
///
/// CPU 使用率都是「上次刷新到本次刷新」的增量值，调用方应间隔一段时间连续调用两次，
/// 取后一次的结果。
pub fn collect_usage(pids: &[u32]) -> (ResourceSnapshot, HashMap<u32, ProcessUsage>) {
    let snapshot = collect_resource_snapshot();
    if pids.is_empty() {
        return (snapshot, HashMap::new());
    }

    let targets: Vec<Pid> = pids.iter().copied().map(Pid::from_u32).collect();
    let mut system = lock_system();
    system.refresh_processes_specifics(
        // sysinfo 0.32 在 Linux 上只刷新指定进程时不计算 CPU（一直是 0），要刷新全部才算
        if cfg!(target_os = "linux") {
            ProcessesToUpdate::All
        } else {
            ProcessesToUpdate::Some(&targets)
        },
        true,
        ProcessRefreshKind::new().with_cpu().with_memory(),
    );
    let cpu_count = system.cpus().len().max(1) as f32;
    let processes = targets
        .into_iter()
        .filter_map(|pid| {
            let process = system.process(pid)?;
            let usage = ProcessUsage {
                pid: pid.as_u32(),
                // sysinfo 给的是占单个核心的百分比，多核时会超过 100
                cpu_usage: process.cpu_usage() / cpu_count,
                memory_bytes: process.memory(),
            };
            Some((usage.pid, usage))
        })
        .collect();
    (snapshot, processes)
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
        let (snapshot, processes) = collect_usage(&[pid]);

        assert!(snapshot.total_memory_bytes > 0);
        let usage = processes.get(&pid).expect("current process must exist");
        assert_eq!(usage.pid, pid);
        assert!(usage.cpu_usage >= 0.0 && usage.cpu_usage <= 100.0);
        assert!(usage.memory_bytes > 0);
    }

    /// 正在忙的进程不能报 0，按整台电脑算也不会超过 100。
    #[test]
    fn busy_process_reports_its_share_of_the_machine() {
        let pid = std::process::id();
        let _ = collect_usage(&[pid]);
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_millis(400) {
            std::hint::black_box(0);
        }
        let (_, processes) = collect_usage(&[pid]);
        let usage = processes.get(&pid).expect("current process must exist");
        assert!(usage.cpu_usage > 0.0, "{}", usage.cpu_usage);
        assert!(usage.cpu_usage <= 100.0, "{}", usage.cpu_usage);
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
