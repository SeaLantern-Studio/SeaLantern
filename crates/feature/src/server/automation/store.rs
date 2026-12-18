//! 自动任务的执行记录、未执行记录和计数，存在实例数据库（[`crate::server::database`]）里。
//!
//! 任务定义在任务文件里（见 [`super::task_file`]）；这里只存会频繁变化的东西。
//! 任务删除后记录保留，标上 `task_deleted`。排队中的执行（队列本身）只在内存里，不落库；但定时
//! 触发的计划时间和它处理到哪一步（[`PlannedState`]，包括「待开始」）会落库，软件重新启动后据此
//! 重算还没开始的。时间列存 Unix 毫秒；错过的时间点分段另有格式（按秒，见 `missed_json`）。

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{OptionalExtension, Row};
use sealantern_contract::automation::{
    AutomationRun, LastRun, PageCursor, RunStatus, RunStep, SkipReason, SkippedTrigger, StepStatus,
    TimeSegment,
};
use sealantern_infra::persistence::{Migration, PersistenceError, SqlValue, SqliteDatabase};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// 自动任务的全部表。自动任务没有随任何版本发布过，表结构有变化直接改这里，不追加新版本。
///
/// 错过合成一条执行记录，时间点分段存在 `automation_runs.missed`；调度把检查到的时间点记在
/// `automation_task_state.checked_until`，软件重新运行时据此算出错过了哪些。
///
/// `seen_enabled`、`seen_max_runs` 是软件上次看到的任务定义里的启用状态和总执行次数
/// （见 [`SeenLimits`]）：软件关着时任务文件被改成启用、改了次数，下次读到时照样重新计数。
/// `seen_enabled` 为空表示还没记过（`seen_max_runs` 为空表示不限次数）。`quota_stopped` 是
/// 因总执行次数用完自动停用（[`mark_quota_stop`]），和用户停用区分。
pub(crate) const MIGRATION: Migration = Migration {
    version: 2,
    name: "automation",
    sql: "CREATE TABLE automation_runs (\
         id TEXT PRIMARY KEY NOT NULL,\
         task_id TEXT NOT NULL,\
         task_name TEXT NOT NULL,\
         task_deleted INTEGER NOT NULL DEFAULT 0,\
         trigger TEXT NOT NULL,\
         queued_at INTEGER,\
         started_at INTEGER NOT NULL,\
         finished_at INTEGER,\
         status TEXT NOT NULL,\
         error TEXT,\
         steps TEXT NOT NULL,\
         recordings TEXT NOT NULL,\
         missed TEXT\
     );\
     CREATE INDEX automation_runs_task ON automation_runs (task_id, started_at);\
     CREATE INDEX automation_runs_started ON automation_runs (started_at);\
     CREATE TABLE automation_skips (\
         id TEXT PRIMARY KEY NOT NULL,\
         task_id TEXT NOT NULL,\
         task_name TEXT NOT NULL,\
         task_deleted INTEGER NOT NULL DEFAULT 0,\
         at INTEGER NOT NULL,\
         reason TEXT NOT NULL,\
         limit_value INTEGER,\
         trigger TEXT NOT NULL\
     );\
     CREATE INDEX automation_skips_task ON automation_skips (task_id, at);\
     CREATE INDEX automation_skips_at ON automation_skips (at);\
     CREATE TABLE automation_task_state (\
         task_id TEXT PRIMARY KEY NOT NULL,\
         run_count INTEGER NOT NULL DEFAULT 0,\
         skipped_unseen INTEGER NOT NULL DEFAULT 0,\
         checked_until INTEGER,\
         seen_enabled INTEGER,\
         seen_max_runs INTEGER,\
         quota_stopped INTEGER NOT NULL DEFAULT 0\
     );\
     CREATE TABLE automation_planned (\
         task_id TEXT NOT NULL,\
         planned_at INTEGER NOT NULL,\
         state TEXT NOT NULL,\
         PRIMARY KEY (task_id, planned_at)\
     );",
};

/// 一个定时计划时间（[`sealantern_contract::automation::RunTrigger::planned_at`]）处理到哪一步了，存在 `automation_planned`，
/// 和可以裁掉的执行记录、未执行记录分开：软件在处理到一半时退出，重新启动后靠它分清哪些
/// 计划时间已经处理过（不再执行、不再记成错过），哪些还要按规则重算。
///
/// 只在还可能用到的时候留着：
/// - 计划时间不晚于检查到的时间点（`planned_at <= checked_until`）、又不是「待开始」的删掉
///   （[`finish_due`]）；
/// - 检查到的时间点被重设（新建、启停、改定时、恢复备份等，[`reset_progress`]）时，除了还在
///   内存队列里、照样会执行的「待开始」，这个任务的都删掉；
/// - 任务删除、文件不见时整个任务的都删掉。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedState {
    /// 在排队、还没开始：软件退出时排队就没了，重新启动后按补跑、错过的规则重算。
    Pending,
    /// 已经开始执行（和执行记录、已执行次数在同一次写入里记下）。
    Started,
    /// 没执行（正在执行时跳过、队列满、次数保护），已经记了未执行。
    Skipped,
    /// 用户从队列里移出：这次永久取消。
    Removed,
}

impl PlannedState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Started => "started",
            Self::Skipped => "skipped",
            Self::Removed => "removed",
        }
    }
}

/// 卡片上的计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskCounters {
    pub run_count: u32,
    pub skipped_unseen: u32,
}

fn millis(at: DateTime<Utc>) -> SqlValue {
    SqlValue::Integer(at.timestamp_millis())
}

fn optional_millis(at: Option<DateTime<Utc>>) -> SqlValue {
    at.map_or(SqlValue::Null, millis)
}

fn from_millis(value: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(value).single().unwrap_or_default()
}

fn json<T: Serialize>(value: &T) -> SqlValue {
    // 契约类型序列化不会失败。
    SqlValue::Text(serde_json::to_string(value).unwrap_or_default())
}

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

/// 用 serde 的 snake_case 名字存枚举，读回来时同样解析。
fn enum_text<T: Serialize>(value: T) -> SqlValue {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => SqlValue::Text(name),
        _ => SqlValue::Null,
    }
}

