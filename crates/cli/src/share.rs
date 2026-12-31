//! Sends a project directly to another computer in the same network.

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use carryon_core::agent::AgentRoots;
use carryon_core::bundle::Bundle;
use carryon_core::manifest::Manifest;
use carryon_core::pack;
use carryon_core::share::{Code, Event, Host, Incoming, Outcome, Package, local_addresses};
use carryon_core::state::StateDir;
use carryon_core::unpack::{self, UnpackPlan};
use carryon_core::{APP_NAME, Error, entry_path};
use serde_json::{Value, json};

use crate::output::{self, clean, size};
use crate::page::{Input, Page, has_screen, open_browser, sentence};
use crate::{PlaceArguments, SelectArguments, put_in_place, set_up};

/// How long to wait for a person before telling the other computer that this
/// one is still there.
const TICK: Duration = Duration::from_secs(2);

/// Where a person sees what happens, and answers.
enum Screen {
    Page(Page),
    Terminal(Lines),
}

/// Reads lines without stopping everything else. Only reads when asked to, so
/// that other programs can use the terminal in between.
struct Lines {
    ask: Sender<()>,
    lines: Receiver<io::Result<String>>,
    waiting: bool,
}

impl Lines {
    fn new() -> Self {
        let (ask, asked) = mpsc::channel();
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            for () in asked {
                let mut line = String::new();
                let read = io::stdin().lock().take(4096).read_line(&mut line);
                if send.send(read.map(|_| line)).is_err() {
                    return;
                }
            }
        });
        Self {
            ask,
            lines,
            waiting: false,
        }
    }

    /// Drops a late answer to an earlier question.
    fn forget(&mut self) {
        if self.lines.try_recv().is_ok() {
            self.waiting = false;
        }
    }

    fn next(&mut self, wait: Duration) -> Result<Option<String>> {
        if !self.waiting {
            self.ask.send(()).context("could not read the answer")?;
            self.waiting = true;
        }
        match self.lines.recv_timeout(wait) {
            Ok(line) => {
                self.waiting = false;
                let line = line.context("could not read the answer")?;
                if line.is_empty() {
                    bail!("there was no answer");
                }
                Ok(Some(line.trim().to_owned()))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("could not read the answer"),
        }
    }
}

struct Question<'a> {
    title: String,
    text: String,
    details: &'a str,
    yes: &'a str,
    no: &'a str,
}

impl Screen {
    fn open(out: &mut impl Write, no_browser: bool) -> Result<Self> {
        if no_browser || !has_screen() {
            return Ok(Self::Terminal(Lines::new()));
        }
        let page = Page::new()?;
        if !open_browser(page.link()) {
            return Ok(Self::Terminal(Lines::new()));
        }
        writeln!(
            out,
            "Go on in your browser. If no page opened, open this link:\n  {}\n",
            page.link()
        )?;
        out.flush()?;
        Ok(Self::Page(page))
    }

    fn busy(&self, title: &str, text: &str, percent: Option<u64>) {
        if let Self::Page(page) = self {
            let view = json!({
                "view": "busy", "title": title, "text": clean(text), "percent": percent,
            });
            page.show(view);
        }
    }

    fn end(&self, title: &str, text: &str, details: &str) {
        if let Self::Page(page) = self {
            let view = json!({
                "view": "end", "title": title, "text": clean(text), "details": details,
            });
            page.show(view);
            page.close();
        }
    }

    /// Shows how the other computer finds this one.
    fn show_code(&self, out: &mut impl Write, code: &Code) -> Result<()> {
        let modules = modules(&code.qr_text())?;
        writeln!(
            out,
            "\nOn the other laptop, in the same Wi-Fi, run:\n  {APP_NAME} receive\n"
        )?;
        if io::stdout().is_terminal() {
            writeln!(out, "Then point its camera at this:\n")?;
            draw(out, &modules)?;
            writeln!(out)?;
        }
        writeln!(
            out,
            "Without a camera, type this there:\n  {}",
            code.typed()
        )?;
        writeln!(
            out,
            "\nIf this computer asks whether {APP_NAME} may accept connections, allow it.\n\
             Waiting for the other laptop. Press Ctrl-C to stop."
        )?;
        out.flush()?;
        if let Self::Page(page) = self {
            let rows: Vec<Value> = modules
                .iter()
                .map(|row| {
                    let row = row.iter().map(|dark| if *dark { '1' } else { '0' });
                    Value::from(row.collect::<String>())
                })
                .collect();
            page.show(json!({
                "view": "show",
                "title": "Scan this with the other laptop",
                "text": format!(
                    "Run \"{APP_NAME} receive\" there, and point its camera at this screen. Both \
                     laptops have to be in the same Wi-Fi.\nIf this computer asks whether \
                     {APP_NAME} may accept connections, allow it."
                ),
                "modules": rows,
                "typed": code.typed(),
            }));
        }
        Ok(())
    }

