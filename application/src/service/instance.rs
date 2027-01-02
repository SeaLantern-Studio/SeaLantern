//! 服务器实例管理服务实现。
//!
//! 实现 [`crate::port::InstanceService`] 能力端口。实例以 `sl.json` 为权威
//! 存储（`DocumentStore` 锁内读写）；目录布局、信任名单与忽略名单统一来自
//! `InstanceRegistryAccess`——服务不再持有自己的注册表文件，「哪些实例受管理」由发现层 + 名单合成：
//!
//! - `discover`/`classify`：按 `AppLayout` + 注册表分区只读扫描与分类；
//! - `trust`/`ignore`/`register_extra_dir` 等：经注册表专用访问器做设置文件锁内的名单维护；
//! - `DocumentStore`：`sl.json` 的创建/重载/局部更新。
//!
//! `instances.json`（`sea_lantern_servers.json`）体系已随阶段 7 移除。
//! 错误分层：内部以应用层主错误 [`InstanceError`] 为源头，沿
//! `core/feature/infra` → `application::error::instance` → `contract::error`
//! 收敛；暴露 [`InstanceService`] 时统一转为接口契约错误 [`InstanceServiceError`]。

use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sealantern_contract::InstanceServiceError;
use sealantern_contract::instance::{
    ArtifactInspection, ClassifiedProblemEntry, DiscoveryProblemEntry, DiscoveryProblemKind,
    PendingInstance, TrustDraft, TrustInspection, TrustIssue, TrustIssueCode, TrustIssueDetail,
    TrustLaunchCandidate, TrustRequest,
};
use sealantern_contract::settings::InstanceRegistrySection;
use sealantern_core::instance::{Instance, InstanceId, InstanceSpec, StartupMode};
use sealantern_core::provisioning::{
    ImportExistingServerRequest, ImportModpackError as CoreModpackError, ImportModpackRequest,
    InspectionOptions, SourceType, build_import_spec, infer_source_type, inspect_server_artifact,
    plan_existing_instance, plan_import_modpack, source_directories_equal,
    validate_source_directory,
};
use sealantern_feature::config::instance::{
    ClassifiedInstance, DiscoveryOrigin, DiscoveryProblem, DocumentError, DocumentStore,
    InstanceDocument, TrustReport, TrustState, apply_ignore_dir, apply_register_extra_dir,
    apply_trust_and_unignore, apply_unignore_dir, apply_unregister_extra_dir, apply_untrust,
    apply_unverified_trust, apply_verified_trust, classify, dir_key, discover, orphan_trusted_ids,
    probe_dir,
};
use sealantern_infra::archive::{
    ArchiveFormat, detect_archive_format, extract_tar_gz, extract_zip,
};
use sealantern_infra::platform::AppLayout;
use uuid::Uuid;

use crate::error::InstanceError;
use crate::port::{InstanceDiscoveryView, InstanceService};
use crate::service::InstanceRegistryAccess;
use crate::service::settings::CoreSettingsService;

/// 实例目录名长度：v4 UUID 去除连字符后取前 30 位（沿用 v1.2.0 的目录命名形态）。
const INSTANCE_DIRECTORY_NAME_LEN: usize = 30;

/// 一次「布局 + 名单快照 + 只读发现 + 信任分类」的扫描结果。
///
/// 布局与名单来自同一份已提交设置状态；发现层纯只读，目录扫描期间不持配置锁。
/// 注册表写入由 `InstanceRegistryAccess` 在文件事务锁内重读最新状态。
struct InstanceScan {
    /// 当前生效的目录布局。
    layout: AppLayout,
    /// 发现结果与名单合成后的分类报告（含 Unmarked/Ignored 条目）。
    classified: TrustReport,
    /// 本次扫描使用的名单快照（信任/忽略/附加目录）。
    registry: InstanceRegistrySection,
    /// 登记为受信任、但本次扫描中不存在对应实例的 id。
    orphan_trusted_ids: Vec<String>,
}

/// 基于 `core` + `feature` 的实例管理宿主能力实现。
pub struct CoreInstanceService {
    registry_access: Arc<InstanceRegistryAccess>,
    /// 实例名单维护的全局互斥。
    ///
    /// 串行化「扫描 → 判定 → 写文档/名单」的复合操作。缺了它，两个并发的
    /// `reassign_id` 会各自通过冲突扫描后写入不同文档，制造新的重复组；
    /// `trust` 的探查与登记之间也会被 `reassign` 插空，登记到过期的 id。
    /// 单文档锁只能串行化同一文件的更新，无法覆盖跨文件的唯一性判定。
    ///
    /// 以 `Arc` 共享给需要写实例文档的其他服务（旧版配置迁移），让它们与
    /// 创建/删除/信任操作落在同一把操作锁上。
    instance_ops: Arc<tokio::sync::Mutex<()>>,
}

impl CoreInstanceService {
    /// 从共享设置服务提取注册表专用句柄；实例服务本身不保留偏好服务。
    pub fn new(settings: Arc<CoreSettingsService>) -> Self {
        Self::with_registry_access(settings.instance_registry_access())
    }

    /// 以注册表专用访问器构造，供宿主装配层和受控测试使用。
    pub fn with_registry_access(registry_access: Arc<InstanceRegistryAccess>) -> Self {
        Self {
            registry_access,
            instance_ops: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// 与创建/删除/信任等实例写操作共用的互斥锁。
    ///
    /// 供旧版配置迁移使用：迁移直接写 `sl.json` 与注册表，需要与实例写操作
    /// 串行化，避免并发覆盖身份判定。
    pub(crate) fn mutation_lock(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.instance_ops.clone()
    }

    /// 测试/独立装配用：以独占的设置服务构造。
    pub fn with_settings(settings: CoreSettingsService) -> Self {
        Self::new(Arc::new(settings))
    }

    /// 完整扫描：布局 + 名单快照 → 只读发现 → 信任分类 + 孤儿记录。
    async fn scan(&self) -> Result<InstanceScan, InstanceError> {
        let (layout, registry) = self
            .registry_access
            .snapshot()
            .await
            .map_err(internal_error)?;
        let report = discover(&layout, &registry).await;
        let orphans = orphan_trusted_ids(&report, &registry);
        let classified = classify(report, &registry);
        Ok(InstanceScan {
            layout,
            classified,
            registry,
            orphan_trusted_ids: orphans,
        })
    }

    /// 在分类结果中按 id 查找条目（不限信任状态）。
    fn find_classified<'a>(
        classified: &'a TrustReport,
        id: &InstanceId,
    ) -> Option<&'a ClassifiedInstance> {
        classified
            .instances
            .iter()
            .find(|item| item.instance.document.id.as_str() == id.as_str())
    }

    /// 受信任实例的目录列表，供按实例目录存数据的模块（自动任务/备份等）使用。
    /// 未标记/已忽略的实例不在列——它们的任务不应被自动调度执行。
    pub(crate) async fn trusted_instance_dirs(&self) -> Result<Vec<PathBuf>, InstanceError> {
        let scan = self.scan().await?;
        Ok(scan
            .classified
            .instances
            .iter()
            .filter(|item| item.state == TrustState::Trusted)
            .map(|item| item.instance.dir.clone())
            .collect())
    }

