//! Password / SSH passphrase prompts inside vegit (like lazygit).
//!
//! git and ssh run `$GIT_ASKPASS` / `$SSH_ASKPASS` with the prompt as argument and read the
//! answer from its stdout. We point both at our own executable; that child process connects back
//! to the running TUI over a localhost socket (works the same on macOS and Windows), the TUI shows
//! a popup, and the answer goes back the same way. A random token keeps other local programs out.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};

pub struct Ask {
    pub prompt: String,
    pub reply: Sender<Option<String>>,
}

/// Start the server. Returns the value for `VEGIT_ASKPASS` and the channel of incoming prompts.
pub fn serve() -> Option<(String, Receiver<Ask>)> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let addr = listener.local_addr().ok()?;
    let token = token();
    let (tx, rx) = mpsc::channel::<Ask>();
    let tok = token.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            let tok = tok.clone();
            std::thread::spawn(move || handle(stream, &tok, &tx));
        }
    });
    Some((format!("{addr} {token}"), rx))
}

fn handle(stream: TcpStream, token: &str, tx: &Sender<Ask>) {
    let Ok(read_half) = stream.try_clone() else { return };
    let mut r = BufReader::new(read_half);
    let mut line = String::new();
    if r.read_line(&mut line).is_err() || line.trim_end() != token {
        return;
    }
    let mut prompt = String::new();
    if r.read_line(&mut prompt).is_err() {
        return;
    }
    let (rtx, rrx) = mpsc::channel();
    if tx.send(Ask { prompt: prompt.trim_end().to_string(), reply: rtx }).is_err() {
        return;
    }
    let answer = rrx.recv().ok().flatten();
    let mut w = stream;
    let _ = match answer {
        Some(a) => writeln!(w, "1{a}"),
        None => writeln!(w, "0"),
    };
}

fn token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.write_u32(std::process::id());
    format!("{:016x}{:016x}", h.finish(), RandomState::new().build_hasher().finish())
}

/// Client side: we were started by git / ssh as the askpass program. Prints the answer and
/// returns the exit code (non-zero = cancelled).
pub fn client(addr_token: &str, prompt: &str) -> i32 {
    let Some((addr, token)) = addr_token.split_once(' ') else { return 1 };
    let Ok(mut s) = TcpStream::connect(addr) else { return 1 };
    if writeln!(s, "{token}").is_err() || writeln!(s, "{}", prompt.replace('\n', " ")).is_err() {
        return 1;
    }
    let mut r = BufReader::new(s);
    let mut line = String::new();
    if r.read_line(&mut line).is_err() {
        return 1;
    }
    let line = line.trim_end_matches(['\r', '\n']);
    match line.strip_prefix('1') {
        Some(answer) => {
            println!("{answer}");
            0
        }
        None => 1,
    }
}
