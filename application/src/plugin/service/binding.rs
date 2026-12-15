//! 单实例授权与生命周期变更串行化。选服不会自行启动插件。
use sealantern_core::app_plugin::{CapabilityDispatchError, ScopeBinding, ScopeKind};
use sealantern_feature::app_plugin::{PluginInfo, PluginState};

use super::{CorePluginService, PluginServiceError};
use crate::plugin::PluginServer;

impl CorePluginService {
    pub(super) async fn loaded(&self, id: &str) -> Result<PluginInfo, PluginServiceError> {
        self.runtime
            .plugin(id)
            .await?
            .ok_or_else(|| CapabilityDispatchError::InvalidRequest("loaded plugin").into())
    }

    pub(super) async fn disable_inner(&self, id: &str) -> Result<(), PluginServiceError> {
        self.policy.set_enabled(id, false).await?;
        self.runtime.disable(id).await?;
        Ok(())
    }

    /// 仅供宿主选择器使用，Lua 不持有整个实例列表。
    pub async fn servers(&self) -> Result<Vec<PluginServer>, PluginServiceError> {
        Ok(self
            .host
            .as_ref()
            .ok_or(CapabilityDispatchError::Unavailable("plugin instance inventory"))?
            .instances()
            .await?)
    }

    pub(super) async fn validate_server(&self, id: &str) -> Result<(), PluginServiceError> {
        if id.trim() != id
            || ScopeBinding::new(ScopeKind::ServerInstance, id).is_err()
            || !self.servers().await?.iter().any(|server| server.id == id)
        {
            return Err(CapabilityDispatchError::InvalidRequest("unknown server instance").into());
        }
        Ok(())
    }

    /// 用完整的一组具体授权替换旧选择。撤销无需原实例仍然存在。
    pub async fn bind_server(
        &self,
        plugin_id: &str,
        server_id: Option<&str>,
    ) -> Result<(), PluginServiceError> {
        let _guard = self.lifecycle.lock().await;
        let plugin = self.loaded(plugin_id).await?;
        if !plugin.manifest.requires_server() {
            return Err(
                CapabilityDispatchError::InvalidRequest("dynamic server declaration").into()
            );
        }
        if let Some(id) = server_id {
            self.validate_server(id).await?;
        }
        // 先关掉事件和动作入口。即使 on_disable 失败，撤销也必须完成。
        let stopped = if plugin.state == PluginState::Enabled {
            self.disable_inner(plugin_id).await
        } else {
            Ok(())
        };
        if stopped.is_ok() || server_id.is_none() {
            self.policy
                .replace_server_grants(&plugin.manifest, server_id)
                .await?;
        }
        stopped
    }

    /// 固定声明继续逐项授权。动态项必须一起绑定到同一个已知实例。
    pub async fn set_persistent_grant(
        &self,
        plugin_id: &str,
        capability_id: &str,
        scope: Option<&ScopeBinding>,
        grant: bool,
    ) -> Result<(), PluginServiceError> {
        let _guard = self.lifecycle.lock().await;
        let plugin = self.loaded(plugin_id).await?;
        if !plugin.manifest.declares(capability_id, scope) {
            return Err(
                CapabilityDispatchError::InvalidRequest("fixed capability declaration").into()
            );
        }
        if grant {
            self.policy
                .grant_persistent(plugin_id, capability_id, scope)
                .await?;
        } else {
            self.policy
                .revoke_persistent(plugin_id, capability_id, scope)
                .await?;
        }
        Ok(())
    }
}
