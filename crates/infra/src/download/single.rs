//! 一次性获取远程内容的工具集。
//!
//! 把整个响应读进内存，返回文本或字节，适用于 API 请求、小文件等场景。
//! 下载文件到磁盘请使用 `DownloadManager`。

use crate::download::failure::DownloadError;
use crate::net::client::NetClient;
use crate::observability;

/// 获取远程文本内容。
///
/// 将 GET 请求的响应主体以字符串形式返回。
/// 适用于调用 REST API、获取配置文件等场景。
///
/// # Parameters
///
/// - `client`: 配置好的 HTTP 客户端
/// - `url`: 请求地址
///
/// # Returns
///
/// 返回响应文本；失败或返回非 2xx 状态码时返回错误描述。
pub async fn fetch_to_string(client: &NetClient, url: &str) -> Result<String, DownloadError> {
    let response = client.get_reqwest_client().get(url).send().await?;

    if !response.status().is_success() {
        let msg = format!("服务器返回 {}", response.status());
        observability::download_failed(url, &msg);
        return Err(DownloadError::Response(response.status().as_u16(), msg));
    }

    let text = response.text().await?;

    tracing::debug!(
        target: observability::DOWNLOAD_TARGET,
        url,
        len = text.len(),
        "text request completed"
    );

    Ok(text)
}

/// 获取远程二进制内容。
///
/// 将 GET 请求的响应主体以字节向量的形式返回。
///
/// # Parameters
///
/// - `client`: 配置好的 HTTP 客户端
/// - `url`: 请求地址
///
/// # Returns
///
/// 返回响应字节；失败或返回非 2xx 状态码时返回错误描述。
pub async fn fetch_to_bytes(client: &NetClient, url: &str) -> Result<Vec<u8>, DownloadError> {
    let response = client.get_reqwest_client().get(url).send().await?;

    if !response.status().is_success() {
        let msg = format!("服务器返回 {}", response.status());
        observability::download_failed(url, &msg);
        return Err(DownloadError::Response(response.status().as_u16(), msg));
    }

    let bytes = response.bytes().await.map(|b| b.to_vec())?;

    tracing::debug!(
        target: observability::DOWNLOAD_TARGET,
        url,
        len = bytes.len(),
        "binary request completed"
    );

    Ok(bytes)
}
