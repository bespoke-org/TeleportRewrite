//! The control-plane daemon assembles the domain crates and serves clients over IPC.
//!
//! # Why the daemon runs in its own process
//!
//! A UI crash or reload leaves the tunnel running. The CLI and the Swift app use the same
//! local socket protocol (docs/ipc.md).
//!
//! # Responsibilities
//!
//! `tp-state` handles state transitions, `tp-nodes` owns the node catalog, `tp-xrayconf` generates
//! configuration, `tp-datapath` manages the core process, and `tp-stats` supplies the byte counts.
//! The daemon wires these crates together, translates observed events into state transitions and
//! publishes the results to subscribers.
//!
//! # Event-driven operation
//!
//! * State machine signals advance a connection when the configuration reaches disk, the process
//!   starts, the SOCKS listener accepts a connection, or the process exits.
//! * Listener retries run only during startup. Shutdown and individual samples have deadlines.
//! * A `Status` request triggers sampling. Requests within 100 ms reuse the last sample, so idle
//!   clients need no timer.

mod catalog;
mod helper;
mod ipc;
mod logs;
mod network;
mod probe;
mod session;
mod storage;
mod subs;

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::Mutex;
use tp_bus::Bus;
use tp_contract::error::{internal, xray_unavailable, ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, LogLine, NoticeSeverity, SettingsPatch, SettingsView};
use tp_ipc::Server;
use tp_nodes::Catalog;
use tp_settings::Settings;

/// Inputs needed to start a daemon instance.
#[derive(Clone, Debug)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub state_dir: PathBuf,
    /// Xray executable name or path, resolved when a probe or connection needs it.
    pub xray_bin: PathBuf,
    /// Initial value only when settings.json does not exist. Existing settings take precedence.
    pub log_level: LogLevel,
    /// Local subscription body (base64, URI list or Clash YAML).
    pub subscription_file: PathBuf,
    /// Probe destination. Tests can replace the public target with a loopback address.
    pub probe_url: String,
}

impl DaemonConfig {
    /// Resolve Xray in the daemon's environment before a child switches to its asset directory.
    fn resolve_xray_bin(&self) -> Result<PathBuf, ErrorBody> {
        resolve_xray_in(
            &self.xray_bin,
            Path::new("."),
            std::env::var_os("PATH").as_deref(),
        )
    }
}

fn resolve_xray_in(
    binary: &Path,
    cwd: &Path,
    search_path: Option<&OsStr>,
) -> Result<PathBuf, ErrorBody> {
    // macOS searches these system directories when PATH is unset. An empty PATH searches cwd.
    let directories = search_path.unwrap_or_else(|| OsStr::new("/usr/bin:/bin"));
    let executable = which::which_in(binary, Some(directories), cwd).map_err(|e| {
        xray_unavailable(format!(
            "Cannot locate executable {}: {e}",
            binary.display()
        ))
    })?;
    if executable.is_absolute() {
        return Ok(executable);
    }
    let daemon_dir = std::env::current_dir().map_err(|e| {
        ErrorBody::new(
            ErrorCode::Io,
            format!("Cannot read daemon working directory: {e}"),
        )
    })?;
    Ok(daemon_dir.join(executable))
}

/// Resources prepared before the daemon starts accepting requests.
pub struct Daemon {
    shared: Arc<Shared>,
    tun: helper::TunCleanup,
}

/// Services shared by IPC clients, the session owner and independent probes.
struct Shared {
    _state_dir_lock: File,
    config: DaemonConfig,
    bus: Bus,
    catalog: Mutex<Catalog>,
    settings: Mutex<Settings>,
    logs: Mutex<VecDeque<LogLine>>,
    probe_lock: Mutex<()>,
    probe_interface: Mutex<Option<String>>,
    subscriptions: Mutex<Vec<subs::SubscriptionRecord>>,
    started_at_ms: u64,
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        .max(1)
}

