//! The Calma binary: a single executable that serves the control-plane API,
//! the embedded SPA and the operational commands (`FR-1`, `NFR-5`).
//!
//! Every failure ends in a clear message on stderr and a non-zero exit
//! code; the process never panics and never prints a secret.

mod bench;
mod cli;
mod embed;
mod server;

use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use crate::cli::{Cli, Command};

fn main() -> ExitCode {
    init_tracing();

    let cli = Cli::parse();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("calma: failed to start the async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(dispatch(cli.command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("calma: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Run the selected subcommand.
async fn dispatch(command: Command) -> Result<(), String> {
    match command {
        Command::Serve(args) => {
            // The signal handlers are installed before any work is done, so a
            // `SIGTERM` during the startup is handled gracefully.
            let shutdown = server::ShutdownSignal::install();
            server::serve(args.role, args.port, shutdown).await
        }
        Command::BootstrapAdmin(args) => server::bootstrap_admin(&args).await,
        Command::Backup(args) => server::backup(&args.output).await,
        Command::Bench(args) => bench::dispatch(args.command).await,
    }
}

/// Install the structured JSON log sink (`NFR-6`).
///
/// The logs go to stderr so that stdout stays reserved for the one-time
/// bootstrap token.
fn init_tracing() {
    let filter = log_filter();
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

/// The log filter: `CALMA_LOG` (or `RUST_LOG`) when set, `info` otherwise.
fn log_filter() -> EnvFilter {
    if let Ok(filter) = EnvFilter::try_from_env("CALMA_LOG") {
        return filter;
    }
    if let Ok(filter) = EnvFilter::try_from_env("RUST_LOG") {
        return filter;
    }
    EnvFilter::try_new("info").unwrap_or_default()
}
