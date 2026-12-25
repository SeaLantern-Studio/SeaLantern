//! 服务器控制台日志服务实现。
//!
//! 实现 [`crate::port::ConsoleService`] 能力端口，组合
//! [`CoreInstanceService`]（按实例定位日志目录）与日志存储能力
//! （`feature::server::log`）向宿主提供控制台日志的增量读取，并组合
//! `feature::mclogs` 提供日志分享能力。
//!
//! 错误分层：内部以应用层主错误 [`ConsoleError`] 为源头，暴露
//! [`ConsoleService`] 时统一转为接口契约错误 [`ConsoleServiceError`]。

use std::sync::Arc;

use async_trait::async_trait;
use sealantern_contract::ConsoleServiceError;
use sealantern_contract::console::{ConsoleLogFilter, ConsoleLogLine};
use sealantern_core::instance::InstanceId;
use sealantern_feature::server::log::{console_line, read_filtered_logs, read_logs};
use sealantern_feature::server::open_instance_database;

use super::{CoreInstanceService, CoreServerService};
use crate::error::ConsoleError;
use crate::port::{ConsoleService, InstanceService};

/// 基于实例目录日志存储的控制台日志服务实现。
pub struct CoreConsoleService {
    instance_service: Arc<CoreInstanceService>,
    server: Arc<CoreServerService>,
}

impl CoreConsoleService {
    /// 创建使用指定实例服务的控制台日志服务；分享结果经 `server` 写进控制台。
    pub fn new(instance_service: Arc<CoreInstanceService>, server: Arc<CoreServerService>) -> Self {
        Self { instance_service, server }
    }
}

#[async_trait]
impl ConsoleService for CoreConsoleService {
    async fn logs(
        &self,
        id: &InstanceId,
        since: i64,
        recent_limit: Option<i64>,
        filter: &ConsoleLogFilter,
    ) -> Result<Vec<ConsoleLogLine>, ConsoleServiceError> {
        // 游标与窗口大小均须非负（窗口至少为 1 行），避免非正窗口被
        // 底层静默解释为"无限制"。
        if since < 0 || recent_limit.is_some_and(|limit| limit <= 0) {
            return Err(ConsoleError::InvalidInput.into());
        }

        // 按实例定位日志目录；日志库不存在时自动创建（幂等）。
        let instance = self
            .instance_service
            .find(id)
            .await
            .map_err(ConsoleError::from)?
            .ok_or(ConsoleError::InstanceNotFound)?;
        let database = open_instance_database(&instance.directory)
            .await
            .map_err(ConsoleError::from)?;
        let lines = if *filter == ConsoleLogFilter::default() {
            read_logs(&database, since, recent_limit).await
        } else {
            read_filtered_logs(&database, since, recent_limit, filter).await
        }
        .map_err(ConsoleError::from)?;

        Ok(lines
            .into_iter()
            .map(|line| console_line(line.id, line.timestamp, line.source, line.line))
            .collect())
    }

