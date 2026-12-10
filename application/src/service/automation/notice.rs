//! 提醒的广播。
//!
//! 软件启动时，调度器在宿主开始转发提醒之前就已经在跑了（`AppServices::build()` 里启动，
//! 桌面端之后才订阅）。广播在没人订阅时直接丢消息，所以这期间发出的提醒会丢。
//! 这里不改启动顺序，而是让提醒先存着：宿主把转发接好之后调用 [`Notices::ready`]，
//! 再把存着的提醒广播出去，之后直接广播。
//!
//! 由宿主明确说“准备好了”，而不是“有人订阅就算准备好了”：订阅之后宿主可能还有事要做
//! （桌面端要先接住通知的点击），而且随手订阅一下也不该把存着的提醒带走。
//! 补发是广播，只有说准备好之前已经订阅的才收得到；之后再说准备好不再补发。
//!
//! 一直没人说准备好时（网页模式现在没有提醒的消费者），每条最多存 [`HOLD`]，不会越积越多。

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use sealantern_contract::automation::AutomationNotice;
use tokio::sync::broadcast;
use tokio::time::Instant;

/// 宿主准备好之前，一条提醒最多存多久。启动时宿主只晚几毫秒，用不了这么久（用户定的 5 秒）。
const HOLD: Duration = Duration::from_secs(5);
/// 广播容量，也是最多存几条：补发时一次发出超过容量的，订阅方也只收得到最后这些。
const CAPACITY: usize = 64;

pub(super) struct Notices {
    sender: broadcast::Sender<AutomationNotice>,
    /// 宿主准备好之前存着的提醒和存入时间；准备好之后为空。
    /// 发送和补发都在这把锁里，补发期间新来的提醒不会插到前面去。
    pending: Mutex<Option<VecDeque<(Instant, AutomationNotice)>>>,
}

impl Notices {
    pub(super) fn new() -> Self {
        Self {
            sender: broadcast::channel(CAPACITY).0,
            pending: Mutex::new(Some(VecDeque::new())),
        }
    }

    pub(super) fn send(&self, notice: AutomationNotice) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        match pending.as_mut() {
            Some(queue) => {
                let now = Instant::now();
                while queue
                    .front()
                    .is_some_and(|(at, _)| now.duration_since(*at) > HOLD)
                    || queue.len() >= CAPACITY
                {
                    queue.pop_front();
                }
                queue.push_back((now, notice));
            }
            None => {
                let _ = self.sender.send(notice);
            }
        }
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<AutomationNotice> {
        self.sender.subscribe()
    }

    /// 宿主已经订阅、可以收提醒了：广播存着的（存了不到 [`HOLD`] 的），之后不再存。
    pub(super) fn ready(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(queue) = pending.take() else {
            return;
        };
        let now = Instant::now();
        for (at, notice) in queue {
            if now.duration_since(at) <= HOLD {
                let _ = self.sender.send(notice);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(title: &str) -> AutomationNotice {
        AutomationNotice::Message {
            server_id: "s".into(),
            task_id: "t".into(),
            task_name: "任务".into(),
            run_id: "r".into(),
            title: title.into(),
            body: String::new(),
        }
    }

    #[test]
    fn notices_wait_for_the_host_to_be_ready() {
        let notices = Notices::new();
        notices.send(message("a"));
        let mut early = notices.subscribe();
        assert!(early.try_recv().is_err(), "还没说准备好就不发");

        notices.ready();
        assert_eq!(early.try_recv().unwrap(), message("a"));

        // 准备好之后直接广播；之后订阅的收不到补发
        let mut late = notices.subscribe();
        notices.send(message("b"));
        assert_eq!(early.try_recv().unwrap(), message("b"));
        assert_eq!(late.try_recv().unwrap(), message("b"));
        assert!(late.try_recv().is_err());

        // 再说一次准备好什么也不做
        notices.ready();
        assert!(early.try_recv().is_err());
    }

    #[test]
    fn notices_held_too_long_are_dropped() {
        let notices = Notices::new();
        let stale = Instant::now()
            .checked_sub(HOLD + Duration::from_secs(1))
            .unwrap();
        notices
            .pending
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .push_back((stale, message("old")));
        notices.send(message("new"));
        let mut receiver = notices.subscribe();
        notices.ready();
        assert_eq!(receiver.try_recv().unwrap(), message("new"));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn at_most_capacity_notices_are_held() {
        let notices = Notices::new();
        for index in 0..CAPACITY + 3 {
            notices.send(message(&index.to_string()));
        }
        let mut receiver = notices.subscribe();
        notices.ready();
        assert_eq!(receiver.try_recv().unwrap(), message("3"));
    }
}
