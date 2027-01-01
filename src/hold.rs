//! Session holder: one process per task owning the lock, PTY, and local control pipe so any
//! terminal can attach, type, read screen text, or stop it across terminal restarts.
use crate::board::{Board, Claim, Endpoint};
use crate::session::{checkout, plain};
use crate::util::redact::zeroize_string;
use crate::wire::{self, Link, Reply, Request};
use crate::{heard, provider};
use anyhow::{Context, Result};
use interprocess::local_socket::{prelude::*, Listener, Stream};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const MAX_CONTROL_THREADS: usize = 16;
const MAX_ATTACH_CLIENTS: usize = 8;
const MAX_TYPE_QUEUE: usize = 32;
const MAX_INBOX: usize = 1024;
const MAX_TYPE_TEXT: usize = 512 << 10;
const MAX_TYPE_KEYS: usize = 256;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const PRE_AUTH_LIMIT: u64 = 4096;
const MAX_AUTH_REQUEST_LINE: u64 = 1 << 20;
const MAX_HISTORY_BYTES: usize = 4 << 20;
const STARTUP_BILLING_WINDOW: Duration = Duration::from_secs(120);
const QUESTION: &[u8] = b"\x1b[6n";

struct TypeJob { bytes: Vec<u8>, enter: bool, delay: Duration }
struct SlotGuard(Arc<AtomicUsize>);
impl Drop for SlotGuard { fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); } }

struct SecretToken(String);
impl Drop for SecretToken { fn drop(&mut self) { zeroize_string(&mut self.0); } }

/// JSON line handed from the starter to the holder over stdin.
#[derive(Serialize, Deserialize, Default)]
pub struct Spec {
    pub id: Option<u32>, pub program: String, pub args: Vec<String>,
    #[serde(default)] pub env: Vec<(String, String)>, #[serde(default)] pub unset: Vec<String>,
    #[serde(default)] pub attempt: Option<u32>, #[serde(default)] pub session: Option<String>,
    #[serde(default)] pub memory_limit_mb: Option<u64>,
    #[serde(default)] pub delegation_holder: Option<u32>,
    pub cols: u16, pub rows: u16,
}

/// JSON line sent back once the holder knows whether startup succeeded.
#[derive(Serialize, Deserialize, Default)]
pub struct Ready { pub ok: bool, #[serde(default)] pub id: u32, #[serde(default)] pub error: String }

enum Msg {
    Output(Vec<u8>), Closed, Exited(Option<i32>, Option<String>), Leave(u64), Input(Vec<u8>), Resize(u16, u16),
    Join { id: u64, to: SyncSender<Vec<u8>>, cols: u16, rows: u16, frames: bool, history: usize },
    Screen(usize, Sender<String>), Stop(Sender<Result<(), String>>, Receiver<()>),
}

#[derive(Default)]
struct Questions { matched: usize }
impl Questions {
    fn strip(&mut self, input: &[u8], out: &mut Vec<u8>) -> usize {
        let mut found = 0;
        for &b in input {
            if b == QUESTION[self.matched] {
                self.matched += 1;
                if self.matched == QUESTION.len() { found += 1; self.matched = 0; }
                continue;
            }
            out.extend_from_slice(&QUESTION[..self.matched]);
            self.matched = usize::from(b == QUESTION[0]);
            if self.matched == 0 { out.push(b); }
        }
        found
    }
}

fn pty_size(cols: u16, rows: u16) -> PtySize { PtySize { rows: rows.clamp(4, 500), cols: cols.clamp(20, 1000), pixel_width: 0, pixel_height: 0 } }
fn cells(n: u16) -> NonZeroU16 { NonZeroU16::new(n.max(1)).unwrap_or(NonZeroU16::MIN) }
fn framed(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len().min(wire::LARGEST) + 5);
    let _ = wire::frame(&mut out, tag, &payload[..payload.len().min(wire::LARGEST)]);
    out
}

fn send_chunked(to: &SyncSender<Vec<u8>>, tag: u8, data: &[u8]) {
    if data.is_empty() { return; }
    for chunk in data.chunks(wire::CHUNK) {
        if to.try_send(framed(tag, chunk)).is_err() { break; }
    }
}