    /// Gets the code from the camera or the keyboard.
    fn read_code(&mut self, out: &mut impl Write) -> Result<Code> {
        match self {
            Self::Page(page) => {
                page.show(json!({
                    "view": "scan",
                    "title": "Point this camera at the other laptop",
                    "text": format!(
                        "Run \"{APP_NAME} send\" there first. It shows a QR code. The picture stays \
                         on this computer."
                    ),
                }));
                loop {
                    if let Some(Input::Code(code)) = page.input(TICK)? {
                        return Ok(code);
                    }
                }
            }
            Self::Terminal(lines) => loop {
                writeln!(
                    out,
                    "Run \"{APP_NAME} send\" on the other laptop, and type the code that it shows:"
                )?;
                out.flush()?;
                let line = loop {
                    if let Some(line) = lines.next(TICK)? {
                        break line;
                    }
                };
                match line.parse() {
                    Ok(code) => return Ok(code),
                    Err(e) if io::stdin().is_terminal() => {
                        writeln!(out, "{}", sentence(&Error::to_string(&e)))?;
                    }
                    Err(e) => return Err(e.into()),
                }
            },
        }
    }

    fn ask(&mut self, out: &mut impl Write, question: &Question<'_>) -> Result<()> {
        match self {
            Self::Page(page) => {
                page.forget_inputs();
                page.show(json!({
                    "view": "ask",
                    "title": clean(&question.title),
                    "text": clean(&question.text),
                    "details": question.details,
                    "yes": question.yes,
                    "no": question.no,
                }));
                writeln!(out, "Answer in the browser.")?;
            }
            Self::Terminal(lines) => {
                lines.forget();
                if !io::stdin().is_terminal() {
                    bail!("this needs an answer in a terminal. Add --yes to run it from a script");
                }
                write!(out, "\n{} [y/N] ", clean(&question.title))?;
            }
        }
        out.flush()?;
        Ok(())
    }

    fn answer(&mut self, wait: Duration) -> Result<Option<bool>> {
        Ok(match self {
            Self::Page(page) => match page.input(wait)? {
                Some(Input::Answer(answer)) => Some(answer),
                _ => None,
            },
            Self::Terminal(lines) => lines
                .next(wait)?
                .map(|l| l.eq_ignore_ascii_case("y") || l.eq_ignore_ascii_case("yes")),
        })
    }
}

fn modules(text: &str) -> Result<Vec<Vec<bool>>> {
    let level = qrcode::EcLevel::M;
    let code = qrcode::QrCode::with_error_correction_level(text, level)
        .context("could not make the QR code")?;
    let colors = code.to_colors();
    let rows = colors.chunks(code.width());
    Ok(rows
        .map(|row| row.iter().map(|c| *c == qrcode::Color::Dark).collect())
        .collect())
}

/// Draws a QR code with two dots per letter.
fn draw(out: &mut impl Write, modules: &[Vec<bool>]) -> io::Result<()> {
    const QUIET: usize = 3;
    // The old console of Windows shows color codes as text. It is dark, so
    // there the light dots are drawn.
    let colors = !cfg!(windows) || std::env::var_os("WT_SESSION").is_some();
    let size = modules.len() + QUIET * 2;
    let is_dark = |x: usize, y: usize| {
        let (Some(x), Some(y)) = (x.checked_sub(QUIET), y.checked_sub(QUIET)) else {
            return false;
        };
        modules.get(y).and_then(|r| r.get(x)).copied() == Some(true)
    };
    for y in (0..size).step_by(2) {
        let line: String = (0..size)
            .map(
                |x| match (is_dark(x, y) == colors, is_dark(x, y + 1) == colors) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                },
            )
            .collect();
        if colors {
            writeln!(out, "  \x1b[38;5;16;48;5;231m{line}\x1b[0m")?;
        } else {
            writeln!(out, "  {line}")?;
        }
    }
    Ok(())
}

