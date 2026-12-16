//! 自动任务在桌面端的提醒处理：前台判断、页面不在时存着页面提示，以及点开自动任务发的
//! 系统通知之后打开对应记录。
//!
//! - 页面提示要页面在、看得见时才弹（[`PageNotices`]）：页面还没开始监听（刚启动）、
//!   窗口关到托盘、最小化、轻量模式（页面已销毁）时先存着，窗口重新显示、页面重新加载后
//!   再弹出。最多存 4 条，同一个任务只留最新的一条，超过 2 小时的不再弹（用户定）。
//!
//! - 软件在前台（主窗口显示且有焦点）时，提醒改成页面提示；判断在事件转发里做
//!   （`adapter::tauri::events::automation`），这里只回答“在不在前台”（[`is_foreground`]）；
//! - 系统通知由通用的通知模块发（[`super::notification`]）。点开自动任务的通知后显示主窗口
//!   （轻量模式下会重建窗口），要打开的记录先存在 [`AutomationNoticeState`] 里，前端起来后
//!   或收到 `automation-open` 事件时用 `take_automation_open_target` 取走，再切到对应页面。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sealantern_contract::automation::{AutomationNoticeView, OpenTarget};
use tauri::{AppHandle, Emitter, Manager};

use super::notification;
use super::window_state::MAIN_WINDOW_LABEL;

const TARGET: &str = "sealantern.tauri.automation_notice";

/// 系统通知里标明是自动任务发的（[`notification::SystemNotification::kind`]）。
pub const NOTIFICATION_KIND: &str = "automation";

/// 点开通知后还没被前端取走的记录。
#[derive(Default)]
pub struct AutomationNoticeState {
    pending: Mutex<Option<OpenTarget>>,
}

impl AutomationNoticeState {
    pub fn take(&self) -> Option<OpenTarget> {
        self.pending.lock().ok()?.take()
    }

    fn put(&self, target: OpenTarget) {
        if let Ok(mut pending) = self.pending.lock() {
            *pending = Some(target);
        }
    }
}

/// 页面不在或看不见时最多存几条页面提示（人短时间看不了更多）。
const HELD_MAX: usize = 4;
/// 存着的页面提示多久以后不再弹（太久的没有时效了）。
const HELD_FOR: Duration = Duration::from_secs(2 * 60 * 60);

/// 等页面能显示时再弹的页面提示。
#[derive(Default)]
pub struct PageNotices {
    inner: Mutex<PageNoticesInner>,
}

#[derive(Default)]
struct PageNoticesInner {
    /// 页面已经开始监听（页面加载后调用 [`take_automation_page_notices`]）。
    page_ready: bool,
    held: VecDeque<(Instant, AutomationNoticeView)>,
}

impl PageNotices {
    /// 页面能显示（已经在监听、窗口看得见）时返回要马上发的：之前存着的（窗口显示出来时
    /// 没得到焦点就还没发）在前，这一条在后；否则存着，返回空。
    pub fn offer(&self, view: AutomationNoticeView, visible: bool) -> Vec<AutomationNoticeView> {
        let Ok(mut inner) = self.inner.lock() else {
            return vec![view];
        };
        if inner.page_ready && visible {
            let mut ready: Vec<_> = inner
                .held
                .drain(..)
                .filter(|(at, held)| at.elapsed() < HELD_FOR && !same_task(held, &view))
                .map(|(_, held)| held)
                .collect();
            ready.push(view);
            return ready;
        }
        // 同一个任务只留最新的一条
        inner.held.retain(|(_, held)| !same_task(held, &view));
        inner.held.push_back((Instant::now(), view));
        while inner.held.len() > HELD_MAX {
            inner.held.pop_front();
        }
        Vec::new()
    }

    /// 取走存着的（去掉太久的）。
    pub fn take(&self) -> Vec<AutomationNoticeView> {
        let Ok(mut inner) = self.inner.lock() else {
            return Vec::new();
        };
        inner
            .held
            .drain(..)
            .filter(|(at, _)| at.elapsed() < HELD_FOR)
            .map(|(_, view)| view)
            .collect()
    }

    fn set_page_ready(&self, ready: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.page_ready = ready;
        }
    }
}

/// 两条提示是不是同一个任务的。
fn same_task(a: &AutomationNoticeView, b: &AutomationNoticeView) -> bool {
    a.notice.server_id() == b.notice.server_id() && a.target.task_id == b.target.task_id
}

