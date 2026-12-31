use std::fmt::Write;
use std::net::Ipv4Addr;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use crate::hash::hex;
use crate::{Error, Result};

const VERSION: u8 = 1;
/// So that a camera does not mistake another QR code for this one.
const PREFIX: &str = "CARRYON:";
pub const MAX_ADDRESSES: usize = 3;
/// Version, port, fingerprint, secret, and checksum.
const FIXED: usize = 1 + 2 + 16 + 16 + 1;
/// Without letters that look like a digit.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Where the other computer is, how to recognize it, and the secret that
/// everything is encrypted with. Only the screen of the sender shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    pub(super) addresses: Vec<Ipv4Addr>,
    pub(super) port: u16,
    /// The start of the SHA-256 of the sender's certificate.
    pub(super) fingerprint: [u8; 16],
    pub(super) secret: [u8; 16],
}

impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Code(hidden)")
    }
}

impl Code {
    /// The text for a QR code. It only has characters that make a small one.
    pub fn qr_text(&self) -> String {
        format!("{PREFIX}{}", self.letters())
    }

    /// The same for people, in groups of four.
    pub fn typed(&self) -> String {
        let letters = self.letters();
        let mut out = String::new();
        for (i, c) in letters.chars().enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push('-');
            }
            out.push(c);
        }
        out
    }

    fn letters(&self) -> String {
        let mut bytes = vec![VERSION];
        bytes.extend(self.port.to_be_bytes());
        bytes.extend(self.fingerprint);
        bytes.extend(self.secret);
        for address in &self.addresses {
            bytes.extend(address.octets());
        }
        bytes.push(checksum(&bytes));
        encode(&bytes)
    }

    /// Proves to the sender that the code was seen, without giving away the
    /// secret itself.
    pub(super) fn proof(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"carryon proof 1\0");
        hash.update(self.secret);
        hex(&hash.finalize())
    }
}

/// Only finds typing mistakes.
fn checksum(bytes: &[u8]) -> u8 {
    Sha256::digest(bytes)[0]
}

fn encode(bytes: &[u8]) -> String {
    let bits: String = bytes.iter().fold(String::new(), |mut bits, b| {
        // Writing to a string cannot fail.
        let _ = write!(bits, "{b:08b}");
        bits
    });
    bits.as_bytes()
        .chunks(5)
        .map(|c| {
            let value = c.iter().fold(0, |v, b| v * 2 + usize::from(b - b'0'));
            char::from(ALPHABET[value << (5 - c.len())])
        })
        .collect()
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut value, mut bits) = (0u32, 0);
    for c in text.bytes() {
        let c = match c.to_ascii_uppercase() {
            b'O' => b'0',
            b'I' | b'L' => b'1',
            c => c,
        };
        let digit = ALPHABET.iter().position(|a| *a == c)?;
        value = value << 5 | u32::try_from(digit).ok()?;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from(value >> bits).ok()?);
            value &= (1 << bits) - 1;
        }
    }
    // What is left over is only filling.
    (bits < 5 && value == 0).then_some(out)
}

impl FromStr for Code {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        // Longer than every real code.
        if text.len() > 1000 {
            return Err(Error::InvalidCode);
        }
        let text: String = text
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        let start = text.get(..PREFIX.len());
        let text = match start {
            Some(start) if start.eq_ignore_ascii_case(PREFIX) => &text[PREFIX.len()..],
            _ => &text,
        };
        let bytes = decode(text).ok_or(Error::InvalidCode)?;
        let Some((sum, rest)) = bytes.split_last() else {
            return Err(Error::InvalidCode);
        };
        if checksum(rest) != *sum {
            return Err(Error::InvalidCode);
        }
        match rest.first() {
            Some(&VERSION) => {}
            Some(version) if *version > VERSION => return Err(Error::NewerCode),
            _ => return Err(Error::InvalidCode),
        }
        let count = bytes.len().checked_sub(FIXED).ok_or(Error::InvalidCode)?;
        if count % 4 != 0 || !(1..=MAX_ADDRESSES).contains(&(count / 4)) {
            return Err(Error::InvalidCode);
        }
        let part = |from: usize| -> Result<[u8; 16]> {
            let part = rest.get(from..from + 16).and_then(|p| p.try_into().ok());
            part.ok_or(Error::InvalidCode)
        };
        Ok(Self {
            port: u16::from_be_bytes([rest[1], rest[2]]),
            fingerprint: part(3)?,
            secret: part(19)?,
            addresses: rest[35..]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|a| Ipv4Addr::from(*a))
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(addresses: usize) -> Code {
        Code {
            addresses: vec![Ipv4Addr::new(192, 168, 1, 23); addresses],
            port: 51234,
            fingerprint: *b"0123456789abcdef",
            secret: *b"fake secret text",
        }
    }

    #[test]
    fn survives_the_way_through_text() {
        for n in 1..=MAX_ADDRESSES {
            let code = code(n);
            for text in [
                code.qr_text(),
                code.typed(),
                code.typed().to_lowercase(),
                format!("  {}\n", code.typed().replace('-', " ")),
                code.typed().replace('0', "o").replace('1', "l"),
            ] {
                assert_eq!(text.parse::<Code>().unwrap(), code);
            }
            // The largest that still fits a small QR code.
            assert!(code.qr_text().len() <= 90);
        }
    }

    #[test]
    fn finds_mistakes() {
        let text = code(1).typed();
        for i in 0..text.len() {
            let mut wrong = text.clone().into_bytes();
            wrong[i] = if wrong[i] == b'7' { b'8' } else { b'7' };
            let wrong = String::from_utf8(wrong).unwrap();
            // One in 256 mistakes is not found, but none of these.
            let result = wrong.parse::<Code>();
            assert!(result.is_err(), "{i}");
        }
        for text in ["", "-", "CARRYON:", "hello", "é", "https://example.com/"] {
            assert!(matches!(text.parse::<Code>(), Err(Error::InvalidCode)));
        }
        assert!(code(0).qr_text().parse::<Code>().is_err());
        assert!(code(MAX_ADDRESSES + 1).qr_text().parse::<Code>().is_err());
        assert!("7".repeat(5000).parse::<Code>().is_err());
    }

    #[test]
    fn keeps_the_secret() {
        let code = code(1);
        assert_eq!(format!("{code:?}"), "Code(hidden)");
        assert!(!code.proof().contains(&hex(&code.secret)));
        assert_ne!(code.proof(), hex(&Sha256::digest(code.secret)));
    }
}
