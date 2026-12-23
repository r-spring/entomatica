//! The command that holds a session. One process per task: it owns the task's lock, the terminal
//! the program runs in and a local pipe. Any terminal can then watch, type and stop the session,
//! and the session outlives the terminal or editor that started it. There is no shared server.
use crate::board::{Board, Claim};
use crate::heard;
use crate::provider;
use crate::session::{checkout, plain};
use crate::wire::{self, Link, Reply, Request};
use anyhow::{Context, Result};
use interprocess::local_socket::{prelude::*, Listener};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

// Bounds concurrent socket handler threads and initial request read time.
const MAX_REQUEST_THREADS: usize = 32;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_LINE: u64 = 8 << 20;
// Only classify non-zero exits as startup billing failures before reporting in / early startup.
const STARTUP_BILLING_WINDOW: Duration = Duration::from_secs(120);

struct TypeJob {
    bytes: Vec<u8>,
    enter: bool,
    delay: Duration,
}

struct RequestSlot(Arc<AtomicUsize>);

impl Drop for RequestSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What the starting command hands to the holder, as one JSON line on its input.
#[derive(Serialize, Deserialize, Default)]
pub struct Spec {
    pub id: Option<u32>,
    /// An absolute path. The starting command resolved it from PATH, never from the task's folder.
    pub program: String,
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default)]
    pub unset: Vec<String>,
    /// The attempt the arguments were prepared for. A start that finds another is abandoned.
    #[serde(default)]
    pub attempt: Option<u32>,
    /// The provider's name for the conversation, when the starting command chose it.
    #[serde(default)]
    pub session: Option<String>,
    /// Optional Linux virtual memory cap in MiB (`RLIMIT_AS` via `ulimit -v`, F138).
    #[serde(default)]
    pub memory_limit_mb: Option<u64>,
    pub cols: u16,
    pub rows: u16,
}

/// The holder's one line back: the task it took, or why it could not start.
#[derive(Serialize, Deserialize, Default)]
pub struct Ready {
    pub ok: bool,
    #[serde(default)]
    pub id: u32,
    #[serde(default)]
    pub error: String,
}

enum Msg {
    Output(Vec<u8>),
    Closed,
    Exited(Option<i32>),
    Join {
        id: u64,
        to: SyncSender<Vec<u8>>,
        cols: u16,
        rows: u16,
        frames: bool,
        history: usize,
    },
    Leave(u64),
    Input(Vec<u8>),
    Resize(u16, u16),
    Screen(usize, Sender<String>),
    Stop(Sender<Result<(), String>>),
}

// A program asking where the cursor is waits for an answer. The holder is the terminal of record,
// so it answers from its own screen and keeps the question from reaching attached terminals, which
// would each answer again.
const QUESTION: &[u8] = b"\x1b[6n";

#[derive(Default)]
struct Questions {
    matched: usize,
}

impl Questions {
    fn strip(&mut self, input: &[u8], out: &mut Vec<u8>) -> usize {
        let mut found = 0;
        for &byte in input {
            if byte == QUESTION[self.matched] {
                self.matched += 1;
                if self.matched == QUESTION.len() {
                    found += 1;
                    self.matched = 0;
                }
                continue;
            }
            out.extend_from_slice(&QUESTION[..self.matched]);
            self.matched = 0;
            if byte == QUESTION[0] {
                self.matched = 1;
            } else {
                out.push(byte);
            }
        }
        found
    }
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.clamp(4, 500),
        cols: cols.clamp(20, 1000),
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn cells(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n.max(1)).unwrap_or(NonZeroU16::MIN)
}

