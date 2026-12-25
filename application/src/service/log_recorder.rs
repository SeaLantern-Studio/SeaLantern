//! 服务器日志记录管线编排。
//!
//! 组合 `core` 的输出读取原语（[`read_output_lines`]）与 `feature` 的日志
//! 写入能力（[`LogWriter`]），把进程 stdout / stderr 的读取、解码、批量
//! 落库与实时事件推送串成一条管线。生命周期（启动 / 收敛）由
//! [`CoreServerService`](crate::service::CoreServerService) 驱动。
//!
//! 事件采用异步广播：日志行落库后（携带行号游标）通过
//! [`subscribe_log_events`] 广播，tauri 与 axum 等宿主各自订阅并转成
//! 自己的传输（前端事件 / SSE）。订阅方消费慢导致的事件丢失可由
//! `ConsoleService::logs(since)` 拉取补漏。

use sealantern_contract::console::ConsoleLogLine;
use sealantern_core::process::TerminalOutput;
use sealantern_core::process::read_output_lines;
use sealantern_feature::server::log::{LogSource, LogWriter, console_line};
use sealantern_feature::server::open_instance_database;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

/// 广播通道容量；消费慢时丢弃旧事件，调用方可拉取补漏。
const LOG_EVENT_CHANNEL_CAPACITY: usize = 1024;

/// 实时日志事件（落库后产生，携带行号游标）。
#[derive(Debug, Clone, Serialize)]
pub struct LogEvent {
    /// 所属实例 ID。
    pub instance_id: String,
    /// 日志行（含行号游标）。
    pub line: ConsoleLogLine,
    /// 是哪一次启动的进程输出的（见 [`crate::service::ServerLifecycleEvent::run`]）；
    /// 服务器没在运行时写的说明行为 0。
    #[serde(skip)]
    pub run: u64,
}

static LOG_EVENT_BROADCAST: OnceLock<tokio::sync::broadcast::Sender<LogEvent>> = OnceLock::new();

/// 订阅全局服务器日志事件流。
///
/// 每次调用返回一个独立的接收端；多个宿主（tauri / axum）可各自订阅。
pub fn subscribe_log_events() -> tokio::sync::broadcast::Receiver<LogEvent> {
    LOG_EVENT_BROADCAST
        .get_or_init(|| {
            let (sender, _receiver) = tokio::sync::broadcast::channel(LOG_EVENT_CHANNEL_CAPACITY);
            sender
        })
        .subscribe()
}

fn publish_log_event(event: LogEvent) {
    if let Some(sender) = LOG_EVENT_BROADCAST.get() {
        let _ = sender.send(event);
    }
}

/// 命令响应捕获的专用通道注册表（按实例 ID 分组）。
///
/// `command_capture` 在发命令前注册一条 `mpsc` 发送端，reader 把该实例的
/// `server` 源日志行转发给所有已注册发送端；捕获侧各自 drain 自己的接收端，
/// 从而取代“全局 broadcast + 每实例锁”的实现（见 code review：A-专用响应通道）。
/// 通道容量由调用方决定，转发用 `try_send`，满或已注销时丢弃该行（捕获侧有
/// timeout 兜底，不会死等）。
static CAPTURE_SENDERS: OnceLock<StdMutex<HashMap<String, Vec<mpsc::Sender<ConsoleLogLine>>>>> =
    OnceLock::new();

/// 注册一条命令捕获通道，返回 slot 索引供后续注销。
///
/// 必须在 `send_command` **之前**调用，确保不漏掉响应首行。
pub fn register_capture_sender(server_id: &str, tx: mpsc::Sender<ConsoleLogLine>) -> usize {
    let registry = CAPTURE_SENDERS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = registry.lock().expect("capture sender registry poisoned");
    let slots = guard.entry(server_id.to_string()).or_default();
    slots.push(tx);
    slots.len() - 1
}

/// 按 slot 注销并 drop 对应发送端。
pub fn deregister_capture_sender(server_id: &str, slot: usize) {
    let Some(registry) = CAPTURE_SENDERS.get() else {
        return;
    };
    let mut guard = registry.lock().expect("capture sender registry poisoned");
    if let Some(slots) = guard.get_mut(server_id) {
        if slot < slots.len() {
            slots.remove(slot);
        }
        if slots.is_empty() {
            guard.remove(server_id);
        }
    }
}

/// 把该实例的 `server` 源日志行转发给所有已注册捕获通道。
///
/// 在阻塞 reader 线程调用，故用 `try_send`（不跨 `await`）；通道满或发送端已
/// drop 时忽略该行。
pub fn forward_to_capture_senders(server_id: &str, line: ConsoleLogLine) {
    let Some(registry) = CAPTURE_SENDERS.get() else {
        return;
    };
    let senders = {
        let guard = registry.lock().expect("capture sender registry poisoned");
        match guard.get(server_id) {
            Some(slots) => slots.clone(),
            None => return,
        }
    };
    for tx in senders {
        let _ = tx.try_send(line.clone());
    }
}

