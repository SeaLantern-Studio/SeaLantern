//! 服务器日志数据库的存储与读取。
//!
//! 服务器控制台日志存在实例数据库（[`crate::server::database`]）的 `log_lines`
//! 表里，按行号游标增量读取。本模块只承载日志表结构与读写语义，不绑定任何宿主。

use sealantern_contract::console::ConsoleLogFilter;
use sealantern_infra::persistence::{Migration, PersistenceError, SqlValue, SqliteDatabase};

use super::line::detect_level;

/// 日志表。早期版本直接用这条语句建表、没有迁移记录，所以必须保持幂等。
pub(crate) const MIGRATION: Migration = Migration {
    version: 1,
    name: "log_lines",
    sql: "CREATE TABLE IF NOT EXISTS log_lines (\
     id INTEGER PRIMARY KEY AUTOINCREMENT,\
     timestamp INTEGER NOT NULL,\
     source TEXT NOT NULL CHECK(source IN ('sealantern', 'server')),\
     line TEXT NOT NULL\
 )",
};

/// 去掉来源只能是 `sealantern` / `server` 的限制。SQLite 不能单独去掉约束，只能重建表；
/// 行号要原样保留，读取方拿它当游标。
pub(crate) const SOURCE_MIGRATION: Migration = Migration {
    version: 3,
    name: "log_lines_open_source",
    sql: "CREATE TABLE log_lines_new (\
     id INTEGER PRIMARY KEY AUTOINCREMENT,\
     timestamp INTEGER NOT NULL,\
     source TEXT NOT NULL,\
     line TEXT NOT NULL\
 );\
 INSERT INTO log_lines_new (id, timestamp, source, line) \
     SELECT id, timestamp, source, line FROM log_lines ORDER BY id;\
 DROP TABLE log_lines;\
 ALTER TABLE log_lines_new RENAME TO log_lines;",
};

/// 一条持久化的日志行（含递增游标）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// 行号（单调递增游标，用于增量读取）。
    pub id: i64,
    /// 写入时刻（Unix 秒）。
    pub timestamp: i64,
    /// 日志来源标识（见 [`LogSource`](super::LogSource)）。
    pub source: String,
    /// 日志行文本。
    pub line: String,
}

/// 读取 `id` 大于 `since` 的日志行，按行号升序返回。
///
/// `recent_limit` 提供时，仅返回最近 `recent_limit` 行窗口内的匹配行
/// （用于前端"最近 N 行"滚动视图）；`Some(0)` 显式报错 [`PersistenceError::InvalidInput`]（注：由于上层已经存在限制，此处为兜底），
/// `None` 返回全部匹配行。
pub async fn read_logs(
    database: &SqliteDatabase,
    since: i64,
    recent_limit: Option<i64>,
) -> Result<Vec<LogLine>, PersistenceError> {
    let rows = match recent_limit {
        Some(limit) if limit > 0 => {
            database
                .query(
                    "SELECT id, timestamp, source, line FROM (\
                         SELECT id, timestamp, source, line FROM log_lines \
                         WHERE id > ?1 ORDER BY id DESC LIMIT ?2\
                     ) recent ORDER BY id ASC",
                    [SqlValue::Integer(since), SqlValue::Integer(limit)],
                    map_log_line,
                )
                .await?
        }
        Some(_) => {
            return Err(PersistenceError::InvalidInput {
                reason: format!("recent_limit must be positive, got {:?}", recent_limit),
            });
        }
        None => {
            database
                .query(
                    "SELECT id, timestamp, source, line FROM log_lines \
                     WHERE id > ?1 ORDER BY id ASC",
                    std::iter::once(SqlValue::Integer(since)),
                    map_log_line,
                )
                .await?
        }
    };
    Ok(rows)
}

/// 按级别筛选时一次读多少行。级别不在表里，要逐行识别；分批读，中间可以让日志写入插进来。
const FILTER_BATCH: i64 = 20_000;

