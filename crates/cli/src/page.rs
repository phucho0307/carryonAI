//! A page in the browser of this computer. It shows what is going on, asks,
//! and uses the camera. Other computers cannot open it, and neither can other
//! pages, or other people who use this computer.

use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use carryon_core::Error;
use carryon_core::share::Code;
use serde_json::{Value, json};
use tiny_http::{Header, Method, Request, Response, Server};

const HTML: &str = include_str!("../assets/page.html");
const STYLE: &str = include_str!("../assets/page.css");
const SCRIPT: &str = include_str!("../assets/page.js");
/// Larger than every picture that the page sends.
const MAX_BODY: u64 = 4 << 20;
const MAX_WIDTH: usize = 1920;

/// What a person did on the page.
pub enum Input {
    Code(Code),
    Answer(bool),
}

pub struct Page {
    shared: Arc<Shared>,
    inputs: Receiver<Input>,
    link: String,
}

struct Shared {
    port: u16,
    /// Opens the page once. It is visible to other people on this computer
    /// while the browser starts.
    link: String,
    /// What the page then uses.
    key: String,
    state: Mutex<State>,
}

struct State {
    number: u64,
    view: Value,
    /// The last one that the page has.
    delivered: u64,
    link_used: bool,
    /// The link was used twice, so someone else may have the page.
    closed: bool,
}

fn random() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::NoRandomness)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Takes the same time wherever the difference is.
fn same(a: &str, b: &str) -> bool {
    let pairs = a.bytes().zip(b.bytes());
    a.len() == b.len() && pairs.fold(0, |sum, (a, b)| sum | (a ^ b)) == 0
}

/// Opens the same port for both kinds of address that `localhost` can mean, so
/// that no other program can answer on one of them.
fn listen() -> Result<(u16, Vec<TcpListener>)> {
    for _ in 0..20 {
        let first = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = first.local_addr()?.port();
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
            Ok(second) => return Ok((port, vec![first, second])),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {}
            // This computer does not use the other kind.
            Err(_) => return Ok((port, vec![first])),
        }
    }
    Err(anyhow!("no port is free"))
}

impl Page {
    pub fn new() -> Result<Self> {
        let (port, listeners) = listen().context("could not start the page for the browser")?;
        let shared = Arc::new(Shared {
            port,
            link: random()?,
            key: random()?,
            state: Mutex::new(State {
                number: 0,
                view: json!({"view": "busy", "title": "Starting…", "text": "", "percent": null}),
                delivered: 0,
                link_used: false,
                closed: false,
            }),
        });
        let (sender, inputs) = mpsc::channel();
        for listener in listeners {
            let server = Server::from_listener(listener, None)
                .map_err(|e| anyhow!("could not start the page for the browser: {e}"))?;
            let (shared, sender) = (Arc::clone(&shared), sender.clone());
            thread::spawn(move || {
                for request in server.incoming_requests() {
                    shared.answer(request, &sender);
                }
            });
        }
        Ok(Self {
            link: format!("http://localhost:{port}/{}", shared.link),
            shared,
            inputs,
        })
    }

    /// Works once.
    pub fn link(&self) -> &str {
        &self.link
    }

    /// Shows something else.
    pub fn show(&self, view: Value) {
        let mut state = self.shared.state();
        state.number += 1;
        state.view = view;
    }

    /// Drops what was entered before, which was not meant for the next question.
    pub fn forget_inputs(&self) {
        while self.inputs.try_recv().is_ok() {}
    }

    /// Waits for the person. `None` when nothing happened in time.
    pub fn input(&self, wait: Duration) -> Result<Option<Input>> {
        let input = self.inputs.recv_timeout(wait).ok();
        if self.shared.state().closed {
            return Err(anyhow!(
                "the page was opened twice, so it was closed for safety. Run the command again"
            ));
        }
        Ok(input)
    }

    /// Gives the page a moment to get the last message.
    pub fn close(&self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            let state = self.shared.state();
            if !state.link_used || state.closed || state.delivered == state.number {
                return;
            }
            drop(state);
            thread::sleep(Duration::from_millis(50));
        }
    }
}

