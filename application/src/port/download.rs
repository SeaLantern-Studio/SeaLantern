//! 下载任务管理服务端口。

use async_trait::async_trait;
use sealantern_contract::DownloadServiceError;
use sealantern_contract::download::{DownloadRequest, DownloadTaskInfo};

/// 下载任务管理宿主能力端口。
///
/// 管理下载任务的创建、进度查询与取消。实现方组合 `infra` 的下载执行能力，
/// 不依赖任何具体宿主。
#[async_trait]
pub trait DownloadService: Send + Sync {
    /// 创建下载任务，返回任务 ID。
    async fn create(&self, request: DownloadRequest) -> Result<String, DownloadServiceError>;

    /// 查询任务进度；任务不存在（或已被清除）时返回 `None`。
    async fn poll(&self, id: &str) -> Result<Option<DownloadTaskInfo>, DownloadServiceError>;

    /// 查询任务列表，从新到旧排，包括已结束、还没清除的任务；给了发起方标识
    /// 时只返回这个标识的任务。标识格式不合法时返回
    /// [`DownloadServiceError::InvalidInput`]。
    async fn list(
        &self,
        origin: Option<&str>,
    ) -> Result<Vec<DownloadTaskInfo>, DownloadServiceError>;

    /// 取消下载任务，返回任务最终的信息。
    ///
    /// 改名成目标文件之前的取消都生效（状态为失败、失败类别为取消）；正在
    /// 改名时等改名的结果，改名成功就来不及取消，返回已完成的任务。已经结束
    /// 的任务原样返回。任务不存在时返回 [`DownloadServiceError::TaskNotFound`]。
    async fn cancel(&self, id: &str) -> Result<DownloadTaskInfo, DownloadServiceError>;

    /// 从列表里删掉一个已结束的任务（完成、失败、取消），不动磁盘上的文件。
    /// 任务还没结束时返回 [`DownloadServiceError::TaskNotFinished`]，不存在时
    /// 返回 [`DownloadServiceError::TaskNotFound`]。
    async fn clear(&self, id: &str) -> Result<(), DownloadServiceError>;
}
