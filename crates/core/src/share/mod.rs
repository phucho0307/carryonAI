//! Sends a project directly to a computer in the same network. Whoever sees
//! the number on the screen of the sender can ask for the project, and the
//! person at the sender allows it.
//!
//! The connection is encrypted. Before anything else goes through it, both
//! computers show that they know the number, without saying it. A number is
//! easy to guess with many tries, so there are only a few.

mod nearby;
mod number;
mod secure;

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use if_addrs::{IfAddr, Ifv4Addr};
use rustls::ServerConfig;
use serde::{Deserialize, Serialize};

use self::nearby::{Beacon, Nearby};
pub use self::number::Number;
use self::number::{Key, Lock, unhex};
use self::secure::{Client, INTRODUCTION, PATIENCE, Server};
use crate::bundle::{Bundle, Listing, MAX_MANIFEST};
use crate::hash::hex;
use crate::manifest::Manifest;
use crate::pack::{Limits, PackPlan};
use crate::passphrase::Passphrase;
use crate::state::StateDir;
use crate::{Error, Result};

/// How long a number works when nobody uses it.
const LIFETIME: Duration = Duration::from_mins(15);
/// Wrong numbers, on either side, until everything stops. With a million
/// numbers, a stranger has a chance of 1 in 333,333, and then still needs the
/// yes of a person.
pub const MAX_WRONG: u32 = 3;
/// With more senders than this, the person has to say which one it is. The
/// number is tried at every one, and a wrong one also counts there.
const MAX_SENDERS: usize = 2;
/// How long to look for the sender.
const SEARCH: Duration = Duration::from_secs(12);
/// More are not useful, and every one is tried.
const MAX_ADDRESSES: usize = 4;
/// How often a side that waits for its person says that it is still there.
const TICK: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_millis(100);
const MAX_STRANGERS: usize = 16;
const CONNECT: Duration = Duration::from_secs(4);
const MAX_MESSAGE: usize = 4096;
const MAX_NAME: usize = 60;
const CHUNK: usize = 1 << 17;

// Without `Debug`, because there are secrets in it.
#[derive(Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "kebab-case")]
enum Message {
    /// Both sides begin with this, the receiver first. What the sender says
    /// already shows that it knows the number.
    Hello {
        start: String,
    },
    /// Shows that the receiver knows it too.
    Proof {
        proof: String,
    },
    /// The receiver noticed that the numbers are different.
    WrongNumber,
    /// What the receiver is called. Only for a sender that knows the number.
    Name {
        name: String,
    },
    /// Still waiting for the person.
    Wait,
    /// The person said no.
    No,
    /// The list of contents follows.
    List {
        size: u64,
    },
    /// The receiver has all of it already.
    NothingNew,
    /// The receiver wants the bundle.
    Send,
    /// The bundle follows. It is encrypted with this.
    Bundle {
        size: u64,
        secret: String,
    },
    Received,
}

fn lost(_: io::Error) -> Error {
    Error::ConnectionLost
}

fn say(to: &mut impl Write, message: &Message) -> Result<()> {
    let json = serde_json::to_vec(message).map_err(|_| Error::ConnectionLost)?;
    let length = u16::try_from(json.len()).map_err(|_| Error::ConnectionLost)?;
    to.write_all(&length.to_be_bytes()).map_err(lost)?;
    to.write_all(&json).map_err(lost)?;
    to.flush().map_err(lost)
}

fn hear(from: &mut impl Read) -> Result<Message> {
    let mut length = [0; 2];
    from.read_exact(&mut length).map_err(lost)?;
    let length = usize::from(u16::from_be_bytes(length));
    if length > MAX_MESSAGE {
        return Err(Error::ConnectionLost);
    }
    let mut json = vec![0; length];
    from.read_exact(&mut json).map_err(lost)?;
    serde_json::from_slice(&json).map_err(|_| Error::ConnectionLost)
}

/// The next message that is not only a sign of life.
fn hear_answer(from: &mut impl Read) -> Result<Message> {
    loop {
        match hear(from)? {
            Message::Wait => {}
            message => return Ok(message),
        }
    }
}

