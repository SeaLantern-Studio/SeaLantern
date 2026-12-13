//! 下载状态和错误类型。
//!
//! 提供下载任务的共享状态 `DownloadStatus`、进度快照 `DownloadSnapshot`
//! 和统一的错误类型 `DownloadError`。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::RwLock;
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

/// 单个下载任务的共享状态。
///
/// 使用 `AtomicU64` 跟踪已下载字节数，多个分段线程可安全地并发累加。
/// 通过 `CancellationToken` 实现取消信号。
///
/// 字段在 `download` 模块内可见（由分段层和传输层直接访问），
/// 外部代码通过 `snapshot()` / `cancel()` 等公共方法交互。
pub struct DownloadStatus {
    /// 实际保存路径。
    save_path: PathBuf,
    /// 发起方标识。
    origin: String,
    /// 已收到服务器的第一条响应。
    started: AtomicBool,
    /// 文件总大小；服务器上的文件中途变化、从头重下时会更新
    pub(super) total_size: AtomicU64,
    /// 已下载的字节数（原子计数器，线程安全）
    pub(super) downloaded: AtomicU64,
    /// 是否已下载完成（下载主体结束后置位，与 total_size 无关）
    pub(super) completed: AtomicBool,
    /// 错误信息
    pub(super) error_message: RwLock<Option<String>>,
    /// 失败的结构化原因（先于 `error_message` 写入）
    pub(super) failure: Mutex<Option<DownloadFailure>>,
    /// 取消令牌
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
            .field("downloaded", &self.downloaded.load(Ordering::Relaxed))
            .field("total_size", &self.total_size.load(Ordering::Relaxed))
            .field("cancelled", &self.cancelled())
            .finish_non_exhaustive()
    }
}

impl DownloadStatus {
    /// 创建新的下载状态（大小未知，等待开始）。
    pub(crate) fn new(save_path: PathBuf, origin: String) -> Self {
        Self {
            save_path,
            origin,
            started: AtomicBool::new(false),
            total_size: AtomicU64::new(0),
            downloaded: AtomicU64::new(0),
            completed: AtomicBool::new(false),
            error_message: RwLock::new(None),
            failure: Mutex::new(None),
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

    /// 收到服务器的第一条响应，知道了文件大小（`None` 为未知）。
    pub(super) fn mark_started(&self, total_size: Option<u64>) {
        self.total_size
            .store(total_size.unwrap_or(0), Ordering::Relaxed);
        self.started.store(true, Ordering::Relaxed);
    }

    /// 磁盘上已有一致的文件，任务直接完成。
    pub(super) fn complete_existing(&self, size: u64) {
        self.mark_started(Some(size));
        self.downloaded.store(size, Ordering::Relaxed);
        self.mark_completed();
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

    /// 标记下载已完成（下载主体结束后调用，供进度查询判定）。
    pub fn mark_completed(&self) {
        self.completed.store(true, Ordering::Relaxed);
    }

    /// 取消下载。
    pub fn cancel(&self) {
        observability::download_cancelled();
        self.cancel_token.cancel();
    }

    /// 检查下载是否已被取消。
    pub fn cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// 设置错误信息。
    ///
    /// # Parameters
    ///
    /// - `msg`: 错误描述
    pub async fn set_error(&self, msg: String) {
        observability::download_error(&msg);
        let mut lock = self.error_message.write().await;
        *lock = Some(msg);
    }

    /// 以结构化原因记录失败。
    ///
    /// 先写原因再写错误文本：快照按相反顺序读取，读到错误文本时原因一定已就绪。
    pub async fn fail(&self, failure: DownloadFailure, msg: String) {
        *self.failure.lock().unwrap_or_else(|p| p.into_inner()) = Some(failure);
        self.set_error(msg).await;
    }

    /// 获取当前进度快照。
    ///
    /// 当取消时未设置特定错误时，`error` 字段返回取消消息，
    /// 确保前端可以通过 `is_finished` 检测到已取消的状态。
    pub async fn snapshot(&self) -> DownloadSnapshot {
        let downloaded = self.downloaded.load(Ordering::Relaxed);
        let total_size = self.total_size.load(Ordering::Relaxed);
        let error = self.error_message.read().await.clone();

        let is_cancelled = self.cancelled() && error.is_none();
        let failure = if is_cancelled {
            Some(DownloadFailure::new(DownloadFailureKind::Cancelled))
        } else if error.is_some() {
            // 只调用了 set_error 的旧路径没有结构化原因，归为 Other。
            Some(
                self.failure
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .unwrap_or(DownloadFailure::new(DownloadFailureKind::Other)),
            )
        } else {
            None
        };

        DownloadSnapshot {
            save_path: self.save_path.clone(),
            origin: self.origin.clone(),
            started: self.started.load(Ordering::Relaxed),
            downloaded,
            total_size,
            progress_percentage: if total_size > 0 {
                (downloaded as f64 / total_size as f64) * 100.0
            } else {
                // 未知总大小时：已完成显示 100，否则显示 0（避免瞬时误判完成）。
                if self.completed.load(Ordering::Relaxed) {
                    100.0
                } else {
                    0.0
                }
            },
            is_finished: self.completed.load(Ordering::Relaxed) || error.is_some() || is_cancelled,
            error: if is_cancelled {
                Some("download cancelled".to_string())
            } else {
                error
            },
            failure,
            segments: self.segments(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn snapshot_normal() {
        let status = DownloadStatus::for_test(100);
        let snap = status.snapshot().await;
        assert!(!snap.is_finished);
        assert_eq!(snap.total_size, 100);
        assert_eq!(snap.downloaded, 0);
    }

    #[tokio::test]
    async fn snapshot_completed() {
        let status = DownloadStatus::for_test(100);
        status.mark_completed();
        let snap = status.snapshot().await;
        assert!(snap.is_finished);
        assert!(snap.error.is_none());
    }

    #[tokio::test]
    async fn snapshot_cancelled_reflects_finished() {
        let status = DownloadStatus::for_test(100);
        status.cancel();
        let snap = status.snapshot().await;
        assert!(snap.is_finished);
        assert_eq!(snap.error.unwrap(), "download cancelled");
    }

    #[tokio::test]
    async fn snapshot_partial_download_then_cancel() {
        let status = DownloadStatus::for_test(1000);
        status.downloaded.store(300, Ordering::Relaxed);
        let snap_before = status.snapshot().await;
        assert!(!snap_before.is_finished);

        status.cancel();
        let snap_after = status.snapshot().await;
        assert!(snap_after.is_finished);
        assert_eq!(snap_after.error.unwrap(), "download cancelled");
        assert_eq!(snap_after.downloaded, 300);
    }
}
