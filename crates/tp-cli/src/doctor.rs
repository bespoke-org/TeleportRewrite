use std::time::Duration;

use serde::Serialize;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{DaemonHello, Stage};
use tp_ipc::Client;

use crate::{ipc::status, output, portals, print_json, Options, CLIENT_VERSION};

#[derive(Serialize)]
struct Report<'a> {
    ok: bool,
    daemon_version: &'a str,
    protocol_version: u32,
    xray_available: Option<bool>,
    helper_available: Option<bool>,
    portal_count: usize,
    stage: Stage,
}

impl<'a> Report<'a> {
    fn new(hello: &'a DaemonHello, portal_count: usize, stage: Stage) -> Self {
        let xray_available = hello.diagnostics.as_ref().map(|d| d.xray_available);
        let helper_available = hello.diagnostics.as_ref().and_then(|d| d.helper_available);
        Self {
            ok: xray_available != Some(false) && helper_available != Some(false),
            daemon_version: &hello.daemon_version,
            protocol_version: hello.protocol_version,
            xray_available,
            helper_available,
            portal_count,
            stage,
        }
    }

    fn print(&self) {
        let ok = output::success_dot(output::color_enabled());
        println!("{ok} Daemon {} running", output::clean(self.daemon_version));
        println!(
            "{ok} CLI and daemon compatible · IPC {}",
            self.protocol_version
        );
        match self.xray_available {
            Some(true) => println!("{ok} Xray executable found"),
            Some(false) => println!(
                "✗ Xray executable missing or not executable. Check the daemon's Xray path."
            ),
            None => println!("○ Xray not checked. Update the daemon for component checks."),
        }
        match self.helper_available {
            Some(true) => println!("{ok} Network helper responded"),
            Some(false) => println!(
                "✗ Network helper unavailable or incompatible. Check the helper in Teleport."
            ),
            None if self.xray_available.is_none() => println!("○ Network helper not checked"),
            None => println!("○ Network helper skipped for standalone daemon"),
        }
        match self.portal_count {
            0 => println!("○ No portals configured. Run `tp portal add --help` to get started."),
            1 => println!("{ok} 1 portal configured"),
            n => println!("{ok} {n} portals configured"),
        }
        let marker = if self.stage == Stage::Connected {
            ok
        } else {
            "○"
        };
        println!("{marker} VPN {}", self.stage.as_str().replace('_', " "));
    }
}

pub(super) async fn run(opts: &Options) -> Result<i32, ErrorBody> {
    let path = match &opts.socket {
        Some(path) => path.clone(),
        #[cfg(target_os = "macos")]
        None => {
            tp_ipc::service_socket().map_err(|e| ErrorBody::new(ErrorCode::Io, e.to_string()))?
        }
        #[cfg(not(target_os = "macos"))]
        None => {
            return Err(tp_contract::error::bad_request(
                "--socket <path> is required",
            ))
        }
    };
    let check = async {
        let client = Client::connect_for_diagnostics(&path, CLIENT_VERSION)
            .await
            .map_err(|mut error| {
                if opts.socket.is_none() && error.code == ErrorCode::Io {
                    error
                        .message
                        .push_str(". Open Teleport to start the daemon.");
                }
                error
            })?;
        let stage = status(&client).await?.stage;
        let count = match &client.hello().diagnostics {
            Some(info) => info.portal_count,
            None => portals::list(&client).await?.len(),
        };
        let report = Report::new(client.hello(), count, stage);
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
