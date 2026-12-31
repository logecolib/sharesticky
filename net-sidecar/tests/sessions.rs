//! Two real sidecars: the app learns when a session with a peer opens and
//! closes, because frames sent before a session exists are dropped, so that is
//! the moment to run a catch-up.
//!
//! Uses the real network (iroh discovery and relays), like the app does.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const SESSION_TIMEOUT: Duration = Duration::from_secs(30);
/// A peer quitting should be noticed promptly, not after an idle timeout.
const HANG_UP_TIMEOUT: Duration = Duration::from_secs(5);

struct Sidecar {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    id: String,
}

impl Sidecar {
    fn start(seed_byte: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_sharesticky-net"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sidecar");
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        writeln!(stdin, r#"{{"t":"init","seed":"{}"}}"#, seed_byte.repeat(32)).unwrap();

        let (tx, lines) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });

        let mut sidecar = Self { child, stdin: Some(stdin), lines, id: String::new() };
        let ready = sidecar.wait_for(r#""t":"ready""#, READY_TIMEOUT).expect("sidecar did not report ready");
        sidecar.id = ready.split(r#""id":""#).nth(1).unwrap().trim_end_matches(['"', '}']).to_string();
        sidecar
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    /// The first line containing `needle` within `timeout`.
    fn wait_for(&self, needle: &str, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(line) if line.contains(needle) => return Some(line),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
        None
    }

    /// Close stdin, which makes the sidecar quit.
    fn quit(&mut self) {
        self.stdin.take();
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn both_ends_hear_when_a_session_opens_and_when_it_closes() {
    let mut a = Sidecar::start("21");
    let b = Sidecar::start("22");

    // A dials B. A has a session as soon as it is connected...
    a.send(&format!(r#"{{"t":"dial","peer":"{}"}}"#, b.id));
    a.wait_for(&format!(r#"{{"t":"connected","peer":"{}"}}"#, b.id), SESSION_TIMEOUT)
        .expect("A did not report its session with B");

    // ...and B once A first speaks on it.
    a.send(&format!(r#"{{"t":"send","peer":"{}","frame":"aGk="}}"#, b.id));
    b.wait_for(&format!(r#"{{"t":"connected","peer":"{}"}}"#, a.id), SESSION_TIMEOUT)
        .expect("B did not report its session with A");
    b.wait_for(r#""frame":"aGk=""#, SESSION_TIMEOUT).expect("B did not receive A's frame");

    // When A quits, B hears about it promptly.
    a.quit();
    b.wait_for(&format!(r#"{{"t":"disconnected","peer":"{}"}}"#, a.id), HANG_UP_TIMEOUT)
        .expect("B did not notice A hang up");
}
