use std::time::SystemTime;
use tokio::time::Instant;

use tp_contract::error::{conflict, ErrorBody, ErrorCode};
use tp_contract::model::{
    timestamp_ms, Capability, ConnectionView, NodeId, NodeView, RunMode, Stage,
};
use tp_contract::protocol::{Request, Response};
use tp_ipc::Client;

use crate::{
    ipc::{status, unexpected},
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
    deadline: Instant,
) -> Result<(), ErrorBody> {
    let client = opts.open(Some(Capability::TunMode), &[]).await?;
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
            node_id: node_id.clone(),
            mode: CONNECT_MODE,
        },
        Action::Switch => Request::SwitchNode {
            node_id: node_id.clone(),
            mode: CONNECT_MODE,
        },
    };
    let view = change_connection(&client, request, deadline).await?;
    if view.node_id.as_ref() != Some(&node_id) {
        return Err(unexpected("connection target"));
    }
    match view.stage {
        Stage::Connected if view.mode == Some(CONNECT_MODE) => {}
        Stage::Connected => return Err(conflict("The destination is connected without a VPN")),
        Stage::WaitingForNetwork | Stage::Reconnecting => {
            return Err(conflict(
                "Recovery target saved. The VPN is not connected yet. Check `tp status`.",
            )
            .with_detail(serde_json::json!({"stage":view.stage, "node_id":view.node_id})))
        }
        _ => return Err(unexpected("connection change")),
    }
    print_view(&client, &view, nodes, opts, deadline).await?;

    client.close().await;
    Ok(())
}

pub(super) async fn disconnect(opts: &Options, deadline: Instant) -> Result<(), ErrorBody> {
    let client = opts.open(None, &[]).await?;
    // Read the current state first to avoid issuing a disconnect when already disconnected.
    let current = status(&client).await?;
    if current.stage == Stage::Disconnected && !current.kill_switch.requires_release() {
        if opts.json {
            print_json(&current)?;
        } else {
            println!("Already disconnected");
        }
    } else {
        let view = change_connection(&client, Request::Disconnect, deadline).await?;
        if view.stage != Stage::Disconnected || view.kill_switch.requires_release() {
            return Err(unexpected("disconnect"));
        }
        print_view(&client, &view, Vec::new(), opts, deadline).await?;
    }

    client.close().await;
    Ok(())
}

async fn change_connection(
    client: &Client,
    request: Request,
    deadline: Instant,
) -> Result<ConnectionView, ErrorBody> {
    if Instant::now() >= deadline {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            "Timed out before sending connection change.",
        ));
    }
    let mut replies = client.submit(request).await?;
    match replies.next_reply().await? {
        Response::Status(view) => Ok(view),
        _ => Err(unexpected("connection change")),
    }
}

async fn print_view(
    client: &Client,
    view: &ConnectionView,
    mut nodes: Vec<NodeView>,
    opts: &Options,
    deadline: Instant,
) -> Result<(), ErrorBody> {
    if opts.json {
        return print_json(view);
    }
    // A catalog too large for IPC closes the socket. Optional labels must wait until the action finishes.
    if nodes.is_empty() && view.node_id.is_some() {
        nodes = portals::best_effort_labels(client, deadline).await;
    }
    print!("{}", output::confirmation(view, &nodes, opts.verbose));
    Ok(())
}
