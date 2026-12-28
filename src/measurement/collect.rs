//! The measuring process. It runs in the foreground, looks at the board and at the files of the
//! board's own running sessions every two seconds, and ends when the user says so.

use super::consent::{may_read, Asking, Grant, PHRASE};
use super::control::{Control, Progress, State as Phase, Want};
use super::fact::{Dropped, Fact};
use super::ledger::{Asked, Ledger, Place, Stream};
use super::metric::{Metric, Reason};
use super::record::{Interruption, Record, Run, State, Tag, Teller, Verdict};
use super::source::{head, Adapter, Tail};
use super::{summary, Provider};
use crate::board::Board;
use crate::util::{fsx, time::now_i64};
use crate::{home, models, session, transcripts};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LISTEN: Duration = Duration::from_millis(250);
const LOOK: Duration = Duration::from_secs(2);
/// A new session's file can be older than the first look at its task.
const LEAD_MS: u64 = 5_000;
/// How long a session that ended is still read, for its last lines.
const GRACE: Duration = Duration::from_secs(10);
/// So many refused lines in a row say that the provider changed its format.
const DRIFT: u32 = 20;
const USAGE_LIMIT: usize = 16 << 20;

struct Source {
    provider: Provider,
    stream: Stream,
    adapter: Adapter,
    /// None while it is not being read.
    tail: Option<Tail>,
    since: u64,
    /// Grok's file of totals, and what it looked like when it was last read.
    usage: Option<(PathBuf, Option<(SystemTime, u64)>)>,
    /// A subagent's own name, until it is known to be measured.
    child: Option<String>,
}

struct Watched {
    provider: Provider,
    place: Place,
    session: String,
    asked: Asked,
    attempt: u32,
    state: Option<State>,
    first_seen: Instant,
    since: u64,
    /// Since when its session is over.
    over: Option<Instant>,
    sources: HashMap<PathBuf, Source>,
}

struct Row {
    id: u32,
    state: State,
    attempt: u32,
    provider: Provider,
    asked: Asked,
    parent: Option<u32>,
    session: String,
}

pub(super) struct Collector<'a> {
    board: &'a Board,
    control: &'a Control,
    grant: Grant,
    generation: u64,
    mark: (PathBuf, String),
    ledger: Ledger,
    /// The newest revision of each record, in the order of their first.
    records: Vec<Record>,
    places: HashMap<String, usize>,
    watched: HashMap<u32, Watched>,
    attempts: HashMap<u32, u32>,
    /// Counted starts that have no reading yet.
    awaited: HashSet<u32>,
    refused: HashMap<Provider, u32>,
    drifted: HashSet<Provider>,
    began: i64,
    since: u64,
    events: i64,
    seen: Option<i64>,
    last_prune_day: Option<i64>,
    transcripts_version: Option<i64>,
    transcript_cache: HashMap<u32, (u32, PathBuf)>,
}

fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or_default()
}

fn ms(seconds: i64) -> u64 {
    u64::try_from(seconds).unwrap_or_default().saturating_mul(1000)
}