type Reply = Response<std::io::Cursor<Vec<u8>>>;

fn reply(status: u16, kind: &str, body: impl Into<Vec<u8>>) -> Reply {
    let mut reply = Response::from_data(body).with_status_code(status);
    for (name, value) in [
        ("Content-Type", kind),
        (
            "Content-Security-Policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
        ("Cache-Control", "no-store"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
        ("Cross-Origin-Opener-Policy", "same-origin"),
        ("Permissions-Policy", "camera=(self), microphone=()"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
    ] {
        // All of these are valid.
        if let Ok(header) = Header::from_bytes(name, value) {
            reply.add_header(header);
        }
    }
    reply
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    let found = request.headers().iter().find(|h| h.field.equiv(name));
    found.map(|h| h.value.as_str())
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        // The state is complete after every change.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answer(&self, mut request: Request, inputs: &Sender<Input>) {
        let reply = self
            .decide(&mut request, inputs)
            .unwrap_or_else(|status| reply(status, "text/plain", ""));
        // The page may be closed by now.
        let _ = request.respond(reply);
    }

    fn decide(&self, request: &mut Request, inputs: &Sender<Input>) -> Result<Reply, u16> {
        // A page from the internet can point its own name to this computer.
        let port = self.port;
        let hosts = [format!("localhost:{port}"), format!("127.0.0.1:{port}")];
        let host = header(request, "Host").ok_or(400u16)?;
        if !hosts.iter().any(|h| h == host) {
            return Err(403);
        }
        let own = |origin: &str| hosts.iter().any(|h| origin == format!("http://{h}"));
        if !header(request, "Origin").is_none_or(own) {
            return Err(403);
        }
        let path = request.url().to_owned();
        if *request.method() == Method::Get {
            // These are the same for everyone and hold nothing private.
            return Ok(match path.as_str() {
                "/page.css" => reply(200, "text/css; charset=utf-8", STYLE),
                "/page.js" => reply(200, "text/javascript; charset=utf-8", SCRIPT),
                "/favicon.ico" => return Err(404),
                _ => reply(200, "text/html; charset=utf-8", HTML),
            });
        }
        if *request.method() != Method::Post {
            return Err(405);
        }
        let key = header(request, "X-Carryon").unwrap_or_default().to_owned();
        if path != "/open" && (!same(&key, &self.key) || self.state().closed) {
            return Err(403);
        }
        let mut body = Vec::new();
        let read = request.as_reader().take(MAX_BODY).read_to_end(&mut body);
        if read.map_err(|_| 400u16)? as u64 == MAX_BODY {
            return Err(413);
        }
        let text = || String::from_utf8(body.clone()).map_err(|_| 400u16);
        match path.split('/').collect::<Vec<_>>()[..] {
            ["", "open"] => {
                if !same(&text()?, &self.link) {
                    return Err(403);
                }
                let mut state = self.state();
                if state.link_used {
                    state.closed = true;
                    return Err(403);
                }
                state.link_used = true;
                Ok(reply(200, "text/plain", self.key.as_str()))
            }
            ["", "state"] => {
                let seen = text()?;
                let mut state = self.state();
                state.delivered = state.number;
                let view = if seen == state.number.to_string() {
                    Value::Null
                } else {
                    let mut view = state.view.clone();
                    view["number"] = state.number.into();
                    view
                };
                Ok(reply(200, "application/json", view.to_string()))
            }
            ["", "answer", number] => {
                let state = self.state();
                if state.view["view"] == "ask" && number == state.number.to_string() {
                    // The program ends when nobody is waiting for it.
                    let _ = inputs.send(Input::Answer(body == b"yes"));
                }
                Ok(reply(200, "text/plain", ""))
            }
            ["", "code"] => {
                self.take_code(text()?.parse(), inputs);
                Ok(reply(200, "text/plain", ""))
            }
            ["", "frame", width] => {
                let width = width.parse().map_err(|_| 400u16)?;
                if self.state().view["view"] == "scan"
                    && let Some(code) = find_code(&body, width)
                {
                    self.take_code(code, inputs);
                }
                Ok(reply(200, "text/plain", ""))
            }
            _ => Err(404),
        }
    }

    fn take_code(&self, code: Result<Code, Error>, inputs: &Sender<Input>) {
        match code {
            Ok(code) => {
                let _ = inputs.send(Input::Code(code));
            }
            Err(e) => {
                let mut state = self.state();
                let problem = Value::from(sentence(&e.to_string()));
                if state.view["view"] == "scan" && state.view["problem"] != problem {
                    state.view["problem"] = problem;
                    state.number += 1;
                }
            }
        }
    }
}

/// With a capital letter and a full stop.
pub fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|c| c.to_uppercase().to_string());
    format!("{}{}.", first.unwrap_or_default(), letters.as_str())
}

