//! 资源占用的推送（Tauri 宿主侧）。
//!
//! 采样由 application 层的 [`ResourceMonitor`] 统一进行，这里把结果转发成前端事件
//! `resource-sample`，并记着界面正在看什么：没人看时采样就停下。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sealantern_application::service::{ResourceMonitor, ResourceWatch};
use tauri::{AppHandle, Emitter, async_runtime::spawn};
use tokio::sync::broadcast::error::RecvError;

/// 界面上正在进行的查看，按编号记录。
#[derive(Default)]
pub struct ResourceWatches {
    entries: Mutex<(u64, HashMap<u64, ResourceWatch>)>,
}

impl ResourceWatches {
    fn lock(&self) -> MutexGuard<'_, (u64, HashMap<u64, ResourceWatch>)> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 记下一个查看，返回它的编号。
    pub fn add(&self, watch: ResourceWatch) -> u64 {
        let mut entries = self.lock();
        entries.0 += 1;
        let id = entries.0;
        entries.1.insert(id, watch);
        id
    }

    /// 结束一个查看；已经结束的忽略。
    pub fn remove(&self, id: u64) {
        self.lock().1.remove(&id);
    }

    /// 结束全部。页面重新加载或窗口关掉时，之前的页面来不及自己结束。
    pub fn clear(&self) {
        self.lock().1.clear();
    }
}

/// 把采样结果转发给前端，一直运行到软件退出。
pub fn forward_resource_samples(app_handle: AppHandle, monitor: &Arc<ResourceMonitor>) {
    let mut samples = monitor.subscribe();
    spawn(async move {
        loop {
            match samples.recv().await {
                Ok(sample) => {
                    if let Err(error) = app_handle.emit("resource-sample", sample.as_ref()) {
                        tracing::error!(
                            target: "sealantern.tauri.resource",
                            error = %error,
                            "failed to emit resource sample"
                        );
                    }
                }
                // 每次都是完整的最新数据，漏掉几次不要紧
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });
}