/// The name that the other person sees for this computer.
fn own_name() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// Shows errors in the browser too.
fn finish(screen: &Screen, result: Result<ExitCode>) -> Result<ExitCode> {
    if let Err(e) = &result {
        screen.end("That did not work", &sentence(&format!("{e:#}")), "");
    }
    result
}

/// The person at the computer that sends.
struct Sending<'a, W> {
    out: &'a mut W,
    screen: &'a mut Screen,
    code: Code,
    project: String,
    details: String,
    yes: bool,
    asked: bool,
    percent: u64,
    /// What went wrong with the screen. Ends everything with a no.
    problem: Option<anyhow::Error>,
}

impl<W: Write> Sending<'_, W> {
    fn try_event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Waiting => self.screen.show_code(self.out, &self.code)?,
            Event::Lost => {
                self.asked = false;
                writeln!(
                    self.out,
                    "\nThe connection ended. The same code still works, so try again."
                )?;
                self.screen.show_code(self.out, &self.code)?;
            }
            Event::Deciding => {
                writeln!(self.out, "Now agree on the other laptop.")?;
                self.screen.busy(
                    "Now agree on the other laptop",
                    "It shows what will be put there.",
                    None,
                );
            }
            Event::Sending { done, total } => {
                let percent = (done * 100).checked_div(total).unwrap_or(100);
                if done <= total && percent != self.percent {
                    self.percent = percent;
                    let text = format!("{} of {}", size(done), size(total));
                    self.screen.busy("Sending…", &text, Some(percent));
                    if percent == 100 {
                        writeln!(self.out, "Sent {}.", size(total))?;
                    }
                }
            }
        }
        self.out.flush()?;
        Ok(())
    }

    fn try_allow(&mut self, name: &str, wait: Duration) -> Result<Option<bool>> {
        let name = clean(name).replace('\n', " ");
        if !self.asked {
            self.asked = true;
            self.percent = 0;
            writeln!(self.out, "\n{name} has the code.")?;
            if !self.yes {
                let question = Question {
                    title: format!("Send {} to {name}?", self.project),
                    text: "Only agree if this is your other laptop.".into(),
                    details: &self.details,
                    yes: "Send",
                    no: "Do not send",
                };
                self.screen.ask(self.out, &question)?;
            }
        }
        if self.yes {
            return Ok(Some(true));
        }
        self.screen.answer(wait)
    }
}

impl<W: Write> Host for Sending<'_, W> {
    fn event(&mut self, event: Event) {
        if let Err(e) = self.try_event(event) {
            self.problem.get_or_insert(e);
        }
    }

    fn allow(&mut self, name: &str, wait: Duration) -> Option<bool> {
        if self.problem.is_some() {
            return Some(false);
        }
        self.try_allow(name, wait).unwrap_or_else(|e| {
            self.problem = Some(e);
            Some(false)
        })
    }
}

pub fn send(
    out: &mut impl Write,
    select: SelectArguments,
    yes: bool,
    no_browser: bool,
) -> Result<ExitCode> {
    // Before the slow work.
    let addresses = local_addresses()?;
    let plan = pack::plan(&select.into_options()?)?;
    output::plan(out, &plan)?;
    writeln!(out)?;
    let mut screen = Screen::open(out, no_browser)?;
    let result = (|| {
        writeln!(out, "Getting it ready to send...")?;
        out.flush()?;
        screen.busy("Getting it ready…", "Nothing is sent yet.", None);
        let package = Package::new(&plan, &StateDir::from_env()?)?;
        let mut offer = package.offer(&addresses)?;
        let mut details = Vec::new();
        output::plan(&mut details, &plan)?;
        let mut host = Sending {
            code: offer.code().clone(),
            project: clean(&plan.report.project.name),
            details: String::from_utf8_lossy(&details).into_owned(),
            out,
            screen: &mut screen,
            yes,
            asked: false,
            percent: 0,
            problem: None,
        };
        let outcome = offer.serve(&mut host)?;
        if let Some(problem) = host.problem {
            return Err(problem);
        }
        let (title, text, code) = match outcome {
            Outcome::Sent => (
                "Sent",
                "The other laptop has everything now.",
                ExitCode::SUCCESS,
            ),
            Outcome::NothingNew => (
                "Nothing to send",
                "The other laptop has everything already.",
                ExitCode::SUCCESS,
            ),
            Outcome::Declined => (
                "Nothing was sent",
                "The answer on the other laptop was no.",
                ExitCode::FAILURE,
            ),
            Outcome::NotAllowed => (
                "Nothing was sent",
                "The code does not work any more.",
                ExitCode::FAILURE,
            ),
        };
        writeln!(out, "\n{title}. {text}")?;
        screen.end(title, text, "");
        Ok(code)
    })();
    finish(&screen, result)
}

