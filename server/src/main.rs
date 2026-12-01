mod commands;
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

fn main() {
    let cli = Cli::parse();
    let selection = match cli.config {
        Some(path) => FileSelection::Explicit(path),
        None => FileSelection::Default,
    };
    match resolve(selection) {
        Ok(settings) => match cli.command {
            Command::Settings(command) => commands::settings_show::run(command, &settings),
        },
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
