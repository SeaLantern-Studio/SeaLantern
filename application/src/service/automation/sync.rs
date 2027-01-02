//! 任务文件：扫描、读入内存（同步、重读）、改写任务文件，以及读文件时用到的检查。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationFileProblem, AutomationTrigger, RunError, RunMessage,
};
use sealantern_feature::config::instance::DocumentStore;
use sealantern_feature::server::automation::task_store::{self, TaskFile};
use sealantern_feature::server::automation::{
    AutomationTaskEntry, FileProblem, ONCE_PASSED, TASK_TOO_LARGE, check_draft, normalize_draft,
    store,
};
use sealantern_feature::server::{instance_database_exists, open_instance_database};

use super::{
    AutomationHost, CoreAutomationService, Slot, SlotFile, TARGET, TaskKey, catch_up_changed,
    save_error, seen_of, storage_error,
};

impl<H: AutomationHost> CoreAutomationService<H> {
    /// 受信任实例的目录和编号。
    pub(super) async fn instance_dirs(
        &self,
    ) -> Result<Vec<(String, PathBuf)>, AutomationServiceError> {
        let dirs = self
            .instance
            .trusted_instance_dirs()
            .await
            .map_err(storage_error)?;
        let mut result = Vec::new();
        for dir in dirs {
            match DocumentStore::load(DocumentStore::path_for(&dir)).await {
                Ok(store) => result.push((store.get().id.as_str().to_owned(), dir)),
                Err(error) => tracing::warn!(
                    target: TARGET,
                    dir = %dir.display(),
                    error = %error,
                    "skipping instance whose document could not be loaded"
                ),
            }
        }
        Ok(result)
    }

    /// 把一个服务器的任务文件同步进内存，保留运行状态。
    pub(super) async fn sync_server(
        &self,
        server_id: &str,
        dir: &Path,
    ) -> Result<(), AutomationServiceError> {
        let _sync = self.sync_lock.lock().await;
        self.sync_server_locked(server_id, dir).await
    }