/// The folder for a project when none was given: the current one if it is a
/// project itself, or else a folder with the name of the project in it.
fn usual_target(manifest: &Manifest) -> Result<PathBuf> {
    let here = std::env::current_dir().context("could not find the current folder")?;
    if here.join(".git").exists() {
        return Ok(here);
    }
    let name = &manifest.source.project_name;
    // The name comes from the other computer. A hidden folder could be one that
    // programs read their settings from.
    if entry_path::check(name).is_err() || name.contains('/') || name.starts_with('.') {
        bail!("the name of the project cannot be used here. Say where it should go, with --to");
    }
    Ok(here.join(name))
}

/// Does slow work while the other computer hears that this one is still there.
fn meanwhile<T: Send>(incoming: &mut Incoming, work: impl FnOnce() -> T + Send) -> Result<T> {
    thread::scope(|scope| {
        let (done, result) = mpsc::channel();
        scope.spawn(move || {
            // Nobody waits any more after a lost connection.
            let _ = done.send(work());
        });
        loop {
            match result.recv_timeout(TICK) {
                Ok(result) => return Ok(result),
                Err(RecvTimeoutError::Timeout) => incoming.stay()?,
                Err(RecvTimeoutError::Disconnected) => return Err(anyhow!("it stopped")),
            }
        }
    })
}

fn fetch(
    out: &mut impl Write,
    screen: &Screen,
    incoming: Incoming,
    state: &StateDir,
) -> Result<Bundle> {
    writeln!(out, "Copying...")?;
    out.flush()?;
    screen.busy("Copying…", "Keep both laptops open.", None);
    let mut shown = 0;
    let bundle = incoming.fetch(state, &mut |done, total| {
        let percent = (done * 100).checked_div(total).unwrap_or(100);
        if percent != shown {
            shown = percent;
            let text = format!("{} of {}", size(done), size(total));
            screen.busy("Copying…", &text, Some(percent));
            if percent == 100 {
                let _ = writeln!(out, "Copied {}. Checking it...", size(total));
                let _ = out.flush();
                screen.busy(
                    "Checking…",
                    "The other laptop is not needed any more.",
                    None,
                );
            }
        }
        true
    });
    Ok(bundle?)
}

pub fn receive(
    out: &mut impl Write,
    to: Option<PathBuf>,
    place: PlaceArguments,
    yes: bool,
    no_browser: bool,
) -> Result<ExitCode> {
    let mut screen = Screen::open(out, no_browser)?;
    let result = receive_with(out, &mut screen, to, &place, yes);
    finish(&screen, result)
}