/// 和 [`read_logs`] 一样，但只返回符合 `filter` 的行；`recent_limit` 数的也是符合的行，
/// 所以能找到早就不在最近窗口里的日志。
pub async fn read_filtered_logs(
    database: &SqliteDatabase,
    since: i64,
    recent_limit: Option<i64>,
    filter: &ConsoleLogFilter,
) -> Result<Vec<LogLine>, PersistenceError> {
    if recent_limit.is_some_and(|limit| limit <= 0) {
        return Err(PersistenceError::InvalidInput {
            reason: format!("recent_limit must be positive, got {recent_limit:?}"),
        });
    }

    let mut conditions = String::new();
    let mut values = Vec::new();
    if let Some(from) = filter.from {
        conditions.push_str(" AND timestamp >= ?");
        values.push(SqlValue::Integer(from));
    }
    if let Some(to) = filter.to {
        conditions.push_str(" AND timestamp < ?");
        values.push(SqlValue::Integer(to));
    }
    if !filter.sources.is_empty() {
        let marks = vec!["?"; filter.sources.len()].join(", ");
        conditions.push_str(&format!(" AND source IN ({marks})"));
        values.extend(filter.sources.iter().cloned().map(SqlValue::Text));
    }
    let sql = format!(
        "SELECT id, timestamp, source, line FROM log_lines \
         WHERE id > ? AND id < ?{conditions} ORDER BY id DESC LIMIT ?"
    );

    let wanted =
        recent_limit.map_or(usize::MAX, |limit| usize::try_from(limit).unwrap_or(usize::MAX));
    let batch = match recent_limit {
        Some(limit) if filter.levels.is_empty() => limit,
        _ => FILTER_BATCH,
    };
    let mut before = i64::MAX;
    let mut found = Vec::new();
    // 从最新的往回找，够了就停
    loop {
        let mut params = vec![SqlValue::Integer(since), SqlValue::Integer(before)];
        params.extend(values.iter().cloned());
        params.push(SqlValue::Integer(batch));
        let levels = filter.levels.clone();
        let rows = database
            .query(sql.clone(), params, move |row| {
                let line = map_log_line(row)?;
                let matched =
                    levels.is_empty() || levels.contains(&detect_level(&line.source, &line.line).0);
                Ok((line.id, matched.then_some(line)))
            })
            .await?;
        let exhausted = (rows.len() as i64) < batch;
        before = rows.last().map_or(since, |(id, _)| *id);
        found.extend(rows.into_iter().filter_map(|(_, line)| line));
        if exhausted || found.len() >= wanted {
            break;
        }
    }
    found.truncate(wanted);
    found.reverse();
    Ok(found)
}

fn map_log_line(row: &rusqlite::Row<'_>) -> rusqlite::Result<LogLine> {
    Ok(LogLine {
        id: row.get(0)?,
        timestamp: row.get(1)?,
        source: row.get(2)?,
        line: row.get(3)?,
    })
}

#[cfg(test)]
mod tests {
    use crate::server::database::{InstanceDatabase, open_instance_database};
    use crate::server::log::LogSource;

    use super::*;

    async fn open_test_database() -> (tempfile::TempDir, InstanceDatabase) {
        let directory = tempfile::tempdir().expect("临时目录应创建成功");
        let database = open_instance_database(directory.path())
            .await
            .expect("日志数据库应初始化成功");
        (directory, database)
    }

    async fn insert_line(
        database: &SqliteDatabase,
        timestamp: i64,
        source: LogSource,
        line: &str,
    ) -> i64 {
        database
            .insert(
                "INSERT INTO log_lines (timestamp, source, line) VALUES (?1, ?2, ?3)",
                [
                    SqlValue::Integer(timestamp),
                    SqlValue::Text(source.as_str().to_owned()),
                    SqlValue::Text(line.to_owned()),
                ],
            )
            .await
            .expect("日志行应写入成功")
    }

    #[tokio::test]
    async fn filtered_logs_combine_conditions_and_count_only_matches() {
        use sealantern_contract::console::ConsoleLogLevel;

        let (_directory, database) = open_test_database().await;
        for (timestamp, source, line) in [
            (10, LogSource::Server, "[a/ERROR]: old"),
            (20, LogSource::Server, "[a/INFO]: hello"),
            (20, LogSource::User, "say [ERROR]"),
            (30, LogSource::SeaLantern, "[Sea Lantern] [ERROR] failed"),
            (40, LogSource::Server, "[a/ERROR]: new"),
            (50, LogSource::Server, "[a/WARN]: slow"),
        ] {
            insert_line(&database, timestamp, source, line).await;
        }
        let ids = async |since, limit, filter: ConsoleLogFilter| {
            let lines = read_filtered_logs(&database, since, limit, &filter)
                .await
                .expect("读取应成功");
            lines.iter().map(|line| line.id).collect::<Vec<_>>()
        };
        let errors = ConsoleLogFilter {
            levels: vec![ConsoleLogLevel::Error],
            ..Default::default()
        };

        assert_eq!(ids(0, None, errors.clone()).await, [1, 4, 5]);
        assert_eq!(ids(0, Some(2), errors.clone()).await, [4, 5]);
        assert_eq!(ids(4, Some(2), errors.clone()).await, [5]);
        let server = ConsoleLogFilter {
            sources: vec!["server".into()],
            ..errors.clone()
        };
        assert_eq!(ids(0, None, server).await, [1, 5]);
        let window = ConsoleLogFilter {
            from: Some(20),
            to: Some(40),
            ..Default::default()
        };
        assert_eq!(ids(0, None, window.clone()).await, [2, 3, 4]);
        assert_eq!(ids(0, Some(2), window).await, [3, 4]);
        let mixed = ConsoleLogFilter {
            levels: vec![ConsoleLogLevel::None, ConsoleLogLevel::Warning],
            ..Default::default()
        };
        assert_eq!(ids(0, None, mixed).await, [3, 6]);
        assert!(
            read_filtered_logs(&database, 0, Some(0), &errors)
                .await
                .is_err()
        );
    }

