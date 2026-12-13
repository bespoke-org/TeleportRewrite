//! All teardown paths stop Xray before restoring system networking.

use std::time::Duration;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, NoticeSeverity, Stage};
use tp_state::Signal;

use super::{Progress, Session};

pub(super) fn interrupted(code: Option<i32>) -> ErrorBody {
    let code_text = code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "unknown".into());
    ErrorBody::new(
        ErrorCode::CoreExitedEarly,
        format!("Datapath process exited unexpectedly (exit code {code_text})"),
    )
    .with_detail(serde_json::json!({ "exit_code": code, "reason": "connection_interrupted" }))
}

impl Session {
    pub(super) async fn stop_core(&mut self) -> Result<(), ErrorBody> {
        *self.shared.probe_interface.lock().await = None;
        let Some(core) = self.core.take() else {
            return Ok(());
        };
        let result = core.process.stop().await;
        core.logs.abort();
        let _ = core.logs.await;
        if let Err(error) = &result {
            tracing::error!(%error, "Could not confirm Xray stopped");
        }
        result
    }

    /// Stop the core and retry route cleanup before allowing a replacement.
    /// On shutdown the session owner makes the final rollback attempt.
    pub(super) async fn disconnect(
        &mut self,
        cause: Option<ErrorBody>,
        progress: Progress,
    ) -> Result<(), ErrorBody> {
        let stage = self.state.stage();
        if matches!(stage, Stage::Connected | Stage::Connecting) {
            self.advance(Signal::Disconnected, progress)?;
            self.shared
                .log_daemon(LogLevel::Info, "Disconnecting")
                .await;
        }
        // An unconfirmed exit is fatal. Let run() attempt rollback without publishing
        // Disconnected or starting another core.
        self.stop_core().await?;
        let mut delay = Duration::from_secs(1);
        while let Err(error) = self.tun.release().await {
            self.shared
                .log_daemon(LogLevel::Warn, format!("TUN cleanup pending: {error}"))
                .await;
            if tokio::time::timeout(delay, self.stopping.wait_for(|stop| *stop))
                .await
                .is_ok()
            {
                // The owner makes one final attempt at shutdown. Leave the record intact.
                return Ok(());
            }
            delay = (delay * 2).min(Duration::from_secs(30));
        }
        if let Some(error) = cause {
            self.advance(
                Signal::CoreExited {
                    error: error.clone(),
                },
                progress,
            )?;
            self.shared
                .emit_notice(NoticeSeverity::Error, error.code, error.message)
                .await;
        } else if stage == Stage::Disconnected {
            self.publish(); // Preserve the previous failure.
        } else {
            self.advance(Signal::Disconnected, progress)?;
            self.shared.log_daemon(LogLevel::Info, "Disconnected").await;
        }
        Ok(())
    }
}
