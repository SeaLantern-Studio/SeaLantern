//! 下载链接管理器实现

use super::{BaseDownloadLinks, DownloadLink, TypeDownloadLinks};
use sealantern_infra::download::fetch_to_bytes;
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell};

/// 下载链接配置 URL
const DOWNLOAD_LINK_LIST_URL: &str = "https://cnb.cool/SeaLantern-studio/ServerCore-Mirror/-/releases/download/26.02.27/jar_lfs_links.json";

/// 下载链接查询错误。
///
/// 区分配置 / 基础设施失败与指定条目缺失，供上层按语义映射契约错误。
#[derive(Debug)]
pub enum LinkError {
    /// 配置拉取 / 解析失败（如网络不可用、配置格式非法）。
    Config(String),
    /// 指定的服务器核心类型不存在。
    NotFound(String),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(message) => write!(formatter, "下载链接配置不可用: {message}"),
            Self::NotFound(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for LinkError {}

static DOWNLOAD_LINKS: OnceCell<BaseDownloadLinks> = OnceCell::const_new();
static INIT_LOCK: Mutex<()> = Mutex::const_new(());

/// 下载链接管理器
pub struct LinkManager;

impl LinkManager {
    /// 获取下载链接数据（懒加载）
    pub async fn get() -> Result<&'static BaseDownloadLinks, LinkError> {
        if DOWNLOAD_LINKS.get().is_none() {
            let _guard = INIT_LOCK.lock().await;
            // 双重检查：在锁内再次确认
            if DOWNLOAD_LINKS.get().is_none() {
                let links = Self::init().await?;
                DOWNLOAD_LINKS.set(links).ok();
            }
        }

        DOWNLOAD_LINKS
            .get()
            .ok_or_else(|| LinkError::Config("download links not initialized".to_string()))
    }

    /// 从远程加载下载链接配置
    async fn init() -> Result<BaseDownloadLinks, LinkError> {
        // 获取当前全局客户端，与全局代理设置保持一致。
        let client = sealantern_infra::net::global_client()
            .map_err(|e| LinkError::Config(format!("Failed to create HTTP client: {e}")))?;

        let response_body = fetch_to_bytes(&client, DOWNLOAD_LINK_LIST_URL)
            .await
            .map_err(|e| LinkError::Config(format!("Failed to download config: {e}")))?;

        let body_str = String::from_utf8_lossy(&response_body);
        let root_json: Value = serde_json::from_str(&body_str)
            .map_err(|e| LinkError::Config(format!("Failed to parse config: {e}")))?;

        let mut all_server_types = Vec::new();
        let mut type_download_groups = Vec::new();

        if let Some(type_name_list) = root_json.get("types").and_then(|t| t.as_array()) {
            for type_node in type_name_list {
                let server_type_name = type_node.as_str().unwrap_or_default().to_string();
                all_server_types.push(server_type_name.clone());

                if let Some(type_detail_data) = root_json.get(&server_type_name) {
                    let mut mc_versions_under_type = Vec::new();
                    let mut download_links_under_type = Vec::new();

                    if let Some(version_list_node) =
                        type_detail_data.get("versions").and_then(|v| v.as_array())
                    {
                        for version_node in version_list_node {
                            let mc_version_str =
                                version_node.as_str().unwrap_or_default().to_string();
                            mc_versions_under_type.push(mc_version_str.clone());

                            if let Some(file_mapping) = type_detail_data
                                .get(&mc_version_str)
                                .and_then(|f| f.as_object())
                            {
                                for (file_key_name, file_url_value) in file_mapping {
                                    let url = file_url_value.as_str().unwrap_or_default();
                                    let mut download_entry = DownloadLink::new(
                                        mc_version_str.clone(),
                                        file_key_name.clone(),
                                        url.to_string(),
                                    );
                                    download_entry.sha256 = lfs_sha256(url);
                                    download_links_under_type.push(download_entry);
                                }
                            }
                        }
                    }

                    let type_group = TypeDownloadLinks::new(
                        server_type_name,
                        mc_versions_under_type,
                        download_links_under_type,
                    );
                    type_download_groups.push(type_group);
                }
            }
        }

        Ok(BaseDownloadLinks::new(all_server_types, type_download_groups))
    }

    /// 获取所有服务器类型
    pub async fn get_server_types() -> Result<Vec<String>, LinkError> {
        Ok(Self::get().await?.get_types())
    }

    /// 根据名称获取类型详情
    pub async fn get_type_by_name(name: &str) -> Result<TypeDownloadLinks, LinkError> {
        let links = Self::get().await?;
        links
            .get_type_by_name(name)
            .cloned()
            .ok_or_else(|| LinkError::NotFound(format!("Type {} not found", name)))
    }

    /// 获取指定类型的版本列表
    pub async fn get_versions_by_type(type_name: &str) -> Result<Vec<String>, LinkError> {
        Ok(Self::get_type_by_name(type_name).await?.get_versions())
    }

    /// 根据类型与版本获取单个下载链接。
    ///
    /// 类型或版本不存在时返回 [`LinkError::NotFound`]。
    pub async fn get_link_by_type_and_version(
        type_name: &str,
        version: &str,
    ) -> Result<DownloadLink, LinkError> {
        let type_links = Self::get_type_by_name(type_name).await?;
        type_links
            .get_link_by_version(version)
            .cloned()
            .ok_or_else(|| {
                LinkError::NotFound(format!("Version {} not found for type {}", version, type_name))
            })
    }
}

/// 从镜像的 LFS 下载地址里取出文件的 sha256。
///
/// 核心镜像的地址形如 `…/-/lfs/<64 位十六进制>?name=…`，LFS 对象编号就是
/// 文件内容的 sha256。不是这种地址时返回 `None`（下载时不校验）。
fn lfs_sha256(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let (_, rest) = path.split_once("/-/lfs/")?;
    let id = rest.split('/').next()?;
    (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_ascii_lowercase())
}

#[cfg(test)]
mod lfs_tests {
    use super::lfs_sha256;

    #[test]
    fn sha256_comes_from_the_lfs_object_id() {
        let id = "7f717a1fe4e30ee53671540f09142808efced1ef19f5d68219afa458e048ebf5";
        let url =
            format!("https://cnb.cool/SeaLantern-studio/ServerCore-Mirror/-/lfs/{id}?name=a.jar");
        assert_eq!(lfs_sha256(&url).as_deref(), Some(id));
        let upper = format!("https://cnb.cool/x/-/lfs/{}", id.to_uppercase());
        assert_eq!(lfs_sha256(&upper).as_deref(), Some(id), "统一成小写");
        assert_eq!(lfs_sha256("https://example.com/server.jar"), None);
        assert_eq!(lfs_sha256("https://cnb.cool/x/-/lfs/abc?name=a.jar"), None);
    }
}
