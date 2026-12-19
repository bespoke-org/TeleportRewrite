use tp_contract::error::{bad_request, ErrorBody};
use tp_contract::model::{LogLevel, NodeId, SettingsPatch, SettingsView};
use tp_contract::protocol::{Request, Response};
use tp_ipc::Client;

use crate::{
    ipc::{request_ok, unexpected},
    output, portals, print_json, Options, SettingsCommand,
};

pub(super) async fn run(opts: &Options, command: SettingsCommand) -> Result<(), ErrorBody> {
    let client;
    match command {
        SettingsCommand::Get => {
            client = opts.open(None, &[]).await?;
            let settings = get(&client).await?;
            if opts.json {
                print_json(&settings)?;
            } else {
                if let Some(id) = &settings.selected_node {
                    let nodes = portals::best_effort_labels(
                        &client,
                        tokio::time::Instant::now() + crate::LABEL_TIMEOUT,
                    )
                    .await;
                    println!("Next connection  {}", output::label(&nodes, id));
                    if opts.verbose {
                        println!("Portal ID        {}", output::clean(id.as_str()));
                    }
                } else {
                    println!("Next connection  None");
                }
                println!(
                    "Kill switch      {}",
                    if settings.kill_switch { "On" } else { "Off" }
                );
                println!("Listener base    {}", output::clean(&settings.socks_listen));
                println!("Log level        {}", settings.log_level.as_str());
            }
        }
        SettingsCommand::Set {
            socks_listen,
            portal,
            selected_node,
            log_level,
        } => {
            if socks_listen.is_none()
                && portal.is_none()
                && selected_node.is_none()
                && log_level.is_none()
            {
                return Err(bad_request(
                    "Choose a setting to change. Run `tp settings set --help` for options.",
                ));
            }
            let log_level = log_level.as_deref().map(parse_log_level).transpose()?;
            client = opts.open(None, &[]).await?;
            let selected_node = match portal {
                Some(name) => Some(portals::resolve(
                    &portals::list(&client).await?,
                    &name,
                    "--selected-node",
                )?),
                None => selected_node.map(NodeId::new),
            };
            let patch = SettingsPatch {
                kill_switch: None,
                socks_listen,
                selected_node,
                log_level,
            };
            request_ok(&client, Request::PatchSettings { patch }).await?;
            opts.confirm("Settings saved for the next connection")?;
        }
    }
    client.close().await;
    Ok(())
}

pub(super) async fn get(client: &Client) -> Result<SettingsView, ErrorBody> {
    match client.request(Request::GetSettings).await? {
        Response::Settings(settings) => Ok(settings),
        _ => Err(unexpected("settings get")),
    }
}

pub(super) const LOG_LEVELS: [LogLevel; 4] = [
    LogLevel::Error,
    LogLevel::Warn,
    LogLevel::Info,
    LogLevel::Debug,
];

pub(super) fn parse_log_level(text: &str) -> Result<LogLevel, ErrorBody> {
    let level = text.to_ascii_lowercase();
    if level == "warning" {
        return Ok(LogLevel::Warn);
    }
    LOG_LEVELS
        .into_iter()
        .find(|candidate| candidate.as_str() == level)
        .ok_or_else(|| {
            let expected = LOG_LEVELS.map(LogLevel::as_str).join("/");
            bad_request(format!("Unknown log level. Expected {expected}."))
        })
}