fn text(parser: &mut vt100::Parser, lines: usize) -> String {
    let (r, c) = parser.screen().size();
    let (rows, cols) = (usize::from(r.get()), c.get());
    let (mut offset, mut all) = (lines.max(rows) - rows, Vec::new());
    loop {
        parser.screen_mut().set_scrollback(offset);
        offset = parser.screen().scrollback();
        let below = offset.saturating_sub(rows);
        all.extend(parser.screen().rows(0, cols).take(if offset == 0 { rows } else { offset - below }));
        if offset == 0 { break; }
        offset = below;
    }
    parser.screen_mut().set_scrollback(0);
    while all.last().is_some_and(|l| l.trim().is_empty()) { all.pop(); }
    let skip = all.len().saturating_sub(lines.max(1));
    all[skip..].iter().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n")
}

fn picture(parser: &vt100::Parser) -> Vec<u8> {
    let screen = parser.screen();
    let formatted = screen.state_formatted();
    let mut out = Vec::with_capacity(formatted.len() + 8);
    if screen.alternate_screen() { out.extend_from_slice(b"\x1b[?1049h"); }
    out.extend_from_slice(formatted.as_bytes());
    out
}

fn push_color(sgr: &mut String, colour: vt100::Color, base: u8) {
    match colour {
        vt100::Color::Default => {}
        vt100::Color::Idx(n) if n < 8 => { let _ = write!(sgr, ";{}", base + n); }
        vt100::Color::Idx(n) if n < 16 => { let _ = write!(sgr, ";{}", base + 52 + n); }
        vt100::Color::Idx(n) => { let _ = write!(sgr, ";{};5;{n}", base + 8); }
        vt100::Color::Rgb(r, g, b) => { let _ = write!(sgr, ";{};2;{r};{g};{b}", base + 8); }
    }
}

fn line(screen: &vt100::Screen, row: u16, cols: u16, out: &mut Vec<u8>, sgr: &mut String, last: &mut String) {
    let end = (0..cols).rev()
        .find(|&col| screen.cell(row, col).is_some_and(|c| c.has_contents() || c.bgcolor() != vt100::Color::Default || c.inverse()))
        .map_or(0, |col| col + 1);
    last.clear();
    for col in 0..end {
        let Some(cell) = screen.cell(row, col) else { break };
        if cell.is_wide_continuation() { continue; }
        sgr.clear();
        sgr.push_str("\x1b[0");
        push_color(sgr, cell.fgcolor(), 30);
        push_color(sgr, cell.bgcolor(), 40);
        for (on, code) in [(cell.bold(), ";1"), (cell.dim(), ";2"), (cell.italic(), ";3"), (cell.underline(), ";4"), (cell.inverse(), ";7")] {
            if on { sgr.push_str(code); }
        }
        sgr.push('m');
        if *sgr != *last { out.extend_from_slice(sgr.as_bytes()); last.clear(); last.push_str(sgr); }
        let c = cell.contents();
        out.extend_from_slice(if c.is_empty() { b" " } else { c.as_bytes() });
    }
    out.extend_from_slice(b"\x1b[0m\r\n");
}

fn history(parser: &mut vt100::Parser, wanted: usize) -> Vec<u8> {
    if parser.screen().alternate_screen() { return Vec::new(); }
    let (r, c) = parser.screen().size();
    let (rows, cols) = (usize::from(r.get()), c.get());
    let mut offset = wanted.min(parser.screen().scrollback_len());
    if offset == 0 { return Vec::new(); }
    let (mut out, mut sgr, mut last) = (Vec::new(), String::with_capacity(48), String::with_capacity(48));
    while offset > 0 {
        parser.screen_mut().set_scrollback(offset);
        let take = offset.min(rows);
        for row in 0..take {
            line(parser.screen(), row as u16, cols, &mut out, &mut sgr, &mut last);
            if out.len() > MAX_HISTORY_BYTES {
                // Keep the most recent lines by trimming from the front at a newline boundary.
                let drop_at = out.len() - MAX_HISTORY_BYTES;
                let cut = out[drop_at..].iter().position(|&b| b == b'\n').map_or(drop_at, |nl| drop_at + nl + 1);
                out.drain(..cut);
            }
        }
        offset -= take;
    }
    parser.screen_mut().set_scrollback(0);
    out.extend(std::iter::repeat_n(b'\n', rows.saturating_sub(1)));
    out
}