    /// 更新实例的最后启动时间（服务器进程成功拉起后调用）。
    ///
    /// 目标须是已发现的实例（`sl.json` 权威）；找不到时按 `NotFound` 上报。
    pub async fn update_last_started(&self, id: &InstanceId) -> Result<(), InstanceError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let scan = self.scan().await?;
        let item = Self::find_classified(&scan.classified, id).ok_or(InstanceError::NotFound)?;
        let mut store = DocumentStore::load(DocumentStore::path_for(&item.instance.dir))
            .await
            .map_err(doc_error)?;
        store
            .update(|document| {
                document.last_started_at_unix_secs = Some(now);
                Ok(true)
            })
            .await
            .map_err(doc_error)?;
        Ok(())
    }

    /// 内部创建实例：校验 → 冲突检查 → 写 `sl.json` → 名单登记，返回应用层主错误。
    ///
    /// 同目录处置只有三种结果：
    /// - 占用者受信任（含「目录被忽略但 id 仍在信任名单」的中间态）→ 拒绝；
    /// - 目录在本机忽略名单中（即本应用删除/忽略过）→ 接管，沿用原文档的 id、
    ///   别名、创建时间、定时任务与元数据，其余字段取本次规格；
    /// - 其余（含目录里有未标记 `sl.json`）→ 拒绝。
    ///
    /// 第三条是刻意收紧的：`Unmarked` 只代表「从未登记信任」，不是「本应用
    /// 删除过的目录」。把外来实例文档当成重建目标会静默覆盖它的名称、内存、
    /// 端口与启动配置，用户没有任何撤销入口。这类目录应走
    /// `import_existing_server`（保留原文档）或实例管理页的显式信任。
    ///
    /// 目录归属以 [`dir_key`] 比较，与忽略名单的写入语义保持一致。
    async fn create_inner(&self, spec: InstanceSpec) -> Result<Instance, InstanceError> {
        // 全局互斥：接管分支用 update 覆盖既有文档，没有 create 的存在性检查兜底。
        let _ops = self.instance_ops.lock().await;

        let instance = Instance::new(spec)?;
        let scan = self.scan().await?;

        // 同目录处置：受信任实例（即使目录被忽略）是真冲突；只有本机忽略过的
        // 目录才是接管对象——`Unmarked` 是外来文档，覆盖它等于丢失用户配置。
        let occupant = scan
            .classified
            .instances
            .iter()
            .find(|item| source_directories_equal(&item.instance.dir, &instance.directory));
        if let Some(item) = occupant {
            let id_trusted = scan
                .registry
                .trusted_instances
                .iter()
                .any(|id| id == item.instance.document.id.as_str());
            let dir_ignored = scan
                .registry
                .ignored_dirs
                .iter()
                .any(|dir| dir_key(dir) == dir_key(&item.instance.dir));
            if item.state == TrustState::Trusted || id_trusted || !dir_ignored {
                return Err(InstanceError::AlreadyExists);
            }
        }
        let occupied_dir = occupant.map(|item| item.instance.dir.clone());
        let previous = occupant.map(|item| item.instance.document.clone());

        // 同 id 冲突：接管对象自身除外。
        if scan.classified.instances.iter().any(|item| {
            item.instance.document.id.as_str() == instance.id.as_str()
                && !source_directories_equal(&item.instance.dir, &instance.directory)
        }) {
            return Err(InstanceError::AlreadyExists);
        }
        // 损坏/超前文档与重复 id 组仍需先按问题清单处置，不能静默覆盖。
        if previous.is_none() {
            for classified_problem in &scan.classified.problems {
                if matches!(classified_problem.problem, DiscoveryProblem::MissingDocument { .. }) {
                    continue;
                }
                if problem_dirs(&classified_problem.problem)
                    .iter()
                    .any(|dir| source_directories_equal(dir, &instance.directory))
                {
                    return Err(InstanceError::AlreadyExists);
                }
            }
        }

        // 接管：身份与历史取自原文档，其余字段取本次规格，再按新字段重新校验。
        let instance = match (&previous, &occupied_dir) {
            (Some(previous), Some(dir)) => {
                let mut spec = instance.spec();
                // 请求路径可能是符号链接/junction 别名：统一落到发现层给出的真实
                // 目录，否则忽略名单与附加目录登记会落在别名上。启动目标随之改写，
                // 避免文档层按新目录换算相对路径时被判为「在目录之外」。
                let remapped = spec.launch.startup_target.clone().and_then(|target| {
                    target
                        .strip_prefix(&spec.directory)
                        .ok()
                        .map(|relative| dir.join(relative))
                });
                if remapped.is_some() {
                    spec.launch.startup_target = remapped;
                }
                spec.directory = dir.clone();
                spec.id = previous.id.clone();
                spec.aliases = previous.aliases.clone();
                spec.created_at_unix_secs = previous
                    .created_at_unix_secs
                    .unwrap_or(spec.created_at_unix_secs);
                spec.last_started_at_unix_secs = previous.last_started_at_unix_secs;
                spec.server_metadata = previous.server_metadata.clone();
                Instance::new(spec)?
            }
            _ => instance,
        };

        // 写 sl.json（目录位置即实例身份；启动目标在文档层换算为相对路径）。
        let mut document = InstanceDocument::try_from_instance(&instance).map_err(doc_error)?;
        let document_path = DocumentStore::path_for(&instance.directory);
        match &previous {
            Some(_) => {
                // 接管：文件已存在，create 会拒绝；运行期字段以锁内最新值为准。
                let mut store = DocumentStore::load(document_path.clone())
                    .await
                    .map_err(doc_error)?;
                store
                    .update(|current| {
                        keep_runtime_fields(&mut document, current);
                        *current = document;
                        Ok(true)
                    })
                    .await
                    .map_err(doc_error)?;
            }
            None => {
                DocumentStore::create(document_path.clone(), document)
                    .await
                    .map_err(doc_error)?;
            }
        }

        // 名单登记（设置文件锁内）：非 `instances/` 下的目录登记为附加服务器目录，
        // 再一次性「解除忽略 + 登记信任」——分两步写会在失败时留下已解除忽略但
        // 仍未信任的中间态。登记失败时回滚已写文档。
        let registration = self
            .registry_access
            .update(|layout, registry| {
                if !is_managed_dir(&instance.directory, layout) {
                    apply_register_extra_dir(registry, &instance.directory);
                }
                apply_trust_and_unignore(registry, instance.id.as_str(), &instance.directory);
                Ok(())
            })
            .await
            .map_err(internal_error);
        if let Err(error) = registration {
            // 接管场景不能删文档（会连同旧身份一起删掉），写回原文档。
            let rollback = match &previous {
                Some(previous) => restore_document(&document_path, previous).await,
                None => DocumentStore::remove(document_path).await,
            };
            if let Err(rollback) = rollback {
                tracing::warn!(
                    target: "sealantern.application.instance",
                    error = %rollback,
                    "failed to roll back instance document after registration failure"
                );
            }
            return Err(error);
        }

        if previous.is_some() {
            tracing::info!(
                target: "sealantern.application.instance",
                id = %instance.id.as_str(),
                dir = %instance.directory.display(),
                "instance adopted an existing directory"
            );
        }
        tracing::info!(
            target: "sealantern.application.instance",
            id = %instance.id.as_str(),
            dir = %instance.directory.display(),
            "instance created"
        );
        Ok(instance)
    }

    /// 内部删除实例：撤销信任登记并把目录加入忽略名单（「移除但保留目录」语义）。
    async fn delete_inner(&self, id: &InstanceId) -> Result<(), InstanceError> {
        // 与创建/接管共用同一把锁：否则删除可能拿着接管前的扫描结果去撤销信任，
        // 把刚恢复的实例重新忽略，创建却已返回成功。
        let _ops = self.instance_ops.lock().await;

        let scan = self.scan().await?;
        let item = scan
            .classified
            .instances
            .iter()
            .find(|item| {
                item.state == TrustState::Trusted
                    && item.instance.document.id.as_str() == id.as_str()
            })
            .ok_or(InstanceError::NotFound)?;
        let dir = item.instance.dir.clone();

        // 先忽略目录、再撤销信任：若忽略失败，信任仍在、实例仍受管——状态
        // 一致（不会出现「已不受信任但仍作为待处理实例被发现」的中间态）。
        self.registry_access
            .update(|_, registry| {
                apply_ignore_dir(registry, &dir);
                apply_untrust(registry, id.as_str());
                Ok(())
            })
            .await
            .map_err(internal_error)?;

        tracing::info!(
            target: "sealantern.application.instance",
            id = %id.as_str(),
            dir = %dir.display(),
            "instance removed (directory kept)"
        );
        Ok(())
    }

    /// 内部重命名实例：先经 `Instance::new` 校验与规范化，再写回 `sl.json` 名称。
    async fn rename_inner(&self, id: &InstanceId, name: &str) -> Result<(), InstanceError> {
        let scan = self.scan().await?;
        let item = Self::find_classified(&scan.classified, id).ok_or(InstanceError::NotFound)?;

        let mut spec = item.instance.document.to_spec(item.instance.dir.clone());
        spec.name = name.to_owned();
        let instance = Instance::new(spec)?;

        let mut store = DocumentStore::load(DocumentStore::path_for(&item.instance.dir))
            .await
            .map_err(doc_error)?;
        store
            .update(|document| {
                if document.name == instance.name {
                    return Ok(false);
                }
                document.name = instance.name.clone();
                Ok(true)
            })
            .await
            .map_err(doc_error)?;
        Ok(())
    }

    /// 内部更新实例目录：验证目标目录归属本实例后同步附加目录登记。
    ///
    /// `sl.json` 随目录移动，登记层只需维护 `extra_server_dirs`：目标目录
    /// 探查出的实例 id 必须等于本实例 id（目录已搬迁完毕的场景）；其他
    /// 结果一律拒绝。目标在 `instances/` 外时登记为附加目录，旧位置的
    /// 附加登记同步收回。
    async fn update_path_inner(&self, id: &InstanceId, path: &str) -> Result<(), InstanceError> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(InstanceError::InvalidInput);
        }
        let target = PathBuf::from(trimmed);

        let scan = self.scan().await?;
        let item = Self::find_classified(&scan.classified, id).ok_or(InstanceError::NotFound)?;
        if source_directories_equal(&item.instance.dir, &target) {
            return Ok(());
        }
        let old_extra = item.instance.origin == DiscoveryOrigin::Extra;

        let origin = if is_managed_dir(&target, &scan.layout) {
            DiscoveryOrigin::Managed
        } else {
            DiscoveryOrigin::Extra
        };
        match probe_dir(target.clone(), origin).await {
            Ok(discovered) if discovered.document.id.as_str() == id.as_str() => {}
            Ok(_) => return Err(InstanceError::InvalidInput),
            Err(problem) => return Err(discovery_problem_error(&problem)),
        }

        self.registry_access
            .update(|layout, registry| {
                let mut changed = false;
                if !is_managed_dir(&target, layout) {
                    changed |= apply_register_extra_dir(registry, &target);
                }
                if old_extra {
                    changed |= apply_unregister_extra_dir(registry, &item.instance.dir);
                }
                Ok(changed)
            })
            .await
            .map_err(internal_error)?;
        Ok(())
    }

    /// 信任前的只读预检：不写 `sl.json`，不改名单。
    ///
    /// 预检只读，不持有实例操作锁；真正信任时会重新探查并校验，避免
    /// 「检查完就被改」造成过期结果被写入。检查分两层：
    /// - 文档层：`probe_dir` 已有校验（可解析、schema 版本、字段合法性）；
    /// - 目录层：`inspect_server_artifact` 看目录里到底有什么服务器。
    ///
    /// 两者结论不一致（如配置说 `paper`、目录里是 `vanilla`）、启动目标不存在、
    /// Java 路径失效等，都会变成 [`TrustIssue`]，由宿主提示用户修正后再信任。
    async fn inspect_trust_inner(&self, id: &InstanceId) -> Result<TrustInspection, InstanceError> {
        let scan = self.scan().await?;
        let item = Self::find_classified(&scan.classified, id).ok_or(InstanceError::NotFound)?;
        let dir = item.instance.dir.clone();
        let origin = item.instance.origin;

        // 复核文档仍有效：与 trust 同一套检查，保证预检看到的与实际登记的一致。
        let discovered = match probe_dir(dir.clone(), origin).await {
            Ok(discovered) if discovered.document.id.as_str() == id.as_str() => discovered,
            Ok(_) => return Err(InstanceError::InvalidInput),
            Err(problem) => return Err(discovery_problem_error(&problem)),
        };

        let draft = trust_draft_from_document(&discovered.document);
        // 与创建/导入保持同一默认端口语义：文档里的端口即实例端口。
        let spec = discovered.document.to_spec(dir.clone());

        // 目录内容检查走阻塞线程池：会扫目录、读 jar 清单。
        let artifact = inspect_artifact_for_trust(dir.clone()).await;

        // 配置本身无法构成合法实例时，不抛错，而是把它包成一条阻断 issue：
        // 宿主拿到的预检结果形状一致，可以直接展示「哪一条配置不合法」。
        let issues = match Instance::new(spec) {
            Ok(instance) => collect_trust_issues(&instance, &draft, &artifact),
            Err(error) => vec![TrustIssue::new(TrustIssueCode::InvalidConfiguration).with_detail(
                TrustIssueDetail::InvalidConfiguration { message: error.to_string() },
            )],
        };

        tracing::info!(
            target: "sealantern.application.instance",
            id = %id.as_str(),
            dir = %dir.display(),
            issue_count = issues.len(),
            "instance trust inspected"
        );

        Ok(TrustInspection {
            id: id.as_str().to_string(),
            directory: dir,
            draft,
            artifact,
            issues,
        })
    }

    /// 内部信任登记：要求实例在本次扫描中身份有效（`sl.json` 可解析通过）。
    ///
    /// 与 `import_existing_server` 的「已验证条目」分支同源：先 `probe_dir`
    /// 确认文档身份，再登记信任——绝不凭一个未经验证的 id 写名单。
    ///
    /// 请求携带 `apply` 时，先按草案重写可编辑字段（id / 目录 / 别名 / 时间戳 /
    /// 定时任务 / 元数据保持原样），再登记信任；登记失败时把文档写回原内容。
    async fn trust_inner(&self, request: TrustRequest) -> Result<(), InstanceError> {
        // 全局互斥：与 reassign 等名单维护操作串行化。持锁完成「扫描 → 探查
        // → 写文档 → 登记」全程，否则 reassign 会在探查与登记之间改掉文档 id，
        // 导致这里登记到过期 id。
        let _ops = self.instance_ops.lock().await;

        let id = InstanceId::new(request.id.clone())?;
        let scan = self.scan().await?;
        let item = Self::find_classified(&scan.classified, &id).ok_or(InstanceError::NotFound)?;
        let origin = item.instance.origin;
        let dir = item.instance.dir.clone();

        // 复核文档仍有效（持锁后并发写已被排除，此处兜底外部改动）。
        let discovered = match probe_dir(dir.clone(), origin).await {
            Ok(discovered) if discovered.document.id.as_str() == id.as_str() => discovered,
            Ok(_) => return Err(InstanceError::InvalidInput),
            Err(problem) => return Err(discovery_problem_error(&problem)),
        };

        // 有确认后的配置：先写文档，写失败则整个信任操作失败（名单未动）。
        let document_path = DocumentStore::path_for(&dir);
        // 信任前跑一次与预检相同的检查：阻断项直接拒绝（后端独立防线），
        // 警告项随信任写入 unverified_trust，供界面标记「没通过预检」。
        let draft_for_issues = request
            .apply
            .clone()
            .unwrap_or_else(|| trust_draft_from_document(&discovered.document));
        let spec = match &request.apply {
            Some(draft) => apply_trust_draft(draft, &discovered.document, dir.clone())?,
            None => discovered.document.to_spec(dir.clone()),
        };
        let instance = Instance::new(spec)?;
        let artifact = inspect_artifact_for_trust(dir.clone()).await;
        let issues = collect_trust_issues(&instance, &draft_for_issues, &artifact);
        if issues.iter().any(|issue| issue.code.is_blocking()) {
            return Err(InstanceError::InvalidInput);
        }
        let warning_codes: Vec<TrustIssueCode> = issues
            .iter()
            .filter(|issue| !issue.code.is_blocking())
            .map(|issue| issue.code)
            .collect();

        let mut applied = false;
        if request.apply.is_some() {
            let mut document = InstanceDocument::try_from_instance(&instance).map_err(doc_error)?;
            let mut store = DocumentStore::load(document_path.clone())
                .await
                .map_err(doc_error)?;
            store
                .update(|current| {
                    // 定时任务、最近启动与元数据由运行期写入，确认配置不得回退它们。
                    keep_runtime_fields(&mut document, current);
                    *current = document;
                    Ok(true)
                })
                .await
                .map_err(doc_error)?;
            applied = true;
        }

        // 显式信任即用户处置：单次写入内解除忽略 + 登记信任，并同步预检记录。
        let registration = self
            .registry_access
            .update(|_, registry| {
                apply_trust_and_unignore(registry, id.as_str(), &dir);
                if warning_codes.is_empty() {
                    apply_verified_trust(registry, id.as_str());
                } else {
                    apply_unverified_trust(registry, id.as_str(), &warning_codes, unix_now_secs());
                }
                Ok(())
            })
            .await
            .map_err(internal_error);

        if let Err(error) = registration {
            // 已写文档就写回原内容：否则会留下「配置已改但未信任」的残留。
            if applied
                && let Err(rollback) = restore_document(&document_path, &discovered.document).await
            {
                tracing::warn!(
                    target: "sealantern.application.instance",
                    id = %id.as_str(),
                    dir = %dir.display(),
                    error = %rollback,
                    "failed to roll back instance document after trust registration failure"
                );
            }
            return Err(error);
        }

        tracing::info!(
            target: "sealantern.application.instance",
            id = %id.as_str(),
            dir = %dir.display(),
            config_applied = applied,
            "instance trusted"
        );
        Ok(())
    }

    /// 内部忽略登记：只校验路径形状，不要求目录内存在有效 `sl.json`。
    ///
    /// 被忽略的目录本就可能是半成品或外来目录；若强制要求文档存在，
    /// 「忽略这个提示」就永远做不到。
    async fn ignore_dir_inner(&self, path: &str) -> Result<(), InstanceError> {
        let target = parse_dir_path(path)?;
        self.registry_access
            .update(|_, registry| {
                apply_ignore_dir(registry, &target);
                Ok(())
            })
            .await
            .map_err(internal_error)?;

        tracing::info!(
            target: "sealantern.application.instance",
            dir = %target.display(),
            "instance directory ignored"
        );
        Ok(())
    }

    /// 内部解除忽略：仅维护名单，不做文件系统探查（目录可能已被删除）。
    async fn unignore_dir_inner(&self, path: &str) -> Result<(), InstanceError> {
        let target = parse_dir_path(path)?;
        self.registry_access
            .update(|_, registry| {
                apply_unignore_dir(registry, &target);
                Ok(())
            })
            .await
            .map_err(internal_error)?;
        Ok(())
    }

    /// 内部按目录重新分配实例 id（修复「同 id 出现在多个目录」的冲突）。
    ///
    /// 与其它命令的关键差异：**按目录定位**。发现层遇重复 id 会把整组移出
    /// `report.instances`（避免"猜哪个才对"），因此 `find_classified` 找不到
    /// 它们——`trust`/`rename`/`delete` 这些按 id 的命令一律 `NotFound`。
    /// 唯一能到达的手段是按目录探查。
    ///
    /// 只改 `sl.json` 的 `id`，不动信任名单：原 id 的信任自动归属「保留原 id
    /// 的那个目录」，本目录的新 id 落回未标记态，由用户走常规 trust/ignore。
    async fn reassign_id_inner(
        &self,
        dir: &str,
        new_id: Option<&str>,
    ) -> Result<(), InstanceError> {
        // 全局互斥：持锁完成「扫描 → 判定 → 写文档」全程。否则两个并发请求
        // 各自通过冲突扫描后写入不同文档，会制造出新的重复组（单文档锁无法
        // 串行化跨文件的唯一性判定）。
        let _ops = self.instance_ops.lock().await;

        let target = parse_dir_path(dir)?;

        // 扫描一次，取「已知目录集合」与名单快照；后续校验与冲突检查复用。
        let scan = self.scan().await?;
        let registry = scan.registry.clone();

        // 目标必须属于已知集合：已发现实例目录，或问题条目涉及的目录
        // （重复组成员只在这里可见）。否则拒绝——避免凭任意路径改写无关文档。
        let known_dirs = scan
            .classified
            .instances
            .iter()
            .map(|item| item.instance.dir.clone())
            .chain(
                scan.classified
                    .problems
                    .iter()
                    .flat_map(|entry| problem_dirs(&entry.problem)),
            );
        if !known_dirs
            .into_iter()
            .any(|known| source_directories_equal(&known, &target))
        {
            return Err(InstanceError::NotFound);
        }

        // 按目录探查，拿到当前文档（重复组不在 `instances` 里，不能按 id 找）。
        // `probe_dir` 会规范化路径；后续读写沿用其返回的 `dir`，保证探查与更新
        // 作用于同一目录（原始路径含 `..` 且跨符号链接时两者会分叉）。
        let discovered = probe_dir(target.clone(), DiscoveryOrigin::Managed)
            .await
            .map_err(|problem| discovery_problem_error(&problem))?;
        let resolved = discovered.dir.clone();

        // 解析新 id：缺省时生成 v4 UUID（与 `derive_instance_directory` 同风格）。
        let new_id = match new_id.map(str::trim) {
            Some(value) if !value.is_empty() => {
                InstanceId::new(value).map_err(InstanceError::from)?
            }
            _ => InstanceId::new(Uuid::new_v4().to_string()).map_err(InstanceError::from)?,
        };

        // 幂等：与现值相同直接返回。必须在冲突检查之前——原 id 通常已在信任
        // 名单里，放到后面会被误判为冲突。
        if discovered.document.id.as_str() == new_id.as_str() {
            return Ok(());
        }

        // 新 id 必须避开**所有** id 域：可见实例、其它重复组的 id（成员不在
        // `instances` 里，只出现在 problems 条目）、以及信任名单（含孤儿条目
        // ——否则新实例会凭旧记录直接变成 Trusted）。
        let conflicts = scan
            .classified
            .instances
            .iter()
            .any(|item| item.instance.document.id.as_str() == new_id.as_str())
            || scan.classified.problems.iter().any(|entry| {
                matches!(
                    &entry.problem,
                    DiscoveryProblem::DuplicateId { id, .. } if id.as_str() == new_id.as_str()
                )
            })
            || registry
                .trusted_instances
                .iter()
                .any(|trusted| trusted == new_id.as_str());
        if conflicts {
            return Err(InstanceError::AlreadyExists);
        }

        let old_id = discovered.document.id.clone();

        // 锁内改文档；`update` 内部会重跑 `validate`，保证新 id 合法。
        let mut store = DocumentStore::load(DocumentStore::path_for(&resolved))
            .await
            .map_err(doc_error)?;
        store
            .update(|document| {
                if document.id.as_str() == new_id.as_str() {
                    return Ok(false);
                }
                document.id = new_id.clone();
                Ok(true)
            })
            .await
            .map_err(doc_error)?;

        // 原 id 若已无 live 宿主（单实例场景），清理其遗留信任记录——否则它
        // 成为孤儿条目，会被后来复用该 id 的实例继承。重复组场景下另一成员
        // 仍在，重新扫描能看到它，故保留信任（符合「信任跟随原 id 目录」设计）。
        let after = self.scan().await?;
        let old_id_still_live = after
            .classified
            .instances
            .iter()
            .any(|item| item.instance.document.id.as_str() == old_id.as_str());
        if !old_id_still_live {
            self.registry_access
                .update(|_, registry| {
                    apply_untrust(registry, old_id.as_str());
                    Ok(())
                })
                .await
                .map_err(internal_error)?;
        }

        tracing::info!(
            target: "sealantern.application.instance",
            dir = %resolved.display(),
            old_id = %old_id.as_str(),
            new_id = %new_id.as_str(),
            "instance id reassigned"
        );
        Ok(())
    }

    /// 导入已有服务器目录：校验 → 探查 →（已建档：登记 / 裸目录：识别构建）→ 持久化。
    /// 返回应用层富错误（携带 PathBuf 用于日志详情）；契约层
    /// （[`InstanceService`] 的 `import_existing_server`）在此之上收敛为薄契约错误。
    /// 编排逻辑收口于 service 层，命令层（Tauri / Axum）只负责参数转发与错误映射。
    /// 导入的实例直接引用原始目录（FR-5：不复制文件）；检查与构建规格为同步文件
    /// 系统扫描，经 `spawn_blocking` 调度到阻塞线程池。
    async fn import_existing_server_inner(
        &self,
        request: ImportExistingServerRequest,
    ) -> Result<Instance, InstanceError> {
        validate_source_directory(&request.source_directory)?;

        let (layout, _) = self
            .registry_access
            .snapshot()
            .await
            .map_err(internal_error)?;
        let origin = if is_managed_dir(&request.source_directory, &layout) {
            DiscoveryOrigin::Managed
        } else {
            DiscoveryOrigin::Extra
        };

        match probe_dir(request.source_directory.clone(), origin).await {
            Ok(discovered) => {
                // 与创建/接管共用同一把锁：否则两个调用会各自基于过期扫描通过判定，
                // 后写入者覆盖前者（例如同时导入与重建同一目录）。
                let _ops = self.instance_ops.lock().await;
                let scan = self.scan().await?;

                // 目录已有合法 sl.json：核实归属后直接登记信任/忽略/附加名单。
                // 去重只拦 Trusted——Unmarked/Ignored 目录经此转正（unignore+trust），
                // 否则被忽略或待处理的实例将没有任何恢复入口。
                if scan.classified.instances.iter().any(|item| {
                    item.state == TrustState::Trusted
                        && source_directories_equal(&item.instance.dir, &request.source_directory)
                }) {
                    return Err(InstanceError::SourceAlreadyImported);
                }
                // 同一 id 已在其它目录受信任：不同目录的同名实例才算冲突。
                if scan.classified.instances.iter().any(|item| {
                    item.state == TrustState::Trusted
                        && item.instance.document.id.as_str() == discovered.document.id.as_str()
                        && !source_directories_equal(&item.instance.dir, &request.source_directory)
                }) {
                    return Err(InstanceError::AlreadyExists);
                }

                // 先构造并校验 `Instance`，确认文档能产出合法实例后再动名单——
                // 否则转换失败会在注册表里留下一个受信任的无效 id。
                let spec = discovered.document.to_spec(discovered.dir.clone());
                let instance = Instance::new(spec).map_err(InstanceError::from)?;

                // 名单操作统一用探查得到的真实目录（请求可能是符号链接别名）。
                self.registry_access
                    .update(|layout, registry| {
                        if !is_managed_dir(&discovered.dir, layout) {
                            apply_register_extra_dir(registry, &discovered.dir);
                        }
                        apply_trust_and_unignore(
                            registry,
                            discovered.document.id.as_str(),
                            &discovered.dir,
                        );
                        Ok(())
                    })
                    .await
                    .map_err(internal_error)?;

                Ok(instance)
            }
            Err(DiscoveryProblem::MissingDocument { .. }) => {
                // 裸目录接管：识别服务器构件并构建导入规格（同步文件系统
                // 扫描经 spawn_blocking 调度到阻塞线程池）。
                let import_request = tokio::task::spawn_blocking({
                    let request = request.clone();
                    move || build_import_spec(&request)
                })
                .await
                .map_err(|_| InstanceError::InspectionPanicked)?
                .map_err(InstanceError::from)?;

                let plan = plan_existing_instance(import_request).map_err(InstanceError::from)?;

                self.create_inner(plan.instance.spec())
                    .await
                    .map_err(|e| InstanceError::ImportCreateFailed { source: e.into() })
            }
            Err(problem) => Err(discovery_problem_error(&problem)),
        }
    }
}