/// 服务器日志记录管线句柄。
///
/// 持有写入器与读取任务；`shutdown` 收敛写入器（flush 剩余批次），
/// 读取任务在进程退出（EOF）后自行结束。
pub struct LogRecorder {
    instance_id: String,
    /// 这次启动的编号，这个管线发出的每一行都带上（[`LogEvent::run`]）。
    run: u64,
    writer: Option<LogWriter>,
    readers: Vec<tokio::task::JoinHandle<()>>,
}

impl LogRecorder {
    /// 启动管线：打开日志库、spawn 读取任务与写入器。
    ///
    /// 日志库打开失败时降级：读取任务仍会消费输出（防止管道阻塞进程），
    /// 但不落库不推送事件，并记录错误日志。
    ///
    /// `drop_empty_line` 为 `true` 时丢弃空白行（进程输出的空行通常无信息量）；
    /// 为 `false` 时原样保留（部分服务器可能输出有意义的空行）。
    /// `starting_note` 是开头写的一行说明（「服务器启动中...」，按软件语言）。
    pub async fn start(
        instance_id: impl Into<String>,
        run: u64,
        directory: &Path,
        stdout: Option<TerminalOutput>,
        stderr: Option<TerminalOutput>,
        drop_empty_line: bool,
        starting_note: String,
    ) -> Self {
        let instance_id = instance_id.into();
        let database = match open_instance_database(directory).await {
            Ok(database) => Some(database),
            Err(error) => {
                tracing::error!(
                    target: "sealantern.application.log_recorder",
                    instance_id,
                    directory = %directory.display(),
                    error = %error,
                    "failed to open server log database; recorder runs in discard mode"
                );
                None
            }
        };
        let writer = database.map(LogWriter::start);

        let mut readers = Vec::new();
        for output in [stdout, stderr].into_iter().flatten() {
            let instance_id = instance_id.clone();
            let writer = writer.clone();
            readers.push(tokio::task::spawn_blocking(move || {
                let _ = read_output_lines(output, |line| {
                    let line = line.to_string();
                    if drop_empty_line && line.trim().is_empty() {
                        return;
                    }
                    let Some(writer) = &writer else {
                        return;
                    };
                    let instance_id = instance_id.clone();
                    let timestamp = current_timestamp_secs();
                    writer.submit(
                        LogSource::Server,
                        line.clone(),
                        Some(Box::new(move |sequence| {
                            let console_line = console_line(
                                sequence,
                                timestamp,
                                LogSource::Server.as_str().to_owned(),
                                line,
                            );
                            publish_log_event(LogEvent {
                                instance_id: instance_id.clone(),
                                line: console_line.clone(),
                                run,
                            });
                            // 同一条 server 源行额外转发给命令捕获通道（见专用响应通道方案）。
                            forward_to_capture_senders(&instance_id, console_line);
                        })),
                    );
                });
            }));
        }

        // 启动说明日志（Sea Lantern 来源）：落库后同样广播实时事件，
        // 与进程输出行的"持久化 + 推送"行为保持一致。
        if let Some(writer) = &writer {
            submit_app_line(writer, instance_id.clone(), run, LogSource::SeaLantern, starting_note);
        }

        Self { instance_id, run, writer, readers }
    }

    /// 追加一条软件写的日志（提示、用户命令、自动任务说明），落库后同步广播实时事件。
    pub fn append_app_log(&self, source: LogSource, line: impl Into<String>) {
        if let Some(writer) = &self.writer {
            submit_app_line(writer, self.instance_id.clone(), self.run, source, line.into());
        }
    }

    /// 收敛管线：flush 剩余日志批次并结束写入任务。
    ///
    /// 读取任务依赖进程退出后的 EOF 自行结束，无需在此等待。
    pub async fn shutdown(mut self) {
        if let Some(writer) = self.writer.take() {
            writer.shutdown().await;
        }
        self.readers.clear();
    }
}

/// 服务器没在运行（没有日志管线）时写一条软件的日志：直接写进实例日志库，
/// 同样广播实时事件，控制台里照样能看到。
pub async fn append_detached_app_log(
    instance_id: &str,
    directory: &Path,
    source: LogSource,
    line: String,
) {
    let database = match open_instance_database(directory).await {
        Ok(database) => database,
        Err(error) => {
            tracing::warn!(
                target: "sealantern.application.log_recorder",
                instance_id,
                error = %error,
                "failed to open server log database for a system line"
            );
            return;
        }
    };
    let writer = LogWriter::start(database);
    submit_app_line(&writer, instance_id.to_owned(), 0, source, line);
    writer.shutdown().await;
}

