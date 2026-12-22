//! The command-line surface of the Calma binary (`FR-1`, `FR-5`, `NFR-11`).
//!
//! The binary is deliberately tiny: three subcommands that cover the whole
//! operational surface of Milestone M1 — run the server, create the very
//! first administrator and take a consistent backup of the metadata store.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Minimum length of an administrator password.
///
/// It matches `MIN_PASSWORD_LEN` of the HTTP bootstrap endpoint so that a
/// password accepted by the CLI is also accepted by the API (`FR-4`).
pub const MIN_PASSWORD_LEN: usize = 8;

/// The Calma control plane — a single binary that serves the API, the
/// embedded SPA and the operational commands.
#[derive(Debug, Parser)]
#[command(
    name = "calma",
    version,
    about = "Calma — the single-binary control plane (Spec 01, Milestone M1)",
    long_about = None,
    disable_help_subcommand = true
)]
pub struct Cli {
    /// The subcommand to run.
    #[command(subcommand)]
    pub command: Command,
}

/// The available subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the Calma server: the HTTP API with the embedded SPA and/or the worker.
    Serve(ServeArgs),
    /// Create the first administrator (only while the `users` table is empty).
    BootstrapAdmin(BootstrapAdminArgs),
    /// Write a consistent online backup of the metadata store.
    Backup(BackupArgs),
    /// Seed and benchmark control-plane BI/VCS endpoints (`NFR-2`, `NFR-10`).
    Bench(BenchArgs),
}

/// The arguments of `calma serve`.
#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Which role this process plays.
    #[arg(long, value_enum, default_value_t = Role::All)]
    pub role: Role,

    /// The TCP port to listen on (overrides `CALMA_PORT`).
    #[arg(long)]
    pub port: Option<u16>,
}

/// The arguments of `calma bootstrap-admin`.
#[derive(Debug, Args)]
pub struct BootstrapAdminArgs {
    /// The email address of the administrator (normalized to lower case).
    #[arg(long)]
    pub email: String,

    /// The password of the administrator (stored as an argon2id hash).
    #[arg(long)]
    pub password: String,

    /// The display name of the administrator (defaults to the email local part).
    #[arg(long)]
    pub name: Option<String>,
}

/// The arguments of `calma backup`.
#[derive(Debug, Args)]
pub struct BackupArgs {
    /// The path of the backup file. It must not exist yet.
    #[arg(long)]
    pub output: PathBuf,
}

/// The arguments of `calma bench`.
#[derive(Debug, Args)]
pub struct BenchArgs {
    /// The benchmark subcommand to run.
    #[command(subcommand)]
    pub command: BenchCommand,
}

/// The available `calma bench` subcommands.
#[derive(Debug, Subcommand)]
pub enum BenchCommand {
    /// Seed interconnected BI assets and incremental VCS commits into SQLite WAL.
    Seed(BenchSeedArgs),
    /// Measure control-plane API latencies in-process against the seeded store.
    Run(BenchRunArgs),
}

/// The arguments of `calma bench seed`.
#[derive(Debug, Args)]
pub struct BenchSeedArgs {
    /// Total number of BI assets to seed (scaled as 20% dataset, 30% metric, 30% chart, 20% dashboard).
    #[arg(long, default_value_t = 500)]
    pub assets: usize,

    /// Total number of workspace commits to create (including initial commit 1).
    #[arg(long, default_value_t = 2000)]
    pub commits: usize,
}

/// The arguments of `calma bench run`.
#[derive(Debug, Args)]
pub struct BenchRunArgs {
    /// Number of timed iterations per endpoint.
    #[arg(long, default_value_t = 40)]
    pub iterations: usize,

    /// Maximum allowed p95 latency in milliseconds before returning non-zero exit status.
    #[arg(long, default_value_t = 200.0)]
    pub max_p95_ms: f64,
}

/// The role of a `calma serve` process (`FR-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Role {
    /// The HTTP API with the embedded SPA **and** the worker.
    All,
    /// Only the HTTP API with the embedded SPA.
    Api,
    /// Only the worker — no HTTP port is bound.
    Worker,
}

impl Role {
    /// The canonical name of the role.
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::All => "all",
            Role::Api => "api",
            Role::Worker => "worker",
        }
    }
}
