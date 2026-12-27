//! Streaming JSON-lines board feed: board, events, prefs, look, accounts, limits, usage, horizon,
//! held session screens, open task details, and sub-agent records. Read-only on untrusted boards;
//! settles expired holds on trusted boards.
use crate::agents::{self, Ask};
use crate::board::{Board, Endpoint, Snapshot};
use crate::transcripts::TranscriptCursor;
use crate::{attach, home, limits, procs, session, usage};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const TICK: Duration = Duration::from_millis(150);
const LOOK_AGAIN: Duration = Duration::from_secs(2);
const FILES: Duration = Duration::from_secs(1);
const SCREENS: Duration = Duration::from_millis(400);
const SILENT: Duration = Duration::from_secs(3);
const SCREEN_RETRY: Duration = Duration::from_secs(15);
const MAX_REQUEST_BYTES: usize = 64 << 10;
const MAX_REQUEST_QUEUE: usize = 64;
const MAX_OUTBOUND_ORDERED: usize = 512;
const MAX_WATCH_LINES: u16 = 2000;
const MOST_WATCHED: usize = 8;
const BATCH: u32 = 1000;

#[derive(Deserialize)]
struct Request {
    #[serde(rename = "type")] kind: String,
    #[serde(default)] ids: Vec<u32>,
    lines: Option<u16>,
    #[serde(default)] open: Vec<AgentRef>,
    #[serde(default)] id: u32,
    #[serde(default)] agent: String,
    #[serde(default)] o: u64,
    #[serde(default)] i: usize,
}
#[derive(Deserialize)]
struct AgentRef { id: u32, agent: String }

struct OutboundState {
    ordered: VecDeque<Vec<u8>>,
    latest_keys: VecDeque<String>,
    latest_frames: HashMap<String, Vec<u8>>,
    closed: bool,
    broken: bool,
}

/// Non-blocking stdout JSONL writer with bounded ordered queue and latest-wins coalescing for
/// replaceable snapshot frames so a stalled consumer never blocks the event loop or grows RAM.
struct Feed {
    state: Arc<(Mutex<OutboundState>, Condvar)>,
    buf: Vec<u8>,
    said: Option<String>,
}

impl Feed {
    fn spawn_stdout() -> Self {
        let state = Arc::new((
            Mutex::new(OutboundState {
                ordered: VecDeque::new(),
                latest_keys: VecDeque::new(),
                latest_frames: HashMap::new(),
                closed: false,
                broken: false,
            }),
            Condvar::new(),
        ));
        let writer_state = Arc::clone(&state);
        thread::spawn(move || {
            let mut out = io::stdout().lock();
            loop {
                let frame = {
                    let (lock, cvar) = &*writer_state;
                    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(f) = q.ordered.pop_front() { break Some(f); }
                        if let Some(k) = q.latest_keys.pop_front() {
                            if let Some(f) = q.latest_frames.remove(&k) { break Some(f); }
                            continue;
                        }
                        if q.closed { break None; }
                        q = cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                };
                let Some(frame) = frame else { break };
                if out.write_all(&frame).is_err() || out.flush().is_err() {
                    let (lock, cvar) = &*writer_state;
                    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                    q.broken = true;
                    q.ordered.clear();
                    q.latest_keys.clear();
                    q.latest_frames.clear();
                    cvar.notify_all();
                    break;
                }
            }
        });
        Self { state, buf: Vec::with_capacity(8192), said: None }
    }

    fn enqueue(&mut self, coalesce_key: Option<String>, frame: Vec<u8>) -> io::Result<()> {
        let (lock, cvar) = &*self.state;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        if q.broken {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout closed"));
        }
        if let Some(key) = coalesce_key {
            if !q.latest_frames.contains_key(&key) {
                q.latest_keys.push_back(key.clone());
            }
            q.latest_frames.insert(key, frame);
        } else {
            if q.ordered.len() >= MAX_OUTBOUND_ORDERED {
                q.ordered.pop_front();
            }
            q.ordered.push_back(frame);
        }
        cvar.notify_one();
        Ok(())
    }