impl Shared {
    pub(crate) async fn settings_view(&self) -> SettingsView {
        self.settings.lock().await.view()
    }

    async fn patch_settings(&self, patch: &SettingsPatch) -> Result<(), ErrorBody> {
        {
            // Check and save under the same catalog lock as deletion. A stale picker must
            // not restore a selected ID after its last source has been removed.
            let catalog = self.catalog.lock().await;
            if let Some(node) = &patch.selected_node {
                if catalog.get_parsed(node).is_none() {
                    return Err(tp_contract::error::not_found("Portal not found"));
                }
            }
            let mut settings = self.settings.lock().await;
            let mut next = settings.clone();
            next.apply_patch(patch);
            tp_settings::save(&self.config.settings_path(), &next)?;
            *settings = next;
        }
        // A saved change cannot alter the running core's listener or log level. Tell the user when
        // it will take effect.
        if (patch.socks_listen.is_some() || patch.log_level.is_some())
            && self.bus.connection().stage == tp_contract::model::Stage::Connected
        {
            self.emit_notice(
                NoticeSeverity::Info,
                ErrorCode::Conflict,
                "Settings saved. Listener and log level changes take effect on the next connection.",
            )
            .await;
        }
        Ok(())
    }
}

impl Daemon {
    /// Recover any owned TUN before accepting requests for this state directory.
    pub async fn bootstrap(config: DaemonConfig) -> Result<Daemon, ErrorBody> {
        Self::bootstrap_with_helper(config, Path::new("/var/run/teleport-helper.sock")).await
    }

    async fn bootstrap_with_helper(
        config: DaemonConfig,
        helper_socket: &Path,
    ) -> Result<Self, ErrorBody> {
        let directory = storage::lock_directory(&config.state_dir)?;
        let tun = helper::TunCleanup::new(&config.state_dir, helper_socket);
        // A permissions error must never prevent recovery of a previous tunnel.
        let recovery = tun.release().await;
        let protection =
            storage::protect_state(&config, &directory, &DaemonConfig::default_state_dir());
        recovery?;
        protection.map_err(|e| storage::file_error(&config.state_dir, e))?;

        let settings_path = config.settings_path();
        let mut settings = tp_settings::load(&settings_path)?;
        if !settings_path.exists() {
            // Use the command-line log level on first launch. Existing persistent settings take
            // precedence.
            settings.log_level = config.log_level;
        }

        let (catalog, subscriptions) = catalog::load(&config).await;
        let node_count = catalog.list().len();
        let shared = Arc::new(Shared {
            _state_dir_lock: directory,
            config,
            bus: Bus::new(256),
            catalog: Mutex::new(catalog),
            settings: Mutex::new(settings),
            logs: Mutex::new(VecDeque::new()),
            probe_lock: Mutex::new(()),
            probe_interface: Mutex::new(None),
            subscriptions: Mutex::new(subscriptions),
            started_at_ms: now_ms(),
        });

        shared
            .log_daemon(
                LogLevel::Info,
                format!("Daemon initialized with {node_count} nodes"),
            )
            .await;
        // Collect messages under the lock, then log after releasing it. log_daemon also acquires
        // locks.
        let broken: Vec<String> = {
            let records = shared.subscriptions.lock().await;
            records
                .iter()
                .filter_map(|record| {
                    record.last_error.as_ref().map(|error| {
                        format!(
                            "Subscription {} has an error: {}",
                            subs::redact_url(&record.url),
                            error.message
                        )
                    })
                })
                .collect()
        };
        for line in broken {
            shared.log_daemon(LogLevel::Error, line).await;
        }
        Ok(Daemon { shared, tun })
    }

    pub fn socket_path(&self) -> &Path {
        &self.shared.config.socket_path
    }