// The last lines of the terminal as plain text, reaching back into what has scrolled away.
fn text(parser: &mut vt100::Parser, lines: usize) -> String {
    let (rows, cols) = parser.screen().size();
    let (rows, cols) = (usize::from(rows.get()), cols.get());
    let mut offset = lines.max(rows) - rows;
    let mut all: Vec<String> = Vec::new();
    loop {
        parser.screen_mut().set_scrollback(offset);
        offset = parser.screen().scrollback();
        let below = offset.saturating_sub(rows);
        let take = if offset == 0 { rows } else { offset - below };
        all.extend(parser.screen().rows(0, cols).take(take));
        if offset == 0 {
            break;
        }
        offset = below;
    }
    parser.screen_mut().set_scrollback(0);
    while all.last().is_some_and(|l| l.trim().is_empty()) {
        all.pop();
    }
    let skip = all.len().saturating_sub(lines.max(1));
    all[skip..]
        .iter()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

// Everything a terminal needs to show the session as it stands, for one that has just attached.
fn picture(parser: &vt100::Parser) -> Vec<u8> {
    let screen = parser.screen();
    let mut out = Vec::new();
    if screen.alternate_screen() {
        out.extend_from_slice(b"\x1b[?1049h");
    }
    out.extend_from_slice(screen.state_formatted().as_bytes());
    out
}

// Up to `wanted` of the lines that have scrolled off the top, oldest first, each in its colours
// and ending in a reset and CR LF. Then one LF fewer than the screen has rows, which in a terminal
// of the session's size pushes them all into its scrollback before the picture clears the screen.
// Empty when nothing has scrolled off, or a full-screen program has the alternate screen.
fn history(parser: &mut vt100::Parser, wanted: usize) -> Vec<u8> {
    let (rows, cols) = parser.screen().size();
    let (rows, cols) = (usize::from(rows.get()), cols.get());
    let mut offset = wanted.min(parser.screen().scrollback_len());
    let mut out = Vec::new();
    if offset == 0 {
        return out;
    }
    while offset > 0 {
        // Scrolled back by `offset`, the top row shown is that many lines above the screen.
        parser.screen_mut().set_scrollback(offset);
        let take = offset.min(rows);
        for row in 0..take {
            line(parser.screen(), row as u16, cols, &mut out);
        }
        offset -= take;
    }
    parser.screen_mut().set_scrollback(0);
    out.extend(std::iter::repeat_n(b'\n', rows.saturating_sub(1)));
    out
}

fn line(screen: &vt100::Screen, row: u16, cols: u16, out: &mut Vec<u8>) {
    let shown = |col: u16| {
        screen.cell(row, col).is_some_and(|c| {
            c.has_contents() || c.bgcolor() != vt100::Color::Default || c.inverse()
        })
    };
    let end = (0..cols).rev().find(|&col| shown(col)).map_or(0, |col| col + 1);
    let mut last = String::new();
    for col in 0..end {
        let Some(cell) = screen.cell(row, col) else { break };
        if cell.is_wide_continuation() {
            continue;
        }
        let mut sgr = String::from("\x1b[0");
        let colour = |sgr: &mut String, colour: vt100::Color, base: u8| match colour {
            vt100::Color::Default => {}
            vt100::Color::Idx(n) if n < 8 => sgr.push_str(&format!(";{}", base + n)),
            vt100::Color::Idx(n) if n < 16 => sgr.push_str(&format!(";{}", base + 60 + n - 8)),
            vt100::Color::Idx(n) => sgr.push_str(&format!(";{};5;{n}", base + 8)),
            vt100::Color::Rgb(r, g, b) => sgr.push_str(&format!(";{};2;{r};{g};{b}", base + 8)),
        };
        colour(&mut sgr, cell.fgcolor(), 30);
        colour(&mut sgr, cell.bgcolor(), 40);
        for (on, code) in [
            (cell.bold(), ";1"),
            (cell.dim(), ";2"),
            (cell.italic(), ";3"),
            (cell.underline(), ";4"),
            (cell.inverse(), ";7"),
        ] {
            if on {
                sgr.push_str(code);
            }
        }
        sgr.push('m');
        if sgr != last {
            out.extend_from_slice(sgr.as_bytes());
            last = sgr;
        }
        let text = cell.contents();
        out.extend_from_slice(if text.is_empty() { b" " } else { text.as_bytes() });
    }
    out.extend_from_slice(b"\x1b[0m\r\n");
}

fn serve(listener: Listener, token: String, main: Sender<Msg>) {
    // Serialize "type" delivery so concurrent text + optional Enter never interleave.
    let (type_tx, type_rx) = mpsc::channel::<TypeJob>();
    let main_for_type = main.clone();
    thread::spawn(move || {
        for job in type_rx {
            if !job.delay.is_zero() {
                thread::sleep(job.delay);
            }
            if main_for_type.send(Msg::Input(job.bytes)).is_err() {
                break;
            }
            if job.enter {
                // A full-screen program reads a pasted block and the Enter after it as one
                // paste unless the Enter arrives by itself.
                thread::sleep(Duration::from_millis(150));
                if main_for_type.send(Msg::Input(b"\r".to_vec())).is_err() {
                    break;
                }
            }
        }
    });

    let active = Arc::new(AtomicUsize::new(0));
    let mut next_id = 0u64;
    for mut stream in listener.incoming().flatten() {
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_REQUEST_THREADS {
            active.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        next_id += 1;
        let slot = RequestSlot(Arc::clone(&active));
        let (id, token, main, type_tx) = (next_id, token.clone(), main.clone(), type_tx.clone());
        thread::spawn(move || {
            let _slot = slot;
            // Enforce a short read timeout before token validation (effective on Unix; Windows
            // named pipes return Unsupported and ignore it).
            let _ = stream.set_recv_timeout(Some(REQUEST_READ_TIMEOUT));
            let (request, leftover) = {
                let mut reader = BufReader::new(&mut stream);
                let mut text = String::new();
                let n = (&mut reader)
                    .take(MAX_REQUEST_LINE)
                    .read_line(&mut text)
                    .unwrap_or(0);
                if n == 0 || !text.ends_with('\n') {
                    return;
                }
                let Ok(req) = serde_json::from_str::<Request>(&text) else {
                    return;
                };
                let leftover = reader.buffer().to_vec();
                (req, leftover)
            };
            let _ = stream.set_recv_timeout(None);
            let mut link = Link::new(stream);
            let refuse = |link: &mut Link, error: &str| {
                let _ = link.say(&Reply {
                    error: error.to_owned(),
                    ..Reply::default()
                });
            };
            if request.token != token {
                return refuse(&mut link, "Wrong session key");
            }
            match request.op.as_str() {
                "type" => {
                    let mut bytes = Vec::new();
                    for name in &request.keys {
                        match wire::key(name) {
                            Ok(k) => bytes.extend_from_slice(k),
                            Err(e) => return refuse(&mut link, &e.to_string()),
                        }
                    }
                    bytes.extend_from_slice(request.text.as_bytes());
                    let job = TypeJob {
                        bytes,
                        enter: request.enter,
                        delay: Duration::from_millis(request.delay.min(30_000)),
                    };
                    if type_tx.send(job).is_err() {
                        return refuse(&mut link, "The session has ended");
                    }
                    // The caller is answered first: it may be a hook its own program is waiting on.
                    let _ = link.say(&Reply {
                        ok: true,
                        ..Reply::default()
                    });
                }
                "screen" => {
                    let (to, from) = mpsc::channel();
                    let lines = usize::from(request.rows.max(1));
                    if main.send(Msg::Screen(lines, to)).is_err() {
                        return refuse(&mut link, "The session has ended");
                    }
                    match from.recv_timeout(Duration::from_secs(10)) {
                        Ok(text) => {
                            let _ = link.say(&Reply {
                                ok: true,
                                text,
                                ..Reply::default()
                            });
                        }
                        Err(_) => refuse(&mut link, "The session has ended"),
                    }
                }
                "stop" => {
                    let (to, from) = mpsc::channel();
                    if main.send(Msg::Stop(to)).is_err() {
                        return refuse(&mut link, "The session has ended");
                    }
                    match from.recv_timeout(Duration::from_secs(10)) {
                        Ok(Ok(())) => {
                            let _ = link.say(&Reply {
                                ok: true,
                                ..Reply::default()
                            });
                        }
                        Ok(Err(e)) => refuse(&mut link, &e),
                        Err(_) => refuse(&mut link, "The session has ended"),
                    }
                }
                "attach" => {
                    // A slow or stalled terminal must never hold the session back, so each one
                    // has its own bounded queue and is dropped when it falls too far behind.
                    let (to, from) = mpsc::sync_channel::<Vec<u8>>(1024);
                    if link
                        .say(&Reply {
                            ok: true,
                            ..Reply::default()
                        })
                        .is_err()
                    {
                        return;
                    }
                    let Link { recv, send } = link;
                    let mut recv = Cursor::new(leftover).chain(recv);
                    if main
                        .send(Msg::Join {
                            id,
                            to,
                            cols: request.cols,
                            rows: request.rows,
                            frames: request.frames,
                            history: request.history as usize,
                        })
                        .is_err()
                    {
                        return;
                    }
                    let writer = thread::spawn(move || write_out(send, from));
                    while let Ok(Some((tag, payload))) = wire::next(&mut recv) {
                        let sent = match tag {
                            wire::INPUT => main.send(Msg::Input(payload)),
                            wire::RESIZE if payload.len() == 4 => main.send(Msg::Resize(
                                u16::from_le_bytes([payload[0], payload[1]]),
                                u16::from_le_bytes([payload[2], payload[3]]),
                            )),
                            _ => Ok(()),
                        };
                        if sent.is_err() {
                            break;
                        }
                    }
                    let _ = main.send(Msg::Leave(id));
                    let _ = writer.join();
                }
                _ => refuse(&mut link, "Unknown request"),
            }
        });
    }
}

fn write_out(mut send: wire::Pipe, from: Receiver<Vec<u8>>) {
    for message in from {
        if send.write_all(&message).is_err() || send.flush().is_err() {
            break;
        }
    }
}

fn framed(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    let _ = wire::frame(&mut out, tag, payload);
    out
}

struct Session {
    master: Option<Box<dyn MasterPty + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    parser: vt100::Parser,
    questions: Questions,
    clients: Vec<(u64, SyncSender<Vec<u8>>)>,
}

impl Session {
    fn tell(&mut self, message: Vec<u8>) {
        self.clients
            .retain(|(_, to)| match to.try_send(message.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
            });
    }

    fn input(&mut self, bytes: &[u8]) {
        if let Some(writer) = self.writer.as_mut() {
            let _ = writer.write_all(bytes);
            let _ = writer.flush();
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        let size = size(cols, rows);
        if let Some(master) = self.master.as_ref() {
            let _ = master.resize(size);
        }
        self.parser.set_size(cells(size.rows), cells(size.cols));
        // The last size set wins, and every attached client is told it. A terminal attached the
        // ordinary way passes the frame over and keeps following its own window.
        let frame = self.size_frame();
        self.tell(frame);
    }

    fn size_frame(&self) -> Vec<u8> {
        let (rows, cols) = self.parser.screen().size();
        framed(wire::SIZE, &wire::size_bytes(cols.get(), rows.get()))
    }

    fn output(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        let mut shown = Vec::with_capacity(bytes.len());
        for _ in 0..self.questions.strip(bytes, &mut shown) {
            let (row, col) = self.parser.screen().cursor_position();
            self.input(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
        }
        if !shown.is_empty() {
            self.tell(framed(wire::OUTPUT, &shown));
        }
    }
}

/// Take a task, run its program in a terminal this process owns and serve it until it ends.
/// `ready` is told once, as soon as the outcome of starting is known.
pub fn hold(db: &mut Board, spec: Spec, ready: &mut dyn FnMut(Ready)) -> Result<u8> {
    let fail = |ready: &mut dyn FnMut(Ready), error: &anyhow::Error| {
        ready(Ready {
            error: format!("{error:#}"),
            ..Ready::default()
        });
    };
    let claim = match db.claim(spec.id) {
        Ok(claim) => claim,
        Err(e) => {
            fail(ready, &e);
            return Err(e);
        }
    };
    let (main, inbox) = mpsc::channel::<Msg>();
    let prepared = match spec.attempt {
        Some(expected) if expected != claim.attempt => Err(anyhow::anyhow!(
            "Task #{} changed while it was starting. Nothing was started. Try again",
            claim.id
        )),
        _ => Ok(()),
    };
    let opened = prepared.and_then(|()| {
        if let Some(name) = &spec.session {
            db.set_session(claim.id, name)?;
        }
        open(db, &claim, &spec, &main)
    });
    let (mut session, plan) = match opened {
        Ok(opened) => opened,
        Err(e) => {
            fail(ready, &e);
            db.finished(&claim, None)
                .context("Start failed and the task needs manual resolution")?;
            if let Some(name) = &spec.session {
                db.forget_failed(claim.id, name)?;
            }
            return Err(e);
        }
    };
    ready(Ready {
        ok: true,
        id: claim.id,
        ..Ready::default()
    });
    // A session that tells the board nothing itself is followed in its program's own record.
    let follower = plan.map(|plan| plan.follow(&db.project, claim.id, claim.attempt));

    let started_at = Instant::now();
    let mut code = None;
    let mut exited: Option<Instant> = None;
    loop {
        // Once the program has gone, wait only briefly for the last of its output.
        let message = match exited {
            None => inbox.recv().ok(),
            Some(at) => match inbox
                .recv_timeout(Duration::from_secs(2).saturating_sub(at.elapsed()))
            {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
            },
        };
        match message {
            None | Some(Msg::Closed) if exited.is_some() => break,
            None => break,
            Some(Msg::Closed) => {}
            Some(Msg::Output(bytes)) => session.output(&bytes),
            Some(Msg::Exited(status)) => {
                code = status;
                exited = Some(Instant::now());
                // Closing the terminal ends anything the program left attached to it, and on
                // Windows it is also what lets the last output through.
                session.writer = None;
                #[cfg(windows)]
                {
                    session.master = None;
                }
            }
            Some(Msg::Join {
                id,
                to,
                cols,
                rows,
                frames,
                history: wanted,
            }) => {
                // A program that draws the session takes the size it has; a terminal brings its
                // own, and the clients already attached are told.
                if frames {
                    let _ = to.try_send(session.size_frame());
                    let lines = history(&mut session.parser, wanted);
                    if !lines.is_empty() {
                        let _ = to.try_send(framed(wire::HISTORY, &lines));
                    }
                } else {
                    session.resize(cols, rows);
                }
                let _ = to.try_send(framed(wire::OUTPUT, &picture(&session.parser)));
                session.clients.push((id, to));
            }
            Some(Msg::Leave(id)) => session.clients.retain(|(known, _)| *known != id),
            Some(Msg::Input(bytes)) => session.input(&bytes),
            Some(Msg::Resize(cols, rows)) => session.resize(cols, rows),
            Some(Msg::Screen(lines, to)) => {
                let _ = to.send(text(&mut session.parser, lines));
            }
            Some(Msg::Stop(to)) => {
                let result = db.stopping(&claim).map_err(|e| format!("{e:#}"));
                if result.is_ok() {
                    // The answer from kill is not used: portable-pty 0.9 reports failure on
                    // Windows exactly when it succeeds. The program's exit is what is believed,
                    // and closing the terminal ends whatever it left attached there.
                    let _ = session.killer.kill();
                    session.writer = None;
                    #[cfg(windows)]
                    {
                        session.master = None;
                    }
                }
                let _ = to.send(result);
            }
        }
    }
    // The last of the program's own record is read while the board still has the session.
    drop(follower);
    if code.unwrap_or(1) != 0 && started_at.elapsed() <= STARTUP_BILLING_WINDOW {
        let began: Option<i64> = db
            .conn()
            .query_row(
                "SELECT began FROM tasks WHERE id=?1 AND attempt=?2",
                rusqlite::params![claim.id, claim.attempt],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        if began.is_none() {
            let _ = crate::session::start_failed(db, claim.id, text(&mut session.parser, 200).as_bytes(), code);
        }
    }
    db.finished(&claim, code)?;
    if let Some(name) = &spec.session {
        db.forget_failed(claim.id, name)?;
    }
    // The board now says the session is over, so give the task up at once. A start that follows
    // straight away must not find it still owned while this process says its goodbyes.
    drop(claim);
    let exit = code.unwrap_or(1);
    session.tell(framed(wire::EXIT, &exit.to_le_bytes()));
    // Give attached terminals a moment to read the ending before the pipe goes.
    thread::sleep(Duration::from_millis(200));
    Ok(u8::try_from(exit).unwrap_or(1))
}

fn open(db: &Board, claim: &Claim, spec: &Spec, main: &Sender<Msg>) -> Result<(Session, Option<heard::Plan>)> {
    let cwd = plain(&checkout(&db.project, claim)?);
    let size = size(spec.cols, spec.rows);
    let pair = native_pty_system()
        .openpty(size)
        .context("Could not open a terminal for the session")?;
    #[cfg(target_os = "linux")]
    let mut command = if let Some(mb) = spec.memory_limit_mb.filter(|mb| *mb > 0) {
        let kb = mb.saturating_mul(1024);
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "ulimit -v \"$1\" && shift && exec \"$@\"", "sh", &kb.to_string(), &spec.program]);
        cmd.args(&spec.args);
        cmd
    } else {
        let mut cmd = CommandBuilder::new(&spec.program);
        cmd.args(&spec.args);
        cmd
    };
    #[cfg(not(target_os = "linux"))]
    let mut command = {
        let mut cmd = CommandBuilder::new(&spec.program);
        cmd.args(&spec.args);
        cmd
    };
    command.cwd(&cwd);
    for name in &spec.unset {
        command.env_remove(name);
    }
    for (name, value) in provider::identity(db, claim.id, claim.attempt) {
        command.env(name, value);
    }
    for (name, value) in &spec.env {
        command.env(name, value);
    }
    // The way in is published before the program starts: its first act may be a hook that asks
    // for the task's prompt to be typed.
    let endpoint = wire::endpoint()?;
    let listener = wire::listen(&endpoint)?;
    db.publish(claim, &endpoint)?;
    // Before the program starts, for its start is when its record may begin.
    let plan = spec
        .attempt
        .and_then(|_| heard::Plan::new(db, claim.id, &spec.args, &cwd));
    let mut child = pair
        .slave
        .spawn_command(command)
        .with_context(|| format!("Unable to start {}", spec.program))?;
    drop(pair.slave);
    let killer = child.clone_killer();
    let pid = child.process_id().unwrap_or(0);
    let mut reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;

    let mut last_err = None;
    for retry in 0..3u64 {
        match db.running(claim, pid, spec.attempt.is_some()) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(error) => {
                last_err = Some(error);
                if retry < 2 {
                    thread::sleep(Duration::from_millis(50 * (retry + 1)));
                }
            }
        }
    }
    if let Some(error) = last_err {
        // A busy store cannot be allowed to orphan an already started session.
        eprintln!("Task #{}: could not record the process. {error:#}", claim.id);
    }

    let to = main.clone();
    thread::spawn(move || {
        let mut buffer = [0u8; 16384];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to.send(Msg::Output(buffer[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = to.send(Msg::Closed);
    });
    let to = main.clone();
    thread::spawn(move || {
        let status = loop {
            match child.wait() {
                Ok(status) => break Some(status.exit_code() as i32),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break None,
            }
        };
        let _ = to.send(Msg::Exited(status));
    });
    let (to, token) = (main.clone(), endpoint.token.clone());
    thread::spawn(move || serve(listener, token, to));

    let session = Session {
        master: Some(pair.master),
        writer: Some(writer),
        killer,
        parser: vt100::Parser::new(cells(size.rows), cells(size.cols), 5000),
        questions: Questions::default(),
        clients: Vec::new(),
    };
    Ok((session, plan))
}