/// 主窗口看得见（显示着、没最小化）。
pub fn is_visible(app: &AppHandle) -> bool {
    app.get_webview_window(MAIN_WINDOW_LABEL)
        .is_some_and(|window| {
            window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false)
        })
}

/// 主窗口重新得到焦点（从托盘打开、取消最小化）：把存着的页面提示发给页面。
pub fn on_main_window_focused(app: &AppHandle) {
    let notices = app.state::<PageNotices>();
    let ready = notices
        .inner
        .lock()
        .map(|inner| inner.page_ready)
        .unwrap_or(false);
    if !ready {
        return;
    }
    for view in notices.take() {
        if let Err(error) = app.emit("automation-notice", &view) {
            tracing::warn!(target: TARGET, %error, "failed to emit held automation notice");
        }
    }
}

/// 主窗口的页面没了（轻量模式销毁窗口）：之后的页面提示先存着，等页面重新加载。
pub fn on_main_window_destroyed(app: &AppHandle) {
    app.state::<PageNotices>().set_page_ready(false);
}

/// 页面开始监听后调用：之后的页面提示直接发；取走之前存着的，由页面弹出。
#[tauri::command]
pub fn take_automation_page_notices(
    state: tauri::State<'_, PageNotices>,
) -> Vec<AutomationNoticeView> {
    state.set_page_ready(true);
    state.take()
}

/// 启动时调用（在通用通知模块的 `setup` 之后）：管理状态，处理自动任务通知的点击。
pub fn setup(app: &AppHandle) {
    app.manage(AutomationNoticeState::default());
    app.manage(PageNotices::default());
    notification::on_click(app, NOTIFICATION_KIND, |handle, data| {
        let target = match serde_json::from_str::<OpenTarget>(data) {
            Ok(target) => target,
            Err(error) => {
                tracing::warn!(target: TARGET, %error, "invalid automation notification data");
                return;
            }
        };
        handle.state::<AutomationNoticeState>().put(target);
        super::tray::show_main_window(handle);
        if let Err(error) = handle.emit("automation-open", ()) {
            tracing::warn!(target: TARGET, %error, "failed to emit automation-open");
        }
    });
}

/// 软件在前台：主窗口显示着、没最小化、有焦点。
pub fn is_foreground(app: &AppHandle) -> bool {
    app.get_webview_window(MAIN_WINDOW_LABEL)
        .is_some_and(|window| {
            window.is_visible().unwrap_or(false)
                && !window.is_minimized().unwrap_or(false)
                && window.is_focused().unwrap_or(false)
        })
}

/// 前端起来后、或收到 `automation-open` 后取走点开通知要打开的记录。
#[tauri::command]
pub fn take_automation_open_target(
    state: tauri::State<'_, AutomationNoticeState>,
) -> Option<OpenTarget> {
    state.take()
}

#[cfg(test)]
mod tests {
    use sealantern_contract::automation::AutomationNotice;

    use super::*;

    fn view(task: &str, title: &str) -> AutomationNoticeView {
        let notice = AutomationNotice::Message {
            server_id: "s1".into(),
            task_id: task.into(),
            task_name: task.into(),
            run_id: "r1".into(),
            title: title.into(),
            body: String::new(),
        };
        let target = OpenTarget::for_notice(&notice);
        AutomationNoticeView {
            notice,
            title: title.into(),
            body: String::new(),
            target,
        }
    }

    #[test]
    fn notices_wait_for_a_visible_page() {
        let notices = PageNotices::default();
        // 页面还没开始监听：先存着
        assert!(notices.offer(view("a", "1"), true).is_empty());
        notices.set_page_ready(true);
        // 窗口看不见：也存着；同一个任务只留最新的
        assert!(notices.offer(view("a", "2"), false).is_empty());
        for task in ["b", "c", "d", "e"] {
            assert!(notices.offer(view(task, task), false).is_empty());
        }
        let held: Vec<String> = notices.take().into_iter().map(|view| view.title).collect();
        assert_eq!(held, vec!["b", "c", "d", "e"], "最多 4 条，最早的丢掉");
        // 看得见时直接发
        assert_eq!(notices.offer(view("a", "3"), true).len(), 1);
        assert!(notices.take().is_empty());
        // 窗口显示出来但没得到焦点时存着的，下一条来时一起发出去（存着的在前）
        notices.offer(view("b", "4"), false);
        let sent: Vec<String> = notices
            .offer(view("c", "5"), true)
            .into_iter()
            .map(|view| view.title)
            .collect();
        assert_eq!(sent, vec!["4", "5"]);
    }
}