fn receive_with(
    out: &mut impl Write,
    screen: &mut Screen,
    to: Option<PathBuf>,
    place: &PlaceArguments,
    yes: bool,
) -> Result<ExitCode> {
    let state = StateDir::from_env()?;
    let code = screen.read_code(out)?;
    let name = own_name();
    writeln!(out, "Connecting. Press Send on the other laptop.")?;
    out.flush()?;
    screen.busy(
        "Now press Send on the other laptop",
        &format!("This laptop is called {name} there."),
        None,
    );
    let mut incoming = Incoming::connect(&code, &name, place.limits())?;

    let target = match to {
        Some(to) => to,
        None => usual_target(incoming.manifest())?,
    };
    let options = place.options(&target, AgentRoots::from_env()?, state);
    screen.busy("Looking at what is here…", "", None);
    let list = Arc::clone(incoming.list());
    let early = meanwhile(&mut incoming, || unpack::plan_from_list(&list, &options))?;
    // With chats that are already here, only their contents show what to do. The
    // copy is encrypted, and it is gone when the answer is no.
    let (plan, mut source) = match early? {
        Some(plan) => (plan, Source::There(Box::new(incoming))),
        None => {
            let bundle = fetch(out, screen, incoming, &options.state)?;
            (
                unpack::plan(&bundle, &options)?,
                Source::Here(Box::new(bundle)),
            )
        }
    };

    let mut details = Vec::new();
    output::unpack_plan(&mut details, list.manifest(), &plan)?;
    out.write_all(b"\n")?;
    out.write_all(&details)?;
    let setup = plan.setup.as_ref().filter(|s| !s.is_empty());
    if plan.is_empty() && setup.is_none() {
        source.nothing_new();
        writeln!(out, "\nThere is nothing to change.")?;
        screen.end(
            "Nothing to change",
            "This laptop has everything already.",
            "",
        );
        return Ok(ExitCode::SUCCESS);
    }
    if !yes && !agree(out, screen, &mut source, list.manifest(), &plan, &details)? {
        source.decline();
        writeln!(out, "Nothing was changed.")?;
        screen.end("Nothing was changed", "You can close this page.", "");
        return Ok(ExitCode::SUCCESS);
    }

    let (code, id) = if plan.is_empty() {
        source.nothing_new();
        let code = match setup {
            Some(setup) => {
                show_setup(screen);
                set_up(out, setup, &plan.missing_programs, &options.state)?
            }
            None => ExitCode::SUCCESS,
        };
        (code, None)
    } else {
        let bundle = match source {
            Source::Here(bundle) => *bundle,
            Source::There(incoming) => fetch(out, screen, *incoming, &options.state)?,
        };
        screen.busy("Putting everything in place…", "", None);
        let (code, id) = put_in_place(out, &bundle, &plan, &options.state, || show_setup(screen))?;
        output::unpacked(out, &plan, &id, false)?;
        (code, Some(id))
    };

    let mut next = Vec::new();
    if let Some(setup) = &plan.setup {
        output::missing(&mut next, &plan.missing_programs)?;
        output::how_to_start(&mut next, setup)?;
    }
    if let Some(id) = &id {
        output::unpacked(&mut next, &plan, id, false)?;
    }
    let next = String::from_utf8_lossy(&next);
    if code == ExitCode::SUCCESS {
        screen.end("Done", "The project is on this laptop.", next.trim());
    } else {
        let text = format!(
            "The project is on this laptop, but not everything could be installed. The terminal \
             says why. Run \"{APP_NAME} setup\" in the project to try again."
        );
        screen.end("Almost done", &text, next.trim());
    }
    Ok(code)
}

fn show_setup(screen: &Screen) {
    let text = "This can take a few minutes. The terminal shows the details.";
    screen.busy("Getting it ready to run…", text, None);
}

/// Where the contents are while the person decides.
enum Source {
    There(Box<Incoming>),
    Here(Box<Bundle>),
}

impl Source {
    fn decline(self) {
        if let Self::There(incoming) = self {
            incoming.decline();
        }
    }

    fn nothing_new(self) {
        if let Self::There(incoming) = self {
            incoming.nothing_new();
        }
    }
}

fn agree(
    out: &mut impl Write,
    screen: &mut Screen,
    source: &mut Source,
    manifest: &Manifest,
    plan: &UnpackPlan,
    details: &[u8],
) -> Result<bool> {
    let name = clean(&manifest.source.project_name).replace('\n', " ");
    let verb = if plan.creates_target { "Put" } else { "Update" };
    screen.ask(
        out,
        &Question {
            title: format!("{verb} {name} on this laptop?"),
            text: format!("Folder: {}", plan.target.display()),
            details: String::from_utf8_lossy(details).trim(),
            yes: "Agree",
            no: "No",
        },
    )?;
    loop {
        if let Some(answer) = screen.answer(TICK)? {
            return Ok(answer);
        }
        if let Source::There(incoming) = source {
            incoming.stay()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_answer_does_not_count_for_the_next_question() {
        let (ask, _asked) = mpsc::channel();
        let (send, lines) = mpsc::channel();
        let mut lines = Lines {
            ask,
            lines,
            waiting: false,
        };
        assert!(lines.next(Duration::ZERO).unwrap().is_none());
        // The other computer went away, and then the answer came.
        send.send(Ok("y\n".into())).unwrap();
        lines.forget();
        assert!(lines.next(Duration::ZERO).unwrap().is_none());
        send.send(Ok(" n \n".into())).unwrap();
        assert_eq!(lines.next(Duration::ZERO).unwrap().unwrap(), "n");
        // The end of the input is not an answer.
        send.send(Ok(String::new())).unwrap();
        assert!(lines.next(Duration::ZERO).is_err());
    }
}
