mod commands;
mod logging;
mod settings;

use clap::{Parser, Subcommand};
use commands::settings_show::SettingsCommand;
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
}

impl Command {
    /// Static label for the command-start witness event (design D6).
    fn name(&self) -> &'static str {
        match self {
            Command::Settings(_) => "settings",
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let selection = match cli.config {
        Some(path) => FileSelection::Explicit(path),
        None => FileSelection::Default,
    };
    match resolve(selection) {
        Ok(settings) => {
            // Diagnostics initialize only after settings resolve cleanly:
            // a malformed config writes no log file (spec). The guard is
            // held to end of main — dropping it kills the file worker
            // (design D6, task 3.4); a bare `_` binding would drop
            // immediately, `_guard` is a real binding.
            match logging::init(&settings) {
                Ok(guard) => {
                    let _guard = guard;
                    tracing::info!(command = cli.command.name(), "volhv start");
                    match cli.command {
                        Command::Settings(command) => {
                            commands::settings_show::run(command, &settings)
                        }
                    }
                }
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
