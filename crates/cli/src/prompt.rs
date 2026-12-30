use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use carryon_core::Error;
use carryon_core::passphrase::Passphrase;

use crate::output::clean;

/// Asks before anything is written. Only a clear yes counts.
pub fn confirm(out: &mut impl Write, path: &Path) -> Result<bool> {
    if !io::stdin().is_terminal() {
        bail!("this needs an answer in a terminal. Add --yes to run it from a script");
    }
    write!(out, "\nCreate {}? [y/N] ", clean(&path.to_string_lossy()))?;
    out.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let answer = answer.trim();
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

/// Returns the passphrase and whether it was generated.
pub fn choose_passphrase(out: &mut impl Write) -> Result<(Passphrase, bool)> {
    writeln!(
        out,
        "\nPress Enter to get a strong passphrase, or type your own with at least {} characters.",
        Passphrase::MIN_CHARACTERS
    )?;
    out.flush()?;
    loop {
        let text = ask("Passphrase: ")?;
        if text.is_empty() {
            return Ok((Passphrase::generate()?, true));
        }
        let passphrase = match Passphrase::from_user(text) {
            Ok(passphrase) => passphrase,
            Err(e) => {
                writeln!(out, "{e}.")?;
                continue;
            }
        };
        if ask("Type it again: ")? == passphrase.reveal() {
            return Ok((passphrase, false));
        }
        writeln!(out, "They are not the same. Try again.")?;
    }
}

/// Asks for the passphrase of an existing file, up to three times.
pub fn open_with_passphrase<T>(
    out: &mut impl Write,
    open: impl Fn(Passphrase) -> carryon_core::Result<T>,
) -> Result<T> {
    let mut left = 3;
    loop {
        left -= 1;
        let result = Passphrase::from_user(ask("Passphrase: ")?).and_then(&open);
        match result {
            Err(Error::WrongPassphrase | Error::PassphraseTooShort(_)) if left > 0 => {
                writeln!(out, "That is not the passphrase of this file. Try again.")?;
            }
            Err(Error::PassphraseTooShort(_)) => return Err(Error::WrongPassphrase.into()),
            result => return Ok(result?),
        }
    }
}

fn ask(question: &str) -> Result<String> {
    rpassword::prompt_password(question).context("could not read the passphrase")
}

pub fn passphrase_from_stdin() -> Result<Passphrase> {
    let mut line = String::new();
    io::stdin()
        .lock()
        .take(64 * 1024)
        .read_line(&mut line)
        .context("could not read the passphrase")?;
    let text = line.trim_end_matches(['\n', '\r']).to_owned();
    Ok(Passphrase::from_user(text)?)
}
