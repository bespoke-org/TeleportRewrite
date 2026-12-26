//! tp-cli: headless client for the daemon's UI protocol and end-to-end tests.
//!
//! The CLI uses [`tp_ipc::Client`] to speak the same protocol as the Swift app (docs/ipc.md).
//!
//! Connection changes and probes wait for replies on the original request ID.
//! A timeout leaves the outcome unknown. Never replay the command automatically.

use std::time::Duration;

use tp_contract::error::{internal, unsupported, ErrorBody, ErrorCode};
use tp_contract::model::{Capability, Topic};
use tp_contract::protocol::Response;
use tp_ipc::Client;

mod args;
mod completion;
mod connection;
mod daemon;
mod doctor;
mod ipc;
mod output;
mod portals;
mod routing;
mod settings;
mod subscriptions;

#[cfg(test)]
mod tests;

pub use args::{
    Cli, CliCommand, DaemonCommand, LocalRuleArgs, Options, PortalCommand, PortalFilters,
    PortalTarget, RoutingCommand, RoutingTarget, SettingsCommand, SubscriptionCommand,
    SubscriptionTarget,
};

/// Version sent to the daemon, taken from the Cargo package.
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

// Optional labels must not hold up an otherwise complete result.
const LABEL_TIMEOUT: Duration = Duration::from_secs(1);

impl Options {
    async fn open(
        &self,
        required: Option<Capability>,
        topics: &[Topic],
    ) -> Result<Client, ErrorBody> {
        let client = ipc::Handshake::Standard(topics)
            .connect(self.socket.as_deref())
            .await?;
        if let Some(capability) = required.filter(|&cap| !client.supports(cap)) {
            if capability == Capability::TunMode && client.supports(Capability::ProxyMode) {
                return Err(unsupported(
                    "VPN mode is unavailable. Use --proxy for a local SOCKS5 and HTTP proxy.",
                ));
            }
            return Err(unsupported(format!(
                "The daemon does not support {}",
                ipc::capability_str(capability)
            )));
        }
        Ok(client)
    }

    fn confirm(&self, message: impl std::fmt::Display) -> Result<(), ErrorBody> {
        if self.json {
            print_json(&Response::Ok { warning: None })
        } else {
            println!("{message}");
            Ok(())
        }
    }
}

/// Quiet status is a predicate. All other commands report whether the request succeeded.
pub async fn run(cli: Cli) -> i32 {
    if matches!(cli.command, CliCommand::Status { quiet: true }) {
        let timeout = Duration::from_millis(cli.options.timeout_ms);
        return match tokio::time::timeout(timeout, execute(cli)).await {
            Ok(Ok(code)) => code,
            _ => 2,
        };
    }
    #[cfg(not(target_os = "macos"))]
    if cli.options.socket.is_none() && !matches!(cli.command, CliCommand::Completion(_)) {
        eprintln!("--socket <path> is required (see --help)");
        return 2;
    }
    let json = cli.options.json;
    let verbose = cli.options.verbose;
    match execute(cli).await {
        Ok(code) => code,
        Err(mut error) => {
            sanitize_error(&mut error);
            report_error(&error, json, verbose);
            match error.code {
                ErrorCode::Unsupported => 2,
                _ => 1,
            }
        }
    }
}

fn sanitize_error(error: &mut ErrorBody) {
    let Some(serde_json::Value::Object(fields)) = &mut error.detail else {
        return;
    };
    // Never print provider or runtime diagnostics for a routing update, even with -v or --json.
    let reason = fields.get("reason").and_then(serde_json::Value::as_str);
    match (error.code, reason) {
        (ErrorCode::DatapathUnavailable, Some("routing_not_applied")) => {
            error.message = "Change saved. Teleport couldn’t confirm which rules are active. Reconnect to apply the saved rules.".into();
        }
        (ErrorCode::Conflict, Some("routing_busy")) => {
            error.message = "Routing is busy. Try again shortly.".into();
        }
        _ => {
            // Validation errors can include the submitted value or the start of a provider response.
            fields.remove("raw");
            fields.remove("head");
            fields.remove("socks_listen");
            return;
        }
    }
    fields.retain(|key, _| key == "reason");
}

fn report_error(error: &ErrorBody, json: bool, verbose: bool) {
    if json {
        match serde_json::to_string_pretty(error) {
            Ok(text) => eprintln!("{text}"),
            Err(err) => eprintln!(
                "{{\"code\":\"internal\",\"message\":\"failed to serialize error: {err}\"}}"
            ),
        }
    } else {
        let message = error
            .message
            .lines()
            .map(output::clean)
            .collect::<Vec<_>>()
            .join("\n");
        eprintln!("Error: {message}");
        if verbose {
            eprintln!("  Code    {}", error.code);
            if let Some(detail) = &error.detail {
                eprintln!("  Detail  {}", output::clean(&detail.to_string()));
            }
        }
    }
}

async fn execute(cli: Cli) -> Result<i32, ErrorBody> {
    let ms = cli.options.timeout_ms;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    let message = match &cli.command {
        CliCommand::Connect { .. } | CliCommand::Switch { .. } | CliCommand::Disconnect => {
            "Timed out waiting for the connection change. Check the connection status before retrying."
        }
        CliCommand::Portal(PortalCommand::Test { .. }) => "Timed out testing portals.",
        _ => return dispatch(cli, deadline).await,
    };
    // Include the handshake, target resolution and acceptance in the same budget.
    tokio::time::timeout_at(deadline, dispatch(cli, deadline))
        .await
        .map_err(|_| ErrorBody::new(ErrorCode::Io, message))?
}

async fn dispatch(cli: Cli, deadline: tokio::time::Instant) -> Result<i32, ErrorBody> {
    use connection::Action;
    let opts = cli.options;
    match cli.command {
        CliCommand::Completion(command) => return completion::run(command).await,
        CliCommand::Doctor => return doctor::run(&opts).await,
        CliCommand::Status { quiet } => return connection::show_status(&opts, quiet).await,
        CliCommand::Connect { portal, id, proxy } => {
            let target = PortalTarget { portal, id };
            connection::start(&opts, Action::Connect, proxy, target, deadline).await?
        }
        CliCommand::Switch { target, proxy } => {
            connection::start(&opts, Action::Switch, proxy, target, deadline).await?
        }
        CliCommand::Disconnect => connection::disconnect(&opts, deadline).await?,
        CliCommand::Portal(command) => portals::run(&opts, command, deadline).await?,
        CliCommand::Subscription(command) => subscriptions::run(&opts, command).await?,
        CliCommand::Routing(command) => routing::run(&opts, command).await?,
        CliCommand::Settings(command) => settings::run(&opts, command).await?,
        CliCommand::Daemon(command) => daemon::run(&opts, command).await?,
    }
    Ok(0)
}

/// Use the supplied payload or read from stdin if the argument is `-`.
fn read_payload(payload: &mut String) -> Result<(), ErrorBody> {
    use std::io::Read;
    if payload == "-" {
        payload.clear();
        std::io::stdin()
            .read_to_string(payload)
            .map_err(|err| internal(format!("Failed to read from stdin: {err}")))?;
    }
    Ok(())
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), ErrorBody> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| internal(format!("Failed to serialize output: {err}")))?;
    println!("{text}");
    Ok(())
}