    /// Bind the listener without starting the service loop.
    /// Callers can connect immediately after bind() returns without polling for the socket file.
    pub async fn bind(self) -> Result<BoundDaemon, ErrorBody> {
        let server = Server::bind(&self.shared.config.socket_path).await?;
        self.shared
            .log_daemon(
                LogLevel::Info,
                format!("Listening on {}", server.path().display()),
            )
            .await;
        Ok(BoundDaemon {
            daemon: self,
            server,
        })
    }

    /// Bind and serve connections until shutdown.
    pub async fn serve(
        self,
        shutdown: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), ErrorBody> {
        self.bind().await?.serve(shutdown).await
    }
}

/// Daemon with a bound socket that has not started accepting clients.
pub struct BoundDaemon {
    daemon: Daemon,
    server: Server,
}

impl BoundDaemon {
    pub fn socket_path(&self) -> &Path {
        self.server.path()
    }

    /// Serve clients until shutdown, then stop any running datapath.
    pub async fn serve(self, shutdown: impl std::future::Future) -> Result<(), ErrorBody> {
        self.serve_with_network(shutdown, network::observe).await
    }

    async fn serve_with_network(
        self,
        shutdown: impl std::future::Future,
        observe: impl Fn() -> network::Network + Send + 'static,
    ) -> Result<(), ErrorBody> {
        let BoundDaemon {
            daemon: Daemon { shared, tun },
            server,
        } = self;
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let (session, mut task) = session::spawn(Arc::clone(&shared), tun, stopping, observe);
        tokio::pin!(shutdown);
        let mut clients = tokio::task::JoinSet::new();
        clients.spawn(shared.clone().schedule_probes());
        let outcome = loop {
            tokio::select! {
                result = &mut task => break Some(result),
                _ = &mut shutdown => {
                    stop.send_replace(true);
                    break None;
                }
                _ = clients.join_next(), if !clients.is_empty() => {}
                accepted = server.accept() => match accepted {
                    Ok(conn) => {
                        clients.spawn(ipc::handle_connection(Arc::clone(&shared), session.clone(), conn));
                    }
                    Err(error) => tracing::warn!(%error, "Accept failed"),
                }
            }
        };
        drop(server);
        clients.shutdown().await;
        let result = match outcome {
            Some(result) => result,
            None => task.await,
        };
        result.map_err(|error| internal(format!("Session task failed: {error}")))??;
        shared.log_daemon(LogLevel::Info, "Daemon stopped").await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Xray changes directory to load its assets. Resolve executable names and relative paths
    /// in the daemon's directory before launching it.
    #[test]
    fn resolves_xray_from_the_daemons_directory_and_path() {
        let cwd = std::env::temp_dir().join(format!("tp-xray-path-{}", std::process::id()));
        let bin = cwd.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let xray = bin.join("xray");
        let search_path = Some(OsStr::new("bin"));
        let missing = resolve_xray_in(Path::new("xray"), &cwd, search_path).unwrap_err();
        assert_eq!(missing.code, ErrorCode::DatapathUnavailable);
        assert_eq!(missing.detail.unwrap()["reason"], "xray_unavailable");

        std::os::unix::fs::symlink("/bin/sh", &xray).unwrap();
        assert_eq!(
            resolve_xray_in(Path::new("xray"), &cwd, search_path).unwrap(),
            xray
        );
        assert_eq!(
            resolve_xray_in(Path::new("bin/xray"), &cwd, None).unwrap(),
            xray
        );

        // An unset PATH uses system directories. An empty PATH searches only the current directory.
        let empty_path = Some(OsStr::new(""));
        assert!(resolve_xray_in(Path::new("sh"), &bin, None)
            .unwrap()
            .is_absolute());
        assert!(resolve_xray_in(Path::new("sh"), &bin, empty_path).is_err());
        assert_eq!(
            resolve_xray_in(Path::new("xray"), &bin, empty_path).unwrap(),
            xray
        );
        std::fs::remove_dir_all(cwd).unwrap();
    }
}
