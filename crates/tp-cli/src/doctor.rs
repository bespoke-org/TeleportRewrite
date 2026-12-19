use std::time::Duration;

use serde::Serialize;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{DaemonDiagnostics, RunMode, Stage};

use crate::{
    ipc::{status, unexpected, Handshake},
    output, print_json, Options,
};

#[derive(Serialize)]
struct Report<'a> {
    ok: bool,
    daemon_version: &'a str,
    protocol_version: u32,
    #[serde(flatten)]
    diagnostics: &'a DaemonDiagnostics,
    stage: Stage,
    mode: Option<RunMode>,
}

impl Report<'_> {
    fn print(&self) {
        let ok = output::success_dot(output::color_enabled());
        println!("{ok} Daemon {} running", output::clean(self.daemon_version));
        println!(
            "{ok} CLI and daemon compatible · IPC {}",
            self.protocol_version
        );
        if self.diagnostics.xray_available {
            println!("{ok} Xray executable found");
        } else {
            println!("✗ Xray executable missing or not executable. Check the daemon's Xray path.");
        }
        match self.diagnostics.helper_available {
            Some(true) => println!("{ok} Network helper responded"),
            Some(false) => println!(
                "✗ Network helper unavailable or incompatible. Check the helper in Teleport."
            ),
            None => println!("○ Network helper skipped for standalone daemon"),
        }
        match self.diagnostics.portal_count {
            0 => println!("○ No portals configured. Run `tp portal add --help` to get started."),
            1 => println!("{ok} 1 portal configured"),
            n => println!("{ok} {n} portals configured"),
        }
        let marker = if self.stage == Stage::Connected {
            ok
        } else {
            "○"
        };
        let kind = match self.mode {
            Some(RunMode::Tun) => "VPN",
            Some(RunMode::Proxy) => "Local proxy",
            None => "Session",
        };
        println!("{marker} {kind} {}", self.stage.as_str().replace('_', " "));
    }
}

pub(super) async fn run(opts: &Options) -> Result<i32, ErrorBody> {
    let check = async {
        let client = Handshake::Diagnostics
            .connect(opts.socket.as_deref())
            .await?;
        let hello = client.hello();
        let diagnostics = hello
            .diagnostics
            .as_ref()
            .ok_or_else(|| unexpected("doctor"))?;
        let view = status(&client).await?;
        let report = Report {
            ok: diagnostics.xray_available && diagnostics.helper_available != Some(false),
            daemon_version: &hello.daemon_version,
            protocol_version: hello.protocol_version,
            diagnostics,
            stage: view.stage,
            mode: view.mode,
        };
        if opts.json {
            print_json(&report)?;
        } else {
            report.print();
        }
        let code = i32::from(!report.ok);
        client.close().await;
        Ok(code)
    };
    tokio::time::timeout(Duration::from_millis(opts.timeout_ms), check)
        .await
        .map_err(|_| ErrorBody::new(ErrorCode::Io, "Timed out checking the local daemon"))?
}
