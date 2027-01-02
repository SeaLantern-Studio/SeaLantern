//! [`AutomationService`] 的实现，以及只有它用到的辅助。

use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, Local, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationChanged, AutomationFileProblem, AutomationLogFormat, AutomationNotice,
    AutomationPlannedRun, AutomationRun, AutomationRunPage, AutomationTask, AutomationTaskDraft,
    AutomationTrigger, ConditionGroup, ConditionTextParse, DraftInspection, LogPart, PageCursor,
    PatternTest, RunNowOutcome, RunningState, SkippedTrigger, SkippedTriggerPage,
};
use sealantern_feature::server::automation::task_file::renumber_ids;
use sealantern_feature::server::automation::task_store;
use sealantern_feature::server::automation::{
    AutomationTaskEntry, DraftProblem, INTERVAL_MAX_MINUTES, MissedTimes, Schedule, check_draft,
    condition_text, draft_variables, local_time_zone, loops_without_wait, normalize_draft, store,
};
use sealantern_feature::server::instance_database_exists;
use tokio::sync::broadcast;

use crate::port::{AutomationService, DequeueTarget};

use super::engine::{self, TriggerMode};
use super::{
    AutomationHost, CoreAutomationService, PLANNED_PER_TASK, Slot, SlotFile, TARGET, TaskKey,
    catch_up_changed, save_error, seen_of, storage_error,
};

impl<H: AutomationHost> CoreAutomationService<H> {
    /// 找到任务所在的目录；内存里没有时先重新读一遍。
    async fn locate(&self, key: &TaskKey) -> Result<PathBuf, AutomationServiceError> {
        {
            let runtime = self.runtime.lock().await;
            if let Some(slot) = runtime.tasks.get(key) {
                return Ok(slot.dir.clone());
            }
        }
        self.reload_all().await?;
        let runtime = self.runtime.lock().await;
        runtime
            .tasks
            .get(key)
            .map(|slot| slot.dir.clone())
            .ok_or(AutomationServiceError::TaskNotFound)
    }

    /// 组装给前端的任务状态。
    async fn task_view(&self, key: &TaskKey) -> Result<AutomationTask, AutomationServiceError> {
        let task_id = key.task_id.as_str();
        let (server_id, dir, entry, next_due, running, revision, can_enqueue) = {
            let runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get(key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            let running = slot.active.as_ref().map(|active| RunningState {
                queued: slot.queue.len() as u32,
                ..active.progress.clone()
            });
            (
                key.server_id.clone(),
                slot.dir.clone(),
                slot.entry.clone(),
                slot.next_due,
                running,
                slot.file.revision.clone(),
                slot.can_enqueue(),
            )
        };
        let database = self.database(&dir).await?;
        let counters = store::counters(&database, task_id)
            .await
            .map_err(storage_error)?;
        let last_run = store::last_run(&database, task_id)
            .await
            .map_err(storage_error)?;
        let draft = entry.to_draft(&server_id);
        let schedule = match &draft.trigger {
            AutomationTrigger::Schedule { cron_expression } => {
                Schedule::parse(cron_expression).ok()
            }
            AutomationTrigger::Event(_) => None,
        };
        let once_passed = schedule
            .as_ref()
            .is_some_and(|schedule| schedule.once_passed(Utc::now()));
        let is_once = schedule.as_ref().is_some_and(Schedule::is_once);
        Ok(AutomationTask {
            id: entry.id.clone(),
            draft,
            next_run_at: next_due,
            last_run,
            skipped_unseen: counters.skipped_unseen,
            run_count: counters.run_count,
            running,
            once_passed,
            is_once,
            can_enqueue,
            revision,
            time_zone: local_time_zone(),
        })
    }
}

fn draft_error(problem: DraftProblem) -> AutomationServiceError {
    match problem {
        DraftProblem::OncePassed => AutomationServiceError::OncePassed,
        DraftProblem::Invalid(message) => {
            tracing::warn!(target: TARGET, message, "rejected automation task");
            AutomationServiceError::InvalidInput
        }
    }
}

/// 现在的本地时间（写进文件的 `created`，到秒）。
fn now_local() -> DateTime<FixedOffset> {
    let now = Local::now().fixed_offset();
    now - chrono::Duration::nanoseconds(i64::from(now.timestamp_subsec_nanos()))
}

#[async_trait]
impl<H: AutomationHost> AutomationService for CoreAutomationService<H> {
    async fn list(&self, server_id: &str) -> Result<Vec<AutomationTask>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        self.sync_server(server_id, &dir).await?;
        // 按创建时间排（一样时按文件名）；写坏了、只是在等正在执行的那次跑完的不列
        let keys: Vec<TaskKey> = {
            let runtime = self.runtime.lock().await;
            let mut tasks: Vec<(&TaskKey, &Slot)> = runtime
                .tasks
                .iter()
                .filter(|(key, slot)| key.server_id == server_id && !slot.broken)
                .collect();
            tasks.sort_by(|(_, a), (_, b)| {
                (a.file.created, &a.file.path).cmp(&(b.file.created, &b.file.path))
            });
            tasks.into_iter().map(|(key, _)| key.clone()).collect()
        };
        let mut tasks = Vec::with_capacity(keys.len());
        for key in keys {
            tasks.push(self.task_view(&key).await?);
        }
        Ok(tasks)
    }