    fn send_serialized<T: Serialize + ?Sized>(&mut self, kind: &str, frame_val: &T, coalesce_key: Option<String>) -> io::Result<()> {
        self.buf.clear();
        serde_json::to_writer(&mut self.buf, frame_val)?;
        self.buf.push(b'\n');
        let frame = self.buf.clone();
        if kind != "error" { self.said = None; }
        self.enqueue(coalesce_key, frame)
    }

    fn send(&mut self, kind: &str, body: &Value) -> io::Result<()> {
        #[derive(Serialize)]
        struct Line<'a> { #[serde(rename = "type")] kind: &'a str, #[serde(flatten)] body: &'a Value }
        self.send_serialized(kind, &Line { kind, body }, None)
    }

    fn send_coalesced(&mut self, kind: &str, key: String, body: &Value) -> io::Result<()> {
        #[derive(Serialize)]
        struct Line<'a> { #[serde(rename = "type")] kind: &'a str, #[serde(flatten)] body: &'a Value }
        self.send_serialized(kind, &Line { kind, body }, Some(key))
    }

    fn send_keyed<T: Serialize + ?Sized>(&mut self, kind: &str, field: &str, val: &T, coalesce_key: Option<String>) -> io::Result<()> {
        struct Two<'a, T: Serialize + ?Sized> { kind: &'a str, field: &'a str, val: &'a T }
        impl<T: Serialize + ?Sized> Serialize for Two<'_, T> {
            fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("type", self.kind)?;
                m.serialize_entry(self.field, self.val)?;
                m.end()
            }
        }
        self.send_serialized(kind, &Two { kind, field, val }, coalesce_key)
    }

    fn error(&mut self, text: String) -> io::Result<()> {
        if self.said.as_ref() == Some(&text) { return Ok(()); }
        self.send("error", &json!({ "error": &text }))?;
        self.said = Some(text);
        Ok(())
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.closed = true;
        cvar.notify_all();
    }
}

/// Generic deduplicating feed slot for any `PartialEq` payload.
struct Tracked<T> { kind: &'static str, sent: Option<T> }
impl<T: PartialEq> Tracked<T> {
    fn new(kind: &'static str) -> Self { Self { kind, sent: None } }
    fn emit_if(&mut self, val: T, force: bool, emit: impl FnOnce(&T) -> io::Result<()>) -> io::Result<bool> {
        if !force && self.sent.as_ref() == Some(&val) { return Ok(false); }
        emit(&val)?;
        self.sent = Some(val);
        Ok(true)
    }
}
impl Tracked<Value> {
    fn update(&mut self, feed: &mut Feed, value: Value) -> io::Result<()> {
        let k = self.kind;
        self.emit_if(value, false, |v| feed.send_keyed(k, k, v, Some(k.to_owned())))?;
        Ok(())
    }
    fn update_res(&mut self, feed: &mut Feed, res: Result<Value>, prefix: &str) -> io::Result<()> {
        match res {
            Ok(v) => self.update(feed, v),
            Err(e) => feed.error(if prefix.is_empty() { format!("{e:#}") } else { format!("{prefix}: {e:#}") }),
        }
    }
}

pub fn follow(db: &mut Board, backlog: u32) -> Result<u8> {
    let requests = listen();
    let mut feed = Feed::spawn_stdout();
    let _ = run(db, backlog, &requests, &mut feed);
    Ok(0)
}

fn listen() -> Receiver<Vec<u8>> {
    let (send, recv) = mpsc::sync_channel(MAX_REQUEST_QUEUE);
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            match (&mut input).take((MAX_REQUEST_BYTES + 1) as u64).read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) if line.len() > MAX_REQUEST_BYTES && !line.ends_with(b"\n") => loop {
                    let mut d = Vec::new();
                    match (&mut input).take(MAX_REQUEST_BYTES as u64).read_until(b'\n', &mut d) {
                        Ok(0) | Err(_) => return,
                        Ok(_) if d.ends_with(b"\n") => break,
                        Ok(_) => {}
                    }
                },
                Ok(_) if send.send(line).is_err() => break,
                Ok(_) => {}
            }
        }
    });
    recv
}

