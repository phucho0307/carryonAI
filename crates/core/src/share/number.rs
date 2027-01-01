//! The number that a person reads on one screen and types on the other.
//!
//! It is too short to encrypt with. So both computers use it in OPAQUE (RFC
//! 9807), a method made for this: someone who listens learns nothing that they
//! could try numbers on, and someone who takes part can try one number each
//! time. Here it is used as if the sender were a website, with the number as the
//! password of its only visitor.

use std::str::FromStr;

use opaque_ke::errors::ProtocolError;
use opaque_ke::ksf::Identity;
use opaque_ke::{
    CipherSuite, ClientLogin, ClientLoginFinishParameters, ClientRegistration,
    ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
    CredentialResponse, Identifiers, Ristretto255, ServerLogin, ServerLoginParameters,
    ServerRegistration, ServerSetup, TripleDh,
};
use rand_core::OsRng;
use sha2_10::Sha512;

use crate::hash::hex;
use crate::{Error, Result};

const DIGITS: usize = 6;
const COUNT: u32 = 1_000_000;

/// Only the screen of the sender shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Number(String);

impl std::fmt::Debug for Number {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Number(hidden)")
    }
}

impl Number {
    pub(super) fn random() -> Result<Self> {
        // Every number is equally likely, so the ones above the last multiple
        // do not count.
        const LIMIT: u32 = u32::MAX / COUNT * COUNT;
        loop {
            let mut bytes = [0; 4];
            getrandom::fill(&mut bytes).map_err(|_| Error::NoRandomness)?;
            let value = u32::from_be_bytes(bytes);
            if value < LIMIT {
                return Ok(Self(format!("{:0DIGITS$}", value % COUNT)));
            }
        }
    }

    /// In two groups, so that it is easy to read.
    pub fn shown(&self) -> String {
        let (first, second) = self.0.split_at(DIGITS / 2);
        format!("{first} {second}")
    }
}

impl FromStr for Number {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        // Longer than every way to type it.
        if text.len() > 100 {
            return Err(Error::InvalidNumber);
        }
        let digits: String = text
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        if digits.len() != DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::InvalidNumber);
        }
        Ok(Self(digits))
    }
}

struct Suite;

/// The usual choice of RFC 9807, apart from the slow function for passwords.
/// That one protects people whose password is stolen from a website. Here the
/// number is next to everything that could be stolen, and is used once.
impl CipherSuite for Suite {
    type OprfCs = Ristretto255;
    type KeyExchange = TripleDh<Ristretto255, Sha512>;
    type Ksf = Identity;
}

/// The name of the only visitor.
const VISITOR: &[u8] = b"carryon receiver";
const SENDER: &[u8] = b"carryon sender";

/// Who takes part. It is not a secret.
fn names() -> Identifiers<'static> {
    Identifiers {
        client: Some(VISITOR),
        server: Some(SENDER),
    }
}

/// What the sender checks numbers with.
pub(super) struct Lock {
    setup: ServerSetup<Suite>,
    entry: ServerRegistration<Suite>,
}

impl Lock {
    pub(super) fn new(number: &Number) -> Result<Self> {
        // Nothing of this leaves the computer. It plays both sides.
        let make = || -> Result<Self, ProtocolError> {
            let password = number.0.as_bytes();
            let setup = ServerSetup::new(&mut OsRng);
            let visitor = ClientRegistration::<Suite>::start(&mut OsRng, password)?;
            let answer = ServerRegistration::start(&setup, visitor.message, VISITOR)?;
            let parameters = ClientRegistrationFinishParameters::new(names(), None);
            let done = visitor
                .state
                .finish(&mut OsRng, password, answer.message, parameters)?;
            let entry = ServerRegistration::finish(done.message);
            Ok(Self { setup, entry })
        };
        make().map_err(|_| Error::Encryption)
    }

    /// Answers a visitor. **With this, the visitor can check one number**, also
    /// without ever coming back, so it has to count.
    ///
    /// `connection` has to be the same on both sides and only there. Otherwise
    /// someone in the middle could pass everything on, and then use the two
    /// connections.
    pub(super) fn answer(&self, start: &str, connection: &[u8; 32]) -> Result<(Visit, String)> {
        let start = unhex(start).ok_or(Error::ConnectionLost)?;
        let start = CredentialRequest::deserialize(&start).map_err(|_| Error::ConnectionLost)?;
        let answer = ServerLogin::start(
            &mut OsRng,
            &self.setup,
            Some(self.entry.clone()),
            start,
            VISITOR,
            sender_parameters(connection),
        );
        let answer = answer.map_err(|_| Error::ConnectionLost)?;
        let visit = Visit {
            state: answer.state,
            connection: *connection,
        };
        Ok((visit, hex(&answer.message.serialize())))
    }
}

fn sender_parameters(connection: &[u8; 32]) -> ServerLoginParameters<'_, 'static> {
    ServerLoginParameters {
        context: Some(connection),
        identifiers: names(),
    }
}

/// A visitor who has not shown the number yet.
pub(super) struct Visit {
    state: ServerLogin<Suite>,
    connection: [u8; 32],
}

