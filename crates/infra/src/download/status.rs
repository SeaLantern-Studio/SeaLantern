//! 下载状态和错误类型。
//!
//! 提供下载任务的共享状态 `DownloadStatus`、进度快照 `DownloadSnapshot`
//! 和统一的错误类型 `DownloadError`。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::download::failure::{DownloadFailure, DownloadFailureKind};
use crate::download::segments::SegmentPlan;
use crate::net::error::NetError;
use crate::observability;

/// 下载过程中可能发生的错误。
#[derive(Debug)]
pub enum DownloadError {
    /// HTTP 请求失败
    Reqwest(reqwest::Error),
    /// 本地文件读写失败
    Io(std::io::Error),
    /// 服务端返回了意外的状态码
    Response(u16, String),
    /// 网络层错误
    Net(NetError),
    /// 下载被主动取消
    Cancelled(String),
    /// 其他错误信息
    Message(String),
    /// 已归类的下载失败（`message` 为诊断文本）
    Failed {
        failure: DownloadFailure,
        message: String,
    },
}

impl DownloadError {
    /// 失败的结构化原因，供宿主生成面向用户的文案。
    pub fn failure(&self) -> DownloadFailure {
        match self {
            DownloadError::Failed { failure, .. } => *failure,
            DownloadError::Response(status, _)
            | DownloadError::Net(NetError::Response(status, _)) => {
                DownloadFailure::from_http_status(*status)
            }
            DownloadError::Reqwest(_)
            | DownloadError::Net(NetError::Timeout)
            | DownloadError::Net(NetError::Request(_)) => {
                DownloadFailure::new(DownloadFailureKind::Network)
            }
            DownloadError::Io(_) => DownloadFailure::new(DownloadFailureKind::FileWrite),
            DownloadError::Cancelled(_) | DownloadError::Net(NetError::Cancelled) => {
                DownloadFailure::new(DownloadFailureKind::Cancelled)
            }
            DownloadError::Net(_) | DownloadError::Message(_) => {
                DownloadFailure::new(DownloadFailureKind::Other)
            }
        }
    }
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::Reqwest(e) => write!(f, "请求错误: {}", e),
            DownloadError::Io(e) => write!(f, "IO 错误: {}", e),
            DownloadError::Response(code, body) => write!(f, "服务端返回 {}: {}", code, body),
            DownloadError::Net(e) => write!(f, "网络错误: {}", e),
            DownloadError::Cancelled(msg) => write!(f, "下载取消: {}", msg),
            DownloadError::Message(msg) => write!(f, "{}", msg),
            DownloadError::Failed { message, .. } => write!(f, "{}", message),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<reqwest::Error> for DownloadError {
    fn from(err: reqwest::Error) -> Self {
        DownloadError::Reqwest(err)
    }
}

impl From<std::io::Error> for DownloadError {
    fn from(err: std::io::Error) -> Self {
        DownloadError::Io(err)
    }
}

impl From<NetError> for DownloadError {
    fn from(err: NetError) -> Self {
        DownloadError::Net(err)
    }
}

/// 下载进度的实时快照，用于传递给前端。
pub struct DownloadSnapshot {
    /// 实际保存路径（冲突参数为“改名”时可能和请求的不同）。
    pub save_path: PathBuf,
    /// 发起方标识。
    pub origin: String,
    /// 是否已收到服务器的第一条响应；之前任务处于等待中（排队、等前一个任务
    /// 收尾或正在发出第一条请求）。
    pub started: bool,
    /// 已下载的字节数
    pub downloaded: u64,
    /// 文件总大小
    pub total_size: u64,
    /// 当前进度百分比（0.0 ~ 100.0）
    pub progress_percentage: f64,
    /// 是否已完成（完成、出错或取消）
    pub is_finished: bool,
    /// 错误信息（取消时包含取消消息）
    pub error: Option<String>,
    /// 失败的结构化原因（含取消）；未失败时为 `None`。
    pub failure: Option<DownloadFailure>,
    /// 每一段已写的部分，按起点排序；只有分段下载（已知文件大小）时才有。
    pub segments: Vec<DownloadSegment>,
}

/// 一段已写的部分 `[start, end)`，用于分段展示进度。
///
/// `start` 是这一段的起点，创建后不变；`end` 随写入往后推进。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadSegment {
    pub start: u64,
    pub end: u64,
    /// 这一段已经写完。
    pub done: bool,
    /// 正有连接在写入这一段。
    pub active: bool,
}