/// Copies exactly `size` bytes. `progress` says whether to go on.
fn copy(
    from: &mut impl Read,
    to: &mut impl Write,
    size: u64,
    from_failed: impl Fn(io::Error) -> Error,
    to_failed: impl Fn(io::Error) -> Error,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<()> {
    let mut buffer = vec![0; CHUNK];
    let mut done = 0;
    while done < size {
        let left = usize::try_from(size - done).unwrap_or(CHUNK).min(CHUNK);
        let n = from.read(&mut buffer[..left]).map_err(&from_failed)?;
        if n == 0 {
            return Err(from_failed(io::ErrorKind::UnexpectedEof.into()));
        }
        to.write_all(&buffer[..n]).map_err(&to_failed)?;
        done += n as u64;
        if !progress(done) {
            return Err(Error::Cancelled);
        }
    }
    to.flush().map_err(to_failed)
}

fn interfaces() -> Vec<(String, Ifv4Addr)> {
    let all = if_addrs::get_if_addrs().unwrap_or_default();
    all.into_iter()
        .filter_map(|i| match i.addr {
            IfAddr::V4(v4) => Some((i.name, v4)),
            IfAddr::V6(_) => None,
        })
        .collect()
}

/// Whether this is a network inside this computer, or to somewhere far away.
fn is_virtual(interface: &str) -> bool {
    const VIRTUAL: [&str; 17] = [
        "docker",
        "br-",
        "bridge",
        "veth",
        "virbr",
        "vmnet",
        "vboxnet",
        "virtualbox",
        "vmware",
        "vethernet",
        "utun",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "zt",
        "ppp",
    ];
    let name = interface.to_lowercase();
    VIRTUAL.iter().any(|v| name.starts_with(v))
}

/// The addresses of this computer that another one can probably reach, best
/// first.
pub fn local_addresses() -> Result<Vec<Ipv4Addr>> {
    // Only asks the system which address it would use. This sends nothing.
    let usual = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| {
            s.connect((Ipv4Addr::new(198, 51, 100, 1), 9))?;
            s.local_addr()
        })
        .map(|a| a.ip());
    let mut found: Vec<(bool, bool, Ipv4Addr)> = interfaces()
        .into_iter()
        .filter(|(_, a)| !a.ip.is_loopback() && !a.ip.is_unspecified())
        .map(|(name, a)| {
            let is_usual = usual.as_ref().is_ok_and(|u| *u == IpAddr::V4(a.ip));
            (is_virtual(&name), !is_usual, a.ip)
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    let found: Vec<Ipv4Addr> = found.into_iter().map(|(_, _, ip)| ip).collect();
    if found.is_empty() {
        return Err(Error::NoNetwork);
    }
    Ok(found.into_iter().take(MAX_ADDRESSES).collect())
}

/// Whether the address belongs to a local network. Nobody must be able to make
/// this computer connect to a place in the internet.
fn is_near(address: Ipv4Addr, own: &[(String, Ifv4Addr)]) -> bool {
    let [a, b, ..] = address.octets();
    let is_shared = a == 100 && (64..128).contains(&b);
    let is_private = address.is_private() || address.is_link_local() || is_shared;
    is_private
        || own.iter().any(|(_, i)| {
            let mask = i.netmask.to_bits();
            mask != 0 && address.to_bits() & mask == i.ip.to_bits() & mask
        })
}

/// A project that is encrypted and ready to go. The file is gone when this is
/// dropped.
pub struct Package {
    file: File,
    size: u64,
    list: Vec<u8>,
    /// What the bundle is encrypted with.
    secret: [u8; 16],
}

impl Package {
    /// Packs the project. This can take a while.
    pub fn new(plan: &PackPlan, state: &StateDir) -> Result<Self> {
        let mut secret = [0; 16];
        getrandom::fill(&mut secret).map_err(|_| Error::NoRandomness)?;
        let passphrase = passphrase(secret)?;
        let (file, list) = plan.write_unnamed(state, &passphrase)?;
        let size = file.metadata().map_err(Error::WriteBundle)?.len();
        Ok(Self {
            file,
            size,
            list,
            secret,
        })
    }

    /// Size of what will be sent.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Opens a port on these addresses, and makes a new number. Nothing about the
    /// project can be learned there without it.
    pub fn offer(self, addresses: &[Ipv4Addr]) -> Result<Offer> {
        let mut listeners: Vec<TcpListener> = Vec::new();
        let mut open = Vec::new();
        let mut port = 0;
        for address in addresses.iter().take(MAX_ADDRESSES) {
            let Ok(listener) = TcpListener::bind((*address, port)) else {
                continue;
            };
            let (Ok(local), Ok(())) = (listener.local_addr(), listener.set_nonblocking(true))
            else {
                continue;
            };
            port = local.port();
            open.push(SocketAddrV4::new(*address, port));
            listeners.push(listener);
        }
        if listeners.is_empty() {
            return Err(Error::NoNetwork);
        }
        // Inside this computer there is nothing to look for.
        let is_visible = open.iter().any(|a| !a.ip().is_loopback());
        let number = Number::random()?;
        Ok(Offer {
            lock: Arc::new(Lock::new(&number)?),
            number,
            address: open[0],
            beacon: is_visible.then(|| Beacon::new(port)).flatten(),
            package: self,
            listeners,
            config: secure::server_config()?,
            tries: Arc::new(Tries::default()),
        })
    }
}

fn passphrase(secret: [u8; 16]) -> Result<Passphrase> {
    Passphrase::from_user(hex(&secret))
}

/// What the person at the sender sees and decides.
pub trait Host {
    fn event(&mut self, event: Event);

    /// Asks whether the computer with this name may have the project. This is
    /// called again and again until there is an answer, and must return after
    /// about `wait`. The name can be anything.
    fn allow(&mut self, name: &str, wait: Duration) -> Option<bool>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The number can be used.
    Waiting,
    /// Someone typed another number. So many more are allowed.
    WrongNumber {
        left: u32,
    },
    /// The connection ended early. The number still works.
    Lost,
    /// The other person is looking at the list.
    Deciding,
    Sending {
        done: u64,
        total: u64,
    },
}

/// How it went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// The other computer has everything already.
    NothingNew,
    /// The person at the other computer said no.
    Declined,
    /// The person here said no. The number stops working, because someone else
    /// has it.
    NotAllowed,
}

/// A project that waits for the computer where the number is typed.
pub struct Offer {
    package: Package,
    number: Number,
    lock: Arc<Lock>,
    address: SocketAddrV4,
    listeners: Vec<TcpListener>,
    beacon: Option<Beacon>,
    config: Arc<ServerConfig>,
    tries: Arc<Tries>,
}

/// Counts wrong numbers.
#[derive(Default)]
struct Tries(Mutex<Count>);

#[derive(Default)]
struct Count {
    wrong: u32,
    /// Visitors who could still show the right number.
    open: u32,
}

/// One number that someone may try. It counts as wrong unless it turns out to be
/// right, whatever happens.
struct Try<'a>(&'a Tries);