#[async_trait]
impl InstanceService for CoreInstanceService {
    async fn list(&self) -> Result<Vec<Instance>, InstanceServiceError> {
        let scan = self.scan().await.map_err(InstanceServiceError::from)?;
        let mut instances = Vec::new();
        for item in &scan.classified.instances {
            if item.state == TrustState::Trusted {
                instances.push(to_instance(item).map_err(InstanceServiceError::from)?);
            }
        }
        instances.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(instances)
    }

    async fn find(&self, id: &InstanceId) -> Result<Option<Instance>, InstanceServiceError> {
        let scan = self.scan().await.map_err(InstanceServiceError::from)?;
        match Self::find_classified(&scan.classified, id) {
            Some(item) if item.state == TrustState::Trusted => {
                Ok(Some(to_instance(item).map_err(InstanceServiceError::from)?))
            }
            _ => Ok(None),
        }
    }

    async fn discovery(&self) -> Result<InstanceDiscoveryView, InstanceServiceError> {
        let scan = self.scan().await.map_err(InstanceServiceError::from)?;
        let mut trusted = Vec::new();
        let mut pending = Vec::new();
        for item in &scan.classified.instances {
            match item.state {
                TrustState::Trusted => {
                    trusted.push(to_instance(item).map_err(InstanceServiceError::from)?)
                }
                TrustState::Unmarked => pending.push(PendingInstance {
                    dir: item.instance.dir.clone(),
                    instance_id: item.instance.document.id.as_str().to_string(),
                    name: item.instance.document.name.clone(),
                }),
                TrustState::Ignored => {}
            }
        }
        let problems = scan
            .classified
            .problems
            .iter()
            .map(|entry| ClassifiedProblemEntry {
                problem: problem_entry(&entry.problem),
                ignored: entry.ignored,
            })
            .collect();
        Ok(InstanceDiscoveryView {
            trusted,
            pending,
            problems,
            orphan_trusted_ids: scan.orphan_trusted_ids,
            extra_server_dirs: scan.registry.extra_server_dirs.clone(),
            ignored_dirs: scan.registry.ignored_dirs.clone(),
            unverified_trust: scan.registry.unverified_trust.clone(),
        })
    }

    async fn create(&self, spec: InstanceSpec) -> Result<Instance, InstanceServiceError> {
        self.create_inner(spec).await.map_err(Into::into)
    }

    async fn delete(&self, id: &InstanceId) -> Result<(), InstanceServiceError> {
        self.delete_inner(id).await.map_err(Into::into)
    }

    async fn rename(&self, id: &InstanceId, name: &str) -> Result<(), InstanceServiceError> {
        self.rename_inner(id, name).await.map_err(Into::into)
    }

    async fn update_path(&self, id: &InstanceId, path: &str) -> Result<(), InstanceServiceError> {
        self.update_path_inner(id, path).await.map_err(Into::into)
    }

    async fn import_existing_server(
        &self,
        request: ImportExistingServerRequest,
    ) -> Result<Instance, InstanceServiceError> {
        // 目录从 request 摘出后再移交 inner——失败日志需要带上源目录便于定位。
        let source_directory = request.source_directory.clone();
        self.import_existing_server_inner(request)
            .await
            .map_err(|e| {
                tracing::warn!(
                    directory = %source_directory.display(),
                    error = ?e,
                    "import existing server failed"
                );
                e.into()
            })
    }

    async fn inspect_trust(
        &self,
        id: &InstanceId,
    ) -> Result<TrustInspection, InstanceServiceError> {
        self.inspect_trust_inner(id)
            .await
            .map_err(InstanceServiceError::from)
    }

    async fn trust(&self, request: TrustRequest) -> Result<(), InstanceServiceError> {
        self.trust_inner(request)
            .await
            .map_err(InstanceServiceError::from)
    }

    async fn untrust(&self, id: &InstanceId) -> Result<(), InstanceServiceError> {
        self.registry_access
            .update(|_, registry| {
                apply_untrust(registry, id.as_str());
                Ok(())
            })
            .await
            .map_err(|error| InstanceServiceError::from(internal_error(error)))?;
        Ok(())
    }

    async fn ignore_dir(&self, path: &str) -> Result<(), InstanceServiceError> {
        self.ignore_dir_inner(path)
            .await
            .map_err(InstanceServiceError::from)
    }

    async fn unignore_dir(&self, path: &str) -> Result<(), InstanceServiceError> {
        self.unignore_dir_inner(path)
            .await
            .map_err(InstanceServiceError::from)
    }

    async fn add_extra_dir(&self, path: &str) -> Result<(), InstanceServiceError> {
        let dir = parse_dir_path(path)?;
        if !dir.is_absolute()
            || !tokio::fs::metadata(&dir)
                .await
                .is_ok_and(|metadata| metadata.is_dir())
        {
            return Err(InstanceError::InvalidInput.into());
        }

        self.registry_access
            .update(|_, registry| {
                apply_register_extra_dir(registry, &dir);
                Ok(())
            })
            .await
            .map_err(internal_error)?;
        Ok(())
    }

    async fn remove_extra_dir(&self, path: &str) -> Result<(), InstanceServiceError> {
        let dir = parse_dir_path(path)?;
        self.registry_access
            .update(|_, registry| {
                apply_unregister_extra_dir(registry, &dir);
                Ok(())
            })
            .await
            .map_err(internal_error)?;
        Ok(())
    }

