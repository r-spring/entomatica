//! The feed a client keeps open in place of asking for a snapshot every few seconds: one JSON line
//! for each change to the board, its events and client preferences, the user's look and accounts,
//! what each sign-in's program last said of who is signed in and how much is used, the screens of
//! the held sessions the client is showing, and the details of the tasks it has open. It only
//! reads.
use crate::board::{Board, Snapshot};
use crate::transcripts::{
    scan_claude_subagent_files, ProviderKind, SubagentInfo, TranscriptCursor, CARD_SUBAGENTS,
};
use crate::{attach, home, limits, session, usage};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

// Asking the board whether anything was committed is one read of a counter, so it is asked often
// and a snapshot is taken only when the answer changes.
const TICK: Duration = Duration::from_millis(150);
// Owner locks, ended processes and expired tickets change a snapshot without any commit.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
const FILES: Duration = Duration::from_secs(1);
const SCREENS: Duration = Duration::from_millis(400);
// A holder that has not answered in this long is said to be gone, until it answers.
const SILENT: Duration = Duration::from_secs(3);
// After this long without an answer, drop the pending entry so the holder can be retried.
const SCREEN_RETRY: Duration = Duration::from_secs(15);
// Cap client request line size so a buggy client without a newline cannot grow memory unbounded.
const MAX_REQUEST_BYTES: usize = 64 << 10;
// A client shows a few sessions at once. More would keep their holders busy for nothing.
const MOST_WATCHED: usize = 8;
const BATCH: u32 = 1000;

#[derive(Deserialize)]
struct Request {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    ids: Vec<u32>,
    lines: Option<u16>,
}

struct Feed<W: Write> {
    out: W,
    // The error line sent last, so that one that keeps happening is said once.
    said: Option<String>,
}

impl<W: Write> Feed<W> {
    // `type` comes first, so that a client knows what a line is before reading the rest.
    fn send(&mut self, kind: &str, body: Value) -> io::Result<()> {
        #[derive(Serialize)]
        struct Line<'a> {
            #[serde(rename = "type")]
            kind: &'a str,
            #[serde(flatten)]
            body: Value,
        }
        serde_json::to_writer(&mut self.out, &Line { kind, body })?;
        self.out.write_all(b"\n")?;
        self.out.flush()?;
        if kind != "error" {
            self.said = None;
        }
        Ok(())
    }

    fn error(&mut self, text: String) -> io::Result<()> {
        if self.said.as_ref() == Some(&text) {
            return Ok(());
        }
        self.send("error", json!({ "error": &text }))?;
        self.said = Some(text);
        Ok(())
    }

    // Send a value under its own name when it differs from the one sent last.
    fn update(&mut self, kind: &str, value: Value, sent: &mut Option<Value>) -> io::Result<()> {
        if sent.as_ref() == Some(&value) {
            return Ok(());
        }
        let mut body = serde_json::Map::new();
        body.insert(kind.to_owned(), value.clone());
        self.send(kind, Value::Object(body))?;
        *sent = Some(value);
        Ok(())
    }
}

/// Follow a board until the client closes its input or stops reading.
pub fn follow(db: &mut Board, backlog: u32) -> Result<u8> {
    let requests = listen();
    let mut feed = Feed {
        out: io::stdout().lock(),
        said: None,
    };
    // A client that has gone cannot be told anything, so a failed write ends the feed quietly.
    let _ = run(db, backlog, &requests, &mut feed);
    Ok(0)
}

// Requests arrive on their own thread, so that waiting for one is also the pause between looks.
// The channel closes when the client's input ends.
fn listen() -> Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            match (&mut input)
                .take((MAX_REQUEST_BYTES + 1) as u64)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.len() > MAX_REQUEST_BYTES && !line.ends_with(b"\n") {
                        // Drain the oversized line until newline or EOF instead of buffering it.
                        loop {
                            let mut drain = Vec::new();
                            match (&mut input)
                                .take(MAX_REQUEST_BYTES as u64)
                                .read_until(b'\n', &mut drain)
                            {
                                Ok(0) | Err(_) => return,
                                Ok(_) if drain.ends_with(b"\n") => break,
                                Ok(_) => continue,
                            }
                        }
                        continue;
                    }
                    if send.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    receive
}