    async fn share_logs(
        &self,
        id: &InstanceId,
        content: &str,
    ) -> Result<String, ConsoleServiceError> {
        // 空内容直接拒绝，避免向远端发送无意义的请求。
        if content.trim().is_empty() {
            return Err(ConsoleError::InvalidInput.into());
        }

        // 委托 feature 的 mclo.gs 分享能力；底层网络 / 服务端错误
        // 统一收敛为 OperationFailed，不向宿主泄漏远端细节。
        match sealantern_feature::mclogs::share_logs(content.to_owned()).await {
            Ok(url) => {
                self.server
                    .append_app_note(id, "console.log_shared", &[("url", &url)])
                    .await;
                Ok(url)
            }
            Err(_) => {
                self.server
                    .append_app_note(id, "console.log_share_failed", &[])
                    .await;
                Err(ConsoleServiceError::OperationFailed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sealantern_core::instance::{InstanceSpec, LocalLaunch, StartupMode};
    use sealantern_feature::config::SettingsManager;
    use sealantern_feature::server::log::LogSource;
    use sealantern_feature::server::open_instance_database;
    use sealantern_infra::persistence::SqlValue;

    use super::*;

    /// 以给定路径的父目录作为设置根装配实例服务和控制台服务（该根下 `instances/`
    /// 即主实例容器）。
    async fn test_console(
        settings_file: PathBuf,
    ) -> (Arc<CoreInstanceService>, CoreConsoleService) {
        let manager = SettingsManager::load(settings_file)
            .await
            .expect("实例服务应创建成功");
        let settings = Arc::new(crate::service::CoreSettingsService::with_manager(manager));
        let instances = Arc::new(CoreInstanceService::new(settings.clone()));
        let server = Arc::new(CoreServerService::new(instances.clone(), settings));
        (instances.clone(), CoreConsoleService::new(instances, server))
    }

    fn sample_spec(id: &str, directory: PathBuf) -> InstanceSpec {
        InstanceSpec {
            id: InstanceId::new(id).expect("valid id"),
            name: format!("服务器-{id}"),
            aliases: Vec::new(),
            core_type: "paper".into(),
            core_version: "1.20.4".into(),
            game_version: "1.20.4".into(),
            required_java: None,
            directory: directory.clone(),
            port: 25565,
            max_memory_mib: 2048,
            min_memory_mib: 512,
            created_at_unix_secs: 0,
            last_started_at_unix_secs: None,
            server_metadata: None,
            launch: LocalLaunch {
                startup_mode: StartupMode::Jar,
                startup_target: Some(directory.join("server.jar")),
                custom_command: None,
                custom_executable: None,
                custom_arguments: Vec::new(),
                java_executable: None,
                jvm_arguments: Vec::new(),
            },
        }
    }

    #[tokio::test]
    async fn logs_reads_persisted_lines_from_instance_directory() {
        let temp = tempfile::tempdir().expect("临时目录应创建成功");
        let instance_dir = temp.path().join("server-a");
        std::fs::create_dir_all(&instance_dir).expect("实例目录应创建成功");

        let (instance_service, console) = test_console(temp.path().join("settings.json")).await;
        instance_service
            .create(sample_spec("a", instance_dir.clone()))
            .await
            .expect("实例应创建成功");

        // 预置日志数据（模拟输出管线写入）。
        let database = open_instance_database(&instance_dir)
            .await
            .expect("日志库应初始化");
        database
            .insert(
                "INSERT INTO log_lines (timestamp, source, line) VALUES (?1, ?2, ?3)",
                [
                    SqlValue::Integer(1000),
                    SqlValue::Text(LogSource::Server.as_str().to_owned()),
                    SqlValue::Text("line one".to_owned()),
                ],
            )
            .await
            .expect("日志行应写入成功");

        let lines = console
            .logs(
                &InstanceId::new("a".to_owned()).expect("valid id"),
                0,
                None,
                &ConsoleLogFilter::default(),
            )
            .await
            .expect("读取应成功");

        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].sequence, 1);
        assert_eq!(lines[0].source, "server");
        assert_eq!(lines[0].line, "line one");
    }

    #[tokio::test]
    async fn logs_rejects_negative_since() {
        let root = tempfile::tempdir().expect("临时目录应创建成功");
        let (_, console) = test_console(root.path().join("settings.json")).await;

        let result = console
            .logs(
                &InstanceId::new("a".to_owned()).expect("valid id"),
                -1,
                None,
                &ConsoleLogFilter::default(),
            )
            .await;
        assert!(matches!(result, Err(ConsoleServiceError::InvalidInput)));
    }

    #[tokio::test]
    async fn logs_rejects_non_positive_recent_limit() {
        let root = tempfile::tempdir().expect("临时目录应创建成功");
        let (_, console) = test_console(root.path().join("settings.json")).await;

        for invalid in [Some(0), Some(-3)] {
            let result = console
                .logs(
                    &InstanceId::new("a".to_owned()).expect("valid id"),
                    0,
                    invalid,
                    &ConsoleLogFilter::default(),
                )
                .await;
            assert!(matches!(result, Err(ConsoleServiceError::InvalidInput)));
        }
    }

    #[tokio::test]
    async fn logs_reports_missing_instance() {
        let root = tempfile::tempdir().expect("临时目录应创建成功");
        let (_, console) = test_console(root.path().join("settings.json")).await;

        let result = console
            .logs(
                &InstanceId::new("missing".to_owned()).expect("valid id"),
                0,
                None,
                &ConsoleLogFilter::default(),
            )
            .await;
        assert!(matches!(result, Err(ConsoleServiceError::InstanceNotFound)));
    }
}