    async fn reassign_id(
        &self,
        dir: &str,
        new_id: Option<&str>,
    ) -> Result<(), InstanceServiceError> {
        self.reassign_id_inner(dir, new_id)
            .await
            .map_err(InstanceServiceError::from)
    }

    async fn import_modpack(
        &self,
        mut request: ImportModpackRequest,
    ) -> Result<Instance, InstanceServiceError> {
        // run_path 缺省时落到主资源 `instances/` 容器（子目录由派生步生成）。
        if request.run_path.as_os_str().is_empty() {
            request.run_path = self
                .registry_access
                .snapshot()
                .await
                .map_err(|e| InstanceServiceError::from(internal_error(e)))?
                .0
                .instances_dir();
        }
        // run_path 的语义是「实例存放位置」而非最终目录：先派生实例独占子目录再规划。
        // 文件夹来源直接引用源目录、不使用 run_path，派生结果对其自然无影响。
        request.run_path = derive_instance_directory(&request.run_path)?;

        // 规划导入，构建实例规格（不执行文件操作）。
        let result = plan_import_modpack(&request).map_err(|error| {
            tracing::warn!(
                target: "sealantern.application.instance",
                error = %error,
                "modpack import plan failed"
            );
            match error {
                CoreModpackError::InvalidStartupMode(_) => InstanceError::InvalidInput,
                CoreModpackError::InvalidInstanceId(source) => InstanceError::Invalid { source },
                CoreModpackError::ExtractFailed(_)
                | CoreModpackError::CreateDirectoryFailed(_)
                | CoreModpackError::CopyFailed(_) => InstanceError::ImportFailed,
            }
        })?;

        match infer_source_type(&request.modpack_path) {
            SourceType::Archive => {
                // 解压是耗时同步 IO，放到 blocking 线程执行。
                let archive = request.modpack_path.clone();
                let destination = result.directory.clone();
                tokio::task::spawn_blocking(move || extract_archive(&archive, destination))
                    .await
                    .map_err(|join_error| {
                        tracing::error!(
                            target: "sealantern.application.instance",
                            error = %join_error,
                            "modpack extract task failed"
                        );
                        InstanceError::ImportFailed
                    })?
                    .map_err(|error| {
                        tracing::warn!(
                            target: "sealantern.application.instance",
                            error = %error,
                            "modpack extract failed"
                        );
                        InstanceError::ImportFailed
                    })?;
            }
            SourceType::JarFile => {
                // 创建运行目录并复制 jar。
                std::fs::create_dir_all(&result.directory).map_err(|error| {
                    tracing::warn!(
                        target: "sealantern.application.instance",
                        error = %error,
                        "failed to create run directory"
                    );
                    InstanceError::ImportFailed
                })?;
                if let Some(ref dest_path) = result.startup_target {
                    std::fs::copy(&request.modpack_path, dest_path).map_err(|error| {
                        tracing::warn!(
                            target: "sealantern.application.instance",
                            error = %error,
                            "failed to copy jar"
                        );
                        InstanceError::ImportFailed
                    })?;
                }
            }
            SourceType::Folder => {
                // 直接引用原目录。
            }
        }

        // 写 sl.json + 名单登记（含必要的附加目录注册）。
        self.create_inner(result.spec).await.map_err(Into::into)
    }
}

/// 实例目录是否位于主资源 `instances/` 容器下（词法比较，不做 IO）。
fn is_managed_dir(dir: &Path, layout: &AppLayout) -> bool {
    dir.parent()
        .map(|parent| parent == layout.instances_dir().as_path())
        .unwrap_or(false)
}

/// `ClassifiedInstance` → `Instance`：`to_spec` 已含全部字段，重建经 core 校验。
fn to_instance(item: &ClassifiedInstance) -> Result<Instance, InstanceError> {
    let spec = item.instance.document.to_spec(item.instance.dir.clone());
    Instance::new(spec).map_err(InstanceError::from)
}

/// `DiscoveryProblem`（feature 层）→ `DiscoveryProblemEntry`（契约层）。
fn problem_entry(problem: &DiscoveryProblem) -> DiscoveryProblemEntry {
    let mut entry = DiscoveryProblemEntry {
        kind: DiscoveryProblemKind::InvalidDocument,
        dir: None,
        dirs: Vec::new(),
        id: None,
        schema_version: None,
        alias_of: None,
        message: None,
    };
    match problem {
        DiscoveryProblem::UnreadableDir { dir, message } => {
            entry.kind = DiscoveryProblemKind::UnreadableDir;
            entry.dir = Some(dir.clone());
            entry.message = Some(message.clone());
        }
        DiscoveryProblem::MissingDocument { dir } => {
            entry.kind = DiscoveryProblemKind::MissingDocument;
            entry.dir = Some(dir.clone());
        }
        DiscoveryProblem::InvalidDocument { dir, message } => {
            entry.kind = DiscoveryProblemKind::InvalidDocument;
            entry.dir = Some(dir.clone());
            entry.message = Some(message.clone());
        }
        DiscoveryProblem::UnsupportedSchemaVersion { dir, found } => {
            entry.kind = DiscoveryProblemKind::UnsupportedSchemaVersion;
            entry.dir = Some(dir.clone());
            entry.schema_version = Some(*found);
        }
        DiscoveryProblem::DuplicateId { id, dirs } => {
            entry.kind = DiscoveryProblemKind::DuplicateId;
            entry.id = Some(id.clone());
            entry.dirs = dirs.clone();
        }
        DiscoveryProblem::DuplicateDirAlias { dir, alias_of } => {
            entry.kind = DiscoveryProblemKind::DuplicateDirAlias;
            entry.dir = Some(dir.clone());
            entry.alias_of = Some(alias_of.clone());
        }
    }
    entry
}

/// 问题条目涉及的目录集合（`DuplicateId` 携带多个目录；别名条目含本体与
/// 首次出现位置，冲突检查须同时覆盖两侧）。
fn problem_dirs(problem: &DiscoveryProblem) -> Vec<PathBuf> {
    match problem {
        DiscoveryProblem::UnreadableDir { dir, .. }
        | DiscoveryProblem::MissingDocument { dir }
        | DiscoveryProblem::InvalidDocument { dir, .. }
        | DiscoveryProblem::UnsupportedSchemaVersion { dir, .. } => vec![dir.clone()],
        DiscoveryProblem::DuplicateId { dirs, .. } => dirs.clone(),
        DiscoveryProblem::DuplicateDirAlias { dir, alias_of } => {
            vec![dir.clone(), alias_of.clone()]
        }
    }
}

/// 设置管理器错误收敛为 `Internal`：布局/名单的读取与写入失败都属于
/// 基础设施层面问题，不向调用方区分细节（细节由日志承载）。
fn internal_error(error: impl std::fmt::Display) -> InstanceError {
    InstanceError::Internal(error.to_string())
}

/// 解析实例注册表操作传入的目录字符串。
///
/// 只做非空校验，不要求目录存在——被忽略的目录可能早已被删除，用户仍需要
/// 能把它移出名单。路径的规范化（消 `.`/`..`、统一分隔符）由 feature 层的
/// `normalize_dir` 在名单写入时完成，与此处保持同一套词法语义。
///
/// **不做 trim**：首尾空白可能是合法目录名的一部分，裁剪后指向别处。
/// 仅当裁剪后为空时拒绝。
fn parse_dir_path(path: &str) -> Result<PathBuf, InstanceError> {
    if path.trim().is_empty() {
        return Err(InstanceError::InvalidInput);
    }
    Ok(PathBuf::from(path))
}

/// 用 `current`（锁内最新文档）的运行期字段覆盖 `target` 的同名字段。
///
/// 最近启动时间与元数据快照由运行期写入；接管/回滚时若直接采用扫描
/// 快照，会把扫描之后发生的这些写入回退掉。
fn keep_runtime_fields(target: &mut InstanceDocument, current: &mut InstanceDocument) {
    target.last_started_at_unix_secs = current.last_started_at_unix_secs;
    target.server_metadata = current.server_metadata.take();
}

/// 当前 Unix 秒；系统时间早于纪元时按 0 处理，不 panic。
fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// 把文档写回指定路径（锁内整体替换），供接管场景回滚：与 `create` 不同，
/// 允许覆盖已存在的 `sl.json`。
async fn restore_document(path: &Path, document: &InstanceDocument) -> Result<(), DocumentError> {
    let mut store = DocumentStore::load(path).await?;
    store
        .update(|current| {
            let mut restored = document.clone();
            keep_runtime_fields(&mut restored, current);
            *current = restored;
            Ok(true)
        })
        .await?;
    Ok(())
}

/// `sl.json` 文档错误 → 应用层实例错误。
fn doc_error(error: DocumentError) -> InstanceError {
    match error {
        DocumentError::Storage { source } => InstanceError::OperationFailed { source },
        DocumentError::UnsupportedSchemaVersion { .. } => {
            InstanceError::Internal(error.to_string())
        }
        DocumentError::AlreadyExists { .. } => InstanceError::AlreadyExists,
        DocumentError::Invalid { .. } => InstanceError::InvalidInput,
    }
}

/// 发现问题 → 应用层实例错误（`import_existing_server`/`update_path` 的
/// 单目录探查失败分类）。`MissingDocument` 在上层已被单独处理，此处兜底
/// 为 `InvalidInput`；重复类问题在单目录探查中不会出现，同样兜底。
fn discovery_problem_error(problem: &DiscoveryProblem) -> InstanceError {
    match problem {
        DiscoveryProblem::UnreadableDir { dir, .. } => {
            InstanceError::SourceUnavailable(dir.clone())
        }
        // `MissingDocument` 在上层被单独处理（裸目录接管）；重复类问题在单目录
        // 探查中不会出现——到达此处都按「输入无效」兜底。
        DiscoveryProblem::MissingDocument { .. }
        | DiscoveryProblem::InvalidDocument { .. }
        | DiscoveryProblem::UnsupportedSchemaVersion { .. }
        | DiscoveryProblem::DuplicateId { .. }
        | DiscoveryProblem::DuplicateDirAlias { .. } => InstanceError::InvalidInput,
    }
}

/// 用草案覆盖既有文档的可编辑字段，产出待校验的实例规格。
///
/// 只取草案里的名称、端口、内存、Java、JVM 参数、启动与核心描述；
/// id、目录、别名、创建/启动时间、元数据一律沿用原文档，定时任务由
/// 调用方在文档层保留。启动目标在草案里是相对实例目录的路径（与实际
/// `sl.json` 存储形态一致），此处在换算为完整路径后由 core 校验。
fn apply_trust_draft(
    draft: &TrustDraft,
    existing: &InstanceDocument,
    directory: PathBuf,
) -> Result<InstanceSpec, InstanceError> {
    let mut spec = existing.to_spec(directory.clone());
    spec.name = draft.name.trim().to_string();
    spec.port = draft.port;
    spec.max_memory_mib = draft.max_memory_mib;
    spec.min_memory_mib = draft.min_memory_mib;
    spec.core_type = draft.core_type.clone();
    spec.core_version = draft.core_version.clone();
    spec.game_version = draft.game_version.clone();
    spec.launch.startup_mode = StartupMode::parse(&draft.startup_mode)?;
    if spec.launch.startup_mode == StartupMode::Custom {
        spec.launch.startup_target = None;
        spec.launch.custom_command = draft.custom_command.clone();
        spec.launch.custom_executable = draft.custom_executable.clone();
        spec.launch.custom_arguments = draft.custom_arguments.clone();
    } else {
        spec.launch.startup_target = draft
            .startup_target
            .as_ref()
            .map(|target| directory.join(target));
        spec.launch.custom_command = None;
        spec.launch.custom_executable = None;
        spec.launch.custom_arguments.clear();
    }
    spec.launch.java_executable = draft.java_executable.clone();
    spec.launch.jvm_arguments = draft.jvm_arguments.clone();
    // core 字段校验：端口非 0、内存范围、启动模式与目标一致性。
    Instance::new(spec.clone())?;
    Ok(spec)
}

/// 从既有 `sl.json` 提取可编辑草案。
fn trust_draft_from_document(document: &InstanceDocument) -> TrustDraft {
    let startup = &document.startup;
    TrustDraft {
        name: document.name.clone(),
        port: startup.port,
        max_memory_mib: startup.memory_mib.max,
        min_memory_mib: startup.memory_mib.min,
        java_executable: startup.java_path.clone(),
        jvm_arguments: startup.jvm_args.clone(),
        startup_mode: startup.mode.as_str().to_string(),
        startup_target: startup.target.clone(),
        custom_command: startup.custom_command.clone(),
        custom_executable: startup.custom_executable.clone(),
        custom_arguments: startup.custom_arguments.clone(),
        core_type: document.core.core_type.clone(),
        core_version: document.core.version.clone(),
        game_version: document.mc_version.clone().unwrap_or_default(),
    }
}

