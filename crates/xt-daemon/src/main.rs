//! xt-daemon executable: parse arguments, initialize logging and services, then listen.
//! All service behavior lives in the library. This entry point converts paths into DaemonConfig and
//! Ctrl-C into a shutdown event.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use xt_contract::model::LogLevel;
use xt_daemon::{Daemon, DaemonConfig};

#[derive(Parser, Debug)]
#[command(name = "xt-daemon", about = "xraytun-next control-plane daemon")]
struct Cli {
    /// AF_UNIX socket path
    #[arg(long, default_value = "/tmp/xraytun.sock")]
    socket: PathBuf,

    /// State directory for settings.json, subscription.txt and generated Xray configurations
    #[arg(long, default_value_os_t = default_state_dir())]
    state_dir: PathBuf,

    /// Xray executable (also configurable via XT_XRAY_BIN)
    #[arg(long)]
    xray: Option<PathBuf>,

    /// Log level
    #[arg(long, default_value = "info", value_parser = ["error", "warn", "info", "debug"])]
    log_level: String,

    /// Local subscription body (default: <state-dir>/subscription.txt)
    #[arg(long)]
    subscription_file: Option<PathBuf>,

    /// Probe target URL. Use a loopback address for offline tests.
    #[arg(long, default_value = xt_probe::DEFAULT_PROBE_URL)]
    probe_url: String,
}

/// Prefer the XDG data directory, then HOME, then the temporary directory. A working-directory
/// default would change with the launch location.
fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("xraytun");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".local/share/xraytun");
        }
    }
    std::env::temp_dir().join("xraytun")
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
    let cli = Cli::parse();
    let level = parse_level(&cli.log_level);

    // If a tracing subscriber is already installed, proceed. Core logs still reach the bus and
    // TailLogs.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(cli.log_level.clone()))
        .try_init();

    let subscription_file =
        cli.subscription_file.unwrap_or_else(|| cli.state_dir.join("subscription.txt"));
    // Find Xray through --xray, then XT_XRAY_BIN, then PATH. Avoid paths specific to a development
    // checkout in packaged builds.
    let xray_bin = cli
        .xray
        .or_else(|| std::env::var_os("XT_XRAY_BIN").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("xray"));
    let config = DaemonConfig {
        socket_path: cli.socket,
        state_dir: cli.state_dir,
        xray_bin,
        log_level: level,
        subscription_file,
        probe_url: cli.probe_url,
    };

    let daemon = match Daemon::bootstrap(config).await {
        Ok(daemon) => daemon,
        Err(error) => {
            eprintln!("Could not start xt-daemon: {error}");
            return ExitCode::FAILURE;
        }
    };

    // Expose the point at which the socket becomes ready. Bind separately from serving so the
    // desktop shell can create its window after the readiness signal without polling.
    let socket_display = daemon.socket_path().display().to_string();
    let bound = match daemon.bind().await {
        Ok(bound) => bound,
        Err(error) => {
            eprintln!("Could not bind xt-daemon to {socket_display}: {error}");
            return ExitCode::FAILURE;
        }
    };

    // Write the readiness signal to stdout and flush immediately.
    // The shell consumes stdout as a readiness event. Tracing goes to stderr and log files. Keep
    // the prefix in sync with the launcher's READY_PREFIX.
    {
        use std::io::Write;
        println!("xt-daemon: listening {}", bound.socket_path().display());
        if let Err(error) = std::io::stdout().flush() {
            // Failure to flush can prevent the shell from observing readiness but does not stop the
            // daemon from serving.
            eprintln!("xt-daemon: could not flush readiness signal: {error}");
        }
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = shutdown_tx.send(());
        }
    });

    match bound.serve(shutdown_rx).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xt-daemon exited: {error}");
            ExitCode::FAILURE
        }
    }
}