/// Asks for consent in this terminal, and measures until told to stop.
pub(crate) fn start(project: &Path, grant: Grant) -> Result<()> {
    grant.check()?;
    let board = Board::open_preview(project)?;
    home::require(&board)?;
    let control = Control::of(&board)?;
    ensure!(io::stdin().is_terminal() && io::stderr().is_terminal(), "Measuring starts only in a terminal, where you can agree to it");
    if grant.keep_days > 0 {
        control.store().protect().context("Nothing can be kept here. Leave out --keep to measure without keeping")?;
    }
    eprintln!("{}", grant.told(&board.project));
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    ensure!(answer.trim() == PHRASE, "Nothing was started");
    ensure!(home::trusted(&board)?, "This board is no longer marked as yours. Nothing was started");

    let is_cut = Arc::new(AtomicBool::new(false));
    let cut = is_cut.clone();
    ctrlc::set_handler(move || cut.store(true, Ordering::Release))?;
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("No random numbers are available"))?;
    let generation = u64::from_ne_bytes(bytes) >> 11;
    let owner = control.begin(&grant, generation)?;
    let mut collector = Collector::new(&board, &control, grant, generation)?;
    let ended = collector.run(&is_cut);
    collector.ledger.ended();
    let kept = collector.flush();
    let why = match (&ended, &kept) {
        (Ok(why), Ok(())) => why,
        _ => "fault",
    };
    control.finish(generation, collector.progress(), why)?;
    drop(owner);
    eprintln!("\nMeasuring stopped: {}", why.replace('_', " "));
    println!("{}", serde_json::to_string_pretty(&summary::of(&collector.records))?);
    let result = ended.and(kept);
    if let Err(err) = &result {
        eprintln!("{err:#}");
    }
    if io::stdout().is_terminal() {
        // The editor closes this terminal with the process, and the summary with it.
        eprintln!("Press Enter to close.");
        let _ = io::stdin().read_line(&mut String::new());
    }
    result
}

impl<'a> Collector<'a> {
    pub(super) fn new(board: &'a Board, control: &'a Control, grant: Grant, generation: u64) -> Result<Self> {
        let listed = models::kept().unwrap_or_default();
        let listed = listed.values().flat_map(|listed| &listed.models).map(|model| model.id.to_ascii_lowercase()).collect();
        let mut collector = Self {
            board,
            control,
            ledger: Ledger::new(listed, grant.starts_counted, crate::wire::secret),
            grant,
            generation,
            mark: home::mark(board)?.context("This board has no identity")?,
            records: Vec::new(),
            places: HashMap::new(),
            watched: HashMap::new(),
            attempts: HashMap::new(),
            awaited: HashSet::new(),
            refused: HashMap::new(),
            drifted: HashSet::new(),
            began: now_i64(),
            since: 0,
            events: 0,
            seen: None,
            last_prune_day: None,
            transcripts_version: None,
            transcript_cache: HashMap::new(),
        };
        collector.baseline()?;
        Ok(collector)
    }

    /// Nothing from before this moment counts.
    pub(super) fn baseline(&mut self) -> Result<()> {
        self.since = now_ms();
        self.events = self.board.last_event()?;
        self.attempts = self.rows()?.into_iter().map(|row| (row.id, row.attempt)).collect();
        self.awaited.clear();
        self.seen = None;
        self.transcripts_version = None;
        self.transcript_cache.clear();
        Ok(())
    }

