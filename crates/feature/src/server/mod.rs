//! 服务器扩展功能。

pub mod automation;
pub mod database;
pub mod log;

pub use database::{InstanceDatabase, instance_database_exists, open_instance_database};
pub use log::{LogLine, LogSource, LogWriter};