// A file's modified time and length, which change whenever it is replaced. None while it is absent.
fn stamp(file: Option<&PathBuf>) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(file?).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn board<W: Write>(
    db: &mut Board,
    feed: &mut Feed<W>,
    sent: &mut Option<(Snapshot, bool)>,
    force: bool,
) -> io::Result<()> {
    let mut snapshot = match db.snapshot() {
        Ok(snapshot) => snapshot,
        Err(e) => return feed.error(format!("Cannot read the board: {e:#}")),
    };
    // What each task's sessions moved on their sign-ins, as `list --json` gives it.
    if let Err(e) = crate::history::fill(db, &mut snapshot.tasks) {
        return feed.error(format!("Cannot read the board's runs: {e:#}"));
    }
    let trusted = home::trusted(db).unwrap_or(false);
    let same = sent
        .as_ref()
        .is_some_and(|(s, t)| *s == snapshot && *t == trusted);
    if force || !same {
        feed.send("board", json!({ "trusted": trusted, "board": &snapshot }))?;
        *sent = Some((snapshot, trusted));
    }
    Ok(())
}

fn events<W: Write>(db: &Board, feed: &mut Feed<W>, cursor: &mut i64) -> io::Result<()> {
    loop {
        let batch = match db.events(None, *cursor, BATCH) {
            Ok(batch) => batch,
            Err(e) => return feed.error(format!("Cannot read the board's events: {e:#}")),
        };
        let Some(last) = batch.last() else {
            return Ok(());
        };
        *cursor = last.id;
        let full = batch.len() == BATCH as usize;
        feed.send("events", json!({ "events": batch }))?;
        if !full {
            return Ok(());
        }
    }
}

fn prefs<W: Write>(db: &Board, feed: &mut Feed<W>, sent: &mut Option<Value>) -> io::Result<()> {
    match db.prefs("ui.") {
        Ok(all) => {
            let all = all.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
            feed.update("prefs", Value::Object(all), sent)
        }
        Err(e) => feed.error(format!("Cannot read the board's preferences: {e:#}")),
    }
}

fn look<W: Write>(feed: &mut Feed<W>, sent: &mut Option<Value>) -> io::Result<()> {
    match home::look() {
        Ok(look) => feed.update("look", look, sent),
        Err(e) => feed.error(format!("{e:#}")),
    }
}

fn accounts<W: Write>(feed: &mut Feed<W>, sent: &mut Option<Value>) -> io::Result<()> {
    feed.update("accounts", limits::accounts(), sent)
}

// The sign-ins a session was last seen to stop at a usage limit on.
fn noted<W: Write>(feed: &mut Feed<W>, sent: &mut Option<Value>) -> io::Result<()> {
    feed.update("limits", limits::rows(), sent)
}

// Every sign-in, with who is signed in and how much is used, as its program last said.
fn used<W: Write>(feed: &mut Feed<W>, sent: &mut Option<Value>) -> io::Result<()> {
    feed.update("usage", usage::rows(), sent)
}

fn horizon<W: Write>(db: &Board, feed: &mut Feed<W>, sent: &mut Option<Value>) -> io::Result<()> {
    feed.update("horizon", crate::horizon::status_value(db), sent)
}

// What changes when a sign-in comes, goes or is read again: the list of accounts, the folders
// sign-ins are found in, the notes of limits and the readings.
fn sign_in_stamps(files: &[PathBuf]) -> Vec<Option<(SystemTime, u64)>> {
    files.iter().map(|file| stamp(Some(file))).collect()
}

// The screens a client is showing. A holder is asked for its screen on a thread of its own, so
// that one which has stopped answering holds up nothing else on the feed: the board, the events
// and the other screens keep coming.
struct Screens {
    answers: Sender<(u32, u64, Option<String>)>,
    answered: Receiver<(u32, u64, Option<String>)>,
    next_gen: u64,
    // The holders that have been asked and have not answered, their generation and ask time.
    asked: HashMap<u32, (u64, Instant)>,
    // What the client was last sent for each task. None after it was told the screen is gone.
    shown: HashMap<u32, Option<String>>,
}

impl Screens {
    fn new() -> Self {
        let (answers, answered) = mpsc::channel();
        Self {
            answers,
            answered,
            next_gen: 0,
            asked: HashMap::new(),
            shown: HashMap::new(),
        }
    }