impl Tries {
    fn count(&self) -> MutexGuard<'_, Count> {
        // The numbers are complete after every change.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wrong(&self) -> u32 {
        self.count().wrong
    }

    /// `None` if there could be too many. Visitors who come at the same time do
    /// not get more tries.
    fn begin(&self) -> Option<Try<'_>> {
        let mut count = self.count();
        if count.wrong + count.open >= MAX_WRONG {
            return None;
        }
        count.open += 1;
        Some(Try(self))
    }
}

impl Try<'_> {
    fn was_right(self) {
        self.0.count().open -= 1;
        std::mem::forget(self);
    }
}

impl Drop for Try<'_> {
    fn drop(&mut self) {
        let mut count = self.0.count();
        count.open -= 1;
        count.wrong += 1;
    }
}

/// A connection from a computer that has not shown the number yet.
struct Stranger {
    since: Instant,
    stream: TcpStream,
}

impl Offer {
    pub fn number(&self) -> &Number {
        &self.number
    }

    /// For networks where the other computer does not find this one. Not a
    /// secret.
    pub fn address(&self) -> SocketAddrV4 {
        self.address
    }

    /// Waits for the other computer, asks, and sends.
    pub fn serve(&mut self, host: &mut dyn Host) -> Result<Outcome> {
        let (known, friends) = mpsc::channel::<(Server, String)>();
        let mut strangers: Vec<Stranger> = Vec::new();
        let mut since = Instant::now();
        let mut seen = 0;
        host.event(Event::Waiting);
        loop {
            match friends.recv_timeout(PAUSE) {
                Ok((stream, name)) => {
                    match self.talk(stream, &name, host) {
                        Err(Error::ConnectionLost) => host.event(Event::Lost),
                        result => return result,
                    }
                    since = Instant::now();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(Error::ConnectionLost),
            }
            let wrong = self.tries.wrong();
            if wrong >= MAX_WRONG {
                return Err(Error::TooManyTries);
            }
            if wrong > seen {
                seen = wrong;
                let left = MAX_WRONG - wrong;
                host.event(Event::WrongNumber { left });
            }
            if since.elapsed() > LIFETIME {
                return Err(Error::NumberExpired);
            }
            if let Some(beacon) = &self.beacon {
                beacon.answer();
            }
            strangers.retain(|s| {
                let is_new = s.since.elapsed() < INTRODUCTION;
                if !is_new {
                    // Has no effect on one that ended already.
                    let _ = s.stream.shutdown(std::net::Shutdown::Both);
                }
                is_new
            });
            for listener in &self.listeners {
                let Ok((stream, _)) = listener.accept() else {
                    continue;
                };
                let Ok(handle) = stream.try_clone() else {
                    continue;
                };
                if strangers.len() >= MAX_STRANGERS {
                    continue;
                }
                strangers.push(Stranger {
                    since: Instant::now(),
                    stream: handle,
                });
                let config = Arc::clone(&self.config);
                let lock = Arc::clone(&self.lock);
                let tries = Arc::clone(&self.tries);
                let known = known.clone();
                thread::spawn(move || {
                    if let Ok(friend) = get_to_know(config, stream, &lock, &tries) {
                        // Nobody is waiting any more when this fails.
                        let _ = known.send(friend);
                    }
                });
            }
        }
    }

    fn talk(&mut self, mut to: Server, name: &str, host: &mut dyn Host) -> Result<Outcome> {
        // Nothing about the project leaves before this.
        loop {
            match host.allow(name, TICK) {
                Some(true) => break,
                Some(false) => {
                    // The other computer also understands a closed connection.
                    let _ = say(&mut to, &Message::No);
                    return Ok(Outcome::NotAllowed);
                }
                None => say(&mut to, &Message::Wait)?,
            }
        }
        let size = self.package.list.len() as u64;
        say(&mut to, &Message::List { size })?;
        to.write_all(&self.package.list).map_err(lost)?;
        to.flush().map_err(lost)?;
        host.event(Event::Deciding);
        match hear_answer(&mut to)? {
            Message::Send => {}
            Message::NothingNew => return Ok(Outcome::NothingNew),
            Message::No => return Ok(Outcome::Declined),
            _ => return Err(Error::ConnectionLost),
        }
        let total = self.package.size;
        let secret = hex(&self.package.secret);
        let size = total;
        say(&mut to, &Message::Bundle { size, secret })?;
        let file = &mut self.package.file;
        file.rewind().map_err(Error::WriteBundle)?;
        copy(
            file,
            &mut to,
            total,
            Error::WriteBundle,
            lost,
            &mut |done| {
                host.event(Event::Sending { done, total });
                true
            },
        )?;
        match hear_answer(&mut to)? {
            Message::Received => Ok(Outcome::Sent),
            _ => Err(Error::ConnectionLost),
        }
    }
}

/// Waits until the other side shows that it knows the number.
fn get_to_know(
    config: Arc<ServerConfig>,
    stream: TcpStream,
    lock: &Lock,
    tries: &Tries,
) -> Result<(Server, String)> {
    let mut stream = secure::accept(config, stream)?;
    let connection = secure::binding(&stream.conn)?;
    let Message::Hello { start } = hear(&mut stream)? else {
        return Err(Error::ConnectionLost);
    };
    // The answer is what a guess can be checked with, so it counts from here.
    let one_try = tries.begin().ok_or(Error::TooManyTries)?;
    let (visit, start) = lock.answer(&start, &connection)?;
    say(&mut stream, &Message::Hello { start })?;
    let Message::Proof { proof } = hear(&mut stream)? else {
        return Err(Error::WrongNumber);
    };
    if !visit.accept(&proof) {
        return Err(Error::WrongNumber);
    }
    one_try.was_right();
    let Message::Name { name } = hear(&mut stream)? else {
        return Err(Error::ConnectionLost);
    };
    Ok((stream, name.chars().take(MAX_NAME).collect()))
}

/// Looks for the computer that sends, and tries the number there.
#[derive(Debug)]
pub struct Receiver {
    from: Option<SocketAddrV4>,
    wrong: u32,
}

impl Receiver {
    /// With an address, only that computer is asked.
    pub fn new(from: Option<SocketAddrV4>) -> Self {
        Self { from, wrong: 0 }
    }

