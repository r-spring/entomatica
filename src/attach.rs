//! Watch and type into a held session, send keys, read its screen as text, or stop it.
use crate::board::{Board, Endpoint};
use crate::{home, tty};
use crate::wire::{self, Request};
use anyhow::{ensure, Result};
use std::io::{self, IsTerminal, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const LEAVE: u8 = 0x1d; // Ctrl+] leaves a session running
const LEAVE_WIN32: &[u8] = b"\x1b[221;27;29;1;";
const RESET_TTY: &str = "\x1b[0m\x1b[?25h\x1b[?1049l\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\r\n";

/// Exit code for `attach ID --frames` when the holder is pre-0.19.0 and sends no size.
pub const NO_SIZE: u8 = 3;

enum Ending { Left, Exited(i32), Gone }

fn req(op: &str) -> Request { let mut r = Request::default(); r.op = op.into(); r }
fn ask(db: &Board, id: u32, r: Request) -> Result<(wire::Link, wire::Reply)> { wire::ask(&db.endpoint(id)?, r) }
fn leaves(k: &[u8]) -> bool { k.contains(&LEAVE) || k.windows(LEAVE_WIN32.len()).any(|w| w == LEAVE_WIN32) }
fn parse_exit(b: &[u8]) -> Option<i32> { <[u8; 4]>::try_from(b).ok().map(i32::from_le_bytes) }
fn send_frame(to: &Mutex<wire::Pipe>, tag: u8, data: &[u8]) -> bool {
    to.lock().is_ok_and(|mut p| wire::frame(&mut *p, tag, data).is_ok())
}

fn finish_ending(id: u32, ending: Ending, is_frames: bool) -> u8 {
    match ending {
        Ending::Exited(code) => {
            eprintln!("Task #{id} ended with exit {code}.");
            if is_frames { 0 } else { u8::try_from(code).unwrap_or(1) }
        }
        Ending::Gone => {
            eprintln!("Task #{id}: the session's holder has gone. Check entomatica list.");
            1
        }
        Ending::Left => {
            if is_frames { eprintln!("Left task #{id} running."); }
            else { eprintln!("Left task #{id} running. Come back with  entomatica attach {id}"); }
            0
        }
    }
}

fn pump_recv(
    mut recv: io::BufReader<wire::Pipe>,
    done: mpsc::Sender<Ending>,
    mut on_frame: impl FnMut(u8, &[u8]) -> Option<Ending> + Send + 'static,
) {
    thread::spawn(move || {
        let outcome = loop {
            match wire::next(&mut recv) {
                Ok(Some((tag, payload))) => if let Some(end) = on_frame(tag, &payload) { break end; },
                Ok(None) | Err(_) => break Ending::Gone,
            }
        };
        let _ = done.send(outcome);
    });
}

/// Show a held session in this terminal and pass every key to it. Ctrl+] leaves it running.
pub fn attach(db: &Board, id: u32) -> Result<u8> {
    ensure!(std::env::var_os("ENTOMATICA_TASK").is_none(), "Only the user watches and types into a session");
    home::require(db)?;
    let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
    let (cols, rows) = if terminal { tty::size().unwrap_or((0, 0)) } else { (0, 0) };
    let mut r = req("attach"); r.cols = cols; r.rows = rows;
    let (wire::Link { recv, send }, _) = ask(db, id, r)?;
    let send = Arc::new(Mutex::new(send));
    let raw = terminal.then(tty::Raw::enter).transpose()?;
    let (done, ended) = mpsc::channel::<Ending>();

    // Only forward raw keystrokes from an interactive TTY; non-TTY attach is read-only.
    if terminal {
        let (to, left) = (Arc::clone(&send), done.clone());
        thread::spawn(move || {
            let (mut keys, mut typed) = (tty::Keys::new(), Vec::new());
            loop {
                typed.clear();
                if keys.read(&mut typed).is_err() { break; }
                if leaves(&typed) { let _ = left.send(Ending::Left); break; }
                if !send_frame(&to, wire::INPUT, &typed) { break; }
            }
        });
    }

    if terminal {
        let to = Arc::clone(&send);
        thread::spawn(move || {
            let mut last = (cols, rows);
            loop {
                thread::sleep(Duration::from_millis(300));
                let Some(now) = tty::size().filter(|&s| s != last) else { continue };
                last = now;
                if !send_frame(&to, wire::RESIZE, &wire::size_bytes(now.0, now.1)) { break; }
            }
        });
    }

    let mut screen = tty::Screen::new();
    pump_recv(recv, done, move |tag, bytes| match tag {
        wire::OUTPUT if screen.write(bytes).is_err() => Some(Ending::Gone),
        wire::EXIT => parse_exit(bytes).map(Ending::Exited),
        _ => None,
    });

    let outcome = {
        #[cfg(unix)]
        let _sig_guard = {
            use std::sync::atomic::{AtomicBool, Ordering};
            static RESIZED: AtomicBool = AtomicBool::new(false);
            static TERM: AtomicBool = AtomicBool::new(false);
            extern "C" fn on_winch(_: libc::c_int) { RESIZED.store(true, Ordering::SeqCst); }
            extern "C" fn on_term(_: libc::c_int) { TERM.store(true, Ordering::SeqCst); }
            RESIZED.store(false, Ordering::SeqCst);
            TERM.store(false, Ordering::SeqCst);
            struct Guard(libc::sigaction, libc::sigaction, bool, bool);
            impl Drop for Guard {
                fn drop(&mut self) {
                    // SAFETY: restores previously captured signal handlers.
                    unsafe {
                        if self.2 { libc::sigaction(libc::SIGWINCH, &self.0, std::ptr::null_mut()); }
                        if self.3 { libc::sigaction(libc::SIGTERM, &self.1, std::ptr::null_mut()); }
                    }
                }
            }
            let (mut prev_w, mut prev_t): (libc::sigaction, libc::sigaction) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
            let (ok_w, ok_t) = unsafe {
                let mut nw: libc::sigaction = std::mem::zeroed();
                nw.sa_sigaction = on_winch as *const () as usize;
                nw.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut nw.sa_mask);
                let w = terminal && libc::sigaction(libc::SIGWINCH, &nw, &mut prev_w) == 0;
                let mut nt: libc::sigaction = std::mem::zeroed();
                nt.sa_sigaction = on_term as *const () as usize;
                nt.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut nt.sa_mask);
                let t = libc::sigaction(libc::SIGTERM, &nt, &mut prev_t) == 0;
                (w, t)
            };
            let mut last = (cols, rows);
            let outcome = loop {
                if TERM.load(Ordering::SeqCst) { break Ending::Left; }
                if terminal && RESIZED.swap(false, Ordering::SeqCst) {
                    if let Some(now) = tty::size().filter(|&s| s != last) {
                        last = now;
                        let _ = send_frame(&send, wire::RESIZE, &wire::size_bytes(now.0, now.1));
                    }
                }
                match ended.recv_timeout(Duration::from_millis(100)) {
                    Ok(end) => break end,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break Ending::Gone,
                }
            };
            drop(Guard(prev_w, prev_t, ok_w, ok_t));
            outcome
        };
        #[cfg(not(unix))]
        let _sig_guard = ended.recv().unwrap_or(Ending::Gone);
        _sig_guard
    };
    // Emit RESET_TTY BEFORE dropping `raw` so VT_OUT is still active on Windows conhost.
    if terminal {
        print!("{RESET_TTY}");
        let _ = io::stdout().flush();
    }
    drop(raw);
    Ok(finish_ending(id, outcome, false))
}

