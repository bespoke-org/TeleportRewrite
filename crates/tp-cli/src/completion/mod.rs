//! Shell adapters send words through the cursor, including the empty word after a space.
//! NUL framing keeps quoted values intact and pasted credentials out of process arguments.
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::time::Duration;

use clap::{Command, CommandFactory, Subcommand, ValueEnum};
use clap_complete::engine::{self, ArgValueCandidates, ArgValueCompleter, CompletionCandidate};
use tp_contract::error::ErrorBody;
use tp_contract::model::{Capability, LogLevel, NodeSource};

use crate::{ipc::connect, output, portals, subscriptions, Cli};

#[derive(Subcommand, Debug)]
pub enum CompletionCommand {
    /// Print a shell script that completes commands, flags and local catalog values.
    Generate {
        #[arg(value_enum)]
        shell: Shell,
    },
    #[command(hide = true)]
    Candidates,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum Shell {
    Zsh,
    Bash,
    Fish,
}

pub(super) async fn run(command: CompletionCommand) -> Result<i32, ErrorBody> {
    match command {
        CompletionCommand::Generate { shell } => {
            let script = match shell {
                Shell::Zsh => include_str!("tp.zsh"),
                Shell::Bash => include_str!("tp.bash"),
                Shell::Fish => include_str!("tp.fish"),
            };
            io::stdout()
                .write_all(script.as_bytes())
                .map_err(|e| ErrorBody::new(tp_contract::error::ErrorCode::Io, e.to_string()))?;
        }
        CompletionCommand::Candidates => {
            // Clap invokes value completers synchronously. Keep the async IPC driver free.
            let _ = tokio::task::spawn_blocking(|| {
                let stdin = io::stdin();
                if stdin.is_terminal() {
                    return Ok(());
                }
                let words = stdin
                    .lock()
                    .split(0)
                    .map(|w| w.map(OsString::from_vec))
                    .collect::<io::Result<Vec<_>>>()?;
                let mut out = io::stdout().lock();
                for value in candidates(words)? {
                    writeln!(out, "{value}")?;
                }
                Ok::<_, io::Error>(())
            })
            .await;
        }
    }
    Ok(0)
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Live {
    Portal,
    PortalId,
    StandaloneId,
    Subscription,
    SubscriptionId,
    Source,
    Protocol,
}

impl clap::builder::ArgExt for Live {}

pub(super) fn log_levels() -> ArgValueCandidates {
    ArgValueCandidates::new(|| {
        [
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug,
        ]
        .map(|level| CompletionCandidate::new(level.as_str()))
        .into()
    })
}

pub(super) fn candidates(words: Vec<OsString>) -> io::Result<Vec<String>> {
    if words.len() < 2 {
        return Ok(Vec::new());
    }
    let index = words.len() - 1;
    let mut socket = None;
    let mut id_only = false;
    for (i, word) in words[..index].iter().enumerate().skip(1) {
        if word == "--" {
            break;
        }
        if word == "--id" || word.as_bytes().starts_with(b"--id=") {
            id_only = true;
        } else if word == "--socket" {
            socket = Some(Path::new(&words[i + 1]));
        } else if let Some(path) = word.as_bytes().strip_prefix(b"--socket=") {
            socket = Some(Path::new(OsStr::from_bytes(path)));
        }
    }
    let mut cmd = with_catalog(Cli::command(), socket, id_only);
    let empty = words[index].is_empty();
    let mut seen = HashSet::new();
    let mut matches = Vec::new();
    for candidate in engine::complete(&mut cmd, words, index, None)? {
        let Some(value) = candidate.get_value().to_str() else {
            continue;
        };
        if !candidate.is_hide_set()
            && !value.is_empty()
            && output::clean(value) == value
            && seen.insert(value.to_owned())
        {
            matches.push(value.to_owned());
        }
    }
    if empty && matches.iter().any(|v| !v.starts_with('-')) {
        matches.retain(|v| !v.starts_with('-'));
    }
    Ok(matches)
}

fn with_catalog(cmd: Command, socket: Option<&Path>, id_only: bool) -> Command {
    let remote_only = matches!(cmd.get_name(), "refresh" | "delete");
    cmd.mut_args(|arg| {
        let Some(&kind) = arg.get::<Live>() else {
            return arg;
        };
        if id_only && matches!(kind, Live::Portal | Live::Subscription) {
            return arg;
        }
        let socket = socket.map(Path::to_owned);
        arg.add(ArgValueCompleter::new(move |current: &OsStr| {
            let Some(prefix) = current.to_str() else {
                return vec![];
            };
            if prefix.starts_with('-') {
                return vec![];
            }
            let values = tokio::runtime::Handle::current().block_on(async {
                tokio::time::timeout(
                    Duration::from_millis(150),
                    kind.values(socket.as_deref(), remote_only),
                )
                .await
            });
            let Ok(Ok(values)) = values else {
                return vec![];
            };
            values
                .into_iter()
                .filter(|s| s.starts_with(prefix) && !s.starts_with('-') && !s.contains("://"))
                .map(CompletionCandidate::new)
                .collect()
        }))
    })
    .mut_subcommands(|sub| with_catalog(sub, socket, id_only))
}

impl Live {
    async fn values(
        self,
        socket: Option<&Path>,
        remote_only: bool,
    ) -> Result<Vec<String>, ErrorBody> {
        let client = connect(socket, None, &[]).await?;
        let values = match self {
            Self::Subscription | Self::SubscriptionId => {
                if !client
                    .hello()
                    .capabilities
                    .contains(&Capability::Subscriptions)
                {
                    return Ok(vec![]);
                }
                subscriptions::list(&client)
                    .await?
                    .iter()
                    .filter(|sub| !remote_only || sub.id.as_str() != "local")
                    .map(|sub| {
                        if matches!(self, Self::SubscriptionId) {
                            sub.id.as_str().to_owned()
                        } else {
                            output::subscription_name(sub)
                        }
                    })
                    .collect()
            }
            Self::Source => portals::source_labels(&client).await?,
            Self::StandaloneId => portals::list_from(&client, Some(NodeSource::Manual))
                .await?
                .into_iter()
                .map(|n| n.id.as_str().to_owned())
                .collect(),
            Self::Portal | Self::PortalId | Self::Protocol => portals::list(&client)
                .await?
                .into_iter()
                .map(|node| match self {
                    Self::Portal => node.name,
                    Self::Protocol => node.protocol,
                    _ => node.id.as_str().to_owned(),
                })
                .collect(),
        };
        client.close().await;
        Ok(values)
    }
}