/// 任务所处的阶段，只往前走：等待中 → 下载中 ⇄ 改名中 → 已完成 / 失败 / 已取消。
///
/// 取消和完成都在这里判定，先到的生效：一旦进入结束的三种状态之一就不再
/// 改变。“下载中”包括收尾时的刷盘和校验；只有改名调用本身那一瞬间
/// （“改名中”）取消来不及：这时到来的取消先记下，改名失败就取消，成功就
/// 算完成（改名后旧文件已经没了，回不到原样）。
#[derive(Debug, Clone, PartialEq)]
enum Phase {
    /// 还没收到服务器的第一条响应（排队、等前一个任务收尾或正在发第一条请求）。
    Waiting,
    /// 下载中，或下完后在刷盘、校验、等待改名重试。
    Downloading,
    /// 正在把临时文件改名成目标文件。
    Renaming {
        cancel_requested: bool,
    },
    Completed,
    Failed {
        failure: DownloadFailure,
        message: String,
    },
    Cancelled,
}

impl Phase {
    fn is_finished(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed { .. } | Self::Cancelled)
    }
}

/// 单个下载任务的共享状态。
///
/// 任务的阶段只有一份（见 [`Phase`]）；已下载字节数等进度用原子计数器，
/// 多个连接可并发累加。取消时同时触发 `cancel_token`，让各连接停下。
///
/// 字段在 `download` 模块内可见（由分段层和传输层直接访问），
/// 外部代码通过 `snapshot()` 等公共方法交互。
pub struct DownloadStatus {
    /// 实际保存路径。
    save_path: PathBuf,
    /// 发起方标识。
    origin: String,
    /// 任务的阶段；变化时通知等着它结束的取消请求。
    phase: watch::Sender<Phase>,
    /// 文件总大小；服务器上的文件中途变化、从头重下时会更新
    pub(super) total_size: AtomicU64,
    /// 已下载的字节数（原子计数器，线程安全）
    pub(super) downloaded: AtomicU64,
    /// 取消时触发，让各连接停下。
    pub(super) cancel_token: CancellationToken,
    /// 分段下载的计划，用于在快照中给出已下载的区间；从头重下时替换。
    plan: Mutex<Option<Arc<Mutex<SegmentPlan>>>>,
    /// 最近一轮分段下载的上下文，供场景测试检查连接数等内部状态。
    #[cfg(test)]
    pub(super) last_context: Mutex<Option<Arc<crate::download::chunk::DownloadContext>>>,
}

impl std::fmt::Debug for DownloadStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadStatus")
            .field("save_path", &self.save_path)
            .field("origin", &self.origin)
            .field("phase", &*self.phase.borrow())
            .field("downloaded", &self.downloaded.load(Ordering::Relaxed))
            .field("total_size", &self.total_size.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// 一次改名尝试期间持有：这期间到来的取消要等改名的结果。
///
/// 改名成功时调用 [`succeeded`](Self::succeeded)；失败时直接释放，任务回到
/// “下载中”（期间有取消请求就变成已取消）。
pub(super) struct RenameAttempt<'a> {
    status: &'a DownloadStatus,
}

impl RenameAttempt<'_> {
    /// 改名成功：任务完成，期间到来的取消来不及。
    pub fn succeeded(self) {
        self.status.update(|phase| match phase {
            Phase::Renaming { .. } => {
                *phase = Phase::Completed;
                true
            }
            _ => false,
        });
    }
}

impl Drop for RenameAttempt<'_> {
    fn drop(&mut self) {
        let cancelled = self.status.update(|phase| match *phase {
            Phase::Renaming { cancel_requested: true } => {
                *phase = Phase::Cancelled;
                true
            }
            Phase::Renaming { cancel_requested: false } => {
                *phase = Phase::Downloading;
                false
            }
            _ => false,
        });
        if cancelled {
            self.status.cancel_token.cancel();
        }
    }
}

impl DownloadStatus {
    /// 创建新的下载状态（大小未知，等待开始）。
    pub(crate) fn new(save_path: PathBuf, origin: String) -> Self {
        Self {
            save_path,
            origin,
            phase: watch::Sender::new(Phase::Waiting),
            total_size: AtomicU64::new(0),
            downloaded: AtomicU64::new(0),
            cancel_token: CancellationToken::new(),
            plan: Mutex::new(None),
            #[cfg(test)]
            last_context: Mutex::new(None),
        }
    }

    /// 测试用：指定文件大小、没有保存路径的状态。
    #[cfg(test)]
    pub(crate) fn for_test(total_size: u64) -> Self {
        let status = Self::new(PathBuf::new(), "test".to_string());
        status.total_size.store(total_size, Ordering::Relaxed);
        status
    }

