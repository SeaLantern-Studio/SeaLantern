//! 资源占用的统一采样。
//!
//! 整台电脑和各台服务器的占用都由 [`ResourceMonitor`] 采样，界面不各自去采：
//!
//! - 要持续看的先 [`subscribe`](ResourceMonitor::subscribe)，再用
//!   [`watch`](ResourceMonitor::watch) 说明在看哪台服务器。有人在看时每隔
//!   [`SAMPLE_INTERVAL`] 采一次并广播，没人看就停。
//! - 不能推送的宿主（网页端）用 [`current`](ResourceMonitor::current) 取，刚采过的直接用。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sealantern_contract::SystemServiceError;
use sealantern_contract::server::ServerState;
use sealantern_contract::system::{
    CpuInfo, DirectoryUsage, DiskInfo, DiskSummary, MachineUsage, MemoryInfo, ResourceSample,
    ServerResourceUsage,
};
use sealantern_core::instance::InstanceId;
use sealantern_infra::platform::{
    ProcessUsage, ResourceSnapshot, collect_cpu_info, collect_disks, collect_usage, directory_size,
    path_disk_capacity,
};
use tokio::sync::{Notify, broadcast};

use crate::error::SystemError;
use crate::port::{InstanceService, ServerService};
use crate::service::system::percent;
use crate::service::{CoreInstanceService, CoreServerService};

/// 有人在看时多久采一次。
const SAMPLE_INTERVAL: Duration = Duration::from_secs(3);
/// CPU 使用率是两次采样之间的增量，每次采样都间隔这么久采两遍，取后一遍。
/// `sysinfo` 要求超过 200 毫秒，否则不更新。
const CPU_SAMPLE_GAP: Duration = Duration::from_millis(250);
/// 服务器目录多久重新统计一次大小：要遍历所有文件，存档大时很慢，变化却不快。
const DIRECTORY_INTERVAL: Duration = Duration::from_secs(15);

/// 正在看的人，以及采样任务是否在运行。
#[derive(Default)]
struct Watchers {
    next_id: u64,
    /// 每个人在看哪台服务器，`None` 是只看整台电脑。
    entries: HashMap<u64, Option<InstanceId>>,
    running: bool,
}

/// 资源采样器，见模块说明。
pub struct ResourceMonitor {
    instances: Arc<CoreInstanceService>,
    server: Arc<CoreServerService>,
    samples: broadcast::Sender<Arc<ResourceSample>>,
    watchers: Mutex<Watchers>,
    /// 有新的人来看，马上采一次，不等下一轮。
    joined: Notify,
    /// 所有采样共用一个 `System`，同时采会打断彼此的间隔，所以一次只采一个。
    sampling: tokio::sync::Mutex<()>,
    latest: Mutex<Option<(Instant, Arc<ResourceSample>)>>,
    directories: Mutex<HashMap<PathBuf, (Instant, DirectoryUsage)>>,
}

/// 正在看资源占用。丢弃后不再为它采样。
pub struct ResourceWatch {
    monitor: Arc<ResourceMonitor>,
    id: u64,
}