fn stamp(file: Option<&PathBuf>) -> Option<(SystemTime, u64)> { let m = fs::metadata(file?).ok()?; Some((m.modified().ok()?, m.len())) }

/// Caches `history::fill` results across snapshots so unchanged runs/usage files avoid full-table
/// run scans and JSONL history reads on every poll.
#[derive(Default)]
struct HistoryCache {
    sig: Option<(i64, i64, i64, i64, i64, i64)>,
    usage_stamp: Option<(SystemTime, u64)>,
    by_task: HashMap<u32, Value>,
}

impl HistoryCache {
    fn runs_sig(db: &Board) -> (i64, i64, i64, i64, i64, i64) {
        let (cnt, max_id, max_end, open_cnt): (i64, i64, i64, i64) = db.conn()
            .query_row(
                "SELECT count(*), coalesce(max(id), 0), coalesce(max(ended), 0), coalesce(sum(CASE WHEN ended IS NULL THEN 1 ELSE 0 END), 0) FROM runs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap_or((0, 0, 0, 0));
        let (lost_cnt, lost_len): (i64, i64) = db.conn()
            .query_row(
                "SELECT count(*), coalesce(sum(length(value)), 0) FROM facts WHERE key='runs.lost'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((0, 0));
        (cnt, max_id, max_end, open_cnt, lost_cnt, lost_len)
    }

    fn fill(&mut self, db: &Board, tasks: &mut [crate::board::Task], usage_stamp: Option<(SystemTime, u64)>, force: bool) -> Result<()> {
        let sig = Self::runs_sig(db);
        if !force && self.sig == Some(sig) && self.usage_stamp == usage_stamp {
            for t in tasks {
                t.usage = self.by_task.get(&t.id).cloned();
            }
            return Ok(());
        }
        crate::history::fill(db, tasks)?;
        self.by_task.clear();
        for t in tasks {
            if let Some(u) = &t.usage {
                self.by_task.insert(t.id, u.clone());
            }
        }
        self.sig = Some(sig);
        self.usage_stamp = usage_stamp;
        Ok(())
    }
}

fn send_board(
    db: &mut Board, feed: &mut Feed, tracked: &mut Tracked<(Snapshot, bool)>,
    history_cache: &mut HistoryCache, usage_stamp: Option<(SystemTime, u64)>, force: bool,
) -> io::Result<bool> {
    let trusted = home::trusted(db).unwrap_or(false);
    let mut snap = match if trusted { db.snapshot() } else { db.snapshot_readonly() } {
        Ok(s) => s,
        Err(e) => { feed.error(format!("Cannot read the board: {e:#}"))?; return Ok(false); }
    };
    if let Err(e) = history_cache.fill(db, &mut snap.tasks, usage_stamp, force) { feed.error(format!("Cannot read the board's runs: {e:#}"))?; return Ok(false); }
    tracked.emit_if((snap, trusted), force, |(s, t)| {
        #[derive(Serialize)]
        struct BoardLine<'a> { #[serde(rename = "type")] kind: &'static str, trusted: bool, board: &'a Snapshot }
        feed.send_serialized("board", &BoardLine { kind: "board", trusted: *t, board: s }, Some("board".to_owned()))
    })
}

fn send_events(db: &Board, feed: &mut Feed, cursor: &mut i64) -> io::Result<()> {
    loop {
        let batch = match db.events(None, *cursor, BATCH) { Ok(b) => b, Err(e) => return feed.error(format!("Cannot read the board's events: {e:#}")) };
        let Some(last) = batch.last() else { return Ok(()) };
        *cursor = last.id;
        let full = batch.len() == BATCH as usize;
        feed.send_keyed("events", "events", &batch, None)?;
        if !full { return Ok(()); }
    }
}

struct ScreenWorker {
    tx: SyncSender<(u64, Endpoint, u16)>,
    busy: Arc<AtomicBool>,
}

struct ThreadCountGuard(Arc<AtomicUsize>);
impl Drop for ThreadCountGuard {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); }
}

