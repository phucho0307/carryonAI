mod output;
mod page;
mod prompt;
mod share;

use std::ffi::OsString;
use std::io::{self, Write};
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};
use std::process::{self, ExitCode};

use anyhow::{Context, Result, anyhow, bail};
use carryon_core::agent::AgentRoots;
use carryon_core::bundle::Bundle;
use carryon_core::pack::{self, Limits, PackOptions};
use carryon_core::passphrase::Passphrase;
use carryon_core::scan::{ScanOptions, scan};
use carryon_core::setup::{self, SetupPlan};
use carryon_core::state::StateDir;
use carryon_core::unpack::{self, UnpackOptions, UnpackPlan};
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
    /// Send the project to another computer in the same Wi-Fi. Shows a number to
    /// type there.
    Send {
        #[command(flatten)]
        select: SelectArguments,
        /// Send to the first computer that has the number, without asking.
        #[arg(short, long)]
        yes: bool,
        /// Stay in the terminal, and do not open a page in the browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Get a project from another computer in the same Wi-Fi, with the number
    /// that 'carryon send' shows there.
    Receive {
        /// Where the other computer is, if it is not found by itself. It shows
        /// this address.
        #[arg(long, value_name = "ADDRESS")]
        from: Option<SocketAddrV4>,
        /// Project folder. The default is a folder with the name of the project,
        /// or the current folder if that is a project.
        #[arg(long, value_name = "PATH")]
        to: Option<PathBuf>,
        #[command(flatten)]
        place: PlaceArguments,
        /// Do not ask for confirmation.
        #[arg(short, long)]
        yes: bool,
        /// Stay in the terminal, and do not open a page in the browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Write the project, its chats, and its env files into one encrypted file.
    Pack(PackArguments),
    /// Bring the contents of a file into a project folder on this computer.
    Unpack(UnpackArguments),
    /// Finish getting a project ready, if something did not work the first time.
    Setup {
        /// Project folder.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Do not ask for confirmation.
        #[arg(short, long)]
        yes: bool,
    },
    /// Run a program with the tools and packages of the project, such as
    /// 'carryon run npm run dev'. Without a program, open a shell.
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<OsString>,
    },
    /// Take back the last unpack.
    Undo {
        /// Take back this one instead. Its name was shown after unpacking.
        id: Option<String>,
        /// Do not ask for confirmation.
        #[arg(short, long)]
        yes: bool,
    },
}

/// What to bring, for 'unpack' and 'receive'.
#[derive(Args)]
struct PlaceArguments {
    /// Bring only chats and env files, and leave the code alone.
    #[arg(long)]
    no_code: bool,
    /// Replace env files and other files that differ here, after a backup.
    #[arg(long)]
    replace: bool,
    /// Also bring .claude/settings.local.json, which can run commands.
    #[arg(long)]
    local_settings: bool,
    /// Do not download tools or install packages. Only show the commands.
    #[arg(long)]
    no_setup: bool,
    /// Most files to accept.
    #[arg(long, value_name = "N", default_value_t = Limits::default().entries)]
    max_files: usize,
    /// Most data to accept, in GiB.
    #[arg(long, value_name = "GIB", default_value_t = Limits::default().size >> 30)]
    max_size: u64,
}

impl PlaceArguments {
    fn limits(&self) -> Limits {
        limits(self.max_files, self.max_size)
    }

    fn options(&self, target: &Path, agents: AgentRoots, state: StateDir) -> UnpackOptions {
        let mut options = UnpackOptions::new(target, agents, state);
        options.code = !self.no_code;
        options.replace = self.replace;
        options.local_settings = self.local_settings;
        options.setup = !self.no_setup;
        options
    }
}

/// What to take, for 'pack' and 'send'.
#[derive(Args)]
struct SelectArguments {
    /// Project folder.
    #[arg(default_value = ".")]
    path: PathBuf,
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
    /// Most files to pack.
    #[arg(long, value_name = "N", default_value_t = Limits::default().entries)]
    max_files: usize,
    /// Most data to pack before compression, in GiB.
    #[arg(long, value_name = "GIB", default_value_t = Limits::default().size >> 30)]
    max_size: u64,
}

