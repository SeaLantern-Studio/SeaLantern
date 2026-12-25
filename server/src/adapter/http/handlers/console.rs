//! 服务器控制台日志 REST handler。
//!
//! 提供服务器控制台日志的增量读取接口，薄转发到
//! [`CoreConsoleService`](sealantern_application::service::CoreConsoleService)
//! 并收敛错误为 [`HttpError`](super::super::error::HttpError)。

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;

use sealantern_application::port::ConsoleService;
use sealantern_contract::console::{ConsoleLogFilter, ConsoleLogLevel, ConsoleLogLine};
use sealantern_core::instance::InstanceId;

use super::super::error::HttpError;
use super::super::state::AppState;

/// 日志读取的查询参数。
#[derive(Debug, Default, Deserialize)]
pub struct ConsoleLogQuery {
    /// 起始行号游标（默认 0）。
    pub since: Option<i64>,
    /// 最近 N 行窗口（缺省返回全部）。
    pub limit: Option<i64>,
    /// 只要这些级别，逗号分隔（如 `error,none`）。
    pub levels: Option<String>,
    /// 只要这些来源，逗号分隔（如 `server,sealantern::user`）。
    pub sources: Option<String>,
    /// 从这一刻起（Unix 秒，含）。
    pub from: Option<i64>,
    /// 到这一刻为止（Unix 秒，不含）。
    pub to: Option<i64>,
}

impl ConsoleLogQuery {
    /// 组成筛选条件；不认识的级别视为客户端错误。
    fn filter(&self) -> Result<ConsoleLogFilter, HttpError> {
        let levels = split_list(self.levels.as_deref())
            .map(|level| {
                serde_json::from_value::<ConsoleLogLevel>(level.into())
                    .map_err(|_| HttpError::bad_request("invalid_log_level", "invalid log level"))
            })
            .collect::<Result<_, _>>()?;
        Ok(ConsoleLogFilter {
            levels,
            sources: split_list(self.sources.as_deref())
                .map(str::to_owned)
                .collect(),
            from: self.from,
            to: self.to,
        })
    }
}

/// 拆开逗号分隔的参数，忽略空项。
fn split_list(value: Option<&str>) -> impl Iterator<Item = &str> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

/// 解析路径参数中的实例 ID，非法输入视为客户端错误。
fn parse_id(raw: &str) -> Result<InstanceId, HttpError> {
    InstanceId::new(raw.to_owned())
        .map_err(|_| HttpError::bad_request("invalid_instance_id", "invalid instance id"))
}

/// `GET /api/instances/{id}/logs?since=&limit=&levels=&sources=&from=&to=` — 读取服务器控制台日志。
pub async fn console_logs(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ConsoleLogQuery>,
) -> Result<Json<Vec<ConsoleLogLine>>, HttpError> {
    let id = parse_id(&id)?;
    let filter = query.filter()?;
    state
        .console()
        .logs(&id, query.since.unwrap_or(0), query.limit, &filter)
        .await
        .map(Json)
        .map_err(HttpError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_becomes_a_filter() {
        let query = ConsoleLogQuery {
            levels: Some("error, none".into()),
            sources: Some("server,sealantern::user,".into()),
            from: Some(5),
            ..Default::default()
        };
        assert_eq!(
            query.filter().expect("条件应有效"),
            ConsoleLogFilter {
                levels: vec![ConsoleLogLevel::Error, ConsoleLogLevel::None],
                sources: vec!["server".into(), "sealantern::user".into()],
                from: Some(5),
                to: None,
            }
        );
        let unknown = ConsoleLogQuery {
            levels: Some("loud".into()),
            ..Default::default()
        };
        assert!(unknown.filter().is_err());
    }
}
