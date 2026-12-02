use clap::{Parser, Subcommand};
use server::commands::{self, settings_show::SettingsCommand};
use server::{logging, settings};
use settings::{FileSelection, resolve};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "volhv", about = "volhv server", version)]
struct Cli {
    /// Config file to read (default: ./volhv.toml when present)
    #[arg(long, value_name = "PATH", global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect resolved settings
    #[command(subcommand)]
    Settings(SettingsCommand),
    /// Run the sync server (WS relay + block API + client assets)
    Serve {
        /// Directory holding the built web client (default: web/dist)
        #[arg(long)]
        dist: Option<std::path::PathBuf>,
        /// Fail the scripted stream at chunk N (design D4: test-time CLI,
        /// not user-facing config) — exercises the abort path end to end.
        #[arg(long, value_name = "N")]
        abort_at: Option<usize>,
    },
}

impl Command {
    /// Static label for the command-start witness event (design D6).
    fn name(&self) -> &'static str {
        match self {
            Command::Settings(_) => "settings",
            Command::Serve { .. } => "serve",
        }
    }
}

/// Current-thread runtime (design D1): the runtime arrives early because
/// sqlx is async, but the command flow stays sync-style — nothing awaits
/// until the store phase wires `BlockStore` in.
#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Exit LAST, after `run` returned: process::exit runs no destructors,
    // so calling it inside `run` would skip the tracing-appender guard's
    // flush and lose the very log lines that explain the exit.
    let code = run(Cli::parse()).await;
    if code != 0 {
        std::process::exit(code);
    }
}

/// Process exit code. The logging guard lives inside `run`, so every
/// failure path RETURNS here rather than exiting inline — the guard
/// drops (flushing the file worker) before the code reaches `main`.
async fn run(cli: Cli) -> i32 {
    let selection = match cli.config {
        Some(path) => FileSelection::Explicit(path),
        None => FileSelection::Default,
    };
    let settings = match resolve(selection) {
        Ok(settings) => settings,
        // No guard exists yet (config resolved before diagnostics):
        // nothing buffered, stderr is the whole record.
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    // Diagnostics initialize only after settings resolve cleanly:
    // a malformed config writes no log file (spec). The guard is
    // held to end of run — dropping it kills the file worker
    // (design D6, task 3.4); a bare `_` binding would drop
    // immediately, `_guard` is a real binding.
    let guard = match logging::init(&settings) {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let _guard = guard;
    tracing::info!(target: "volhv", command = cli.command.name(), "volhv start");
    match cli.command {
        Command::Settings(command) => {
            commands::settings_show::run(command, &settings);
            0
        }
        Command::Serve { dist, abort_at } => {
            match commands::serve::run(&settings, dist, abort_at).await {
                Ok(()) => 0,
                Err(error) => {
                    // Recorded in the log FIRST: this is the line that
                    // explains the exit, and the guard flush happens on
                    // the way out of `run`.
                    tracing::error!(target: "volhv", %error, "serve failed");
                    eprintln!("{error}");
                    1
                }
            }
        }
    }
}
