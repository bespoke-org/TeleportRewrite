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
#[command(name = "tp-daemon", about = "Teleport control-plane daemon")]
struct Cli {
    /// AF_UNIX socket path
    #[arg(long, default_value = "/tmp/teleport.sock")]
    socket: PathBuf,

    /// Use the LaunchAgent's private per-user socket.
    #[cfg(target_os = "macos")]
    #[arg(long, conflicts_with = "socket")]
    user_service: bool,

    /// State directory for settings.json, subscription.txt and generated Xray configurations
    #[arg(long, default_value_os_t = default_state_dir())]
    state_dir: PathBuf,

    /// Xray executable (default: TP_XRAY_BIN, then xray on PATH)
    #[arg(long)]
    xray: Option<PathBuf>,

    /// Log level
    #[arg(long, default_value = "info", value_parser = ["error", "warn", "info", "debug"])]
    log_level: String,

    /// Local subscription body (default: <state-dir>/subscription.txt)
    #[arg(long)]
    subscription_file: Option<PathBuf>,

    /// Probe target URL. Use a loopback address for offline tests.
    #[arg(long, default_value = tp_probe::DEFAULT_PROBE_URL)]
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

/// Resolve the same per-user directory as the menu bar app, independent of shell environment.
#[cfg(target_os = "macos")]
fn service_socket() -> std::io::Result<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: confstr writes at most buffer.len() bytes, including the terminating NUL.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if len == 0 || len > buffer.len() {
        return Err(std::io::Error::other(
            "Could not resolve the macOS user temporary directory",
        ));
    }
    Ok(PathBuf::from(OsStr::from_bytes(&buffer[..len - 1])).join("dev.bespoke.teleport.sock"))
}

fn parse_level(raw: &str) -> LogLevel {
    match raw {
        "error" => LogLevel::Error,
        "warn" => LogLevel::Warn,
        "debug" => LogLevel::Debug,
        _ => LogLevel::Info,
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

    #[cfg(target_os = "macos")]
    let socket_path = if cli.user_service {
        service_socket()?
    } else {
        cli.socket
    };
    #[cfg(not(target_os = "macos"))]
    let socket_path = cli.socket;
    let subscription_file = cli
        .subscription_file
        .unwrap_or_else(|| cli.state_dir.join("subscription.txt"));
    let xray_bin = cli
        .xray
        .or_else(|| std::env::var_os("TP_XRAY_BIN").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("xray"));
    let config = DaemonConfig {
        socket_path,
        state_dir: cli.state_dir,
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