/// 软件自己写的行统一加上时间和 `[Sea Lantern]`，和服务器的输出区分开；时间用本机时区，
/// 和服务器打印的一致。用户命令只存命令本身。
fn app_line_text(source: LogSource, timestamp: i64, line: String) -> String {
    match source {
        LogSource::SeaLantern | LogSource::Automation => {
            let time = chrono::DateTime::from_timestamp(timestamp, 0)
                .unwrap_or_default()
                .with_timezone(&chrono::Local)
                .format("%H:%M:%S");
            format!("[{time}] [Sea Lantern] {line}")
        }
        LogSource::User | LogSource::Server => line,
    }
}

/// 写一条软件的日志，落库后广播实时事件。
fn submit_app_line(
    writer: &LogWriter,
    instance_id: String,
    run: u64,
    source: LogSource,
    line: String,
) {
    let timestamp = current_timestamp_secs();
    let line = app_line_text(source, timestamp, line);
    writer.submit(
        source,
        line.clone(),
        Some(Box::new(move |sequence| {
            publish_log_event(LogEvent {
                instance_id,
                run,
                line: console_line(sequence, timestamp, source.as_str().to_owned(), line),
            });
        })),
    );
}

/// 当前 Unix 时间戳（秒）。
fn current_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use sealantern_core::process::{Daemon, Terminal, TerminalStream};
    use sealantern_feature::server::log::read_logs;
    use sealantern_feature::server::open_instance_database;

    use super::*;

    /// 用真实子进程构造日志管线（输出几行后退出）。
    #[cfg(windows)]
    fn output_command() -> Command {
        let mut command = Command::new("cmd");
        command.args(["/C", "echo line one & echo line two & echo line three"]);
        command
    }

    #[cfg(unix)]
    fn output_command() -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", "echo line one; echo line two; echo line three"]);
        command
    }

    #[tokio::test]
    async fn recorder_persists_process_output_and_publishes_events() {
        let directory = tempfile::tempdir().expect("临时目录应创建成功");
        let mut command = output_command();
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut daemon = Daemon::spawn(&mut command).expect("子进程应启动成功");
        let mut terminal = Terminal::from_daemon_with_input(&mut daemon, false);
        let stdout = terminal.take_output(TerminalStream::Stdout);

        let mut receiver = subscribe_log_events();
        let recorder = LogRecorder::start(
            "server-a",
            1,
            directory.path(),
            stdout,
            None,
            true,
            "服务器启动中...".to_owned(),
        )
        .await;
        // 给读取任务调度窗口，确保进程输出被读取后再收敛。
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let _ = daemon.wait().expect("子进程应正常退出");
        recorder.shutdown().await;

        // 日志库应持久化进程输出（含启动说明日志）。
        let database = open_instance_database(directory.path())
            .await
            .expect("日志库应存在");
        let lines = read_logs(&database, 0, None).await.expect("读取应成功");
        let texts: Vec<&str> = lines.iter().map(|line| line.line.as_str()).collect();
        assert!(texts.iter().any(|text| text.contains("服务器启动中")), "db: {texts:?}");
        assert!(texts.iter().any(|text| text.contains("line one")), "db: {texts:?}");

        // 事件流应包含启动说明日志与三行进程输出（阻塞等待，容忍写入窗口）。
        let mut event_texts = Vec::new();
        let mut saw_startup = false;
        for _ in 0..6 {
            match tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv()).await {
                Ok(Ok(event)) if event.instance_id == "server-a" => {
                    if event.line.source == "server" {
                        event_texts.push(event.line.line.clone());
                    } else if event.line.source == "sealantern" {
                        saw_startup = true;
                    }
                }
                Ok(Ok(_)) => continue,
                Ok(Err(_)) | Err(_) => break,
            }
        }
        assert!(saw_startup, "启动说明日志应广播为实时事件");
        assert!(
            event_texts.iter().any(|text| text.contains("line one")),
            "events: {event_texts:?}"
        );
        assert!(
            event_texts.iter().any(|text| text.contains("line two")),
            "events: {event_texts:?}"
        );
        assert!(
            event_texts.iter().any(|text| text.contains("line three")),
            "events: {event_texts:?}"
        );
    }

    #[test]
    fn app_lines_carry_time_and_name() {
        let noon = chrono::NaiveDate::from_ymd_opt(2026, 12, 24)
            .and_then(|day| day.and_hms_opt(12, 3, 4))
            .and_then(|time| time.and_local_timezone(chrono::Local).earliest())
            .expect("有效时间")
            .timestamp();
        let text = |source| app_line_text(source, noon, "[ERROR] x".to_owned());
        assert_eq!(text(LogSource::SeaLantern), "[12:03:04] [Sea Lantern] [ERROR] x");
        assert_eq!(text(LogSource::Automation), "[12:03:04] [Sea Lantern] [ERROR] x");
        assert_eq!(text(LogSource::User), "[ERROR] x");
    }

    #[test]
    fn broadcast_sender_is_available_without_recorder() {
        // 未启动任何 recorder 时订阅也不应 panic。
        let mut receiver = subscribe_log_events();
        let _ = receiver.try_recv();
    }
}