    /// 实际保存路径。
    pub fn save_path(&self) -> &Path {
        &self.save_path
    }

    /// 发起方标识。
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// 修改阶段；`change` 返回是否改了（没改不通知等待者）。返回 `change` 的结果。
    fn update(&self, change: impl FnOnce(&mut Phase) -> bool) -> bool {
        let mut changed = false;
        self.phase.send_if_modified(|phase| {
            changed = change(phase);
            changed
        });
        changed
    }

    /// 收到服务器的第一条响应，知道了文件大小（`None` 为未知）。
    pub(super) fn mark_started(&self, total_size: Option<u64>) {
        self.total_size
            .store(total_size.unwrap_or(0), Ordering::Relaxed);
        self.update(|phase| match phase {
            Phase::Waiting => {
                *phase = Phase::Downloading;
                true
            }
            _ => false,
        });
    }

    /// 磁盘上已有一致的文件，任务直接完成。
    pub(super) fn complete_existing(&self, size: u64) {
        self.total_size.store(size, Ordering::Relaxed);
        self.downloaded.store(size, Ordering::Relaxed);
        self.update(|phase| {
            if phase.is_finished() {
                return false;
            }
            *phase = Phase::Completed;
            true
        });
    }

    /// 关联分段计划（替换之前的），之后的快照会带上已下载的区间。
    pub(super) fn attach_plan(&self, plan: Arc<Mutex<SegmentPlan>>) {
        *self.plan.lock().unwrap_or_else(|p| p.into_inner()) = Some(plan);
    }

    /// 从头重下前清零进度和分段；新的文件大小由下一条响应给出。
    pub(super) fn restart(&self) {
        *self.plan.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.downloaded.store(0, Ordering::Relaxed);
    }

    fn segments(&self) -> Vec<DownloadSegment> {
        let plan = self.plan.lock().unwrap_or_else(|p| p.into_inner()).clone();
        plan.map_or_else(Vec::new, |plan| {
            plan.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .progress()
        })
    }

    /// 开始一次改名：已被取消时返回错误，不能改名。
    pub(super) fn begin_rename(&self) -> std::io::Result<RenameAttempt<'_>> {
        let allowed = self.update(|phase| match phase {
            Phase::Waiting | Phase::Downloading => {
                *phase = Phase::Renaming { cancel_requested: false };
                true
            }
            _ => false,
        });
        if allowed {
            Ok(RenameAttempt { status: self })
        } else {
            Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "download cancelled"))
        }
    }

    /// 取消下载。
    ///
    /// 改名之外的时候立即生效，返回 `true`；正在改名时先记下，等改名的
    /// 结果（用 [`finished`](Self::finished) 等）；已经结束时不起作用。
    pub(super) fn cancel(&self) -> bool {
        let mut now = false;
        self.update(|phase| match phase {
            Phase::Waiting | Phase::Downloading => {
                *phase = Phase::Cancelled;
                now = true;
                true
            }
            Phase::Renaming { cancel_requested } if !*cancel_requested => {
                *cancel_requested = true;
                false
            }
            _ => false,
        });
        if now {
            observability::download_cancelled();
            self.cancel_token.cancel();
        }
        now
    }

    /// 检查下载是否已被取消。
    pub fn cancelled(&self) -> bool {
        *self.phase.borrow() == Phase::Cancelled
    }

    /// 等到任务结束（完成、失败或取消）。
    pub(super) async fn finished(&self) {
        let mut phase = self.phase.subscribe();
        // 发送端就是自己，不会被关闭。
        let _ = phase.wait_for(Phase::is_finished).await;
    }

    /// 以结构化原因记录失败；任务已经结束时不起作用。
    pub(super) fn fail(&self, failure: DownloadFailure, message: String) {
        let failed = self.update(|phase| {
            if phase.is_finished() {
                return false;
            }
            *phase = Phase::Failed { failure, message: message.clone() };
            true
        });
        if failed {
            observability::download_error(&message);
        }
    }

    /// 获取当前进度快照。
    ///
    /// 只有已完成时进度才是 100%：下完后还在校验、改名，或改名失败时，
    /// 最多显示 [`UNFINISHED_PROGRESS_CAP`]。
    pub async fn snapshot(&self) -> DownloadSnapshot {
        let phase = self.phase.borrow().clone();
        let downloaded = self.downloaded.load(Ordering::Relaxed);
        let total_size = self.total_size.load(Ordering::Relaxed);
        let (error, failure) = match &phase {
            Phase::Failed { failure, message } => (Some(message.clone()), Some(*failure)),
            Phase::Cancelled => (
                Some("download cancelled".to_string()),
                Some(DownloadFailure::new(DownloadFailureKind::Cancelled)),
            ),
            _ => (None, None),
        };
        let progress_percentage = if phase == Phase::Completed {
            100.0
        } else if total_size > 0 {
            (downloaded as f64 / total_size as f64 * 100.0).min(UNFINISHED_PROGRESS_CAP)
        } else {
            0.0
        };

        DownloadSnapshot {
            save_path: self.save_path.clone(),
            origin: self.origin.clone(),
            started: phase != Phase::Waiting,
            downloaded,
            total_size,
            progress_percentage,
            is_finished: phase.is_finished(),
            error,
            failure,
            segments: self.segments(),
        }
    }
}

