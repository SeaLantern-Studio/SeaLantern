//! 下载连接数上限：总连接数、单服务器连接数。
//!
//! 每条下载连接（从发出请求到断开）都要先拿到一个名额。名额不够时连接
//! 排队，任务不会因此失败。
//!
//! - 总连接数限制全部任务合计；单服务器连接数按下载地址的主机名和端口
//!   计数（不看重定向之后的地址）。
//! - 任务自己的连接数上限超过单服务器连接数时（下载页临时填了更大的值），
//!   这个任务不受单服务器连接数限制，但它的连接照样计入该服务器的计数。
//! - 每个任务的第一条连接（以及连接全断开后重新连的那一条）优先：
//!   有任务在等第一条连接时，别的任务不能为了加连接占用它要的名额。
//!
//! 上限由上层在启动和设置修改时通过 [`apply_connection_limits`] 下发，
//! 改了之后对新开的连接立刻生效，已有的连接不受影响。

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use sealantern_contract::download::DownloadConnectionLimits;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

static GLOBAL_LIMITER: LazyLock<Arc<ConnectionLimiter>> =
    LazyLock::new(|| Arc::new(ConnectionLimiter::new(DownloadConnectionLimits::default())));

/// 全局下载管理器使用的连接数限制器。
pub(crate) fn global_limiter() -> Arc<ConnectionLimiter> {
    Arc::clone(&GLOBAL_LIMITER)
}

/// 应用新的连接数上限（由上层在加载和修改设置后调用）。
///
/// 不满足约束的值（应在保存设置前就被拒绝）会被忽略并记录警告。
pub fn apply_connection_limits(limits: DownloadConnectionLimits) {
    if let Err(error) = limits.validate() {
        tracing::warn!(
            target: crate::observability::DOWNLOAD_TARGET,
            reason = error.message(),
            "ignoring invalid download connection limits"
        );
        return;
    }
    GLOBAL_LIMITER.set_limits(limits);
}

/// 当前生效的连接数上限。
pub fn connection_limits() -> DownloadConnectionLimits {
    GLOBAL_LIMITER.limits()
}

#[derive(Debug, Default)]
struct HostCount {
    used: usize,
    /// 在等第一条连接的任务数。
    waiting: usize,
}

#[derive(Debug)]
struct State {
    limits: DownloadConnectionLimits,
    used: usize,
    waiting: usize,
    hosts: HashMap<Arc<str>, HostCount>,
    /// 同时占用名额的峰值（测试用）。
    #[cfg(test)]
    peak: usize,
}

impl State {
    /// 这个服务器已经没有连接、也没有任务在等时，从表里删掉。
    fn remove_host_if_unused(&mut self, host: &Arc<str>) {
        if self
            .hosts
            .get(host)
            .is_some_and(|count| count.used == 0 && count.waiting == 0)
        {
            self.hosts.remove(host);
        }
    }
}

/// 连接数限制器。
#[derive(Debug)]
pub(crate) struct ConnectionLimiter {
    state: Mutex<State>,
    /// 名额释放或上限变化时递增，排队的连接据此重试。
    changed: watch::Sender<u64>,
}