    // A screen is sent when its text changes. One that cannot be read is said to be gone once,
    // until it can be read again.
    fn tell<W: Write>(&mut self, feed: &mut Feed<W>, id: u32, text: Option<String>) -> io::Result<()> {
        match text {
            Some(text) => {
                if !matches!(self.shown.get(&id), Some(Some(last)) if *last == text) {
                    feed.send("screen", json!({ "id": id, "text": &text }))?;
                    self.shown.insert(id, Some(text));
                }
            }
            None => {
                if !matches!(self.shown.get(&id), Some(None)) {
                    feed.send("screen", json!({ "id": id, "text": "", "gone": true }))?;
                    self.shown.insert(id, None);
                }
            }
        }
        Ok(())
    }

    // Pass on the answers that have come, say which holders have kept silent too long, and
    // evict entries past SCREEN_RETRY so silent holders do not stay stuck forever.
    fn collect<W: Write>(&mut self, feed: &mut Feed<W>, watched: &[u32]) -> io::Result<()> {
        while let Ok((id, gen, text)) = self.answered.try_recv() {
            if self.asked.get(&id).is_some_and(|(cur, _)| *cur == gen) {
                self.asked.remove(&id);
                if watched.contains(&id) {
                    self.tell(feed, id, text)?;
                }
            }
        }
        let mut silent = Vec::new();
        let mut expired = Vec::new();
        for (&id, &(_, since)) in &self.asked {
            let elapsed = since.elapsed();
            if watched.contains(&id) && elapsed >= SILENT {
                silent.push(id);
            }
            if elapsed >= SCREEN_RETRY {
                expired.push(id);
            }
        }
        for id in silent {
            self.tell(feed, id, None)?;
        }
        for id in expired {
            self.asked.remove(&id);
        }
        Ok(())
    }

    // Ask each holder that is not still being waited for.
    fn ask<W: Write>(&mut self, db: &Board, feed: &mut Feed<W>, watched: &[u32], lines: u16) -> io::Result<()> {
        for &id in watched {
            if self.asked.contains_key(&id) {
                continue;
            }
            // Finding the way in is a read of the board, which stays on this thread.
            let Ok(endpoint) = db.endpoint(id) else {
                self.tell(feed, id, None)?;
                continue;
            };
            self.next_gen = self.next_gen.wrapping_add(1);
            let gen = self.next_gen;
            let answers = self.answers.clone();
            self.asked.insert(id, (gen, Instant::now()));
            thread::spawn(move || {
                let _ = answers.send((id, gen, attach::screen_at(&endpoint, lines).ok()));
            });
        }
        Ok(())
    }
}

type SubagentCursors = HashMap<u32, (PathBuf, BTreeMap<PathBuf, TranscriptCursor>)>;

fn merge_subagents(main: &[SubagentInfo], scanned: Vec<SubagentInfo>) -> Value {
    let mut merged: BTreeMap<String, SubagentInfo> = main
        .iter()
        .cloned()
        .map(|a| (a.id.clone(), a))
        .collect();
    for sub in scanned {
        merged
            .entry(sub.id.clone())
            .and_modify(|existing| {
                if sub.steps > existing.steps {
                    existing.steps = sub.steps;
                }
                if existing.role == "agent" && sub.role != "agent" {
                    existing.role = sub.role.clone();
                }
                if !existing.state.is_terminal() && sub.state.is_terminal() {
                    existing.state = sub.state;
                    existing.ended_at = sub.ended_at.or(existing.ended_at);
                }
                existing.updated_at = match (existing.updated_at, sub.updated_at) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            })
            .or_insert(sub);
    }
    let mut all: Vec<SubagentInfo> = merged.into_values().collect();
    if all.len() > CARD_SUBAGENTS {
        all.sort_by_key(|a| {
            (
                a.state.is_terminal(),
                std::cmp::Reverse(a.updated_at.or(a.ended_at).or(a.started_at).unwrap_or(0)),
            )
        });
        all.truncate(CARD_SUBAGENTS);
        all.sort_by(|a, b| a.id.cmp(&b.id));
    }
    Value::Array(
        all.into_iter()
            .map(|a| json!({ "id": a.id, "role": a.role, "state": a.state, "steps": a.steps }))
            .collect(),
    )
}

