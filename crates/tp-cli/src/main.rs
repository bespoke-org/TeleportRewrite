//! tp entry point: parse arguments and use [`tp_cli::run`]'s return value as the exit code.
//!
//! Exit codes for scripts: 0 for success, 1 for daemon, I/O or protocol failure, and 2 for invalid usage or
//! unsupported capability. Quiet status uses 0 for connected, 1 for other states and 2 for unknown.

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::Parser;

#[tokio::main]
async fn main() {
    let cli = tp_cli::Cli::try_parse().unwrap_or_else(|mut error| {
        // Clap can repeat a misplaced link or multiline config in both the error and its hint.
        if error.kind() == ErrorKind::UnknownArgument
            && matches!(error.get(ContextKind::InvalidArg), Some(ContextValue::String(arg))
                if arg.contains("://") || arg.contains(['\n', '\r']))
        {
            error.insert(
                ContextKind::InvalidArg,
                ContextValue::String("<redacted>".into()),
            );
            error.remove(ContextKind::Suggested);
        }
        error.exit()
    });
    std::process::exit(tp_cli::run(cli).await);
}
