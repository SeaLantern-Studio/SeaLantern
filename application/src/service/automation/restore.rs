//! 恢复备份时停下这台服务器的自动任务（见 [`crate::service::RestoreHook`]）。
//!
//! 恢复会改变服务器的状态，自动任务没有理由接着跑，恢复优先：
//! - 恢复开始前：这台服务器不再开始新的执行（手动、自动、补跑、排队的转为执行都不行），
//!   排队的移出，正在执行的取消（不能中途停的那一步做完再停），正在推算的错过时间作废；
//!   等这些执行和处理进度的写入都结束（它们拿着这台服务器的「门」的读锁，恢复拿写锁），
//!   恢复才替换文件，旧执行不会把记录写进被换掉的旧数据库。
//! - 恢复结束（成功或失败）后：按现在的文件和数据库重新读这台服务器的任务和次数，
//!   处理进度按软件现在的写回去（备份里记着的不算），再放开。之后到期的照常按错过、补跑的
//!   规则处理。
//! - 已经开始、不能中途停的「停服务器、备份、再启动」：备份照常写完，但不再启动服务器，
//!   恢复照样在服务器停着时才做（见 `engine` 的备份动作）。
//! - 恢复期间这台服务器的任务不能新建、修改、删除、启用停用：文件所在的目录马上要被换掉，
//!   改了也会丢。
//!
//! 只停这一台服务器，别的服务器照常；任务的启用状态不变。

use std::collections::HashMap;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{OwnedRwLockWriteGuard, RwLock};

use super::{AutomationHost, CoreAutomationService, TARGET};
use crate::service::RestoreHook;

/// 停下等执行结束的时候，隔多久再看一次有没有漏掉的（停下前一刻刚开始的）。
const SWEEP_EVERY: Duration = Duration::from_millis(200);

/// 恢复期间拿着：放掉时这台服务器才重新开始执行。
pub(super) struct RestorePause {
    server_id: String,
    restoring: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    _gate: OwnedRwLockWriteGuard<()>,
}

impl Drop for RestorePause {
    fn drop(&mut self) {
        let mut restoring = self
            .restoring
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = restoring.get_mut(&self.server_id) {
            *count -= 1;
            if *count == 0 {
                restoring.remove(&self.server_id);
            }
        }
    }
}

impl<H: AutomationHost> CoreAutomationService<H> {
    /// 这台服务器是不是正在恢复备份。
    pub(super) fn is_restoring(&self, server_id: &str) -> bool {
        self.restoring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(server_id)
    }

    /// 这台服务器的门：执行和写处理进度时拿读锁，恢复备份时拿写锁。
    pub(super) fn restore_gate(&self, server_id: &str) -> Arc<RwLock<()>> {
        self.restore_gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(server_id.to_owned())
            .or_default()
            .clone()
    }

    /// 停下这台服务器的自动任务，等它们的执行和写入都结束后返回。
    pub(super) async fn pause_for_restore(&self, server_id: &str) -> RestorePause {
        *self
            .restoring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(server_id.to_owned())
            .or_default() += 1;
        // 等正在改的任务文件写完（之后再改的看得到标记，会被拒绝），恢复复制目录时不会复制到一半
        drop(self.sync_lock.lock().await);
        let gate = self.restore_gate(server_id);
        let mut write = Box::pin(gate.write_owned());
        let guard = loop {
            // 标上之前一刻刚开始的执行这次可能没扫到：每隔一会儿再扫一次，直到都结束
            self.stop_runs_for_restore(server_id).await;
            tokio::select! {
                guard = &mut write => break guard,
                _ = tokio::time::sleep(SWEEP_EVERY) => {}
            }
        };
        tracing::info!(target: TARGET, server_id, "automation paused for backup restore");
        RestorePause {
            server_id: server_id.to_owned(),
            restoring: self.restoring.clone(),
            _gate: guard,
        }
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
                if let Some(computing) = &slot.computing {
                    computing.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        if changed {
            self.changed(server_id, "");
        }
    }

    /// 恢复结束（成功或失败）后：次数按现在的数据库重新读，任务按现在的文件重新读。
    pub(super) async fn reload_after_restore(&self, server_id: &str) {
        {
            let mut runtime = self.runtime.lock().await;
            for (key, slot) in runtime.tasks.iter_mut() {
                if key.server_id == server_id {
                    slot.started = None;
                    // 数据库可能换成了备份里的：处理进度按软件现在的写进去，备份里记着的
                    // 计划时间状态（那时排队的等）不再算数，免得重新启动后补跑早就处理过的
                    slot.checked_dirty = true;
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
        self.save_checkpoints().await;
        self.changed(server_id, "");
    }
}

#[async_trait]
impl<H: AutomationHost> RestoreHook for CoreAutomationService<H> {
    async fn before_restore(&self, server_id: &str) -> Box<dyn Send> {
        Box::new(self.pause_for_restore(server_id).await)
    }

    async fn after_restore(&self, server_id: &str) {
        self.reload_after_restore(server_id).await;
    }
}