impl Visit {
    /// Whether the visitor has the number, in this connection.
    pub(super) fn accept(self, proof: &str) -> bool {
        let proof = unhex(proof).and_then(|p| CredentialFinalization::deserialize(&p).ok());
        proof.is_some_and(|proof| {
            let parameters = sender_parameters(&self.connection);
            self.state.finish(proof, parameters).is_ok()
        })
    }
}

/// The number on the side where it was typed.
pub(super) struct Key<'a> {
    number: &'a Number,
    state: ClientLogin<Suite>,
}

impl<'a> Key<'a> {
    /// Also returns what the sender needs. It says nothing about the number.
    pub(super) fn start(number: &'a Number) -> Result<(Self, String)> {
        let start = ClientLogin::<Suite>::start(&mut OsRng, number.0.as_bytes());
        let start = start.map_err(|_| Error::Encryption)?;
        let state = start.state;
        Ok((Self { number, state }, hex(&start.message.serialize())))
    }

    /// Checks that the sender has the same number, in this connection. Returns
    /// what shows the sender that this side has it too.
    pub(super) fn finish(self, answer: &str, connection: &[u8; 32]) -> Result<String> {
        let answer = unhex(answer).ok_or(Error::ConnectionLost)?;
        let answer = CredentialResponse::deserialize(&answer).map_err(|_| Error::ConnectionLost)?;
        let parameters = ClientLoginFinishParameters::new(Some(connection), names(), None);
        let password = self.number.0.as_bytes();
        let done = self.state.finish(&mut OsRng, password, answer, parameters);
        let done = done.map_err(|_| Error::WrongNumber)?;
        Ok(hex(&done.message.serialize()))
    }
}

pub(super) fn unhex(text: &str) -> Option<Vec<u8>> {
    let digits = text.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    let value = |c: u8| {
        char::from(c)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let (pairs, _) = digits.as_chunks::<2>();
    pairs
        .iter()
        .map(|[high, low]| Some(value(*high)? << 4 | value(*low)?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_shows() {
        for _ in 0..100 {
            let number = Number::random().unwrap();
            let shown = number.shown();
            assert_eq!(shown.len(), 7);
            assert_eq!(shown.parse::<Number>().unwrap(), number);
            assert!(!format!("{number:?}").contains(&shown[..3]));
        }
        let number: Number = "007042".parse().unwrap();
        assert_eq!(number.shown(), "007 042");
        for same in ["007-042", " 0 0 7 0 4 2 \n"] {
            assert_eq!(same.parse::<Number>().unwrap(), number);
        }
        let long = "1".repeat(1000);
        for bad in [
            "",
            "12345",
            "1234567",
            "12345a",
            "+12345",
            "１２３４５６",
            &long,
        ] {
            assert!(
                matches!(bad.parse::<Number>(), Err(Error::InvalidNumber)),
                "{bad}"
            );
        }
    }

    fn number(text: &str) -> Number {
        text.parse().unwrap()
    }

    /// Whether both sides accept each other.
    fn meet(numbers: [&str; 2], connections: [[u8; 32]; 2]) -> bool {
        let lock = Lock::new(&number(numbers[0])).unwrap();
        let typed = number(numbers[1]);
        let (key, start) = Key::start(&typed).unwrap();
        let (visit, answer) = lock.answer(&start, &connections[0]).unwrap();
        match key.finish(&answer, &connections[1]) {
            Ok(proof) => {
                assert!(visit.accept(&proof));
                true
            }
            Err(Error::WrongNumber) => false,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn only_the_same_number_in_the_same_connection_works() {
        let (here, there) = ([1; 32], [2; 32]);
        assert!(meet(["123456", "123456"], [here, here]));
        assert!(!meet(["123456", "123457"], [here, here]));
        // Someone in the middle has two connections.
        assert!(!meet(["123456", "123456"], [here, there]));
    }

    #[test]
    fn what_was_said_cannot_be_used_again_or_sent_back() {
        let number = number("123456");
        let here = [1; 32];
        let lock = Lock::new(&number).unwrap();
        // Different every time, so it says nothing about the number.
        let (key, start) = Key::start(&number).unwrap();
        assert_ne!(start, Key::start(&number).unwrap().1);

        let (visit, answer) = lock.answer(&start, &here).unwrap();
        let proof = key.finish(&answer, &here).unwrap();
        // The same words again get another answer, which the old proof does not
        // fit.
        let (again, other) = lock.answer(&start, &here).unwrap();
        assert_ne!(answer, other);
        assert!(!again.accept(&proof));
        assert!(visit.accept(&proof));
        // Another sender with the same number is not the same one.
        let other = Lock::new(&number).unwrap();
        assert!(!other.answer(&start, &here).unwrap().0.accept(&proof));

        let bad = [
            "",
            "4",
            "zz",
            "é",
            "42",
            &"00".repeat(96),
            &"ff".repeat(320),
        ];
        for bad in bad.into_iter().chain([&*start]) {
            assert!(lock.answer(bad, &here).is_err() || bad == start, "{bad}");
            let (key, start) = Key::start(&number).unwrap();
            assert!(key.finish(bad, &here).is_err(), "{bad}");
            let (visit, _) = lock.answer(&start, &here).unwrap();
            assert!(!visit.accept(bad), "{bad}");
        }
    }
}