    /// Returns when a computer has shown that it knows the number too. After
    /// [`MAX_WRONG`] wrong ones, this always fails.
    pub fn connect(&mut self, number: &Number) -> Result<Partner> {
        if self.wrong >= MAX_WRONG {
            return Err(Error::TooManyTries);
        }
        let found = match self.from {
            Some(address) => {
                let own = interfaces();
                let is_alone = own.iter().all(|(_, a)| a.ip.is_loopback());
                if is_alone && !address.ip().is_loopback() {
                    return Err(Error::NoNetwork);
                }
                if !is_near(*address.ip(), &own) {
                    return Err(Error::OtherNetwork);
                }
                vec![Nearby::at(address)]
            }
            None => nearby::find(SEARCH)?,
        };
        if found.len() > MAX_SENDERS {
            return Err(Error::SeveralSenders);
        }
        let mut problem = Error::Unreachable;
        for computer in found {
            let stream = computer.addresses.iter().find_map(|address| {
                let stream = TcpStream::connect_timeout(&(*address).into(), CONNECT).ok()?;
                // Another device can have this address here.
                secure::connect(stream).ok()
            });
            let Some(stream) = stream else {
                continue;
            };
            match self.introduce(stream, number) {
                Ok(stream) => return Ok(Partner { stream }),
                Err(e) => problem = e,
            }
            if self.wrong >= MAX_WRONG {
                return Err(Error::TooManyTries);
            }
        }
        Err(problem)
    }