// What a client shows for a task it has open, sent when it changes. Only refreshes tasks whose
// `updated` timestamp changed (or on explicit `detail`/`refresh`). Persists the transcript
// cursor to `session::TRANSCRIPT_READER` whenever reading it moved the cursor.
fn details<W: Write>(
    db: &Board,
    feed: &mut Feed<W>,
    opened: &[u32],
    snapshot: Option<&Snapshot>,
    force: bool,
    sent: &mut HashMap<u32, Value>,
    updated_seen: &mut HashMap<u32, i64>,
    readers: &mut HashMap<u32, TranscriptCursor>,
    sub_cursors: &mut SubagentCursors,
) -> io::Result<()> {
    readers.retain(|id, _| opened.contains(id));
    sub_cursors.retain(|id, _| opened.contains(id));
    updated_seen.retain(|id, _| opened.contains(id));
    for &id in opened {
        let current_updated = snapshot
            .and_then(|s| s.tasks.iter().find(|t| t.id == id))
            .map(|t| t.updated);
        if !force {
            if let (Some(cur), Some(&prev)) = (current_updated, updated_seen.get(&id)) {
                if cur == prev {
                    continue;
                }
            }
        }
        match db.detail(id, false) {
            Ok(mut detail) => {
                if let Some((kind, path)) = session::transcript(db, id) {
                    let same = |c: &TranscriptCursor| c.path == path && c.provider == kind;
                    let (reader, moved) = match readers.remove(&id).filter(same) {
                        Some(mut reader) => match reader.advance() {
                            Ok(report) => (Some(reader), report.lines_parsed > 0 || report.reset),
                            Err(_) => (Some(reader), false),
                        },
                        None => {
                            let saved = db.fact(id, session::TRANSCRIPT_READER).ok().flatten();
                            match TranscriptCursor::resume(saved.as_deref(), &path, kind) {
                                Ok((reader, moved)) => (Some(reader), moved),
                                Err(_) => (None, false),
                            }
                        }
                    };
                    if let Some(reader) = reader {
                        reader.fill_card(&mut detail);
                        if kind == ProviderKind::Claude {
                            let entry = sub_cursors
                                .entry(id)
                                .or_insert_with(|| (path.clone(), BTreeMap::new()));
                            if entry.0 != path {
                                entry.0 = path.clone();
                                entry.1.clear();
                            }
                            let scanned = scan_claude_subagent_files(&path, &mut entry.1);
                            if !scanned.is_empty() {
                                detail["subagents"] = merge_subagents(&reader.subagents(), scanned);
                            }
                        } else {
                            sub_cursors.remove(&id);
                        }
                        if moved {
                            if let Ok(json) = serde_json::to_string(&reader) {
                                let _ = db.set_fact(id, session::TRANSCRIPT_READER, &json);
                            }
                        }
                        readers.insert(id, reader);
                    }
                } else {
                    sub_cursors.remove(&id);
                }
                if let Some(cur) = current_updated {
                    updated_seen.insert(id, cur);
                }
                if sent.get(&id) != Some(&detail) {
                    feed.send("detail", detail.clone())?;
                    sent.insert(id, detail);
                }
            }
            Err(e) => feed.error(format!("Cannot read task #{id}: {e:#}"))?,
        }
    }
    Ok(())
}