impl SelectArguments {
    fn into_options(self) -> Result<PackOptions> {
        Ok(PackOptions {
            limits: limits(self.max_files, self.max_size),
            scan: ScanOptions {
                path: self.path,
                agents: AgentRoots::from_env()?,
                env: !self.no_env,
                sessions: !self.no_sessions,
                libraries: !self.light && !self.no_libraries,
                ignored: !self.light,
                full_history: !self.light || self.full_history,
                include: self.include,
            },
        })
    }
}

#[derive(Args)]
struct UnpackArguments {
    /// File made by the other computer.
    file: PathBuf,
    /// Project folder. It can be new, or an existing copy of the same project.
    #[arg(long, value_name = "PATH")]
    to: PathBuf,
    #[command(flatten)]
    place: PlaceArguments,
    /// Only show what would change.
    #[arg(long)]
    dry_run: bool,
    /// Do not ask for confirmation.
    #[arg(short, long)]
    yes: bool,
    /// Read the passphrase from the first line of standard input.
    #[arg(long)]
    passphrase_stdin: bool,
}

#[derive(Args)]
struct PackArguments {
    #[command(flatten)]
    select: SelectArguments,
    /// File or folder to write to. The default is <project>.carryon here.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Replace the output file if it exists.
    #[arg(long)]
    force: bool,
    /// Do not ask for confirmation.
    #[arg(short, long)]
    yes: bool,
    /// Read the passphrase from the first line of standard input.
    #[arg(long, requires = "yes")]
    passphrase_stdin: bool,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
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

fn run(cli: Cli) -> Result<ExitCode> {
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
        Command::Send {
            select,
            yes,
            no_browser,
        } => return share::send(&mut out, select, yes, no_browser),
        Command::Receive {
            from,
            to,
            place,
            yes,
            no_browser,
        } => return share::receive(&mut out, from, to, place, yes, no_browser),
        Command::Pack(arguments) => pack(&mut out, arguments)?,
        Command::Unpack(arguments) => return unpack(&mut out, arguments),
        Command::Setup { path, yes } => {
            let state = StateDir::from_env()?;
            let plan = setup::unfinished(&state, &path)?;
            if plan.is_empty() {
                writeln!(out, "Everything is ready.")?;
                output::missing(&mut out, &plan.missing)?;
                return Ok(ExitCode::SUCCESS);
            }
            output::setup_plan(&mut out, &plan)?;
            if !yes && !prompt::confirm(&mut out, "Do this now?")? {
                writeln!(out, "Nothing was changed.")?;
                return Ok(ExitCode::SUCCESS);
            }
            return set_up(&mut out, &plan, &plan.missing, &state);
        }
        Command::Run { command } => {
            // The program writes to the terminal itself.
            drop(out);
            return run_program(&command);
        }
        Command::Undo { id, yes } => undo(&mut out, id.as_deref(), yes)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Shows what is going on. The programs write to the same terminal.
struct Terminal<'a, W: Write>(&'a mut W);

impl<W: Write> setup::Host for Terminal<'_, W> {
    fn starts(&mut self, action: &setup::Action<'_>) {
        let _ = writeln!(self.0, "\n{}", output::action(action));
    }

    fn run(&mut self, command: &mut process::Command) -> io::Result<bool> {
        self.0.flush()?;
        Ok(command.status()?.success())
    }
}