impl ConnectionLimiter {
    pub(crate) fn new(limits: DownloadConnectionLimits) -> Self {
        Self {
            state: Mutex::new(State {
                limits,
                used: 0,
                waiting: 0,
                hosts: HashMap::new(),
                #[cfg(test)]
                peak: 0,
            }),
            changed: watch::Sender::new(0),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// 一个任务的连接数上限：任务自己给了就用它，否则用设置里的单任务连接数；
    /// 至少 1。
    pub(crate) fn task_max(&self, own: Option<usize>) -> usize {
        own.unwrap_or_else(|| self.limits().per_task).max(1)
    }

    pub(crate) fn limits(&self) -> DownloadConnectionLimits {
        self.state().limits
    }

    pub(crate) fn set_limits(&self, limits: DownloadConnectionLimits) {
        self.state().limits = limits;
        self.bump();
    }

    /// 名额释放或上限变化的通知。
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// 尝试拿一个名额。
    ///
    /// - `task_max`：这个任务自己的连接数上限，超过单服务器连接数时不受它限制；
    /// - `priority`：这是任务的第一条连接（或连接全断开后重连的那一条），
    ///   可以用掉为排队的第一条连接留出的名额。
    pub(crate) fn try_acquire(
        self: &Arc<Self>,
        host: &Arc<str>,
        task_max: usize,
        priority: bool,
    ) -> Option<ConnectionPermit> {
        let mut guard = self.state();
        let state = &mut *guard;
        let limits = state.limits;
        let reserve_total = if priority { 0 } else { state.waiting };
        if state.used + 1 + reserve_total > limits.total {
            return None;
        }
        let exempt = task_max > limits.per_server;
        let count = state.hosts.entry(Arc::clone(host)).or_default();
        let reserve_host = if priority { 0 } else { count.waiting };
        if !exempt && count.used + 1 + reserve_host > limits.per_server {
            state.remove_host_if_unused(host);
            return None;
        }
        count.used += 1;
        state.used += 1;
        #[cfg(test)]
        {
            state.peak = state.peak.max(state.used);
        }
        Some(ConnectionPermit {
            limiter: Arc::clone(self),
            host: Arc::clone(host),
        })
    }

    /// 登记“有任务在等第一条连接”，返回的凭据释放时注销。
    pub(crate) fn wait_first(self: &Arc<Self>, host: &Arc<str>) -> FirstConnectionWait {
        let mut guard = self.state();
        let state = &mut *guard;
        state.waiting += 1;
        state.hosts.entry(Arc::clone(host)).or_default().waiting += 1;
        FirstConnectionWait {
            limiter: Arc::clone(self),
            host: Arc::clone(host),
        }
    }

    /// 等到拿到第一条连接的名额；`cancel` 触发时返回 `None`。
    pub(crate) async fn acquire_first(
        self: &Arc<Self>,
        host: &Arc<str>,
        task_max: usize,
        cancel: &CancellationToken,
    ) -> Option<ConnectionPermit> {
        let mut changed = self.subscribe();
        let mut wait = None;
        loop {
            changed.mark_unchanged();
            if let Some(permit) = self.try_acquire(host, task_max, true) {
                return Some(permit);
            }
            wait.get_or_insert_with(|| self.wait_first(host));
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                result = changed.changed() => {
                    // 发送端随限制器一起存活，不会关闭。
                    let _ = result;
                }
            }
        }
    }

    fn release(&self, host: &Arc<str>) {
        {
            let mut guard = self.state();
            let state = &mut *guard;
            state.used -= 1;
            if let Some(count) = state.hosts.get_mut(host) {
                count.used -= 1;
            }
            state.remove_host_if_unused(host);
        }
        self.bump();
    }

    fn stop_waiting(&self, host: &Arc<str>) {
        {
            let mut guard = self.state();
            let state = &mut *guard;
            state.waiting -= 1;
            if let Some(count) = state.hosts.get_mut(host) {
                count.waiting -= 1;
            }
            state.remove_host_if_unused(host);
        }
        self.bump();
    }

    #[cfg(test)]
    pub(crate) fn in_use(&self) -> usize {
        self.state().used
    }

    #[cfg(test)]
    pub(crate) fn peak(&self) -> usize {
        self.state().peak
    }
}

/// 一条连接占用的名额，释放时归还。
#[derive(Debug)]
pub(crate) struct ConnectionPermit {
    limiter: Arc<ConnectionLimiter>,
    host: Arc<str>,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.limiter.release(&self.host);
    }
}