fn send_reply(link: &mut Link, res: Result<String, String>) -> bool {
    let r = match res { Ok(text) => Reply { ok: true, text, ..Reply::default() }, Err(error) => Reply { ok: false, error, ..Reply::default() } };
    link.say(&r).is_ok()
}
fn ask_main<T>(main: &SyncSender<Msg>, msg: impl FnOnce(Sender<T>) -> Msg) -> Option<T> {
    let (to, from) = mpsc::channel();
    main.send(msg(to)).ok()?;
    from.recv_timeout(Duration::from_secs(10)).ok()
}

/// Checks whether a JSON request prefix (<= 4 KiB) already carries the valid `"token"` field
/// so unauthenticated connections can never allocate beyond [`PRE_AUTH_LIMIT`].
fn prefix_has_valid_token(prefix: &str, expected: &str) -> bool {
    let Some(pos) = prefix.find("\"token\"") else { return false };
    let Some(rest) = prefix[pos + 7..].trim_start().strip_prefix(':').map(str::trim_start).and_then(|s| s.strip_prefix('"')) else { return false };
    let Some(end) = rest.find('"') else { return false };
    !rest[..end].contains('\\') && wire::ct_eq(&rest.as_bytes()[..end], expected.as_bytes())
}

fn handle_client(
    mut stream: Stream,
    id: u64,
    token: &str,
    main: &SyncSender<Msg>,
    type_tx: &SyncSender<TypeJob>,
    control_slot: SlotGuard,
    attach_active: &Arc<AtomicUsize>,
) {
    if wire::verify_peer(&stream).is_err() { return; }
    let _ = stream.set_recv_timeout(Some(REQUEST_READ_TIMEOUT));
    let _ = stream.set_send_timeout(Some(REQUEST_WRITE_TIMEOUT));
    let (req, leftover) = {
        let mut rdr = BufReader::new(&mut stream);
        let mut buf = String::new();
        let n = (&mut rdr).take(PRE_AUTH_LIMIT).read_line(&mut buf).unwrap_or(0);
        if n == 0 { return; }
        if !buf.ends_with('\n') {
            if !prefix_has_valid_token(&buf, token) {
                thread::sleep(Duration::from_millis(50));
                return;
            }
            let extra = MAX_AUTH_REQUEST_LINE.saturating_sub(buf.len() as u64);
            let more = (&mut rdr).take(extra).read_line(&mut buf).unwrap_or(0);
            if more == 0 || !buf.ends_with('\n') { return; }
        }
        let Ok(req) = serde_json::from_str::<Request>(&buf) else { return };
        (req, rdr.buffer().to_vec())
    };
    let _ = stream.set_recv_timeout(None);
    let mut link = Link::new(stream);
    if !wire::ct_eq(req.token.as_bytes(), token.as_bytes()) {
        thread::sleep(Duration::from_millis(50));
        send_reply(&mut link, Err("Wrong session key".into()));
        return;
    }
    let ended = || "The session has ended".to_owned();
    match req.op.as_str() {
        "type" => {
            let res = if req.text.len() > MAX_TYPE_TEXT || req.keys.len() > MAX_TYPE_KEYS {
                Err("Type payload exceeds size limit".into())
            } else {
                req.keys.iter().try_fold(Vec::new(), |mut b, k| {
                    b.extend_from_slice(wire::key(k).map_err(|e| e.to_string())?);
                    Ok(b)
                }).and_then(|mut bytes| {
                    bytes.extend_from_slice(req.text.as_bytes());
                    let job = TypeJob { bytes, enter: req.enter, delay: Duration::from_millis(req.delay.min(30_000)) };
                    match type_tx.try_send(job) {
                        Ok(()) => Ok(String::new()),
                        Err(TrySendError::Full(_)) => Err("Too many queued type requests. Wait a moment and try again".into()),
                        Err(TrySendError::Disconnected(_)) => Err(ended()),
                    }
                })
            };
            send_reply(&mut link, res);
        }
        "screen" => { send_reply(&mut link, ask_main(main, |to| Msg::Screen(usize::from(req.rows.max(1)), to)).ok_or_else(ended)); }
        "stop" => {
            // The session's process ends soon after it agrees to stop. It waits for this to be dropped, so that
            // whoever asked reads the answer and not a closed pipe.
            let (answering, answered) = mpsc::channel();
            send_reply(&mut link, ask_main(main, |to| Msg::Stop(to, answered)).unwrap_or_else(|| Err(ended())).map(|()| String::new()));
            drop(answering);
        }
        "attach" => {
            if attach_active.fetch_add(1, Ordering::AcqRel) >= MAX_ATTACH_CLIENTS {
                attach_active.fetch_sub(1, Ordering::AcqRel);
                send_reply(&mut link, Err("Too many attached terminals on this session".into()));
                return;
            }
            let _attach_slot = SlotGuard(Arc::clone(attach_active));
            // Free the short-lived control RPC slot once authenticated as an attach client so
            // long-lived terminals can never starve stop/screen/type requests.
            drop(control_slot);
            let (to, from) = mpsc::sync_channel::<Vec<u8>>(1024);
            if !send_reply(&mut link, Ok(String::new())) { return; }
            let Link { recv, mut send } = link;
            let mut recv = Cursor::new(leftover).chain(recv);
            if main.send(Msg::Join { id, to, cols: req.cols, rows: req.rows, frames: req.frames, history: req.history as usize }).is_err() { return; }
            let writer = thread::spawn(move || {
                for m in from {
                    if send.write_all(&m).is_err() || send.flush().is_err() { break; }
                }
                // Wake the blocked reader immediately when kicked (lagging) or on write error.
                wire::shutdown_pipe(&send);
            });
            while let Ok(Some((tag, p))) = wire::next(&mut recv) {
                let sent = match tag {
                    wire::INPUT => main.send(Msg::Input(p)),
                    wire::RESIZE if p.len() == 4 => main.send(Msg::Resize(u16::from_le_bytes([p[0], p[1]]), u16::from_le_bytes([p[2], p[3]]))),
                    _ => Ok(()),
                };
                if sent.is_err() { break; }
            }
            let _ = main.send(Msg::Leave(id));
            let _ = writer.join();
        }
        _ => { send_reply(&mut link, Err("Unknown request".into())); }
    }
}

