//! 每个服务器实例自己的 Sea Lantern 数据库。
//!
//! 软件为某个服务器记下的运行数据（控制台日志、自动任务的执行记录等）都放在
//! 这一个 SQLite 文件里，各模块各管自己的表。文件在实例根目录，名字
//! [`INSTANCE_DATABASE_FILE`] 沿用最早只存日志时的叫法；改名或移进实例内的
//! 二级目录需要给已发布版本的文件做迁移，留给专门的改动。
//!
//! 打开、建表和连接复用都在这里统一处理，模块不自己 `open`：
//!
//! - 表结构按 [`MIGRATIONS`] 依次建立，每次新开连接时检查（文件可能被用户删掉重建）。
//! - 同一实例同时只有一个连接，用到它的地方共享同一个 [`InstanceDatabase`]。
//! - 这里只记弱引用：最后一个使用者放下句柄后连接就关闭，不会一直占着文件，
//!   用户在软件运行时仍然可以移动或删除没在运行的服务器目录。

use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

use sealantern_infra::persistence::{
    Migration, PersistenceError, SqliteDatabase, SqliteOptions, SqliteSynchronousMode,
};
use tokio::sync::Mutex;

use super::{automation, log};

/// 实例数据库文件名（存放在实例根目录下）。
pub(crate) const INSTANCE_DATABASE_FILE: &str = "sea_lantern_logs.sqlite";

/// 实例数据库的表结构，按版本号依次执行。
///
/// 已发布的条目不能再改（文件里记了校验和），表结构变化只能追加新版本。例外是自动任务那条
/// （[`automation::store::MIGRATION`]）：还没随任何版本发布，合入之前直接改它；合入之后同样
/// 只能追加。
const MIGRATIONS: &[Migration] =
    &[log::MIGRATION, automation::store::MIGRATION, log::SOURCE_MIGRATION];

/// 共享的实例数据库句柄，克隆开销很小。
#[derive(Clone)]
pub struct InstanceDatabase(Arc<SqliteDatabase>);

impl Deref for InstanceDatabase {
    type Target = SqliteDatabase;

    fn deref(&self) -> &SqliteDatabase {
        &self.0
    }
}

/// 连接参数：在默认值基础上把同步模式降为 NORMAL。
///
/// 日志刷屏时每秒可能提交十批，FULL 每次提交都要等硬盘写完（fsync），实测一批 128 行
/// 约 3.8 ms，NORMAL 约 0.24 ms。WAL 模式下 NORMAL 不会损坏数据库，软件崩溃也不丢数据，
/// 只有整机断电或系统崩溃时可能丢最后不到一秒的提交，对日志和执行记录可以接受。
fn options() -> SqliteOptions {
    SqliteOptions {
        synchronous: SqliteSynchronousMode::Normal,
        ..SqliteOptions::default()
    }
}

type Registry = HashMap<PathBuf, Weak<SqliteDatabase>>;

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

/// `instance_dir` 里已经有实例数据库文件（只想读、不想为此创建文件时先查这个）。
pub fn instance_database_exists(instance_dir: &Path) -> bool {
    instance_dir.join(INSTANCE_DATABASE_FILE).exists()
}

/// 取 `instance_dir` 的实例数据库：已经打开就共享同一个连接，否则打开并确保表结构是最新的。
///
/// 实例目录不存在时直接失败，不替它建目录：服务器目录被移走、改了位置后，
/// 还在跑的定时任务不能在原位置重新建出一个只有数据库的目录。
pub async fn open_instance_database(
    instance_dir: &Path,
) -> Result<InstanceDatabase, PersistenceError> {
    if !instance_dir.is_dir() {
        return Err(PersistenceError::InvalidInput {
            reason: format!("instance directory {} does not exist", instance_dir.display()),
        });
    }
    let path = instance_dir.join(INSTANCE_DATABASE_FILE);
    // 整个打开过程持锁，避免并发打开同一个文件时各开一个连接。
    let mut registry = registry().lock().await;
    registry.retain(|_, database| database.strong_count() > 0);
    if let Some(database) = registry.get(&path).and_then(Weak::upgrade) {
        return Ok(InstanceDatabase(database));
    }

    let database = SqliteDatabase::open_with_options(&path, options()).await?;
    database.migrate(MIGRATIONS.to_vec()).await?;
    let database = Arc::new(database);
    registry.insert(path, Arc::downgrade(&database));
    Ok(InstanceDatabase(database))
}