/// Looks for a code in a grey picture. Other QR codes do not count.
pub fn find_code(grey: &[u8], width: usize) -> Option<Result<Code, Error>> {
    if width == 0 || width > MAX_WIDTH || !grey.len().is_multiple_of(width) {
        return None;
    }
    let height = grey.len() / width;
    let mut picture =
        rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| grey[y * width + x]);
    let found = picture.detect_grids();
    let mut texts = found.iter().filter_map(|g| g.decode().ok());
    texts.find_map(|(_, text)| match text.parse() {
        Ok(code) => Some(Ok(code)),
        Err(Error::NewerCode) => Some(Err(Error::NewerCode)),
        Err(_) => None,
    })
}

/// Whether a browser on this screen is likely to work.
pub fn has_screen() -> bool {
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if is_set("SSH_CONNECTION") {
        return false;
    }
    cfg!(any(windows, target_os = "macos")) || is_set("DISPLAY") || is_set("WAYLAND_DISPLAY")
}

/// Asks the system to show a link. Whether that worked cannot be known.
pub fn open_browser(link: &str) -> bool {
    let (program, arguments): (_, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    let mut command = Command::new(program);
    command.args(arguments).arg(link);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpStream;

    use super::*;

    /// Invented: port 51234 at 192.168.1.23.
    const CODE: &str = "CARRYON:07424C1H68SK8D9P6WW3JRB2CDJ6ASK6C5NPA83KCNHQ4SBM41T6AY3MR2M025YX";

    /// Sends a request like a browser, or like something else.
    fn ask(page: &Page, host: &str, request: &str, headers: &str, body: &str) -> (u16, String) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, page.shared.port)).unwrap();
        let length = body.len();
        write!(
            stream,
            "{request} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: \
             {length}\r\n{headers}\r\n{body}"
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
        let body = answer.split_once("\r\n\r\n").unwrap().1.to_owned();
        (status, body)
    }

    fn host(page: &Page) -> String {
        format!("localhost:{}", page.shared.port)
    }

    fn post(page: &Page, path: &str, key: &str, body: &str) -> (u16, String) {
        let headers = format!("X-Carryon: {key}\r\n");
        ask(page, &host(page), &format!("POST {path}"), &headers, body)
    }

    fn open(page: &Page) -> (u16, String) {
        let link = page.link().rsplit('/').next().unwrap().to_owned();
        post(page, "/open", "", &link)
    }

    #[test]
    fn only_the_one_who_opened_the_link_gets_anything() {
        let page = Page::new().unwrap();
        page.show(json!({"view": "ask", "title": "private"}));
        let link = page.link().rsplit('/').next().unwrap().to_owned();
        for (path, key) in [("/state", ""), ("/state", &*link), ("/answer/1", "x")] {
            assert_eq!(post(&page, path, key, "yes"), (403, String::new()));
        }
        assert_eq!(post(&page, "/open", "", "wrong").0, 403);
        assert_eq!(post(&page, "/open", "", "").0, 403);
        // The page itself shows nothing private.
        let html = ask(&page, &host(&page), &format!("GET /{link}"), "", "").1;
        assert!(html.contains("<html") && !html.contains("private"));

        let (status, key) = open(&page);
        assert_eq!(status, 200);
        assert!(post(&page, "/state", &key, "-1").1.contains("private"));
        assert_eq!(post(&page, "/state", &key, "1").1, "null");
        assert!(page.input(Duration::ZERO).unwrap().is_none());

        // Someone else has the link too, so nobody can go on.
        assert_eq!(open(&page).0, 403);
        assert_eq!(post(&page, "/state", &key, "-1").0, 403);
        assert_eq!(post(&page, "/answer/1", &key, "yes").0, 403);
        assert!(page.input(Duration::ZERO).is_err());
    }

    #[test]
    fn other_pages_are_refused() {
        let page = Page::new().unwrap();
        let key = open(&page).1;
        let port = page.shared.port;
        for host in ["evil.example", "localhost", &format!("evil.example:{port}")] {
            assert_eq!(ask(&page, host, "GET /", "", "").0, 403, "{host}");
        }
        for origin in ["http://evil.example", "null", "http://localhost:1"] {
            let headers = format!("X-Carryon: {key}\r\nOrigin: {origin}\r\n");
            let answer = ask(&page, &host(&page), "POST /state", &headers, "-1");
            assert_eq!(answer.0, 403, "{origin}");
        }
        let headers = format!("X-Carryon: {key}\r\nOrigin: http://{}\r\n", host(&page));
        assert_eq!(
            ask(&page, &host(&page), "POST /state", &headers, "-1").0,
            200
        );
        assert_eq!(ask(&page, &host(&page), "PUT /state", &headers, "").0, 405);
    }

    #[test]
    fn an_answer_only_counts_for_its_question() {
        let page = Page::new().unwrap();
        let key = open(&page).1;
        page.show(json!({"view": "ask", "title": "one"}));
        page.show(json!({"view": "ask", "title": "two"}));
        post(&page, "/answer/1", &key, "yes");
        assert!(page.input(Duration::ZERO).unwrap().is_none());
        post(&page, "/answer/2", &key, "yes");
        let input = page.input(Duration::ZERO).unwrap();
        assert!(matches!(input, Some(Input::Answer(true))));
        page.show(json!({"view": "busy", "title": "three"}));
        post(&page, "/answer/3", &key, "yes");
        assert!(page.input(Duration::ZERO).unwrap().is_none());
    }

    #[test]
    fn a_typed_code_can_be_corrected() {
        let page = Page::new().unwrap();
        let key = open(&page).1;
        page.show(json!({"view": "scan", "title": "Scan"}));
        post(&page, "/code", &key, "hello");
        assert!(page.input(Duration::ZERO).unwrap().is_none());
        assert!(
            post(&page, "/state", &key, "1")
                .1
                .contains("typing mistake")
        );
    }

    /// A picture of a QR code, darker and less sharp than a real one.
    fn picture(text: &str) -> (Vec<u8>, usize) {
        let code = qrcode::QrCode::new(text).unwrap();
        let (size, scale, edge) = (code.width(), 5, 60);
        let width = size * scale + edge * 2;
        let colors = code.to_colors();
        let mut out = vec![150u8; width * width];
        for y in 0..size * scale {
            for x in 0..size * scale {
                if colors[y / scale * size + x / scale] == qrcode::Color::Dark {
                    out[(y + edge) * width + x + edge] = 60;
                }
            }
        }
        (out, width)
    }

    #[test]
    fn finds_only_its_own_codes() {
        let (grey, width) = picture("https://example.com/");
        assert!(find_code(&grey, width).is_none());
        assert!(find_code(&[], 0).is_none());
        assert!(find_code(&[0; 10], 3).is_none());
        assert!(find_code(&[0; 10], 5000).is_none());
        let (grey, width) = picture(CODE);
        let code = find_code(&grey, width).unwrap().unwrap();
        assert_eq!(code.qr_text(), CODE);
    }
}
