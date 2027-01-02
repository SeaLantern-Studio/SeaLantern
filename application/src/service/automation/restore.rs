//! 恢复备份时停下这台服务器的自动任务（见 [`crate::service::RestoreHook`]）。
//!
//! 恢复会改变服务器的状态，自动任务没有理由接着跑，恢复优先：
//! - 收到恢复请求、还在检查和解出备份时：任务照常执行（备份坏了不打断它们），只有自动任务
//!   要开服（启动、重启、备份完再启动）时先等检查结果：检查不通过照常开服，通过了就不开。
//! - 检查通过、恢复开始前：这台服务器不再开始新的执行（手动、自动、补跑、排队的转为执行都
//!   不行），排队的移出，正在执行的取消（不能中途停的那一步做完再停），正在推算的错过时间作废；
//!   等这些执行和处理进度的写入都结束（它们拿着这台服务器的「门」的读锁，恢复拿写锁），
//!   恢复才替换文件，旧执行不会把记录写进被换掉的旧数据库。
//! - 恢复结束（成功或失败）后：按现在的文件和数据库重新读这台服务器的任务和次数，
//!   处理进度按软件现在的写回去（备份里记着的不算），再放开。之后到期的照常按错过、补跑的
//!   规则处理。
//! - 恢复期间这台服务器的任务不能新建、修改、删除、启用停用：文件所在的目录马上要被换掉，
//!   改了也会丢。
//!
//! 只停这一台服务器，别的服务器照常；任务的启用状态不变。这些先后都由每台服务器一个
//! [`ServerRestore`] 决定，别处只问它。

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedRwLockWriteGuard, RwLock, watch};

use super::{AutomationHost, CoreAutomationService, TARGET};
use crate::service::RestoreHook;

/// 停下等执行结束的时候，隔多久再看一次有没有漏掉的（停下前一刻刚开始的）。
const SWEEP_EVERY: Duration = Duration::from_millis(200);

/// 一台服务器的恢复备份进展（同一台可能同时有几次请求）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RestoreState {
    /// 在检查、解出备份的恢复请求。
    preparing: usize,
    /// 检查通过、已经停下自动任务的恢复。
    paused: usize,
}

/// 一台服务器的恢复备份和自动任务开服的先后，只在这里决定。
pub(super) struct ServerRestore {
    state: watch::Sender<RestoreState>,
    /// 执行和写处理进度时拿读锁，恢复替换文件前拿写锁，等它们都结束。
    gate: Arc<RwLock<()>>,
    /// 自动任务开服时一直拿着到启动调用返回；登记恢复请求也要拿：看过没有恢复、正在开服的
    /// 这一下不会插进恢复请求，恢复请求也不会在开服到一半时开始检查服务器停没停。
    starting: Arc<Mutex<()>>,
}

impl ServerRestore {
    fn new() -> Self {
        Self {
            state: watch::channel(RestoreState::default()).0,
            gate: Arc::new(RwLock::new(())),
            starting: Arc::new(Mutex::new(())),
        }
    }
}

/// 自动任务这次不能开服。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartBlocked {
    /// 恢复备份检查通过，要停下这台服务器：不开服，这次执行会被取消。
    Restoring,
    /// 等检查结果时这次执行被取消了。
    Cancelled,
}

/// 拿着的开服许可（[`CoreAutomationService::may_start`]），拿到启动调用返回。
pub(super) type StartPermit = OwnedMutexGuard<()>;

/// 恢复请求还在检查、解出备份时拿着；放掉（检查不通过、恢复结束）时在等的开服接着做。
pub(super) struct RestoreRequest {
    restore: Arc<ServerRestore>,
}

impl Drop for RestoreRequest {
    fn drop(&mut self) {
        self.restore.state.send_modify(|state| state.preparing -= 1);
    }
}

/// 恢复期间拿着：放掉时这台服务器才重新开始执行。
pub(super) struct RestorePause {
    restore: Arc<ServerRestore>,
    _gate: OwnedRwLockWriteGuard<()>,
}

impl Drop for RestorePause {
    fn drop(&mut self) {
        self.restore.state.send_modify(|state| state.paused -= 1);
    }
}

impl<H: AutomationHost> CoreAutomationService<H> {
    fn server_restore(&self, server_id: &str) -> Arc<ServerRestore> {
        self.restores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(server_id.to_owned())
            .or_insert_with(|| Arc::new(ServerRestore::new()))
            .clone()
    }

    /// 这台服务器的自动任务是不是因为恢复备份停着。
    pub(super) fn is_restoring(&self, server_id: &str) -> bool {
        self.server_restore(server_id).state.borrow().paused > 0
    }

    /// 这台服务器的门：执行和写处理进度时拿读锁，恢复备份时拿写锁。
    pub(super) fn restore_gate(&self, server_id: &str) -> Arc<RwLock<()>> {
        self.server_restore(server_id).gate.clone()
    }

