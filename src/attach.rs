//! What any terminal can do with a session the command holds: watch and type, send keys, read the
//! screen as text, and stop it.
use crate::board::{Board, Endpoint};
use crate::tty;
use crate::wire::{self, Request};
use anyhow::{ensure, Result};
use std::io::{self, IsTerminal, Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

// Ctrl+] leaves a session running and gives the terminal back, as telnet and ssh users expect.
const LEAVE: u8 = 0x1d;
// The same key as a Windows terminal reports it in win32-input-mode: key 221, character 29, down.
const LEAVE_WIN32: &[u8] = b"\x1b[221;27;29;1;";

fn leaves(keys: &[u8]) -> bool {
    keys.contains(&LEAVE) || keys.windows(LEAVE_WIN32.len()).any(|w| w == LEAVE_WIN32)
}

/// Show a held session in this terminal and pass every key to it. Closing the terminal, or
/// Ctrl+], leaves the session running.
pub fn attach(db: &Board, id: u32) -> Result<u8> {
    let endpoint = db.endpoint(id)?;
    let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
    let (cols, rows) = if terminal {
        tty::size().unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    let (link, _) = wire::ask(
        &endpoint,
        Request {
            op: "attach".into(),
            cols,
            rows,
            ..Request::default()
        },
    )?;
    let wire::Link { mut recv, send } = link;
    let send = Arc::new(Mutex::new(send));
    // Without a terminal on both sides this is a plain pipe, for a client that draws the session
    // itself: bytes in are keys, bytes out are the screen.
    let raw = if terminal {
        Some(tty::Raw::enter()?)
    } else {
        None
    };

    let to = Arc::clone(&send);
    thread::spawn(move || {
        if terminal {
            let mut keys = tty::Keys::new();
            let mut typed = Vec::new();
            loop {
                typed.clear();
                if keys.read(&mut typed).is_err() {
                    break;
                }
                if leaves(&typed) {
                    break;
                }
                let Ok(mut pipe) = to.lock() else { break };
                if wire::frame(&mut *pipe, wire::INPUT, &typed).is_err() {
                    break;
                }
            }
        } else {
            let mut buffer = [0u8; 4096];
            let mut input = io::stdin().lock();
            loop {
                match input.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let Ok(mut pipe) = to.lock() else { break };
                        if wire::frame(&mut *pipe, wire::INPUT, &buffer[..n]).is_err() {
                            break;
                        }
                    }
                }
            }
        }
        // A terminal that sent the leave key, or lost its keyboard, is done. A plain pipe whose
        // input has ended still wants the rest of the output.
        if terminal {
            LEFT.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });

    if terminal {
        let to = Arc::clone(&send);
        thread::spawn(move || {
            let mut last = (cols, rows);
            loop {
                thread::sleep(Duration::from_millis(300));
                let Some(now) = tty::size() else { continue };
                if now == last {
                    continue;
                }
                last = now;
                let mut payload = [0u8; 4];
                payload[..2].copy_from_slice(&now.0.to_le_bytes());
                payload[2..].copy_from_slice(&now.1.to_le_bytes());
                let Ok(mut pipe) = to.lock() else { break };
                if wire::frame(&mut *pipe, wire::RESIZE, &payload).is_err() {
                    break;
                }
            }
        });
    }

    // The reading side blocks on the pipe, so the leave key is noticed by a watcher that ends the
    // process once the terminal is back to normal.
    let (done, ended) = std::sync::mpsc::channel::<Option<i32>>();
    thread::spawn(move || {
        let mut screen = tty::Screen::new();
        let code = loop {
            match wire::next(&mut recv) {
                Ok(Some((wire::OUTPUT, bytes))) => {
                    if screen.write(&bytes).is_err() {
                        break None;
                    }
                }
                Ok(Some((wire::EXIT, bytes))) if bytes.len() == 4 => {
                    break Some(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break None,
            }
        };
        let _ = done.send(code);
    });
    let outcome = loop {
        match ended.recv_timeout(Duration::from_millis(100)) {
            Ok(code) => break Some(code),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if LEFT.load(std::sync::atomic::Ordering::SeqCst) {
                    break None;
                }
            }
            Err(_) => break Some(None),
        }
    };
    drop(raw);
    if terminal {
        // Leave the session's colours, cursor shape and alternate screen behind.
        print!("\x1b[0m\x1b[?25h\x1b[?1049l\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\r\n");
        let _ = io::stdout().flush();
    }
    match outcome {
        Some(Some(code)) => {
            eprintln!("Task #{id} ended with exit {code}.");
            Ok(u8::try_from(code).unwrap_or(1))
        }
        Some(None) => {
            eprintln!("Task #{id}: the session's holder has gone. Check entomatica list.");
            Ok(1)
        }
        None => {
            eprintln!("Left task #{id} running. Come back with  entomatica attach {id}");
            Ok(0)
        }
    }
}

static LEFT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What `attach ID --frames` ends with when the session's holder is from before 0.19.0, which
/// gives no size. Nothing has been written to the output by then.
pub const NO_SIZE: u8 = 3;

enum Ending {
    Left,
    Exited(i32),
    Gone,
}

/// A held session for a program that draws it: frames over this command's own input and output.
/// Out: `S` the size, first and after every change; `H` once, the lines that scrolled off, when
/// asked for; `O` the picture and then what the session writes; `X` its exit code. In: `I` keys
/// and `R` a new size. A frame with a tag it does not know is passed over, both ways. Closing the
/// input leaves the session running.
pub fn frames(db: &Board, id: u32, history: u32) -> Result<u8> {
    let (link, _) = wire::ask(
        &db.endpoint(id)?,
        Request {
            op: "attach".into(),
            frames: true,
            history,
            ..Request::default()
        },
    )?;
    let wire::Link { mut recv, mut send } = link;
    let mut out = io::stdout().lock();
    // A holder that knows frames sends the size first. One from before sends the picture first.
    match wire::next(&mut recv) {
        Ok(Some((wire::SIZE, size))) if size.len() == 4 => {
            if wire::frame(&mut out, wire::SIZE, &size).is_err() {
                return Ok(0);
            }
        }
        Ok(Some(_)) => {
            eprintln!(
                "Task #{id} is held by a command from before 0.19.0, which does not give the session's size. Read it with  entomatica screen {id}, or watch it with  entomatica attach {id}  in a terminal"
            );
            return Ok(NO_SIZE);
        }
        Ok(None) | Err(_) => {
            eprintln!("Task #{id}: the session's holder has gone. Check entomatica list.");
            return Ok(1);
        }
    }
    drop(out);

    let (done, ended) = std::sync::mpsc::channel::<Ending>();
    let left = done.clone();
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Ok(Some((tag, payload))) = wire::next(&mut input) {
            let known = match tag {
                wire::INPUT => true,
                wire::RESIZE => payload.len() == 4,
                _ => false,
            };
            if known && wire::frame(&mut send, tag, &payload).is_err() {
                break;
            }
        }
        let _ = left.send(Ending::Left);
    });
    thread::spawn(move || {
        let mut out = io::stdout().lock();
        let ending = loop {
            match wire::next(&mut recv) {
                Ok(Some((tag @ (wire::SIZE | wire::HISTORY | wire::OUTPUT), payload))) => {
                    if wire::frame(&mut out, tag, &payload).is_err() {
                        break Ending::Left;
                    }
                }
                Ok(Some((wire::EXIT, payload))) if payload.len() == 4 => {
                    let code = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    let _ = wire::frame(&mut out, wire::EXIT, &payload);
                    break Ending::Exited(code);
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break Ending::Gone,
            }
        };
        let _ = done.send(ending);
    });
    // The session goes on when the client leaves: the pipe to the holder closes with this process.
    Ok(match ended.recv().unwrap_or(Ending::Gone) {
        Ending::Left => {
            eprintln!("Left task #{id} running.");
            0
        }
        Ending::Exited(code) => {
            eprintln!("Task #{id} ended with exit {code}.");
            0
        }
        Ending::Gone => {
            eprintln!("Task #{id}: the session's holder has gone. Check entomatica list.");
            1
        }
    })
}

/// Type into a held session: named keys first, then text, then Enter if asked.
pub fn type_in(db: &Board, id: u32, text: &str, keys: &[String], enter: bool) -> Result<()> {
    ensure!(
        !text.is_empty() || !keys.is_empty() || enter,
        "Nothing to type. Use --text, --key or --enter"
    );
    for name in keys {
        wire::key(name)?;
    }
    wire::ask(
        &db.endpoint(id)?,
        Request {
            op: "type".into(),
            text: text.to_owned(),
            keys: keys.to_vec(),
            enter,
            ..Request::default()
        },
    )?;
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
    wire::ask(
        &db.endpoint(id)?,
        Request {
            op: "type".into(),
            text: text.to_owned(),
            enter: true,
            delay,
            ..Request::default()
        },
    )?;
    Ok(())
}

/// The last lines of a held session's terminal, as plain text.
pub fn screen(db: &Board, id: u32, lines: u16) -> Result<String> {
    screen_at(&db.endpoint(id)?, lines)
}

/// The same, for a caller that has already found the way in and must not keep the board waiting
/// while the holder answers.
pub fn screen_at(endpoint: &Endpoint, lines: u16) -> Result<String> {
    let (_, reply) = wire::ask(
        endpoint,
        Request {
            op: "screen".into(),
            rows: lines,
            ..Request::default()
        },
    )?;
    Ok(reply.text)
}

/// End a held session. The program and anything it left in its terminal are closed.
pub fn stop(db: &Board, id: u32) -> Result<()> {
    wire::ask(
        &db.endpoint(id)?,
        Request {
            op: "stop".into(),
            ..Request::default()
        },
    )?;
    Ok(())
}