fn run<W: Write>(
    db: &mut Board,
    backlog: u32,
    requests: &Receiver<Vec<u8>>,
    feed: &mut Feed<W>,
) -> io::Result<()> {
    feed.send(
        "hello",
        json!({
            "protocol": 1,
            "command": env!("CARGO_PKG_VERSION"),
            "project": session::plain(&db.project).to_string_lossy(),
        }),
    )?;

    // The counter is read before the snapshot, so a commit between the two is looked at again.
    let mut seen = db.data_version().ok();
    let mut looked = Instant::now();
    let mut sent_board = None;
    board(db, feed, &mut sent_board, true)?;

    let recent = if backlog > 0 {
        db.latest(backlog)
    } else {
        Ok(Vec::new())
    };
    let mut cursor = match recent {
        Ok(recent) if !recent.is_empty() => {
            let last = recent[recent.len() - 1].id;
            feed.send("events", json!({ "events": recent }))?;
            last
        }
        Ok(_) => db.last_event().unwrap_or(0),
        Err(e) => {
            feed.error(format!("Cannot read the board's events: {e:#}"))?;
            db.last_event().unwrap_or(0)
        }
    };

    let mut sent_prefs = None;
    prefs(db, feed, &mut sent_prefs)?;
    let mut horizon_stamp = crate::horizon::catalog_stamp();
    let mut sent_horizon = None;
    horizon(db, feed, &mut sent_horizon)?;

    let look_file = home::look_file().ok();
    let mut sign_in_files: Vec<PathBuf> = [home::accounts_file().ok(), home::order_file().ok(), limits::folder().ok(), usage::folder().ok()]
        .into_iter()
        .flatten()
        .collect();
    for provider in crate::provider::PROVIDERS {
        sign_in_files.extend(home::sign_in_folders(provider));
    }
    let mut checked = Instant::now();
    let mut look_stamp = stamp(look_file.as_ref());
    let mut sign_in_stamp = sign_in_stamps(&sign_in_files);
    let mut sent_look = None;
    let mut sent_accounts = None;
    let mut sent_limits = None;
    let mut sent_usage = None;
    look(feed, &mut sent_look)?;
    accounts(feed, &mut sent_accounts)?;
    noted(feed, &mut sent_limits)?;
    used(feed, &mut sent_usage)?;

    let mut watched: Vec<u32> = Vec::new();
    let mut lines = 0;
    let mut screens = Screens::new();
    let mut screened = Instant::now();
    let mut opened: Vec<u32> = Vec::new();
    let mut sent_details = HashMap::new();
    let mut detail_updated = HashMap::new();
    let mut readers = HashMap::new();
    let mut sub_cursors = SubagentCursors::new();
    loop {
        let first = match requests.recv_timeout(TICK) {
            Ok(line) => Some(line),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let mut refresh = false;
        let mut rescreen = false;
        let mut reopened = false;
        let mut force_details = false;
        for line in first.into_iter().chain(requests.try_iter()) {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice::<Request>(&line) {
                Ok(r) if r.kind == "watch" => {
                    watched.clear();
                    for id in r.ids {
                        if !watched.contains(&id) && watched.len() < MOST_WATCHED {
                            watched.push(id);
                        }
                    }
                    lines = r.lines.unwrap_or(0);
                    screens.shown.retain(|id, _| watched.contains(id));
                    rescreen = true;
                }
                Ok(r) if r.kind == "detail" => {
                    opened.clear();
                    for id in r.ids {
                        if !opened.contains(&id) && opened.len() < MOST_WATCHED {
                            opened.push(id);
                        }
                    }
                    // Asked again, a client is answered again: its page may have been rebuilt.
                    sent_details.clear();
                    detail_updated.clear();
                    reopened = true;
                    force_details = true;
                }
                Ok(r) if r.kind == "refresh" => {
                    refresh = true;
                    sent_details.clear();
                    detail_updated.clear();
                    force_details = true;
                }
                Ok(_) => {}
                Err(e) => feed.error(format!("Unreadable request: {e}"))?,
            }
        }

        let version = match db.data_version() {
            Ok(version) => Some(version),
            Err(e) => {
                feed.error(format!("Cannot read the board: {e:#}"))?;
                None
            }
        };
        if refresh || version != seen || looked.elapsed() >= LOOK_AGAIN {
            seen = version;
            looked = Instant::now();
            board(db, feed, &mut sent_board, refresh)?;
            events(db, feed, &mut cursor)?;
            prefs(db, feed, &mut sent_prefs)?;
            horizon(db, feed, &mut sent_horizon)?;
            reopened = true;
        }
        if reopened && !opened.is_empty() {
            details(
                db,
                feed,
                &opened,
                sent_board.as_ref().map(|(s, _)| s),
                force_details,
                &mut sent_details,
                &mut detail_updated,
                &mut readers,
                &mut sub_cursors,
            )?;
        }

        if checked.elapsed() >= FILES {
            checked = Instant::now();
            let now = stamp(look_file.as_ref());
            if now != look_stamp {
                look_stamp = now;
                look(feed, &mut sent_look)?;
            }
            // A note that comes or goes changes what is said of an account, and an account
            // that is named or found changes which notes and readings are its own.
            let now = sign_in_stamps(&sign_in_files);
            if now != sign_in_stamp {
                sign_in_stamp = now;
                accounts(feed, &mut sent_accounts)?;
                noted(feed, &mut sent_limits)?;
                used(feed, &mut sent_usage)?;
            }
            let now = crate::horizon::catalog_stamp();
            if now != horizon_stamp {
                horizon_stamp = now;
                horizon(db, feed, &mut sent_horizon)?;
            }
        }

        screens.collect(feed, &watched)?;
        if !watched.is_empty() && (rescreen || screened.elapsed() >= SCREENS) {
            screened = Instant::now();
            screens.ask(db, feed, &watched, lines)?;
        }
    }
}
