//! xt-cli entry point: parse arguments and use [`xt_cli::run`]'s return value as the exit code.
//!
//! Exit codes for scripts: 0 for success, 1 for daemon, I/O or protocol failure, and 2 for invalid usage or
//! unsupported capability.

use clap::Parser;

#[tokio::main]
async fn main() {
    let cli = xt_cli::Cli::parse();
    std::process::exit(xt_cli::run(cli).await);
}
