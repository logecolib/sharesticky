//! The sidecar's lifetime is tied to its parent through stdin: when the app
//! goes away its end of the pipe closes, and the sidecar must exit rather than
//! linger as an orphan holding a network endpoint.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn the_sidecar_exits_when_its_stdin_closes_after_init() {
    // Given a sidecar that has bound its endpoint (init spawns the background
    // tasks that used to keep it alive)
    let mut child = Command::new(env!("CARGO_BIN_EXE_sharesticky-net"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sidecar");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let seed = "11".repeat(32);
    writeln!(stdin, r#"{{"t":"init","seed":"{seed}"}}"#).unwrap();

    let (lines_tx, lines_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = lines_tx.send(line);
        }
    });
    loop {
        let line = lines_rx
            .recv_timeout(READY_TIMEOUT)
            .expect("sidecar did not report ready");
        if line.contains(r#""t":"ready""#) {
            break;
        }
    }

    // When the parent's end of stdin closes
    drop(stdin);

    // Then the sidecar exits on its own, promptly
    let (exit_tx, exit_rx) = mpsc::channel();
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    match exit_rx.recv_timeout(EXIT_TIMEOUT) {
        Ok(status) => assert!(status.unwrap().success(), "sidecar should exit cleanly"),
        Err(_) => {
            // Don't leave the orphan behind for the next run.
            let _ = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).status();
            panic!("sidecar still running {EXIT_TIMEOUT:?} after its stdin closed");
        }
    }
}
