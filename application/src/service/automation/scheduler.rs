//! 后台调度：启停、按事件触发、处理到期的定时任务和它们的处理进度。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
use sealantern_contract::automation::{AutomationEventKind, AutomationRun, RunStatus, RunTrigger};
use sealantern_feature::server::automation::event::{EventVariables, ready_line};
use sealantern_feature::server::automation::{MissedTimes, ParsedLine, Schedule, store};
use sealantern_feature::server::instance_database_exists;
use tokio::sync::{broadcast, watch};

use crate::service::{LogEvent, ServerLifecycleEvent, ServerLifecycleKind};

use super::engine::{self, TriggerMode};
use super::{
    AutomationHost, CoreAutomationService, FILE_CHECK_EVERY_TICKS, RELOAD_EVERY_TICKS,
    SchedulerHandle, TARGET, TICK, TaskKey, due, storage_error,
};

impl<H: AutomationHost> CoreAutomationService<H> {
    /// 启动后台调度；已经在运行时返回 `false`。
    pub async fn start_scheduler(&self) -> bool {
        let mut scheduler = self.scheduler.lock().await;
        if scheduler
            .as_ref()
            .is_some_and(|handle| !handle.task.is_finished())
        {
            return false;
        }
        let Some(service) = self.me.upgrade() else {
            return false;
        };
        let (shutdown, mut shutdown_rx) = watch::channel(false);
        let (recovered, recovered_rx) = tokio::sync::oneshot::channel::<()>();
        let events = {
            let service = service.clone();
            let shutdown_rx = shutdown_rx.clone();
            tokio::spawn(async move {
                // 恢复完再收事件，见 [`Self::recover`]
                if recovered_rx.await.is_ok() {
                    service.dispatch_events(shutdown_rx).await;
                }
            })
        };
        let task = tokio::spawn(async move {
            service.recover().await;
            let _ = recovered.send(());
            let mut ticks = 0u32;
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = tokio::time::sleep(TICK) => {}
                }
                ticks = ticks.wrapping_add(1);
                if ticks.is_multiple_of(RELOAD_EVERY_TICKS) {
                    if let Err(error) = service.reload_all().await {
                        tracing::warn!(target: TARGET, error = %error, "failed to reload automation tasks");
                    }
                } else if ticks.is_multiple_of(FILE_CHECK_EVERY_TICKS) {
                    service.check_files().await;
                }
                service.fire_due(Utc::now()).await;
                service.calibrate_pending().await;
            }
        });
        *scheduler = Some(SchedulerHandle { shutdown, task, events });
        true
    }

    /// 停止后台调度。正在执行的任务不等，下次启动时记为“执行中软件退出”。
    pub async fn stop_scheduler(&self) -> bool {
        let Some(handle) = self.scheduler.lock().await.take() else {
            return false;
        };
        let _ = handle.shutdown.send(true);
        let _ = handle.task.await;
        let _ = handle.events.await;
        true
    }

    /// 按控制台日志和进程状态触发事件任务，直到调度停止。
    pub(super) async fn dispatch_events(&self, mut shutdown: watch::Receiver<bool>) {
        let mut logs = self.host.subscribe_logs();
        let mut lifecycle = self.host.subscribe_lifecycle();
        // 匹配在这里做，触发（要读写数据库、文件）交给另一个任务按顺序做：
        // 这里不被慢的数据库拖住，日志广播就不容易积压丢行
        let (triggers, mut pending) =
            tokio::sync::mpsc::unbounded_channel::<(TaskKey, RunTrigger)>();
        let worker = self.me.upgrade().map(|service| {
            tokio::spawn(async move {
                while let Some((key, trigger)) = pending.recv().await {
                    if let Err(error) = service.trigger(&key, trigger, TriggerMode::Auto, None).await {
                        tracing::warn!(target: TARGET, server_id = key.server_id, task_id = key.task_id, error = %error, "event trigger failed");
                    }
                }
            })
        });
        loop {
            let triggered = tokio::select! {
                _ = shutdown.changed() => break,
                event = logs.recv() => match event {
                    Ok(event) if event.line.source == "server" => {
                        // 启动完成：每次启动只认现在这个进程的第一次（之后再出现的、
                        // 重启时旧进程晚到的都不管，聊天伪造不了）
                        let mut found = Vec::new();
                        let (format, bungee) = self.ready_rules(&event.instance_id).await;
                        if let Some(variables) =
                            ready_line(&event.line.line, format.as_deref(), bungee)
                        {
                            let seconds = variables.get("seconds").cloned().unwrap_or_default();
                            if self.note_ready(&event.instance_id, event.run, seconds).await {
                                found = self.ready_matches(&event.instance_id, variables).await;
                            }
                        }
                        found.extend(self.log_matches(&event).await);
                        found
                    }
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(target: TARGET, skipped, "automation missed log lines; some events may not trigger");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                event = lifecycle.recv() => match event {
                    Ok(event) => {
                        let started = event.kind == ServerLifecycleKind::Started;
                        self.note_lifecycle(&event.instance_id, event.run, started);
                        self.lifecycle_matches(&event).await
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(target: TARGET, skipped, "automation missed server state changes");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            for item in triggered {
                let _ = triggers.send(item);
            }
        }
        drop(triggers);
        if let Some(worker) = worker {
            let _ = worker.await;
        }
    }

    /// 这一行日志触发的任务。
    async fn log_matches(&self, event: &LogEvent) -> Vec<(TaskKey, RunTrigger)> {
        let format = self.current_log_format(&event.instance_id).await;
        let runtime = self.runtime.lock().await;
        // 这台服务器没有日志事件任务时不解析
        let mut parsed: Option<ParsedLine> = None;
        runtime
            .tasks
            .iter()
            .filter(|(key, slot)| {
                key.server_id == event.instance_id && slot.entry.enabled && slot.accepts_triggers()
            })
            .filter_map(|(key, slot)| {
                // 进程状态的事件看生命周期；启动完成另外认（见 `ready_matches`）
                let matcher = slot.matcher.as_ref().filter(|matcher| {
                    !matcher.is_state_event() && matcher.event() != AutomationEventKind::ServerReady
                })?;
                let line = parsed
                    .get_or_insert_with(|| ParsedLine::new(&event.line.line, format.as_deref()));
                let variables = matcher.match_line(line)?;
                Some((key.clone(), engine::event_trigger(matcher.event(), variables)))
            })
            .collect()
    }

    /// 这次启动第一次出现启动完成时，等这个事件的任务（判断见 `event::ready_line`）。
    async fn ready_matches(
        &self,
        server_id: &str,
        variables: EventVariables,
    ) -> Vec<(TaskKey, RunTrigger)> {
        let runtime = self.runtime.lock().await;
        runtime
            .tasks
            .iter()
            .filter(|(key, slot)| {
                key.server_id == server_id && slot.entry.enabled && slot.accepts_triggers()
            })
            .filter(|(_, slot)| {
                slot.matcher
                    .as_ref()
                    .is_some_and(|matcher| matcher.event() == AutomationEventKind::ServerReady)
            })
            .map(|(key, _)| {
                let trigger =
                    engine::event_trigger(AutomationEventKind::ServerReady, variables.clone());
                (key.clone(), trigger)
            })
            .collect()
    }

    /// 这次进程状态变化触发的任务。
    async fn lifecycle_matches(&self, event: &ServerLifecycleEvent) -> Vec<(TaskKey, RunTrigger)> {
        let (kind, variables) = engine::lifecycle_event(&event.kind);
        let runtime = self.runtime.lock().await;
        runtime
            .tasks
            .iter()
            .filter(|(key, slot)| {
                key.server_id == event.instance_id && slot.entry.enabled && slot.accepts_triggers()
            })
            .filter_map(|(key, slot)| {
                let variables = slot.matcher.as_ref()?.match_state(kind, &variables)?;
                Some((key.clone(), engine::event_trigger(kind, variables)))
            })
            .collect()
    }

    /// 启动时：把上次退出时没执行完的记为中断，再读入任务。
    ///
    /// 顺序不能反：读入任务之后就可能开始新的执行，先读再标会把它也记成中断。
    /// 所以调度器也要等这里做完才开始收事件（[`Self::start_scheduler`]）。
    pub(super) async fn recover(&self) {
        let servers = match self.instance_dirs().await {
            Ok(servers) => servers,
            Err(error) => {
                tracing::warn!(target: TARGET, error = %error, "failed to load automation tasks");
                return;
            }
        };
        // 先标中断再读入任务：读入之后就可能开始新的执行（读入时第一次见到的服务器也会标，
        // 只标这次启动之前开始的，所以重复标不要紧）
        for (server_id, dir) in &servers {
            // 没有数据库文件说明从没记过，不为此创建文件
            if instance_database_exists(dir) {
                self.interrupt_stale_runs(server_id, dir).await;
            }
        }
        self.load_servers(&servers).await;
    }

    /// 处理到期的定时任务：晚不到一分钟的照常触发，更晚的补跑或记为错过（见 [`due`]）。
    /// 处理完记下检查到的时间点。
    ///
    /// 只有准点的（晚不到一分钟，最多几十个时间点）在锁里直接算；有错过的可能要推很多个
    /// 时间点，锁里只取好要用的、标上「推算中」，放到后台线程推算，推完再拿锁对一下定义
    /// 没变才用（见 [`Self::finish_due`]）。推算期间别的任务、页面、事件都不用等。
    pub(super) async fn fire_due(&self, now: DateTime<Utc>) {
        // 重设过的检查到的时间点先写下，写下之前这个任务不开始新的一段（见 `Slot::reset_pending`）
        self.write_resets(None).await;
        let mut work = Vec::new();
        let mut jobs = Vec::new();
        {
            let mut runtime = self.runtime.lock().await;
            for (key, slot) in runtime.tasks.iter_mut() {
                if !slot.accepts_triggers() || slot.computing.is_some() || slot.reset_pending {
                    continue;
                }
                // 停用了的不处理；因次数用完停用的还要处理已经占了名额的（`carried`）
                if !slot.entry.enabled && !(slot.quota_stopped && !slot.carried.is_empty()) {
                    continue;
                }
                // 正在恢复备份：到期的先不处理，恢复完了按错过、补跑的规则接着算
                if self.is_restoring(&key.server_id) {
                    continue;
                }
                let Some(schedule) = &slot.schedule else {
                    continue;
                };
                // 系统时钟往回调了：下一次比「从现在算的下一次」还晚，按现在重新算，
                // 不用一直等到原来算好的时间
                if let Some(first) = slot.next_due
                    && let Some(expected) = schedule.next_after(now)
                    && first > expected
                {
                    slot.next_due = Some(expected);
                    slot.checked_until = now;
                    slot.reset_pending = true;
                    slot.carried.clear();
                    continue;
                }
                // 到期的第一个；上次退出时还在排队的（`carried`）也要处理，即使现在没有到期的
                let first = slot.next_due.filter(|first| *first <= now);
                if first.is_none() && slot.carried.is_empty() {
                    continue;
                }
                let settings = &slot.entry.settings;
                let catch_up = if settings.catch_up {
                    settings.catch_up_limit
                } else {
                    0
                };
                let previous = (slot.next_due, slot.checked_until);
                if first.is_none_or(|first| now - first < due::MISSED_AFTER) {
                    // 都是准点的：没几个，直接算
                    let mut times = match first {
                        Some(first) => match due::collect(
                            schedule,
                            first,
                            now,
                            catch_up,
                            &AtomicBool::new(false),
                        ) {
                            Some(times) => times,
                            None => continue,
                        },
                        None => due::DueTimes { until: now, ..due::DueTimes::default() },
                    };
                    let carried = std::mem::take(&mut slot.carried);
                    due::merge_carried(&mut times, &carried, catch_up, now);
                    // 处理进度等这一段处理完了再写（见 [`Self::handle_due`]）
                    if slot.entry.enabled {
                        slot.next_due = schedule.next_after(times.until);
                    }
                    slot.checked_until = times.until;
                    work.push(DueWork {
                        key: key.clone(),
                        task_name: slot.entry.name.clone(),
                        dir: slot.dir.clone(),
                        keep_runs: settings.keep_runs,
                        times,
                        version: slot.schedule_version,
                        previous,
                        carried,
                    });
                    continue;
                }
                let Some(first) = first else {
                    continue;
                };
                let abort = Arc::new(AtomicBool::new(false));
                slot.computing = Some(abort.clone());
                jobs.push(DueJob {
                    key: key.clone(),
                    schedule: schedule.clone(),
                    first,
                    now,
                    catch_up,
                    version: slot.schedule_version,
                    abort,
                });
            }
        }
        for job in jobs {
            let Some(service) = self.me.upgrade() else {
                break;
            };
            tokio::spawn(async move { service.compute_due(job).await });
        }
        for item in work {
            self.handle_due(item).await;
        }
    }

    /// 在后台线程推算一段错过的时间点，推完交给 [`Self::finish_due`]。
    async fn compute_due(&self, job: DueJob) {
        let DueJob {
            key,
            schedule,
            first,
            now,
            catch_up,
            version,
            abort,
        } = job;
        let flag = abort.clone();
        let times = tokio::task::spawn_blocking(move || {
            due::collect(&schedule, first, now, catch_up, &flag)
                .map(|times| (schedule, times, catch_up))
        })
        .await
        .ok()
        .flatten();
        self.finish_due(&key, version, &abort, times).await;
    }

    /// 后台推算回来：任务还在、定义没变（版本号对得上）才用，然后照常补跑、记错过、触发；
    /// 变过的不用，下一秒按新的定义重新算。处理完才去掉「推算中」，这期间调度不再碰这个任务。
    async fn finish_due(
        &self,
        key: &TaskKey,
        version: u64,
        abort: &Arc<AtomicBool>,
        computed: Option<(Schedule, due::DueTimes, u32)>,
    ) {
        let work = {
            let mut runtime = self.runtime.lock().await;
            let Some(slot) = runtime.tasks.get_mut(key) else {
                return;
            };
            let usable = slot.schedule_version == version
                && slot.entry.enabled
                && !slot.reset_pending
                && slot.accepts_triggers()
                && !abort.load(Ordering::Relaxed)
                && !self.is_restoring(&key.server_id);
            match computed.filter(|_| usable) {
                Some((schedule, mut times, catch_up)) => {
                    let previous = (slot.next_due, slot.checked_until);
                    let carried = std::mem::take(&mut slot.carried);
                    let until = times.until;
                    due::merge_carried(&mut times, &carried, catch_up, until);
                    slot.next_due = schedule.next_after(times.until);
                    slot.checked_until = times.until;
                    Some(DueWork {
                        key: key.clone(),
                        task_name: slot.entry.name.clone(),
                        dir: slot.dir.clone(),
                        keep_runs: slot.entry.settings.keep_runs,
                        times,
                        version,
                        previous,
                        carried,
                    })
                }
                None => None,
            }
        };
        if let Some(work) = work {
            self.handle_due(work).await;
        }
        // 只清自己标的「推算中」：中途被停下、又标了新一轮的，不动别人的
        if let Some(slot) = self.runtime.lock().await.tasks.get_mut(key)
            && slot
                .computing
                .as_ref()
                .is_some_and(|mine| Arc::ptr_eq(mine, abort))
        {
            slot.computing = None;
        }
    }

    /// 处理一段到期的时间点：补跑、照常触发，再把错过的记录和这个任务的处理进度一起写下。
    ///
    /// 每个计划时间开始执行、记成未执行、进了队列、被用户移出时都在数据库里记下
    /// （[`store::PlannedState`]），和可以裁掉的执行记录分开。软件在处理到一半时退出，下次从
    /// 上次写下的进度重新算这一段：处理过的不再执行、不再记成错过，开始了没执行完的恢复时
    /// 记成中断，不自动重来；还没开始的照常补跑或触发。进度写下后，还在排队的仍记着「待开始」，
    /// 退出后重新启动时按补跑、错过的规则重算（[`Slot::carried`](super::Slot::carried)）。
    ///
    /// 进度只越过确认处理完的：这一段有任何一处没做成（这台服务器正在恢复备份、读不出处理过
    /// 哪些、触发时写不进数据库、进度写不下），整段的进度退回去，下一秒重新算。重新算时，数据库
    /// 里处理过的、内存里正在排队和执行的都不再触发。
    async fn handle_due(&self, work: DueWork) {
        let DueWork {
            key,
            task_name,
            dir,
            keep_runs,
            times,
            version,
            previous,
            carried,
        } = work;
        let task_id = key.task_id.as_str();
        let retry = |carried: Vec<DateTime<Utc>>| {
            self.keep_due(&key, version, times.until, previous, carried)
        };
        // 正在恢复备份（或者恢复在等着开始）：不等它，不然别的服务器的调度都跟着等。
        // 恢复完再按错过、补跑的规则算
        let Ok(_gate) = self.restore_gate(&key.server_id).try_read_owned() else {
            retry(carried).await;
            return;
        };
        let first = [
            times.missed.first(),
            times.missed_over.map(|range| range.first),
            times.catch_up.first().copied(),
            times.on_time.first().copied(),
        ]
        .into_iter()
        .flatten()
        .min();
        let database = match self.database(&dir).await {
            Ok(database) => database,
            Err(error) => {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to open the database for due times; will retry");
                retry(carried).await;
                return;
            }
        };
        let mut done = match first {
            Some(first) => match store::planned_done(&database, task_id, first).await {
                Ok(done) => done,
                // 不知道哪些处理过：不能当成都没处理过（会重复执行），等下一次再算
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id, error = %error, "failed to read handled schedule times; will retry");
                    retry(carried).await;
                    return;
                }
            },
            None => HashSet::new(),
        };
        if let Some(slot) = self.runtime.lock().await.tasks.get(&key) {
            done.extend(slot.planned_in_memory());
        }
        let mut missed = if done.is_empty() {
            times.missed
        } else {
            times.missed.without(&done)
        };
        let mut over = times.missed_over;
        let catch_up = times
            .catch_up
            .into_iter()
            .map(|at| (at, TriggerMode::CatchUp));
        let on_time = times.on_time.into_iter().map(|at| (at, TriggerMode::Auto));
        for (at, mode) in catch_up.chain(on_time).filter(|(at, _)| !done.contains(at)) {
            let trigger = match mode {
                TriggerMode::CatchUp => engine::catch_up_trigger(at),
                _ => engine::planned_trigger(at),
            };
            match self.trigger(&key, trigger, mode, Some(version)).await {
                // 补跑；任务这期间被停用了（比如总执行次数用完）的，补不了就记为错过
                Ok(engine::Accepted::Ignored) if mode == TriggerMode::CatchUp => {
                    match over.as_mut() {
                        Some(range) => range.last = range.last.max(at),
                        None => missed.push(at),
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id, error = %error, "scheduled trigger failed; will retry");
                    retry(carried).await;
                    return;
                }
            }
        }
        let missed_run = self.missed_run(&key, &task_name, missed, over).await;
        // 错过的照样记（哪怕这期间因次数用完停用了）；进度按现在的定义写，定时定义变了、
        // 重设过就不动（已经按新定义重设过）。上次在排队、这次处理完了（开始了、记成错过或
        // 未执行、被忽略）的不再是「待开始」，还在队列里的留着。已经删了（或正在删）的什么都不写
        // `write` 为空：不写库。不为空时，`advance_to` 是检查到的时间点推进到哪（为空时进度不动，
        // 只记错过），`resolved` 是处理完、不再是「待开始」的
        let write = {
            let runtime = self.runtime.lock().await;
            match runtime.tasks.get(&key) {
                Some(slot) if !slot.deleting => {
                    let current = slot.schedule_version == version && !slot.reset_pending;
                    let advance_to = slot
                        .progress_point()
                        .filter(|_| current)
                        .map(|_| times.until);
                    let queued: HashSet<DateTime<Utc>> = slot.planned_in_memory().collect();
                    let resolved = carried
                        .iter()
                        .copied()
                        .filter(|at| !queued.contains(at))
                        .collect::<Vec<_>>();
                    Some((advance_to, resolved))
                }
                _ => None,
            }
        };
        if let Some((advance_to, resolved)) = write {
            let written =
                store::finish_due(&database, task_id, missed_run.as_ref(), advance_to, &resolved)
                    .await;
            match written {
                Ok(()) => {
                    if missed_run.is_some()
                        && let Some(keep) = keep_runs
                        && let Err(error) = store::trim_runs(&database, task_id, keep).await
                    {
                        tracing::warn!(target: TARGET, task_id, error = %error, "failed to trim runs");
                    }
                }
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id, error = %error, "failed to record missed runs and the schedule checkpoint; will retry");
                    retry(carried).await;
                    return;
                }
            }
        }
        self.changed(&key.server_id, task_id);
    }

    /// 这一段到期时间没能处理完：内存里的进度退回去（任务定义、进度都没变过时），之后重新算。
    async fn keep_due(
        &self,
        key: &TaskKey,
        version: u64,
        until: DateTime<Utc>,
        previous: (Option<DateTime<Utc>>, DateTime<Utc>),
        carried: Vec<DateTime<Utc>>,
    ) {
        let mut runtime = self.runtime.lock().await;
        if let Some(slot) = runtime.tasks.get_mut(key)
            && slot.schedule_version == version
            && !slot.reset_pending
            && slot.checked_until == until
        {
            (slot.next_due, slot.checked_until) = previous;
            let mut all = carried;
            all.append(&mut slot.carried);
            all.sort();
            all.dedup();
            slot.carried = all;
        }
    }

    /// 一段错过合成的一条记录（错过不发提醒）；没有错过、任务已经删了（或正在删）时为空。
    /// 错过太多（`over`）时不逐个列出，只记头尾。
    async fn missed_run(
        &self,
        key: &TaskKey,
        task_name: &str,
        missed: MissedTimes,
        over: Option<due::MissedRange>,
    ) -> Option<AutomationRun> {
        let (first, last) = match over {
            Some(range) => (range.first, range.last),
            None => (missed.first()?, missed.last()?),
        };
        let alive = self
            .runtime
            .lock()
            .await
            .tasks
            .get(key)
            .is_some_and(|slot| !slot.deleting);
        if !alive {
            return None;
        }
        let mut run =
            engine::new_run(&key.task_id, task_name, engine::schedule_trigger(), first, false);
        run.status = RunStatus::Missed;
        run.finished_at = Some(last);
        if over.is_some() {
            run.missed_over = Some(due::MISSED_MAX);
        } else {
            run.missed = missed.into_segments();
        }
        Some(run)
    }

    /// 把重设过的检查到的时间点写进数据库（`server_id` 为空时所有服务器的）。检查到的时间点只有
    /// 两处写：这里（重设）和处理完一段到期时间时（[`store::finish_due`]）；重设写下之前这个任务
    /// 不开始新的一段，两处按先后写，不会互相盖掉。写不下的留着，下一秒再写。
    pub(super) async fn write_resets(&self, server_id: Option<&str>) {
        let _one_at_a_time = self.reset_lock.lock().await;
        // 任务、目录、要记的检查到的时间点、还在队列里的计划时间
        type Reset = (TaskKey, PathBuf, Option<DateTime<Utc>>, Vec<DateTime<Utc>>);
        let resets: Vec<Reset> = {
            let mut runtime = self.runtime.lock().await;
            runtime
                .tasks
                .iter_mut()
                .filter(|(key, slot)| {
                    slot.reset_pending && server_id.is_none_or(|id| key.server_id == id)
                })
                .map(|(key, slot)| {
                    slot.reset_pending = false;
                    let queued = slot.planned_in_memory().collect();
                    (key.clone(), slot.dir.clone(), slot.progress_point(), queued)
                })
                .collect()
        };
        for (key, dir, at, queued) in resets {
            let task_id = key.task_id.as_str();
            let result = match self.database(&dir).await {
                Ok(database) => store::reset_progress(&database, task_id, at, &queued)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to save schedule checkpoint; will retry");
                if let Some(slot) = self.runtime.lock().await.tasks.get_mut(&key) {
                    slot.reset_pending = true;
                }
            }
        }
    }
}

/// 放到后台推算的一段到期时间点（见 [`CoreAutomationService::fire_due`]）。
struct DueJob {
    key: TaskKey,
    schedule: Schedule,
    first: DateTime<Utc>,
    now: DateTime<Utc>,
    catch_up: u32,
    /// 发起时任务的定时定义版本（[`Slot::schedule_version`](super::Slot::schedule_version)）。
    version: u64,
    abort: Arc<AtomicBool>,
}

/// 一个任务这次要处理的到期时间点。
struct DueWork {
    key: TaskKey,
    task_name: String,
    dir: PathBuf,
    keep_runs: Option<u32>,
    times: due::DueTimes,
    /// 算这一段时任务的定时定义版本（[`Slot::schedule_version`](super::Slot::schedule_version)）。
    version: u64,
    /// 算这一段之前的下一次时间和检查到的时间点：处理不了时退回去（[`CoreAutomationService::keep_due`]）。
    previous: (Option<DateTime<Utc>>, DateTime<Utc>),
    /// 这一段里并进来的、上次退出时还在排队的计划时间（[`Slot::carried`](super::Slot::carried)）。
    carried: Vec<DateTime<Utc>>,
}