    /// [`Self::sync_server`]，调用方已经拿着 `sync_lock`。
    pub(super) async fn sync_server_locked(
        &self,
        server_id: &str,
        dir: &Path,
    ) -> Result<(), AutomationServiceError> {
        let fingerprint = task_store::fingerprint(dir).await;
        let first_time = !self
            .runtime
            .lock()
            .await
            .fingerprints
            .contains_key(server_id);
        if first_time && instance_database_exists(dir) {
            // 软件启动后才读到的服务器（后来导入、信任的）：上次没跑完的记录也标成中断
            self.interrupt_stale_runs(server_id, dir).await;
        }
        // 上次删除到一半软件退出了：暂放的文件先放回去（拿着 `sync_lock`，不会碰到正在删的）；
        // 放不回去的留着，列成文件问题
        let left_over = task_store::recover_removals(dir).await;
        let files = task_store::scan(dir).await.map_err(storage_error)?;
        let now = Utc::now();
        let mut loaded = load_files(server_id, files, now);
        loaded
            .problems
            .extend(left_over.into_iter().map(left_over_problem));
        // 还没读进内存的任务要先读它的历史（处理进度、上次看到的启停）。读不出来时先不读进来，
        // 下次重读时再试：当成没有历史会从现在算起，把错过的、排着队的都丢掉
        let fresh: Vec<String> = {
            let runtime = self.runtime.lock().await;
            loaded
                .good
                .iter()
                .map(|(entry, _)| entry.id.clone())
                .filter(|id| {
                    !runtime
                        .tasks
                        .contains_key(&TaskKey::new(server_id, id.clone()))
                })
                .collect()
        };
        let seen = self.seen_limits(dir).await;
        let (mut checked, mut unreadable) = self.saved_checkpoints(dir, &loaded.good, &fresh).await;
        // 软件上次看到的启用状态和总执行次数（见 `store::SeenLimits`）
        let seen = seen.unwrap_or_else(|| {
            unreadable.extend(fresh.iter().cloned());
            HashMap::new()
        });
        if !unreadable.is_empty() {
            tracing::warn!(target: TARGET, server_id, tasks = ?unreadable, "could not read saved progress; these tasks are loaded on the next reload");
            loaded
                .good
                .retain(|(entry, _)| !unreadable.contains(&entry.id));
        }
        let entries: Vec<AutomationTaskEntry> =
            loaded.good.iter().map(|(entry, _)| entry.clone()).collect();
        // 要重新计数的（停用改成启用、改了总执行次数）：在内存里的和内存里的比；不在的（软件刚
        // 打开、文件刚放回来）和数据库里记的比，只是文件移走又放回来、启停没变的不清零。
        // 拿着这些任务的计数顺序锁，先清数据库，下面改内存时再清零（见 `RunCounter`）。
        // 拿着 `sync_lock`，这期间别的地方不会改内存里的任务定义
        let recount: HashSet<String> = {
            let runtime = self.runtime.lock().await;
            entries
                .iter()
                .filter(|entry| {
                    let now = seen_of(entry);
                    match runtime
                        .tasks
                        .get(&TaskKey::new(server_id, entry.id.clone()))
                    {
                        Some(slot) => seen_of(&slot.entry).recount_for(now),
                        None => seen.get(&entry.id).is_some_and(|was| was.recount_for(now)),
                    }
                })
                .map(|entry| entry.id.clone())
                .collect()
        };
        let mut serials = Vec::new();
        for task_id in &recount {
            let counter = self.run_counter(&TaskKey::new(server_id, task_id.clone()));
            serials.push(counter.serial.clone().lock_owned().await);
        }
        // 没有数据库时还没有计数，不用清
        if !recount.is_empty() && instance_database_exists(dir) {
            match self.database(dir).await {
                Ok(database) => {
                    for entry in entries.iter().filter(|entry| recount.contains(&entry.id)) {
                        if let Err(error) =
                            store::record_seen(&database, &entry.id, seen_of(entry), true).await
                        {
                            tracing::warn!(target: TARGET, task_id = entry.id, error = %error, "failed to reset the run count");
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(target: TARGET, server_id, error = %error, "failed to reset run counts");
                }
            }
        }
        let mut vanished = Vec::new();
        let mut appeared = Vec::new();
        let mut broken = Vec::new();
        let files_changed;
        {
            let mut runtime = self.runtime.lock().await;
            let runtime = &mut *runtime;
            let good: HashSet<String> = entries.iter().map(|entry| entry.id.clone()).collect();
            runtime.tasks.retain(|key, slot| {
                if key.server_id != server_id || good.contains(&key.task_id) {
                    return true;
                }
                if loaded.known_ids.contains(&key.task_id) {
                    // 文件写坏了：和停用一样，正在执行的那次跑完，排队的移出；不再触发
                    if slot.is_busy() {
                        slot.stop_triggers();
                        return true;
                    }
                    // 和停用一样：修好后从那时算起，写坏期间的时间点不算错过
                    broken.push(key.task_id.clone());
                    return false;
                }
                // 文件没了（手删、恢复了旧备份）：没在执行就移出内存，记录标成已删除。
                // 正在执行的和文件写坏一样：这次跑完，排队的移出，不再触发；跑完后下一次读文件时移出
                if slot.is_busy() {
                    slot.stop_triggers();
                    return true;
                }
                vanished.push(key.task_id.clone());
                false
            });
            for (entry, file) in loaded.good {
                let key = TaskKey::new(server_id, entry.id.clone());
                match runtime.tasks.get_mut(&key) {
                    Some(slot) => {
                        // 和定时无关的修改（改名、改动作）不重算下次时间，免得刚好到点时漏掉一次
                        let timing_changed = slot.entry.trigger != entry.trigger
                            || slot.entry.enabled != entry.enabled
                            || slot.broken;
                        // 在文件里改启用、总执行次数，和在软件里改一样：停用时排队的移出，
                        // 重新启用或改了次数就重新计数（否则用完次数自动停用的任务手动改回
                        // 启用后，所有触发都被悄悄忽略）
                        // （用完次数自动停用时内存里已经是停用，不算这种变化，排队的照样执行）
                        if slot.entry.enabled && !entry.enabled {
                            slot.drop_queue();
                        }
                        // 数据库里已经清零了（见上面的 `recount`）
                        if recount.contains(&key.task_id) {
                            self.run_counter(&key).recounted();
                            slot.started = Some(0);
                        }
                        if catch_up_changed(&slot.entry, &entry) {
                            slot.catch_up_changed();
                        }
                        slot.file = file;
                        slot.entry = entry;
                        slot.dir = dir.to_path_buf();
                        slot.broken = false;
                        if timing_changed {
                            slot.reschedule(now);
                        }
                    }
                    None => {
                        // 软件上次看到它是停用的、现在是启用（软件关着时在文件里重新启用）：
                        // 和在软件里重新启用一样从现在算起，停用期间的时间点不算错过、不补跑
                        let reenabled =
                            entry.enabled && seen.get(&key.task_id).is_some_and(|was| !was.enabled);
                        let saved = if reenabled {
                            None
                        } else {
                            checked.remove(&key.task_id)
                        };
                        appeared.push(key.task_id.clone());
                        let mut slot = Slot::new(dir.to_path_buf(), file, entry, now, saved);
                        if recount.contains(&key.task_id) {
                            self.run_counter(&key).recounted();
                            slot.started = Some(0);
                        }
                        runtime.tasks.insert(key, slot);
                    }
                }
            }
            for problem in &loaded.problems {
                let mark = (server_id.to_owned(), problem.file.clone(), format!("{problem:?}"));
                if runtime.logged_problems.insert(mark) {
                    tracing::warn!(
                        target: TARGET,
                        server_id,
                        file = problem.file,
                        line = problem.line,
                        column = problem.column,
                        code = problem.message.code,
                        params = ?problem.message.params,
                        "automation task file has problems; the task will not run until it is fixed"
                    );
                }
            }
            runtime
                .problems
                .insert(server_id.to_owned(), loaded.problems);
            let previous = runtime
                .fingerprints
                .insert(server_id.to_owned(), fingerprint.clone());
            files_changed = previous.as_ref() != Some(&fingerprint);
        }
        // 内存里也清零了，加次数的可以接着来
        drop(serials);
        if (!vanished.is_empty() || !appeared.is_empty()) && instance_database_exists(dir) {
            self.update_deleted_marks(dir, &vanished, &appeared).await;
        }
        if !broken.is_empty()
            && instance_database_exists(dir)
            && let Ok(database) = self.database(dir).await
        {
            for task_id in &broken {
                if let Err(error) = store::reset_progress(&database, task_id, None, &[]).await {
                    tracing::warn!(target: TARGET, task_id, error = %error, "failed to clear the schedule checkpoint");
                }
            }
        }
        // 其余和上次记的不一样的（第一次记、停用了）记下这次看到的启用状态和总执行次数
        let to_record: Vec<&AutomationTaskEntry> = entries
            .iter()
            .filter(|entry| !recount.contains(&entry.id))
            .filter(|entry| seen.get(&entry.id) != Some(&seen_of(entry)))
            .collect();
        if !to_record.is_empty()
            && instance_database_exists(dir)
            && let Ok(database) = self.database(dir).await
        {
            for entry in to_record {
                if let Err(error) =
                    store::record_seen(&database, &entry.id, seen_of(entry), false).await
                {
                    tracing::warn!(target: TARGET, task_id = entry.id, error = %error, "failed to record the run limits");
                }
            }
        }
        // 新读进来的、启停或定时改了的：处理进度的重设马上写下
        self.write_resets(Some(server_id)).await;
        // 文件夹和上次读时不一样（软件外面改过）：这台服务器的列表整个刷新（任务 id 为空）。
        // 不管是谁读到的——每两秒的检查、定时的完整重读，还是打开任务时顺便读的——都要通知，
        // 不然被别的读法先读到了，界面就一直是旧的
        if files_changed {
            self.changed(server_id, "");
        }
        Ok(())
    }

    /// 比这次软件启动早开始、还标着执行中的记录（上次退出时没跑完）标成中断。
    pub(super) async fn interrupt_stale_runs(&self, server_id: &str, dir: &Path) {
        let error = RunError {
            step: None,
            message: RunMessage::new("interrupted"),
        };
        let result = match open_instance_database(dir).await {
            Ok(database) => {
                store::interrupt_unfinished(&database, self.process_started, &error).await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(target: TARGET, server_id, error = %error, "failed to mark interrupted runs");
        }
    }

    /// 文件没了的任务把记录标成已删除；（恢复备份等）又出现的去掉标记。
    async fn update_deleted_marks(&self, dir: &Path, vanished: &[String], appeared: &[String]) {
        let database = match self.database(dir).await {
            Ok(database) => database,
            Err(_) => return,
        };
        for task_id in vanished {
            if let Err(error) = store::mark_task_vanished(&database, task_id).await {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to mark runs of a vanished task");
            }
        }
        for task_id in appeared {
            if let Err(error) = store::unmark_task_deleted(&database, task_id).await {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to unmark runs of a task that came back");
            }
        }
    }

    /// 每两秒：任务文件夹的修改时间和大小变了的服务器，重新读文件（软件外面改了也生效）。
    pub(super) async fn check_files(&self) {
        let servers = self.runtime.lock().await.servers.clone();
        for (server_id, dir) in servers {
            let fingerprint = task_store::fingerprint(&dir).await;
            let same = self.runtime.lock().await.fingerprints.get(&server_id) == Some(&fingerprint);
            if same {
                continue;
            }
            // 读到变化时由 `sync_server` 通知
            if let Err(error) = self.sync_server(&server_id, &dir).await {
                tracing::warn!(target: TARGET, server_id, error = %error, "failed to reload changed task files");
            }
        }
    }

    /// 数据库里记的各任务上次看到的启用状态和总执行次数；没有数据库时为空，读不出来时为 `None`。
    async fn seen_limits(&self, dir: &Path) -> Option<HashMap<String, store::SeenLimits>> {
        if !instance_database_exists(dir) {
            return Some(HashMap::new());
        }
        let found = match self.database(dir).await {
            Ok(database) => store::seen_limits(&database).await.map_err(storage_error),
            Err(error) => Err(error),
        };
        found
            .inspect_err(|error| {
                tracing::warn!(target: TARGET, dir = %dir.display(), error = %error, "failed to read the run limits");
            })
            .ok()
    }

    /// 还没读进内存的（`fresh`）定时任务的处理进度（检查到的时间点、还在排队的计划时间）。
    /// 返回读到的，和读不出来的任务（不是「没记过」）。
    async fn saved_checkpoints(
        &self,
        dir: &Path,
        good: &[(AutomationTaskEntry, SlotFile)],
        fresh: &[String],
    ) -> (HashMap<String, store::SavedProgress>, HashSet<String>) {
        let wanted: Vec<&String> = fresh
            .iter()
            .filter(|id| {
                good.iter().any(|(entry, _)| {
                    &entry.id == *id && matches!(entry.trigger, AutomationTrigger::Schedule { .. })
                })
            })
            .collect();
        let mut checked = HashMap::new();
        let mut unreadable = HashSet::new();
        // 没有数据库文件说明从没记过
        if wanted.is_empty() || !instance_database_exists(dir) {
            return (checked, unreadable);
        }
        let database = match open_instance_database(dir).await {
            Ok(database) => database,
            Err(error) => {
                tracing::warn!(target: TARGET, dir = %dir.display(), error = %error, "failed to read schedule checkpoints");
                unreadable.extend(wanted.into_iter().cloned());
                return (checked, unreadable);
            }
        };
        for id in wanted {
            match store::saved_progress(&database, id).await {
                Ok(Some(saved)) => {
                    checked.insert(id.clone(), saved);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id = id, error = %error, "failed to read schedule checkpoint");
                    unreadable.insert(id.clone());
                }
            }
        }
        (checked, unreadable)
    }

    /// 重新读所有服务器的任务。不再受信任的服务器的任务移出内存（正在执行的除外）。
    pub(super) async fn reload_all(&self) -> Result<(), AutomationServiceError> {
        let servers = self.instance_dirs().await?;
        self.load_servers(&servers).await;
        Ok(())
    }

    /// 读入这些服务器的任务；不在其中的服务器的任务移出内存（正在执行的除外）。
    pub(super) async fn load_servers(&self, servers: &[(String, PathBuf)]) {
        for (server_id, dir) in servers {
            if let Err(error) = self.sync_server(server_id, dir).await {
                tracing::warn!(target: TARGET, server_id, error = %error, "failed to load automation tasks");
            }
        }
        let mut runtime = self.runtime.lock().await;
        runtime.tasks.retain(|key, slot| {
            if servers.iter().any(|(id, _)| id == &key.server_id) {
                return true;
            }
            // 服务器删了或不再受信任：正在执行的那次跑完，排队的移出，不再触发
            if slot.is_busy() {
                slot.stop_triggers();
                return true;
            }
            false
        });
        runtime
            .problems
            .retain(|server_id, _| servers.iter().any(|(id, _)| id == server_id));
        runtime
            .fingerprints
            .retain(|server_id, _| servers.iter().any(|(id, _)| id == server_id));
        runtime.servers = servers.to_vec();
    }

    /// 改一个任务的文件：从磁盘读现在的内容，改完写回（任务名变了文件跟着改名）。
    /// 调用方拿着 `sync_lock`。`expected` 是打开编辑时的版本号，文件在那之后被外面改过、
    /// 改坏或删掉时返回 `FileChanged`，不覆盖。返回改之前的定义、改之后的定义和新的文件信息；
    /// 内存里的定义由调用方更新。
    pub(super) async fn rewrite_task(
        &self,
        key: &TaskKey,
        expected: Option<&str>,
        change: impl FnOnce(&mut AutomationTaskEntry),
    ) -> Result<(AutomationTaskEntry, AutomationTaskEntry, SlotFile), AutomationServiceError> {
        let (dir, path) = {
            let runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get(key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            (slot.dir.clone(), slot.file.path.clone())
        };
        let on_disk = task_store::read_file(path.clone())
            .await
            .map_err(|_| AutomationServiceError::FileChanged)?;
        if expected.is_some_and(|revision| revision != on_disk.revision) {
            return Err(AutomationServiceError::FileChanged);
        }
        let created = on_disk.created();
        let document = on_disk
            .parsed
            .map_err(|_| AutomationServiceError::FileChanged)?;
        if document.entry.id != key.task_id {
            return Err(AutomationServiceError::FileChanged);
        }
        let old = document.entry;
        let mut entry = old.clone();
        change(&mut entry);
        let (path, revision) = task_store::save(&dir, Some(&path), &entry, created)
            .await
            .map_err(save_error)?;
        Ok((old, entry, SlotFile { path, revision, created }))
    }
}

/// 读到的一台服务器的任务文件：能运行的、有问题的，以及所有文件里出现过的任务 id
/// （包括坏文件里尽量找出的，用来区分「文件写坏了」和「文件没了」）。
struct LoadedFiles {
    good: Vec<(AutomationTaskEntry, SlotFile)>,
    problems: Vec<AutomationFileProblem>,
    known_ids: HashSet<String>,
}

/// 删除时暂放、没能放回原处的任务文件（原处已经有了别的文件）：留在暂放的地方，列成文件问题，
/// 写明在哪，由用户决定留哪份。
fn left_over_problem(path: PathBuf) -> AutomationFileProblem {
    AutomationFileProblem {
        file: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        task_id: None,
        task_name: None,
        line: None,
        column: None,
        step: None,
        message: RunMessage::new("file_left_after_delete").with("path", path.display().to_string()),
    }
}

/// 检查读到的文件：读不出来的、两个文件 id 重复的（两个都不运行）、内容检查不通过的都算有问题。
fn load_files(server_id: &str, files: Vec<TaskFile>, now: DateTime<Utc>) -> LoadedFiles {
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();
    for file in &files {
        if let Some(id) = file.id() {
            owners
                .entry(id.to_owned())
                .or_default()
                .push(file.file_name());
        }
    }
    let known_ids = owners.keys().cloned().collect();
    let mut good = Vec::new();
    let mut problems = Vec::new();
    for file in files {
        let name = file.file_name();
        let problem = |task_id: Option<String>,
                       task_name: Option<String>,
                       step: Option<u32>,
                       problem: FileProblem| {
            AutomationFileProblem {
                file: name.clone(),
                task_id,
                task_name,
                line: problem.line,
                column: problem.column,
                step,
                message: problem.message,
            }
        };
        let document = match &file.parsed {
            Ok(document) => document,
            Err(error) => {
                problems.push(problem(
                    file.fallback_id.clone(),
                    file.fallback_name.clone(),
                    None,
                    error.clone(),
                ));
                continue;
            }
        };
        let id = document.entry.id.clone();
        let name_of_task = Some(document.entry.name.clone());
        let others: Vec<&String> = owners
            .get(&id)
            .map(|owners| owners.iter().filter(|owner| **owner != name).collect())
            .unwrap_or_default();
        if !others.is_empty() {
            let others: Vec<&str> = others.iter().map(|other| other.as_str()).collect();
            problems.push(problem(
                Some(id.clone()),
                name_of_task,
                None,
                FileProblem {
                    line: None,
                    column: None,
                    message: RunMessage::new("file_duplicate_id")
                        .with("id", &id)
                        .with("files", others.join(", ")),
                },
            ));
            continue;
        }
        // 和软件里保存时同样的检查；单次任务时间已过不算文件有误（只是不会再执行），
        // 「保存后的文件会太大」也不算（原文没超过上限，读得出来就能用）
        let mut draft = document.entry.to_draft(server_id);
        let _ = normalize_draft(&mut draft, now);
        let issue = check_draft(&draft, now)
            .into_iter()
            .find(|issue| ![ONCE_PASSED, TASK_TOO_LARGE].contains(&issue.message.code.as_str()));
        if let Some(issue) = issue {
            let step = issue
                .action_id
                .as_deref()
                .and_then(|action_id| step_number(&draft.actions, action_id));
            // 读成任务以后没有位置了：再扫一遍原文，找出这一步在第几行
            let position = step.zip(file.source.as_deref()).and_then(|(step, text)| {
                sealantern_feature::server::automation::task_file::step_position(text, step)
            });
            problems.push(problem(
                Some(id.clone()),
                name_of_task,
                step,
                FileProblem {
                    line: position.map(|(line, _)| line),
                    column: position.map(|(_, column)| column),
                    message: issue.message,
                },
            ));
            continue;
        }
        let created = file.created();
        good.push((
            AutomationTaskEntry::from_draft(id, draft),
            SlotFile {
                path: file.path,
                revision: file.revision,
                created,
            },
        ));
    }
    LoadedFiles { good, problems, known_ids }
}

/// 步骤在编辑页和执行记录里的编号：从上往下连续数，分支里的也接着数。
fn step_number(actions: &[AutomationAction], id: &str) -> Option<u32> {
    fn walk(actions: &[AutomationAction], id: &str, next: &mut u32) -> Option<u32> {
        for action in actions {
            let number = *next;
            *next += 1;
            if action.id() == id {
                return Some(number);
            }
            for branch in action.branches().into_iter().flatten() {
                if let Some(found) = walk(branch, id, next) {
                    return Some(found);
                }
            }
        }
        None
    }
    walk(actions, id, &mut 1)
}
