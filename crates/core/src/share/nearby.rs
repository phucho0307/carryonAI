//! Finds the computer that sends. The receiver asks its local network, and only
//! a computer where `carryon send` runs answers. Neither the question nor the
//! answer says anything about the project, the number, or the people.
//!
//! Anyone in the network can answer, so an answer only says where to try.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use super::{interfaces, is_near, is_virtual};
use crate::{Error, Result};

/// More than one, for computers on which several people send.
const PORTS: [u16; 3] = [47_815, 47_816, 47_817];
const QUESTION: &[u8; 8] = b"carryon?";
const ANSWER: &[u8; 8] = b"carryon!";
const VERSION: u8 = 2;
/// The question is never shorter than the answer. Otherwise someone could use
/// this to send more data to others than they have themselves.
const QUESTION_LENGTH: usize = 32;
const ANSWER_LENGTH: usize = 8 + 1 + 8 + 8 + 2;
const AGAIN: Duration = Duration::from_millis(400);
/// How long to wait for more answers after the first one.
const GRACE: Duration = Duration::from_millis(600);
/// More questions than this at once get no answer.
const MAX_QUESTIONS: usize = 32;
/// More senders than this are not one person's laptops.
const MAX_FOUND: usize = 8;

/// A computer where `carryon send` seems to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Nearby {
    id: [u8; 8],
    /// The same computer can be there twice, with a cable and with Wi-Fi.
    pub(super) addresses: Vec<SocketAddrV4>,
}

impl Nearby {
    pub(super) fn at(address: SocketAddrV4) -> Self {
        Self {
            id: [0; 8],
            addresses: vec![address],
        }
    }
}

/// Answers the question where the sender is.
#[derive(Debug)]
pub(super) struct Beacon {
    socket: UdpSocket,
    id: [u8; 8],
    port: u16,
}

impl Beacon {
    /// `port` is where the sender listens. `None` if nothing can be answered
    /// here. Then the address has to be typed.
    pub(super) fn new(port: u16) -> Option<Self> {
        let mut id = [0; 8];
        getrandom::fill(&mut id).ok()?;
        // Questions to everyone only arrive at this address.
        let socket = PORTS
            .iter()
            .find_map(|p| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, *p)).ok())?;
        socket.set_nonblocking(true).ok()?;
        Some(Self { socket, id, port })
    }

    /// Answers everything that was asked since the last time.
    pub(super) fn answer(&self) {
        let own = interfaces();
        let mut buffer = [0; QUESTION_LENGTH + 1];
        for _ in 0..MAX_QUESTIONS {
            let (length, from) = match self.socket.recv_from(&mut buffer) {
                Ok(received) => received,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                // For example a question that is too long, on Windows.
                Err(_) => continue,
            };
            let IpAddr::V4(address) = from.ip() else {
                continue;
            };
            if !is_near(address, &own) {
                continue;
            }
            if let Some(answer) = self.reply(&buffer[..length]) {
                // The other side asks again.
                let _ = self.socket.send_to(&answer, from);
            }
        }
    }

    fn reply(&self, question: &[u8]) -> Option<Vec<u8>> {
        let nonce = question.strip_prefix(QUESTION)?.strip_prefix(&[VERSION])?;
        (question.len() == QUESTION_LENGTH).then(|| {
            let port = self.port.to_be_bytes();
            [&ANSWER[..], &[VERSION], &nonce[..8], &self.id, &port].concat()
        })
    }
}

fn question(nonce: [u8; 8]) -> Vec<u8> {
    let mut question = [&QUESTION[..], &[VERSION], &nonce].concat();
    question.resize(QUESTION_LENGTH, 0);
    question
}

/// The id and the port in an answer to the question with this nonce.
fn read_answer(answer: &[u8], nonce: [u8; 8]) -> Option<([u8; 8], u16)> {
    let rest = answer.strip_prefix(ANSWER)?.strip_prefix(&[VERSION])?;
    let rest = rest.strip_prefix(&nonce)?;
    let (id, port) = rest.split_first_chunk::<8>()?;
    let port = u16::from_be_bytes(port.try_into().ok()?);
    (port != 0).then_some((*id, port))
}

/// Everyone in a network, or `None` if it is only a line to one computer.
fn everyone(address: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    let others = u32::MAX.checked_shr(prefix.into()).unwrap_or(0);
    (prefix != 0 && others > 1).then(|| Ipv4Addr::from_bits(address.to_bits() | others))
}

/// Asks the networks of this computer, but not the ones to somewhere else.
pub(super) fn find(wait: Duration) -> Result<Vec<Nearby>> {
    let networks: Vec<_> = interfaces()
        .into_iter()
        .filter(|(name, a)| !a.ip.is_loopback() && !is_virtual(name))
        .filter_map(|(_, a)| Some((a.ip, everyone(a.ip, a.prefixlen)?)))
        .collect();
    if networks.is_empty() {
        return Err(Error::NoNetwork);
    }
    ask(&networks, wait)
}