fn serve(listener: Listener, token: SecretToken, main: SyncSender<Msg>) {
    let (type_tx, type_rx) = mpsc::sync_channel::<TypeJob>(MAX_TYPE_QUEUE);
    let main_t = main.clone();
    thread::spawn(move || {
        for job in type_rx {
            if !job.delay.is_zero() { thread::sleep(job.delay); }
            if main_t.send(Msg::Input(job.bytes)).is_err() { break; }
            if job.enter {
                thread::sleep(Duration::from_millis(150));
                if main_t.send(Msg::Input(b"\r".to_vec())).is_err() { break; }
            }
        }
    });
    let control_active = Arc::new(AtomicUsize::new(0));
    let attach_active = Arc::new(AtomicUsize::new(0));
    let token = Arc::new(token);
    let mut next_id = 0u64;
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted) => {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc_err) if cfg!(unix) && matches!(libc_err, 23 | 24)) => {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(_) => break,
        };
        if control_active.fetch_add(1, Ordering::AcqRel) >= MAX_CONTROL_THREADS {
            control_active.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        next_id += 1;
        let slot = SlotGuard(Arc::clone(&control_active));
        let (id, token, main, type_tx, attach_active) = (next_id, Arc::clone(&token), main.clone(), type_tx.clone(), Arc::clone(&attach_active));
        thread::spawn(move || handle_client(stream, id, &token.0, &main, &type_tx, slot, &attach_active));
    }
}

struct Session {
    master: Option<Box<dyn MasterPty + Send>>, writer: Option<Box<dyn Write + Send>>,
    killer: Box<dyn ChildKiller + Send + Sync>, child_pid: u32, child_start: Option<u64>,
    parser: vt100::Parser, questions: Questions, clients: Vec<(u64, SyncSender<Vec<u8>>)>,
    endpoint: Endpoint, _watching: Option<crate::procs::Watching>,
}

