use age::secrecy::{ExposeSecret, SecretString};

use crate::{Error, Result};

/// The English BIP 39 list: 2048 short words, all different in their first
/// four letters.
const WORDS: &str = include_str!("../assets/bip39-english.txt");
/// 8 words of 11 bits give 88 bits, on top of a slow key derivation.
const GENERATED_WORDS: usize = 8;

/// The secret that protects a bundle. Its `Debug` output hides the text.
#[derive(Debug, Clone)]
pub struct Passphrase(SecretString);

impl Passphrase {
    pub const MIN_CHARACTERS: usize = 12;

    pub fn generate() -> Result<Self> {
        let words: Vec<&str> = WORDS.lines().collect();
        let mut random = [0u8; GENERATED_WORDS * 2];
        getrandom::fill(&mut random).map_err(|_| Error::NoRandomness)?;
        let chosen: Vec<&str> = random
            .as_chunks::<2>()
            .0
            .iter()
            // 2048 divides 65536, so every word is equally likely.
            .map(|b| words[usize::from(u16::from_le_bytes(*b)) % words.len()])
            .collect();
        Ok(Self(chosen.join("-").into()))
    }

    /// Accepts a passphrase that a person chose.
    pub fn from_user(text: String) -> Result<Self> {
        let text = SecretString::from(text);
        if text.expose_secret().chars().count() < Self::MIN_CHARACTERS {
            return Err(Error::PassphraseTooShort(Self::MIN_CHARACTERS));
        }
        Ok(Self(text))
    }

    /// The text itself, to show it once to the user.
    pub fn reveal(&self) -> &str {
        self.0.expose_secret()
    }

    pub(crate) fn secret(&self) -> SecretString {
        self.0.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_different_strong_passphrases() {
        let words: std::collections::HashSet<&str> = WORDS.lines().collect();
        assert_eq!(words.len(), 2048);
        let a = Passphrase::generate().unwrap();
        let b = Passphrase::generate().unwrap();
        assert_ne!(a.reveal(), b.reveal());
        assert_eq!(a.reveal().split('-').count(), GENERATED_WORDS);
        assert!(a.reveal().split('-').all(|w| words.contains(w)));
        assert!(!format!("{a:?}").contains(a.reveal()));
    }

    #[test]
    fn checks_the_length_in_characters() {
        assert!(Passphrase::from_user("éééééé".into()).is_err());
        assert!(Passphrase::from_user("12345678901".into()).is_err());
        assert!(Passphrase::from_user("123456789012".into()).is_ok());
    }
}
