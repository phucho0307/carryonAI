mod output;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use carryon_core::APP_NAME;
use carryon_core::agent::AgentRoots;
use carryon_core::scan::{ScanOptions, scan};
use clap::{Parser, Subcommand};

/// Move your AI chats, unfinished code, and env files to another computer.
#[derive(Parser)]
#[command(name = APP_NAME, version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what would be moved. Changes nothing.
    Scan {
        /// Project folder.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if is_closed_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            // A failure to print the error leaves nothing else to do.
            let _ = writeln!(io::stderr(), "error: {}", output::clean(&format!("{e:#}")));
            ExitCode::FAILURE
        }
    }
}

/// `carryon scan | head` closes the output early, which is not a failure.
fn is_closed_pipe(e: &anyhow::Error) -> bool {
    e.downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
}

fn run(cli: Cli) -> Result<()> {
    let mut out = io::stdout().lock();
    match cli.command {
        Command::Scan { path, json } => {
            let report = scan(&ScanOptions {
                path,
                agents: AgentRoots::from_env()?,
            })?;
            if json {
                let text = serde_json::to_string_pretty(&report).context("could not write JSON")?;
                writeln!(out, "{text}")?;
            } else {
                output::scan(&mut out, &report)?;
            }
        }
    }
    Ok(())
}