/// 检查实例目录里的实际服务器构件；检查本身失败时仍返回结果，把原因写进
/// `artifact.error`。这样「识别不到构件」与「检查失败」在宿主侧可以区分。
async fn inspect_artifact_for_trust(directory: PathBuf) -> Option<ArtifactInspection> {
    let inspected = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        tokio::task::spawn_blocking(move || {
            inspect_server_artifact(&directory, &InspectionOptions::default())
        }),
    )
    .await;

    match inspected {
        Ok(Ok(Ok(report))) => Some(ArtifactInspection {
            recognized: !report.launches.is_empty()
                || report.identity.implementation.value.is_some(),
            detected_core_type: report
                .identity
                .implementation
                .value
                .as_ref()
                .map(|product| product.key.clone()),
            detected_mc_version: report
                .minecraft
                .as_ref()
                .and_then(|info| info.version.value.clone()),
            required_java_major: report.java.required_major.value,
            launch_candidates: report
                .launches
                .iter()
                .enumerate()
                .filter_map(|(index, launch)| trust_launch_candidate(launch, index))
                .collect(),
            error: None,
        }),
        Ok(Ok(Err(error))) => Some(ArtifactInspection {
            recognized: false,
            error: Some(error.to_string()),
            ..ArtifactInspection::default()
        }),
        // 检查任务被取消或 panic：这是基础设施问题，不当作「目录不对」。
        Ok(Err(error)) => Some(ArtifactInspection {
            recognized: false,
            error: Some(format!("server inspection task failed: {error}")),
            ..ArtifactInspection::default()
        }),
        Err(_) => Some(ArtifactInspection {
            recognized: false,
            error: Some("server inspection timed out".to_string()),
            ..ArtifactInspection::default()
        }),
    }
}

/// 把检查报告里的启动候选映射为契约候选。
///
/// 只映射当前 `LocalLaunch` 能表达的两种目标（jar 与脚本）；`main_class`、
/// `argument_files` 无法用现有模型表达，映射它们会导致启动时丢失参数，因此
/// 不提供给宿主选择。
fn trust_launch_candidate(
    launch: &sealantern_core::provisioning::server_inspection::Attributed<
        sealantern_core::provisioning::server_inspection::LaunchProfile,
    >,
    index: usize,
) -> Option<TrustLaunchCandidate> {
    use sealantern_core::provisioning::server_inspection::LaunchTarget;

    let profile = &launch.value;
    let (mode, path, kind_label): (&str, PathBuf, &str) = match &profile.target {
        LaunchTarget::Jar { path } => {
            // 带程序参数的 jar 无法由 `LocalLaunch` 还原，不能作为候选。
            if !profile.program_arguments.is_empty() {
                return None;
            }
            ("jar", path.clone(), "JAR")
        }
        LaunchTarget::Script { path } => {
            let extension = path
                .extension()
                .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let mode = match extension.as_str() {
                "bat" | "cmd" => "bat",
                "sh" => "sh",
                "ps1" => "ps1",
                _ => return None,
            };
            (mode, path.clone(), "Script")
        }
        // 现有模型无法表达这两类目标。
        LaunchTarget::MainClass { .. } | LaunchTarget::ArgumentFiles { .. } => return None,
    };

    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    Some(TrustLaunchCandidate {
        id: profile.id.clone(),
        mode: mode.to_string(),
        label: format!("{kind_label}: {file_name}"),
        detail: format!("Platform: {:?}", profile.platform).to_lowercase(),
        path,
        recommended: 100 - (index as i32) * 10,
    })
}

/// 逐项比对「配置」与「目录实际内容」，产出预检问题清单。
fn collect_trust_issues(
    instance: &Instance,
    draft: &TrustDraft,
    artifact: &Option<ArtifactInspection>,
) -> Vec<TrustIssue> {
    let mut issues = Vec::new();

    if draft.port == 0 {
        issues.push(TrustIssue::new(TrustIssueCode::InvalidPort).on_field("port"));
    }
    if draft.max_memory_mib != 0
        && draft.min_memory_mib != 0
        && draft.min_memory_mib > draft.max_memory_mib
    {
        issues.push(
            TrustIssue::new(TrustIssueCode::InvalidMemoryRange)
                .on_field("min_memory_mib")
                .with_detail(TrustIssueDetail::MemoryRange {
                    min_memory_mib: draft.min_memory_mib,
                    max_memory_mib: draft.max_memory_mib,
                }),
        );
    }

    // 启动配置：目标必须存在、且必须落在实例目录内。
    match instance.launch.startup_mode {
        StartupMode::Custom => {
            let has_command = instance
                .launch
                .custom_command
                .as_deref()
                .is_some_and(|command| !command.trim().is_empty());
            if !has_command && instance.launch.custom_executable.is_none() {
                issues.push(
                    TrustIssue::new(TrustIssueCode::CustomCommandMissing)
                        .on_field("custom_command"),
                );
            }
        }
        _ => {
            if let Some(target) = &instance.launch.startup_target {
                if !target.starts_with(&instance.directory) {
                    issues.push(
                        TrustIssue::new(TrustIssueCode::StartupTargetOutsideDirectory)
                            .on_field("startup_target")
                            .with_detail(TrustIssueDetail::Path { path: target.clone() }),
                    );
                } else if !target.exists() {
                    issues.push(
                        TrustIssue::new(TrustIssueCode::StartupTargetMissing)
                            .on_field("startup_target")
                            .with_detail(TrustIssueDetail::Path { path: target.clone() }),
                    );
                }
            }
        }
    }

    // Java：指定了路径就要求存在；目录里有构件就比对主版本。
    if let Some(java) = &instance.launch.java_executable
        && !java.exists()
    {
        issues.push(
            TrustIssue::new(TrustIssueCode::JavaExecutableMissing)
                .on_field("java_executable")
                .with_detail(TrustIssueDetail::Path { path: java.clone() }),
        );
    }

    if let Some(artifact) = artifact {
        if let Some(required) = artifact.required_java_major {
            let required = u32::from(required);
            if let Some(java) = &instance.launch.java_executable
                && let Some(actual) = detect_java_major(java)
                && actual < required
            {
                issues.push(
                    TrustIssue::new(TrustIssueCode::JavaVersionTooLow)
                        .on_field("java_executable")
                        .with_detail(TrustIssueDetail::JavaVersion { required, actual }),
                );
            }
        }

        // 只有在检查成功、且确实什么都没识别出来时才提示「目录不是服务器」。
        if artifact.error.is_none() && !artifact.recognized {
            issues.push(TrustIssue::new(TrustIssueCode::ArtifactUnrecognized));
        }

        // 配置与目录内容不一致：可能是从别的机器拷来的 sl.json。
        if let (Some(detected), configured) = (&artifact.detected_core_type, draft.core_type.trim())
            && !configured.is_empty()
            && !detected.is_empty()
            && !detected.eq_ignore_ascii_case(configured)
        {
            issues.push(
                TrustIssue::new(TrustIssueCode::CoreTypeMismatch)
                    .on_field("core_type")
                    .with_detail(TrustIssueDetail::CoreType {
                        configured: configured.to_string(),
                        detected: detected.clone(),
                    }),
            );
        }
    }

    issues
}

/// 从 Java 安装目录的 `release` 元数据中取主版本号，不执行未信任目录配置的程序。
fn detect_java_major(java: &Path) -> Option<u32> {
    let java_home = java.parent()?.parent()?;
    let release = std::fs::read_to_string(java_home.join("release")).ok()?;
    let version = release
        .lines()
        .find_map(|line| line.strip_prefix("JAVA_VERSION=\""))?
        .strip_suffix('"')?;

    let mut parts = version.split(['.', '_', '-', '+']);
    let first = parts.next()?.parse::<u32>().ok()?;
    if first == 1 {
        // `1.8.0` 语义上是 Java 8。
        parts.next()?.parse::<u32>().ok()
    } else {
        Some(first)
    }
}

/// 依据请求中的运行目录派生实例实际落盘目录。
///
/// `run_path` 的语义是「实例存放位置」而非最终目录：
/// - 末级已是实例目录标识（30/32/36 位十六进制 UUID）时原样复用，
///   保证前端已自行拼出完整路径（Docker 分支）时不会二次嵌套；
/// - 其余情况在 `run_path` 下生成一个 30 位十六进制 UUID 子目录，
///   避免多个实例共用同一父目录互相覆盖，也避免默认开服路径
///   （与应用数据目录同为 `%APPDATA%/SeaLantern`）被服务器文件直接铺满。
///
/// 命名形态与 v1.2.0 的 `import_modpack` 一致（v4 UUID 去连字符取前 30 位）；
/// 额外补上对 30 位目录的识别——v1.2.0 只认 32/36 位，会导致自己生成的
/// 目录在重复调用时被再套一层。
fn derive_instance_directory(run_path: &Path) -> Result<PathBuf, InstanceError> {
    if run_path.as_os_str().is_empty() {
        return Err(InstanceError::InvalidInput);
    }
    if is_instance_directory_name(run_path) {
        return Ok(run_path.to_path_buf());
    }
    let folder_name = Uuid::new_v4().to_string().replace('-', "");
    Ok(run_path.join(&folder_name[..INSTANCE_DIRECTORY_NAME_LEN]))
}

/// 判断路径末级是否形如实例目录标识。
///
/// 兼容三种形态：30 位（本模块生成）、32 位无连字符 UUID、36 位带连字符 UUID。
fn is_instance_directory_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let is_hex = |text: &str| text.chars().all(|c| c.is_ascii_hexdigit());
    match name.len() {
        // 30 位实例目录片段、32 位无连字符 UUID。
        INSTANCE_DIRECTORY_NAME_LEN | 32 => is_hex(name),
        // 36 位带连字符 UUID：8-4-4-4-12。
        36 => {
            let groups: Vec<&str> = name.split('-').collect();
            groups.len() == 5
                && groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12])
                && groups.iter().all(|group| is_hex(group))
        }
        _ => false,
    }
}