/// Everything was agreed to. The project is in place even when this fails.
fn set_up(
    out: &mut impl Write,
    plan: &SetupPlan,
    missing: &[String],
    state: &StateDir,
) -> Result<ExitCode> {
    let failures = plan
        .run(state, &mut Terminal(out))
        .context("the project is in place, but getting it ready stopped")?;
    if failures.is_empty() {
        writeln!(out, "\nEverything is ready.")?;
    } else {
        output::failures(out, &failures)?;
    }
    output::missing(out, missing)?;
    output::how_to_start(out, plan)?;
    Ok(if failures.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn run_program(words: &[OsString]) -> Result<ExitCode> {
    let state = StateDir::from_env()?;
    let here = std::env::current_dir().context("could not find the current folder")?;
    let shell = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let shell = if cfg!(windows) {
        shell("COMSPEC").unwrap_or_else(|| "cmd".into())
    } else {
        shell("SHELL").unwrap_or_else(|| "/bin/sh".into())
    };
    let (program, arguments) = match words {
        [] => (&shell, words),
        [program, arguments @ ..] => (program, arguments),
    };
    let program = program
        .to_str()
        .context("the name of the program is not valid Unicode")?;
    let mut command = setup::command(&state, &here, program)?;
    command.args(arguments);
    start(&mut command).with_context(|| format!("could not run {program}"))
}

/// The program takes the place of this one, so that Ctrl-C and everything else
/// works as usual.
#[cfg(unix)]
fn start(command: &mut process::Command) -> Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    Err(command.exec().into())
}

#[cfg(not(unix))]
fn start(command: &mut process::Command) -> Result<ExitCode> {
    let status = command.status()?;
    let code = status.code().and_then(|c| u8::try_from(c).ok());
    Ok(match code {
        Some(code) => ExitCode::from(code),
        None if status.success() => ExitCode::SUCCESS,
        None => ExitCode::FAILURE,
    })
}

fn limits(files: usize, gib: u64) -> Limits {
    Limits {
        entries: files,
        size: gib.saturating_mul(1 << 30),
    }
}

fn unpack(out: &mut impl Write, arguments: UnpackArguments) -> Result<ExitCode> {
    if arguments.passphrase_stdin && !arguments.yes && !arguments.dry_run {
        bail!("--passphrase-stdin needs --yes or --dry-run, because it leaves no way to answer");
    }
    let limits = arguments.place.limits();
    let open = |passphrase| Bundle::open(&arguments.file, passphrase, limits);
    let bundle = if arguments.passphrase_stdin {
        open(prompt::passphrase_from_stdin()?)?
    } else {
        prompt::open_with_passphrase(out, open)?
    };
    let (agents, state) = (AgentRoots::from_env()?, StateDir::from_env()?);
    let options = arguments.place.options(&arguments.to, agents, state);
    let plan = unpack::plan(&bundle, &options)?;
    output::unpack_plan(out, bundle.manifest(), &plan)?;
    if arguments.dry_run {
        writeln!(out, "\nNothing was changed.")?;
        return Ok(ExitCode::SUCCESS);
    }
    let setup = plan.setup.as_ref();
    if plan.is_empty() && setup.is_none_or(SetupPlan::is_empty) {
        writeln!(out, "\nThere is nothing to change.")?;
        return Ok(ExitCode::SUCCESS);
    }
    if !arguments.yes && !prompt::confirm(out, "Make these changes?")? {
        writeln!(out, "Nothing was changed.")?;
        return Ok(ExitCode::SUCCESS);
    }
    if let (true, Some(setup)) = (plan.is_empty(), setup) {
        return set_up(out, setup, &plan.missing_programs, &options.state);
    }

    let (code, id) = put_in_place(out, &bundle, &plan, &options.state, || {})?;
    output::unpacked(out, &plan, &id, true)?;
    Ok(code)
}

/// Does everything that was agreed to. `installing` is called before packages
/// are installed. Returns the name of the unpack, for `undo`.
fn put_in_place(
    out: &mut impl Write,
    bundle: &Bundle,
    plan: &UnpackPlan,
    state: &StateDir,
    installing: impl FnOnce(),
) -> Result<(ExitCode, String)> {
    writeln!(out)?;
    let mut last = None;
    let id = plan.apply(bundle, &mut |stage| {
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
    let code = match &plan.setup {
        Some(setup) => {
            installing();
            set_up(out, setup, &plan.missing_programs, state)?
        }
        None => ExitCode::SUCCESS,
    };
    Ok((code, id))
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
    let plan = pack::plan(&arguments.select.into_options()?)?;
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
