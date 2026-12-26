//! tp-daemon executable: parse arguments, initialize logging and services, then listen.
//! All service behavior lives in the library. This entry point converts paths into DaemonConfig and
//! termination signals into a shutdown event.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use tokio::signal::unix::{signal, SignalKind};
use tp_contract::model::LogLevel;
use tp_daemon::{Daemon, DaemonConfig};

#[derive(Parser, Debug)]
#[command(name = "tp-daemon", version, about = "Teleport control-plane daemon")]
struct Cli {
    /// AF_UNIX socket path
    #[arg(long, default_value = "/tmp/teleport.sock")]
    socket: PathBuf,

    /// Use the LaunchAgent's private per-user socket.
    #[cfg(target_os = "macos")]
    #[arg(long, conflicts_with_all = ["socket", "xray"])]
    user_service: bool,

    /// State directory for settings.json, subscription.txt and generated Xray configurations
    #[arg(long, default_value_os_t = default_state_dir())]
    state_dir: PathBuf,

    /// Standalone Xray executable (default: TP_XRAY_BIN, then xray on PATH)
    #[arg(long)]
    xray: Option<PathBuf>,

    /// Log level
    #[arg(long, default_value = "info", value_parser = ["error", "warn", "info", "debug"])]
    log_level: String,

    /// Local subscription body (default: <state-dir>/subscription.txt)
    #[arg(long)]
    subscription_file: Option<PathBuf>,

    /// Probe target URL. Use a loopback address for offline tests.
    #[arg(long, default_value = tp_xray::probe::DEFAULT_PROBE_URL)]
    probe_url: String,
}

/// Prefer the XDG data directory, then HOME, then the temporary directory. A working-directory
/// default would change with the launch location.
fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("teleport");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".local/share/teleport");
        }
    }
    std::env::temp_dir().join("teleport")
}

fn parse_level(raw: &str) -> LogLevel {
    match raw {
        "error" => LogLevel::Error,
        "warn" => LogLevel::Warn,
        "debug" => LogLevel::Debug,
        _ => LogLevel::Info,
    }
}

#[cfg(target_os = "macos")]
fn bundled_xray(daemon: &std::path::Path) -> std::io::Result<PathBuf> {
    // The LaunchAgent runs Contents/Resources/tp-daemon, even if the app was renamed.
    let contents = daemon
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or_else(|| std::io::Error::other("Missing app bundle directory"))?;
    Ok(contents.join("MacOS/xray"))
}

impl Cli {
    fn xray_bin(&self) -> std::io::Result<PathBuf> {
        #[cfg(target_os = "macos")]
        if self.user_service {
            return bundled_xray(&std::env::current_exe()?);
        }
        Ok(self
            .xray
            .clone()
            .or_else(|| std::env::var_os("TP_XRAY_BIN").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("xray")))
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(error) = run(Cli::parse()).await {
        eprintln!("tp-daemon: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let level = parse_level(&cli.log_level);

    // If a tracing subscriber is already installed, proceed. Core logs still reach the bus and
    // TailLogs.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(cli.log_level.clone()))
        .try_init();

    // Install both handlers before publishing a ready socket. launchd sends SIGTERM on logout.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    let xray_bin = cli.xray_bin()?;
    #[cfg(target_os = "macos")]
    let socket_path = if cli.user_service {
        tp_ipc::service_socket()?
    } else {
        cli.socket
    };
    #[cfg(not(target_os = "macos"))]
    let socket_path = cli.socket;
    // Xray changes its working directory to the directory containing its config.
    let state_dir = std::path::absolute(cli.state_dir)?;
    let subscription_file = cli
        .subscription_file
        .unwrap_or_else(|| state_dir.join("subscription.txt"));
    let config = DaemonConfig {
        socket_path,
        state_dir,
        xray_bin,
        log_level: level,
        subscription_file,
        probe_url: cli.probe_url,
    };

    let bound = Daemon::bootstrap(config).await?.bind().await?;

    // Standalone launchers read this line as soon as the socket is ready.
    use std::io::Write;
    println!("tp-daemon: listening {}", bound.socket_path().display());
    if let Err(error) = std::io::stdout().flush() {
        eprintln!("tp-daemon: could not flush readiness signal: {error}");
    }

    bound
        .serve(async {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
        })
        .await?;
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn only_standalone_daemons_can_override_xray() {
    let service = Cli::parse_from(["tp-daemon", "--user-service"]);
    assert!(service.xray_bin().unwrap().ends_with("MacOS/xray"));
    assert!(Cli::try_parse_from(["tp-daemon", "--user-service", "--xray", "other"]).is_err());

    let standalone = Cli::parse_from(["tp-daemon", "--xray", "other"]);
    assert_eq!(standalone.xray_bin().unwrap(), PathBuf::from("other"));
}

#[cfg(all(test, target_os = "macos"))]
#[test]
#[ignore = "requires the packaged LaunchAgent, run just test-xray"]
fn packaged_agent_finds_bundled_xray() {
    let app =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../macos/.build/Teleport.app");
    let plist = app.join("Contents/Library/LaunchAgents/dev.bespoke.teleport.daemon.plist");
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(plist)
        .output()
        .unwrap();
    assert!(output.status.success());
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct LaunchAgent {
        bundle_program: PathBuf,
        program_arguments: Vec<String>,
    }
    let agent: LaunchAgent = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        Cli::try_parse_from(agent.program_arguments)
            .unwrap()
            .user_service
    );
    assert!(agent.bundle_program.is_relative());
    assert!(agent.bundle_program.ends_with("tp-daemon"));
    let daemon = which::which(app.join(agent.bundle_program)).expect("packaged daemon");
    let xray = bundled_xray(&daemon).unwrap();
    assert_eq!(xray, app.join("Contents/MacOS/xray"));
    which::which(xray).expect("bundled Xray must be executable");
}