    async fn file_problems(
        &self,
        server_id: &str,
    ) -> Result<Vec<AutomationFileProblem>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        self.sync_server(server_id, &dir).await?;
        let mut problems = self
            .runtime
            .lock()
            .await
            .problems
            .get(server_id)
            .cloned()
            .unwrap_or_default();
        if let Err(problem) = task_store::read_settings(&dir)
            .await
            .map_err(storage_error)?
        {
            problems.push(AutomationFileProblem {
                file: "settings.yaml".into(),
                task_id: None,
                task_name: None,
                line: problem.line,
                column: problem.column,
                step: None,
                message: problem.message,
            });
        }
        Ok(problems)
    }

    async fn get(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<Option<AutomationTask>, AutomationServiceError> {
        // 先读一遍文件：编辑页按这里的内容和版本号编辑，软件外面刚改过的也要拿到
        let dir = match self.server_dir(server_id).await {
            Ok(dir) => dir,
            Err(AutomationServiceError::ServerNotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        self.sync_server(server_id, &dir).await?;
        let key = TaskKey::new(server_id, task_id);
        let (exists, broken_file) = {
            let runtime = self.runtime.lock().await;
            let exists = runtime.tasks.get(&key).is_some_and(|slot| !slot.broken);
            // 任务还在，只是文件有误（列表里是一张「文件有误」卡片）：说清楚，不说「不存在」
            let broken_file = runtime.problems.get(server_id).is_some_and(|problems| {
                problems
                    .iter()
                    .any(|problem| problem.task_id.as_deref() == Some(task_id))
            });
            (exists, broken_file)
        };
        if exists {
            self.task_view(&key).await.map(Some)
        } else if broken_file {
            Err(AutomationServiceError::FileInvalid)
        } else {
            Ok(None)
        }
    }

    async fn create(
        &self,
        mut draft: AutomationTaskDraft,
    ) -> Result<AutomationTask, AutomationServiceError> {
        let now = Utc::now();
        normalize_draft(&mut draft, now).map_err(draft_error)?;
        let dir = self.server_dir(&draft.server_id).await?;
        let id = uuid::Uuid::new_v4().to_string();
        let mut entry = AutomationTaskEntry::from_draft(id.clone(), draft.clone());
        // 内存里的步骤 id 和读文件时生成的一样，之后重读不会当成改了
        renumber_ids(&mut entry.actions);
        let created = now_local();
        let key = TaskKey::new(draft.server_id.clone(), id);
        {
            let _sync = self.sync_lock.lock().await;
            // 正在恢复备份：任务文件所在的目录马上要被换掉，现在改的会丢
            if self.is_restoring(&draft.server_id) {
                return Err(AutomationServiceError::ServerRestoring);
            }
            let (path, revision) = task_store::save(&dir, None, &entry, created)
                .await
                .map_err(save_error)?;
            let file = SlotFile { path, revision, created };
            self.runtime
                .lock()
                .await
                .tasks
                .insert(key.clone(), Slot::new(dir, file, entry, now, None));
        }
        self.write_resets(Some(&key.server_id)).await;
        self.task_view(&key).await
    }

    async fn update(
        &self,
        server_id: &str,
        task_id: &str,
        mut draft: AutomationTaskDraft,
        revision: Option<&str>,
    ) -> Result<AutomationTask, AutomationServiceError> {
        let now = Utc::now();
        if draft.server_id != server_id {
            // 任务不能换到别的服务器
            return Err(AutomationServiceError::InvalidInput);
        }
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        normalize_draft(&mut draft, now).map_err(draft_error)?;
        let mut written = AutomationTaskEntry::from_draft(task_id.to_owned(), draft);
        renumber_ids(&mut written.actions);

        let (recorded, renamed, entry) = {
            let _sync = self.sync_lock.lock().await;
            // 正在恢复备份：任务文件所在的目录马上要被换掉，现在改的会丢
            if self.is_restoring(server_id) {
                return Err(AutomationServiceError::ServerRestoring);
            }
            // 和文件里原来那条比，不和内存里的比：内存可能还没读到外面的修改
            let (old, entry, file) = self
                .rewrite_task(&key, revision, |entry| *entry = written)
                .await?;
            // 修改了总执行次数，或在编辑页重新启用，都重新计数：拿着这个任务的计数顺序锁，
            // 先清数据库，再在内存里清零（见 `RunCounter`）
            let recount = seen_of(&old).recount_for(seen_of(&entry));
            let counter = self.run_counter(&key);
            let _serial = if recount {
                Some(counter.serial.clone().lock_owned().await)
            } else {
                None
            };
            let recorded = match self.database(&dir).await {
                Ok(database) => store::record_seen(&database, task_id, seen_of(&entry), recount)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            let mut runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get_mut(&key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            slot.file = file;
            let timing_changed = old.trigger != entry.trigger || old.enabled != entry.enabled;
            if catch_up_changed(&old, &entry) {
                slot.catch_up_changed();
            }
            slot.entry = entry.clone();
            if !entry.enabled {
                slot.drop_queue();
            }
            if timing_changed {
                slot.reschedule(now);
            }
            if recount {
                counter.recounted();
                slot.started = Some(0);
            }
            (recorded, old.name != entry.name, entry)
        };
        self.write_resets(Some(server_id)).await;
        recorded?;
        let database = self.database(&dir).await?;
        if renamed {
            store::rename_task(&database, task_id, &entry.name)
                .await
                .map_err(storage_error)?;
        }
        self.changed(server_id, task_id);
        self.task_view(&key).await
    }

    async fn delete(
        &self,
        server_id: &str,
        task_id: &str,
        revision: Option<&str>,
    ) -> Result<(), AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        {
            let _sync = self.sync_lock.lock().await;
            // 正在恢复备份：任务文件所在的目录马上要被换掉，现在改的会丢
            if self.is_restoring(server_id) {
                return Err(AutomationServiceError::ServerRestoring);
            }
            let (path, revision) = {
                let mut runtime = self.runtime.lock().await;
                let slot = runtime
                    .tasks
                    .get_mut(&key)
                    .ok_or(AutomationServiceError::TaskNotFound)?;
                // 确认删除时看到的不是现在的内容（打开确认框之后已经重新读到了外面的修改）：
                // 不删，让页面刷新后重新确认
                if revision.is_some_and(|seen| seen != slot.file.revision) {
                    drop(runtime);
                    self.changed(server_id, "");
                    return Err(AutomationServiceError::FileChanged);
                }
                if slot.is_busy() {
                    return Err(AutomationServiceError::TaskRunning);
                }
                // 删文件时不拿着内存的锁，这期间触发的执行会在删除之后才结束，
                // 保存记录时又把“已删除”标记改回去；所以检查的同时标上，不再接受触发
                slot.deleting = true;
                (slot.file.path.clone(), slot.file.revision.clone())
            };
            // 只删确认时的那个版本（见 `task_store::remove_if_unchanged`）。软件外面刚改过、换过
            // 这个文件（换成了别的任务、改坏了、改了内容），或者文件已经不在这里了（删了、
            // 移走了）：什么都不删，按文件现在的样子重新读一遍，让用户看到再决定
            let removed = task_store::remove_if_unchanged(&dir, &path, &revision).await;
            let mut runtime = self.runtime.lock().await;
            match removed {
                Ok(task_store::Removal::Removed) => {}
                Ok(
                    task_store::Removal::Changed
                    | task_store::Removal::Missing
                    | task_store::Removal::LeftAt(_),
                ) => {
                    if let Some(slot) = runtime.tasks.get_mut(&key) {
                        slot.deleting = false;
                    }
                    drop(runtime);
                    if let Err(error) = self.sync_server_locked(server_id, &dir).await {
                        tracing::warn!(target: TARGET, server_id, error = %error, "failed to reload changed task files");
                    }
                    self.changed(server_id, "");
                    let gone = !self.runtime.lock().await.tasks.contains_key(&key);
                    return Err(if gone {
                        AutomationServiceError::TaskNotFound
                    } else {
                        AutomationServiceError::FileChanged
                    });
                }
                Err(error) => {
                    if let Some(slot) = runtime.tasks.get_mut(&key) {
                        slot.deleting = false;
                    }
                    return Err(storage_error(error));
                }
            }
            runtime.tasks.remove(&key);
            drop(runtime);
            // 计数器也不要了：作废代号，万一还有没写进数据库的 +1 也不再加（不会把删掉的计数
            // 重新建出来）；同一个 id 以后再出现时是新的计数器
            let counter = self.run_counter(&key);
            let _serial = counter.serial.lock().await;
            counter.recounted();
            self.run_counters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key);
        }
        // 任务已经删了：记录标不上「已删除」只记日志，不当成删除失败
        if instance_database_exists(&dir) {
            let marked = match self.database(&dir).await {
                Ok(database) => store::mark_task_deleted(&database, task_id)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            if let Err(error) = marked {
                tracing::warn!(target: TARGET, task_id, error = %error, "task deleted but its runs were not marked");
            }
        }
        self.changed(server_id, task_id);
        Ok(())
    }

    async fn set_enabled(
        &self,
        server_id: &str,
        task_id: &str,
        enabled: bool,
    ) -> Result<AutomationTask, AutomationServiceError> {
        let now = Utc::now();
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        let recorded = {
            let _sync = self.sync_lock.lock().await;
            // 正在恢复备份：任务文件所在的目录马上要被换掉，现在改的会丢
            if self.is_restoring(server_id) {
                return Err(AutomationServiceError::ServerRestoring);
            }
            {
                let runtime = self.runtime.lock().await;
                let slot = runtime
                    .tasks
                    .get(&key)
                    .ok_or(AutomationServiceError::TaskNotFound)?;
                if enabled
                    && slot
                        .schedule
                        .as_ref()
                        .is_some_and(|schedule| schedule.once_passed(now))
                {
                    return Err(AutomationServiceError::OncePassed);
                }
            }
            let (old, entry, file) = self
                .rewrite_task(&key, None, |entry| entry.enabled = enabled)
                .await?;
            // 重新启用时拿着这个任务的计数顺序锁，先清数据库，再在内存里清零、启用
            // （见 `RunCounter`）
            let recount = seen_of(&old).recount_for(seen_of(&entry));
            let counter = self.run_counter(&key);
            let _serial = if recount {
                Some(counter.serial.clone().lock_owned().await)
            } else {
                None
            };
            let recorded = match self.database(&dir).await {
                Ok(database) => store::record_seen(&database, task_id, seen_of(&entry), recount)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            let mut runtime = self.runtime.lock().await;
            if let Some(slot) = runtime.tasks.get_mut(&key) {
                slot.file = file;
                slot.entry.enabled = enabled;
                if !enabled {
                    slot.drop_queue();
                }
                if recount {
                    counter.recounted();
                    slot.started = Some(0);
                }
                slot.reschedule(now);
            }
            recorded
        };
        self.write_resets(Some(server_id)).await;
        recorded?;
        self.changed(server_id, task_id);
        self.task_view(&key).await
    }

    async fn run_now(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<RunNowOutcome, AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        self.locate(&key).await?;
        let outcome = self
            .trigger(&key, engine::manual_trigger(), TriggerMode::Manual, None)
            .await?;
        Ok(match outcome {
            engine::Accepted::Queued => RunNowOutcome::Queued,
            engine::Accepted::Started => RunNowOutcome::Started,
            // 手动执行不受停用、次数限制，被忽略只可能是没有动作（读文件时会检查）
            engine::Accepted::Skipped | engine::Accepted::Ignored => {
                return Err(AutomationServiceError::InvalidInput);
            }
        })
    }

    async fn cancel(
        &self,
        server_id: &str,
        task_id: &str,
        run_id: &str,
    ) -> Result<(), AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        self.locate(&key).await?;
        let runtime = self.runtime.lock().await;
        if let Some(active) = runtime
            .tasks
            .get(&key)
            .and_then(|slot| slot.active.as_ref())
            .filter(|active| active.run.id == run_id)
        {
            // 最后一步正处在不能中途停的阶段：取消没有作用，不接受（不然会记成「已取消」，
            // 其实这一步照样做完了）
            if !active.progress.cancellable {
                return Err(AutomationServiceError::NotCancellable);
            }
            let _ = active.cancel.send(true);
        }
        Ok(())
    }

    async fn active_runs(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<Vec<AutomationRun>, AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        self.locate(&key).await?;
        let runtime = self.runtime.lock().await;
        let Some(slot) = runtime.tasks.get(&key) else {
            return Ok(Vec::new());
        };
        Ok(slot
            .active
            .iter()
            .map(|active| active.run.clone())
            .chain(slot.queue.iter().cloned())
            .collect())
    }

    async fn dequeue(
        &self,
        server_id: &str,
        task_id: &str,
        target: DequeueTarget,
    ) -> Result<(), AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        // 移出和开始执行只有一方成功：
        // - 定时计划时间以数据库里的状态为准：先记成「已移出」（永久取消，重新启动后不重算）；
        //   已经记成开始的移不出。记成已移出之后才从队列里拿出来开始的，开始时会被拒绝、不执行
        //   （`store::start_run`）。记不下时不移出，免得以为移出了、重启后又执行；
        // - 手动、事件触发的排队不落库，以内存队列为准：拿锁时还在队列里的才算移出。
        // 已经开始了的报「已经开始」。之后才排进来的不算在这次移出里
        let (chosen, started_before): (Vec<(String, Option<DateTime<Utc>>)>, bool) = {
            let runtime = self.runtime.lock().await;
            match runtime.tasks.get(&key) {
                Some(slot) => (
                    slot.queue
                        .iter()
                        .filter(|run| match &target {
                            DequeueTarget::All => true,
                            DequeueTarget::Runs(ids) => ids.contains(&run.id),
                        })
                        .map(|run| (run.id.clone(), run.trigger.planned_at))
                        .collect(),
                    // 要移出的那次已经在执行了
                    matches!(&target, DequeueTarget::Runs(ids)
                        if slot.active.as_ref().is_some_and(|active| ids.contains(&active.run.id))),
                ),
                None => (Vec::new(), false),
            }
        };
        let planned: Vec<DateTime<Utc>> = chosen.iter().filter_map(|(_, at)| *at).collect();
        let started_planned = if planned.is_empty() {
            Vec::new()
        } else {
            let database = self.database(&dir).await?;
            store::mark_removed(&database, task_id, &planned)
                .await
                .map_err(storage_error)?
        };
        let started_unplanned = {
            let mut runtime = self.runtime.lock().await;
            match runtime.tasks.get_mut(&key) {
                Some(slot) => {
                    let mut started = false;
                    for (id, at) in &chosen {
                        let before = slot.queue.len();
                        slot.queue.retain(|run| &run.id != id);
                        started |= at.is_none()
                            && slot.queue.len() == before
                            && slot
                                .active
                                .as_ref()
                                .is_some_and(|active| &active.run.id == id);
                    }
                    started
                }
                None => false,
            }
        };
        self.changed(server_id, task_id);
        if started_before || !started_planned.is_empty() || started_unplanned {
            return Err(AutomationServiceError::AlreadyStarted);
        }
        Ok(())
    }

    async fn mark_skipped_seen(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<(), AutomationServiceError> {
        let dir = self.locate(&TaskKey::new(server_id, task_id)).await?;
        let database = self.database(&dir).await?;
        store::clear_skipped_unseen(&database, task_id)
            .await
            .map_err(storage_error)
    }

    async fn runs(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<AutomationRun>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        let mut runs = if instance_database_exists(&dir) {
            let database = self.database(&dir).await?;
            store::runs_between(&database, from, to)
                .await
                .map_err(storage_error)?
        } else {
            Vec::new()
        };
        let runtime = self.runtime.lock().await;
        for slot in runtime
            .tasks
            .iter()
            .filter(|(key, _)| key.server_id == server_id)
            .map(|(_, slot)| slot)
        {
            if let Some(active) = &slot.active
                && let Some(stored) = runs.iter_mut().find(|run| run.id == active.run.id)
            {
                // 库里的是上一步写入的，用内存里最新的
                *stored = active.run.clone();
            }
            runs.extend(
                slot.queue
                    .iter()
                    .filter(|run| run.started_at >= from && run.started_at < to)
                    .cloned(),
            );
        }
        runs.sort_by_key(|run| run.started_at);
        Ok(runs)
    }

    async fn task_runs(
        &self,
        server_id: &str,
        task_id: &str,
        before: Option<PageCursor>,
        limit: u32,
    ) -> Result<AutomationRunPage, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(AutomationRunPage { runs: Vec::new(), has_more: false });
        }
        let database = self.database(&dir).await?;
        let limit = limit.clamp(1, 200);
        let mut runs = store::task_runs(&database, task_id, before.as_ref(), limit + 1)
            .await
            .map_err(storage_error)?;
        let has_more = runs.len() > limit as usize;
        runs.truncate(limit as usize);
        let runtime = self.runtime.lock().await;
        if let Some(active) = runtime
            .tasks
            .get(&TaskKey::new(server_id, task_id))
            .and_then(|slot| slot.active.as_ref())
            && let Some(stored) = runs.iter_mut().find(|run| run.id == active.run.id)
        {
            *stored = active.run.clone();
        }
        Ok(AutomationRunPage { runs, has_more })
    }

    async fn get_run(
        &self,
        server_id: &str,
        run_id: &str,
    ) -> Result<Option<AutomationRun>, AutomationServiceError> {
        {
            let runtime = self.runtime.lock().await;
            for slot in runtime
                .tasks
                .iter()
                .filter(|(key, _)| key.server_id == server_id)
                .map(|(_, slot)| slot)
            {
                if let Some(active) = slot
                    .active
                    .as_ref()
                    .filter(|active| active.run.id == run_id)
                {
                    return Ok(Some(active.run.clone()));
                }
                if let Some(run) = slot.queue.iter().find(|run| run.id == run_id) {
                    return Ok(Some(run.clone()));
                }
            }
        }
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(None);
        }
        let database = self.database(&dir).await?;
        store::get_run(&database, run_id)
            .await
            .map_err(storage_error)
    }

    async fn skipped_triggers(
        &self,
        server_id: &str,
        task_id: &str,
        before: Option<PageCursor>,
        limit: u32,
    ) -> Result<SkippedTriggerPage, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(SkippedTriggerPage { items: Vec::new(), has_more: false });
        }
        let database = self.database(&dir).await?;
        let limit = limit.clamp(1, 200);
        let mut items = store::task_skips(&database, task_id, before.as_ref(), limit + 1)
            .await
            .map_err(storage_error)?;
        let has_more = items.len() > limit as usize;
        items.truncate(limit as usize);
        Ok(SkippedTriggerPage { items, has_more })
    }

    async fn skipped_between(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<SkippedTrigger>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(Vec::new());
        }
        let database = self.database(&dir).await?;
        store::skips_between(&database, from, to)
            .await
            .map_err(storage_error)
    }

    async fn planned_between(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<AutomationPlannedRun>, AutomationServiceError> {
        self.server_dir(server_id).await?;
        let now = Utc::now();
        if from.max(now) >= to {
            return Ok(Vec::new());
        }
        let tasks: Vec<(String, String, Schedule, Option<u32>, TaskKey)> = {
            let runtime = self.runtime.lock().await;
            runtime
                .tasks
                .iter()
                .filter(|(key, slot)| {
                    key.server_id == server_id && slot.entry.enabled && slot.accepts_triggers()
                })
                .filter_map(|(key, slot)| {
                    let schedule = slot.schedule.clone()?;
                    Some((
                        key.task_id.clone(),
                        slot.entry.name.clone(),
                        schedule,
                        slot.entry.settings.max_runs,
                        key.clone(),
                    ))
                })
                .collect()
        };
        let mut planned = Vec::new();
        for (task_id, task_name, schedule, max_runs, key) in tasks {
            // 还剩几次：总执行次数减去已经开始的和排队中的（从现在数起，不是从区间起点）
            let mut remaining = match max_runs {
                Some(max) => {
                    let started = self.started_count(&key).await?;
                    let used = self
                        .runtime
                        .lock()
                        .await
                        .tasks
                        .get(&key)
                        .map_or(started, |slot| slot.quota_used(started));
                    Some(max.saturating_sub(used))
                }
                None => None,
            };
            let mut times = MissedTimes::default();
            // 有总执行次数时要从现在一个个数过来；没有时直接从区间起点开始（含起点）
            let mut after = if remaining.is_some() || from <= now {
                now
            } else {
                from - chrono::Duration::milliseconds(1)
            };
            for _ in 0..PLANNED_PER_TASK {
                if remaining == Some(0) {
                    break;
                }
                let Some(at) = schedule.next_after(after).filter(|at| *at < to) else {
                    break;
                };
                if let Some(left) = remaining.as_mut() {
                    *left -= 1;
                }
                if at >= from {
                    times.push(at);
                }
                after = at;
            }
            let times = times.into_segments();
            if !times.is_empty() {
                planned.push(AutomationPlannedRun { task_id, task_name, times });
            }
        }
        planned.sort_by_key(|item| item.times[0].start);
        Ok(planned)
    }

    async fn log_format(
        &self,
        server_id: &str,
    ) -> Result<AutomationLogFormat, AutomationServiceError> {
        self.log_format_view(server_id).await
    }

    async fn set_log_prefix(
        &self,
        server_id: &str,
        prefix: Option<String>,
    ) -> Result<AutomationLogFormat, AutomationServiceError> {
        CoreAutomationService::set_log_prefix(self, server_id, prefix).await
    }

    fn test_log_prefix(&self, prefix: &str, lines: Vec<String>) -> PatternTest {
        self.prefix_test(prefix, lines)
    }

    async fn test_pattern(
        &self,
        server_id: &str,
        part: LogPart,
        pattern: &str,
        lines: Vec<String>,
    ) -> Result<PatternTest, AutomationServiceError> {
        self.pattern_test(server_id, part, pattern, lines).await
    }

    fn inspect_draft(&self, draft: &AutomationTaskDraft) -> DraftInspection {
        let now = Utc::now();
        let schedule = match &draft.trigger {
            AutomationTrigger::Schedule { cron_expression } => {
                Schedule::parse(cron_expression).ok()
            }
            AutomationTrigger::Event(_) => None,
        };
        DraftInspection {
            issues: check_draft(draft, now),
            next_run_at: schedule
                .as_ref()
                .and_then(|schedule| schedule.next_after(now)),
            time_zone: local_time_zone(),
            is_once: schedule.as_ref().is_some_and(Schedule::is_once),
            interval_max_minutes: INTERVAL_MAX_MINUTES,
            variables: draft_variables(draft),
            loops_without_wait: loops_without_wait(&draft.actions),
        }
    }

    fn format_condition(&self, condition: &ConditionGroup) -> String {
        condition_text::format(condition)
    }

    fn parse_condition(&self, text: &str) -> ConditionTextParse {
        match condition_text::parse(text) {
            Ok(condition) => ConditionTextParse { condition: Some(condition), error: None },
            Err(error) => ConditionTextParse { condition: None, error: Some(error) },
        }
    }

    fn subscribe_notices(&self) -> broadcast::Receiver<AutomationNotice> {
        self.notices.subscribe()
    }

    fn notices_ready(&self) {
        self.notices.ready();
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<AutomationChanged> {
        self.changes.subscribe()
    }
}
