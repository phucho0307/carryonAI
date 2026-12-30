use std::io::{self, BufRead, Read};

/// A longer line is handled in pieces, so that a hostile file cannot use up
/// the memory.
const MAX_LINE: u64 = 256 * 1024 * 1024;

/// Calls `f` with each line including its line ending, and whether it is a
/// whole line. Joining all the pieces gives the file back unchanged.
pub(crate) fn read_lines(
    mut reader: impl BufRead,
    mut f: impl FnMut(&[u8], bool) -> io::Result<()>,
) -> io::Result<()> {
    let mut line = Vec::new();
    let mut inside = false;
    loop {
        line.clear();
        let read = (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        let cut = read as u64 == MAX_LINE && line.last() != Some(&b'\n');
        f(&line, !cut && !inside)?;
        inside = cut;
    }
}

/// Splits off the line ending.
pub(crate) fn split_ending(line: &[u8]) -> (&[u8], &[u8]) {
    let text = line.strip_suffix(b"\n").unwrap_or(line);
    let text = text.strip_suffix(b"\r").unwrap_or(text);
    line.split_at(text.len())
}

/// Calls `f` with the text of each line. Pieces of an oversized line are given
/// as they are, and are not valid JSON.
pub(crate) fn for_each_line(reader: impl BufRead, mut f: impl FnMut(&[u8])) -> io::Result<()> {
    read_lines(reader, |line, _| {
        f(split_ending(line).0);
        Ok(())
    })
}

/// Whether the line is valid JSON of any shape.
pub(crate) fn is_json(line: &[u8]) -> bool {
    serde_json::from_slice::<serde::de::IgnoredAny>(line).is_ok()
}