impl Drop for Session {
    fn drop(&mut self) { wire::cleanup_endpoint(&self.endpoint); }
}

impl Session {
    fn close_pty(&mut self) { self.writer = None; #[cfg(windows)] { self.master = None; } }
    fn kill_tree(&mut self, still_running: bool) {
        if !still_running { return; }
        if self.child_pid > 1 {
            let verified = self.child_start.is_none_or(|st| crate::program::process_start(self.child_pid) == Some(st));
            if verified {
                #[cfg(unix)]
                if let Ok(pgid) = libc::pid_t::try_from(self.child_pid) {
                    let mut desc = crate::program::family(self.child_pid);
                    let alive = |p: libc::pid_t, st: Option<u64>| match st {
                        Some(expected) => crate::program::started_at(p) == Some(expected),
                        // SAFETY: signal 0 probes existence only.
                        None => unsafe { libc::kill(p, 0) == 0 },
                    };
                    let is_leader = unsafe { libc::getpgid(pgid) } == pgid;
                    let group_safe = || {
                        is_leader
                            && self.child_start.is_none_or(|expected| {
                                crate::program::started_at(pgid).is_none_or(|actual| actual == expected)
                            })
                    };
                    // SAFETY: PTY child runs in its own session/process group; verified start time.
                    unsafe {
                        if group_safe() { libc::kill(-pgid, libc::SIGTERM); }
                        libc::kill(pgid, libc::SIGTERM);
                    }
                    for &(dp, st) in &desc {
                        if alive(dp, st) { unsafe { libc::kill(dp, libc::SIGTERM); } }
                    }
                    let deadline = Instant::now() + Duration::from_millis(400);
                    while Instant::now() < deadline
                        && (alive(pgid, self.child_start)
                            || desc.iter().any(|&(dp, st)| alive(dp, st))
                            || (group_safe() && unsafe { libc::kill(-pgid, 0) == 0 }))
                    {
                        thread::sleep(Duration::from_millis(20));
                    }
                    // Re-scan descendants of any still-living leader or child before escalating to SIGKILL.
                    let mut extra = Vec::new();
                    if alive(pgid, self.child_start) { extra.extend(crate::program::family(self.child_pid)); }
                    for &(dp, st) in &desc {
                        if alive(dp, st) {
                            if let Ok(u) = u32::try_from(dp) { extra.extend(crate::program::family(u)); }
                        }
                    }
                    for item in extra { if !desc.contains(&item) { desc.push(item); } }
                    if group_safe() {
                        // SAFETY: PGID still belongs to the original group even if the leader exited.
                        unsafe { libc::kill(-pgid, libc::SIGKILL); }
                    }
                    if alive(pgid, self.child_start) {
                        unsafe { libc::kill(pgid, libc::SIGKILL); }
                    }
                    for &(dp, st) in &desc {
                        if alive(dp, st) { unsafe { libc::kill(dp, libc::SIGKILL); } }
                    }
                }
                #[cfg(windows)]
                crate::finish::kill_pid_tree(self.child_pid);
            }
        }
        let _ = self.killer.kill();
    }
    fn tell(&mut self, msg: Vec<u8>) { self.clients.retain(|(_, to)| !matches!(to.try_send(msg.clone()), Err(TrySendError::Full(_) | TrySendError::Disconnected(_)))); }
    fn input(&mut self, bytes: &[u8]) { if let Some(w) = self.writer.as_mut() { let _ = w.write_all(bytes); let _ = w.flush(); } }
    fn size_frame(&self) -> Vec<u8> { let (r, c) = self.parser.screen().size(); framed(wire::SIZE, &wire::size_bytes(c.get(), r.get())) }
    fn resize(&mut self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 { return; }
        let s = pty_size(cols, rows);
        if let Some(m) = self.master.as_ref() { let _ = m.resize(s); }
        self.parser.set_size(cells(s.rows), cells(s.cols));
        self.tell(self.size_frame());
    }
    fn output(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        let mut shown = Vec::with_capacity(bytes.len());
        for _ in 0..self.questions.strip(bytes, &mut shown) {
            let (row, col) = self.parser.screen().cursor_position();
            self.input(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
        }
        if !shown.is_empty() { for chunk in shown.chunks(wire::CHUNK) { self.tell(framed(wire::OUTPUT, chunk)); } }
    }
}

/// Take a task, run its program in an owned PTY, and serve it until exit.
pub fn hold(db: &mut Board, spec: Spec, ready: &mut dyn FnMut(Ready)) -> Result<u8> {
    let fail = |r: &mut dyn FnMut(Ready), e: &anyhow::Error| r(Ready { error: format!("{e:#}"), ..Ready::default() });
    let claim = match db.claim_with_delegation(spec.id, spec.delegation_holder) {
        Ok(c) => c,
        Err(e) => { fail(ready, &e); return Err(e); }
    };
    let (main, inbox) = mpsc::sync_channel::<Msg>(MAX_INBOX);
    let opened = (|| -> Result<_> {
        anyhow::ensure!(spec.attempt.is_none_or(|a| a == claim.attempt), "Task #{} changed while it was starting. Nothing was started. Try again", claim.id);
        if let Some(name) = &spec.session { db.set_session(claim.id, name)?; }
        open(db, &claim, &spec, &main)
    })();
    let (mut session, plan) = match opened {
        Ok(o) => o,
        Err(e) => {
            fail(ready, &e);
            db.finished(&claim, None).context("Start failed and the task needs manual resolution")?;
            if let Some(name) = &spec.session { db.forget_failed(claim.id, name)?; }
            return Err(e);
        }
    };
    ready(Ready { ok: true, id: claim.id, ..Ready::default() });
    let follower = plan.map(|p| p.with_pid(session.child_pid).follow(&db.project, claim.id, claim.attempt));

    let (started_at, mut code, mut signal, mut exited, mut closed) = (Instant::now(), None, None::<String>, None::<Instant>, false);
    let mut answers: Vec<Receiver<()>> = Vec::new();
    loop {
        let msg = match exited {
            None => inbox.recv().ok(),
            Some(at) => inbox.recv_timeout(Duration::from_secs(2).saturating_sub(at.elapsed())).ok(),
        };
        match msg {
            None => break,
            Some(Msg::Closed) if exited.is_some() => break,
            Some(Msg::Closed) => { closed = true; }
            Some(Msg::Output(b)) => session.output(&b),
            Some(Msg::Exited(st, sig)) => {
                code = st;
                signal = sig;
                exited = Some(Instant::now());
                session.close_pty();
                if closed { break; }
            }
            Some(Msg::Join { id, to, cols, rows, frames, history: wanted }) => {
                if frames {
                    let _ = to.try_send(session.size_frame());
                    let lines = history(&mut session.parser, wanted);
                    send_chunked(&to, wire::HISTORY, &lines);
                } else { session.resize(cols, rows); }
                send_chunked(&to, wire::OUTPUT, &picture(&session.parser));
                session.clients.push((id, to));
            }
            Some(Msg::Leave(id)) => session.clients.retain(|(k, _)| *k != id),
            Some(Msg::Input(b)) => session.input(&b),
            Some(Msg::Resize(c, r)) => session.resize(c, r),
            Some(Msg::Screen(n, to)) => { let _ = to.send(text(&mut session.parser, n)); }
            Some(Msg::Stop(to, answered)) => {
                let res = db.stopping(&claim).map_err(|e| format!("{e:#}"));
                if res.is_ok() { session.kill_tree(exited.is_none()); session.close_pty(); }
                let _ = to.send(res);
                answers.push(answered);
            }
        }
    }
    let until = Instant::now() + Duration::from_secs(2);
    for answered in answers { let _ = answered.recv_timeout(until.saturating_duration_since(Instant::now())); }
    drop(follower);
    if code.unwrap_or(1) != 0 && started_at.elapsed() <= STARTUP_BILLING_WINDOW {
        let began: Option<i64> = db.conn().query_row("SELECT began FROM tasks WHERE id=?1 AND attempt=?2", rusqlite::params![claim.id, claim.attempt], |r| r.get(0)).ok().flatten();
        if began.is_none() {
            let shown = text(&mut session.parser, 200);
            let billing = crate::session::start_failed(db, claim.id, shown.as_bytes(), code);
            if let (Ok(None), Some(last)) = (billing, shown.lines().map(str::trim).rfind(|l| !l.is_empty())) {
                let _ = db.stepped(claim.id, claim.attempt, &crate::board::Step { text: format!("Did not start. Its program said: {}", last.chars().take(300).collect::<String>()), fold: None });
            }
        }
    }
    db.ended_with_signal(&claim, code, signal.as_deref(), None)?;
    if let Some(name) = &spec.session { db.forget_failed(claim.id, name)?; }
    drop(claim);
    let exit = code.unwrap_or(1);
    if !session.clients.is_empty() {
        session.tell(framed(wire::EXIT, &exit.to_le_bytes()));
        thread::sleep(Duration::from_millis(200));
    }
    Ok(u8::try_from(exit).unwrap_or(1))
}

fn open(db: &Board, claim: &Claim, spec: &Spec, main: &SyncSender<Msg>) -> Result<(Session, Option<heard::Plan>)> {
    let cwd = plain(&checkout(&db.project, claim)?);
    let size = pty_size(spec.cols, spec.rows);
    crate::program::no_planted_libraries();
    let pair = native_pty_system().openpty(size).context("Could not open a terminal for the session")?;
    // Memory limits are enforced via cgroup-v2 in session::start (never RLIMIT_AS / `ulimit -v`,
    // which crashes V8/Node/JVM runtimes); `spec.memory_limit_mb` is retained for schema compat.
    let _ = spec.memory_limit_mb;
    let mut cmd = CommandBuilder::new(&spec.program);
    cmd.args(&spec.args);
    cmd.cwd(&cwd);
    for name in &spec.unset { cmd.env_remove(name); }
    for (k, v) in &spec.env { cmd.env(k, v); }
    // Apply provider identity AFTER spec.env/spec.unset so spec.env can never spoof ENTOMATICA_TASK.
    for (k, v) in provider::identity(db, claim.id, claim.attempt) { cmd.env(k, v); }

    let endpoint = wire::endpoint()?;
    let listener = wire::listen(&endpoint)?;
    if let Err(err) = db.publish(claim, &endpoint) {
        wire::cleanup_endpoint(&endpoint);
        return Err(err);
    }
    let plan = spec.attempt.and_then(|_| heard::Plan::new(db, claim.id, &spec.args, &cwd));
    // Defensively restore default SIGINT disposition so PTY children never inherit SIG_IGN.
    #[cfg(unix)]
    unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL); }
    let mut child = pair.slave.spawn_command(cmd).inspect_err(|_| { wire::cleanup_endpoint(&endpoint); }).with_context(|| format!("Unable to start {}", spec.program))?;
    drop(pair.slave);
    let (killer, pid) = (child.clone_killer(), child.process_id().unwrap_or(0));
    let child_start = if pid > 0 { crate::program::process_start(pid) } else { None };
    let (mut reader, writer) = (pair.master.try_clone_reader()?, pair.master.take_writer()?);