/// 正在等第一条连接的登记。
#[derive(Debug)]
pub(crate) struct FirstConnectionWait {
    limiter: Arc<ConnectionLimiter>,
    host: Arc<str>,
}

impl Drop for FirstConnectionWait {
    fn drop(&mut self) {
        self.limiter.stop_waiting(&self.host);
    }
}

/// 下载地址的“服务器”：主机名加端口。
pub(crate) fn server_key(url: &url::Url) -> Option<Arc<str>> {
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    Some(Arc::from(format!("{}:{port}", host.to_ascii_lowercase())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limiter(total: usize, per_task: usize, per_server: usize) -> Arc<ConnectionLimiter> {
        Arc::new(ConnectionLimiter::new(DownloadConnectionLimits { total, per_task, per_server }))
    }

    fn host(name: &str) -> Arc<str> {
        Arc::from(name)
    }

    #[test]
    fn per_server_and_total_limits_apply() {
        let limiter = limiter(3, 2, 2);
        let (a, b) = (host("a:80"), host("b:80"));
        let a1 = limiter.try_acquire(&a, 2, false).unwrap();
        let _a2 = limiter.try_acquire(&a, 2, false).unwrap();
        assert!(limiter.try_acquire(&a, 2, false).is_none(), "单服务器已满");
        let _b1 = limiter.try_acquire(&b, 2, false).unwrap();
        assert!(limiter.try_acquire(&b, 2, false).is_none(), "总数已满");
        drop(a1);
        assert!(limiter.try_acquire(&b, 2, false).is_some());
    }

    #[test]
    fn a_task_above_the_server_limit_is_exempt_but_still_counted() {
        let limiter = limiter(64, 8, 2);
        let a = host("a:80");
        let held: Vec<_> = (0..4)
            .map(|_| limiter.try_acquire(&a, 4, false).unwrap())
            .collect();
        assert_eq!(held.len(), 4);
        assert!(limiter.try_acquire(&a, 2, false).is_none(), "其他任务要等这个服务器的名额");
    }

    #[test]
    fn waiting_first_connections_come_before_extra_ones() {
        let limiter = limiter(2, 2, 2);
        let a = host("a:80");
        let first = limiter.try_acquire(&a, 2, true).unwrap();
        let wait = limiter.wait_first(&a);
        assert!(limiter.try_acquire(&a, 2, false).is_none(), "留给在等第一条连接的任务");
        let second = limiter.try_acquire(&a, 2, true).unwrap();
        drop(wait);
        drop((first, second));
        assert_eq!(limiter.in_use(), 0);
    }

    #[tokio::test]
    async fn first_connection_waits_for_a_free_slot() {
        let limiter = limiter(1, 1, 1);
        let a = host("a:80");
        let held = limiter.try_acquire(&a, 1, true).unwrap();
        let cancel = CancellationToken::new();
        let waiter = {
            let (limiter, a, cancel) = (Arc::clone(&limiter), Arc::clone(&a), cancel.clone());
            tokio::spawn(async move { limiter.acquire_first(&a, 1, &cancel).await.is_some() })
        };
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        drop(held);
        assert!(waiter.await.unwrap());
    }

    #[tokio::test]
    async fn raised_limits_take_effect_for_new_connections() {
        let limiter = limiter(1, 1, 1);
        let a = host("a:80");
        let _held = limiter.try_acquire(&a, 1, true).unwrap();
        assert!(limiter.try_acquire(&a, 1, true).is_none());
        limiter.set_limits(DownloadConnectionLimits { total: 2, per_task: 1, per_server: 2 });
        assert!(limiter.try_acquire(&a, 1, true).is_some());
    }

    #[test]
    fn server_key_uses_host_and_port() {
        let key = |u: &str| server_key(&url::Url::parse(u).unwrap()).unwrap();
        assert_eq!(&*key("https://Example.com/a"), "example.com:443");
        assert_eq!(&*key("http://example.com:8080/a"), "example.com:8080");
    }
}
