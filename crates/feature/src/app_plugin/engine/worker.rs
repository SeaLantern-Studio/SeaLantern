//! 每个启用周期有独立的广播游标，顺序执行回调。慢插件只丢弃自己的积压。
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use super::PluginEngine;
use crate::app_plugin::ServerLifecycleEvent;

pub(in crate::app_plugin) struct EventWorker {
    active: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

impl EventWorker {
    fn start_inner(
        engine: Arc<PluginEngine>,
        mut rx: broadcast::Receiver<ServerLifecycleEvent>,
        active: Arc<AtomicBool>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let event = match rx.recv().await {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(plugin_id = %engine.plugin_id, skipped, "plugin event queue lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let plugin = engine.clone();
                let enabled = active.clone();
                let result = tokio::task::spawn_blocking(move || {
                    // 已提交到阻塞线程池的任务不会因 abort 自动取消。
                    let Ok(_execution) = plugin.execution.lock() else { return };
                    if enabled.load(Ordering::Acquire)
                        && let Err(error) = plugin.run_with_execution_budget("server_event", || {
                            plugin.callbacks.deliver(&plugin.lua, event, &enabled)
                        })
                    {
                        tracing::warn!(plugin_id = %plugin.plugin_id, kind = error.kind(), "plugin event callback failed");
                    }
                }).await;
                if result.is_err() {
                    tracing::error!(plugin_id = %engine.plugin_id, "plugin event worker failed");
                    break;
                }
            }
        })
    }

    pub(in crate::app_plugin) fn start(
        engine: Arc<PluginEngine>,
        rx: broadcast::Receiver<ServerLifecycleEvent>,
    ) -> Self {
        let active = Arc::new(AtomicBool::new(true));
        let task = Self::start_inner(engine, rx, active.clone());
        Self { active, task }
    }
}

impl Drop for EventWorker {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.task.abort();
    }
}