/// 按归档实际格式解压整合包。
///
/// 格式由文件魔数判定而非扩展名：`infer_source_type` 已按扩展名把 `.zip`、
/// `.tar.gz`、`.tgz` 都归为归档，但用户提供的文件扩展名可能与内容不符，
/// 按内容分派才能避免用错误的解析器读取。
fn extract_archive(
    archive: &Path,
    destination: PathBuf,
) -> Result<(), sealantern_infra::archive::ArchiveError> {
    match detect_archive_format(archive)? {
        ArchiveFormat::Zip => extract_zip(archive, destination)?,
        ArchiveFormat::TarGz => extract_tar_gz(archive, destination)?,
        // 未来新增的格式：本调用点尚未实现解压，按不受支持处理。
        _ => {
            return Err(sealantern_infra::archive::ArchiveError::InvalidSource {
                path: archive.to_path_buf(),
                reason: "archive format is not supported by the modpack importer",
            });
        }
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::{Path, PathBuf};

    use sealantern_core::instance::{LocalLaunch, StartupMode};
    use sealantern_core::provisioning::ImportExistingServerRequest;
    use sealantern_feature::config::SettingsManager;
    use sealantern_feature::config::instance::apply_trust;

    use sealantern_contract::InstanceServiceError;

    use super::*;

    /// 以临时根目录装配服务：`settings.json` 落在根下，`instances/` 容器即
    /// `root/instances`——实例目录默认放进该容器（受管），无需附加目录登记。
    async fn test_service(root: &Path) -> CoreInstanceService {
        let manager = SettingsManager::load(root.join("settings.json"))
            .await
            .expect("load settings manager");
        CoreInstanceService::with_settings(CoreSettingsService::with_manager(manager))
    }

    /// 构造落位真实目录的实例规格：`directory`/`startup_target` 一致且位于
    /// `root/instances/{id}`（实例目录存在与否不影响创建——`sl.json` 写入会
    /// 自补父目录；但 `Instance::new` 校验要求启动目标在目录内）。
    fn sample_spec(root: &Path, id: &str) -> InstanceSpec {
        let dir = root.join("instances").join(id);
        InstanceSpec {
            id: InstanceId::new(id).expect("valid id"),
            name: format!("server-{id}"),
            aliases: Vec::new(),
            core_type: "paper".into(),
            core_version: "1.20.4".into(),
            game_version: "1.20.4".into(),
            required_java: None,
            directory: dir.clone(),
            port: 25565,
            max_memory_mib: 2048,
            min_memory_mib: 512,
            created_at_unix_secs: 0,
            last_started_at_unix_secs: None,
            server_metadata: None,
            launch: LocalLaunch {
                startup_mode: StartupMode::Jar,
                startup_target: Some(dir.join("server.jar")),
                custom_command: None,
                custom_executable: None,
                custom_arguments: Vec::new(),
                java_executable: None,
                jvm_arguments: Vec::new(),
            },
        }
    }

    #[test]
    fn java_release_metadata_is_read_without_running_the_executable() {
        let root = tempfile::tempdir().expect("temp dir");
        let home = root.path().join("jdk");
        let java = home
            .join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" });
        fs::create_dir_all(java.parent().unwrap()).expect("create bin directory");
        fs::write(&java, b"not an executable").expect("create inert java placeholder");
        fs::write(home.join("release"), "JAVA_VERSION=\"21.0.2\"\n").expect("write release file");

        assert_eq!(detect_java_major(&java), Some(21));
    }

    #[test]
    fn trust_draft_clears_fields_that_do_not_match_the_selected_startup_mode() {
        let root = tempfile::tempdir().expect("temp dir");
        let existing = sample_spec(root.path(), "mode-switch");
        let directory = existing.directory.clone();
        let document = InstanceDocument::try_from_instance(
            &Instance::new(existing).expect("valid source instance"),
        )
        .expect("document");

        let mut jar_draft = trust_draft_from_document(&document);
        jar_draft.startup_mode = "jar".into();
        jar_draft.startup_target = Some("server.jar".into());
        jar_draft.custom_command = Some("stale command".into());
        jar_draft.custom_arguments = vec!["--stale".into()];
        let jar_spec = apply_trust_draft(&jar_draft, &document, directory.clone())
            .expect("JAR draft should discard stale custom fields");
        assert!(jar_spec.launch.custom_command.is_none());
        assert!(jar_spec.launch.custom_arguments.is_empty());

        let mut custom_draft = trust_draft_from_document(&document);
        custom_draft.startup_mode = "custom".into();
        custom_draft.startup_target = Some("stale.jar".into());
        custom_draft.custom_command = Some("echo trusted".into());
        let custom_spec = apply_trust_draft(&custom_draft, &document, directory)
            .expect("custom draft should discard stale startup target");
        assert!(custom_spec.launch.startup_target.is_none());
    }

    #[tokio::test]
    async fn persists_reads_and_deletes_an_instance() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let created = service
            .create(sample_spec(root.path(), "a"))
            .await
            .expect("create");
        assert_eq!(created.name, "server-a");

        let listed = service.list().await.expect("list");
        assert_eq!(listed.len(), 1);

        let found = service.find(&created.id).await.expect("find");
        assert!(found.is_some());

        service
            .rename(&created.id, "renamed")
            .await
            .expect("rename");
        assert_eq!(service.list().await.expect("list")[0].name, "renamed");

        service.delete(&created.id).await.expect("delete");
        assert!(service.list().await.expect("list").is_empty());
    }

    #[tokio::test]
    async fn recreate_after_delete_adopts_the_kept_directory() {
        // 删除只登记忽略、保留目录与 sl.json；再次在同一目录创建应接管原身份。
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;
        let dir = root.path().join("instances").join("adopted");
        let mut spec = sample_spec(root.path(), "adopted");
        spec.directory = dir.clone();
        spec.launch.startup_target = Some(dir.join("server.jar"));
        spec.created_at_unix_secs = 1_700_000_000;

        let created = service.create(spec).await.expect("create");
        assert_eq!(created.directory, dir);

        // 自动任务存在目录里自己的文件中：接管不能丢掉它们
        let task_file = dir.join(".sealantern/automation/tasks/nightly.yaml");
        std::fs::create_dir_all(task_file.parent().unwrap()).expect("task dir");
        std::fs::write(&task_file, "version: 1\n").expect("task file");

        service.delete(&created.id).await.expect("delete");
        assert!(service.list().await.expect("list").is_empty());

        // 同一目录、另一份规格（新的随机 id、新的名称与内存）。
        let mut spec = sample_spec(root.path(), "fresh-id");
        spec.directory = dir.clone();
        spec.launch.startup_target = Some(dir.join("server.jar"));
        spec.name = "renamed".into();
        spec.max_memory_mib = 4096;
        let recreated = service.create(spec).await.expect("recreate should adopt");

        assert_eq!(recreated.id, created.id, "接管须沿用原 id");
        assert_eq!(recreated.name, "renamed");
        assert_eq!(recreated.max_memory_mib, 4096);
        assert_eq!(
            recreated.created_at_unix_secs, 1_700_000_000,
            "创建时间属于既有实例，不能被重创建改写"
        );

        let listed = service.list().await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);

        let store = DocumentStore::load(DocumentStore::path_for(&dir))
            .await
            .expect("reload document");
        assert_eq!(store.get().id, created.id);
        assert_eq!(std::fs::read_to_string(&task_file).expect("task file kept"), "version: 1\n");

        // 名单回到一致状态：信任、无 pending、无孤儿。
        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.trusted.len(), 1);
        assert!(discovery.pending.is_empty());
        assert!(discovery.orphan_trusted_ids.is_empty());
    }

    #[tokio::test]
    async fn create_rejects_an_unmarked_directory_instead_of_overwriting_it() {
        // 外来实例文档（合法 sl.json、从未登记信任）：创建不得接管。
        // 接管会把名称/内存/端口/启动配置全部换成新规格，用户无从撤销。
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;
        let dir = root.path().join("instances").join("foreign");

        let mut spec = sample_spec(root.path(), "foreign");
        spec.directory = dir.clone();
        spec.launch.startup_target = Some(dir.join("server.jar"));
        let created = service.create(spec).await.expect("create");

        // 撤销信任：文档保留、目录不在忽略名单 → Unmarked。
        service.untrust(&created.id).await.expect("untrust");
        let mut store = DocumentStore::load(DocumentStore::path_for(&dir))
            .await
            .expect("load document");
        store
            .update(|document| {
                document.name = "keep-this-name".into();
                Ok(true)
            })
            .await
            .expect("rename document");
        let before = store.get().clone();

        // 同目录、新规格再创建一次：应拒绝，而不是覆盖文档。
        let mut spec = sample_spec(root.path(), "fresh-id");
        spec.directory = dir.clone();
        spec.launch.startup_target = Some(dir.join("server.jar"));
        spec.name = "overwritten".into();
        spec.max_memory_mib = 4096;

        assert_eq!(service.create(spec).await, Err(InstanceServiceError::AlreadyExists));

        let after = DocumentStore::load(DocumentStore::path_for(&dir))
            .await
            .expect("reload document");
        assert_eq!(after.get(), &before, "Unmarked 目录不能被创建静默覆盖");
        assert_eq!(after.get().name, "keep-this-name");
        assert!(service.list().await.expect("list").is_empty());
        let discovery = service.discovery().await.expect("discovery");
        assert!(discovery.trusted.is_empty());
        assert_eq!(discovery.pending.len(), 1);
    }

    #[tokio::test]
    async fn create_still_rejects_a_trusted_id_on_an_ignored_directory() {
        // 目录被忽略、但文档 id 仍在信任名单（删除/忽略的中间态）：分类结果把
        // 目录当作 Ignored，但它是受管实例，不能借创建覆盖其配置。
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let created = service
            .create(sample_spec(root.path(), "kept-trust"))
            .await
            .expect("create");
        service
            .ignore_dir(&path_str(&created.directory))
            .await
            .expect("ignore dir only");

        let mut spec = sample_spec(root.path(), "intruder");
        spec.directory = created.directory.clone();
        spec.launch.startup_target = Some(created.directory.join("server.jar"));
        assert_eq!(
            service.create(spec).await,
            Err(InstanceServiceError::AlreadyExists),
            "文档 id 仍在信任名单时不接管"
        );
    }

    #[tokio::test]
    async fn create_still_rejects_a_managed_directory() {
        // 在管目录仍是真冲突，接管只针对未标记/已忽略条目。
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let created = service
            .create(sample_spec(root.path(), "managed"))
            .await
            .expect("create");

        let mut spec = sample_spec(root.path(), "intruder");
        spec.directory = created.directory.clone();
        spec.launch.startup_target = Some(created.directory.join("server.jar"));
        assert_eq!(
            service.create(spec).await,
            Err(InstanceServiceError::AlreadyExists),
            "在管目录必须拒绝，接管只针对未标记/已忽略条目"
        );
        assert_eq!(service.list().await.expect("list").len(), 1);
    }

    #[tokio::test]
    async fn rename_missing_instance_reports_not_found() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;
        let missing = InstanceId::new("missing").expect("valid id");
        let result = service.rename(&missing, "x").await;
        assert_eq!(result, Err(InstanceServiceError::InstanceNotFound));
    }

    #[tokio::test]
    async fn create_with_duplicate_id_reports_already_exists() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        service
            .create(sample_spec(root.path(), "dup"))
            .await
            .expect("first create");

        // 相同 ID 再次创建应被拒绝，而不是覆盖原实例。
        let result = service.create(sample_spec(root.path(), "dup")).await;
        assert_eq!(result, Err(InstanceServiceError::AlreadyExists));

        // 原实例未被覆盖。
        let listed = service.list().await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "server-dup");
    }

    #[tokio::test]
    async fn rename_with_blank_name_is_rejected() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;
        let created = service
            .create(sample_spec(root.path(), "a"))
            .await
            .expect("create");

        for blank in ["", "   "] {
            let result = service.rename(&created.id, blank).await;
            assert_eq!(result, Err(InstanceServiceError::InvalidInput));
        }

        // 原名称未被修改。
        let found = service.find(&created.id).await.expect("find");
        assert_eq!(found.expect("exists").name, "server-a");
    }

    #[tokio::test]
    async fn update_path_with_blank_path_is_rejected() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;
        let created = service
            .create(sample_spec(root.path(), "a"))
            .await
            .expect("create");

        let result = service.update_path(&created.id, "").await;
        assert_eq!(result, Err(InstanceServiceError::InvalidInput));

        // 原路径未被修改。
        let found = service.find(&created.id).await.expect("find");
        assert_eq!(found.expect("exists").directory, root.path().join("instances").join("a"));
    }

    /// 写一个最小可识别服务器 jar：含 `Main-Class` 清单即可被通用检测器识别为可启动 jar。
    fn write_test_jar(path: &Path, manifest: &str) {
        use zip::write::FileOptions;
        let file = File::create(path).expect("create test JAR");
        let mut archive = zip::ZipWriter::new(file);
        archive
            .start_file("META-INF/MANIFEST.MF", FileOptions::<()>::default())
            .expect("create manifest entry");
        archive
            .write_all(manifest.as_bytes())
            .expect("write manifest");
        archive.finish().expect("finish test JAR");
    }

    fn import_request(
        source_directory: PathBuf,
        jvm_arguments: Option<Vec<String>>,
    ) -> ImportExistingServerRequest {
        ImportExistingServerRequest {
            source_directory,
            name: None,
            port: None,
            max_memory_mib: None,
            min_memory_mib: None,
            java_executable: None,
            jvm_arguments,
            selected_launch_profile_id: None,
        }
    }

    #[tokio::test]
    async fn import_existing_server_applies_explicit_jvm_override() {
        let root = tempfile::tempdir().expect("temp dir");
        let source = root.path().join("demo-server");
        fs::create_dir_all(&source).expect("create source dir");
        write_test_jar(
            &source.join("server.jar"),
            "Manifest-Version: 1.0\r\nMain-Class: com.example.DemoServer\r\n\r\n",
        );

        let service = test_service(root.path()).await;

        let instance = service
            .import_existing_server(import_request(source, Some(vec!["-Xmx4G".to_string()])))
            .await
            .expect("import should succeed");

        // 用户显式 JVM 参数必须无条件覆盖检查识别所得（existing.rs:177-182 的覆盖语义）。
        assert_eq!(instance.launch.jvm_arguments, vec!["-Xmx4G".to_string()]);
    }

    #[tokio::test]
    async fn import_existing_server_rejects_unavailable_source() {
        let root = tempfile::tempdir().expect("temp dir");
        let missing = root.path().join("does-not-exist");

        let service = test_service(root.path()).await;

        let result = service
            .import_existing_server(import_request(missing, None))
            .await;

        assert!(matches!(result, Err(InstanceServiceError::SourceUnavailable)));
    }

    #[tokio::test]
    async fn import_existing_server_restores_ignored_instance() {
        // 「移除但保留目录」的实例（untrust + ignore）必须能经 import 恢复：
        // 去重只拦 Trusted，Ignored/Unmarked 目录走 unignore + trust 转正。
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let created = service
            .create(sample_spec(root.path(), "revive"))
            .await
            .expect("create");
        let dir = created.directory.clone();
        service.delete(&created.id).await.expect("delete");
        assert!(service.list().await.expect("list").is_empty());

        let restored = service
            .import_existing_server(import_request(dir, None))
            .await
            .expect("import should restore ignored instance");

        // 身份沿用原 sl.json 的 id，名单状态回到 trusted。
        assert_eq!(restored.id, created.id);
        let listed = service.list().await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.trusted.len(), 1);
        assert!(discovery.pending.is_empty());
        assert!(discovery.orphan_trusted_ids.is_empty());
    }

    #[tokio::test]
    async fn import_existing_server_rejects_trusted_source_directory() {
        // 已受信任的实例目录重复导入仍然被拒绝。
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let created = service
            .create(sample_spec(root.path(), "registered"))
            .await
            .expect("create");

        let result = service
            .import_existing_server(import_request(created.directory.clone(), None))
            .await;
        assert_eq!(result, Err(InstanceServiceError::SourceAlreadyImported));
    }

    /// 在指定目录写入一份合法的 `sl.json`（实例 id 固定为 `id`，目录/启动
    /// 目标按 `dir` 重写），供「目录已有建档」的导入/发现场景使用。
    async fn write_sl_json(dir: &Path, id: &str) {
        let mut spec = sample_spec(dir.parent().expect("parent"), id);
        spec.directory = dir.to_path_buf();
        spec.launch.startup_target = Some(dir.join("server.jar"));
        let instance = Instance::new(spec).expect("valid instance");
        let document = InstanceDocument::try_from_instance(&instance).expect("document");
        DocumentStore::create(DocumentStore::path_for(dir), document)
            .await
            .expect("write sl.json");
    }

    /// 读回 `settings.json` 的注册表分区。
    async fn settings_registry(root: &Path) -> InstanceRegistrySection {
        let text = tokio::fs::read_to_string(root.join("settings.json"))
            .await
            .expect("read settings.json");
        let settings: sealantern_contract::settings::AppSettings =
            serde_json::from_str(&text).expect("parse settings.json");
        settings.registry
    }

    /// 把测试目录转成命令参数用的字符串。
    ///
    /// 断言为 UTF-8 而非 `to_string_lossy`：后者会把非 UTF-8 分量静默替换成
    /// `U+FFFD`，让参数指向另一个路径，测试即使服务正确也会失败且难以定位。
    fn path_str(path: &Path) -> String {
        path.to_str()
            .expect("test directory path must be valid UTF-8")
            .to_string()
    }

    /// 读回 `sl.json` 里实际持久化的实例 id。
    ///
    /// 断言返回值只说明命令「声称成功」；这里直接查盘，保证重新分配真的落盘。
    async fn stored_id(dir: &Path) -> String {
        let store = DocumentStore::load(DocumentStore::path_for(dir))
            .await
            .expect("sl.json should load");
        store.get().id.as_str().to_string()
    }

    #[tokio::test]
    async fn trust_then_untrust_round_trip() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("alpha");
        write_sl_json(&dir, "alpha").await;
        let service = test_service(root.path()).await;
        let id = InstanceId::new("alpha").expect("valid id");

        // 初始：身份有效但未登记 → 待处理。
        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.pending.len(), 1);
        assert_eq!(discovery.pending[0].instance_id, "alpha");

        // 信任 → 转入已管理。
        service
            .trust(TrustRequest::without_changes(id.as_str()))
            .await
            .expect("trust");
        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.trusted.len(), 1);
        assert!(discovery.pending.is_empty());

        // 撤销 → 回到待处理（目录仍有效、不在忽略名单）。
        service.untrust(&id).await.expect("untrust");
        let discovery = service.discovery().await.expect("discovery");
        assert!(discovery.trusted.is_empty());
        assert_eq!(discovery.pending.len(), 1);
    }

    #[tokio::test]
    async fn inspect_trust_reports_a_missing_startup_target() {
        // 配置里写了 server.jar，但目录里没有该文件：预检要能指出来。
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("delta");
        write_sl_json(&dir, "delta").await;
        let service = test_service(root.path()).await;
        let id = InstanceId::new("delta").expect("valid id");

        let inspection = service.inspect_trust(&id).await.expect("inspect");
        assert_eq!(inspection.id, "delta");
        assert_eq!(inspection.directory, dir);
        assert_eq!(inspection.draft.name, "server-delta");
        assert!(
            inspection
                .issues
                .iter()
                .any(|issue| issue.code == TrustIssueCode::StartupTargetMissing),
            "missing server.jar must be reported: {:?}",
            inspection.issues
        );
        // 目标缺失属于警告：用户知情后仍可信任。
        assert!(!inspection.has_blocking_issue());
    }

    #[tokio::test]
    async fn inspect_trust_does_not_write_any_state() {
        // 预检必须完全只读：文档与名单都不能变。
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("epsilon");
        write_sl_json(&dir, "epsilon").await;
        let service = test_service(root.path()).await;
        let id = InstanceId::new("epsilon").expect("valid id");

        let before = tokio::fs::read(DocumentStore::path_for(&dir))
            .await
            .expect("read sl.json");
        service.inspect_trust(&id).await.expect("inspect");
        let after = tokio::fs::read(DocumentStore::path_for(&dir))
            .await
            .expect("read sl.json");
        assert_eq!(before, after, "inspection must not touch sl.json");

        let discovery = service.discovery().await.expect("discovery");
        assert!(discovery.trusted.is_empty());
        assert_eq!(discovery.pending.len(), 1);
    }

    #[tokio::test]
    async fn inspect_trust_reports_unknown_instance() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;
        let ghost = InstanceId::new("ghost").expect("valid id");

        assert_eq!(
            service.inspect_trust(&ghost).await,
            Err(InstanceServiceError::InstanceNotFound)
        );
    }

    #[tokio::test]
    async fn trust_with_a_draft_persists_the_corrected_config() {
        // 用户在确认表单里改了名称、内存与端口：信任后这些要落盘，
        // 而身份字段（id / 目录 / 创建时间）与运行期字段必须保留。
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("zeta");
        write_sl_json(&dir, "zeta").await;

        // 造一个运行期写入的时间戳，确认信任不会把它冲掉。
        let mut store = DocumentStore::load(DocumentStore::path_for(&dir))
            .await
            .expect("load document");
        store
            .update(|document| {
                document.created_at_unix_secs = Some(1_700_000_000);
                Ok(true)
            })
            .await
            .expect("seed runtime fields");

        let service = test_service(root.path()).await;
        let id = InstanceId::new("zeta").expect("valid id");
        let mut draft = service.inspect_trust(&id).await.expect("inspect").draft;
        draft.name = "renamed-by-trust".into();
        draft.max_memory_mib = 8192;
        draft.min_memory_mib = 2048;
        draft.port = 25566;

        service
            .trust(TrustRequest { id: "zeta".into(), apply: Some(draft) })
            .await
            .expect("trust with draft");

        let stored = DocumentStore::load(DocumentStore::path_for(&dir))
            .await
            .expect("reload document");
        let document = stored.get();
        assert_eq!(document.name, "renamed-by-trust");
        assert_eq!(document.startup.memory_mib.max, 8192);
        assert_eq!(document.startup.memory_mib.min, 2048);
        assert_eq!(document.startup.port, 25566);
        // 身份与运行期字段保持原样。
        assert_eq!(document.id.as_str(), "zeta");
        assert_eq!(document.created_at_unix_secs, Some(1_700_000_000));

        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.trusted.len(), 1);
        assert_eq!(discovery.trusted[0].name, "renamed-by-trust");
    }

    #[tokio::test]
    async fn trust_without_a_draft_keeps_the_document_unchanged() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("eta");
        write_sl_json(&dir, "eta").await;
        let service = test_service(root.path()).await;

        let before = tokio::fs::read(DocumentStore::path_for(&dir))
            .await
            .expect("read sl.json");
        service
            .trust(TrustRequest::without_changes("eta"))
            .await
            .expect("trust");
        let after = tokio::fs::read(DocumentStore::path_for(&dir))
            .await
            .expect("read sl.json");
        assert_eq!(before, after, "trust without apply must not rewrite sl.json");
    }

    #[tokio::test]
    async fn trust_rejects_a_draft_with_an_invalid_memory_range() {
        // 后端必须独立拒绝非法配置：前端表单只是便利。
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("theta");
        write_sl_json(&dir, "theta").await;
        let service = test_service(root.path()).await;
        let id = InstanceId::new("theta").expect("valid id");

        let mut draft = service.inspect_trust(&id).await.expect("inspect").draft;
        draft.min_memory_mib = 4096;
        draft.max_memory_mib = 1024;

        assert_eq!(
            service
                .trust(TrustRequest { id: "theta".into(), apply: Some(draft) })
                .await,
            Err(InstanceServiceError::InvalidInput)
        );

        // 文档与名单都不能留下半成品。
        let discovery = service.discovery().await.expect("discovery");
        assert!(discovery.trusted.is_empty());
        assert_eq!(discovery.pending.len(), 1);
    }

    #[tokio::test]
    async fn trust_with_warnings_records_unverified_trust() {
        // 目录里没有 server.jar：信任仍然允许（警告级），但要在注册表里
        // 留下「没通过预检」的记录，界面才知道该实例需要关注。
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("iota");
        write_sl_json(&dir, "iota").await;
        let service = test_service(root.path()).await;

        service
            .trust(TrustRequest::without_changes("iota"))
            .await
            .expect("trust with warning");

        let registry = settings_registry(root.path()).await;
        let record = registry
            .unverified_trust
            .iter()
            .find(|entry| entry.id == "iota")
            .expect("warning must be recorded");
        assert!(
            record
                .issues
                .contains(&TrustIssueCode::StartupTargetMissing)
        );
        assert!(record.trusted_at_unix_secs > 0);
    }

    #[tokio::test]
    async fn trust_without_warnings_clears_the_unverified_record() {
        // 第一次带警告信任；补上真实 jar 后再信任，记录应被清除。
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("kappa");
        write_sl_json(&dir, "kappa").await;
        let service = test_service(root.path()).await;
        let id = InstanceId::new("kappa").expect("valid id");

        service
            .trust(TrustRequest::without_changes("kappa"))
            .await
            .expect("trust with warning");
        assert!(
            !settings_registry(root.path())
                .await
                .unverified_trust
                .is_empty(),
            "first trust should leave a record"
        );

        write_test_jar(
            &dir.join("server.jar"),
            "Manifest-Version: 1.0\r\nMain-Class: com.example.DemoServer\r\n\r\n",
        );
        let draft = service.inspect_trust(&id).await.expect("inspect").draft;
        service
            .trust(TrustRequest { id: "kappa".into(), apply: Some(draft) })
            .await
            .expect("trust after fixing the target");

        let registry = settings_registry(root.path()).await;
        assert!(
            registry.unverified_trust.is_empty(),
            "a clean trust must clear the unverified record"
        );
    }

    #[tokio::test]
    async fn untrust_clears_the_unverified_record() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("lambda");
        write_sl_json(&dir, "lambda").await;
        let service = test_service(root.path()).await;
        let id = InstanceId::new("lambda").expect("valid id");

        service
            .trust(TrustRequest::without_changes("lambda"))
            .await
            .expect("trust with warning");
        assert!(
            !settings_registry(root.path())
                .await
                .unverified_trust
                .is_empty()
        );

        service.untrust(&id).await.expect("untrust");
        assert!(
            settings_registry(root.path())
                .await
                .unverified_trust
                .is_empty(),
            "untrust must clear the unverified record"
        );
    }

    #[tokio::test]
    async fn ignoring_a_pending_dir_removes_the_hint_and_unignore_restores_it() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("beta");
        write_sl_json(&dir, "beta").await;
        let service = test_service(root.path()).await;
        let path = path_str(&dir);

        // 忽略 → 不再提示（忽略优先于「待处理」）。
        service.ignore_dir(&path).await.expect("ignore");
        let discovery = service.discovery().await.expect("discovery");
        assert!(discovery.pending.is_empty());
        assert!(discovery.trusted.is_empty());

        // 解除忽略 → 提示恢复。
        service.unignore_dir(&path).await.expect("unignore");
        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.pending.len(), 1);
    }

    #[tokio::test]
    async fn trusting_an_unknown_instance_reports_not_found() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;
        let ghost = InstanceId::new("ghost").expect("valid id");

        assert_eq!(
            service
                .trust(TrustRequest::without_changes(ghost.as_str()))
                .await,
            Err(InstanceServiceError::InstanceNotFound)
        );
    }

    #[tokio::test]
    async fn ignoring_a_blank_path_is_rejected() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        assert_eq!(service.ignore_dir("   ").await, Err(InstanceServiceError::InvalidInput));
        assert_eq!(service.unignore_dir("").await, Err(InstanceServiceError::InvalidInput));
    }

    #[tokio::test]
    async fn trusting_an_ignored_instance_promotes_it() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("gamma");
        write_sl_json(&dir, "gamma").await;
        let service = test_service(root.path()).await;
        let id = InstanceId::new("gamma").expect("valid id");
        let path = path_str(&dir);

        service.ignore_dir(&path).await.expect("ignore");
        let discovery = service.discovery().await.expect("discovery");
        assert!(discovery.pending.is_empty());

        // 显式信任即用户处置：解除忽略 + 登记信任。
        service
            .trust(TrustRequest::without_changes(id.as_str()))
            .await
            .expect("trust promotes ignored dir");
        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.trusted.len(), 1);
        assert!(discovery.pending.is_empty());
    }

    #[tokio::test]
    async fn reassign_id_resolves_a_duplicate_group_by_directory() {
        // 两个受管目录携带同一 id：发现层整组移出 instances 并报 DuplicateId，
        // 按 id 的命令都够不着它们。按目录改掉其中一个的 id 后，重复消失、
        // 被改者落回 pending（其新 id 未登记），保留原 id 者继承信任。
        let root = tempfile::tempdir().expect("temp dir");
        let dir_a = root.path().join("instances").join("dup-a");
        let dir_b = root.path().join("instances").join("dup-b");
        write_sl_json(&dir_a, "same-id").await;
        write_sl_json(&dir_b, "same-id").await;

        let service = test_service(root.path()).await;

        // 前置：重复组不可达——按 id 信任失败。
        let dup_id = InstanceId::new("same-id").expect("valid id");
        assert_eq!(
            service
                .trust(TrustRequest::without_changes(dup_id.as_str()))
                .await,
            Err(InstanceServiceError::InstanceNotFound)
        );

        // 按目录改 id（自动生成）→ 重复消失。
        service
            .reassign_id(&path_str(&dir_b), None)
            .await
            .expect("reassign should succeed");

        let discovery = service.discovery().await.expect("discovery");
        // 不再有 duplicate 问题；两个实例都回到可达集合。
        assert!(
            !discovery
                .problems
                .iter()
                .any(|e| e.problem.kind == DiscoveryProblemKind::DuplicateId)
        );
        let total = discovery.trusted.len() + discovery.pending.len();
        assert_eq!(total, 2, "both instances should become reachable");

        // 按目录定向：只有请求的 dir_b 换了 id，dir_a 必须原样保留。
        let id_a = stored_id(&dir_a).await;
        let id_b = stored_id(&dir_b).await;
        assert_eq!(id_a, "same-id", "the untouched member must keep the original id");
        assert_ne!(id_b, "same-id", "the requested directory must get a new id");
        assert_ne!(id_a, id_b, "the two directories must no longer share an id");
    }

    #[tokio::test]
    async fn reassign_id_is_idempotent_and_rejects_conflicts() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("alpha");
        write_sl_json(&dir, "alpha").await;
        let service = test_service(root.path()).await;
        let path = path_str(&dir);

        // 改成一个未被占用的显式 id。
        service
            .reassign_id(&path, Some("alpha-2"))
            .await
            .expect("reassign to explicit id");
        // 返回值只说明命令声称成功；直接查盘确认新 id 真的持久化了。
        assert_eq!(stored_id(&dir).await, "alpha-2", "the new id must be persisted");

        // 幂等：同一目标再改一次不报错。
        service
            .reassign_id(&path, Some("alpha-2"))
            .await
            .expect("reassign should be idempotent");
        assert_eq!(stored_id(&dir).await, "alpha-2", "idempotent call must not change id");

        // 冲突：改成另一个已存在实例的 id 被拒绝。
        let other_dir = root.path().join("instances").join("beta");
        write_sl_json(&other_dir, "beta").await;
        service
            .trust(TrustRequest::without_changes("beta"))
            .await
            .expect("trust beta");

        assert_eq!(
            service.reassign_id(&path, Some("beta")).await,
            Err(InstanceServiceError::AlreadyExists)
        );

        // 空目录路径被拒绝。
        assert_eq!(service.reassign_id("  ", None).await, Err(InstanceServiceError::InvalidInput));
    }

    #[tokio::test]
    async fn reassign_id_rejects_orphan_trusted_ids() {
        // 信任名单里的孤儿 id（无 live 实例）必须被拒绝：否则新实例会凭这条
        // 遗留记录被 `classify` 直接标成 Trusted，继承不该继承的信任。
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("instances").join("alpha");
        write_sl_json(&dir, "alpha").await;
        let service = test_service(root.path()).await;

        // 直接向注册表写入一个孤儿 id（等价于实例目录被外部删除后残留）。
        service
            .registry_access
            .update(|_, registry| Ok(apply_trust(registry, "orphan-id")))
            .await
            .expect("trust orphan");

        assert_eq!(
            service
                .reassign_id(&path_str(&dir), Some("orphan-id"))
                .await,
            Err(InstanceServiceError::AlreadyExists)
        );
        // 原 id 未被改动。
        assert_eq!(stored_id(&dir).await, "alpha");
    }

    #[tokio::test]
    async fn reassign_id_rejects_directories_outside_the_known_set() {
        // 目标必须属于已发现实例或问题条目涉及的目录；任意路径即便含合法
        // `sl.json` 也不得被改写（否则可改写无关实例文档）。
        let root = tempfile::tempdir().expect("temp dir");
        let known = root.path().join("instances").join("alpha");
        write_sl_json(&known, "alpha").await;
        let service = test_service(root.path()).await;

        // 一个合法但不在已知集合内的目录。
        let outsider = root.path().join("elsewhere").join("beta");
        write_sl_json(&outsider, "beta").await;

        assert_eq!(
            service.reassign_id(&path_str(&outsider), None).await,
            Err(InstanceServiceError::InstanceNotFound)
        );
        assert_eq!(stored_id(&outsider).await, "beta", "outsider must stay untouched");
    }

    #[tokio::test]
    async fn import_existing_server_rejects_duplicate_id_after_first_import() {
        // 两个未登记目录携带同一实例 id：前者导入转正后，后者按 id 冲突拒绝。
        // 去重只拦 Trusted——第二个目录的探查结果与首个实例同 id、不同目录，
        // 命中 AlreadyExists（而不是被静默并入受管实例）。
        let root = tempfile::tempdir().expect("temp dir");
        let dir_a = root.path().join("external-a");
        let dir_b = root.path().join("external-b");
        write_sl_json(&dir_a, "dup-ext").await;
        write_sl_json(&dir_b, "dup-ext").await;

        let service = test_service(root.path()).await;

        service
            .import_existing_server(import_request(dir_a, None))
            .await
            .expect("first import should succeed");

        let result = service
            .import_existing_server(import_request(dir_b, None))
            .await;
        assert_eq!(result, Err(InstanceServiceError::AlreadyExists));
    }

    #[tokio::test]
    async fn discovery_reports_duplicate_id_for_untrusted_dirs() {
        // 同一实例 id 出现在 managed 容器下的两个目录（均未登记信任）：发现层
        // 将整组目录移出 instances 并归入 problems——trusted/pending 都不含
        // 冲突成员，orphan 名单也不应有（无人登记过该 id）。
        let root = tempfile::tempdir().expect("temp dir");
        let dir_a = root.path().join("instances").join("dup-a");
        let dir_b = root.path().join("instances").join("dup-b");
        write_sl_json(&dir_a, "dup-managed").await;
        write_sl_json(&dir_b, "dup-managed").await;

        let service = test_service(root.path()).await;

        let discovery = service.discovery().await.expect("discovery");
        assert!(discovery.trusted.is_empty());
        assert!(discovery.pending.is_empty());
        assert!(discovery.orphan_trusted_ids.is_empty());
        let problem = discovery
            .problems
            .iter()
            .find(|entry| entry.problem.kind == DiscoveryProblemKind::DuplicateId)
            .expect("duplicate id problem should be reported");
        assert_eq!(problem.problem.id.as_deref(), Some("dup-managed"));
        assert_eq!(problem.problem.dirs.len(), 2);
        assert!(problem.problem.dirs.contains(&dir_a));
        assert!(problem.problem.dirs.contains(&dir_b));
    }

    #[tokio::test]
    async fn discovery_reports_and_clears_orphan_trusted_ids() {
        // 孤儿信任记录链路：登记了信任但磁盘上没有对应实例的 id 出现在
        // discovery 视图的 orphan_trusted_ids；撤销登记后不再报告（孤儿
        // 只报告不自动清理，清除动作由调用方决定——这里模拟用户处置）。
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        // 直接登记一个不存在的实例 id（等价于实例目录被外部删除后残留）。
        service
            .registry_access
            .update(|_, registry| Ok(apply_trust(registry, "gone-instance")))
            .await
            .expect("trust should succeed");

        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.orphan_trusted_ids, vec!["gone-instance".to_string()]);

        // 处置：撤销信任后孤儿报告清空。
        service
            .registry_access
            .update(|_, registry| Ok(apply_untrust(registry, "gone-instance")))
            .await
            .expect("untrust should succeed");

        let discovery = service.discovery().await.expect("discovery");
        assert!(discovery.orphan_trusted_ids.is_empty());
    }

    #[tokio::test]
    async fn import_modpack_from_folder_registers_instance() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let source = root.path().join("modpack-source");
        std::fs::create_dir_all(&source).expect("create source dir");
        std::fs::write(source.join("server.jar"), b"fake jar").expect("write jar");

        let request = ImportModpackRequest {
            name: "整合包测试".into(),
            modpack_path: source.clone(),
            java_path: PathBuf::from("java"),
            max_memory: 2048,
            min_memory: 1024,
            port: 25565,
            startup_mode: "jar".into(),
            startup_file_path: Some(PathBuf::from("server.jar")),
            core_type: Some("paper".into()),
            mc_version: Some("1.20.4".into()),
            custom_command: None,
            // 文件夹来源直接引用源目录，run_path 不参与；空路径走缺省分支。
            run_path: PathBuf::new(),
        };

        let instance = service
            .import_modpack(request)
            .await
            .expect("import modpack should succeed");
        assert_eq!(instance.name, "整合包测试");
        assert_eq!(instance.game_version, "1.20.4");
        // 文件夹来源直接引用原目录，不复制文件。
        assert_eq!(instance.directory, source);
    }

    #[tokio::test]
    async fn import_modpack_from_folder_recreates_a_removed_instance() {
        // 复现：导入文件夹 → 删除服务器 → 用同一文件夹再导入，应接管旧目录。
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let source = root.path().join("modpack-source");
        std::fs::create_dir_all(&source).expect("create source dir");
        std::fs::write(source.join("server.jar"), b"fake jar").expect("write jar");

        let request = ImportModpackRequest {
            name: "重复导入".into(),
            modpack_path: source.clone(),
            java_path: PathBuf::from("java"),
            max_memory: 2048,
            min_memory: 1024,
            port: 25565,
            startup_mode: "jar".into(),
            startup_file_path: Some(PathBuf::from("server.jar")),
            core_type: Some("paper".into()),
            mc_version: Some("1.20.4".into()),
            custom_command: None,
            run_path: PathBuf::new(),
        };

        let created = service
            .import_modpack(request.clone())
            .await
            .expect("first import should succeed");
        service.delete(&created.id).await.expect("delete");
        assert!(service.list().await.expect("list").is_empty());

        let recreated = service
            .import_modpack(request)
            .await
            .expect("re-import should adopt the kept directory");

        assert_eq!(recreated.id, created.id, "接管须沿用原 id");
        assert_eq!(recreated.directory, source);
        assert_eq!(service.list().await.expect("list").len(), 1);
        let discovery = service.discovery().await.expect("discovery");
        assert_eq!(discovery.trusted.len(), 1);
        assert!(discovery.pending.is_empty());
        assert!(discovery.orphan_trusted_ids.is_empty());
    }

    /// 用 infra 的写入侧构造一个含 `server.jar` 的整合包归档。
    fn write_test_modpack(destination: &Path, format: ArchiveFormat) {
        let staging = destination
            .parent()
            .expect("archive has a parent")
            .join(format!("staging-{}", format.extension().replace('.', "-")));
        fs::create_dir_all(&staging).expect("create staging dir");
        fs::write(staging.join("server.jar"), b"fake jar").expect("write jar");
        match format {
            ArchiveFormat::Zip => {
                sealantern_infra::archive::create_zip(&staging, destination).expect("create zip");
            }
            ArchiveFormat::TarGz => {
                sealantern_infra::archive::create_tar_gz(&staging, destination)
                    .expect("create tar.gz");
            }
            // 测试只覆盖当前两种格式。
            _ => panic!("unexpected archive format in test helper"),
        }
        fs::remove_dir_all(&staging).expect("remove staging dir");
    }

    /// 归档来源的导入应把内容解压到运行目录，且格式按内容而非扩展名判定。
    async fn assert_modpack_archive_import(label: &str, filename: &str, format: ArchiveFormat) {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let archive = root.path().join(filename);
        write_test_modpack(&archive, format);
        let run_path = root.path().join("run");

        let request = ImportModpackRequest {
            name: format!("整合包-{label}"),
            modpack_path: archive,
            java_path: PathBuf::from("java"),
            max_memory: 2048,
            min_memory: 1024,
            port: 25565,
            startup_mode: "jar".into(),
            startup_file_path: Some(PathBuf::from("server.jar")),
            core_type: Some("paper".into()),
            mc_version: Some("1.20.4".into()),
            custom_command: None,
            run_path,
        };

        let instance = service
            .import_modpack(request)
            .await
            .expect("import modpack should succeed");
        assert_eq!(
            fs::read(instance.directory.join("server.jar")).expect("extracted jar"),
            b"fake jar"
        );
    }

    #[tokio::test]
    async fn import_modpack_from_zip_extracts_contents() {
        assert_modpack_archive_import("zip", "modpack.zip", ArchiveFormat::Zip).await;
    }

    #[tokio::test]
    async fn import_modpack_from_tar_gz_extracts_contents() {
        assert_modpack_archive_import("tar-gz", "modpack.tar.gz", ArchiveFormat::TarGz).await;
    }

    #[tokio::test]
    async fn import_modpack_detects_format_from_content_not_extension() {
        // 扩展名声称是 ZIP，内容实际是 tar.gz：分派须按内容进行。
        assert_modpack_archive_import("mislabeled", "modpack.zip", ArchiveFormat::TarGz).await;
    }

    #[tokio::test]
    async fn import_modpack_places_instance_below_run_path() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = test_service(root.path()).await;

        let archive = root.path().join("modpack.zip");
        write_test_modpack(&archive, ArchiveFormat::Zip);
        let run_path = root.path().join("run");

        let request = ImportModpackRequest {
            name: "整合包-派生目录".into(),
            modpack_path: archive,
            java_path: PathBuf::from("java"),
            max_memory: 2048,
            min_memory: 1024,
            port: 25565,
            startup_mode: "jar".into(),
            startup_file_path: Some(PathBuf::from("server.jar")),
            core_type: Some("paper".into()),
            mc_version: Some("1.20.4".into()),
            custom_command: None,
            run_path: run_path.clone(),
        };

        let instance = service
            .import_modpack(request)
            .await
            .expect("import modpack");

        // 实例必须落在 run_path 的子目录里，而不是把服务器文件直接铺在 run_path。
        assert_eq!(instance.directory.parent(), Some(run_path.as_path()));
        assert_eq!(
            fs::read(instance.directory.join("server.jar")).expect("extracted jar"),
            b"fake jar"
        );
        assert!(!run_path.join("server.jar").exists());
    }

    #[test]
    fn derive_instance_directory_appends_uuid_segment() {
        let derived = derive_instance_directory(Path::new("/servers/root")).expect("derive");

        assert_eq!(derived.parent(), Some(Path::new("/servers/root")));
        let name = derived
            .file_name()
            .and_then(|n| n.to_str())
            .expect("dir name");
        assert_eq!(name.len(), INSTANCE_DIRECTORY_NAME_LEN);
        assert!(name.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn derive_instance_directory_reuses_existing_instance_directory() {
        // 幂等：末级已是实例目录标识时不得再嵌套一层。
        for name in [
            "0123456789abcdef0123456789abcd",       // 30 位
            "0123456789abcdef0123456789abcdef",     // 32 位
            "01234567-89ab-cdef-0123-456789abcdef", // 36 位
        ] {
            let path = Path::new("/servers").join(name);
            assert_eq!(derive_instance_directory(&path).expect("derive"), path);
        }
    }

    #[test]
    fn derive_instance_directory_rejects_empty_path() {
        assert!(matches!(
            derive_instance_directory(Path::new("")),
            Err(InstanceError::InvalidInput)
        ));
    }
}