    fn introduce(&mut self, mut stream: Client, number: &Number) -> Result<Client> {
        let connection = secure::binding(&stream.conn)?;
        let (key, start) = Key::start(number)?;
        say(&mut stream, &Message::Hello { start })?;
        let Message::Hello { start } = hear(&mut stream)? else {
            return Err(Error::ConnectionLost);
        };
        // Someone who only pretends to send learns from the reaction whether one
        // guess was right. So it counts, whatever is wrong with it.
        self.wrong += 1;
        let proof = match key.finish(&start, &connection) {
            Ok(proof) => proof,
            Err(e) => {
                // The other computer also understands a closed connection.
                let _ = say(&mut stream, &Message::WrongNumber);
                return Err(e);
            }
        };
        say(&mut stream, &Message::Proof { proof })?;
        self.wrong -= 1;
        secure::prepare(&stream.sock, PATIENCE)?;
        Ok(stream)
    }
}

/// A computer that knows the number too.
pub struct Partner {
    stream: Client,
}

impl Partner {
    /// Waits until the person there agrees. `name` is what that person sees.
    pub fn ask(self, name: &str, limits: Limits) -> Result<Incoming> {
        let mut stream = self.stream;
        let name = name.chars().take(MAX_NAME).collect();
        say(&mut stream, &Message::Name { name })?;
        let size = match hear_answer(&mut stream)? {
            Message::List { size } if size < MAX_MANIFEST => size,
            Message::List { .. } => {
                let reason = "its list of contents is too long";
                return Err(Error::UnsafeBundle(reason.into()));
            }
            Message::No => return Err(Error::Refused),
            _ => return Err(Error::ConnectionLost),
        };
        let mut json = Vec::new();
        copy(&mut stream, &mut json, size, lost, lost, &mut |_| true)?;
        Ok(Incoming {
            stream,
            list: Arc::new(Listing::read(&json, limits)?),
            limits,
        })
    }
}

/// A project that the other computer is ready to send. Its list of contents is
/// here and was checked.
#[derive(Debug)]
pub struct Incoming {
    stream: Client,
    list: Arc<Listing>,
    limits: Limits,
}

impl Incoming {
    pub fn list(&self) -> &Arc<Listing> {
        &self.list
    }