impl Drop for ResourceWatch {
    fn drop(&mut self) {
        lock(&self.monitor.watchers).entries.remove(&self.id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ResourceMonitor {
    /// 创建采样器；有人看之前什么都不做。
    pub fn new(instances: Arc<CoreInstanceService>, server: Arc<CoreServerService>) -> Self {
        Self {
            instances,
            server,
            samples: broadcast::channel(4).0,
            watchers: Mutex::default(),
            joined: Notify::new(),
            sampling: tokio::sync::Mutex::new(()),
            latest: Mutex::default(),
            directories: Mutex::default(),
        }
    }

    /// 接收广播的采样结果。只接收不会让它开始采样，要采样见 [`Self::watch`]。
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<ResourceSample>> {
        self.samples.subscribe()
    }

    /// 开始看整台电脑，以及 `server` 这台服务器的占用，直到返回值被丢弃。
    ///
    /// 要在 tokio 运行时里调用。
    pub fn watch(self: &Arc<Self>, server: Option<InstanceId>) -> ResourceWatch {
        let mut watchers = lock(&self.watchers);
        let id = watchers.next_id;
        watchers.next_id += 1;
        watchers.entries.insert(id, server);
        if watchers.running {
            self.joined.notify_one();
        } else {
            watchers.running = true;
            tokio::spawn(Arc::clone(self).run());
        }
        ResourceWatch { monitor: Arc::clone(self), id }
    }

    /// 最近一次的结果；太旧或不包含 `server` 时现采一次。
    pub async fn current(
        &self,
        server: Option<InstanceId>,
    ) -> Result<Arc<ResourceSample>, SystemServiceError> {
        let fresh = lock(&self.latest)
            .as_ref()
            .filter(|(at, sample)| {
                at.elapsed() < SAMPLE_INTERVAL
                    && server.as_ref().is_none_or(|id| {
                        sample
                            .servers
                            .iter()
                            .any(|usage| usage.server_id == id.as_str())
                    })
            })
            .map(|(_, sample)| Arc::clone(sample));
        match fresh {
            Some(sample) => Ok(sample),
            None => Ok(self.sample(server.into_iter().collect()).await?),
        }
    }

    /// 采样任务：有人看就一直采，没人看了就结束。
    async fn run(self: Arc<Self>) {
        loop {
            let servers = {
                let mut watchers = lock(&self.watchers);
                if watchers.entries.is_empty() {
                    watchers.running = false;
                    return;
                }
                watchers.entries.values().flatten().cloned().collect()
            };
            match self.sample(servers).await {
                Ok(sample) => {
                    let _ = self.samples.send(sample);
                }
                Err(error) => tracing::warn!(
                    target: "sealantern.application.resource_monitor",
                    error = %error,
                    "failed to sample resource usage"
                ),
            }
            tokio::select! {
                _ = tokio::time::sleep(SAMPLE_INTERVAL) => {}
                _ = self.joined.notified() => {}
            }
        }
    }

    /// CPU、内存和 `pids` 这些进程的原始占用。所有采样都从这里走。
    pub(crate) async fn collect(
        &self,
        pids: Vec<u32>,
    ) -> Result<(ResourceSnapshot, HashMap<u32, ProcessUsage>), SystemError> {
        let _sampling = self.sampling.lock().await;
        let first = pids.clone();
        tokio::task::spawn_blocking(move || collect_usage(&first)).await?;
        tokio::time::sleep(CPU_SAMPLE_GAP).await;
        Ok(tokio::task::spawn_blocking(move || collect_usage(&pids)).await?)
    }

    async fn sample(
        &self,
        servers: HashSet<InstanceId>,
    ) -> Result<Arc<ResourceSample>, SystemError> {
        // 已经删掉的服务器跳过，不影响其他的
        let mut targets = Vec::new();
        for id in servers {
            if let Ok(Some(instance)) = self.instances.find(&id).await
                && let Ok(status) = self.server.status(&id).await
            {
                targets.push((instance, status));
            }
        }

        let pids = targets
            .iter()
            .filter_map(|(_, status)| status.pid)
            .collect();
        let (snapshot, processes) = self.collect(pids).await?;
        let (cpu, disk) =
            tokio::task::spawn_blocking(|| (collect_cpu_info(), disk_summary())).await?;
        let cpu = |usage: f32| CpuInfo {
            name: cpu.0.clone(),
            count: cpu.1,
            usage: usage.clamp(0.0, 100.0),
        };
        let memory_total = snapshot.total_memory_bytes;

        let mut usages = Vec::new();
        for (instance, status) in targets {
            // 没在运行的服务器 CPU、内存是 0
            let process = status.pid.and_then(|pid| processes.get(&pid));
            let memory_used = process.map_or(0, |process| process.memory_bytes);
            usages.push(ServerResourceUsage {
                server_id: instance.id.as_str().to_owned(),
                server_name: instance.name,
                status: state_name(status.state).to_owned(),
                pid: status.pid,
                cpu: cpu(process.map_or(0.0, |process| process.cpu_usage)),
                memory: MemoryInfo {
                    total: memory_total,
                    used: memory_used,
                    available: memory_total.saturating_sub(memory_used),
                    usage: percent(memory_used, memory_total),
                },
                disk: self.directory_usage(instance.directory).await?,
            });
        }

        let sample = Arc::new(ResourceSample {
            machine: MachineUsage {
                cpu: cpu(snapshot.cpu_usage),
                memory: MemoryInfo {
                    total: memory_total,
                    used: snapshot.used_memory_bytes,
                    available: snapshot.available_memory_bytes,
                    usage: percent(snapshot.used_memory_bytes, memory_total),
                },
                disk,
            },
            servers: usages,
        });
        *lock(&self.latest) = Some((Instant::now(), Arc::clone(&sample)));
        Ok(sample)
    }

    /// 服务器目录的大小和所在磁盘的容量，[`DIRECTORY_INTERVAL`] 内不重复统计。
    async fn directory_usage(&self, directory: PathBuf) -> Result<DirectoryUsage, SystemError> {
        if let Some((at, usage)) = lock(&self.directories).get(&directory)
            && at.elapsed() < DIRECTORY_INTERVAL
        {
            return Ok(usage.clone());
        }
        let path = directory.clone();
        let usage = tokio::task::spawn_blocking(move || {
            let used = directory_size(&path);
            let (total, available) = path_disk_capacity(&path);
            DirectoryUsage {
                path,
                used,
                total,
                available,
                usage: percent(used, total),
            }
        })
        .await?;
        lock(&self.directories).insert(directory, (Instant::now(), usage.clone()));
        Ok(usage)
    }
}

/// 全部磁盘分区，以及它们加起来的容量。
pub(super) fn disk_summary() -> DiskSummary {
    let disks: Vec<DiskInfo> = collect_disks()
        .into_iter()
        .map(|disk| DiskInfo {
            name: disk.name,
            mount_point: disk.mount_point,
            file_system: disk.file_system,
            total: disk.total_bytes,
            used: disk.used_bytes,
            available: disk.available_bytes,
            is_removable: disk.is_removable,
        })
        .collect();
    let total = disks.iter().map(|disk| disk.total).sum();
    let used = disks.iter().map(|disk| disk.used).sum();
    DiskSummary {
        total,
        used,
        available: disks.iter().map(|disk| disk.available).sum(),
        usage: percent(used, total),
        disks,
    }
}

/// 运行状态的小写名字，和前端的 `status` 一致。
fn state_name(state: ServerState) -> &'static str {
    match state {
        ServerState::Starting => "starting",
        ServerState::Running => "running",
        ServerState::Stopping => "stopping",
        ServerState::Stopped => "stopped",
    }
}

#[cfg(test)]
mod tests {
    use sealantern_core::instance::{InstanceSpec, LocalLaunch, StartupMode};

    use super::*;
    use crate::service::CoreSettingsService;

    /// 采样器，以及目录里有 4 KiB 文件的一台没在运行的服务器。
    async fn setup() -> (tempfile::TempDir, Arc<ResourceMonitor>, InstanceId) {
        let root = tempfile::tempdir().expect("temp dir");
        let manager =
            sealantern_feature::config::SettingsManager::load(root.path().join("settings.json"))
                .await
                .expect("settings");
        let settings = Arc::new(CoreSettingsService::with_manager(manager));
        let instances = Arc::new(CoreInstanceService::new(settings.clone()));
        let directory = root.path().join("server");
        std::fs::create_dir_all(&directory).expect("server directory");
        std::fs::write(directory.join("world.dat"), vec![0_u8; 4096]).expect("payload");
        let id = InstanceId::new("demo").expect("valid id");
        instances
            .create(InstanceSpec {
                id: id.clone(),
                name: "demo".into(),
                aliases: Vec::new(),
                core_type: "paper".into(),
                core_version: "1.20.4".into(),
                game_version: "1.20.4".into(),
                required_java: None,
                directory: directory.clone(),
                port: 25565,
                max_memory_mib: 2048,
                min_memory_mib: 512,
                created_at_unix_secs: 0,
                last_started_at_unix_secs: None,
                server_metadata: None,
                launch: LocalLaunch {
                    startup_mode: StartupMode::Jar,
                    startup_target: Some(directory.join("server.jar")),
                    custom_command: None,
                    custom_executable: None,
                    custom_arguments: Vec::new(),
                    java_executable: None,
                    jvm_arguments: Vec::new(),
                },
            })
            .await
            .expect("create instance");
        let server = Arc::new(CoreServerService::new(instances.clone(), settings));
        (root, Arc::new(ResourceMonitor::new(instances, server)), id)
    }

    #[tokio::test]
    async fn watching_a_server_publishes_the_machine_and_that_server() {
        let (_root, monitor, id) = setup().await;
        let mut samples = monitor.subscribe();
        let watch = monitor.watch(Some(id));
        let sample = tokio::time::timeout(Duration::from_secs(10), samples.recv())
            .await
            .expect("sample in time")
            .expect("sample");

        let memory = &sample.machine.memory;
        assert!(memory.used > 0 && memory.used <= memory.total, "{memory:?}");
        assert!((0.0..=100.0).contains(&sample.machine.cpu.usage));
        // 磁盘是这台服务器的目录，不是整块硬盘；没在运行时进程占用是 0
        let [server] = sample.servers.as_slice() else {
            panic!("{:?}", sample.servers);
        };
        assert_eq!((server.server_id.as_str(), server.pid), ("demo", None));
        assert_eq!((server.memory.used, server.cpu.usage), (0, 0.0));
        assert!((4096..1024 * 1024).contains(&server.disk.used), "{:?}", server.disk);

        drop(watch);
        assert!(lock(&monitor.watchers).entries.is_empty());
    }

    #[tokio::test]
    async fn nothing_is_sampled_without_watchers() {
        let (_root, monitor, _id) = setup().await;
        let mut samples = monitor.subscribe();
        let wait = tokio::time::timeout(Duration::from_millis(400), samples.recv()).await;
        assert!(wait.is_err());
    }

    #[tokio::test]
    async fn current_reuses_a_fresh_sample_that_covers_the_server() {
        let (_root, monitor, id) = setup().await;
        let machine = monitor.current(None).await.expect("machine");
        assert!(Arc::ptr_eq(&machine, &monitor.current(None).await.expect("again")));
        // 上一次没有这台服务器，要重新采；采到以后两种都能用
        let server = monitor.current(Some(id.clone())).await.expect("server");
        assert!(!Arc::ptr_eq(&machine, &server));
        assert!(Arc::ptr_eq(&server, &monitor.current(Some(id)).await.expect("again")));
        assert!(Arc::ptr_eq(&server, &monitor.current(None).await.expect("again")));

        let missing = InstanceId::new("missing").expect("valid id");
        assert!(
            monitor
                .current(Some(missing))
                .await
                .expect("sample")
                .servers
                .is_empty()
        );
    }
}