/// Reusable per-watched-task screen workers (strictly <= MOST_WATCHED OS threads, single in-flight
/// probe per task ID) so silent or hung holders can never leak OS threads.
struct Screens {
    answers: Sender<(u32, u64, Option<String>)>,
    answered: Receiver<(u32, u64, Option<String>)>,
    workers: HashMap<u32, ScreenWorker>,
    active_threads: Arc<AtomicUsize>,
    next_gen: u64,
    asked: HashMap<u32, (u64, Instant)>,
    shown: HashMap<u32, Option<String>>,
}

impl Screens {
    fn new() -> Self {
        let (answers, answered) = mpsc::channel();
        Self {
            answers, answered, workers: HashMap::new(),
            active_threads: Arc::new(AtomicUsize::new(0)),
            next_gen: 0, asked: HashMap::new(), shown: HashMap::new(),
        }
    }
    fn retain_watched(&mut self, w: &[u32]) {
        self.shown.retain(|id, _| w.contains(id));
        self.workers.retain(|id, slot| w.contains(id) || slot.busy.load(Ordering::Acquire));
    }
    fn tell(&mut self, feed: &mut Feed, id: u32, text: Option<String>) -> io::Result<()> {
        let key = format!("screen:{id}");
        match text {
            Some(t) if !matches!(self.shown.get(&id), Some(Some(last)) if *last == t) => {
                feed.send_coalesced("screen", key, &json!({ "id": id, "text": &t }))?;
                self.shown.insert(id, Some(t));
            }
            None if !matches!(self.shown.get(&id), Some(None)) => {
                feed.send_coalesced("screen", key, &json!({ "id": id, "text": "", "gone": true }))?;
                self.shown.insert(id, None);
            }
            _ => {}
        }
        Ok(())
    }
    fn collect(&mut self, feed: &mut Feed, watched: &[u32]) -> io::Result<()> {
        while let Ok((id, gen, text)) = self.answered.try_recv() {
            if self.asked.get(&id).is_some_and(|&(cur, _)| cur == gen) {
                self.asked.remove(&id);
                if watched.contains(&id) { self.tell(feed, id, text)?; }
            }
        }
        let (mut silent, mut expired) = (Vec::new(), Vec::new());
        for (&id, &(_, since)) in &self.asked {
            let e = since.elapsed();
            if watched.contains(&id) && e >= SILENT { silent.push(id); }
            if e >= SCREEN_RETRY && !self.workers.get(&id).is_some_and(|w| w.busy.load(Ordering::Acquire)) {
                expired.push(id);
            }
        }
        for id in silent { self.tell(feed, id, None)?; }
        for id in expired { self.asked.remove(&id); }
        self.workers.retain(|id, slot| watched.contains(id) || slot.busy.load(Ordering::Acquire));
        Ok(())
    }
    fn ask(&mut self, db: &Board, feed: &mut Feed, watched: &[u32], lines: u16) -> io::Result<()> {
        for &id in watched {
            if self.asked.contains_key(&id) { continue; }
            if self.workers.get(&id).is_some_and(|w| w.busy.load(Ordering::Acquire)) { continue; }
            let Ok(ep) = db.endpoint(id) else { self.tell(feed, id, None)?; continue };
            self.next_gen = self.next_gen.wrapping_add(1);
            let gen = self.next_gen;
            if !self.workers.contains_key(&id) {
                if self.active_threads.load(Ordering::Acquire) >= MOST_WATCHED { continue; }
                let (req_tx, req_rx) = mpsc::sync_channel::<(u64, Endpoint, u16)>(1);
                let answers = self.answers.clone();
                let busy = Arc::new(AtomicBool::new(false));
                let busy_t = Arc::clone(&busy);
                let count = Arc::clone(&self.active_threads);
                count.fetch_add(1, Ordering::AcqRel);
                thread::spawn(move || {
                    let _guard = ThreadCountGuard(count);
                    while let Ok((g, ep, r)) = req_rx.recv() {
                        busy_t.store(true, Ordering::Release);
                        let res = attach::screen_at(&ep, r).ok();
                        busy_t.store(false, Ordering::Release);
                        if answers.send((id, g, res)).is_err() { break; }
                    }
                });
                self.workers.insert(id, ScreenWorker { tx: req_tx, busy });
            }
            if let Some(slot) = self.workers.get(&id) {
                match slot.tx.try_send((gen, ep, lines)) {
                    Ok(()) => { self.asked.insert(id, (gen, Instant::now())); }
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => { self.workers.remove(&id); }
                }
            }
        }
        Ok(())
    }
}