    pub fn manifest(&self) -> &Manifest {
        self.list.manifest()
    }

    /// Has to be called every few seconds while the person decides.
    pub fn stay(&mut self) -> Result<()> {
        say(&mut self.stream, &Message::Wait)
    }

    /// Ends it because the person said no.
    pub fn decline(mut self) {
        // The other computer also understands a closed connection.
        let _ = say(&mut self.stream, &Message::No);
    }

    /// Ends it because everything is here already.
    pub fn nothing_new(mut self) {
        let _ = say(&mut self.stream, &Message::NothingNew);
    }

    /// Gets the bundle, still encrypted, into a file that disappears when it is
    /// closed. Then checks all of it. `progress` gets the bytes that are here
    /// and the total, and says whether to go on.
    pub fn fetch(
        mut self,
        state: &StateDir,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Bundle> {
        say(&mut self.stream, &Message::Send)?;
        let Message::Bundle { size, secret } = hear_answer(&mut self.stream)? else {
            return Err(Error::ConnectionLost);
        };
        let total = size;
        let secret = unhex(&secret).and_then(|s| s.try_into().ok());
        let secret = passphrase(secret.ok_or(Error::ConnectionLost)?)?;
        // What cannot be compressed gets a little larger.
        let limit = self.limits.size.saturating_add(self.limits.size / 10);
        let limit = limit.saturating_add(MAX_MANIFEST);
        if total > limit {
            return Err(Error::TooLarge {
                found: total,
                limit,
            });
        }
        let mut file = state.unnamed_file()?;
        copy(
            &mut self.stream,
            &mut file,
            total,
            lost,
            |e| Error::io("write in", state.path())(e),
            &mut |done| progress(done, total),
        )?;
        say(&mut self.stream, &Message::Received)?;
        self.stream.conn.send_close_notify();
        // Everything has arrived, so a failure here changes nothing.
        let _ = self.stream.flush();
        let name = Path::new("what the other computer sent");
        let bundle = Bundle::from_file(file, name, secret, self.limits)?;
        if !bundle.has_list(&self.list) {
            let reason = "its contents are not the ones that were shown";
            return Err(Error::UnsafeBundle(reason.into()));
        }
        Ok(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Yes;

    impl Host for Yes {
        fn event(&mut self, _: Event) {}

        fn allow(&mut self, _: &str, _: Duration) -> Option<bool> {
            Some(true)
        }
    }

    /// What a sender with bad intentions does.
    fn get(file: &[u8], list: &str) -> Result<Bundle> {
        let mut contents = tempfile::tempfile().unwrap();
        contents.write_all(file).unwrap();
        let package = Package {
            file: contents,
            size: file.len() as u64,
            list: list.into(),
            secret: [7; 16],
        };
        let mut offer = package.offer(&[Ipv4Addr::LOCALHOST]).unwrap();
        let (number, address) = (offer.number().clone(), offer.address());
        let sender = thread::spawn(move || offer.serve(&mut Yes));
        let folder = tempfile::tempdir().unwrap();
        let state = StateDir::new(folder.path());
        let limits = Limits {
            entries: 10,
            size: 1000,
        };
        let result = Receiver::new(Some(address))
            .connect(&number)
            .and_then(|partner| partner.ask("B", limits))
            .and_then(|i| i.fetch(&state, &mut |_, _| true));
        if result.is_ok() || !matches!(result, Err(Error::UnsafeBundle(_))) {
            // Otherwise it still waits for another try.
            let _ = sender.join();
        }
        result
    }

    fn list(time: &str) -> String {
        let list = serde_json::json!({
            "format_version": 2, "tool_version": "0", "created_at": time,
            "source": {
                "os": "linux", "path_style": "unix", "project_name": "p", "project_path": "/p",
            },
            "git": {
                "head": null, "branch": "main", "remote": null, "commits": "none", "requires": [],
                "roots": [], "newest": [], "refs": [],
            },
            "agents": [], "runtimes": {"required": [], "installed": [], "installs": []},
            "entries": [],
        });
        if let Err(e) = serde_json::from_value::<Manifest>(list.clone()) {
            panic!("{e}");
        }
        list.to_string()
    }

    #[test]
    fn checks_what_a_sender_says() {
        for bad in ["", "[]", r#"{"format_version":2}"#] {
            assert!(matches!(get(b"", bad), Err(Error::UnsafeBundle(_))));
        }
        let good = list("2026-01-01T00:00:00Z");
        let result = get(b"junk", &good);
        assert!(matches!(result, Err(Error::NotABundle(_))), "{result:?}");

        // A real bundle with other contents than the ones that were shown.
        let bundle = |json: &str| {
            let mut file = tempfile::tempfile().unwrap();
            let secret = passphrase([7; 16]).unwrap();
            crate::pack::write_empty(&mut file, &secret, json.as_bytes()).unwrap();
            file.rewind().unwrap();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            bytes
        };
        let bytes = bundle(&good);
        assert!(get(&bytes, &good).is_ok());
        let other = list("2026-01-02T00:00:00Z");
        assert!(matches!(get(&bytes, &other), Err(Error::UnsafeBundle(_))));
    }

    fn number(text: &str) -> Number {
        text.parse().unwrap()
    }

    /// Accepts connections on a port of this computer.
    fn listen() -> (TcpListener, SocketAddrV4) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    }

    #[test]
    fn someone_who_only_pretends_to_send_learns_nothing() {
        let (listener, address) = listen();
        let fake = thread::spawn(move || {
            let config = secure::server_config().unwrap();
            let guess = Lock::new(&number("111111")).unwrap();
            for _ in 0..MAX_WRONG {
                let (stream, _) = listener.accept().unwrap();
                let mut stream = secure::accept(Arc::clone(&config), stream).unwrap();
                let connection = secure::binding(&stream.conn).unwrap();
                let Ok(Message::Hello { start }) = hear(&mut stream) else {
                    panic!("no start");
                };
                let (_, start) = guess.answer(&start, &connection).unwrap();
                say(&mut stream, &Message::Hello { start }).unwrap();
                // No proof, and not even the name of the computer.
                assert!(matches!(hear(&mut stream), Ok(Message::WrongNumber)));
                assert!(matches!(hear(&mut stream), Err(Error::ConnectionLost)));
            }
            listener
        });
        let mut receiver = Receiver::new(Some(address));
        let mut connect = || receiver.connect(&number("123456")).map(drop).unwrap_err();
        assert!(matches!(connect(), Error::WrongNumber));
        assert!(matches!(connect(), Error::WrongNumber));
        // Every try counts, so there is an end.
        assert!(matches!(connect(), Error::TooManyTries));
        let listener = fake.join().unwrap();
        assert!(matches!(connect(), Error::TooManyTries));
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err(), "it does not even connect");
    }

    /// Passes everything on between two computers that have the same number.
    #[test]
    fn someone_in_the_middle_is_noticed() {
        let (sender, sender_address) = listen();
        let (middle, middle_address) = listen();
        let tries = Arc::new(Tries::default());
        let config = secure::server_config().unwrap();
        let own_config = secure::server_config().unwrap();
        let counted = Arc::clone(&tries);
        let sender = thread::spawn(move || {
            let (stream, _) = sender.accept().unwrap();
            let lock = Lock::new(&number("123456")).unwrap();
            get_to_know(config, stream, &lock, &counted).map(drop)
        });
        let middle = thread::spawn(move || {
            let (stream, _) = middle.accept().unwrap();
            let mut receiver = secure::accept(own_config, stream).unwrap();
            let stream = TcpStream::connect(sender_address).unwrap();
            let mut sender = secure::connect(stream).unwrap();
            say(&mut sender, &hear(&mut receiver).unwrap()).unwrap();
            say(&mut receiver, &hear(&mut sender).unwrap()).unwrap();
            say(&mut sender, &hear(&mut receiver).unwrap()).unwrap();
        });
        let result = Receiver::new(Some(middle_address)).connect(&number("123456"));
        assert!(matches!(result.map(drop), Err(Error::WrongNumber)));
        assert!(matches!(sender.join().unwrap(), Err(Error::WrongNumber)));
        assert_eq!(tries.wrong(), 1);
        middle.join().unwrap();
    }

    /// Takes the answer of the sender, and leaves to check a guess with it.
    #[test]
    fn someone_who_leaves_early_has_used_a_try() {
        let (listener, address) = listen();
        let tries = Tries::default();
        let lock = Lock::new(&number("123456")).unwrap();
        let config = secure::server_config().unwrap();
        for visitor in 1..=5 {
            thread::scope(|scope| {
                let sender = scope.spawn(|| {
                    let (stream, _) = listener.accept().unwrap();
                    get_to_know(Arc::clone(&config), stream, &lock, &tries).map(drop)
                });
                let stream = TcpStream::connect(address).unwrap();
                let mut stream = secure::connect(stream).unwrap();
                let guess = number("111111");
                let (_, start) = Key::start(&guess).unwrap();
                say(&mut stream, &Message::Hello { start }).unwrap();
                let got_answer = matches!(hear(&mut stream), Ok(Message::Hello { .. }));
                assert_eq!(got_answer, visitor <= MAX_WRONG);
                drop(stream);
                assert!(sender.join().unwrap().is_err());
            });
        }
        assert_eq!(tries.wrong(), MAX_WRONG);
    }

    #[test]
    fn visitors_at_the_same_time_do_not_get_more_tries() {
        let tries = Tries::default();
        let open: Vec<_> = (0..30).filter_map(|_| tries.begin()).collect();
        assert_eq!(open.len(), MAX_WRONG as usize);
        assert_eq!(tries.wrong(), 0);
        drop(open);
        assert_eq!(tries.wrong(), MAX_WRONG);
        assert!(tries.begin().is_none());

        // The right one does not count, so a lost connection is no problem.
        let tries = Tries::default();
        for _ in 0..10 {
            tries.begin().unwrap().was_right();
        }
        assert_eq!(tries.wrong(), 0);
    }

    #[test]
    fn knows_which_addresses_are_near() {
        let own = [(
            "wifi".to_owned(),
            Ifv4Addr {
                ip: Ipv4Addr::new(192, 0, 2, 7),
                netmask: Ipv4Addr::new(255, 255, 255, 128),
                broadcast: None,
                prefixlen: 25,
            },
        )];
        let near = |a: [u8; 4]| is_near(a.into(), &own);
        for address in [
            [10, 1, 2, 3],
            [192, 168, 0, 9],
            [172, 20, 10, 2],
            [192, 0, 2, 99],
        ] {
            assert!(near(address), "{address:?}");
        }
        for address in [
            [8, 8, 8, 8],
            [192, 0, 2, 200],
            [172, 32, 0, 1],
            [0, 0, 0, 0],
        ] {
            assert!(!near(address), "{address:?}");
        }
    }
}
