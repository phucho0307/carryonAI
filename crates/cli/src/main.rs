mod output;
mod prompt;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow};
use carryon_core::agent::AgentRoots;
use carryon_core::pack::{self, Limits, PackOptions};
use carryon_core::passphrase::Passphrase;
use carryon_core::scan::{ScanOptions, scan};
use carryon_core::{APP_NAME, Error};
use clap::{Args, Parser, Subcommand};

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
    /// Write the project, its chats, and its env files into one encrypted file.
    Pack(PackArguments),
}

#[derive(Args)]
struct PackArguments {
    /// Project folder.
    #[arg(default_value = ".")]
    path: PathBuf,
    /// File or folder to write to. The default is <project>.carryon here.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Also include ignored files that match, such as '*.pem'. Can be repeated.
    #[arg(long, value_name = "GLOB")]
    include: Vec<String>,
    /// Leave out env files.
    #[arg(long)]
    no_env: bool,
    /// Leave out chats.
    #[arg(long)]
    no_sessions: bool,
    /// Include every branch and tag, not only unpushed commits.
    #[arg(long)]
    full_history: bool,
    /// Replace the output file if it exists.
    #[arg(long)]
    force: bool,
    /// Do not ask for confirmation.
    #[arg(short, long)]
    yes: bool,
    /// Read the passphrase from the first line of standard input.
    #[arg(long, requires = "yes")]
    passphrase_stdin: bool,
    /// Most files to pack.
    #[arg(long, value_name = "N", default_value_t = Limits::default().entries)]
    max_files: usize,
    /// Most data to pack before compression, in GiB.
    #[arg(long, value_name = "GIB", default_value_t = Limits::default().size >> 30)]
    max_size: u64,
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
            let report = scan(&ScanOptions::new(path, AgentRoots::from_env()?))?;
            if json {
                let text = serde_json::to_string_pretty(&report).context("could not write JSON")?;
                writeln!(out, "{text}")?;
            } else {
                output::scan(&mut out, &report)?;
            }
        }
        Command::Pack(arguments) => pack(&mut out, arguments)?,
    }
    Ok(())
}

fn pack(out: &mut impl Write, arguments: PackArguments) -> Result<()> {
    let plan = pack::plan(&PackOptions {
        scan: ScanOptions {
            path: arguments.path,
            agents: AgentRoots::from_env()?,
            env: !arguments.no_env,
            sessions: !arguments.no_sessions,
            include: arguments.include,
        },
        full_history: arguments.full_history,
        limits: Limits {
            entries: arguments.max_files,
            size: arguments.max_size.saturating_mul(1 << 30),
        },
    })?;
    let path = plan
        .output_path(arguments.output.as_deref(), arguments.force)
        .map_err(|e| match e {
            Error::OutputExists(_) => anyhow!("{e}. Add --force to replace it"),
            e => e.into(),
        })?;
    output::plan(out, &plan)?;
    if !arguments.yes && !prompt::confirm(out, &path)? {
        writeln!(out, "Nothing was written.")?;
        return Ok(());
    }

    let (passphrase, generated) = if arguments.passphrase_stdin {
        (prompt::passphrase_from_stdin()?, false)
    } else if arguments.yes {
        (Passphrase::generate()?, true)
    } else {
        prompt::choose_passphrase(out)?
    };
    let report = plan.write(&path, &passphrase, arguments.force)?;
    output::packed(out, &report)?;
    if generated {
        writeln!(out, "\nPassphrase:  {}\n", passphrase.reveal())?;
        writeln!(
            out,
            "Write it down now. It is not saved anywhere, and the file cannot be opened without it."
        )?;
    }
    Ok(())
}