/// Framed binary stream for a program that renders the held session itself.
pub fn frames(db: &Board, id: u32, history: u32) -> Result<u8> {
    ensure!(std::env::var_os("ENTOMATICA_TASK").is_none(), "Only the user watches and types into a session");
    home::require(db)?;
    let mut r = req("attach"); r.frames = true; r.history = history;
    let (wire::Link { mut recv, mut send }, _) = ask(db, id, r)?;
    match wire::next(&mut recv) {
        Ok(Some((wire::SIZE, size))) if size.len() == 4 => {
            if wire::frame(&mut io::stdout().lock(), wire::SIZE, &size).is_err() { return Ok(0); }
        }
        Ok(Some(_)) => {
            eprintln!("Task #{id} is held by a command from before 0.19.0, which does not give the session's size. Read it with  entomatica screen {id}, or watch it with  entomatica attach {id}  in a terminal");
            return Ok(NO_SIZE);
        }
        Ok(None) | Err(_) => return Ok(finish_ending(id, Ending::Gone, true)),
    }

    let (done, ended) = mpsc::channel::<Ending>();
    let left = done.clone();
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Ok(Some((tag, payload))) = wire::next(&mut input) {
            let known = tag == wire::INPUT || (tag == wire::RESIZE && payload.len() == 4);
            if known && wire::frame(&mut send, tag, &payload).is_err() { return; }
        }
        let _ = left.send(Ending::Left);
    });
    pump_recv(recv, done, move |tag, payload| {
        let mut out = io::stdout().lock();
        match tag {
            wire::SIZE | wire::HISTORY | wire::OUTPUT => wire::frame(&mut out, tag, payload).is_err().then_some(Ending::Left),
            wire::EXIT => parse_exit(payload).map(|code| {
                let _ = wire::frame(&mut out, wire::EXIT, payload);
                Ending::Exited(code)
            }),
            _ => None,
        }
    });
    Ok(finish_ending(id, ended.recv().unwrap_or(Ending::Gone), true))
}