/// 没完成的任务最多显示的进度百分比。
///
/// 界面把百分比四舍五入成整数显示，所以取 99 而不是 99.9。
const UNFINISHED_PROGRESS_CAP: f64 = 99.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn downloading(total: u64, downloaded: u64) -> DownloadStatus {
        let status = DownloadStatus::for_test(total);
        status.mark_started(Some(total));
        status.downloaded.store(downloaded, Ordering::Relaxed);
        status
    }

    #[tokio::test]
    async fn snapshot_normal() {
        let status = DownloadStatus::for_test(100);
        let snap = status.snapshot().await;
        assert!(!snap.is_finished && !snap.started);
        assert_eq!(snap.total_size, 100);
        assert_eq!(snap.downloaded, 0);
    }

    #[tokio::test]
    async fn only_a_completed_task_shows_full_progress() {
        let status = downloading(100, 100);
        assert_eq!(status.snapshot().await.progress_percentage, UNFINISHED_PROGRESS_CAP);
        status.begin_rename().unwrap().succeeded();
        let snap = status.snapshot().await;
        assert!(snap.is_finished && snap.error.is_none());
        assert_eq!(snap.progress_percentage, 100.0);
    }

    #[tokio::test]
    async fn a_failed_rename_does_not_show_full_progress() {
        let status = downloading(100, 100);
        drop(status.begin_rename().unwrap());
        status.fail(
            DownloadFailure::new(DownloadFailureKind::FileWrite),
            "rename failed".to_string(),
        );
        let snap = status.snapshot().await;
        assert!(snap.is_finished);
        assert_eq!(snap.failure.unwrap().kind, DownloadFailureKind::FileWrite);
        assert_eq!(snap.progress_percentage, UNFINISHED_PROGRESS_CAP);
    }

    #[tokio::test]
    async fn cancelling_while_downloading_takes_effect_at_once() {
        let status = downloading(1000, 300);
        assert!(status.cancel());
        assert!(status.cancelled() && status.cancel_token.is_cancelled());
        let snap = status.snapshot().await;
        assert!(snap.is_finished);
        assert_eq!(snap.error.unwrap(), "download cancelled");
        assert_eq!(snap.failure.unwrap().kind, DownloadFailureKind::Cancelled);
        assert_eq!(snap.downloaded, 300);
        assert!(status.begin_rename().is_err(), "取消后不能再改名");
    }

    #[tokio::test]
    async fn cancel_during_a_successful_rename_is_too_late() {
        let status = downloading(100, 100);
        let attempt = status.begin_rename().unwrap();
        assert!(!status.cancel(), "改名期间取消要等结果");
        assert!(!status.cancelled() && !status.cancel_token.is_cancelled());
        attempt.succeeded();
        status.finished().await;
        let snap = status.snapshot().await;
        assert!(snap.is_finished && snap.error.is_none(), "改名成功，算完成");
    }

    #[tokio::test]
    async fn cancel_during_a_failed_rename_takes_effect() {
        let status = downloading(100, 100);
        let attempt = status.begin_rename().unwrap();
        status.cancel();
        drop(attempt);
        assert!(status.cancelled() && status.cancel_token.is_cancelled());
        status.fail(
            DownloadFailure::new(DownloadFailureKind::FileWrite),
            "rename failed".to_string(),
        );
        assert!(status.cancelled(), "已取消不再变成失败");
    }

    #[tokio::test]
    async fn cancel_between_rename_attempts_takes_effect() {
        let status = downloading(100, 100);
        drop(status.begin_rename().unwrap());
        assert!(status.cancel(), "两次改名之间取消立即生效");
        assert!(status.begin_rename().is_err());
    }

    #[tokio::test]
    async fn a_finished_task_ignores_cancel() {
        let status = DownloadStatus::for_test(0);
        status.complete_existing(10);
        assert!(!status.cancel());
        assert!(!status.cancelled());
        assert!(status.snapshot().await.error.is_none());
    }
}
