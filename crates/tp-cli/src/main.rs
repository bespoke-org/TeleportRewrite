//! tp entry point: parse arguments and use [`tp_cli::run`]'s return value as the exit code.
//!
//! Exit codes for scripts: 0 for success, 1 for daemon, I/O or protocol failure, and 2 for invalid usage or
//! unsupported capability. Quiet status uses 0 for connected, 1 for other states and 2 for unknown.

#[tokio::main]
async fn main() {
    std::process::exit(tp_cli::run(tp_cli::Cli::parse_or_exit()).await);
}
