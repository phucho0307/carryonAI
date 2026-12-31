//! Sends projects over a connection inside this computer, also to people who
//! should not get them.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use carryon_core::pack::{self, Limits};
use carryon_core::share::{Code, Event, Host, Incoming, Offer, Outcome, Package};
use carryon_core::state::StateDir;
use carryon_core::unpack::{self, ChatAction};
use carryon_core::{Error, Result, undo};
use common::{ENV_SECRET, Lab};
use sha2::{Digest, Sha256};

const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";

/// Answers like a person, and remembers what happened.
#[derive(Clone, Default)]
struct Person {
    /// `None` never answers.
    answer: Option<bool>,
    asked: Arc<Mutex<Vec<String>>>,
    lost: Arc<AtomicUsize>,
}

impl Person {
    fn who_says(answer: bool) -> Self {
        Self {
            answer: Some(answer),
            ..Self::default()
        }
    }
}

impl Host for Person {
    fn event(&mut self, event: Event) {
        if event == Event::Lost {
            self.lost.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn allow(&mut self, name: &str, wait: Duration) -> Option<bool> {
        self.asked.lock().unwrap().push(name.to_owned());
        if self.answer.is_none() {
            thread::sleep(wait.min(Duration::from_millis(50)));
        }
        self.answer
    }
}

fn offer(lab: &Lab) -> Offer {
    let plan = pack::plan(&lab.full_options()).unwrap();
    let package = Package::new(&plan, &StateDir::new(lab.state())).unwrap();
    package.offer(&[Ipv4Addr::LOCALHOST]).unwrap()
}

/// Starts to send, and returns the text of the QR code.
fn start(lab: &Lab, person: &Person) -> (Code, JoinHandle<Result<Outcome>>) {
    let mut offer = offer(lab);
    let code = offer.code().qr_text().parse().unwrap();
    let mut person = person.clone();
    (code, thread::spawn(move || offer.serve(&mut person)))
}

fn connect(code: &Code) -> Result<Incoming> {
    Incoming::connect(code, "laptop B", Limits::default())
}

fn files_in(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn project() -> Lab {
    let lab = Lab::with_repo();
    lab.write(".gitattributes", "* -text\n");
    lab.write(".env", format!("KEY={ENV_SECRET}\n"));
    lab.write("src/new.txt", "not committed\n");
    lab.libraries("1.0.0");
    lab.claude_chat(A, &lab.project);
    lab
}

#[test]
fn a_new_computer_agrees_first_and_then_gets_everything() {
    let (one, two) = (project(), Lab::new());
    let person = Person::who_says(true);
    let (code, sender) = start(&one, &person);
    let mut incoming = connect(&code).unwrap();
    assert_eq!(*person.asked.lock().unwrap(), ["laptop B"]);

    // The whole plan is there before anything but the list was sent.
    let target = two.base.join("copy");
    let options = two.unpack_options(&target);
    let plan = unpack::plan_from_list(incoming.list(), &options).unwrap();
    let plan = plan.expect("nothing to compare");
    assert!(plan.creates_target);
    assert_eq!(plan.chats[0].action, ChatAction::Add);
    assert!(!target.exists() && !two.state().exists());
    incoming.stay().unwrap();
    incoming.stay().unwrap();

    let mut seen = Vec::new();
    let bundle = incoming
        .fetch(&options.state, &mut |done, total| {
            seen.push((done, total));
            true
        })
        .unwrap();
    assert_eq!(sender.join().unwrap().unwrap(), Outcome::Sent);
    let (done, total) = seen.last().unwrap();
    assert_eq!(done, total);
    // It has no name that anyone could open it by.
    #[cfg(unix)]
    assert!(files_in(&two.state()).is_empty());
    // The plan is the same as with the bundle itself.
    let full = unpack::plan(&bundle, &options).unwrap();
    assert_eq!(full.chats, plan.chats);
    assert_eq!(full.files, plan.files);
    assert_eq!(full.warnings, plan.warnings);

    plan.apply(&bundle, &mut |_| true).unwrap();
    drop(bundle);
    assert_eq!(files_in(&one.state()), [""; 0]);
    let read = |name: &str| fs::read_to_string(target.join(name)).unwrap();
    assert!(read(".env").contains(ENV_SECRET));
    assert_eq!(read("src/new.txt"), "not committed\n");
    assert!(target.join("node_modules").is_dir());
    undo::find(&options.state, None).unwrap().run().unwrap();
    assert!(!target.exists());
}

#[test]
fn a_chat_that_is_already_there_is_compared_before_asking() {
    let (one, two) = (project(), Lab::new());
    let target = two.base.join("copy");
    let options = two.unpack_options(&target);
    for expected in [ChatAction::Add, ChatAction::AlreadyThere] {
        let (code, sender) = start(&one, &Person::who_says(true));
        let incoming = connect(&code).unwrap();
        let plan = unpack::plan_from_list(incoming.list(), &options).unwrap();
        assert_eq!(plan.is_none(), expected == ChatAction::AlreadyThere);
        let bundle = incoming.fetch(&options.state, &mut |_, _| true).unwrap();
        let plan = unpack::plan(&bundle, &options).unwrap();
        assert_eq!(plan.chats[0].action, expected);
        if expected == ChatAction::Add {
            plan.apply(&bundle, &mut |_| true).unwrap();
        }
        assert_eq!(sender.join().unwrap().unwrap(), Outcome::Sent);
    }
}

#[test]
fn both_people_can_say_no() {
    let one = project();
    let person = Person::who_says(false);
    let (code, sender) = start(&one, &person);
    assert!(matches!(connect(&code), Err(Error::Refused)));
    assert_eq!(sender.join().unwrap().unwrap(), Outcome::NotAllowed);
    // The code does not work any more.
    assert!(matches!(connect(&code), Err(Error::Unreachable)));

    let (code, sender) = start(&one, &Person::who_says(true));
    connect(&code).unwrap().decline();
    assert_eq!(sender.join().unwrap().unwrap(), Outcome::Declined);
    let (code, sender) = start(&one, &Person::who_says(true));
    connect(&code).unwrap().nothing_new();
    assert_eq!(sender.join().unwrap().unwrap(), Outcome::NothingNew);
}

#[test]
fn a_lost_connection_can_be_tried_again() {
    let (one, two) = (project(), Lab::new());
    let state = StateDir::new(two.state());
    let person = Person::who_says(true);
    let (code, sender) = start(&one, &person);
    // Gone while looking at the list, and in the middle of the transfer.
    drop(connect(&code).unwrap());
    let stopped = connect(&code).unwrap().fetch(&state, &mut |_, _| false);
    assert!(matches!(stopped, Err(Error::Cancelled)));
    connect(&code)
        .unwrap()
        .fetch(&state, &mut |_, _| true)
        .unwrap();
    assert_eq!(sender.join().unwrap().unwrap(), Outcome::Sent);
    // A small bundle can be sent completely before the end is noticed.
    assert!(person.lost.load(Ordering::SeqCst) >= 1);
    assert!(person.asked.lock().unwrap().len() >= 2);
}

#[test]
fn strangers_get_nothing_and_cannot_stop_it() {
    let (one, two) = (project(), Lab::new());
    let person = Person::who_says(true);
    let (code, sender) = start(&one, &person);
    let bytes = bytes_of(&code);
    let port = u16::from_be_bytes([bytes[1], bytes[2]]);

    // Silent, noisy, and wrong visitors.
    let silent: Vec<TcpStream> = (0..5)
        .map(|_| TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap())
        .collect();
    let mut noisy = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    noisy.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let mut answer = Vec::new();
    let _ = noisy.read_to_end(&mut answer);
    // Only a short message that this is not a secure connection.
    assert!(answer.len() < 20, "{answer:?}");

    // Knows where it is and how to recognize it, but not the secret.
    let guess = changed(&code, 19, b"a wrong secret..");
    assert!(matches!(connect(&guess), Err(Error::ConnectionLost)));
    // Someone else who answers at this address is not trusted with anything.
    let other = changed(&code, 3, b"someone else ...");
    assert!(matches!(connect(&other), Err(Error::Unreachable)));
    assert!(person.asked.lock().unwrap().is_empty());

    let incoming = connect(&code).unwrap();
    let state = StateDir::new(two.state());
    incoming.fetch(&state, &mut |_, _| true).unwrap();
    assert_eq!(sender.join().unwrap().unwrap(), Outcome::Sent);
    drop(silent);
}

#[test]
fn waits_for_people_who_take_their_time() {
    let one = project();
    let person = Person::default();
    let (code, _sender) = start(&one, &person);
    let other = thread::spawn(move || connect(&code).map(drop));
    let start = Instant::now();
    while person.asked.lock().unwrap().len() < 5 {
        assert!(start.elapsed() < Duration::from_secs(20));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!other.is_finished());
}

#[test]
fn never_connects_to_the_internet() {
    let lab = project();
    let plan = pack::plan(&lab.full_options()).unwrap();
    let package = Package::new(&plan, &StateDir::new(lab.state())).unwrap();
    // Not an address of this computer, so there is nothing to listen on.
    let far = Ipv4Addr::new(203, 0, 113, 9);
    assert!(matches!(package.offer(&[far]), Err(Error::NoNetwork)));

    let code = offer(&lab).code().clone();
    let far = changed(&code, 35, &far.octets());
    let start = Instant::now();
    assert!(matches!(
        connect(&far),
        Err(Error::OtherNetwork | Error::NoNetwork)
    ));
    assert!(start.elapsed() < Duration::from_secs(2));
}

const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// What the code holds: version, port, fingerprint, secret, and addresses.
fn bytes_of(code: &Code) -> Vec<u8> {
    let text = code.qr_text();
    let bits: String = text["CARRYON:".len()..]
        .bytes()
        .map(|c| format!("{:05b}", LETTERS.iter().position(|l| *l == c).unwrap()))
        .collect();
    let mut bytes: Vec<u8> = (0..bits.len() / 8)
        .map(|i| u8::from_str_radix(&bits[i * 8..i * 8 + 8], 2).unwrap())
        .collect();
    // The checksum.
    bytes.pop();
    bytes
}

/// The same code with other bytes at one place, and a correct checksum.
fn changed(code: &Code, at: usize, new: &[u8]) -> Code {
    let mut bytes = bytes_of(code);
    bytes[at..at + new.len()].copy_from_slice(new);
    bytes.push(Sha256::digest(&bytes)[0]);
    let bits: String = bytes.iter().map(|b| format!("{b:08b}")).collect();
    let text: String = bits
        .as_bytes()
        .chunks(5)
        .map(|c| {
            let c = std::str::from_utf8(c).unwrap();
            char::from(LETTERS[usize::from_str_radix(&format!("{c:0<5}"), 2).unwrap()])
        })
        .collect();
    text.parse().unwrap()
}