/// Type into a held session: named keys first, then text, then Enter if asked.
pub fn type_in(db: &Board, id: u32, text: &str, keys: &[String], enter: bool) -> Result<()> {
    ensure!(!text.is_empty() || !keys.is_empty() || enter, "Nothing to type. Use --text, --key or --enter");
    for name in keys { wire::key(name)?; }
    let mut r = req("type"); r.text = text.to_owned(); r.keys = keys.to_vec(); r.enter = enter;
    ask(db, id, r)?;
    Ok(())
}

/// Give a session in Claude Code's panel a line, as the user's next prompt. There is no terminal to
/// type into: the line is left in the board, where the process that owns the session looks every
/// half second. One it has not taken after five is taken back, so that nothing goes in later on.
pub fn type_in_panel(db: &mut Board, id: u32, text: &str) -> Result<()> {
    db.leave_line(id, text)?;
    let until = Instant::now() + Duration::from_secs(5);
    while db.fact(id, "line.left")?.is_some() {
        if Instant::now() >= until {
            ensure!(!db.take_line_back(id)?, "Task #{id}'s session did not take the line, and nothing was sent");
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Type text and Enter into a held session after a pause, without waiting for it to happen.
pub fn type_later(db: &Board, id: u32, text: &str, delay: u64) -> Result<()> {
    let mut r = req("type"); r.text = text.to_owned(); r.enter = true; r.delay = delay;
    ask(db, id, r)?;
    Ok(())
}

/// The last lines of a held session's terminal, as plain text.
pub fn screen(db: &Board, id: u32, lines: u16) -> Result<String> { screen_at(&db.endpoint(id)?, lines) }

/// Same as [`screen`], using an already-resolved endpoint.
pub fn screen_at(endpoint: &Endpoint, lines: u16) -> Result<String> {
    let mut r = req("screen"); r.rows = lines;
    Ok(wire::ask(endpoint, r)?.1.text)
}

/// End a held session and anything it left in its terminal.
pub fn stop(db: &Board, id: u32) -> Result<()> {
    home::require(db)?;
    ask(db, id, req("stop"))?;
    Ok(())
}