#[cfg(test)]
mod tests {
    use sealantern_infra::persistence::SqlValue;

    use super::*;

    #[tokio::test]
    async fn handles_share_one_connection_until_all_are_dropped() {
        let directory = tempfile::tempdir().expect("temp dir");
        let first = open_instance_database(directory.path())
            .await
            .expect("open");
        let second = open_instance_database(directory.path())
            .await
            .expect("open again");
        assert!(Arc::ptr_eq(&first.0, &second.0));

        let weak = Arc::downgrade(&first.0);
        drop(first);
        drop(second);
        assert!(weak.upgrade().is_none(), "连接应在最后一个句柄放下后关闭");

        let reopened = open_instance_database(directory.path())
            .await
            .expect("reopen");
        assert!(reopened.table_exists("log_lines").await.expect("query"));
    }

    #[tokio::test]
    async fn adopts_a_log_database_written_before_migrations_existed() {
        let directory = tempfile::tempdir().expect("temp dir");
        // 早期版本只用 `CREATE TABLE IF NOT EXISTS` 建了日志表，没有迁移记录。
        let legacy = SqliteDatabase::open(directory.path().join(INSTANCE_DATABASE_FILE))
            .await
            .expect("open legacy");
        legacy
            .execute_batch(log::MIGRATION.sql)
            .await
            .expect("legacy schema");
        legacy
            .execute(
                "INSERT INTO log_lines (timestamp, source, line) VALUES (1, 'server', 'kept')",
                [],
            )
            .await
            .expect("legacy row");
        drop(legacy);

        let database = open_instance_database(directory.path())
            .await
            .expect("open");
        let lines = log::read_logs(&database, 0, None).await.expect("read");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].line, "kept");
    }

    #[tokio::test]
    async fn opening_the_source_column_keeps_rows_and_numbering() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join(INSTANCE_DATABASE_FILE);
        let insert = "INSERT INTO log_lines (id, timestamp, source, line) VALUES (?1, 1, ?2, 'x')";
        let row = |id: i64, source: &str| [SqlValue::Integer(id), SqlValue::Text(source.into())];

        let old = SqliteDatabase::open(&path).await.expect("open old");
        let old_migrations = vec![log::MIGRATION, automation::store::MIGRATION];
        old.migrate(old_migrations.clone()).await.expect("old");
        old.execute(insert, row(5, "server")).await.expect("row");
        old.execute(insert, row(7, "sealantern"))
            .await
            .expect("row");
        assert!(
            old.execute(insert, row(8, "sealantern::user"))
                .await
                .is_err()
        );
        drop(old);

        let database = open_instance_database(directory.path())
            .await
            .expect("open");
        let next = database
            .insert(
                "INSERT INTO log_lines (timestamp, source, line) VALUES (1, 'sealantern::user', 'x')",
                [],
            )
            .await
            .expect("new source");
        assert_eq!(next, 8, "编号接着旧日志往后排");
        let lines = log::read_logs(&database, 0, None).await.expect("read");
        let rows: Vec<_> = lines
            .iter()
            .map(|line| (line.id, line.source.as_str()))
            .collect();
        assert_eq!(rows, [(5, "server"), (7, "sealantern"), (8, "sealantern::user")]);
        drop(database);

        // 旧版软件只认识前两条迁移，照样能打开和写入
        let old = SqliteDatabase::open(&path).await.expect("open again");
        old.migrate(old_migrations).await.expect("old app");
        old.execute(insert, row(9, "server"))
            .await
            .expect("old app writes");
    }
}