    fn run(&mut self, is_cut: &AtomicBool) -> Result<&'static str> {
        let (mut phase, mut looked) = (Phase::Active, None::<Instant>);
        eprintln!("Measuring. Ctrl+C stops it.");
        loop {
            if is_cut.load(Ordering::Acquire) {
                return Ok("stopped");
            }
            if !home::trusted_mark(&self.mark.0, &self.mark.1) {
                return Ok("trust_removed");
            }
            match (self.control.heard(self.generation)?, phase) {
                (None, _) => return Ok("replaced"),
                (Some(Want::Stop), Phase::Active) => {
                    // A verdict given just before still counts.
                    self.happened()?;
                    return Ok("stopped");
                }
                (Some(Want::Stop), _) => return Ok("stopped"),
                (Some(Want::Pause), Phase::Active) => {
                    self.pause()?;
                    phase = Phase::Paused;
                    self.control.report(self.generation, phase, self.progress())?;
                    eprintln!("\nPaused. Nothing is read.");
                }
                (Some(Want::Run), Phase::Paused) => {
                    self.baseline()?;
                    (phase, looked) = (Phase::Active, None);
                    self.control.report(self.generation, phase, self.progress())?;
                    eprintln!("Measuring again, from now on.");
                }
                (Some(Want::Run), Phase::Active) if looked.is_none_or(|at| at.elapsed() >= LOOK) => {
                    looked = Some(Instant::now());
                    let before = self.progress();
                    self.look_checked(true)?;
                    self.flush()?;
                    if self.progress() != before {
                        self.control.report(self.generation, phase, self.progress())?;
                        self.show();
                    }
                }
                _ => {}
            }
            std::thread::sleep(LISTEN);
        }
    }

    pub(super) fn progress(&self) -> Progress {
        Progress {
            tasks: self.watched.len() as u64,
            calls: self.ledger.calls(),
            readings: self.ledger.readings(),
            set_aside: self.ledger.set_aside(),
            gaps: self.ledger.gaps(),
        }
    }

    fn show(&self) {
        let now = self.progress();
        eprint!("\r{} tasks, {} readings, {} known calls, {} set aside, {} gaps   ", now.tasks, now.readings, now.calls, now.set_aside, now.gaps);
        let _ = io::stderr().flush();
    }

    /// Lets go of every file. What comes next begins anew.
    pub(super) fn pause(&mut self) -> Result<()> {
        self.happened()?;
        self.ledger.paused();
        for source in self.watched.values_mut().flat_map(|task| task.sources.values_mut()) {
            if source.tail.take().is_some() {
                source.stream.rebase();
                source.adapter.rebase();
                self.ledger.stream_gap(&source.stream, Reason::Gap)?;
            }
        }
        self.flush()
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        self.ledger.cover()?;
        let records = self.ledger.take_records();
        if records.is_empty() {
            return Ok(());
        }
        if self.grant.keep_days > 0 {
            let store = self.control.store();
            let now = now_i64();
            let day = now.div_euclid(86_400);
            if self.last_prune_day != Some(day) {
                store.prune(now)?;
                self.last_prune_day = Some(day);
            }
            store.append(&format!("{:x}", self.generation), self.grant.keep_days, &records, now)?;
        }
        for record in records {
            match self.places.get(&record.event_id) {
                Some(place) => self.records[*place] = record,
                None => {
                    self.places.insert(record.event_id.clone(), self.records.len());
                    self.records.push(record);
                }
            }
        }
        Ok(())
    }

    pub(super) fn look(&mut self) -> Result<()> {
        let is_allowed = home::trusted_mark(&self.mark.0, &self.mark.1)
            && self.control.heard(self.generation)? == Some(Want::Run);
        self.look_checked(is_allowed)
    }

    fn look_checked(&mut self, is_allowed: bool) -> Result<()> {
        // The number moves with each write of another process.
        let version = self.board.data_version()?;
        if self.seen != Some(version) {
            self.board()?;
            self.seen = Some(version);
        }
        if self.transcripts_version != Some(version) {
            self.transcript_cache.clear();
            self.transcripts_version = Some(version);
        }
        if !is_allowed {
            return Ok(());
        }
        let mut tasks = std::mem::take(&mut self.watched);
        let result = tasks.iter_mut().try_for_each(|(id, task)| self.task(*id, task));
        self.watched = tasks;
        result
    }

    // ---- The board

    /// The columns that measuring needs. No titles, prompts or accounts.
    fn rows(&self) -> Result<Vec<Row>> {
        let mut query = self.board.conn().prepare_cached(
            "SELECT id,state,attempt,provider,model,effort,permission,parent,session FROM tasks",
        )?;
        let mut rows = query.query([])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let Some(provider) = Provider::of(&row.get::<_, String>(3)?).filter(|provider| self.grant.allows(*provider)) else {
                continue;
            };
            let state = match row.get::<_, String>(1)?.as_str() {
                "queued" => State::Queued,
                "starting" => State::Starting,
                "running" => State::Running,
                "review" => State::Review,
                "failed" => State::Failed,
                "done" => State::Done,
                _ => bail!("The board has a state that is not known here"),
            };
            found.push(Row {
                id: row.get(0)?,
                state,
                attempt: row.get(2)?,
                provider,
                asked: Asked { model: row.get(4)?, effort: row.get(5)?, permission: row.get(6)? },
                parent: row.get(7)?,
                session: row.get(8)?,
            });
        }
        Ok(found)
    }

    fn root(&self, task: u32) -> Result<u32> {
        let mut query = self.board.conn().prepare_cached("SELECT parent FROM tasks WHERE id=?1")?;
        let mut root = task;
        for _ in 0..64 {
            let mut rows = query.query([root])?;
            match rows.next()?.map(|row| row.get::<_, Option<u32>>(0)).transpose()?.flatten() {
                Some(parent) if parent != task => root = parent,
                _ => break,
            }
        }
        Ok(root)
    }

    fn board(&mut self) -> Result<()> {
        for row in self.rows()? {
            let earlier = self.attempts.insert(row.id, row.attempt).unwrap_or(0);
            if self.grant.starts_counted && row.attempt > earlier {
                (earlier..row.attempt).for_each(|_| self.ledger.started());
                self.awaited.insert(row.id);
            }
            let is_live = matches!(row.state, State::Starting | State::Running);
            if !is_live && !self.watched.contains_key(&row.id) {
                continue;
            }
            self.watch(row, is_live)?;
        }
        self.happened()
    }

    fn watch(&mut self, row: Row, is_live: bool) -> Result<()> {
        // A session that began a moment ago counts whole, but nothing from before the baseline does.
        let since = now_ms().saturating_sub(LEAD_MS).max(self.since);
        if !self.watched.contains_key(&row.id) {
            let place = Place { task: row.id, root: self.root(row.id)? };
            self.ledger.seen(place, row.parent)?;
            self.watched.insert(row.id, Watched {
                provider: row.provider,
                place,
                session: String::new(),
                asked: row.asked.clone(),
                attempt: row.attempt,
                state: None,
                first_seen: Instant::now(),
                since,
                over: None,
                sources: HashMap::new(),
            });
        }
        let Some(task) = self.watched.get_mut(&row.id) else { return Ok(()) };
        if task.attempt != row.attempt || task.provider != row.provider || (is_live && task.over.is_some_and(|at| at.elapsed() > GRACE)) {
            // What the session did between its runs was not the board's.
            (task.provider, task.attempt, task.since) = (row.provider, row.attempt, since);
            for source in task.sources.values_mut() {
                source.tail = None;
                source.stream.restart(row.asked.clone());
                source.adapter.rebase();
            }
        }
        (task.session, task.asked) = (row.session, row.asked);
        task.over = match (is_live, task.over) {
            (true, _) => None,
            (false, None) => Some(Instant::now()),
            (false, over) => over,
        };
        if task.state != Some(row.state) {
            task.state = Some(row.state);
            let elapsed = u64::try_from(task.first_seen.elapsed().as_millis()).unwrap_or_default();
            self.ledger.state(task.place, row.state, elapsed)?;
        }
        let place = task.place;
        self.runs(place)
    }

    fn runs(&mut self, place: Place) -> Result<()> {
        let mut query = self.board.conn().prepare_cached(
            "SELECT r.attempt,r.started,r.ended,t.created FROM runs r JOIN tasks t ON t.id=r.task
             WHERE r.task=?1 AND (r.ended IS NULL OR r.ended>=?2)",
        )?;
        let mut rows = query.query((place.task, self.began))?;
        while let Some(row) = rows.next()? {
            let (attempt, started, ended, created): (u32, i64, Option<i64>, i64) =
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            // Only the first wait has a known beginning.
            let is_known = attempt == 1 && created >= self.began;
            let start_ms = ms(started - self.began);
            self.ledger.attempt(place, attempt, Run {
                queued_ms: if is_known { Metric::derived_ms(ms(started - created)) } else { Metric::no_ms(Reason::BaselineMissing) },
                start_ms,
                end_ms: ended.map(|ended| ms(ended - self.began).max(start_ms)),
            })?;
        }
        Ok(())
    }

    /// What happened to the watched tasks. Free text of an event is never fetched.
    fn happened(&mut self) -> Result<()> {
        let mut query = self.board.conn().prepare_cached(
            "SELECT id,task,kind,CASE kind
               WHEN 'checks' THEN data='passed'
               WHEN 'hook' THEN CASE WHEN json_valid(data) THEN json_extract(data,'$.event') END
               WHEN 'limit' THEN ''
               ELSE substr(data,1,32) END
             FROM events WHERE id>?1 AND kind IN ('checks','hook','limit','grade','measure.tag','measure.verdict') ORDER BY id",
        )?;
        let mut rows = query.query([self.events])?;
        while let Some(row) = rows.next()? {
            let event: i64 = row.get(0)?;
            self.events = event;
            let Some(place) = self.watched.get(&row.get(1)?).map(|task| task.place) else { continue };
            let kind: String = row.get(2)?;
            if kind == "checks" {
                self.ledger.checked(place, event, row.get(3)?)?;
                continue;
            }
            let word = row.get::<_, Option<String>>(3)?.unwrap_or_default();
            match (kind.as_str(), word.as_str()) {
                ("limit", _) => {
                    self.ledger.interrupted(place, Interruption::Capacity)?;
                    self.ledger.intervened(place, event, Tag::Capacity, Teller::Board)?;
                }
                ("hook", "Interrupt") => self.ledger.interrupted(place, Interruption::User)?,
                ("hook", "StopFailure") => self.ledger.interrupted(place, Interruption::Error)?,
                ("hook", "PermissionRequest") => self.ledger.intervened(place, event, Tag::Approval, Teller::Board)?,
                ("grade", "pass") => self.ledger.judged(place, Verdict::Pass)?,
                ("grade", "fail") => self.ledger.judged(place, Verdict::Rejected)?,
                ("measure.verdict", word) => {
                    if let Ok(verdict) = serde_json::from_value(Value::from(word)) {
                        self.ledger.judged(place, verdict)?;
                    }
                }
                ("measure.tag", word) => {
                    let tag = serde_json::from_value(Value::from(word)).unwrap_or(Tag::Unknown);
                    self.ledger.intervened(place, event, tag, Teller::User)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    // ---- The sessions

    fn task(&mut self, id: u32, task: &mut Watched) -> Result<()> {
        if task.over.is_some_and(|at| at.elapsed() > GRACE) {
            for source in task.sources.values_mut() {
                source.tail = None;
            }
            return Ok(());
        }
        let provider = task.provider;
        let is_allowed = may_read(Asking {
            is_running: true,
            is_trusted: true,
            is_current: true,
            is_chosen: self.grant.allows(provider),
            needs_transcript: provider.needs_transcript(),
            may_read_transcripts: self.grant.transcripts,
        });
        if !is_allowed || self.drifted.contains(&provider) {
            return Ok(());
        }
        let main = match self.transcript_cache.get(&id) {
            Some((att, cached)) if *att == task.attempt => cached.clone(),
            _ => {
                let Some((_, path)) = session::transcript(self.board, id) else { return Ok(()) };
                let Some(safe) = crate::cli::safe_transcript_path(&path) else { return Ok(()) };
                self.transcript_cache.insert(id, (task.attempt, safe.clone()));
                safe
            }
        };
        if provider == Provider::Grok {
            let Some(folder) = main.parent() else { return Ok(()) };
            return self.source(task, &folder.join("events.jsonl"), None);
        }
        self.source(task, &main, None)?;
        if provider == Provider::Claude {
            let mut files = Vec::new();
            transcripts::collect_claude_subagent_files(&main.with_extension("").join("subagents"), 0, &mut files);
            for file in files {
                let is_new = fs::metadata(&file).and_then(|meta| meta.modified()).ok()
                    .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                    .is_some_and(|at| at.as_millis() >= u128::from(task.since));
                let name = file.file_stem().and_then(|name| name.to_str()).and_then(|name| name.strip_prefix("agent-"));
                if let Some(name) = name.filter(|_| is_new || task.sources.contains_key(&file)).map(str::to_owned) {
                    self.source(task, &file, Some(name))?;
                }
            }
        }
        Ok(())
    }

    fn source(&mut self, task: &mut Watched, path: &Path, child: Option<String>) -> Result<()> {
        let mut facts = Vec::new();
        if task.sources.get(path).is_none_or(|source| source.tail.is_none()) {
            let since = task.sources.get(path).map_or(0, |source| source.since).max(task.since);
            // A file that is missing, or says nothing yet, is looked at again next time.
            let Ok(Some(head)) = head(path, since) else { return Ok(()) };
            let Ok(tail) = Tail::new(path.to_owned(), &head, since) else { return Ok(()) };
            // The task's first session is the worker that the board knows. Any other gets a name of its own.
            let worker = if task.sources.is_empty() { task.place.task.to_string() } else { format!("{} {}", task.place.task, path.display()) };
            let source = task.sources.entry(path.to_owned()).or_insert_with_key(|path| {
                let stream = Stream::new(task.provider, task.place, worker, task.asked.clone(), self.grant.unreviewed);
                Self::open(stream, task.provider, &task.session, path, child, head.is_whole)
            });
            tail.begin(head, &mut source.adapter, &mut facts);
            source.tail = Some(tail);
        }
        let Some(source) = task.sources.get_mut(path) else { return Ok(()) };
        let is_connected = match source.tail.as_mut().map(|tail| tail.read(&mut source.adapter, &mut facts)) {
            Some(Ok(is_connected)) => is_connected,
            _ => false,
        };
        if is_connected {
            source.totals(&mut facts);
        }
        let before = self.ledger.readings();
        for fact in facts {
            self.fact(source, fact)?;
        }
        if !is_connected {
            // What it was cannot be told, so it begins again from here.
            (source.tail, source.since) = (None, now_ms());
            source.stream.rebase();
            source.adapter.rebase();
            self.ledger.stream_gap(&source.stream, Reason::Reset)?;
        }
        if self.ledger.readings() > before {
            if self.awaited.remove(&task.place.task) {
                self.ledger.observed();
            }
            if let Some(name) = source.child.take() {
                self.ledger.child(&source.stream, &name, false, true)?;
            }
        }
        Ok(())
    }

    fn open(stream: Stream, provider: Provider, session: &str, path: &Path, child: Option<String>, is_whole: bool) -> Source {
        let session = Some(session.to_owned()).filter(|session| !session.is_empty());
        Source {
            provider,
            stream,
            adapter: Adapter::new(provider, session, is_whole, child.is_some()),
            tail: None,
            since: 0,
            usage: (provider == Provider::Grok).then(|| (path.with_file_name("usage.json"), None)),
            child,
        }
    }

    fn fact(&mut self, source: &mut Source, fact: Fact) -> Result<()> {
        let misses = self.refused.entry(source.provider).or_default();
        match &fact {
            Fact::Dropped(Dropped::Malformed | Dropped::Inconsistent | Dropped::NoIdentity) => *misses += 1,
            Fact::Usage(_) => *misses = 0,
            _ => {}
        }
        let has_drifted = *misses >= DRIFT;
        self.ledger.take(&mut source.stream, fact)?;
        if has_drifted && self.drifted.insert(source.provider) {
            eprintln!("\n{} seems to write its figures in a new way, so it is no longer read. The others go on.", source.provider.name());
            self.ledger.stream_gap(&source.stream, Reason::ParseError)?;
        }
        Ok(())
    }
}

impl Source {
    /// Grok writes the whole file anew, so it is read again only if it changed.
    fn totals(&mut self, facts: &mut Vec<Fact>) {
        let Some((path, seen)) = &mut self.usage else { return };
        let Some(now) = fs::symlink_metadata(&*path).ok().filter(fs::Metadata::is_file) else { return };
        let stamp = now.modified().ok().map(|at| (at, now.len()));
        if stamp.is_none() || stamp == *seen || now.len() > USAGE_LIMIT as u64 {
            return;
        }
        // It can be caught half written. Then the next look reads it.
        let file = fsx::read_capped(path, USAGE_LIMIT).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if let Some(file) = file {
            *seen = stamp;
            self.adapter.usage(&file, facts);
        }
    }
}