// What a client shows for a task it has open, sent when it changes. Each is read again at every look,
// whatever the task's `updated` says: the results of its checks, why a hold ended and what its
// session's record says all change without it.
fn details(
    db: &Board, feed: &mut Feed, opened: &[u32], sent: &mut HashMap<u32, Value>, readers: &mut HashMap<u32, TranscriptCursor>,
) -> io::Result<()> {
    readers.retain(|id, _| opened.contains(id));
    for &id in opened {
        match db.detail(id, false) {
            Ok(mut detail) => {
                if let Some((kind, path)) = session::transcript(db, id) {
                    let reader = match readers.remove(&id).filter(|c| c.path == path && c.provider == kind) {
                        Some(mut r) => { let _ = r.advance(); Some(r) }
                        None => TranscriptCursor::resume(db.fact(id, session::TRANSCRIPT_READER).ok().flatten().as_deref(), &path, kind).ok().map(|(r, _)| r),
                    };
                    if let Some(reader) = reader {
                        reader.fill_card(&mut detail);
                        if let Some(obj) = detail.as_object_mut() { obj.remove("subagents"); }
                        // Strictly read-only: keep transcript reader cursor in memory rather than writing facts.
                        readers.insert(id, reader);
                    }
                }
                if sent.get(&id) != Some(&detail) {
                    feed.send_coalesced("detail", format!("detail:{id}"), &detail)?;
                    sent.insert(id, detail);
                }
            }
            Err(e) => feed.error(format!("Cannot read task #{id}: {e:#}"))?,
        }
    }
    Ok(())
}

fn is_active_board(snap: &Snapshot) -> bool {
    snap.occupied > 0
        || snap.tasks.iter().any(|t| {
            matches!(t.state.as_str(), "starting" | "running" | "interrupted")
                || t.held
                || t.ticket
                || t.schedule.is_some()
        })
}