    /// 自动任务要开服：有恢复请求在检查时先等结果。可以开服时返回的许可要拿到启动调用返回。
    /// `cancelled` 完成时不再等（执行被取消）。
    pub(super) async fn may_start(
        &self,
        server_id: &str,
        cancelled: impl std::future::Future<Output = ()>,
    ) -> Result<StartPermit, StartBlocked> {
        let restore = self.server_restore(server_id);
        let mut changes = restore.state.subscribe();
        tokio::pin!(cancelled);
        loop {
            let starting = restore.starting.clone().lock_owned().await;
            let state = *changes.borrow_and_update();
            if state.paused > 0 {
                return Err(StartBlocked::Restoring);
            }
            if state.preparing == 0 {
                return Ok(starting);
            }
            drop(starting);
            tokio::select! {
                _ = changes.changed() => {}
                _ = &mut cancelled => return Err(StartBlocked::Cancelled),
            }
        }
    }

    /// 收到恢复请求，开始检查备份：之后自动任务开服先等结果。正在开服的先让它做完。
    pub(super) async fn request_restore(&self, server_id: &str) -> RestoreRequest {
        let restore = self.server_restore(server_id);
        let _starting = restore.starting.lock().await;
        restore.state.send_modify(|state| state.preparing += 1);
        RestoreRequest { restore: restore.clone() }
    }

    /// 停下这台服务器的自动任务，等它们的执行和写入都结束后返回。
    pub(super) async fn pause_for_restore(&self, server_id: &str) -> RestorePause {
        let restore = self.server_restore(server_id);
        // 先标上：在等检查结果的开服马上知道不开了，执行结束、放开门
        restore.state.send_modify(|state| state.paused += 1);
        // 等正在改的任务文件写完（之后再改的看得到标记，会被拒绝），恢复复制目录时不会复制到一半
        drop(self.sync_lock.lock().await);
        let mut write = Box::pin(restore.gate.clone().write_owned());
        let guard = loop {
            // 标上之前一刻刚开始的执行这次可能没扫到：每隔一会儿再扫一次，直到都结束
            self.stop_runs_for_restore(server_id).await;
            tokio::select! {
                guard = &mut write => break guard,
                _ = tokio::time::sleep(SWEEP_EVERY) => {}
            }
        };
        tracing::info!(target: TARGET, server_id, "automation paused for backup restore");
        RestorePause { restore, _gate: guard }
    }

    /// 排队的移出，正在执行的取消，正在推算的错过时间作废。
    async fn stop_runs_for_restore(&self, server_id: &str) {
        let mut changed = false;
        {
            let mut runtime = self.runtime.lock().await;
            for (key, slot) in runtime.tasks.iter_mut() {
                if key.server_id != server_id {
                    continue;
                }
                if !slot.queue.is_empty() {
                    slot.queue.clear();
                    changed = true;
                }
                if let Some(active) = &slot.active
                    && !*active.cancel.borrow()
                {
                    // 记录上写明是因为恢复备份取消的，和手动取消区分
                    active
                        .for_restore
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = active.cancel.send(true);
                    changed = true;
                }
                slot.stop_computing();
            }
        }
        if changed {
            self.changed(server_id, "");
        }
    }

    /// 恢复结束（成功或失败）后：次数按现在的数据库重新读，任务按现在的文件重新读，这台服务器
    /// 的处理进度按软件现在的重新写下（数据库可能换成了备份里的）。
    pub(super) async fn reload_after_restore(&self, server_id: &str) {
        {
            let mut runtime = self.runtime.lock().await;
            for (key, slot) in runtime.tasks.iter_mut() {
                if key.server_id == server_id {
                    slot.started = None;
                    // 备份里记着的计划时间状态（那时排队的等）不再算数，免得重新启动后补跑
                    // 早就处理过的
                    slot.reset_pending = true;
                    slot.carried.clear();
                }
            }
        }
        match self.server_dir(server_id).await {
            Ok(dir) => {
                if let Err(error) = self.sync_server(server_id, &dir).await {
                    tracing::warn!(target: TARGET, server_id, error = %error, "failed to reload automation tasks after restore");
                }
            }
            Err(error) => {
                tracing::warn!(target: TARGET, server_id, error = %error, "server not found after restore");
            }
        }
        self.write_resets(Some(server_id)).await;
        self.changed(server_id, "");
    }
}

#[async_trait]
impl<H: AutomationHost> RestoreHook for CoreAutomationService<H> {
    async fn restore_requested(&self, server_id: &str) -> Box<dyn Send> {
        Box::new(self.request_restore(server_id).await)
    }

    async fn before_restore(&self, server_id: &str) -> Box<dyn Send> {
        Box::new(self.pause_for_restore(server_id).await)
    }

    async fn after_restore(&self, server_id: &str) {
        self.reload_after_restore(server_id).await;
    }
}
