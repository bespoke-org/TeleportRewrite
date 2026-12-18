use std::time::{Duration, SystemTime};

use tokio::sync::broadcast;
use tp_contract::error::{conflict, internal, ErrorBody, ErrorCode};
use tp_contract::model::{
    timestamp_ms, Capability, ConnectionView, NodeId, NodeView, NoticeSeverity, RunMode, Stage,
    Topic,
};
use tp_contract::protocol::{Event, Request};
use tp_ipc::Client;

use crate::{
    ipc::{status, submit},
    output, portals, print_json, settings, Options, LABEL_TIMEOUT,
};

/// The mode requested by `connect`.
///
/// As decided on 2026-10-16, the product exposes only TUN. The daemon retains its SOCKS data path for CI
/// and headless debugging. Like the app, the CLI requests TUN and reports `helper_unavailable` when the
/// helper is missing.
const CONNECT_MODE: RunMode = RunMode::Tun;

pub(super) async fn show_status(opts: &Options, quiet: bool) -> Result<i32, ErrorBody> {
    let client = opts.open(None, &[]).await?;
    let view = status(&client).await?;
    if quiet {
        client.close().await;
        return Ok(i32::from(view.stage != Stage::Connected));
    }
    let portal = tokio::time::timeout(
        LABEL_TIMEOUT,
        portals::status_portal(&client, &view, opts.verbose || opts.json),
    )
    .await
    .unwrap_or_default();
    if opts.json {
        print_json(&portals::status_json(
            &view,
            portal.as_ref(),
            timestamp_ms(SystemTime::now()),
        ))?;
    } else {
        print!(
            "{}",
            output::status(
                &view,
                portal.as_ref(),
                opts.verbose,
                output::color_enabled(),
                timestamp_ms(SystemTime::now())
            )
        );
    }

    client.close().await;
    Ok(0)
}

pub(super) enum Action {
    Connect,
    Switch,
}

pub(super) async fn start(
    opts: &Options,
    action: Action,
    portal: Option<String>,
    id: Option<String>,
) -> Result<(), ErrorBody> {
    let client = opts
        .open(Some(Capability::TunMode), &[Topic::State, Topic::Notice])
        .await?;
    let mut nodes = Vec::new();
    let node_id = if let Some(portal) = portal {
        nodes = portals::list(&client).await?;
        portals::resolve(&nodes, &portal, "--id")?
    } else if let Some(id) = id {
        NodeId::new(id)
    } else {
        settings::get(&client).await?.selected_node.ok_or_else(|| {
            conflict("No portal selected. Run `tp portal list`, then `tp connect <portal>`.")
        })?
    };

    let request = match action {
        Action::Connect => Request::Connect {
            node_id,
            mode: CONNECT_MODE,
        },
        Action::Switch => Request::SwitchNode { node_id },
    };
    let view = change_connection(&client, request, opts.timeout_ms).await?;
    print_view(&client, &view, nodes, opts.json, opts.verbose).await?;

    client.close().await;
    Ok(())
}

pub(super) async fn disconnect(opts: &Options) -> Result<(), ErrorBody> {
    let client = opts.open(None, &[Topic::State, Topic::Notice]).await?;
    // Read the current state first to avoid issuing a disconnect when already disconnected.
    let current = status(&client).await?;
    if current.stage == Stage::Disconnected {
        if opts.json {
            print_json(&current)?;
        } else {
            println!("Already disconnected");
        }
    } else {
        let view = change_connection(&client, Request::Disconnect, opts.timeout_ms).await?;
        print_view(&client, &view, Vec::new(), opts.json, opts.verbose).await?;
    }

    client.close().await;
    Ok(())
}

/// Acceptance starts the deadline. The daemon reports completion on the shared event stream.
async fn change_connection(
    client: &Client,
    request: Request,
    timeout_ms: u64,
) -> Result<ConnectionView, ErrorBody> {
    let (what, target) = match &request {
        Request::Connect { node_id, .. } => ("connect", Some(node_id.clone())),
        Request::SwitchNode { node_id } => ("switch", Some(node_id.clone())),
        Request::Disconnect => ("disconnect", None),
        _ => return Err(internal("Expected a connection command")),
    };
    // Connect is accepted while still idle. Switch requires an existing session.
    let mut started = matches!(request, Request::SwitchNode { .. });
    let mut events = submit(client, request, what).await?;
    let waiting = async {
        loop {
            match events.recv().await {
                Ok(Event::State { mut view }) => {
                    if view.stage == Stage::Connecting && view.node_id == target {
                        started = true;
                    }
                    // An idle event can already be queued when the command is accepted.
                    if target.is_some()
                        && view.stage == Stage::Disconnected
                        && view.last_error.is_none()
                    {
                        if !started {
                            continue;
                        }
                        view = status(client).await?;
                    }
                    match (&target, view.stage) {
                        (None, Stage::Disconnected) => return Ok(view),
                        (Some(_), Stage::Connected) if view.node_id == target => {
                            if view.mode != Some(CONNECT_MODE) {
                                return Err(conflict("The destination is connected without a VPN"));
                            }
                            return Ok(view);
                        }
                        (Some(_), Stage::Disconnected) => {
                            return Err(view.last_error.unwrap_or_else(|| {
                                conflict(format!("Disconnected before {what} completed"))
                            }))
                        }
                        _ => continue,
                    }
                }
                Ok(Event::Notice { notice }) if notice.severity == NoticeSeverity::Error => {
                    return Err(ErrorBody::new(
                        notice.code,
                        format!("Daemon reported failure (notice): {}", notice.message),
                    ));
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(ErrorBody::new(
                        ErrorCode::Io,
                        format!(
                            "Event stream closed while waiting for {what}: daemon disconnected"
                        ),
                    ));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    return Err(internal(format!("Event stream skipped {skipped} events while waiting for {what}; final state unknown")));
                }
            }
        }
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms), waiting)
        .await
        .map_err(|_| {
            ErrorBody::new(
                ErrorCode::Io,
                format!("Timed out waiting for {what} after {timeout_ms}ms: the daemon reported neither success nor failure"),
            )
        })?
}

async fn print_view(
    client: &Client,
    view: &ConnectionView,
    mut nodes: Vec<NodeView>,
    json: bool,
    verbose: bool,
) -> Result<(), ErrorBody> {
    if json {
        return print_json(view);
    }
    // A catalog too large for IPC closes the socket. Optional labels must wait until the action finishes.
    if nodes.is_empty() && view.node_id.is_some() {
        nodes = portals::labels_after_action(client).await;
    }
    print!("{}", output::confirmation(view, &nodes, verbose));
    Ok(())
}