fn run(db: &mut Board, backlog: u32, requests: &Receiver<Vec<u8>>, feed: &mut Feed) -> io::Result<()> {
    feed.send("hello", &json!({ "protocol": 1, "command": env!("CARGO_PKG_VERSION"), "project": session::plain(&db.project).to_string_lossy() }))?;
    let (mut seen, mut looked, mut sent_board) = (db.data_version().ok(), Instant::now(), Tracked::<(Snapshot, bool)>::new("board"));
    let usage_dir = usage::folder().ok();
    let mut history_cache = HistoryCache::default();
    let mut usage_stamp = stamp(usage_dir.as_ref());
    send_board(db, feed, &mut sent_board, &mut history_cache, usage_stamp, true)?;
    let mut cursor = match if backlog > 0 { db.latest(backlog) } else { Ok(Vec::new()) } {
        Ok(r) if !r.is_empty() => { let last = r[r.len() - 1].id; feed.send_keyed("events", "events", &r, None)?; last }
        // From the start, everything that ever happened would be told as new.
        Ok(_) => db.last_event().map_err(|e| io::Error::other(format!("{e:#}")))?,
        Err(e) => { feed.error(format!("Cannot read the board's events: {e:#}"))?; db.last_event().map_err(|e| io::Error::other(format!("{e:#}")))? }
    };
    let prefs_val = |db: &Board| db.prefs("ui.").map(|m| Value::Object(m.into_iter().map(|(k, v)| (k, Value::String(v))).collect()));
    let push_uniq = |dst: &mut Vec<u32>, ids: Vec<u32>| { dst.clear(); for id in ids { if !dst.contains(&id) && dst.len() < MOST_WATCHED { dst.push(id); } } };
    let (mut prefs_t, mut horizon_t) = (Tracked::new("prefs"), Tracked::new("horizon"));
    let (mut look_t, mut accounts_t, mut limits_t, mut usage_t) = (Tracked::new("look"), Tracked::new("accounts"), Tracked::new("limits"), Tracked::new("usage"));
    prefs_t.update_res(feed, prefs_val(db), "Cannot read the board's preferences")?;

    // LH-01: gate all LongHoriZen filesystem/DB polling behind the board's opt-in horizon preference.
    let mut horizon_auto = crate::horizon::auto_enabled(db);
    let mut horizon_stamp = if horizon_auto {
        let s = Some(crate::horizon::feed_stamp(db));
        horizon_t.update(feed, crate::horizon::status_value(db))?;
        s
    } else {
        None
    };

    let look_file = home::look_file().ok();
    let mut sign_in_files: Vec<PathBuf> = [home::accounts_file().ok(), home::order_file().ok(), limits::folder().ok(), usage_dir.clone()].into_iter().flatten().collect();
    for p in crate::provider::PROVIDERS { sign_in_files.extend(home::sign_in_folders(p)); }
    let (mut checked, mut look_stamp) = (Instant::now(), stamp(look_file.as_ref()));
    let mut sign_in_stamp: Vec<_> = sign_in_files.iter().map(|f| stamp(Some(f))).collect();
    look_t.update_res(feed, home::look(), "")?;
    accounts_t.update(feed, limits::accounts())?;
    limits_t.update(feed, limits::rows())?;
    usage_t.update(feed, usage::rows())?;

    let (mut watched, mut opened, mut lines) = (Vec::new(), Vec::new(), 0u16);
    let (mut screens, mut screened) = (Screens::new(), Instant::now());
    let (mut sent_details, mut readers) = (HashMap::new(), HashMap::new());
    let (ask, told) = agents::watch();
    let (mut unfolded, mut processed) = (Vec::new(), None::<Instant>);
    let mut processes: HashMap<u32, procs::Shown> = HashMap::new();
    let (mut sources, mut sourced) = (agents::Sources::default(), false);
    loop {
        let first = match requests.recv_timeout(TICK) {
            Ok(line) => Some(line),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let (mut refresh, mut rescreen, mut reopened) = (false, false, false);
        for line in first.into_iter().chain(requests.try_iter()) {
            if line.iter().all(u8::is_ascii_whitespace) { continue; }
            match serde_json::from_slice::<Request>(&line) {
                Ok(r) if r.kind == "watch" => { push_uniq(&mut watched, r.ids); lines = r.lines.unwrap_or(0).min(MAX_WATCH_LINES); screens.retain_watched(&watched); rescreen = true; }
                Ok(r) if r.kind == "detail" => { push_uniq(&mut opened, r.ids); sent_details.clear(); reopened = true; }
                Ok(r) if r.kind == "processes" => { push_uniq(&mut unfolded, r.ids); processes.retain(|id, _| unfolded.contains(id)); processed = None; }
                Ok(r) if r.kind == "agent_open" => { let _ = ask.send(Ask::Open(r.open.into_iter().map(|a| (a.id, a.agent)).collect())); }
                Ok(r) if r.kind == "agent_before" => { let _ = ask.send(Ask::Before(r.id, r.agent, r.o)); }
                Ok(r) if r.kind == "agent_entry" => { let _ = ask.send(Ask::Entry(r.id, r.agent, r.o, r.i)); }
                Ok(r) if r.kind == "refresh" => { let _ = ask.send(Ask::Again); sent_details.clear(); processes.clear(); refresh = true; }
                Ok(_) => {}
                Err(e) => feed.error(format!("Unreadable request: {e}"))?,
            }
        }
        let version = match db.data_version() { Ok(v) => Some(v), Err(e) => { feed.error(format!("Cannot read the board: {e:#}"))?; None } };
        if refresh || version != seen {
            (seen, looked) = (version, Instant::now());
            let board_changed = send_board(db, feed, &mut sent_board, &mut history_cache, usage_stamp, refresh)?;
            send_events(db, feed, &mut cursor)?;
            prefs_t.update_res(feed, prefs_val(db), "Cannot read the board's preferences")?;
            let auto_now = crate::horizon::auto_enabled(db);
            if auto_now {
                horizon_auto = true;
                horizon_stamp = Some(crate::horizon::feed_stamp(db));
                horizon_t.update(feed, crate::horizon::status_value(db))?;
            } else if horizon_auto {
                // Transitioned from ON to OFF: emit static off state without touching ~/.longhorizen/.
                horizon_auto = false;
                horizon_stamp = None;
                horizon_t.update(feed, json!({ "enabled": false, "auto": false, "auto_explicit": true }))?;
            }
            reopened = true;
            if refresh || board_changed { sourced = false; }
        } else if looked.elapsed() >= LOOK_AGAIN {
            looked = Instant::now();
            let active = sent_board.sent.as_ref().is_none_or(|(s, _)| is_active_board(s));
            if active {
                reopened = true;
                if send_board(db, feed, &mut sent_board, &mut history_cache, usage_stamp, false)? {
                    seen = db.data_version().ok();
                    send_events(db, feed, &mut cursor)?;
                    sourced = false;
                }
            }
        }
        if checked.elapsed() >= FILES {
            checked = Instant::now();
            let now = stamp(look_file.as_ref());
            if now != look_stamp { look_stamp = now; look_t.update_res(feed, home::look(), "")?; }
            let now: Vec<_> = sign_in_files.iter().map(|f| stamp(Some(f))).collect();
            if now != sign_in_stamp {
                sign_in_stamp = now;
                let new_usage_stamp = stamp(usage_dir.as_ref());
                if new_usage_stamp != usage_stamp {
                    usage_stamp = new_usage_stamp;
                    if send_board(db, feed, &mut sent_board, &mut history_cache, usage_stamp, false)? {
                        reopened = true;
                        sourced = false;
                    }
                }
                accounts_t.update(feed, limits::accounts())?;
                limits_t.update(feed, limits::rows())?;
                usage_t.update(feed, usage::rows())?;
            }
            if horizon_auto {
                let now = Some(crate::horizon::feed_stamp(db));
                if now != horizon_stamp {
                    horizon_stamp = now;
                    horizon_t.update(feed, crate::horizon::status_value(db))?;
                }
            }
        }
        if !std::mem::replace(&mut sourced, true) {
            if let Some(all) = sent_board.sent.as_ref().and_then(|(b, _)| sources.changed(db, b)) { let _ = ask.send(Ask::Sources(all)); }
        }
        while let Ok((k, l)) = told.try_recv() { feed.send(k, &l)?; }
        // Processes are read only where a client shows them, and only once a second.
        if !unfolded.is_empty() && processed.is_none_or(|at| at.elapsed() >= FILES) {
            processed = Some(Instant::now());
            for t in sent_board.sent.iter().flat_map(|(b, _)| &b.tasks).filter(|t| t.attempt > 0 && unfolded.contains(&t.id)) {
                let path = procs::record(db.state_dir(), t.id, t.attempt);
                let whole = !processes.get(&t.id).is_some_and(|s| s.is(&path));
                let shown = processes.entry(t.id).or_insert_with(|| procs::Shown::new(path.clone()));
                if whole { *shown = procs::Shown::new(path); }
                if let Some(line) = shown.line(t.id, whole) { feed.send("processes", &line)?; }
            }
        }
        if reopened && !opened.is_empty() {
            details(db, feed, &opened, &mut sent_details, &mut readers)?;
        }
        screens.collect(feed, &watched)?;
        if !watched.is_empty() && (rescreen || screened.elapsed() >= SCREENS) {
            screened = Instant::now();
            screens.ask(db, feed, &watched, lines)?;
        }
    }
}
