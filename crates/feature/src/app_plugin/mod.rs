//! 应用插件执行内核。
//!
//! 本模块只负责 API v2 插件的清单校验、Lua 脚本执行、生命周期与私有存储。
//! 它不依赖 Tauri、前端事件或全局宿主服务。
//!
//! 私有存储和服务器事件授权经宿主 dispatcher 调用。

mod engine;
pub mod error;
pub mod loader;
mod manager;
pub mod manifest;
mod ui;

pub use engine::{UiAction, UiSnapshot};
pub use error::AppPluginError;
pub use loader::PluginLoader;
pub use manager::{
    AsyncPluginManager, PluginInfo, PluginManager, PluginManagerConfig, PluginState,
};
pub use manifest::{PLUGIN_API_VERSION, PluginCapability, PluginManifest};
pub use ui::{UiItem, UiPanel, UiSlot};

/// 宿主观察到的服务器进程状态变化，不携带路径或控制台内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerLifecycleEvent {
    pub instance_id: String,
    pub running: bool,
}
