//! Recent log history, core output and user notices.
use crate::{now_ms, Shared};
use std::sync::Arc;
use tp_contract::error::ErrorCode;
use tp_contract::model::{LogLevel, LogLine, Notice, NoticeSeverity};
use tp_contract::protocol::Event;

/// Capacity of the recent log ring returned by TailLogs. Empty history returns no lines.
const LOG_RING_CAPACITY: usize = 500;

fn notice_level(severity: NoticeSeverity) -> LogLevel {
    match severity {
        NoticeSeverity::Info => LogLevel::Info,
        NoticeSeverity::Warning => LogLevel::Warn,
        NoticeSeverity::Error => LogLevel::Error,
    }
}

impl Shared {
    pub(crate) async fn push_log(&self, line: LogLine) {
        {
            let mut logs = self.logs.lock().await;
            if logs.len() == LOG_RING_CAPACITY {
                logs.pop_front();
            }
            logs.push_back(line.clone());
        }
        self.bus.publish(Event::Log { line });
    }

    pub(crate) async fn log_daemon(&self, level: LogLevel, message: impl Into<String>) {
        self.push_log(LogLine {
            ts_ms: now_ms(),
            level,
            target: "tp-daemon".to_string(),
            message: message.into(),
        })
        .await;
    }

    pub(crate) async fn emit_notice(
        &self,
        severity: NoticeSeverity,
        code: ErrorCode,
        message: impl Into<String>,
    ) {
        let message = message.into();
        let at_ms = now_ms();
        // Publish user notices to the log as well so TailLogs can explain what happened.
        self.push_log(LogLine {
            ts_ms: at_ms,
            level: notice_level(severity),
            target: "tp-daemon".to_string(),
            message: message.clone(),
        })
        .await;
        self.bus.publish(Event::Notice {
            notice: Notice {
                severity,
                code,
                message,
                at_ms,
            },
        });
    }

    pub(super) async fn tail_logs(&self, lines: u32) -> Vec<LogLine> {
        let logs = self.logs.lock().await;
        let want = (lines as usize).min(logs.len());
        logs.iter().skip(logs.len() - want).cloned().collect()
    }
}

/// Forward core stdout and stderr to the ring buffer and event bus.
pub(super) async fn pump_logs(
    shared: Arc<Shared>,
    mut rx: tokio::sync::broadcast::Receiver<LogLine>,
) {
    loop {
        match rx.recv().await {
            Ok(line) => shared.push_log(line).await,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                // The subscriber lagged behind the core. Record the number of missed lines.
                tracing::warn!(
                    skipped,
                    "Core log subscriber lagged behind. Some lines were omitted from the buffer."
                );
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}
