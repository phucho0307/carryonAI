mod output;
mod prompt;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use carryon_core::agent::AgentRoots;
use carryon_core::bundle::Bundle;
use carryon_core::pack::{self, Limits, PackOptions};
use carryon_core::passphrase::Passphrase;
use carryon_core::scan::{ScanOptions, scan};
use carryon_core::state::StateDir;
use carryon_core::unpack::{self, UnpackOptions};
use carryon_core::{APP_NAME, Error, undo};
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
        /// Show what 'pack --light' would take.
        #[arg(long)]
        light: bool,
    },
    /// Write the project, its chats, and its env files into one encrypted file.
    Pack(PackArguments),
    /// Bring the contents of a file into a project folder on this computer.
    Unpack(UnpackArguments),
    /// Take back the last unpack.
    Undo {
        /// Take back this one instead. Its name was shown after unpacking.
        id: Option<String>,
        /// Do not ask for confirmation.
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Args)]
struct UnpackArguments {
    /// File made by the other computer.
    file: PathBuf,
    /// Project folder. It can be new, or an existing copy of the same project.
    #[arg(long, value_name = "PATH")]
    to: PathBuf,
    /// Only show what would change.
    #[arg(long)]
    dry_run: bool,
    /// Bring only chats and env files, and leave the code alone.
    #[arg(long)]
    no_code: bool,
    /// Replace env files and other files that differ here, after a backup.
    #[arg(long)]
    replace: bool,
    /// Also bring .claude/settings.local.json, which can run commands.
    #[arg(long)]
    local_settings: bool,
    /// Do not ask for confirmation.
    #[arg(short, long)]
    yes: bool,
    /// Read the passphrase from the first line of standard input.
    #[arg(long)]
    passphrase_stdin: bool,
    /// Most files to accept.
    #[arg(long, value_name = "N", default_value_t = Limits::default().entries)]
    max_files: usize,
    /// Most data to accept, in GiB.
    #[arg(long, value_name = "GIB", default_value_t = Limits::default().size >> 30)]
    max_size: u64,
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
    /// Leave out installed packages, such as node_modules.
    #[arg(long)]
    no_libraries: bool,
    /// Make a small file: only chats, env files, and code that is not on the
    /// remote yet. The other computer downloads the rest.
    #[arg(long)]
    light: bool,
    /// With --light: include every branch and tag, not only unpushed commits.
    #[arg(long, requires = "light")]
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
        Command::Scan { path, json, light } => {
            let agents = AgentRoots::from_env()?;
            let options = if light {
                ScanOptions::light(path, agents)
            } else {
                ScanOptions::new(path, agents)
            };
            let report = scan(&options)?;
            if json {
                let text = serde_json::to_string_pretty(&report).context("could not write JSON")?;
                writeln!(out, "{text}")?;
            } else {
                output::scan(&mut out, &report)?;
            }
        }
        Command::Pack(arguments) => pack(&mut out, arguments)?,
        Command::Unpack(arguments) => unpack(&mut out, arguments)?,
        Command::Undo { id, yes } => undo(&mut out, id.as_deref(), yes)?,
    }
    Ok(())
}

fn limits(files: usize, gib: u64) -> Limits {
    Limits {
        entries: files,
        size: gib.saturating_mul(1 << 30),
    }
}

fn unpack(out: &mut impl Write, arguments: UnpackArguments) -> Result<()> {
    if arguments.passphrase_stdin && !arguments.yes && !arguments.dry_run {
        bail!("--passphrase-stdin needs --yes or --dry-run, because it leaves no way to answer");
    }
    let limits = limits(arguments.max_files, arguments.max_size);
    let open = |passphrase| Bundle::open(&arguments.file, passphrase, limits);
    let bundle = if arguments.passphrase_stdin {
        open(prompt::passphrase_from_stdin()?)?
    } else {
        prompt::open_with_passphrase(out, open)?
    };
    let mut options = UnpackOptions::new(
        &arguments.to,
        AgentRoots::from_env()?,
        StateDir::from_env()?,
    );
    options.code = !arguments.no_code;
    options.replace = arguments.replace;
    options.local_settings = arguments.local_settings;
    let plan = unpack::plan(&bundle, &options)?;
    output::unpack_plan(out, bundle.manifest(), &plan)?;
    if arguments.dry_run {
        writeln!(out, "\nNothing was changed.")?;
        return Ok(());
    }
    if plan.is_empty() {
        writeln!(out, "\nThere is nothing to change.")?;
        return Ok(());
    }
    if !arguments.yes && !prompt::confirm(out, "Make these changes?")? {
        writeln!(out, "Nothing was changed.")?;
        return Ok(());
    }

    writeln!(out)?;
    let mut last = None;
    let id = plan.apply(&bundle, &mut |stage| {
        if last.replace(stage) != Some(stage) {
            // The work goes on, even when nobody is reading any more.
            let _ = writeln!(out, "{}", output::stage(stage));
        }
        true
    });
    let id = id.map_err(|e| match e {
        Error::RollbackFailed { .. } | Error::Busy | Error::Interrupted => e.into(),
        e => anyhow!(e).context("unpacking stopped, and everything is as it was before"),
    })?;
    output::unpacked(out, &plan, &id)?;
    Ok(())
}

fn undo(out: &mut impl Write, id: Option<&str>, yes: bool) -> Result<()> {
    let undo = undo::find(&StateDir::from_env()?, id)?;
    output::undo_plan(out, &undo)?;
    if !yes && !prompt::confirm(out, "Put this back?")? {
        writeln!(out, "Nothing was changed.")?;
        return Ok(());
    }
    undo.run()?;
    writeln!(out, "\nEverything is as it was before the unpack.")?;
    Ok(())
}

fn pack(out: &mut impl Write, arguments: PackArguments) -> Result<()> {
    let plan = pack::plan(&PackOptions {
        scan: ScanOptions {
            path: arguments.path,
            agents: AgentRoots::from_env()?,
            env: !arguments.no_env,
            sessions: !arguments.no_sessions,
            libraries: !arguments.light && !arguments.no_libraries,
            ignored: !arguments.light,
            full_history: !arguments.light || arguments.full_history,
            include: arguments.include,
        },
        limits: limits(arguments.max_files, arguments.max_size),
    })?;
    let path = plan
        .output_path(arguments.output.as_deref(), arguments.force)
        .map_err(|e| match e {
            Error::OutputExists(_) => anyhow!("{e}. Add --force to replace it"),
            e => e.into(),
        })?;
    output::plan(out, &plan)?;
    if !arguments.yes && !prompt::confirm(out, &format!("Create {}?", path.display()))? {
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
