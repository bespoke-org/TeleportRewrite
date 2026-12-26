//! Privileged macOS networking helper for Teleport.app.
//!
//! # Privileged operations
//!
//! The root helper owns system network changes. It creates and removes utun interfaces, installs
//! and removes routes, and updates and restores DNS. Xray runs as the ordinary user. The privilege
//! boundary has three parts (see `docs/macos.md`).
//!
//! 1. **Protocol.** Only the commands in `tp-helperproto` are available. Unknown `cmd` and
//!    `result` tags fail during deserialization.
//! 2. **Authentication.** Immediately after accepting a connection, read its audit token and use
//!    `SecCode` to verify the expected daemon (see [`trust`]). On mismatch, send one
//!    `Response::Error` frame and close the connection.
//! 3. **Command execution.** The helper starts no processes of its own. `tp-macosnet` runs
//!    external executables by absolute path and argument array. No peer string enters a shell.
//!
//! The shared library handles framed requests, session ownership and descriptor handoff.
//! Only macOS currently provides a listener, peer authentication and network operations.

#[cfg(target_os = "macos")]
mod peer;
#[cfg(target_os = "macos")]
mod server;
#[cfg(target_os = "macos")]
mod trust;

/// macOS entry point: parse arguments, initialize logging, bind, restore stale state and serve.
/// Use a platform-specific module so each platform has a single main.
#[cfg(target_os = "macos")]
mod app {
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::Arc;

    use clap::Parser;

    #[derive(Parser, Debug)]
    #[command(
        name = "tp-helperd",
        version,
        about = "Teleport privileged helper daemon (root, macOS)"
    )]
    struct Cli {
        /// AF_UNIX socket path (root:admin, mode 0660).
        #[arg(long, default_value = "/var/run/teleport-helper.sock")]
        socket: PathBuf,

        /// Log level.
        #[arg(long, default_value = "info", value_parser = ["error", "warn", "info", "debug"])]
        log_level: String,
    }

    #[test]
    fn changing_the_socket_does_not_allow_a_private_network_owner() {
        let args = ["tp-helperd", "--socket", "/tmp/helper-test.sock"];
        assert!(Cli::try_parse_from(args).is_ok());
        assert!(
            Cli::try_parse_from(args.into_iter().chain(["--state-dir", "/tmp/other"])).is_err()
        );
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

        // The tunnel and kill switch are system-wide, even with a custom socket.
        let state_dir = Path::new(tp_macosnet::DEFAULT_STATE_DIR);

        // An older installation might still own the recovery records. Don't
        // touch PF, DNS or routes until we know the helper socket is ours.
        let policy = Arc::new(crate::trust::TrustPolicy::from_build_env());
        tracing::info!(policy = %policy.describe(), "Peer authorization policy");

        let (bundle, startup) = match tp_helperproto::AppBundle::startup() {
            Ok(guard) => guard,
            Err(error) => {
                eprintln!("tp-helperd could not start: {error}");
                return ExitCode::FAILURE;
            }
        };
        let server = match crate::server::Server::bind(&cli.socket, state_dir, policy).await {
            Ok(server) => server,
            Err(error) => {
                eprintln!("tp-helperd could not bind the socket: {error}");
                return ExitCode::FAILURE;
            }
        };

        if let Err(error) = tp_macosnet::guard::block_if_owned() {
            tracing::error!(%error, "Could not restore kill switch");
        }
        match tp_macosnet::restore_stale(state_dir) {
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

        drop(startup);
        tp_helperproto::ready::announce();
        let state = Arc::new(tp_helperd::State::new(bundle));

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