fn ask(networks: &[(Ipv4Addr, Ipv4Addr)], wait: Duration) -> Result<Vec<Nearby>> {
    let mut nonce = [0; 8];
    getrandom::fill(&mut nonce).map_err(|_| Error::NoRandomness)?;
    let question = question(nonce);
    let open = |(own, all): &(Ipv4Addr, Ipv4Addr)| {
        let socket = UdpSocket::bind((*own, 0)).ok()?;
        socket.set_broadcast(true).ok()?;
        socket.set_nonblocking(true).ok()?;
        Some((socket, *all))
    };
    let sockets: Vec<_> = networks.iter().filter_map(open).collect();
    if sockets.is_empty() {
        return Err(Error::NoNetwork);
    }
    let own = interfaces();
    let mut found: Vec<Nearby> = Vec::new();
    let start = Instant::now();
    let (mut asked, mut first) = (None::<Instant>, None::<Instant>);
    while start.elapsed() < wait && first.is_none_or(|f| f.elapsed() < GRACE) {
        if asked.is_none_or(|a| a.elapsed() > AGAIN) {
            asked = Some(Instant::now());
            for (socket, all) in &sockets {
                for port in PORTS {
                    // Another network may work.
                    let _ = socket.send_to(&question, (*all, port));
                }
            }
        }
        for (socket, _) in &sockets {
            let mut buffer = [0; ANSWER_LENGTH + 1];
            for _ in 0..MAX_QUESTIONS {
                let Ok((length, SocketAddr::V4(from))) = socket.recv_from(&mut buffer) else {
                    break;
                };
                let Some((id, port)) = read_answer(&buffer[..length], nonce) else {
                    continue;
                };
                if is_near(*from.ip(), &own) {
                    first.get_or_insert_with(Instant::now);
                    add(&mut found, id, SocketAddrV4::new(*from.ip(), port));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(found)
}

fn add(found: &mut Vec<Nearby>, id: [u8; 8], address: SocketAddrV4) {
    if let Some(known) = found.iter_mut().find(|n| n.id == id) {
        if !known.addresses.contains(&address) && known.addresses.len() < super::MAX_ADDRESSES {
            known.addresses.push(address);
        }
    } else if found.len() < MAX_FOUND {
        found.push(Nearby {
            id,
            addresses: vec![address],
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: (Ipv4Addr, Ipv4Addr) = (Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST);

    #[test]
    fn finds_a_sender_and_ignores_everything_else() {
        let beacon = Beacon::new(51_234).expect("a free port");
        let port = beacon.socket.local_addr().unwrap().port();
        let noise = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        noise.set_nonblocking(true).unwrap();
        let good = question([7; 8]);
        let mut old = good.clone();
        old[8] = 1;
        for bad in [&b""[..], b"carryon?", &good[1..], &good[..31], &old] {
            noise.send_to(bad, (Ipv4Addr::LOCALHOST, port)).unwrap();
        }
        noise
            .send_to(&[0; 2000], (Ipv4Addr::LOCALHOST, port))
            .unwrap();
        std::thread::scope(|scope| {
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            scope.spawn(move || {
                let pause = Duration::from_millis(10);
                while stopped.recv_timeout(pause) == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    beacon.answer();
                }
            });
            let found = ask(&[HERE], Duration::from_secs(20)).unwrap();
            drop(stop);
            let expected = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 51_234);
            assert!(found.iter().any(|n| n.addresses == [expected]), "{found:?}");
        });
        assert!(noise.recv_from(&mut [0; 100]).is_err());
    }

    #[test]
    fn an_answer_has_to_fit_the_question() {
        let beacon = Beacon {
            socket: UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            id: [3; 8],
            port: 4000,
        };
        let question = question([7; 8]);
        let answer = beacon.reply(&question).unwrap();
        assert_eq!(answer.len(), ANSWER_LENGTH);
        assert!(answer.len() <= question.len());
        assert_eq!(read_answer(&answer, [7; 8]), Some(([3; 8], 4000)));
        assert_eq!(read_answer(&answer, [8; 8]), None);
        assert_eq!(read_answer(&question, [7; 8]), None);
        for length in 0..answer.len() {
            assert_eq!(read_answer(&answer[..length], [7; 8]), None);
        }
        let longer = [&answer[..], &[0]].concat();
        assert_eq!(read_answer(&longer, [7; 8]), None);
    }

    #[test]
    fn one_computer_counts_once_and_there_is_an_end() {
        let mut found = Vec::new();
        let address = |n: u8, port| SocketAddrV4::new(Ipv4Addr::new(192, 168, 0, n), port);
        for n in 0..50 {
            add(&mut found, [1; 8], address(n, 1000));
            add(&mut found, [1; 8], address(n, 1000));
            add(&mut found, [n + 2; 8], address(n, 2000));
        }
        assert_eq!(found.len(), MAX_FOUND);
        assert_eq!(found[0].addresses.len(), super::super::MAX_ADDRESSES);
    }

    #[test]
    fn only_asks_whole_networks() {
        let home = Ipv4Addr::new(192, 168, 1, 23);
        assert_eq!(everyone(home, 24), Some(Ipv4Addr::new(192, 168, 1, 255)));
        assert_eq!(everyone(home, 16), Some(Ipv4Addr::new(192, 168, 255, 255)));
        for prefix in [0, 31, 32] {
            assert_eq!(everyone(home, prefix), None);
        }
    }
}