    /// 符合的行在很前面，要读好几批才找得到。
    #[tokio::test]
    async fn filtered_logs_reach_matches_many_batches_back() {
        use sealantern_contract::console::ConsoleLogLevel;

        let (_directory, database) = open_test_database().await;
        insert_line(&database, 1, LogSource::Server, "[a/ERROR]: first").await;
        database
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1) \
                 INSERT INTO log_lines (timestamp, source, line) SELECT 2, 'server', '[a/INFO]: x' FROM n",
                [SqlValue::Integer(FILTER_BATCH * 2)],
            )
            .await
            .expect("日志行应写入成功");
        let filter = ConsoleLogFilter {
            levels: vec![ConsoleLogLevel::Error],
            ..Default::default()
        };
        let lines = read_filtered_logs(&database, 0, Some(5), &filter)
            .await
            .expect("读取应成功");
        assert_eq!(lines.iter().map(|line| line.id).collect::<Vec<_>>(), [1]);
    }

    #[tokio::test]
    async fn recent_limit_is_invalid() {
        let (_directory, database) = open_test_database().await;
        insert_line(&database, 1000, LogSource::SeaLantern, "sea line").await;

        let invalid_values = vec![0, -1, -100];

        for invalid_limit in invalid_values {
            let result = read_logs(&database, 0, Some(invalid_limit)).await;

            match result {
                Err(PersistenceError::InvalidInput { reason }) => {
                    assert!(
                        reason.contains("recent_limit must be positive"),
                        "不正确的报错语句: {}",
                        reason
                    );
                    assert!(
                        reason.contains(&invalid_limit.to_string()),
                        "错误信息未包含错误的recent_limit: {}",
                        reason
                    );
                }
                _ => {
                    panic!("输入为非正值时理应报错")
                }
            }
        }
    }

    #[tokio::test]
    async fn reopening_preserves_data() {
        let (directory, first) = open_test_database().await;
        let id = insert_line(&first, 1000, LogSource::Server, "first line").await;
        drop(first);

        // 连接关闭后重新打开不报错，数据不丢失。
        let second = open_instance_database(directory.path())
            .await
            .expect("重复打开应幂等");
        let lines = read_logs(&second, 0, None).await.expect("读取应成功");

        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].id, id);
        assert_eq!(lines[0].timestamp, 1000);
        assert_eq!(lines[0].source, "server");
        assert_eq!(lines[0].line, "first line");
    }

    #[tokio::test]
    async fn read_logs_returns_only_lines_after_since() {
        let (_directory, database) = open_test_database().await;
        insert_line(&database, 1000, LogSource::SeaLantern, "sea line").await;
        let second = insert_line(&database, 2000, LogSource::Server, "server line").await;

        let lines = read_logs(&database, second - 1, None)
            .await
            .expect("读取应成功");

        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].line, "server line");
    }

    #[tokio::test]
    async fn read_logs_with_recent_limit_returns_latest_window() {
        let (_directory, database) = open_test_database().await;
        for index in 1..=5 {
            insert_line(&database, index * 1000, LogSource::Server, &format!("line {index}")).await;
        }

        // 最近 3 行窗口内、id > 0 的行。
        let lines = read_logs(&database, 0, Some(3)).await.expect("读取应成功");
        let texts: Vec<&str> = lines.iter().map(|line| line.line.as_str()).collect();
        assert_eq!(texts, ["line 3", "line 4", "line 5"]);

        // 窗口与 since 组合：id > 3 且最近 3 行内 → 只剩 line 4、line 5。
        let lines = read_logs(&database, 3, Some(3)).await.expect("读取应成功");
        let texts: Vec<&str> = lines.iter().map(|line| line.line.as_str()).collect();
        assert_eq!(texts, ["line 4", "line 5"]);
    }
}
