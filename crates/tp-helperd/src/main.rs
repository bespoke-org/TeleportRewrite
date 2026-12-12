//! Privileged macOS networking helper for Teleport.app.
//!
//! # Privileged operations
//!
//! The root helper owns system network changes. It creates and removes utun interfaces, installs
//! and removes routes, and updates and restores DNS. Xray runs as the ordinary user. The privilege
//! boundary has three parts (see `docs/architecture/ARCHITECTURE.md`, section 1.2).
//!
//! 1. **Protocol.** Only the commands in `tp-helperproto` are available. Unknown `cmd` and
//!    `result` tags fail during deserialization.
//! 2. **Authentication.** Immediately after accepting a connection, read its audit token and use
//!    `SecCode` to verify the expected daemon (see [`trust`]). On mismatch, send one
//!    `Response::Error` frame and close the connection.
//! 3. **Command execution.** The helper starts no processes of its own. `tp-macosnet` runs
//!    external executables by absolute path and argument array. No peer string enters a shell.
//!
//! # Platforms
//!
//! The four implementation modules compile only under `#[cfg(target_os = "macos")]`. Other
//! platforms build a `main` that exits with an error. This allows `cargo check --workspace` to run
//! on Linux.
//!
//! # Modules
//!
//! * [`server`] implements the AF_UNIX listener, connection loop and cancellation-safe frame I/O.
//! * [`dispatch`] maps protocol requests to `tp_macosnet` operations and maintains session state.
//! * [`fdpass`] transfers descriptors using `SCM_RIGHTS` and reads peer credentials and audit tokens.
//! * [`trust`] checks the caller's signature or pinned cdhash and denies access on failure.

#[cfg(target_os = "macos")]
mod dispatch;
#[cfg(target_os = "macos")]
mod fdpass;
#[cfg(target_os = "macos")]
mod server;
#[cfg(target_os = "macos")]
mod trust;

/// macOS entry point: parse arguments, initialize logging, restore stale state, bind and serve.
/// Use a platform-specific module so each platform has a single main.
#[cfg(target_os = "macos")]
mod app {
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::Arc;

    use clap::Parser;

    #[derive(Parser, Debug)]
    #[command(name = "tp-helperd", about = "Teleport privileged helper daemon (root, macOS)")]
    struct Cli {
        /// AF_UNIX socket path (root:admin, mode 0660).
        #[arg(long, default_value = "/var/run/teleport-helper.sock")]
        socket: PathBuf,

        /// Root state directory for helper snapshots. Must fall under an allowed prefix.
        #[arg(long, default_value = "/Library/Application Support/Teleport")]
        state_dir: PathBuf,

        /// Log level.
        #[arg(long, default_value = "info", value_parser = ["error", "warn", "info", "debug"])]
        log_level: String,
    }

    #[tokio::main]
    pub async fn run() -> ExitCode {
        let cli = Cli::parse();

        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(cli.log_level.clone()))
            .try_init();

        // The helper must run as root to manage interfaces and routes. Reject other effective
        // users. SAFETY: geteuid only reads the process's effective UID.
        if unsafe { libc::geteuid() } != 0 {
            eprintln!("tp-helperd requires root privileges (effective UID is not zero)");
            return ExitCode::FAILURE;
        }

        // Restore stale state before serving. Validate the directory first because the privileged
        // helper uses its snapshot to change network settings.
        if let Err(error) = crate::dispatch::validate_state_dir(&cli.state_dir) {
            eprintln!("Invalid --state-dir {}: {error}", cli.state_dir.display());
            return ExitCode::FAILURE;
        }
        match tp_macosnet::restore_stale(&cli.state_dir) {
            Ok(Some(interface)) => {
                tracing::warn!(interface = %interface, "Restored TUN state left by the previous crash");
            }
            Ok(None) => tracing::info!("No stale session to restore"),
            Err(error) => {
                // Report restore failures: DNS or other network settings may still point to the
                // tunnel.
                tracing::error!(error = %error, "Failed to restore stale session. Network settings may still be incorrect.");
            }
        }

        // Log the build-time peer authorization policy at startup for diagnostics.
        let policy = Arc::new(crate::trust::TrustPolicy::from_build_env());
        tracing::info!(policy = %policy.describe(), "Peer authorization policy");

        let server = match crate::server::Server::bind(&cli.socket, policy).await {
            Ok(server) => server,
            Err(error) => {
                eprintln!("tp-helperd could not bind the socket: {error}");
                return ExitCode::FAILURE;
            }
        };
        tp_helperproto::ready::announce();
        let state = Arc::new(crate::dispatch::State::new());

        let mut code = ExitCode::SUCCESS;
        // An interrupt wakes the select branch and stops the server.
        tokio::select! {
            result = server.serve(state) => {
                if let Err(error) = result {
                    tracing::error!(error = %error, "Server loop exited");
                    code = ExitCode::FAILURE;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("Interrupted, shutting down");
            }
        }

        // Remove the socket on exit so clients do not connect to a stale path and receive
        // ECONNREFUSED.
        server.cleanup();
        code
    }
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    app::run()
}

/// The helper is supported only on macOS.
/// Report an error and exit with status 2 if a script tries to run the helper on another platform.
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!(
        "tp-helperd requires macOS for utun, route and DNS management and SecCode validation. This platform is unsupported."
    );
    std::process::exit(2);
}