fn parse_json<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    let raw: String = row.get(index)?;
    serde_json::from_str(&raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn parse_enum<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    let raw: String = row.get(index)?;
    serde_json::from_value(serde_json::Value::String(raw)).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

const RUN_COLUMNS: &str = "id, task_id, task_name, task_deleted, trigger, queued_at, started_at, \
                           finished_at, status, error, steps, recordings, missed";

/// 错过的时间点存成 `[[起点（秒）, 间隔（秒）, 个数], …]`，比逐个写时间短得多；
/// 错过太多、没有逐个列出时存成 `{"over": 个数}`（见 [`AutomationRun::missed_over`]）。
fn missed_json(segments: &[TimeSegment], over: Option<u32>) -> SqlValue {
    if let Some(over) = over {
        return json(&serde_json::json!({ "over": over }));
    }
    if segments.is_empty() {
        return SqlValue::Null;
    }
    let packed: Vec<[i64; 3]> = segments
        .iter()
        .map(|segment| {
            [
                segment.start.timestamp(),
                i64::from(segment.step_seconds),
                i64::from(segment.count),
            ]
        })
        .collect();
    json(&packed)
}

fn parse_missed(raw: Option<String>) -> (Vec<TimeSegment>, Option<u32>) {
    let Some(raw) = raw else {
        return (Vec::new(), None);
    };
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    if let Some(over) = value.get("over").and_then(serde_json::Value::as_u64) {
        return (Vec::new(), u32::try_from(over).ok());
    }
    let packed: Vec<[i64; 3]> = serde_json::from_value(value).unwrap_or_default();
    let segments = packed
        .into_iter()
        .filter_map(|[start, step, count]| {
            Some(TimeSegment {
                start: Utc.timestamp_opt(start, 0).single()?,
                step_seconds: u32::try_from(step).ok()?,
                count: u32::try_from(count).ok()?,
            })
        })
        .collect();
    (segments, None)
}

fn map_run(row: &Row<'_>) -> rusqlite::Result<AutomationRun> {
    let error: Option<String> = row.get(9)?;
    let (missed, missed_over) = parse_missed(row.get(12)?);
    Ok(AutomationRun {
        id: row.get(0)?,
        task_id: row.get(1)?,
        task_name: row.get(2)?,
        task_deleted: row.get(3)?,
        trigger: parse_json(row, 4)?,
        queued_at: row.get::<_, Option<i64>>(5)?.map(from_millis),
        started_at: from_millis(row.get(6)?),
        finished_at: row.get::<_, Option<i64>>(7)?.map(from_millis),
        status: parse_enum(row, 8)?,
        error: match error {
            Some(raw) => serde_json::from_str(&raw).ok(),
            None => None,
        },
        steps: parse_json(row, 10)?,
        recordings: parse_json(row, 11)?,
        missed,
        missed_over,
    })
}

fn run_values(run: &AutomationRun) -> Vec<SqlValue> {
    vec![
        text(&run.id),
        text(&run.task_id),
        text(&run.task_name),
        SqlValue::Integer(i64::from(run.task_deleted)),
        json(&run.trigger),
        optional_millis(run.queued_at),
        millis(run.started_at),
        optional_millis(run.finished_at),
        enum_text(run.status),
        run.error.as_ref().map_or(SqlValue::Null, json),
        json(&run.steps),
        json(&run.recordings),
        missed_json(&run.missed, run.missed_over),
    ]
}

/// 写入或整条替换一次执行（开始时写入，每走一步更新）。
pub async fn save_run(
    database: &SqliteDatabase,
    run: &AutomationRun,
) -> Result<(), PersistenceError> {
    database
        .execute(save_run_sql(), run_values(run))
        .await
        .map(|_| ())
}

/// 写入或整条替换一次执行的语句。已有的记录不改任务名：执行中改了任务名时 `rename_task`
/// 已经改过，执行里拿着的是开始时的旧名字，不能写回去。
fn save_run_sql() -> String {
    format!(
        "INSERT INTO automation_runs ({RUN_COLUMNS}) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
         ON CONFLICT(id) DO UPDATE SET task_id = excluded.task_id, \
         task_deleted = excluded.task_deleted, trigger = excluded.trigger, \
         queued_at = excluded.queued_at, started_at = excluded.started_at, \
         finished_at = excluded.finished_at, status = excluded.status, \
         error = excluded.error, steps = excluded.steps, \
         recordings = excluded.recordings, missed = excluded.missed"
    )
}

pub async fn get_run(
    database: &SqliteDatabase,
    run_id: &str,
) -> Result<Option<AutomationRun>, PersistenceError> {
    database
        .query_one(
            format!("SELECT {RUN_COLUMNS} FROM automation_runs WHERE id = ?1"),
            [text(run_id)],
            map_run,
        )
        .await
}

/// 分页位置换成查询参数：时间（毫秒）和编号。第一页时间取最大，编号不起作用。
fn cursor_values(before: Option<&PageCursor>) -> [SqlValue; 2] {
    match before {
        Some(cursor) => [millis(cursor.at), text(&cursor.id)],
        None => [SqlValue::Integer(i64::MAX), text("")],
    }
}

/// 某个任务的执行记录，从新到旧（同一毫秒的按编号）；`before` 是上一页最后一条。
pub async fn task_runs(
    database: &SqliteDatabase,
    task_id: &str,
    before: Option<&PageCursor>,
    limit: u32,
) -> Result<Vec<AutomationRun>, PersistenceError> {
    let [at, id] = cursor_values(before);
    database
        .query(
            format!(
                "SELECT {RUN_COLUMNS} FROM automation_runs \
                 WHERE task_id = ?1 AND (started_at < ?2 OR (started_at = ?2 AND id < ?3)) \
                 ORDER BY started_at DESC, id DESC LIMIT ?4"
            ),
            [text(task_id), at, id, SqlValue::Integer(i64::from(limit))],
            map_run,
        )
        .await
}

/// 一段时间内开始的执行（包括已删除任务的），按开始时间排序。
/// 错过的记录是一段时间，和这段时间有重叠就算。
pub async fn runs_between(
    database: &SqliteDatabase,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<AutomationRun>, PersistenceError> {
    database
        .query(
            format!(
                "SELECT {RUN_COLUMNS} FROM automation_runs \
                 WHERE (started_at >= ?1 AND started_at < ?2) \
                    OR (status = 'missed' AND started_at < ?2 AND finished_at >= ?1) \
                 ORDER BY started_at"
            ),
            [millis(from), millis(to)],
            map_run,
        )
        .await
}

/// 某个任务最近一次执行完的摘要，卡片用（正在执行的由运行状态显示）。
/// 错过的记录按最后一个错过的时间点算。
pub async fn last_run(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<Option<LastRun>, PersistenceError> {
    database
        .query_one(
            "SELECT id, CASE WHEN status = 'missed' THEN COALESCE(finished_at, started_at) \
                    ELSE started_at END, status, error FROM automation_runs \
             WHERE task_id = ?1 AND status != 'running' \
             ORDER BY started_at DESC LIMIT 1",
            [text(task_id)],
            |row| {
                let error: Option<String> = row.get(3)?;
                Ok(LastRun {
                    id: row.get(0)?,
                    at: from_millis(row.get(1)?),
                    status: parse_enum(row, 2)?,
                    error: error.and_then(|raw| serde_json::from_str(&raw).ok()),
                })
            },
        )
        .await
}

/// 软件上次退出时还在执行的，记为“执行中软件退出”。
pub async fn interrupt_unfinished(
    database: &SqliteDatabase,
    now: DateTime<Utc>,
    error: &sealantern_contract::automation::RunError,
) -> Result<usize, PersistenceError> {
    // 只改 `now` 之前开始的：恢复期间刚开始的执行不是上次没跑完的。排队中的不落库
    let unfinished: Vec<(String, i64, Vec<RunStep>)> = database
        .query(
            "SELECT id, started_at, steps FROM automation_runs \
             WHERE status = 'running' AND started_at < ?1",
            [millis(now)],
            |row| Ok((row.get(0)?, row.get(1)?, parse_json(row, 2)?)),
        )
        .await?;
    let count = unfinished.len();
    for (id, started_at, mut steps) in unfinished {
        // 还标着执行中的步骤（最后那一步和外面的循环）改成跳过，不然详情里一直转圈。
        // 结束时间按最后一步开始的时间算：真正停下的时刻不知道，用下次启动的时间会把
        // 软件关着的时间都算进用时
        let mut last = started_at;
        for step in &mut steps {
            last = last.max(step.at.timestamp_millis());
            if step.status == StepStatus::Running {
                step.status = StepStatus::Skipped;
                step.message = Some(error.message.clone());
            }
        }
        database
            .execute(
                "UPDATE automation_runs SET status = ?1, finished_at = ?2, error = ?3, steps = ?4 \
                 WHERE id = ?5 AND status = 'running'",
                [
                    enum_text(RunStatus::Interrupted),
                    SqlValue::Integer(last),
                    json(error),
                    json(&steps),
                    text(&id),
                ],
            )
            .await?;
    }
    Ok(count)
}

/// 只保留某个任务最近 `keep` 次执行。
pub async fn trim_runs(
    database: &SqliteDatabase,
    task_id: &str,
    keep: u32,
) -> Result<usize, PersistenceError> {
    database
        .execute(
            "DELETE FROM automation_runs WHERE task_id = ?1 AND id NOT IN (\
                 SELECT id FROM automation_runs WHERE task_id = ?1 \
                 ORDER BY started_at DESC LIMIT ?2)",
            [text(task_id), SqlValue::Integer(i64::from(keep))],
        )
        .await
}

const SKIP_COLUMNS: &str = "id, task_id, task_name, task_deleted, at, reason, limit_value, trigger";

fn map_skip(row: &Row<'_>) -> rusqlite::Result<SkippedTrigger> {
    Ok(SkippedTrigger {
        id: row.get(0)?,
        task_id: row.get(1)?,
        task_name: row.get(2)?,
        task_deleted: row.get(3)?,
        at: from_millis(row.get(4)?),
        reason: parse_enum::<SkipReason>(row, 5)?,
        limit: row
            .get::<_, Option<i64>>(6)?
            .and_then(|value| u32::try_from(value).ok()),
        trigger: parse_json(row, 7)?,
    })
}

/// 记一条未执行，并把这个任务的未执行记录裁到最近 `keep` 条。
pub async fn record_skip(
    database: &SqliteDatabase,
    skip: &SkippedTrigger,
    keep: u32,
) -> Result<(), PersistenceError> {
    let values = vec![
        text(&skip.id),
        text(&skip.task_id),
        text(&skip.task_name),
        SqlValue::Integer(i64::from(skip.task_deleted)),
        millis(skip.at),
        enum_text(skip.reason),
        skip.limit
            .map_or(SqlValue::Null, |limit| SqlValue::Integer(i64::from(limit))),
        json(&skip.trigger),
    ];
    let task_id = skip.task_id.clone();
    let planned_at = skip.trigger.planned_at.map(|at| at.timestamp_millis());
    database
        .write("record automation skip", move |transaction| {
            transaction.execute(
                &format!(
                    "INSERT INTO automation_skips ({SKIP_COLUMNS}) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
                ),
                rusqlite::params_from_iter(values),
            )?;
            transaction.execute(
                "DELETE FROM automation_skips WHERE task_id = ?1 AND id NOT IN (\
                     SELECT id FROM automation_skips WHERE task_id = ?1 \
                     ORDER BY at DESC LIMIT ?2)",
                rusqlite::params![task_id, keep],
            )?;
            transaction.execute(
                "INSERT INTO automation_task_state (task_id, skipped_unseen) VALUES (?1, 1) \
                 ON CONFLICT (task_id) DO UPDATE SET skipped_unseen = skipped_unseen + 1",
                [&task_id],
            )?;
            if let Some(at) = planned_at {
                set_planned(transaction, &task_id, at, PlannedState::Skipped)?;
            }
            Ok(())
        })
        .await
}

/// 记下计划时间的状态（覆盖原来的）。
fn set_planned(
    transaction: &rusqlite::Transaction<'_>,
    task_id: &str,
    at: i64,
    state: PlannedState,
) -> rusqlite::Result<()> {
    transaction.execute(
        "INSERT INTO automation_planned (task_id, planned_at, state) VALUES (?1, ?2, ?3) \
         ON CONFLICT (task_id, planned_at) DO UPDATE SET state = excluded.state",
        rusqlite::params![task_id, at, state.as_str()],
    )?;
    Ok(())
}

/// 某个任务的未执行记录，从新到旧（同一毫秒的按编号）；`before` 是上一页最后一条。
pub async fn task_skips(
    database: &SqliteDatabase,
    task_id: &str,
    before: Option<&PageCursor>,
    limit: u32,
) -> Result<Vec<SkippedTrigger>, PersistenceError> {
    let [at, id] = cursor_values(before);
    database
        .query(
            format!(
                "SELECT {SKIP_COLUMNS} FROM automation_skips \
                 WHERE task_id = ?1 AND (at < ?2 OR (at = ?2 AND id < ?3)) \
                 ORDER BY at DESC, id DESC LIMIT ?4"
            ),
            [text(task_id), at, id, SqlValue::Integer(i64::from(limit))],
            map_skip,
        )
        .await
}

/// 一段时间内的未执行记录（包括已删除任务的），日程用。
pub async fn skips_between(
    database: &SqliteDatabase,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<SkippedTrigger>, PersistenceError> {
    database
        .query(
            format!(
                "SELECT {SKIP_COLUMNS} FROM automation_skips \
                 WHERE at >= ?1 AND at < ?2 ORDER BY at"
            ),
            [millis(from), millis(to)],
            map_skip,
        )
        .await
}

pub async fn counters(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<TaskCounters, PersistenceError> {
    let found = database
        .query_one(
            "SELECT run_count, skipped_unseen FROM automation_task_state WHERE task_id = ?1",
            [text(task_id)],
            |row| {
                Ok(TaskCounters {
                    run_count: row.get::<_, i64>(0)?.try_into().unwrap_or(u32::MAX),
                    skipped_unseen: row.get::<_, i64>(1)?.try_into().unwrap_or(u32::MAX),
                })
            },
        )
        .await?;
    Ok(found.unwrap_or_default())
}

/// 自动触发执行了一次，返回新的次数。
pub async fn increment_run_count(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<u32, PersistenceError> {
    let task_id = task_id.to_owned();
    database
        .write("count automation run", move |transaction| {
            transaction.execute(
                "INSERT INTO automation_task_state (task_id, run_count) VALUES (?1, 1) \
                 ON CONFLICT (task_id) DO UPDATE SET run_count = run_count + 1",
                [&task_id],
            )?;
            let count: i64 = transaction.query_row(
                "SELECT run_count FROM automation_task_state WHERE task_id = ?1",
                [&task_id],
                |row| row.get(0),
            )?;
            Ok(count.try_into().unwrap_or(u32::MAX))
        })
        .await
}

/// 软件上次看到的任务定义里的启用状态和总执行次数（`None` 是不限次数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeenLimits {
    pub enabled: bool,
    pub max_runs: Option<u32>,
}

impl SeenLimits {
    /// 从上次看到的变成 `now` 要不要重新计数：停用改成启用、总执行次数变了都要；
    /// 启用改成启用、启用改成停用不用。
    pub fn recount_for(self, now: SeenLimits) -> bool {
        (now.enabled && !self.enabled) || now.max_runs != self.max_runs
    }
}

/// 这个实例里记过的所有任务的 [`SeenLimits`]，按任务 id。没记过的不在里面。
pub async fn seen_limits(
    database: &SqliteDatabase,
) -> Result<std::collections::HashMap<String, SeenLimits>, PersistenceError> {
    let rows = database
        .query(
            "SELECT task_id, seen_enabled, seen_max_runs FROM automation_task_state \
             WHERE seen_enabled IS NOT NULL",
            Vec::<SqlValue>::new(),
            |row| {
                let max_runs: Option<i64> = row.get(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    SeenLimits {
                        enabled: row.get::<_, i64>(1)? != 0,
                        max_runs: max_runs.map(|max| max.try_into().unwrap_or(u32::MAX)),
                    },
                ))
            },
        )
        .await?;
    Ok(rows.into_iter().collect())
}

/// 记下这次看到的启用状态和总执行次数；`reset_count` 时同时把已执行次数清零（同一次写入，
/// 不会只做一半）。重新启用了、重新计数了，就不再是「因次数用完自动停用」
/// （见 [`mark_quota_stop`]）；只改了别的（名字、补跑设置）的照旧。
pub async fn record_seen(
    database: &SqliteDatabase,
    task_id: &str,
    seen: SeenLimits,
    reset_count: bool,
) -> Result<(), PersistenceError> {
    let quota = if seen.enabled || reset_count {
        QuotaStop::Clear
    } else {
        QuotaStop::Keep
    };
    write_seen(database, task_id, seen, reset_count, quota).await
}

/// 总执行次数用完、要自动停用：先标上「因次数用完停用」，再改任务文件、记下看到的停用
/// （[`record_seen`] 会留着这个标记）。和用户停用不同，已经占了名额、还没开始的定时计划时间
/// 照样处理（重新启动后也是，见 [`saved_progress`]），只是不再接受新的自动触发。先标上：改了
/// 文件之后、记下之前退出，重新启动时也认得出不是用户停用的。标记只在任务停用时才起作用。
pub async fn mark_quota_stop(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<(), PersistenceError> {
    database
        .execute(
            "INSERT INTO automation_task_state (task_id, quota_stopped) VALUES (?1, 1) \
             ON CONFLICT (task_id) DO UPDATE SET quota_stopped = 1",
            [text(task_id)],
        )
        .await
        .map(|_| ())
}

/// 「因次数用完停用」的标记怎么改。
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuotaStop {
    Keep,
    Clear,
}

async fn write_seen(
    database: &SqliteDatabase,
    task_id: &str,
    seen: SeenLimits,
    reset_count: bool,
    quota: QuotaStop,
) -> Result<(), PersistenceError> {
    let task_id = task_id.to_owned();
    let keep = i64::from(quota == QuotaStop::Keep);
    database
        .write("record automation task limits", move |transaction| {
            transaction.execute(
                "INSERT INTO automation_task_state (task_id, seen_enabled, seen_max_runs, quota_stopped) \
                 VALUES (?1, ?2, ?3, 0) ON CONFLICT (task_id) DO UPDATE SET \
                 seen_enabled = excluded.seen_enabled, seen_max_runs = excluded.seen_max_runs, \
                 quota_stopped = CASE WHEN ?4 = 1 THEN quota_stopped ELSE 0 END",
                rusqlite::params![task_id, i64::from(seen.enabled), seen.max_runs.map(i64::from), keep],
            )?;
            if reset_count {
                transaction.execute(
                    "UPDATE automation_task_state SET run_count = 0 WHERE task_id = ?1",
                    [&task_id],
                )?;
            }
            Ok(())
        })
        .await
}

/// 调度上次检查到的时间点；没记过时为空。
pub async fn checked_until(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<Option<DateTime<Utc>>, PersistenceError> {
    let found = database
        .query_one(
            "SELECT checked_until FROM automation_task_state WHERE task_id = ?1",
            [text(task_id)],
            |row| row.get::<_, Option<i64>>(0),
        )
        .await?;
    Ok(found.flatten().map(from_millis))
}

/// 数据库里记的一个定时任务的处理进度（软件启动、任务文件放回来时读）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedProgress {
    /// 检查到的时间点，之后的从这里接着算。
    pub checked_until: DateTime<Utc>,
    /// 因总执行次数用完自动停用（[`mark_quota_stop`]）。
    pub quota_stopped: bool,
    /// 上次退出时还在排队、没开始（没移出）的计划时间，从早到晚：重新启动后按补跑、错过的规则
    /// 重算。可能晚于 `checked_until`（排上之后、这一段的进度写下之前退出了）：启用着的任务从
    /// `checked_until` 往后重新推算时本来就会算到它们，因次数用完停用的不再推算，要靠这里。
    pub pending: Vec<DateTime<Utc>>,
}

/// 读一个任务的处理进度；没记过检查到的时间点时为空（从现在算起）。读不出来返回错误，
/// 不当成没记过：当成没记过会从现在算起，把还在排队的、错过的都丢掉。
pub async fn saved_progress(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<Option<SavedProgress>, PersistenceError> {
    let found = database
        .query_one(
            "SELECT checked_until, quota_stopped FROM automation_task_state WHERE task_id = ?1",
            [text(task_id)],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, i64>(1)? != 0)),
        )
        .await?;
    let Some((Some(checked), quota_stopped)) = found else {
        return Ok(None);
    };
    let pending: Vec<i64> = database
        .query(
            "SELECT planned_at FROM automation_planned \
             WHERE task_id = ?1 AND state = ?2 ORDER BY planned_at",
            [text(task_id), text(PlannedState::Pending.as_str())],
            |row| row.get(0),
        )
        .await?;
    Ok(Some(SavedProgress {
        checked_until: from_millis(checked),
        quota_stopped,
        pending: pending.into_iter().map(from_millis).collect(),
    }))
}

/// 重设检查到的时间点（新建、停用、启用、改定时、时钟往回调、恢复备份之后等）。空表示不用
/// 接着算（停用了、不是定时任务）：之后启用时从那时算起，停用期间的时间点不算错过。
/// 重设之前的计划时间状态不再算数，一起清掉；`queued` 是现在还在队列里、照样会执行的计划
/// 时间，它们的「待开始」留着（软件退出后照样按规则重算）。
pub async fn reset_progress(
    database: &SqliteDatabase,
    task_id: &str,
    at: Option<DateTime<Utc>>,
    queued: &[DateTime<Utc>],
) -> Result<(), PersistenceError> {
    let task_id = task_id.to_owned();
    let at = at.map(|at| at.timestamp_millis());
    let queued: Vec<i64> = queued.iter().map(|at| at.timestamp_millis()).collect();
    database
        .write("reset automation schedule progress", move |transaction| {
            // 不再接着算（停用了）：也不再是因次数用完停用，没有要接着处理的了
            transaction.execute(
                "INSERT INTO automation_task_state (task_id, checked_until) VALUES (?1, ?2) \
                 ON CONFLICT (task_id) DO UPDATE SET checked_until = excluded.checked_until, \
                 quota_stopped = CASE WHEN excluded.checked_until IS NULL THEN 0 \
                 ELSE quota_stopped END",
                rusqlite::params![task_id, at],
            )?;
            let mut keep = transaction.prepare(
                "SELECT planned_at FROM automation_planned WHERE task_id = ?1 AND state = ?2",
            )?;
            let pending: Vec<i64> = keep
                .query_map(rusqlite::params![task_id, PlannedState::Pending.as_str()], |row| {
                    row.get(0)
                })?
                .collect::<Result<_, _>>()?;
            drop(keep);
            transaction.execute(
                "DELETE FROM automation_planned WHERE task_id = ?1 AND state != ?2",
                rusqlite::params![task_id, PlannedState::Pending.as_str()],
            )?;
            for at in pending.into_iter().filter(|at| !queued.contains(at)) {
                transaction.execute(
                    "DELETE FROM automation_planned WHERE task_id = ?1 AND planned_at = ?2",
                    rusqlite::params![task_id, at],
                )?;
            }
            Ok(())
        })
        .await
}

/// 某个任务从 `since`（含）起已经处理过的计划时间：开始执行过、记了未执行、用户移出的。
/// 上次处理一段到期时间到一半退出了：这些不再执行、也不再记成错过（开始了没执行完的
/// 恢复时记成中断，不自动重来）。还在排队的（[`PlannedState::Pending`]）不算：软件这次运行时
/// 它们在内存的队列里（由调用方排除），退出后重新启动时照常重算。
pub async fn planned_done(
    database: &SqliteDatabase,
    task_id: &str,
    since: DateTime<Utc>,
) -> Result<std::collections::HashSet<DateTime<Utc>>, PersistenceError> {
    let found: Vec<i64> = database
        .query(
            "SELECT planned_at FROM automation_planned \
             WHERE task_id = ?1 AND planned_at >= ?2 AND state != ?3",
            [text(task_id), millis(since), text(PlannedState::Pending.as_str())],
            |row| row.get(0),
        )
        .await?;
    Ok(found.into_iter().map(from_millis).collect())
}

/// 计划时间 `at` 进了队列：记成待开始。已经有状态的不动（开始得快的已经记成开始了）。
pub async fn mark_pending(
    database: &SqliteDatabase,
    task_id: &str,
    at: DateTime<Utc>,
) -> Result<(), PersistenceError> {
    database
        .execute(
            "INSERT INTO automation_planned (task_id, planned_at, state) VALUES (?1, ?2, ?3) \
             ON CONFLICT (task_id, planned_at) DO NOTHING",
            [text(task_id), millis(at), text(PlannedState::Pending.as_str())],
        )
        .await
        .map(|_| ())
}

/// 用户把这些计划时间从队列里移出：永久取消，重新启动后也不重算。和开始执行（[`start_run`]）
/// 以数据库里的状态为准、只有一方成功：返回已经开始了、没能移出的那些。
pub async fn mark_removed(
    database: &SqliteDatabase,
    task_id: &str,
    times: &[DateTime<Utc>],
) -> Result<Vec<DateTime<Utc>>, PersistenceError> {
    let task_id = task_id.to_owned();
    let times: Vec<i64> = times.iter().map(|at| at.timestamp_millis()).collect();
    database
        .write("remove queued automation runs", move |transaction| {
            let mut started = Vec::new();
            for at in times {
                let state: Option<String> = transaction
                    .query_row(
                        "SELECT state FROM automation_planned WHERE task_id = ?1 AND planned_at = ?2",
                        rusqlite::params![task_id, at],
                        |row| row.get(0),
                    )
                    .optional()?;
                if state.as_deref() == Some(PlannedState::Started.as_str()) {
                    started.push(from_millis(at));
                    continue;
                }
                set_planned(transaction, &task_id, at, PlannedState::Removed)?;
            }
            Ok(started)
        })
        .await
}

/// 开始执行时写下的结果（[`start_run`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartRecord {
    /// 记下了，可以执行。
    Recorded,
    /// 这个计划时间已经被用户从队列里移出（[`mark_removed`]）：不执行，什么都没写。
    Removed,
}

/// 一次执行开始：执行记录、已执行次数（`count` 时加 1）、计划时间记成已开始，在同一次写入里
/// 记下，之后才执行动作。要么都记下，要么都没有：不会出现扣了次数却没有记录、或者执行了
/// 重新启动后却认不出来的情况。
pub async fn start_run(
    database: &SqliteDatabase,
    run: &AutomationRun,
    count: bool,
) -> Result<StartRecord, PersistenceError> {
    let values = run_values(run);
    let task_id = run.task_id.clone();
    let planned_at = run.trigger.planned_at.map(|at| at.timestamp_millis());
    database
        .write("start automation run", move |transaction| {
            if let Some(at) = planned_at {
                let state: Option<String> = transaction
                    .query_row(
                        "SELECT state FROM automation_planned WHERE task_id = ?1 AND planned_at = ?2",
                        rusqlite::params![task_id, at],
                        |row| row.get(0),
                    )
                    .optional()?;
                if state.as_deref() == Some(PlannedState::Removed.as_str()) {
                    return Ok(StartRecord::Removed);
                }
                set_planned(transaction, &task_id, at, PlannedState::Started)?;
            }
            transaction.execute(&save_run_sql(), rusqlite::params_from_iter(values))?;
            if count {
                transaction.execute(
                    "INSERT INTO automation_task_state (task_id, run_count) VALUES (?1, 1) \
                     ON CONFLICT (task_id) DO UPDATE SET run_count = run_count + 1",
                    [&task_id],
                )?;
            }
            Ok(StartRecord::Recorded)
        })
        .await
}

/// 一段到期时间处理完了：这段里错过的记录（有的话）和检查到的时间点一起写，要么都写下、
/// 要么都没写。只写这个任务自己的进度，别的任务处理到一半的不会被顺带写进去。
///
/// `checkpoint` 为空时不动检查到的时间点（这期间定时定义变了，已经按新定义重设过）。往后推时，
/// 越过的计划时间的状态不再需要，清掉（还在排队的留着）；`resolved` 是上次退出时还在排队、
/// 这次处理完了（开始了、记成错过或未执行）的，也清掉。
pub async fn finish_due(
    database: &SqliteDatabase,
    task_id: &str,
    missed: Option<&AutomationRun>,
    checkpoint: Option<DateTime<Utc>>,
    resolved: &[DateTime<Utc>],
) -> Result<(), PersistenceError> {
    let missed = missed.map(run_values);
    let task_id = task_id.to_owned();
    let resolved: Vec<i64> = resolved.iter().map(|at| at.timestamp_millis()).collect();
    database
        .write("record automation due times", move |transaction| {
            if let Some(values) = missed {
                transaction.execute(
                    &format!(
                        "INSERT INTO automation_runs ({RUN_COLUMNS}) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
                    ),
                    rusqlite::params_from_iter(values),
                )?;
            }
            let Some(until) = checkpoint.map(|until| until.timestamp_millis()) else {
                return Ok(());
            };
            transaction.execute(
                "INSERT INTO automation_task_state (task_id, checked_until) VALUES (?1, ?2) \
                 ON CONFLICT (task_id) DO UPDATE SET checked_until = excluded.checked_until",
                rusqlite::params![task_id, until],
            )?;
            transaction.execute(
                "DELETE FROM automation_planned \
                 WHERE task_id = ?1 AND planned_at <= ?2 AND state != ?3",
                rusqlite::params![task_id, until, PlannedState::Pending.as_str()],
            )?;
            for at in resolved {
                transaction.execute(
                    "DELETE FROM automation_planned \
                     WHERE task_id = ?1 AND planned_at = ?2 AND state = ?3",
                    rusqlite::params![task_id, at, PlannedState::Pending.as_str()],
                )?;
            }
            Ok(())
        })
        .await
}

/// 看过“未执行”列表后清零。
pub async fn clear_skipped_unseen(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<(), PersistenceError> {
    database
        .execute(
            "UPDATE automation_task_state SET skipped_unseen = 0 WHERE task_id = ?1",
            [text(task_id)],
        )
        .await
        .map(|_| ())
}

/// 任务删除：记录保留并标记，计数删掉。
pub async fn mark_task_deleted(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<(), PersistenceError> {
    let task_id = task_id.to_owned();
    database
        .write("mark automation task deleted", move |transaction| {
            transaction.execute(
                "UPDATE automation_runs SET task_deleted = 1 WHERE task_id = ?1",
                [&task_id],
            )?;
            transaction.execute(
                "UPDATE automation_skips SET task_deleted = 1 WHERE task_id = ?1",
                [&task_id],
            )?;
            transaction
                .execute("DELETE FROM automation_task_state WHERE task_id = ?1", [&task_id])?;
            transaction.execute("DELETE FROM automation_planned WHERE task_id = ?1", [&task_id])?;
            Ok(())
        })
        .await
}

/// 任务文件在软件外面不见了（手删、移走）：记录标成已删除，但计数（已执行次数、没看过的
/// 未执行条数）留着——文件放回来时 id 一样，就是同一个任务，次数接着算，不能当新任务。
/// 只清掉「检查到的时间点」：不见的这段时间不算错过。在软件里删除任务用 [`mark_task_deleted`]。
pub async fn mark_task_vanished(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<(), PersistenceError> {
    let task_id = task_id.to_owned();
    database
        .write("mark vanished automation task", move |transaction| {
            transaction.execute(
                "UPDATE automation_runs SET task_deleted = 1 WHERE task_id = ?1",
                [&task_id],
            )?;
            transaction.execute(
                "UPDATE automation_skips SET task_deleted = 1 WHERE task_id = ?1",
                [&task_id],
            )?;
            transaction.execute(
                "UPDATE automation_task_state SET checked_until = NULL WHERE task_id = ?1",
                [&task_id],
            )?;
            transaction.execute("DELETE FROM automation_planned WHERE task_id = ?1", [&task_id])?;
            Ok(())
        })
        .await
}

/// 标成已删除的任务又出现了（任务文件被放回来、恢复了备份）：记录去掉已删除标记。
pub async fn unmark_task_deleted(
    database: &SqliteDatabase,
    task_id: &str,
) -> Result<(), PersistenceError> {
    let task_id = task_id.to_owned();
    database
        .write("unmark automation task deleted", move |transaction| {
            transaction.execute(
                "UPDATE automation_runs SET task_deleted = 0 WHERE task_id = ?1 AND task_deleted = 1",
                [&task_id],
            )?;
            transaction.execute(
                "UPDATE automation_skips SET task_deleted = 0 WHERE task_id = ?1 AND task_deleted = 1",
                [&task_id],
            )?;
            Ok(())
        })
        .await
}

/// 任务改名后，这个任务（按任务 id）所有记录里的名字跟着改。
pub async fn rename_task(
    database: &SqliteDatabase,
    task_id: &str,
    name: &str,
) -> Result<(), PersistenceError> {
    let (task_id, name) = (task_id.to_owned(), name.to_owned());
    database
        .write("rename automation task records", move |transaction| {
            transaction.execute(
                "UPDATE automation_runs SET task_name = ?2 WHERE task_id = ?1",
                [&task_id, &name],
            )?;
            transaction.execute(
                "UPDATE automation_skips SET task_name = ?2 WHERE task_id = ?1",
                [&task_id, &name],
            )?;
            Ok(())
        })
        .await
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use sealantern_contract::automation::{
        AutomationAction, RunError, RunMessage, RunTrigger, RunTriggerKind,
    };

    use super::*;
    use crate::server::database::open_instance_database;

    fn run(id: &str, task: &str, started: i64, status: RunStatus) -> AutomationRun {
        AutomationRun {
            id: id.into(),
            task_id: task.into(),
            task_name: "任务".into(),
            task_deleted: false,
            trigger: RunTrigger {
                kind: RunTriggerKind::Manual,
                event: None,
                variables: BTreeMap::new(),
                scheduled_at: None,
                planned_at: None,
            },
            queued_at: None,
            started_at: from_millis(started),
            finished_at: None,
            status,
            error: None,
            steps: vec![],
            recordings: vec![],
            missed: vec![],
            missed_over: None,
        }
    }

    fn skip(id: &str, task: &str, at: i64) -> SkippedTrigger {
        SkippedTrigger {
            id: id.into(),
            task_id: task.into(),
            task_name: "任务".into(),
            task_deleted: false,
            at: from_millis(at),
            reason: SkipReason::RateLimit,
            limit: Some(10),
            trigger: RunTrigger {
                kind: RunTriggerKind::Event,
                event: None,
                variables: BTreeMap::new(),
                scheduled_at: None,
                planned_at: None,
            },
        }
    }

    #[tokio::test]
    async fn runs_round_trip_and_page_from_newest() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        for index in 0..5 {
            save_run(
                &database,
                &run(&format!("r{index}"), "t1", 1000 * index, RunStatus::Succeeded),
            )
            .await
            .unwrap();
        }
        let page = task_runs(&database, "t1", None, 2).await.unwrap();
        assert_eq!(page.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(), ["r4", "r3"]);
        let cursor = PageCursor {
            at: page[1].started_at,
            id: page[1].id.clone(),
        };
        let next = task_runs(&database, "t1", Some(&cursor), 2).await.unwrap();
        assert_eq!(next[0].id, "r2");

        let last = last_run(&database, "t1").await.unwrap().unwrap();
        assert_eq!(last.status, RunStatus::Succeeded);
        assert_eq!(get_run(&database, "r1").await.unwrap().unwrap().started_at, from_millis(1000));

        // 执行中改了任务名，之后再保存这次执行不把旧名字写回去
        rename_task(&database, "t1", "新名字").await.unwrap();
        save_run(&database, &run("r1", "t1", 1000, RunStatus::Succeeded))
            .await
            .unwrap();
        assert_eq!(get_run(&database, "r1").await.unwrap().unwrap().task_name, "新名字");

        trim_runs(&database, "t1", 2).await.unwrap();
        assert_eq!(
            runs_between(&database, from_millis(0), from_millis(10_000))
                .await
                .unwrap()
                .len(),
            2
        );
    }

    /// 同一毫秒有好几条、正好被分页切开：下一页从同一毫秒里没取过的接着取，不漏不重复。
    #[tokio::test]
    async fn pages_split_inside_the_same_millisecond_lose_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        for id in ["a", "b", "c", "d"] {
            save_run(&database, &run(id, "t1", 1000, RunStatus::Succeeded))
                .await
                .unwrap();
            record_skip(&database, &skip(id, "t1", 1000), 10)
                .await
                .unwrap();
        }
        save_run(&database, &run("old", "t1", 500, RunStatus::Succeeded))
            .await
            .unwrap();

        let mut seen = Vec::new();
        let mut cursor: Option<PageCursor> = None;
        loop {
            let page = task_runs(&database, "t1", cursor.as_ref(), 2)
                .await
                .unwrap();
            let Some(last) = page.last() else { break };
            cursor = Some(PageCursor { at: last.started_at, id: last.id.clone() });
            seen.extend(page.iter().map(|run| run.id.clone()));
        }
        assert_eq!(seen, ["d", "c", "b", "a", "old"]);

        let mut seen = Vec::new();
        let mut cursor: Option<PageCursor> = None;
        loop {
            let page = task_skips(&database, "t1", cursor.as_ref(), 3)
                .await
                .unwrap();
            let Some(last) = page.last() else { break };
            cursor = Some(PageCursor { at: last.at, id: last.id.clone() });
            seen.extend(page.iter().map(|skip| skip.id.clone()));
        }
        assert_eq!(seen, ["d", "c", "b", "a"]);
    }

    #[tokio::test]
    async fn unfinished_runs_are_interrupted_on_start() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        let mut unfinished = run("r1", "t1", 1000, RunStatus::Running);
        unfinished.steps = vec![RunStep {
            number: 1,
            rounds: vec![],
            action: AutomationAction::Wait { id: "w".into(), seconds: 60 },
            status: StepStatus::Running,
            at: from_millis(1500),
            message: None,
            checks: vec![],
        }];
        save_run(&database, &unfinished).await.unwrap();
        let error = RunError {
            step: None,
            message: RunMessage::new("interrupted"),
        };
        assert_eq!(
            interrupt_unfinished(&database, from_millis(2000), &error)
                .await
                .unwrap(),
            1
        );
        let stored = get_run(&database, "r1").await.unwrap().unwrap();
        assert_eq!(stored.status, RunStatus::Interrupted);
        assert_eq!(stored.error, Some(error));
        // 没跑完的那一步不再显示成执行中；结束时间是最后一步开始的时间，不是下次启动的时间
        assert_eq!(stored.steps[0].status, StepStatus::Skipped);
        assert_eq!(stored.steps[0].message.as_ref().unwrap().code, "interrupted");
        assert_eq!(stored.finished_at, Some(from_millis(1500)));
    }

    #[tokio::test]
    async fn skips_are_capped_per_task_and_counted_until_seen() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        for index in 0..5 {
            record_skip(&database, &skip(&format!("s{index}"), "t1", 1000 * index), 3)
                .await
                .unwrap();
        }
        record_skip(&database, &skip("other", "t2", 0), 3)
            .await
            .unwrap();

        let kept = task_skips(&database, "t1", None, 10).await.unwrap();
        assert_eq!(
            kept.iter().map(|skip| skip.id.as_str()).collect::<Vec<_>>(),
            ["s4", "s3", "s2"]
        );
        assert_eq!(kept[0].limit, Some(10));
        assert_eq!(counters(&database, "t1").await.unwrap().skipped_unseen, 5);

        clear_skipped_unseen(&database, "t1").await.unwrap();
        assert_eq!(counters(&database, "t1").await.unwrap().skipped_unseen, 0);
        assert_eq!(
            skips_between(&database, from_millis(0), from_millis(3000))
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn deleting_a_task_keeps_and_marks_its_records() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        save_run(&database, &run("r1", "t1", 1000, RunStatus::Failed))
            .await
            .unwrap();
        record_skip(&database, &skip("s1", "t1", 1000), 500)
            .await
            .unwrap();
        assert_eq!(increment_run_count(&database, "t1").await.unwrap(), 1);

        mark_task_deleted(&database, "t1").await.unwrap();
        assert!(
            get_run(&database, "r1")
                .await
                .unwrap()
                .unwrap()
                .task_deleted
        );
        assert!(task_skips(&database, "t1", None, 10).await.unwrap()[0].task_deleted);
        assert_eq!(counters(&database, "t1").await.unwrap(), TaskCounters::default());
    }
    #[tokio::test]
    async fn missed_runs_store_segments_and_overlap_ranges() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        let segments = vec![
            TimeSegment {
                start: from_millis(60_000),
                step_seconds: 60,
                count: 100,
            },
            TimeSegment {
                start: from_millis(10_000_000),
                step_seconds: 0,
                count: 1,
            },
        ];
        let mut missed = run("m1", "t1", 60_000, RunStatus::Missed);
        missed.finished_at = Some(from_millis(10_000_000));
        missed.missed = segments.clone();
        save_run(&database, &missed).await.unwrap();
        save_run(&database, &run("r1", "t1", 20_000_000, RunStatus::Succeeded))
            .await
            .unwrap();

        assert_eq!(get_run(&database, "m1").await.unwrap().unwrap().missed, segments);
        assert!(
            get_run(&database, "r1")
                .await
                .unwrap()
                .unwrap()
                .missed
                .is_empty()
        );

        // 范围落在这段错过的中间：开始时间不在范围里也要查到
        let middle = runs_between(&database, from_millis(3_000_000), from_millis(4_000_000))
            .await
            .unwrap();
        assert_eq!(middle.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(), ["m1"]);
        let after = runs_between(&database, from_millis(10_000_001), from_millis(30_000_000))
            .await
            .unwrap();
        assert_eq!(after.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(), ["r1"]);
    }

    #[tokio::test]
    async fn last_run_of_missed_is_its_last_time() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        let mut missed = run("m1", "t1", 1_000, RunStatus::Missed);
        missed.finished_at = Some(from_millis(5_000));
        save_run(&database, &missed).await.unwrap();
        let last = last_run(&database, "t1").await.unwrap().unwrap();
        assert_eq!(
            (last.id.as_str(), last.at, last.status),
            ("m1", from_millis(5_000), RunStatus::Missed)
        );
    }

    #[tokio::test]
    async fn seen_limits_are_kept_until_the_task_is_deleted() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        // 计数先建了这一行、还没记过启用状态的，不算记过
        increment_run_count(&database, "t1").await.unwrap();
        assert!(seen_limits(&database).await.unwrap().is_empty());

        let disabled = SeenLimits { enabled: false, max_runs: Some(3) };
        let enabled = SeenLimits { enabled: true, max_runs: Some(3) };
        record_seen(&database, "t1", disabled, false).await.unwrap();
        assert_eq!(seen_limits(&database).await.unwrap()["t1"], disabled);
        assert_eq!(counters(&database, "t1").await.unwrap().run_count, 1);

        // 停用改成启用、改了次数要重新计数；启用改成启用、改成停用不用
        assert!(disabled.recount_for(enabled));
        assert!(enabled.recount_for(SeenLimits { enabled: true, max_runs: None }));
        assert!(!enabled.recount_for(enabled));
        assert!(!enabled.recount_for(disabled));

        record_seen(&database, "t1", enabled, true).await.unwrap();
        assert_eq!(counters(&database, "t1").await.unwrap().run_count, 0);
        // 文件不见了（可能放回来）：留着；在软件里删除：清掉
        mark_task_vanished(&database, "t1").await.unwrap();
        assert_eq!(seen_limits(&database).await.unwrap()["t1"], enabled);
        mark_task_deleted(&database, "t1").await.unwrap();
        assert!(seen_limits(&database).await.unwrap().is_empty());
    }

    /// 处理进度：检查到的时间点、因次数用完停用、还在排队的计划时间。重设时只留还在队列里的。
    #[tokio::test]
    async fn saved_progress_reads_what_was_written() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        assert_eq!(saved_progress(&database, "t1").await.unwrap(), None);
        reset_progress(&database, "t1", Some(from_millis(10_000)), &[])
            .await
            .unwrap();
        mark_pending(&database, "t1", from_millis(5_000))
            .await
            .unwrap();
        mark_pending(&database, "t1", from_millis(6_000))
            .await
            .unwrap();
        mark_pending(&database, "t1", from_millis(20_000))
            .await
            .unwrap();
        let saved = saved_progress(&database, "t1").await.unwrap().unwrap();
        assert_eq!(saved.checked_until, from_millis(10_000));
        assert!(!saved.quota_stopped);
        // 排着的都在，包括晚于检查到的时间点的（排上之后、进度写下之前退出）
        assert_eq!(
            saved.pending,
            vec![from_millis(5_000), from_millis(6_000), from_millis(20_000)]
        );

        mark_quota_stop(&database, "t1").await.unwrap();
        assert!(
            saved_progress(&database, "t1")
                .await
                .unwrap()
                .unwrap()
                .quota_stopped
        );
        // 只改了别的（还是停用、次数没变）：照旧是因次数用完停用
        record_seen(&database, "t1", SeenLimits { enabled: false, max_runs: Some(1) }, false)
            .await
            .unwrap();
        let still = saved_progress(&database, "t1").await.unwrap().unwrap();
        assert!(still.quota_stopped);
        record_seen(&database, "t1", SeenLimits { enabled: true, max_runs: Some(1) }, true)
            .await
            .unwrap();
        assert!(
            !saved_progress(&database, "t1")
                .await
                .unwrap()
                .unwrap()
                .quota_stopped
        );

        // 重设：还在队列里的（6 秒）留着，别的清掉
        reset_progress(&database, "t1", Some(from_millis(30_000)), &[from_millis(6_000)])
            .await
            .unwrap();
        let saved = saved_progress(&database, "t1").await.unwrap().unwrap();
        assert_eq!(saved.pending, vec![from_millis(6_000)]);

        // 用户停用（不再接着算）：标记也去掉
        mark_quota_stop(&database, "t1").await.unwrap();
        reset_progress(&database, "t1", None, &[]).await.unwrap();
        assert_eq!(saved_progress(&database, "t1").await.unwrap(), None);
        reset_progress(&database, "t1", Some(from_millis(40_000)), &[])
            .await
            .unwrap();
        assert!(
            !saved_progress(&database, "t1")
                .await
                .unwrap()
                .unwrap()
                .quota_stopped
        );
    }

    #[tokio::test]
    async fn checked_until_is_kept_per_task() {
        let directory = tempfile::tempdir().unwrap();
        let database = open_instance_database(directory.path()).await.unwrap();
        assert_eq!(checked_until(&database, "t1").await.unwrap(), None);
        reset_progress(&database, "t1", Some(from_millis(1_000)), &[])
            .await
            .unwrap();
        increment_run_count(&database, "t1").await.unwrap();
        reset_progress(&database, "t1", Some(from_millis(2_000)), &[])
            .await
            .unwrap();
        assert_eq!(checked_until(&database, "t1").await.unwrap(), Some(from_millis(2_000)));
        assert_eq!(counters(&database, "t1").await.unwrap().run_count, 1);
    }
}
