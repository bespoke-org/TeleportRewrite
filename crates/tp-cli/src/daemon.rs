use std::time::SystemTime;

use tokio::sync::broadcast;
use tp_contract::error::{internal, ErrorBody, ErrorCode};
use tp_contract::model::{timestamp_ms, Topic, ALL_TOPICS};
use tp_contract::protocol::{Event, Request, Response};

use crate::{
    ipc::{capability_str, unexpected},
    output, print_json, DaemonCommand, Options,
};

pub(super) async fn run(opts: &Options, command: DaemonCommand) -> Result<(), ErrorBody> {
    let topics: &[Topic] = if matches!(command, DaemonCommand::Events) {
        &ALL_TOPICS
    } else {
        &[]
    };
    let client = opts.open(None, topics).await?;
    match command {
        DaemonCommand::Info => {
            let hello = client.hello();
            if opts.json {
                print_json(hello)?;
            } else {
                let uptime = timestamp_ms(SystemTime::now()).saturating_sub(hello.started_at_ms);
                println!(
                    "Teleport daemon {} · up for {}",
                    output::clean(&hello.daemon_version),
                    output::duration(uptime)
                );
                if opts.verbose {
                    println!("IPC version      {}", hello.protocol_version);
                    println!("Process ID       {}", hello.pid);
                    let capabilities: Vec<_> = hello
                        .capabilities
                        .iter()
                        .copied()
                        .map(capability_str)
                        .collect();
                    println!("Capabilities     {}", capabilities.join(", "));
                }
            }
        }
        DaemonCommand::Logs { lines } => {
            let logs = match client.request(Request::TailLogs { lines }).await? {
                Response::Logs { logs } => logs,
                _ => return Err(unexpected("daemon logs")),
            };
            if opts.json {
                print_json(&logs)?;
            } else {
                let now = timestamp_ms(SystemTime::now());
                for line in logs {
                    println!("{}", output::log_line(&line, opts.verbose, now));
                }
            }
        }
        DaemonCommand::Events => {
            let mut events = client.events();
            loop {
                tokio::select! {
                    received = events.recv() => match received {
                        Ok(event) => print_event(&event, opts.json, opts.verbose)?,
                        Err(broadcast::error::RecvError::Closed) => {
                            return Err(ErrorBody::new(ErrorCode::Io, "Event stream closed: daemon disconnected"));
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            return Err(internal(format!(
                                "Event stream lagged and skipped {skipped} events; the final state may have been missed"
                            )));
                        }
                    },
                    signal = tokio::signal::ctrl_c() => {
                        signal.map_err(|err| ErrorBody::new(ErrorCode::Io, format!("Failed to listen for Ctrl-C: {err}")))?;
                        break;
                    }
                }
            }
        }
    }
    client.close().await;
    Ok(())
}

fn print_event(event: &Event, json: bool, verbose: bool) -> Result<(), ErrorBody> {
    if json {
        let line = serde_json::to_string(event).map_err(|e| internal(e.to_string()))?;
        println!("{line}");
        return Ok(());
    }
    match event {
        Event::State { view } => {
            print!("state: {}", view.stage.as_str());
            if let Some(phase) = view.phase {
                print!(" ({})", phase.as_str());
            }
            if let Some(node) = &view.node_id {
                print!(" portal={}", output::clean(node.as_str()));
            }
            println!();
        }
        Event::Log { line } => println!(
            "log  {}",
            output::log_line(line, verbose, timestamp_ms(SystemTime::now()))
        ),
        Event::Probe { result } => {
            let id = output::clean(result.node_id.as_str());
            if let Some(error) = &result.error {
                println!(
                    "probe  {id} · Failed [{}] {}",
                    error.code,
                    output::clean(&error.message)
                );
            } else {
                println!("probe  {id} · {}", output::latency(result.ttfb_ms));
            }
        }
        Event::Notice { notice } => println!(
            "notice [{:?}] [{}] {}",
            notice.severity,
            notice.code,
            output::clean(&notice.message)
        ),
    }
    Ok(())
}