    for retry in 0..3u64 {
        match db.running(claim, pid, spec.attempt.is_some()) {
            Ok(()) => break,
            Err(e) if retry == 2 => eprintln!("Task #{}: could not record the process. {e:#}", claim.id),
            Err(_) => thread::sleep(Duration::from_millis(50 * (retry + 1))),
        }
    }
    let watching = crate::procs::watch(db, claim.id, claim.attempt, pid, false);
    let to = main.clone();
    thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => { if to.send(Msg::Output(buf[..n].to_vec())).is_err() { return; } }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = to.send(Msg::Closed);
    });
    let to = main.clone();
    thread::spawn(move || {
        let (st, sig) = loop {
            match child.wait() {
                Ok(s) => match s.signal() {
                    Some(sig) => break (None, Some(sig.to_owned())),
                    None => break (Some(s.exit_code() as i32), None),
                },
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break (None, None),
            }
        };
        let _ = to.send(Msg::Exited(st, sig));
    });
    let (to, token) = (main.clone(), SecretToken(endpoint.token.clone()));
    thread::spawn(move || serve(listener, token, to));
    Ok((Session { master: Some(pair.master), writer: Some(writer), killer, child_pid: pid, child_start, _watching: watching, parser: vt100::Parser::new(cells(size.rows), cells(size.cols), 5000), questions: Questions::default(), clients: Vec::new(), endpoint }, plan))
}
