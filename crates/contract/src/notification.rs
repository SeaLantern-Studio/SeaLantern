//! 系统通知。

use serde::{Deserialize, Serialize};

/// 要发出的一条系统通知。
///
/// 点开时，桌面端把 `data` 原样交给 `kind` 对应的功能处理（由该功能自己注册），
/// 通知本身不决定点开后做什么。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemNotification {
    pub title: String,
    pub body: String,
    /// 发出通知的功能，例如 `automation`。
    pub kind: String,
    /// 点开时交回给该功能的内容，格式由该功能自己定（通常是 JSON 文本）。
    #[serde(default)]
    pub data: String,
}
