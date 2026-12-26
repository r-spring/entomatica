//! Streaming JSON-lines board feed: board, events, prefs, look, accounts, limits, usage, horizon,
//! held session screens, open task details, and sub-agent records. Read-only.
use crate::agents::{self, Ask};
use crate::board::{Board, Endpoint, Snapshot};
use crate::transcripts::TranscriptCursor;
use crate::util::time::now_i64;
use crate::{attach, home, limits, session, usage};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, fs, io::{self, BufRead, Read, Write}, path::PathBuf, sync::mpsc::{self, Receiver, RecvTimeoutError, Sender}, thread, time::{Duration, Instant, SystemTime}};

const TICK: Duration = Duration::from_millis(150);
const LOOK_AGAIN: Duration = Duration::from_secs(2);
const FILES: Duration = Duration::from_secs(1);
const SCREENS: Duration = Duration::from_millis(400);
const SILENT: Duration = Duration::from_secs(3);
const SCREEN_RETRY: Duration = Duration::from_secs(15);
const MAX_REQUEST_BYTES: usize = 64 << 10;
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

struct Feed<W: Write> { out: W, buf: Vec<u8>, said: Option<String> }
impl<W: Write> Feed<W> {
    fn new(out: W) -> Self { Self { out, buf: Vec::with_capacity(8192), said: None } }
    fn send(&mut self, kind: &str, body: Value) -> io::Result<()> {
        #[derive(Serialize)]
        struct Line<'a> { #[serde(rename = "type")] kind: &'a str, #[serde(flatten)] body: Value }
        self.buf.clear();
        serde_json::to_writer(&mut self.buf, &Line { kind, body })?;
        self.buf.push(b'\n');
        self.out.write_all(&self.buf)?;
        self.out.flush()?;
        if kind != "error" { self.said = None; }
        Ok(())
    }
    fn error(&mut self, text: String) -> io::Result<()> {
        if self.said.as_ref() == Some(&text) { return Ok(()); }
        self.send("error", json!({ "error": &text }))?;
        self.said = Some(text);
        Ok(())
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
    fn update<W: Write>(&mut self, feed: &mut Feed<W>, value: Value) -> io::Result<()> {
        let k = self.kind;
        self.emit_if(value, false, |v| { let mut m = serde_json::Map::new(); m.insert(k.to_owned(), v.clone()); feed.send(k, Value::Object(m)) })?;
        Ok(())
    }
    fn update_res<W: Write>(&mut self, feed: &mut Feed<W>, res: Result<Value>, prefix: &str) -> io::Result<()> {
        match res {
            Ok(v) => self.update(feed, v),
            Err(e) => feed.error(if prefix.is_empty() { format!("{e:#}") } else { format!("{prefix}: {e:#}") }),
        }
    }
}

pub fn follow(db: &mut Board, backlog: u32) -> Result<u8> {
    let requests = listen();
    let mut feed = Feed::new(io::stdout().lock());
    let _ = run(db, backlog, &requests, &mut feed);
    Ok(0)
}

fn listen() -> Receiver<Vec<u8>> {
    let (send, recv) = mpsc::channel();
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

fn send_board<W: Write>(db: &mut Board, feed: &mut Feed<W>, tracked: &mut Tracked<(Snapshot, bool)>, force: bool) -> io::Result<bool> {
    let mut snap = match db.snapshot() { Ok(s) => s, Err(e) => { feed.error(format!("Cannot read the board: {e:#}"))?; return Ok(false); } };
    if let Err(e) = crate::history::fill(db, &mut snap.tasks) { feed.error(format!("Cannot read the board's runs: {e:#}"))?; return Ok(false); }
    let trusted = home::trusted(db).unwrap_or(false);
    tracked.emit_if((snap, trusted), force, |(s, t)| feed.send("board", json!({ "trusted": t, "board": s })))
}

fn send_events<W: Write>(db: &Board, feed: &mut Feed<W>, cursor: &mut i64) -> io::Result<()> {
    loop {
        let batch = match db.events(None, *cursor, BATCH) { Ok(b) => b, Err(e) => return feed.error(format!("Cannot read the board's events: {e:#}")) };
        let Some(last) = batch.last() else { return Ok(()) };
        *cursor = last.id;
        let full = batch.len() == BATCH as usize;
        feed.send("events", json!({ "events": batch }))?;
        if !full { return Ok(()); }
    }
}

/// Reusable per-watched-task screen workers (<= 8 threads) avoiding per-tick thread spawns while
/// isolating silent holders.
struct Screens {
    answers: Sender<(u32, u64, Option<String>)>,
    answered: Receiver<(u32, u64, Option<String>)>,
    workers: HashMap<u32, Sender<(u64, Endpoint, u16)>>,
    next_gen: u64,
    asked: HashMap<u32, (u64, Instant)>,
    shown: HashMap<u32, Option<String>>,
}

impl Screens {
    fn new() -> Self {
        let (answers, answered) = mpsc::channel();
        Self { answers, answered, workers: HashMap::new(), next_gen: 0, asked: HashMap::new(), shown: HashMap::new() }
    }
    fn retain_watched(&mut self, w: &[u32]) { self.shown.retain(|id, _| w.contains(id)); self.workers.retain(|id, _| w.contains(id)); }
    fn tell<W: Write>(&mut self, feed: &mut Feed<W>, id: u32, text: Option<String>) -> io::Result<()> {
        match text {
            Some(t) if !matches!(self.shown.get(&id), Some(Some(last)) if *last == t) => { feed.send("screen", json!({ "id": id, "text": &t }))?; self.shown.insert(id, Some(t)); }
            None if !matches!(self.shown.get(&id), Some(None)) => { feed.send("screen", json!({ "id": id, "text": "", "gone": true }))?; self.shown.insert(id, None); }
            _ => {}
        }
        Ok(())
    }
    fn collect<W: Write>(&mut self, feed: &mut Feed<W>, watched: &[u32]) -> io::Result<()> {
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
            if e >= SCREEN_RETRY { expired.push(id); }
        }
        for id in silent { self.tell(feed, id, None)?; }
        for id in expired { self.asked.remove(&id); self.workers.remove(&id); }
        Ok(())
    }
    fn ask<W: Write>(&mut self, db: &Board, feed: &mut Feed<W>, watched: &[u32], lines: u16) -> io::Result<()> {
        for &id in watched {
            if self.asked.contains_key(&id) { continue; }
            let Ok(ep) = db.endpoint(id) else { self.tell(feed, id, None)?; continue };
            self.next_gen = self.next_gen.wrapping_add(1);
            let gen = self.next_gen;
            let tx = self.workers.entry(id).or_insert_with(|| {
                let (req_tx, req_rx) = mpsc::channel::<(u64, Endpoint, u16)>();
                let answers = self.answers.clone();
                thread::spawn(move || { while let Ok((g, ep, r)) = req_rx.recv() { if answers.send((id, g, attach::screen_at(&ep, r).ok())).is_err() { break; } } });
                req_tx
            });
            if tx.send((gen, ep, lines)).is_ok() { self.asked.insert(id, (gen, Instant::now())); } else { self.workers.remove(&id); }
        }
        Ok(())
    }
}

fn details<W: Write>(
    db: &Board, feed: &mut Feed<W>, opened: &[u32], snapshot: Option<&Snapshot>, force: bool,
    sent: &mut HashMap<u32, Value>, updated_seen: &mut HashMap<u32, i64>, readers: &mut HashMap<u32, TranscriptCursor>,
) -> io::Result<()> {
    readers.retain(|id, _| opened.contains(id));
    updated_seen.retain(|id, _| opened.contains(id));
    let now = now_i64();
    for &id in opened {
        let cur = snapshot.and_then(|s| s.tasks.iter().find(|t| t.id == id)).map(|t| t.updated);
        if !force && cur.is_some_and(|c| updated_seen.get(&id) == Some(&c) && now - c > 2) { continue; }
        match db.detail(id, false) {
            Ok(mut detail) => {
                if let Some((kind, path)) = session::transcript(db, id) {
                    let (reader, moved) = match readers.remove(&id).filter(|c| c.path == path && c.provider == kind) {
                        Some(mut r) => match r.advance() { Ok(rep) => (Some(r), rep.lines_parsed > 0 || rep.reset), Err(_) => (Some(r), false) },
                        None => TranscriptCursor::resume(db.fact(id, session::TRANSCRIPT_READER).ok().flatten().as_deref(), &path, kind).map_or((None, false), |(r, m)| (Some(r), m)),
                    };
                    if let Some(reader) = reader {
                        reader.fill_card(&mut detail);
                        if let Some(obj) = detail.as_object_mut() { obj.remove("subagents"); }
                        if moved { if let Ok(j) = serde_json::to_string(&reader) { let _ = db.set_fact(id, session::TRANSCRIPT_READER, &j); } }
                        readers.insert(id, reader);
                    }
                }
                if let Some(c) = cur { updated_seen.insert(id, c); }
                if sent.get(&id) != Some(&detail) { feed.send("detail", detail.clone())?; sent.insert(id, detail); }
            }
            Err(e) => feed.error(format!("Cannot read task #{id}: {e:#}"))?,
        }
    }
    Ok(())
}

fn run<W: Write>(db: &mut Board, backlog: u32, requests: &Receiver<Vec<u8>>, feed: &mut Feed<W>) -> io::Result<()> {
    feed.send("hello", json!({ "protocol": 1, "command": env!("CARGO_PKG_VERSION"), "project": session::plain(&db.project).to_string_lossy() }))?;
    let (mut seen, mut looked, mut sent_board) = (db.data_version().ok(), Instant::now(), Tracked::<(Snapshot, bool)>::new("board"));
    send_board(db, feed, &mut sent_board, true)?;
    let mut cursor = match if backlog > 0 { db.latest(backlog) } else { Ok(Vec::new()) } {
        Ok(r) if !r.is_empty() => { let last = r[r.len() - 1].id; feed.send("events", json!({ "events": r }))?; last }
        Ok(_) => db.last_event().unwrap_or(0),
        Err(e) => { feed.error(format!("Cannot read the board's events: {e:#}"))?; db.last_event().unwrap_or(0) }
    };
    let prefs_val = |db: &Board| db.prefs("ui.").map(|m| Value::Object(m.into_iter().map(|(k, v)| (k, Value::String(v))).collect()));
    let push_uniq = |dst: &mut Vec<u32>, ids: Vec<u32>| { dst.clear(); for id in ids { if !dst.contains(&id) && dst.len() < MOST_WATCHED { dst.push(id); } } };
    let (mut prefs_t, mut horizon_t) = (Tracked::new("prefs"), Tracked::new("horizon"));
    let (mut look_t, mut accounts_t, mut limits_t, mut usage_t) = (Tracked::new("look"), Tracked::new("accounts"), Tracked::new("limits"), Tracked::new("usage"));
    prefs_t.update_res(feed, prefs_val(db), "Cannot read the board's preferences")?;
    let mut horizon_stamp = crate::horizon::feed_stamp(db);
    let mut horizon_auto = crate::horizon::auto_enabled(db);
    horizon_t.update(feed, crate::horizon::status_value(db))?;

    let look_file = home::look_file().ok();
    let mut sign_in_files: Vec<PathBuf> = [home::accounts_file().ok(), home::order_file().ok(), limits::folder().ok(), usage::folder().ok()].into_iter().flatten().collect();
    for p in crate::provider::PROVIDERS { sign_in_files.extend(home::sign_in_folders(p)); }
    let (mut checked, mut look_stamp) = (Instant::now(), stamp(look_file.as_ref()));
    let mut sign_in_stamp: Vec<_> = sign_in_files.iter().map(|f| stamp(Some(f))).collect();
    look_t.update_res(feed, home::look(), "")?;
    accounts_t.update(feed, limits::accounts())?;
    limits_t.update(feed, limits::rows())?;
    usage_t.update(feed, usage::rows())?;

    let (mut watched, mut opened, mut lines) = (Vec::new(), Vec::new(), 0);
    let (mut screens, mut screened) = (Screens::new(), Instant::now());
    let (mut sent_details, mut detail_updated, mut readers) = (HashMap::new(), HashMap::new(), HashMap::new());
    let (ask, told) = agents::watch();
    let (mut sources, mut sourced) = (agents::Sources::default(), false);
    loop {
        let first = match requests.recv_timeout(TICK) {
            Ok(line) => Some(line),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let (mut refresh, mut rescreen, mut reopened, mut force_details) = (false, false, false, false);
        for line in first.into_iter().chain(requests.try_iter()) {
            if line.iter().all(u8::is_ascii_whitespace) { continue; }
            match serde_json::from_slice::<Request>(&line) {
                Ok(r) if r.kind == "watch" => { push_uniq(&mut watched, r.ids); lines = r.lines.unwrap_or(0); screens.retain_watched(&watched); rescreen = true; }
                Ok(r) if r.kind == "detail" => { push_uniq(&mut opened, r.ids); sent_details.clear(); detail_updated.clear(); (reopened, force_details) = (true, true); }
                Ok(r) if r.kind == "agent_open" => { let _ = ask.send(Ask::Open(r.open.into_iter().map(|a| (a.id, a.agent)).collect())); }
                Ok(r) if r.kind == "agent_before" => { let _ = ask.send(Ask::Before(r.id, r.agent, r.o)); }
                Ok(r) if r.kind == "agent_entry" => { let _ = ask.send(Ask::Entry(r.id, r.agent, r.o, r.i)); }
                Ok(r) if r.kind == "refresh" => { let _ = ask.send(Ask::Again); sent_details.clear(); detail_updated.clear(); (refresh, force_details) = (true, true); }
                Ok(_) => {}
                Err(e) => feed.error(format!("Unreadable request: {e}"))?,
            }
        }
        let version = match db.data_version() { Ok(v) => Some(v), Err(e) => { feed.error(format!("Cannot read the board: {e:#}"))?; None } };
        if refresh || version != seen {
            (seen, looked) = (version, Instant::now());
            send_board(db, feed, &mut sent_board, refresh)?;
            send_events(db, feed, &mut cursor)?;
            prefs_t.update_res(feed, prefs_val(db), "Cannot read the board's preferences")?;
            let auto_now = crate::horizon::auto_enabled(db);
            if refresh || auto_now || auto_now != horizon_auto {
                horizon_auto = auto_now;
                horizon_t.update(feed, crate::horizon::status_value(db))?;
            }
            (reopened, sourced) = (true, false);
        } else if looked.elapsed() >= LOOK_AGAIN {
            looked = Instant::now();
            let active = sent_board.sent.as_ref().is_none_or(|(s, _)| s.occupied > 0 || s.tasks.iter().any(|t| t.state == "running" || t.held || t.ticket || t.schedule.is_some()));
            if active && send_board(db, feed, &mut sent_board, false)? {
                seen = db.data_version().ok();
                send_events(db, feed, &mut cursor)?;
                (reopened, sourced) = (true, false);
            }
        }
        if !std::mem::replace(&mut sourced, true) {
            if let Some(all) = sent_board.sent.as_ref().and_then(|(b, _)| sources.changed(db, b)) { let _ = ask.send(Ask::Sources(all)); }
        }
        while let Ok((k, l)) = told.try_recv() { feed.send(k, l)?; }
        if reopened && !opened.is_empty() {
            details(db, feed, &opened, sent_board.sent.as_ref().map(|(s, _)| s), force_details, &mut sent_details, &mut detail_updated, &mut readers)?;
        }
        if checked.elapsed() >= FILES {
            checked = Instant::now();
            let now = stamp(look_file.as_ref());
            if now != look_stamp { look_stamp = now; look_t.update_res(feed, home::look(), "")?; }
            let now: Vec<_> = sign_in_files.iter().map(|f| stamp(Some(f))).collect();
            if now != sign_in_stamp {
                sign_in_stamp = now;
                accounts_t.update(feed, limits::accounts())?;
                limits_t.update(feed, limits::rows())?;
                usage_t.update(feed, usage::rows())?;
            }
            let now = crate::horizon::feed_stamp(db);
            if now != horizon_stamp { horizon_stamp = now; horizon_t.update(feed, crate::horizon::status_value(db))?; }
        }
        screens.collect(feed, &watched)?;
        if !watched.is_empty() && (rescreen || screened.elapsed() >= SCREENS) {
            screened = Instant::now();
            screens.ask(db, feed, &watched, lines)?;
        }
    }
}
