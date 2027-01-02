use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension, Params, Row, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[path = "delegation.rs"]
pub mod delegation;
#[path = "background.rs"]
pub mod background;

pub(crate) const APP_ID: i64 = 1161905201;
pub(crate) const FORMAT: i64 = 4;
pub const PLACES: [&str; 3] = ["terminal", "held", "panel"];
pub const ULTRACODE: [&str; 2] = ["on", "off"];
pub const TURN_TEXT: usize = 6000;

pub(crate) const BOARD_SCHEMA: &str = "
    CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK(id=1), capacity INTEGER NOT NULL CHECK(capacity > 0)) STRICT;
    CREATE TABLE tasks (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, isolated INTEGER NOT NULL CHECK(isolated IN (0,1)), state TEXT NOT NULL CHECK(state IN ('queued','starting','running','review','failed','done')), attempt INTEGER NOT NULL DEFAULT 0, pid INTEGER, exit_code INTEGER, updated INTEGER NOT NULL DEFAULT (unixepoch()), prompt TEXT NOT NULL DEFAULT '', provider TEXT NOT NULL DEFAULT '', model TEXT NOT NULL DEFAULT '', effort TEXT NOT NULL DEFAULT '', account TEXT NOT NULL DEFAULT '', permission TEXT NOT NULL DEFAULT '', place TEXT NOT NULL DEFAULT 'terminal', parent INTEGER, session TEXT NOT NULL DEFAULT '', attention TEXT NOT NULL DEFAULT '', line TEXT NOT NULL DEFAULT '', stopped INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL DEFAULT 0, began INTEGER, reports INTEGER NOT NULL DEFAULT 0, flag TEXT NOT NULL DEFAULT '', turned INTEGER, needs TEXT NOT NULL DEFAULT '') STRICT;
    CREATE INDEX by_state ON tasks(state, id);
    CREATE TABLE events (id INTEGER PRIMARY KEY, task INTEGER NOT NULL, at INTEGER NOT NULL DEFAULT (unixepoch()), kind TEXT NOT NULL, data TEXT NOT NULL DEFAULT '') STRICT;
    CREATE INDEX events_by_task ON events(task, id);
    CREATE TABLE endpoints (task INTEGER PRIMARY KEY, attempt INTEGER NOT NULL, name TEXT NOT NULL, token TEXT NOT NULL) STRICT;
    CREATE TABLE notes (id INTEGER PRIMARY KEY, task INTEGER NOT NULL, sender INTEGER, at INTEGER NOT NULL DEFAULT (unixepoch()), body TEXT NOT NULL, seen INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE TABLE tickets (task INTEGER PRIMARY KEY, attempt INTEGER NOT NULL, key TEXT NOT NULL, issued INTEGER NOT NULL DEFAULT (unixepoch()), claimed INTEGER) STRICT;
    CREATE TABLE prefs (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT, WITHOUT ROWID;
    CREATE TABLE turns (id INTEGER PRIMARY KEY, task INTEGER NOT NULL, attempt INTEGER NOT NULL, at INTEGER NOT NULL DEFAULT (unixepoch()), prompt TEXT NOT NULL, reply TEXT NOT NULL DEFAULT '', replied INTEGER) STRICT;
    CREATE INDEX turns_by_task ON turns(task, id);
    CREATE TABLE facts (task INTEGER NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (task, key)) STRICT, WITHOUT ROWID;
    CREATE TABLE runs (task INTEGER NOT NULL, attempt INTEGER NOT NULL, provider TEXT NOT NULL, dir TEXT NOT NULL, started INTEGER NOT NULL, ended INTEGER, PRIMARY KEY (task, attempt)) STRICT;
    CREATE INDEX IF NOT EXISTS tasks_by_parent ON tasks(parent, id);
    CREATE INDEX IF NOT EXISTS notes_by_task_seen ON notes(task, seen);
    CREATE INDEX IF NOT EXISTS tasks_by_session ON tasks(session) WHERE session<>'';
    CREATE INDEX IF NOT EXISTS runs_open_by_task ON runs(task) WHERE ended IS NULL;
    CREATE INDEX IF NOT EXISTS facts_by_key ON facts(key, task);
    CREATE INDEX IF NOT EXISTS events_by_task_kind ON events(task, kind, id);
    CREATE INDEX IF NOT EXISTS tasks_by_updated ON tasks(updated DESC, id DESC);
";

const UPGRADES: [&str; 3] = [
    "ALTER TABLE tasks ADD COLUMN prompt TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN provider TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN model TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN effort TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN account TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN permission TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN place TEXT NOT NULL DEFAULT 'terminal'; ALTER TABLE tasks ADD COLUMN parent INTEGER; ALTER TABLE tasks ADD COLUMN session TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN attention TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN line TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN stopped INTEGER NOT NULL DEFAULT 0; ALTER TABLE tasks ADD COLUMN created INTEGER NOT NULL DEFAULT 0; CREATE TABLE events (id INTEGER PRIMARY KEY, task INTEGER NOT NULL, at INTEGER NOT NULL DEFAULT (unixepoch()), kind TEXT NOT NULL, data TEXT NOT NULL DEFAULT '') STRICT; CREATE INDEX events_by_task ON events(task, id); CREATE TABLE endpoints (task INTEGER PRIMARY KEY, attempt INTEGER NOT NULL, name TEXT NOT NULL, token TEXT NOT NULL) STRICT; CREATE TABLE notes (id INTEGER PRIMARY KEY, task INTEGER NOT NULL, sender INTEGER, at INTEGER NOT NULL DEFAULT (unixepoch()), body TEXT NOT NULL, seen INTEGER NOT NULL DEFAULT 0) STRICT; CREATE TABLE tickets (task INTEGER PRIMARY KEY, attempt INTEGER NOT NULL, key TEXT NOT NULL, issued INTEGER NOT NULL DEFAULT (unixepoch()), claimed INTEGER) STRICT; CREATE TABLE prefs (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT, WITHOUT ROWID;",
    "ALTER TABLE tasks ADD COLUMN began INTEGER; ALTER TABLE tasks ADD COLUMN reports INTEGER NOT NULL DEFAULT 0; ALTER TABLE tasks ADD COLUMN flag TEXT NOT NULL DEFAULT ''; ALTER TABLE tasks ADD COLUMN turned INTEGER; ALTER TABLE tasks ADD COLUMN needs TEXT NOT NULL DEFAULT ''; CREATE TABLE turns (id INTEGER PRIMARY KEY, task INTEGER NOT NULL, attempt INTEGER NOT NULL, at INTEGER NOT NULL DEFAULT (unixepoch()), prompt TEXT NOT NULL, reply TEXT NOT NULL DEFAULT '', replied INTEGER) STRICT; CREATE INDEX turns_by_task ON turns(task, id); CREATE TABLE facts (task INTEGER NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (task, key)) STRICT, WITHOUT ROWID;",
    "CREATE TABLE runs (task INTEGER NOT NULL, attempt INTEGER NOT NULL, provider TEXT NOT NULL, dir TEXT NOT NULL, started INTEGER NOT NULL, ended INTEGER, PRIMARY KEY (task, attempt)) STRICT;",
];

const HOT_INDEXES: &str = "CREATE INDEX IF NOT EXISTS tasks_by_parent ON tasks(parent, id); CREATE INDEX IF NOT EXISTS notes_by_task_seen ON notes(task, seen); CREATE INDEX IF NOT EXISTS tasks_by_session ON tasks(session) WHERE session<>''; CREATE INDEX IF NOT EXISTS runs_open_by_task ON runs(task) WHERE ended IS NULL; CREATE INDEX IF NOT EXISTS facts_by_key ON facts(key, task); CREATE INDEX IF NOT EXISTS events_by_task_kind ON events(task, kind, id); CREATE INDEX IF NOT EXISTS tasks_by_updated ON tasks(updated DESC, id DESC);";

const TICKET_LIFE: i64 = 120;
const UNSTARTED: i64 = 60;
pub(crate) const RELOAD_GRACE_SECS: i64 = 60;
const MOST_FILES: usize = 40;
const MOST_TOOLS: usize = 60;
const MOST_STEPS: usize = 80;
const BRIEF_STEPS: usize = 20;
const BRIEF_TURNS: u32 = 20;
const BRIEF_TEXT: usize = 600;
const RECEIPT: &str = "Receipt: ";
const FRESH: &str = "began=NULL,turned=NULL,flag='',reports=0";
const READY: &str = "(tasks.needs='' OR NOT EXISTS(SELECT 1 FROM tasks d WHERE d.state<>'done' AND instr(','||replace(tasks.needs,' ','')||',', ','||d.id||',')>0))";
const NOT_WAITING: &str = "NOT EXISTS(SELECT 1 FROM facts f WHERE f.task=tasks.id AND f.key='schedule' AND json_valid(f.value) AND coalesce(json_extract(f.value,'$.at'),0) > unixepoch())";
const COLUMNS: &str = "id,attempt,state,attention,(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='background' AND json_valid(f.value) AND json_extract(f.value,'$.attempt')=tasks.attempt),(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agents.open' AND json_valid(f.value) AND json_extract(f.value,'$.attempt')=tasks.attempt)";
const TASK_BASE: &str = "id,title,isolated,state,attempt,pid,exit_code,updated,prompt,provider,model,effort,account,permission,place,parent,session,attention,line,stopped,created,began,turned,flag,needs,reports";
const SNAPSHOT_FACT_KEYS: &str = "'checks.state','checks','todos','untitled','deliver','delivery','delivery.count','turn.over','agents.open','schedule','delegation','delegation.opener','delegation.holder','background','said','goal_mode','swarm_mode','agy.orchestrator','ultracode','horizon_grade','panel.detached','external.session','exit.signal'";

pub struct Board { pub project: PathBuf, state: PathBuf, db: Connection }

#[derive(Serialize, PartialEq)]
pub struct Snapshot { pub version: u32, pub limit: u32, pub deliver: u32, pub deliver_target: String, pub occupied: usize, pub tasks: Vec<Task> }

#[derive(Serialize, PartialEq, Clone, Default)]
pub struct Task {
    pub id: u32, pub title: String, pub isolated: bool, pub state: String, pub attempt: u32,
    pub pid: Option<u32>, pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub exit_signal: Option<String>,
    pub updated: i64, pub group: &'static str,
    pub prompt: String, pub provider: String, pub model: String, pub effort: String,
    pub account: String, pub permission: String, pub ultracode: String, pub place: String, pub parent: Option<u32>,
    pub session: String, pub attention: String, pub line: String, pub stopped: bool, pub created: i64,
    pub held: bool, pub ticket: bool, pub unread: u32, pub began: Option<i64>, pub turned: Option<i64>,
    pub flag: String, pub needs: Vec<u32>, pub ready: bool, pub checks: String, pub has_checks: bool,
    pub open_todos: u32, pub named: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub deliver: Option<u32>, pub delivery_due: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub delivery_waits: Option<String>, pub delivery: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")] pub schedule: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")] pub usage: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")] pub delegation: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")] pub opened_by: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub delegated_under: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub said: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub background: Option<Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")] pub goal_mode: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")] pub swarm_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub agy_orchestrator: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")] pub swarm: Option<crate::agy_swarm::SwarmSummary>,
    #[serde(skip_serializing_if = "String::is_empty")] pub grade: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")] pub reattaching: bool,
    /// Related activity for cards in Review. It never changes this card's lane or reserves a slot.
    #[serde(skip_serializing_if = "Option::is_none")] pub running_via: Option<&'static str>,
    #[serde(skip)] hold: Option<Value>, #[serde(skip)] agents: Value, #[serde(skip)] held_by: Option<String>,
    #[serde(skip)] reports: bool, #[serde(skip)] counted: Count, #[serde(skip)] turn_over: bool, #[serde(skip)] agents_open: i64,
    #[serde(skip)] detached_at: Option<i64>, #[serde(skip)] external_session: bool,
}

impl Task {
    /// Keep reading this session's own agents while they finish, even after its turn ends.
    pub fn watches_agents(&self) -> bool {
        matches!(self.state.as_str(), "starting" | "running" | "interrupted")
            || self.running_via == Some("agents")
            || self.swarm.as_ref().is_some_and(crate::agy_swarm::is_active)
    }
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
pub(crate) struct Count { #[serde(default)] pub turns: u32, #[serde(default)] pub delivery_turns: u32, #[serde(default)] pub claimed_attempt: u32 }
#[allow(clippy::enum_variant_names)]
pub(crate) enum Due { Off(&'static str), Waiting(String), Writing(String), Due }
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Asked { Due, Now, Anyway }
pub(crate) enum Claimed { NotDue(String), Go { turns: u32 } }
#[derive(Serialize)]
pub struct Turn { pub id: i64, pub attempt: u32, pub at: i64, pub prompt: String, pub reply: String, pub replied: Option<i64> }
#[derive(Clone)]
pub struct Step { pub text: String, pub fold: Option<(String, String)> }

#[derive(Default)]
pub struct Hooked<'a> {
    pub step: Option<Step>, pub attention: Option<&'a str>, pub line: Option<&'a str>, pub session: Option<&'a str>,
    pub note: String, pub prompt: Option<&'a str>, pub reply: Option<&'a str>, pub tool: Option<(&'a str, String)>,
    pub failed: bool, pub file: Option<String>, pub agents: i32, pub todos: Option<Value>,
    pub limit: Option<&'a str>, pub billing: Option<&'a str>, pub title: Option<String>, pub turn: Option<bool>,
    pub stop: bool, pub background: Option<background::Left>, pub agent: Option<String>, pub inner: bool,
    pub who: Option<&'a str>, pub asks: Option<String>, pub ran: Option<i64>, pub reopened: bool,
}

#[derive(Serialize)]
pub struct Event { pub id: i64, pub task: u32, pub at: i64, pub kind: String, pub data: String }
pub struct Child { pub id: u32, pub parent: Option<u32>, pub title: String, pub state: String, pub group: &'static str, pub line: String }
#[derive(Default, Clone)]
pub struct Fields {
    pub prompt: Option<String>, pub provider: Option<String>, pub model: Option<String>, pub effort: Option<String>,
    pub account: Option<String>, pub permission: Option<String>, pub ultracode: Option<String>, pub place: Option<String>,
    pub parent: Option<u32>, pub after: Option<Vec<u32>>, pub checks: Option<Vec<String>>, pub source: Option<String>,
    pub opener: Option<u32>, pub goal_mode: Option<bool>, pub swarm_mode: Option<bool>, pub agy_orchestrator: Option<Option<Value>>,
}
pub struct Claim { pub id: u32, pub isolated: bool, pub attempt: u32, pub parent: Option<u32>, _owner: File }
pub struct Endpoint { pub name: String, pub token: String }
impl Endpoint {
    pub(crate) fn duplicate(&self) -> Self { Self { name: self.name.clone(), token: self.token.clone() } }
}
impl Drop for Endpoint {
    fn drop(&mut self) { crate::util::redact::zeroize_string(&mut self.token); }
}
pub struct Run { pub task: u32, pub provider: String, pub dir: String, pub started: u64, pub ended: Option<u64>, pub lost: bool }
pub enum Taken { Yes, Early(u64), NoSlot, Waits(String), Nothing }

#[derive(Debug, Clone)]
pub struct AdoptRequest {
    pub provider: String,
    pub session: String,
    pub place: String,
    pub status: String,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub account: Option<String>,
    pub transcript: Option<String>,
    pub pid: Option<u32>,
}

impl AdoptRequest {
    pub fn is_active(&self) -> bool { matches!(self.status.as_str(), "running" | "needs-input") }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AdoptResult {
    AlreadyLive { id: u32 },
    NeedsAttach { id: u32, created: bool },
    Adopted { id: u32 },
    Updated { id: u32 },
    Reactivated { id: u32 },
    Unchanged { id: u32 },
    Dismissed,
    FoldedWorker {
        coordinator_session: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        coordinator_task: Option<u32>,
    },
}

// --- Shared SQLite & JSON helpers ---

fn with_tx<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> { crate::util::sql::with_immediate_tx(conn, f) }
fn query_opt<T, P: Params>(db: &Connection, sql: &str, p: P, f: impl FnOnce(&Row) -> rusqlite::Result<T>) -> Result<Option<T>> { Ok(db.prepare_cached(sql)?.query_row(p, f).optional()?) }
fn query_vec<T, P: Params>(db: &Connection, sql: &str, p: P, f: impl FnMut(&Row) -> rusqlite::Result<T>) -> Result<Vec<T>> { Ok(db.prepare_cached(sql)?.query_map(p, f)?.collect::<rusqlite::Result<_>>()?) }
fn query_vec_dyn<T, P: Params>(db: &Connection, sql: &str, p: P, f: impl FnMut(&Row) -> rusqlite::Result<T>) -> Result<Vec<T>> { Ok(db.prepare(sql)?.query_map(p, f)?.collect::<rusqlite::Result<_>>()?) }
fn exists<P: Params>(db: &Connection, sql: &str, p: P) -> Result<bool> { Ok(db.prepare_cached(sql)?.query_row(p, |r| r.get(0))?) }
fn exec_c<P: Params>(db: &Connection, sql: &str, p: P) -> Result<usize> { Ok(db.prepare_cached(sql)?.execute(p)?) }
fn event_from_row(r: &Row) -> rusqlite::Result<Event> { Ok(Event { id: r.get(0)?, task: r.get(1)?, at: r.get(2)?, kind: r.get(3)?, data: r.get(4)? }) }
fn parse_obj(raw: Option<String>) -> Option<Value> { raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()).filter(Value::is_object) }
fn fact(db: &Connection, task: u32, key: &str) -> Result<Option<String>> { query_opt(db, "SELECT value FROM facts WHERE task=?1 AND key=?2", params![task, key], |r| r.get(0)) }
fn set_fact(db: &Connection, task: u32, key: &str, value: &str) -> Result<()> { exec_c(db, "INSERT INTO facts(task,key,value) VALUES (?1,?2,?3) ON CONFLICT(task,key) DO UPDATE SET value=?3", params![task, key, value])?; Ok(()) }
fn fact_json<T: DeserializeOwned>(db: &Connection, task: u32, key: &str) -> Result<Option<T>> { Ok(fact(db, task, key)?.and_then(|t| serde_json::from_str(&t).ok())) }
fn set_fact_json<T: Serialize>(db: &Connection, task: u32, key: &str, val: &T) -> Result<()> { set_fact(db, task, key, &serde_json::to_string(val)?) }
fn insert_event(db: &Connection, task: u32, kind: &str, data: &str) -> Result<()> { exec_c(db, "INSERT INTO events(task,kind,data) VALUES (?1,?2,?3)", params![task, kind, data])?; Ok(()) }
fn numbers(list: &str) -> Vec<u32> { list.split(',').filter_map(|n| n.trim().parse().ok()).collect() }
fn listed(ids: &[u32]) -> String { let mut v = ids.to_vec(); v.sort_unstable(); v.dedup(); v.iter().map(u32::to_string).collect::<Vec<_>>().join(",") }
fn placeholders(n: usize) -> String { (1..=n).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",") }
fn cut(text: &str, most: usize) -> String { crate::util::text::truncate_chars(text, most, "…") }
fn mark(db: &Connection) -> Result<u32> { Ok(query_opt(db, "SELECT value FROM prefs WHERE key='seq.task'", [], |r| r.get::<_, String>(0))?.and_then(|v| v.parse().ok()).unwrap_or(0)) }
fn set_mark(db: &Connection, id: u32) -> Result<()> { db.execute("INSERT INTO prefs(key,value) VALUES ('seq.task',?1) ON CONFLICT(key) DO UPDATE SET value=?1 WHERE CAST(value AS INTEGER) < CAST(?1 AS INTEGER)", [id.to_string()])?; Ok(()) }
fn capacity(db: &Connection) -> Result<u32> { Ok(db.query_row("SELECT capacity FROM settings WHERE id=1", [], |r| r.get(0))?) }
fn every(db: &Connection) -> Result<u32> { Ok(query_opt(db, "SELECT value FROM prefs WHERE key='deliver'", [], |r| r.get::<_, String>(0))?.and_then(|n| n.trim().parse().ok()).unwrap_or(0)) }
fn deliver_target_pref(db: &Connection) -> Result<String> {
    Ok(match query_opt(db, "SELECT value FROM prefs WHERE key='deliver.target'", [], |r| r.get::<_, String>(0))?.as_deref().map(str::trim) {
        Some(t @ ("remote" | "both")) => t.to_owned(),
        _ => "local".to_owned(),
    })
}
fn format_ver(db: &Connection) -> Result<i64> { Ok(db.query_row("PRAGMA user_version", [], |r| r.get(0))?) }
fn unschedule(db: &Connection, task: u32, why: &str) -> Result<bool> { let g = db.execute("DELETE FROM facts WHERE task=?1 AND key='schedule'", [task])? == 1; if g { insert_event(db, task, "schedule", why)?; } Ok(g) }
/// What a task carries on with was meant for a start that never spoke: it is the next start's.
fn carry_over(tx: &Connection, id: u32, attempt: u32) -> Result<()> {
    if let Some(mut c) = fact_json::<Value>(tx, id, "continue")?.filter(|c| c["attempt"].as_u64() == Some(u64::from(attempt))) {
        c["attempt"] = (attempt + 1).into();
        set_fact(tx, id, "continue", &c.to_string())?;
    }
    Ok(())
}
fn return_unopened(tx: &Connection) -> Result<()> {
    for (id, attempt) in query_vec(tx, "SELECT t.id,t.attempt FROM tasks t JOIN tickets k ON k.task=t.id WHERE t.state='starting' AND k.claimed IS NULL AND k.issued < unixepoch()-?1", [TICKET_LIFE], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)))? {
        carry_over(tx, id, attempt)?;
    }
    tx.execute("UPDATE tasks SET state='queued',updated=unixepoch() WHERE state='starting' AND id IN (SELECT task FROM tickets WHERE claimed IS NULL AND issued < unixepoch()-?1)", [TICKET_LIFE])?;
    tx.execute("DELETE FROM tickets WHERE claimed IS NULL AND issued < unixepoch()-?1", [TICKET_LIFE])?;
    Ok(())
}
fn opening(db: &Connection, id: u32, attempt: u32, own: &str) -> Result<String> {
    Ok(fact_json::<Value>(db, id, "continue")?.filter(|c| c["attempt"].as_u64() == Some(u64::from(attempt))).and_then(|c| c["prompt"].as_str().map(str::to_owned)).unwrap_or_else(|| own.to_owned()))
}

fn add_step(db: &Connection, id: u32, step: &Step) -> Result<()> {
    let mut steps: Vec<Value> = fact_json(db, id, "timeline")?.unwrap_or_default();
    let now = crate::util::time::now_i64();
    let folded = match (steps.last_mut(), &step.fold) {
        (Some(last), Some((kind, name))) if last["kind"].as_str() == Some(kind.as_str()) => {
            let n = last["n"].as_u64().unwrap_or(1) + 1;
            (last["n"], last["at"], last["text"]) = (n.into(), now.into(), format!("{name} ×{n}").into());
            true
        }
        _ => false,
    };
    if !folded {
        steps.push(json!({ "at": now, "text": cut(&step.text, 120), "n": 1, "kind": step.fold.as_ref().map(|(k, _)| k) }));
    }
    let extra = steps.len().saturating_sub(MOST_STEPS);
    steps.drain(..extra);
    set_fact(db, id, "timeline", &Value::Array(steps).to_string())
}

// --- Unified Task hydration (bulk for snapshot, O(1) single-row for task/claim_delivery) ---

fn task(row: &Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?, attempt: row.get(1)?, state: row.get(2)?, attention: row.get(3)?,
        hold: parse_obj(row.get(4)?), agents: parse_obj(row.get(5)?).unwrap_or_else(|| json!({})), ..Task::default()
    })
}

fn task_from_base(r: &Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?, title: r.get(1)?, isolated: r.get(2)?, state: r.get(3)?, attempt: r.get(4)?,
        pid: r.get(5)?, exit_code: r.get(6)?, updated: r.get(7)?, prompt: r.get(8)?, provider: r.get(9)?,
        model: r.get(10)?, effort: r.get(11)?, account: r.get(12)?, permission: r.get(13)?, place: r.get(14)?,
        parent: r.get(15)?, session: r.get(16)?, attention: r.get(17)?, line: r.get(18)?, stopped: r.get(19)?,
        created: r.get(20)?, began: r.get(21)?, turned: r.get(22)?, flag: r.get(23)?,
        needs: numbers(&r.get::<_, String>(24)?), reports: r.get(25)?,
        ready: true, named: true, agents: json!({}), ..Task::default()
    })
}

fn apply_fact(t: &mut Task, key: &str, val: String) {
    let att = u64::from(t.attempt);
    match key {
        "checks.state" => t.checks = val,
        "checks" => t.has_checks = true,
        "todos" => if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&val) {
            t.open_todos = items.iter().filter(|v| v.get("status").and_then(Value::as_str).unwrap_or("pending") != "completed").count() as u32;
        },
        "untitled" => t.named = false,
        "deliver" => t.deliver = val.trim().parse::<u32>().ok().filter(|&n| n > 0),
        "delivery" => t.delivery = serde_json::from_str(&val).ok(),
        "delivery.count" => if let Ok(c) = serde_json::from_str(&val) { t.counted = c; },
        "turn.over" => t.turn_over = val == t.attempt.to_string(),
        "agents.open" => if let Some(v) = parse_obj(Some(val)).filter(|v| v["attempt"].as_u64() == Some(att)) {
            t.agents_open = v["open"].as_i64().unwrap_or(0).max(0);
            t.agents = v;
        },
        "schedule" => t.schedule = serde_json::from_str(&val).ok(),
        "delegation" => t.delegation = parse_obj(Some(val)),
        "delegation.opener" => t.opened_by = val.trim().parse().ok(),
        "delegation.holder" => t.delegated_under = val.trim().parse().ok(),
        "background" => t.hold = parse_obj(Some(val)).filter(|v| v["attempt"].as_u64() == Some(att)),
        "said" if matches!(t.state.as_str(), "starting" | "running") && t.attention == "asked" => {
            t.said = parse_obj(Some(val)).filter(|v| v["attempt"].as_u64() == Some(att))
                .and_then(|v| v["text"].as_str().map(str::to_owned)).filter(|s| !s.trim().is_empty());
        }
        "goal_mode" => t.goal_mode = val == "1",
        "swarm_mode" => t.swarm_mode = val == "1",
        "agy.orchestrator" => t.agy_orchestrator = parse_obj(Some(val)),
        "ultracode" => t.ultracode = val,
        "horizon_grade" => t.grade = val,
        "panel.detached" => if let Some(v) = parse_obj(Some(val)).filter(|v| v["attempt"].as_u64() == Some(att)) {
            t.detached_at = v["at"].as_i64();
        },
        "external.session" => t.external_session = val == "1",
        "exit.signal" if t.state == "failed" => {
            t.exit_signal = parse_obj(Some(val))
                .filter(|v| v["attempt"].as_u64() == Some(att))
                .and_then(|v| v["signal"].as_str().map(str::to_owned))
                .filter(|s| !s.trim().is_empty());
        }
        _ => {}
    }
}

fn load_tasks_bulk(conn: &Connection, only: Option<u32>) -> Result<Vec<Task>> {
    let mut tasks = match only {
        Some(id) => query_opt(conn, &format!("SELECT {TASK_BASE} FROM tasks WHERE id=?1"), [id], task_from_base)?.into_iter().collect(),
        None => query_vec(conn, &format!("SELECT {TASK_BASE} FROM tasks ORDER BY id"), [], task_from_base)?,
    };
    if tasks.is_empty() { return Ok(tasks); }
    let idx_of: HashMap<u32, usize> = tasks.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
    let (w_task, and_task, p_vec) = (if only.is_some() { "WHERE task=?1" } else { "" }, if only.is_some() { "AND task=?1" } else { "" }, only.into_iter().collect::<Vec<u32>>());
    let u2 = |r: &Row| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?));
    for (id, att) in query_vec(conn, &format!("SELECT task,attempt FROM endpoints {w_task}"), params_from_iter(p_vec.iter()), u2)? { if let Some(&i) = idx_of.get(&id) { tasks[i].held = tasks[i].attempt == att; } }
    for (id, att) in query_vec(conn, &format!("SELECT task,attempt FROM tickets WHERE claimed IS NULL {and_task}"), params_from_iter(p_vec.iter()), u2)? { if let Some(&i) = idx_of.get(&id) { tasks[i].ticket = tasks[i].attempt == att; } }
    for (id, cnt) in query_vec(conn, &format!("SELECT task,count(*) FROM notes WHERE seen=0 {and_task} GROUP BY task"), params_from_iter(p_vec.iter()), u2)? { if let Some(&i) = idx_of.get(&id) { tasks[i].unread = cnt; } }
    {
        let mut q = conn.prepare_cached(&format!("SELECT task,key,value FROM facts WHERE key IN ({SNAPSHOT_FACT_KEYS}) {and_task}"))?;
        let mut rows = q.query(params_from_iter(p_vec.iter()))?;
        while let Some(r) = rows.next()? { if let Some(&i) = idx_of.get(&r.get::<_, u32>(0)?) { apply_fact(&mut tasks[i], &r.get::<_, String>(1)?, r.get(2)?); } }
    }
    let wants_reply = |t: &Task| !matches!(t.state.as_str(), "queued" | "done") && !(matches!(t.state.as_str(), "starting" | "running") && t.attention == "asked");
    let replies = match only {
        Some(id) if wants_reply(&tasks[0]) => query_opt(conn, "SELECT reply FROM turns WHERE task=?1 AND reply<>'' ORDER BY id DESC LIMIT 1", [id], |r| r.get::<_, String>(0))?.into_iter().map(|r| (id, r)).collect(),
        Some(_) => Vec::new(),
        None => query_vec(conn, "SELECT task,reply FROM turns WHERE id IN (SELECT max(u.id) FROM turns u JOIN tasks t ON t.id=u.task WHERE t.state NOT IN ('queued','done') AND u.reply<>'' GROUP BY u.task)", [], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?,
    };
    for (id, reply) in replies {
        if let Some(&i) = idx_of.get(&id) { if wants_reply(&tasks[i]) && !reply.trim().is_empty() { tasks[i].said = Some(reply); } }
    }
    Ok(tasks)
}

fn writing(t: &Task) -> Option<String> {
    if let Some(w) = &t.held_by { return Some(w.clone()); }
    if !t.turn_over { return Some("a turn is under way".to_owned()); }
    match t.agents_open { 1 => Some("1 sub-agent is still working".to_owned()), n if n > 1 => Some(format!("{n} sub-agents are still working")), _ => None }
}

fn sentence(what: &str) -> String {
    let mut c = what.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn due(t: &Task, has_folder: bool) -> Due {
    let Some(every) = t.deliver else { return Due::Off("it is not delivered by itself") };
    if !t.isolated { return Due::Off("it works in the project folder itself"); }
    if t.state == "done" { return Due::Off("it is done"); }
    if !has_folder { return Due::Off("it has no folder"); }
    let since = t.counted.delivery_turns;
    match t.state.as_str() {
        "starting" | "running" if since < every => Due::Waiting(format!("{since} of {every} turns have ended since the last delivery")),
        "starting" | "running" => writing(t).map_or(Due::Due, Due::Writing),
        "review" | "queued" if t.attempt > 0 && (t.attempt > t.counted.claimed_attempt || since > 0) => Due::Due,
        "interrupted" => Due::Waiting("its session was lost".to_owned()),
        "failed" => Due::Waiting("its session failed".to_owned()),
        _ => Due::Waiting("nothing has happened since the last delivery".to_owned()),
    }
}

fn fill_hold(t: &mut Task, now: i64, probe_fs: bool) {
    t.agents_open = background::live(&t.agents, now);
    if let Some(background::Now::Held(hold)) = background::now_of(t, now, probe_fs) {
        let shown = hold.shown();
        t.line = shown["waits"].as_str().unwrap_or_default().to_owned();
        t.held_by = Some(hold.writing());
        t.background = Some(shown);
    }
}

fn group(state: &str, attention: &str) -> &'static str {
    match (state, attention) {
        ("interrupted" | "failed", _) | ("starting" | "running", "asked") => "needs-input",
        ("starting" | "running", "idle") | ("review", _) => "review",
        ("starting" | "running", _) => "running",
        ("done", _) => "done",
        _ => "queued",
    }
}

struct GraphNode<'a> {
    id: u32,
    parent: Option<u32>,
    state: &'a str,
    provider: &'a str,
    session: &'a str,
    agents_open: i64,
    reattaching: bool,
    base_group: &'static str,
}

fn compute_running_via(nodes: &[GraphNode<'_>], agy_active: impl Fn(&GraphNode<'_>) -> bool) -> Vec<Option<&'static str>> {
    let n = nodes.len();
    let idx_of: HashMap<u32, usize> = nodes.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
    let has_live_agents: Vec<bool> = nodes.iter().map(|t| {
        !matches!(t.state, "done" | "queued" | "failed")
            && (t.agents_open > 0
                || (t.provider == "antigravity"
                    && !t.session.is_empty()
                    && matches!(t.state, "starting" | "running" | "review")
                    && agy_active(t)))
    }).collect();
    let own_active: Vec<bool> = nodes.iter().enumerate().map(|(i, t)| {
        t.base_group == "running"
            || (t.state == "interrupted" && t.reattaching)
            || has_live_agents[i]
    }).collect();
    let mut has_active_descendant = vec![false; n];
    for (start, &active) in own_active.iter().enumerate() {
        if !active { continue; }
        let mut seen = HashSet::from([nodes[start].id]);
        let mut cur = nodes[start].parent;
        while let Some(pid) = cur {
            if !seen.insert(pid) { break; }
            let Some(&pidx) = idx_of.get(&pid) else { break };
            has_active_descendant[pidx] = true;
            cur = nodes[pidx].parent;
        }
    }
    let is_active_node: Vec<bool> = (0..n).map(|i| own_active[i] || has_active_descendant[i]).collect();
    let mut out = vec![None; n];
    for (i, t) in nodes.iter().enumerate() {
        if t.base_group != "review" { continue; }
        if has_live_agents[i] {
            out[i] = Some("agents");
        } else if has_active_descendant[i] {
            out[i] = Some("subcards");
        } else {
            let mut seen = HashSet::from([t.id]);
            let mut cur = t.parent;
            while let Some(pid) = cur {
                if !seen.insert(pid) { break; }
                let Some(&pidx) = idx_of.get(&pid) else { break };
                if nodes[pidx].state == "done" { break; }
                if is_active_node[pidx] {
                    out[i] = Some("parent");
                    break;
                }
                cur = nodes[pidx].parent;
            }
        }
    }
    out
}

type GraphRow = (u32, Option<u32>, String, String, String, i64, bool, &'static str);

fn load_graph_rows(conn: &Connection, state_dir: &Path, now: i64, parent: Option<u32>) -> Result<Vec<GraphRow>> {
    let raw = query_vec(
        conn,
        "SELECT id,parent,state,attention,provider,place,session,attempt,pid,\
                EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NULL),\
                (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agents.open' AND json_valid(f.value) AND json_extract(f.value,'$.attempt')=tasks.attempt),\
                (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='panel.detached' AND json_valid(f.value) AND json_extract(f.value,'$.attempt')=tasks.attempt),\
                (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='pid.start'),\
                (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='external.session')\
         FROM tasks WHERE ?1 IS NULL OR parent=?1 ORDER BY id",
        [parent],
        |r| Ok((
            r.get::<_, u32>(0)?, r.get::<_, Option<u32>>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
            r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, u32>(7)?,
            r.get::<_, Option<u32>>(8)?, r.get::<_, bool>(9)?, r.get::<_, Option<String>>(10)?,
            r.get::<_, Option<String>>(11)?, r.get::<_, Option<String>>(12)?, r.get::<_, Option<String>>(13)?,
        )),
    )?;
    let mut rows = Vec::with_capacity(raw.len());
    for (id, parent, mut state, mut attention, provider, place, session, attempt, pid, ticket, agents_raw, detached_raw, pid_start_raw, ext_raw) in raw {
        let mut reattaching = false;
        if matches!(state.as_str(), "starting" | "running") && !ticket && is_unowned_readonly(state_dir, id)? {
            let pid_start = parse_pid_start(pid_start_raw.as_deref(), attempt, pid);
            if detached_within_grace(parse_detached_at(detached_raw.as_deref(), attempt), now) {
                reattaching = true;
            } else if ext_raw.as_deref() == Some("1") && pid_alive_verified(pid, pid_start) {
                // External live PID remains running.
            } else if over_verified(&provider, &place, pid, pid_start) {
                state = "review".to_owned();
                attention.clear();
            } else {
                state = "interrupted".to_owned();
            }
        }
        let agents_val = parse_obj(agents_raw).unwrap_or_else(|| json!({}));
        let agents_open = background::live(&agents_val, now);
        let base_group = group(&state, &attention);
        rows.push((id, parent, state, provider, session, agents_open, reattaching, base_group));
    }
    Ok(rows)
}

fn trusted_conn(project: &Path, conn: &Connection) -> bool {
    let Ok(Some(id)) = query_opt(conn, "SELECT value FROM prefs WHERE key='board'", [], |r| r.get::<_, String>(0)) else {
        return false;
    };
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) { return false; }
    let Ok(dir) = crate::home::dir() else { return false };
    let file = dir.join("boards").join(id);
    if crate::util::path::is_symlink_or_reparse(&file) { return false; }
    fs::read_to_string(file).is_ok_and(|s| crate::util::path::norm_key(Path::new(&s)) == crate::util::path::norm_key(project))
}

fn finalize_task(project: &Path, state: &Path, t: &mut Task, now: i64, readonly: bool, probe_fs: bool, pid_start: Option<u64>) -> Result<(bool, bool)> {
    let stored = std::mem::take(&mut t.flag);
    let (mut occ, mut dead) = (false, false);
    if matches!(t.state.as_str(), "running" | "starting") {
        occ = true;
        if t.reports && !t.ticket {
            t.flag = match t.began {
                None if now - t.updated >= UNSTARTED => "quiet".to_owned(),
                None => String::new(),
                Some(_) if matches!(stored.as_str(), "limited" | "billing" | "paused_repeating") => stored,
                Some(_) if t.attention == "working" => crate::limits::rules::quiet(now - t.updated).map(str::to_owned).unwrap_or_default(),
                Some(_) => String::new(),
            };
        }
        if !t.ticket && if readonly { is_unowned_readonly(state, t.id)? } else { try_owner(state, t.id)?.is_some() } {
            if detached_within_grace(t.detached_at, now) {
                t.reattaching = true;
                t.held = false;
            } else if t.external_session && pid_alive_verified(t.pid, pid_start) {
                t.held = false;
            } else if over_verified(&t.provider, &t.place, t.pid, pid_start) {
                (occ, dead, t.state, t.pid) = (false, true, "review".to_owned(), None);
                t.attention.clear();
                t.held = false;
                t.flag.clear();
            } else {
                t.state = "interrupted".to_owned();
                t.held = false;
                t.flag.clear();
            }
        }
    } else { t.held = false; }
    fill_hold(t, now, probe_fs);
    t.group = group(&t.state, &t.attention);
    if !matches!(t.group, "needs-input" | "review") { t.said = None; }
    if t.state != "queued" { t.schedule = None; }
    if let Some(s) = t.schedule.as_mut().filter(|s| s.is_object()) { s["due"] = json!(s["at"].as_i64().unwrap_or(0) <= now); }
    if t.deliver.is_some() {
        let has_folder = t.isolated && t.state != "done" && crate::session::folder(project, t.id).is_dir();
        match due(t, has_folder) {
            Due::Due => t.delivery_due = true,
            Due::Writing(w) => t.delivery_waits = Some(sentence(&w)),
            Due::Off(_) | Due::Waiting(_) => {}
        }
    }
    Ok((occ, dead))
}

// --- Connection, WAL, upgrades, locks, process checks ---

fn connect(state: &Path, create: bool) -> Result<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if create { flags |= OpenFlags::SQLITE_OPEN_CREATE; }
    connect_with_flags(state, flags)
}

fn check_app_id(db: &Connection) -> Result<()> {
    ensure!(db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))? == APP_ID, "Unrecognized board format. Existing data left in place");
    Ok(())
}

fn ensure_hot_indexes(db: &Connection) -> Result<()> {
    if db.query_row("SELECT 1 FROM sqlite_master WHERE type='index' AND name='tasks_by_updated'", [], |r| r.get::<_, i64>(0)).optional()?.is_none() {
        with_tx(db, |tx| { tx.execute_batch(HOT_INDEXES)?; Ok(()) })?;
    }
    Ok(())
}

pub(crate) fn restrict_sqlite_perms(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suf in ["", "-wal", "-shm"] {
            let mut os = db_path.as_os_str().to_owned();
            os.push(suf);
            let p = PathBuf::from(os);
            if let Ok(m) = fs::symlink_metadata(&p) {
                if m.is_file() && !m.file_type().is_symlink() && (m.permissions().mode() & 0o077 != 0) {
                    let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = db_path;
}

fn connect_with_flags(state: &Path, flags: OpenFlags) -> Result<Connection> {
    let db_path = state.join("board.sqlite3");
    let db = Connection::open_with_flags(&db_path, flags)?;
    if flags.contains(OpenFlags::SQLITE_OPEN_READ_WRITE) {
        restrict_sqlite_perms(&db_path);
    }
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-8000; PRAGMA mmap_size=67108864;")?;
    Ok(db)
}

fn ensure_journal(db: &Connection, switch: bool) -> Result<String> {
    let mut mode = db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
        .context("Reading SQLite journal mode")?.to_ascii_lowercase();
    if mode != "wal" && switch {
        mode = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
            .context("Switching SQLite database to WAL mode")?.to_ascii_lowercase();
    }
    db.execute_batch(if mode == "wal" { "PRAGMA synchronous=NORMAL;" } else { "PRAGMA synchronous=FULL;" })?;
    Ok(mode)
}

fn upgrade(db: &mut Connection, state: &Path) -> Result<()> {
    let found = format_ver(db)?;
    if found == FORMAT { return Ok(()); }
    if (1..FORMAT).contains(&found) {
        let folder = state.join("backup");
        let copy = folder.join(format!("board-format-{found}.sqlite3"));
        if !crate::util::path::is_symlink_or_reparse(&folder)
            && fs::create_dir_all(&folder).is_ok()
            && local_dir(&folder).is_ok()
            && !crate::util::path::is_symlink_or_reparse(&copy)
            && !copy.exists()
        {
            // Under its own name only once it is whole: a copy cut short would never be made again.
            let part = folder.join(format!("board-format-{found}.{}.part", std::process::id()));
            if db.execute("VACUUM INTO ?1", [crate::session::plain(&part).to_string_lossy()]).is_err() || fs::rename(&part, &copy).is_err() { let _ = fs::remove_file(&part); }
        }
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut at = format_ver(&tx)?;
    ensure!((1..=FORMAT).contains(&at), "This board was written by a newer entomatica. Update the command. Existing data left in place");
    while at < FORMAT { tx.execute_batch(UPGRADES[(at - 1) as usize])?; at += 1; tx.execute_batch(&format!("PRAGMA user_version = {at}"))?; }
    tx.commit()?;
    Ok(())
}

pub fn local_dir(dir: &Path) -> Result<()> {
    ensure!(
        dir.is_dir() && !crate::util::path::is_symlink_or_reparse(dir) && dir.canonicalize()? == dir,
        "Expected a local directory at {}",
        dir.display()
    );
    Ok(())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn alive(pid: Option<u32>) -> bool {
    pid.and_then(|p| i32::try_from(p).ok()).filter(|&p| p > 0)
        .is_some_and(|p| unsafe { libc::kill(p, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) })
}

fn parse_pid_start(raw: Option<&str>, attempt: u32, pid: Option<u32>) -> Option<u64> {
    let p = pid?;
    let s = raw?.trim();
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        let att = u32::try_from(v.get("attempt")?.as_u64()?).ok()?;
        let rec_pid = u32::try_from(v.get("pid")?.as_u64()?).ok()?;
        let start = v.get("start")?.as_u64()?;
        return (att == attempt && rec_pid == p).then_some(start);
    }
    let mut parts = s.split_whitespace();
    let att: u32 = parts.next()?.parse().ok()?;
    let rec_pid: u32 = parts.next()?.parse().ok()?;
    let start: u64 = parts.next()?.parse().ok()?;
    (att == attempt && rec_pid == p).then_some(start)
}

fn pid_alive_verified(pid: Option<u32>, recorded_start: Option<u64>) -> bool {
    let Some(p) = pid.filter(|&p| p > 0) else { return false };
    #[cfg(any(windows, target_os = "linux"))]
    return match crate::program::process_start(p) {
        Some(actual) => recorded_start.is_none_or(|expected| actual == expected),
        None => false,
    };
    #[cfg(all(unix, not(target_os = "linux")))]
    { let _ = recorded_start; alive(Some(p)) }
}

fn over_verified(provider: &str, place: &str, pid: Option<u32>, recorded_start: Option<u64>) -> bool {
    !(place == "panel" && provider == "antigravity") && !pid_alive_verified(pid, recorded_start)
}

fn over(provider: &str, place: &str, pid: Option<u32>) -> bool { over_verified(provider, place, pid, None) }

fn detached_within_grace(detached_at: Option<i64>, now: i64) -> bool {
    detached_at.is_some_and(|at| now >= at && now.saturating_sub(at) <= RELOAD_GRACE_SECS)
}

fn parse_detached_at(raw: Option<&str>, attempt: u32) -> Option<i64> {
    let v: Value = serde_json::from_str(raw?.trim()).ok()?;
    (v.get("attempt")?.as_u64() == Some(u64::from(attempt))).then(|| v.get("at")?.as_i64()).flatten()
}

fn lose_runs(tx: &Connection, id: u32) -> Result<()> {
    let open = query_vec(tx, "SELECT attempt FROM runs WHERE task=?1 AND ended IS NULL", [id], |r| r.get::<_, u32>(0))?;
    if open.is_empty() { return Ok(()); }
    let mut lost: Vec<u32> = fact_json(tx, id, "runs.lost")?.unwrap_or_default();
    lost.extend(open); lost.sort_unstable(); lost.dedup();
    set_fact_json(tx, id, "runs.lost", &lost)
}

enum TicketReset<'a> { Delete, Issue(&'a str), ClaimedEmpty }

// A panel start reserves a card before its owner takes the lock. A restored tab
// must leave the ticket for the normal start path, including its pending prompt.
fn pending_start(tx: &Connection, id: u32, attempt: u32) -> Result<bool> {
    exists(tx, "SELECT EXISTS(SELECT 1 FROM tickets WHERE task=?1 AND attempt=?2 AND claimed IS NULL)", params![id, attempt])
}

fn reset_for_attempt(tx: &Connection, id: u32, attempt: u32, event: &str, ticket: TicketReset<'_>) -> Result<()> {
    if let Some(raw) = fact(tx, id, "plan.memory")? {
        let policy = serde_json::from_str(&raw).context("Invalid plan memory budget")?;
        let active = query_vec(tx, "SELECT f.value FROM facts f JOIN tasks t ON t.id=f.task WHERE f.key='plan.memory' AND t.state IN ('starting','running') AND t.id<>?1", [id], |r| r.get::<_,String>(0))?;
        let budgets = active.iter().map(|s| serde_json::from_str(s)).collect::<serde_json::Result<Vec<_>>>()?;
        crate::plan_memory::admit(policy, &budgets)?;
    }
    tx.execute(&format!("UPDATE tasks SET state='starting',attempt=?1,updated=unixepoch(),pid=NULL,exit_code=NULL,attention='',line='',stopped=0,{FRESH} WHERE id=?2"), params![attempt, id])?;
    tx.execute("DELETE FROM endpoints WHERE task=?1", [id])?;
    match ticket {
        TicketReset::Delete => { tx.execute("DELETE FROM tickets WHERE task=?1", [id])?; }
        TicketReset::Issue(key) => { tx.execute("INSERT OR REPLACE INTO tickets(task,attempt,key) VALUES (?1,?2,?3)", params![id, attempt, key])?; }
        TicketReset::ClaimedEmpty => { tx.execute("INSERT OR REPLACE INTO tickets(task,attempt,key,claimed) VALUES (?1,?2,'',unixepoch())", params![id, attempt])?; }
    }
    tx.execute("DELETE FROM facts WHERE task=?1 AND key IN ('limit','background','panel.detached','external.session','exit.signal')", [id])?;
    unschedule(tx, id, "started")?;
    insert_event(tx, id, "state", event)
}

fn cleanup_ended(tx: &Connection, id: u32, attempt: Option<u32>, clear_tickets: bool, clear_schedule: bool) -> Result<()> {
    if let Ok(Some(board_id)) = query_opt(tx, "SELECT value FROM prefs WHERE key='board'", [], |r| r.get::<_, String>(0)) { crate::home::token_remove(&board_id, id, attempt); }
    match attempt {
        Some(att) => { exec_c(tx, "DELETE FROM endpoints WHERE task=?1 AND attempt=?2", params![id, att])?; exec_c(tx, "UPDATE runs SET ended=unixepoch() WHERE task=?1 AND attempt=?2 AND ended IS NULL", params![id, att])?; }
        None => { exec_c(tx, "DELETE FROM endpoints WHERE task=?1", [id])?; exec_c(tx, "UPDATE runs SET ended=unixepoch() WHERE task=?1 AND ended IS NULL", [id])?; }
    }
    exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key IN ('background','pid.start','panel.detached','external.session')", [id])?;
    if clear_tickets { exec_c(tx, "DELETE FROM tickets WHERE task=?1", [id])?; }
    if clear_schedule { exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='schedule'", [id])?; }
    Ok(())
}

fn settle(tx: &Connection, state: &Path, id: u32) -> Result<bool> {
    let Some((attempt, provider, place, pid, unopened, adopted, pid_start_raw, detached_raw, ext_raw)) = query_opt(tx, "SELECT attempt,provider,place,pid,EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NULL),EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NOT NULL),(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='pid.start'),(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='panel.detached'),(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='external.session') FROM tasks WHERE id=?1 AND state IN ('starting','running')", [id],
        |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<u32>>(3)?, r.get::<_, bool>(4)?, r.get::<_, bool>(5)?, r.get::<_, Option<String>>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?)))? else { return Ok(false) };
    let pid_start = parse_pid_start(pid_start_raw.as_deref(), attempt, pid);
    if detached_within_grace(parse_detached_at(detached_raw.as_deref(), attempt), crate::util::time::now_i64()) { return Ok(false); }
    if ext_raw.as_deref() == Some("1") && pid_alive_verified(pid, pid_start) { return Ok(false); }
    if unopened || !over_verified(&provider, &place, pid, pid_start) || try_owner(state, id)?.is_none() { return Ok(false); }
    let (event, how) = if adopted { ("the editor closed the conversation", "ended: the editor closed its conversation (Review)") } else { lose_runs(tx, id)?; ("its program had ended, and nothing was left to record it", "ended: its program had gone (Review)") };
    exec_c(tx, "UPDATE tasks SET state='review',pid=NULL,attention='',updated=unixepoch() WHERE id=?1", [id])?;
    cleanup_ended(tx, id, None, false, false)?;
    insert_event(tx, id, "exit", event)?;
    delegation::settled(tx, id, how)?;
    Ok(true)
}

fn open_lock(path: &Path, create: bool) -> Result<Option<File>> {
    match path.symlink_metadata() {
        Ok(m) => ensure!(m.is_file() && path.canonicalize()? == path, "Invalid lock file"),
        Err(e) if !create && e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if !create => return Err(e.into()),
        Err(_) => {}
    }
    match OpenOptions::new().read(true).write(true).create(create).truncate(false).open(path) {
        Ok(f) => Ok(Some(f)),
        Err(e) if !create && e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn probe_lock(dir: &Path, id: u32, create: bool) -> Result<Option<File>> {
    let Some(file) = open_lock(&dir.join(format!("task-{id}.lock")), create)? else { return Ok(None) };
    match file.try_lock() { Ok(()) => Ok(Some(file)), Err(TryLockError::WouldBlock) => Ok(None), Err(TryLockError::Error(e)) => Err(e.into()) }
}

fn try_owner(dir: &Path, id: u32) -> Result<Option<File>> { probe_lock(dir, id, true) }
fn is_unowned_readonly(dir: &Path, id: u32) -> Result<bool> {
    if matches!(dir.join(format!("task-{id}.lock")).symlink_metadata(), Err(ref e) if e.kind() == ErrorKind::NotFound) { return Ok(true); }
    Ok(probe_lock(dir, id, false)?.is_some())
}

pub fn prompt_title(prompt: &str) -> String {
    const MOST: usize = 60;
    let line = prompt.lines()
        .map(|l| l.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|l| !(l.starts_with("<!--") && l.ends_with("-->")) && l.chars().any(char::is_alphanumeric));
    match line {
        None => "Untitled".to_owned(),
        Some(l) if l.chars().count() <= MOST => l,
        Some(l) => format!("{}…", l.chars().take(MOST - 1).collect::<String>().trim_end()),
    }
}

fn claude_alone(ultracode: &str, provider: &str) -> Result<()> {
    ensure!(ultracode.is_empty() || provider == "claude", "Ultracode is Claude Code's own, so only a task with --provider claude takes it");
    Ok(())
}

fn validate_modes(provider: &str, place: &str, model: &str, goal_mode: bool, swarm_mode: bool, agy_orchestrator: Option<&Value>) -> Result<Option<Value>> {
    if goal_mode {
        ensure!(matches!(provider, "codex" | "antigravity"), "Goal mode is only available for Codex and Antigravity tasks");
        if provider == "codex" { ensure!(place == "panel", "Codex Goal mode requires Codex's panel (--place panel)"); }
    }
    if swarm_mode { ensure!(provider == "antigravity", "Swarm mode is only available for Antigravity tasks"); }
    if let Some(raw) = agy_orchestrator {
        if let Some(norm) = crate::models::normalize_agy_orchestrator(raw)? {
            ensure!(provider == "antigravity", "Orchestrator planner/executor settings apply only to Antigravity tasks");
            ensure!(crate::models::is_antigravity_orchestrator(model), "Orchestrator planner/executor settings apply only to Antigravity Orchestrator models");
            return Ok(Some(norm));
        }
    }
    Ok(None)
}

fn one_line(text: &str, what: &str) -> Result<String> {
    let t = text.trim();
    ensure!(!t.chars().any(char::is_control), "Supply a one-line {what}");
    Ok(t.to_owned())
}

fn validate_fields(conn: &Connection, f: &Fields) -> Result<()> {
    for (v, what) in [(&f.provider, "provider"), (&f.model, "model"), (&f.effort, "effort"), (&f.account, "account"), (&f.permission, "permission mode")] {
        if let Some(v) = v { one_line(v, what)?; }
    }
    if let Some(place) = &f.place { ensure!(PLACES.contains(&place.as_str()), "A task opens in one of: {}", PLACES.join(", ")); }
    if let Some(word) = f.ultracode.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
        ensure!(ULTRACODE.contains(&word), "Ultracode is one of: {}", ULTRACODE.join(", "));
    }
    let mut ids: Vec<u32> = f.parent.into_iter().chain(f.after.iter().flatten().copied()).collect();
    ids.sort_unstable(); ids.dedup();
    if !ids.is_empty() {
        let found: HashSet<u32> = query_vec_dyn(conn, &format!("SELECT id FROM tasks WHERE id IN ({})", placeholders(ids.len())), params_from_iter(ids.iter()), |r| r.get(0))?.into_iter().collect();
        if let Some(p) = f.parent { ensure!(found.contains(&p), "Unknown parent task #{p}"); }
        for n in f.after.iter().flatten() { ensure!(found.contains(n), "Unknown task #{n} to wait for"); }
    }
    if let Some(checks) = &f.checks {
        ensure!(checks.len() <= 20, "A task can have at most 20 checks");
        for cmd in checks { ensure!(!one_line(cmd, "check")?.is_empty() && cmd.len() <= 2000, "A check is one command line of at most 2,000 characters"); }
    }
    Ok(())
}

impl crate::vault::VaultBoard for Board {
    fn project(&self) -> &Path { &self.project }
    fn pref(&self, key: &str) -> Result<Option<String>> { self.pref(key) }
    fn is_trusted(&self) -> Result<bool> { crate::home::trusted(self) }
}

impl crate::prune::Store for Board {
    fn rows(&mut self) -> Result<Vec<crate::prune::Row>> {
        query_vec(&self.db, "SELECT id, title, state, updated, parent FROM tasks ORDER BY id", [], |r| {
            Ok(crate::prune::Row { id: r.get(0)?, title: r.get(1)?, state: r.get(2)?, updated: r.get(3)?, parent: r.get(4)? })
        })
    }
    fn remove(&mut self, id: u32) -> Result<()> { self.delete_if_done_leaf(id, None) }
    fn remove_due(&mut self, id: u32, before: i64) -> Result<()> { self.delete_if_done_leaf(id, Some(before)) }
    fn in_tx<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> { self.at_once(f) }
}

impl Board {
    fn tx<T>(&mut self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> { with_tx(&self.db, f) }

    /// Several changes that are made together, or not at all.
    pub fn at_once<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        let out = f(self);
        let ended = self.db.execute_batch(if out.is_ok() { "COMMIT" } else { "ROLLBACK" });
        let out = out?;
        if let Err(e) = ended { let _ = self.db.execute_batch("ROLLBACK"); return Err(e.into()); }
        Ok(out)
    }

    pub fn init(project: &Path, limit: u32) -> Result<()> {
        let state = project.join(".entomatica");
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)] { use std::os::unix::fs::DirBuilderExt; builder.mode(0o700); }
        builder.create(&state).context("Cannot initialize .entomatica. An existing board is never replaced")?;
        let made = (|| -> Result<()> {
            File::create_new(state.join(".gitignore"))?.write_all(b"*\n")?;
            let db = connect(&state, true)?;
            ensure_journal(&db, true)?;
            restrict_sqlite_perms(&state.join("board.sqlite3"));
            db.execute_batch(&format!("BEGIN IMMEDIATE; PRAGMA application_id = {APP_ID}; {BOARD_SCHEMA} PRAGMA user_version = {FORMAT};"))?;
            db.execute("INSERT INTO settings(id,capacity) VALUES (1,?1)", [limit])?;
            db.execute_batch("COMMIT")?;
            Ok(())
        })();
        // What is left of a board that was not made would be taken for one. Only what is made above
        // is removed, so the folder stays if anything else is in it.
        if made.is_err() {
            for name in [".gitignore", "board.sqlite3-wal", "board.sqlite3-shm", "board.sqlite3-journal", "board.sqlite3"] { let _ = fs::remove_file(state.join(name)); }
            let _ = fs::remove_dir(&state);
        }
        made
    }

    pub fn open(project: &Path) -> Result<Self> {
        let (state, mut db) = {
            let state = project.join(".entomatica");
            local_dir(&state).context("Open the project root or run entomatica init first")?;
            let db = connect(&state, false)?;
            (state, db)
        };
        check_app_id(&db)?;
        ensure_journal(&db, true)?;
        if format_ver(&db)? != FORMAT { upgrade(&mut db, &state)?; with_tx(&db, |tx| { tx.execute_batch(HOT_INDEXES)?; Ok(()) })?; }
        else { ensure_hot_indexes(&db)?; }
        Ok(Self { project: project.into(), state, db })
    }

    /// Strictly read-only open (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NOFOLLOW`, `PRAGMA query_only=ON`).
    pub fn open_readonly(project: &Path) -> Result<Self> {
        let state = project.join(".entomatica");
        local_dir(&state).context("Open the project root or run entomatica init first")?;
        let db = Connection::open_with_flags(state.join("board.sqlite3"), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;")?;
        check_app_id(&db)?;
        let ver = format_ver(&db)?;
        ensure!(ver == FORMAT, "Board format {ver} requires opening normally (expected {FORMAT})");
        Ok(Self { project: project.into(), state, db })
    }

    pub(crate) fn open_preview(project: &Path) -> Result<Self> {
        Self::open_addon(project, OpenFlags::SQLITE_OPEN_READ_ONLY)
    }
    fn open_addon(project: &Path, access: OpenFlags) -> Result<Self> {
        let state = project.join(".entomatica");
        local_dir(&state)?;
        let db = connect_with_flags(&state, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        ensure!(db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))? == APP_ID && format_ver(&db)? == FORMAT, "Preview requires a current board");
        Ok(Self { project: project.into(), state, db })
    }
    pub fn current(project: &Path) -> Result<Option<Self>> {
        let state = project.join(".entomatica");
        if local_dir(&state).is_err() { return Ok(None); }
        let db = connect(&state, false)?;
        if check_app_id(&db).is_err() || format_ver(&db)? != FORMAT { return Ok(None); }
        ensure_journal(&db, false)?;
        Ok(Some(Self { project: project.into(), state, db }))
    }

    pub fn state_dir(&self) -> &Path { &self.state }
    /// Where the processes of a task's newest attempt are recorded.
    pub(crate) fn processes(&self, id: u32) -> PathBuf {
        crate::procs::record(&self.state, id, self.db.query_row("SELECT attempt FROM tasks WHERE id=?1", [id], |r| r.get(0)).unwrap_or(0))
    }
    pub(crate) fn conn(&self) -> &Connection { &self.db }
    pub(crate) fn conn_mut(&mut self) -> &mut Connection { &mut self.db }
    pub fn set_limit(&self, limit: u32) -> Result<()> { self.db.execute("UPDATE settings SET capacity=?1 WHERE id=1", [limit])?; Ok(()) }
    pub fn set_every(&self, turns: u32) -> Result<()> { self.set_pref("deliver", &turns.to_string()) }
    pub fn set_every_all(&mut self, turns: u32) -> Result<()> {
        self.tx(|tx| {
            tx.execute("INSERT INTO prefs(key,value) VALUES ('deliver',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [turns.to_string()])?;
            if turns == 0 {
                tx.execute("DELETE FROM facts WHERE key='deliver' AND task IN (SELECT id FROM tasks WHERE isolated=1 AND parent IS NULL AND state<>'done')", [])?;
            } else {
                tx.execute("INSERT INTO facts(task,key,value) SELECT id,'deliver',?1 FROM tasks WHERE isolated=1 AND parent IS NULL AND state<>'done' ON CONFLICT(task,key) DO UPDATE SET value=excluded.value", [turns.to_string()])?;
            }
            tx.execute("UPDATE tasks SET updated=unixepoch() WHERE isolated=1 AND parent IS NULL AND state<>'done'", [])?;
            Ok(())
        })
    }
    pub fn deliver_target(&self) -> Result<String> { deliver_target_pref(&self.db) }
    pub fn set_deliver_target(&self, target: &str) -> Result<()> {
        ensure!(matches!(target, "local" | "remote" | "both"), "Use --target local, remote, or both");
        self.set_pref("deliver.target", target)
    }
    pub fn record(&self, id: u32, kind: &str, data: &str) -> Result<()> { insert_event(&self.db, id, kind, data) }
    pub fn attention(&self, id: u32) -> Result<String> { Ok(query_opt(&self.db, "SELECT attention FROM tasks WHERE id=?1", [id], |r| r.get(0))?.unwrap_or_default()) }
    pub fn fact(&self, id: u32, key: &str) -> Result<Option<String>> { fact(&self.db, id, key) }
    pub fn set_fact(&self, id: u32, key: &str, value: &str) -> Result<()> { set_fact(&self.db, id, key, value) }
    pub fn named(&self, id: u32) -> Result<bool> { Ok(fact(&self.db, id, "untitled")?.is_none()) }
    pub fn opening(&self, id: u32, attempt: u32, own: &str) -> Result<String> { opening(&self.db, id, attempt, own) }
    pub fn last_event(&self) -> Result<i64> { Ok(self.db.query_row("SELECT coalesce(max(id),0) FROM events", [], |r| r.get(0))?) }
    pub fn data_version(&self) -> Result<i64> { Ok(self.db.prepare_cached("PRAGMA data_version")?.query_row([], |r| r.get(0))?) }
    pub fn hooked(&mut self, id: u32, attempt: u32, h: &Hooked) -> Result<bool> { self.tx(|tx| take(tx, id, attempt, h)) }
    pub fn facts(&self, key: &str) -> Result<Vec<(u32, String)>> { query_vec(&self.db, "SELECT task,value FROM facts WHERE key=?1 ORDER BY task", [key], |r| Ok((r.get(0)?, r.get(1)?))) }
    pub fn day(&self, at: i64) -> Result<String> { Ok(crate::util::time::local_day(at)) }
    pub fn clock(&self, format: &str) -> Result<String> { Ok(crate::util::time::format_local(crate::util::time::now_i64(), format)) }
    pub fn pref(&self, key: &str) -> Result<Option<String>> { query_opt(&self.db, "SELECT value FROM prefs WHERE key=?1", [key], |r| r.get(0)) }
    pub fn set_pref(&self, key: &str, value: &str) -> Result<()> { self.db.execute("INSERT INTO prefs(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2", params![key, value])?; Ok(()) }
    pub fn set_prefs_atomic(&self, pairs: &[(&str, &str)]) -> Result<()> {
        with_tx(&self.db, |tx| { for &(k, v) in pairs { exec_c(tx, "INSERT INTO prefs(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2", params![k, v])?; } Ok(()) })
    }
    pub fn clear_prefs_atomic(&self, keys: &[&str]) -> Result<()> {
        with_tx(&self.db, |tx| { for &k in keys { exec_c(tx, "DELETE FROM prefs WHERE key=?1", [k])?; } Ok(()) })
    }
    pub fn prefs(&self, prefix: &str) -> Result<Vec<(String, String)>> { query_vec(&self.db, "SELECT key,value FROM prefs WHERE substr(key,1,length(?1))=?1 ORDER BY key", [prefix], |r| Ok((r.get(0)?, r.get(1)?))) }
    pub fn clear_pref(&self, key: &str) -> Result<bool> { Ok(self.db.execute("DELETE FROM prefs WHERE key=?1", [key])? == 1) }
    pub fn set_session(&self, id: u32, session: &str) -> Result<()> { self.db.execute("UPDATE tasks SET session=?1 WHERE id=?2", params![session, id])?; Ok(()) }
    pub fn forget_failed(&self, id: u32, session: &str) -> Result<()> { self.db.execute("UPDATE tasks SET session='' WHERE id=?1 AND session=?2 AND state='failed'", params![id, session])?; Ok(()) }
    pub fn provider(&self, id: u32) -> Result<String> { Ok(self.db.query_row("SELECT provider FROM tasks WHERE id=?1", [id], |r| r.get(0))?) }
    pub fn sessions(&self) -> Result<HashSet<String>> { Ok(query_vec(&self.db, "SELECT session FROM tasks WHERE session<>''", [], |r| r.get(0))?.into_iter().collect()) }
    pub fn active_owned_sessions(&self) -> Result<HashSet<String>> {
        let rows: Vec<(u32, String)> = query_vec(&self.db, "SELECT id, session FROM tasks WHERE session<>'' AND state IN ('starting','running')", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = HashSet::new();
        for (id, sid) in rows {
            if !is_unowned_readonly(&self.state, id)? { out.insert(sid); }
        }
        Ok(out)
    }
    /// A starting task has a name but no run yet. A running task can be using this
    /// folder as its default, even when this process has a different default.
    pub(crate) fn active_sign_in(&self, provider: &str, name: &str, dir: &str) -> Result<Option<u32>> {
        let ids = query_vec(&self.db,
            "SELECT t.id FROM tasks t LEFT JOIN runs r ON r.task=t.id AND r.attempt=t.attempt \
             WHERE t.provider=?1 AND t.state IN ('starting','running') \
             AND (t.account=?2 OR (r.dir=?3 AND r.ended IS NULL)) ORDER BY t.id",
            params![provider, name, dir], |r| r.get::<_, u32>(0))?;
        for id in ids {
            if matches!(self.task_readonly(id)?.state.as_str(), "starting" | "running") { return Ok(Some(id)); }
        }
        Ok(None)
    }
    pub fn active_owned_pids(&self) -> Result<HashSet<u32>> {
        type Row = (u32, u32, Option<u32>, Option<String>);
        let rows: Vec<Row> = query_vec(
            &self.db,
            "SELECT id, attempt, pid, (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='pid.start') \
             FROM tasks WHERE state IN ('starting','running') AND pid IS NOT NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let mut out = HashSet::new();
        for (id, attempt, pid, pid_start_raw) in rows {
            if is_unowned_readonly(&self.state, id)? { continue; }
            let ps = parse_pid_start(pid_start_raw.as_deref(), attempt, pid);
            if let Some(p) = pid.filter(|_| pid_alive_verified(pid, ps)) {
                out.insert(p);
            }
        }
        Ok(out)
    }
    pub fn active_in_flight_agy_sessions(&self) -> Result<HashSet<String>> {
        type Row = (u32, u32, Option<u32>, Option<i64>, i64, Option<String>, Option<String>);
        let rows: Vec<Row> = query_vec(
            &self.db,
            "SELECT id, attempt, pid, began, created, \
                    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='pid.start'), \
                    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agy.read') \
             FROM tasks WHERE provider='antigravity' AND state IN ('starting','running') AND session=''",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )?;
        let cli_store = crate::agy::store().filter(|p| p.is_dir());
        let mut log_cache = HashMap::new();
        let mut out = HashSet::new();
        for (id, attempt, pid, began, created, pid_start_raw, agy_read_raw) in rows {
            if is_unowned_readonly(&self.state, id)? { continue; }
            if let Some(conv) = agy_read_raw.as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.get("conversation").and_then(Value::as_str).map(str::to_owned))
                .filter(|s| !s.is_empty())
            {
                out.insert(conv);
                continue;
            }
            let ps = parse_pid_start(pid_start_raw.as_deref(), attempt, pid);
            if let (Some(p), Some(store)) = (pid.filter(|_| pid_alive_verified(pid, ps)), cli_store.as_deref()) {
                let from = began.unwrap_or(created).saturating_sub(60);
                if let Some(conv) = crate::agy::conversation_for_pid(store, p, from, &mut log_cache) {
                    out.insert(conv);
                }
            }
        }
        Ok(out)
    }
    pub fn listens(&self, lease: &Claim, owner: &str) -> Result<()> { set_fact(&self.db, lease.id, "stop.listens", &format!("{} {owner}", lease.attempt)) }
    pub fn in_claude_panel(&self, task: &Task) -> Result<bool> {
        Ok(task.state == "running" && fact(&self.db, task.id, "stop.listens")?.is_some_and(|s| s == format!("{} claude", task.attempt)))
    }
    pub fn takes_lines(&self, lease: &Claim) -> Result<()> { set_fact(&self.db, lease.id, "line.taker", &lease.attempt.to_string()) }
    pub fn leave_line(&mut self, id: u32, text: &str) -> Result<()> {
        self.tx(|tx| {
            let (attempt, attention, stopped): (u32, String, bool) = query_opt(tx, "SELECT attempt,attention,stopped FROM tasks WHERE id=?1 AND state='running'", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .with_context(|| format!("Task #{id} has no session"))?;
            ensure!(!stopped, "Task #{id} is stopping");
            ensure!(attention != "asked", "Task #{id} is waiting for your answer. Give it in its panel");
            ensure!(attention == "idle", "Task #{id} is at work. It takes a line once its turn is over");
            ensure!(fact(tx, id, "line.taker")?.is_some_and(|t| t == attempt.to_string()), "Task #{id}'s conversation was opened by an earlier version of entomatica, which takes no line from the board");
            ensure!(!exists(tx, "SELECT EXISTS(SELECT 1 FROM facts WHERE task=?1 AND key='line.left' AND json_extract(value,'$.attempt')=?2)", params![id, attempt])?, "Another line is on its way to task #{id}");
            set_fact(tx, id, "line.left", &json!({ "attempt": attempt, "text": text }).to_string())
        })
    }
    pub fn line_left(&self, id: u32, attempt: u32) -> Result<Option<String>> {
        if fact(&self.db, id, "line.left")?.is_none() { return Ok(None); }
        query_opt(&self.db, "DELETE FROM facts WHERE task=?1 AND key='line.left' AND json_extract(value,'$.attempt')=?2 RETURNING json_extract(value,'$.text')", params![id, attempt], |r| r.get(0))
    }
    pub fn take_line_back(&self, id: u32) -> Result<bool> { Ok(self.db.execute("DELETE FROM facts WHERE task=?1 AND key='line.left'", [id])? == 1) }
    pub fn stopping(&self, lease: &Claim) -> Result<()> { self.stopping_as(lease, "") }
    pub fn finished(&self, lease: &Claim, code: Option<i32>) -> Result<()> { self.ended(lease, code, None) }
    pub fn transcript_source(&self, id: u32) -> Result<Option<(String, String, String, bool)>> {
        query_opt(&self.db, "SELECT provider,session,account,isolated FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
    }
    pub fn events(&self, id: Option<u32>, after: i64, limit: u32) -> Result<Vec<Event>> {
        query_vec(&self.db, "SELECT id,task,at,kind,data FROM events WHERE (?1 IS NULL OR task=?1) AND id>?2 ORDER BY id LIMIT ?3", params![id, after, limit], event_from_row)
    }
    /// Returns up to `limit` most recent events per task (ordered oldest-first per task).
    pub fn events_for_tasks(&self, ids: &[u32], limit: u32) -> Result<HashMap<u32, Vec<Event>>> {
        let mut out: HashMap<u32, Vec<Event>> = HashMap::new();
        if ids.is_empty() || limit == 0 { return Ok(out); }
        let mut uniq = ids.to_vec();
        uniq.sort_unstable(); uniq.dedup();
        for &id in &uniq { out.insert(id, Vec::new()); }
        for ch in uniq.chunks(500) {
            let sql = format!("SELECT id,task,at,kind,data FROM (SELECT id,task,at,kind,data,ROW_NUMBER() OVER (PARTITION BY task ORDER BY id DESC) AS rn FROM events WHERE task IN ({})) WHERE rn<=?{} ORDER BY task,id", placeholders(ch.len()), ch.len() + 1);
            let args: Vec<rusqlite::types::Value> = ch.iter().map(|&id| rusqlite::types::Value::Integer(i64::from(id))).chain([rusqlite::types::Value::Integer(i64::from(limit))]).collect();
            for ev in query_vec_dyn(&self.db, &sql, params_from_iter(args), event_from_row)? { out.entry(ev.task).or_default().push(ev); }
        }
        Ok(out)
    }
    pub fn recent_events(&self, id: u32, limit: u32) -> Result<Vec<Event>> {
        query_vec(&self.db, "SELECT id,task,at,kind,data FROM (SELECT id,task,at,kind,data FROM events WHERE task=?1 ORDER BY id DESC LIMIT ?2) ORDER BY id", params![id, limit], event_from_row)
    }
    pub fn newest(&self, id: u32, kind: &str) -> Result<Option<Event>> {
        query_opt(&self.db, "SELECT id,task,at,kind,data FROM events WHERE task=?1 AND kind=?2 ORDER BY id DESC LIMIT 1", params![id, kind], event_from_row)
    }
    pub fn latest(&self, limit: u32) -> Result<Vec<Event>> {
        let after: i64 = self.db.query_row("SELECT coalesce(min(id),1)-1 FROM (SELECT id FROM events ORDER BY id DESC LIMIT ?1)", [limit], |r| r.get(0))?;
        self.events(None, after, limit)
    }
    pub fn turns(&self, id: u32, most: u32) -> Result<Vec<Turn>> {
        query_vec(&self.db, "SELECT id,attempt,at,prompt,reply,replied FROM (SELECT * FROM turns WHERE task=?1 ORDER BY id DESC LIMIT ?2) ORDER BY id", params![id, most],
            |r| Ok(Turn { id: r.get(0)?, attempt: r.get(1)?, at: r.get(2)?, prompt: r.get(3)?, reply: r.get(4)?, replied: r.get(5)? }))
    }
    pub fn turns_count(&self, id: u32) -> Result<u64> {
        Ok(self.db.query_row("SELECT COUNT(*) FROM turns WHERE task=?1", [id], |r| r.get::<_, i64>(0))?.max(0) as u64)
    }
    pub fn is_isolated(&self, id: u32) -> Result<bool> {
        Ok(query_opt(&self.db, "SELECT isolated FROM tasks WHERE id=?1", [id], |r| r.get::<_, bool>(0))?.unwrap_or(false))
    }
    pub fn is_held(&self, id: u32) -> Result<bool> {
        exists(&self.db, "SELECT EXISTS(SELECT 1 FROM endpoints e JOIN tasks t ON t.id=e.task AND t.attempt=e.attempt WHERE e.task=?1 AND t.state IN ('starting','running'))", [id])
    }
    pub fn stop_asked(&self, id: u32, attempt: u32) -> Result<bool> {
        Ok(query_opt(&self.db, "SELECT stopped FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running')", params![id, attempt], |r| r.get(0))?.unwrap_or(false))
    }
    pub fn stopping_as(&self, lease: &Claim, why: &str) -> Result<()> {
        self.db.execute("UPDATE tasks SET stopped=1,updated=unixepoch() WHERE id=?1 AND attempt=?2", params![lease.id, lease.attempt])?;
        self.record(lease.id, "stop", why)
    }
    pub fn publish(&self, lease: &Claim, endpoint: &Endpoint) -> Result<()> {
        let stored_token = match self.pref("board")? {
            Some(board_id) if crate::home::token_put(&board_id, lease.id, lease.attempt, &endpoint.token).is_ok() => "",
            _ => endpoint.token.as_str(),
        };
        self.db.execute("INSERT OR REPLACE INTO endpoints(task,attempt,name,token) VALUES (?1,?2,?3,?4)", params![lease.id, lease.attempt, endpoint.name, stored_token])?;
        Ok(())
    }
    pub fn unread(&self, id: u32, receipts: bool) -> Result<u32> {
        Ok(self.db.query_row("SELECT count(*) FROM notes WHERE task=?1 AND seen=0 AND (?2 OR substr(body,1,length(?3))<>?3)", params![id, receipts, RECEIPT], |r| r.get(0))?)
    }
    pub fn note(&self, id: u32, sender: Option<u32>, body: &str) -> Result<i64> {
        ensure!(!body.trim().is_empty(), "Supply a message");
        ensure!(exists(&self.db, "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)", [id])?, "Unknown task");
        Ok(self.db.query_row("INSERT INTO notes(task,sender,body) VALUES (?1,?2,?3) RETURNING id", params![id, sender, body], |r| r.get(0))?)
    }
    pub fn waiting(&self, provider: &str, session: Option<&str>) -> Result<Option<(u32, String)>> {
        query_opt(&self.db, "SELECT k.task,k.key FROM tickets k JOIN tasks t ON t.id=k.task AND t.attempt=k.attempt WHERE k.claimed IS NULL AND k.issued >= unixepoch()-?1 AND t.state='starting' AND t.session=coalesce(?2,'') AND t.provider=?3 ORDER BY k.issued,k.task LIMIT 1", params![TICKET_LIFE, session, provider], |r| Ok((r.get(0)?, r.get(1)?)))
    }
    pub fn ticket_for(&self, id: u32, provider: &str) -> Result<Option<String>> {
        query_opt(&self.db, "SELECT k.key FROM tickets k JOIN tasks t ON t.id=k.task AND t.attempt=k.attempt WHERE k.task=?1 AND k.claimed IS NULL AND k.issued >= unixepoch()-?2 AND t.state='starting' AND t.provider=?3", params![id, TICKET_LIFE, provider], |r| r.get(0))
    }

    pub fn set_deliver(&mut self, id: u32, turns: u32) -> Result<()> {
        self.tx(|tx| {
            let (isolated, state): (bool, String) = query_opt(tx, "SELECT isolated,state FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?.context("Unknown task")?;
            if turns == 0 { tx.execute("DELETE FROM facts WHERE task=?1 AND key='deliver'", [id])?; } else {
                ensure!(isolated, "Task #{id} works in the project folder itself, so it has nothing to deliver");
                ensure!(state != "done", "Task #{id} is done");
                set_fact(tx, id, "deliver", &turns.to_string())?;
            }
            tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
            Ok(())
        })
    }

    pub(crate) fn claim_delivery(&mut self, id: u32, asked: Asked) -> Result<Claimed> {
        let (has_folder, state_dir, probe_fs) = (crate::session::folder(&self.project, id).is_dir(), self.state.clone(), trusted_conn(&self.project, &self.db));
        self.tx(|tx| {
            let now = crate::util::time::now_i64();
            background::release(tx, Some(id), now, probe_fs)?;
            let mut t = load_tasks_bulk(tx, Some(id))?.into_iter().next().context("Unknown task")?;
            fill_hold(&mut t, now, probe_fs);
            if matches!(t.state.as_str(), "starting" | "running") && !t.ticket && try_owner(&state_dir, id)?.is_some() {
                t.state = if over(&t.provider, &t.place, t.pid) { "review" } else { "interrupted" }.to_owned();
            }
            if asked == Asked::Due {
                match due(&t, has_folder) { Due::Due => {} Due::Off(w) => return Ok(Claimed::NotDue(w.into())), Due::Waiting(w) | Due::Writing(w) => return Ok(Claimed::NotDue(w)) }
            } else {
                ensure!(t.isolated, "Task #{id} works in the project folder itself, so it has nothing to deliver");
                ensure!(t.state != "done", "Task #{id} is done. Its work was brought in when it finished");
                ensure!(has_folder, "Task #{id} has no folder. It has not been started, or its folder was removed");
                if asked == Asked::Now {
                    ensure!(t.state != "interrupted", "Task #{id}'s session was lost, and its program may still be writing. Resolve it first, or deliver what is written so far with  entomatica deliver {id} --anyway");
                    if matches!(t.state.as_str(), "starting" | "running") { if let Some(w) = writing(&t) { bail!("In task #{id}'s session {w}, so nothing was delivered. Deliver what is written so far with  entomatica deliver {id} --anyway"); } }
                }
            }
            let turns = t.counted.turns;
            if t.deliver.is_some() { set_fact_json(tx, id, "delivery.count", &Count { turns, delivery_turns: 0, claimed_attempt: t.attempt })?; }
            Ok(Claimed::Go { turns })
        })
    }

    pub(crate) fn delivered(&mut self, id: u32, record: &Value) -> Result<()> {
        let text = record["text"].as_str().unwrap_or_default().to_owned();
        self.tx(|tx| {
            ensure!(exists(tx, "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)", [id])?, "Task #{id} was deleted while its work was delivered");
            set_fact(tx, id, "delivery", &record.to_string())?;
            insert_event(tx, id, "delivery", &text)?;
            add_step(tx, id, &Step { text, fold: None })?;
            tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
            Ok(())
        })
    }

    pub fn add(&mut self, title: Option<&str>, named: bool, isolated: bool, f: &Fields) -> Result<u32> {
        self.add_with_memory(title, named, isolated, f, None)
    }

    pub(crate) fn add_with_memory(&mut self, title: Option<&str>, named: bool, isolated: bool, f: &Fields,
        memory: Option<crate::plans::MemoryBudget>) -> Result<u32> {
        let named = named && title.is_some();
        let title = match title { Some(t) => one_line(t, "title")?, None => prompt_title(f.prompt.as_deref().unwrap_or_default()) };
        ensure!(!title.is_empty(), "Supply a one-line title");
        let text = |v: &Option<String>| v.as_deref().unwrap_or_default().trim().to_owned();
        let (provider_str, place_str, model_str, ultracode) = (text(&f.provider), f.place.clone().unwrap_or_else(|| "terminal".into()), text(&f.model), text(&f.ultracode));
        let (goal_mode, swarm_mode) = (f.goal_mode == Some(true), f.swarm_mode == Some(true));
        let effort_str = if provider_str == "antigravity" && crate::models::is_antigravity_orchestrator(&model_str) { String::new() } else { text(&f.effort) };
        let existing_branches: HashSet<u32> = if isolated {
            crate::session::Git::new(&self.project).ask(&["for-each-ref", "--format=%(refname:short)", "refs/heads/entomatica/"])
                .unwrap_or_default().lines().filter_map(|l| l.trim().strip_prefix("entomatica/")?.parse().ok()).collect()
        } else { HashSet::new() };
        let state_dir = self.state.clone();
        self.tx(|tx| {
            validate_fields(tx, f)?;
            let agy_orch = validate_modes(&provider_str, &place_str, &model_str, goal_mode, swarm_mode, f.agy_orchestrator.as_ref().and_then(Option::as_ref))?;
            crate::codex_panel::one_sign_in(&provider_str, &place_str, &text(&f.account))?;
            claude_alone(&ultracode, &provider_str)?;
            let admitted = match (f.opener, f.parent) { (Some(o), Some(p)) => delegation::admit(tx, p, o, f.permission.as_deref())?, _ => None };
            let perm = match (&admitted, f.opener) {
                (Some((_, p)), _) => p.clone(),
                (None, Some(opener)) => delegation::check_permission_ceiling(tx, opener, f.parent, f.permission.as_deref())?,
                (None, None) => text(&f.permission),
            };
            let perm = if f.opener.is_some() && f.permission.is_none() { delegation::fit(perm, &provider_str)? } else { perm };
            let mut id = tx.query_row("SELECT coalesce(max(id),0) FROM tasks", [], |r| r.get::<_, u32>(0))?.max(mark(tx)?) + 1;
            while state_dir.join("worktrees").join(id.to_string()).symlink_metadata().is_ok() || existing_branches.contains(&id) { id += 1; }
            tx.execute(
                "INSERT INTO tasks(id,title,isolated,state,prompt,provider,model,effort,account,permission,place,parent,created,needs) VALUES (?1,?2,?3,'queued',?4,?5,?6,?7,?8,?9,?10,?11,unixepoch(),?12)",
                params![id, title, isolated, f.prompt.as_deref().unwrap_or_default(), provider_str, model_str, effort_str, text(&f.account), perm, place_str, f.parent, listed(f.after.as_deref().unwrap_or_default())],
            )?;
            set_mark(tx, id)?;
            if goal_mode { set_fact(tx, id, "goal_mode", "1")?; }
            if swarm_mode { set_fact(tx, id, "swarm_mode", "1")?; }
            if let Some(orch) = &agy_orch { set_fact(tx, id, "agy.orchestrator", &orch.to_string())?; }
            if let Some(checks) = f.checks.as_ref().filter(|c| !c.is_empty()) { set_fact_json(tx, id, "checks", checks)?; }
            if let Some(src) = &f.source { set_fact(tx, id, "source", src)?; }
            if let Some(policy) = memory { set_fact_json(tx, id, "plan.memory", &policy)?; }
            if !ultracode.is_empty() { set_fact(tx, id, "ultracode", &ultracode)?; }
            if !named { set_fact(tx, id, "untitled", "1")?; }
            let deliver = every(tx)?;
            if isolated && f.parent.is_none() && deliver > 0 { set_fact(tx, id, "deliver", &deliver.to_string())?; }
            insert_event(tx, id, "added", &title)?;
            if let (Some((holder, _)), Some(opener)) = (&admitted, f.opener) { delegation::admitted(tx, opener, *holder, id, &title)?; }
            Ok(id)
        })
    }

    pub fn edit(&mut self, id: u32, title: Option<&str>, f: &Fields) -> Result<bool> {
        let new_title = match title { Some(t) => { let t = one_line(t, "title")?; ensure!(!t.is_empty(), "Supply a one-line title"); Some(t) } None => None };
        let starts = [&f.prompt, &f.provider, &f.model, &f.effort, &f.account, &f.permission, &f.ultracode, &f.place].iter().any(|v| v.is_some())
            || f.parent.is_some() || f.after.is_some() || f.checks.is_some() || f.goal_mode.is_some() || f.swarm_mode.is_some() || f.agy_orchestrator.is_some();
        self.tx(|tx| {
            validate_fields(tx, f)?;
            let (state, was_provider, was_account): (String, String, String) = query_opt(tx, "SELECT state,provider,account FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.context("Unknown task")?;
            fn how(tx: &Connection, id: u32) -> Result<(String, String, u32)> {
                Ok(tx.query_row("SELECT model,effort,attempt FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
            }
            let was = how(tx, id)?;
            ensure!(!(starts && matches!(state.as_str(), "starting" | "running")), "Task #{id} is in a session. Only its title can change until the session ends: stop it before changing how it starts");
            if let Some(parent) = f.parent {
                let (mut cur, mut seen) = (Some(parent), HashSet::new());
                while let Some(p) = cur {
                    ensure!(p != id, "A task cannot be its own parent");
                    if !seen.insert(p) { break; }
                    cur = query_opt(tx, "SELECT parent FROM tasks WHERE id=?1", [p], |r| r.get::<_, Option<u32>>(0))?.flatten();
                }
            }
            let new_needs = if let Some(after) = &f.after {
                let (mut reach, mut seen) = (after.clone(), HashSet::new());
                while let Some(next) = reach.pop() {
                    ensure!(next != id, "Task #{id} cannot wait for a task that waits for it");
                    if !seen.insert(next) { continue; }
                    if let Some(theirs) = query_opt(tx, "SELECT needs FROM tasks WHERE id=?1", [next], |r| r.get::<_, String>(0))? { reach.extend(numbers(&theirs)); }
                }
                Some(listed(after))
            } else { None };
            fn trim(o: &Option<String>) -> Option<&str> { o.as_deref().map(str::trim) }
            tx.execute(
                "UPDATE tasks SET title=coalesce(?1,title),prompt=coalesce(?2,prompt),provider=coalesce(?3,provider),model=coalesce(?4,model),effort=coalesce(?5,effort),account=coalesce(?6,account),permission=coalesce(?7,permission),place=coalesce(?8,place),parent=CASE WHEN ?9 IS NOT NULL THEN ?9 ELSE parent END,needs=coalesce(?10,needs),updated=unixepoch() WHERE id=?11",
                params![new_title, f.prompt.as_deref(), trim(&f.provider), trim(&f.model), trim(&f.effort), trim(&f.account), trim(&f.permission), trim(&f.place), f.parent, new_needs, id],
            )?;
            if new_title.is_some() { tx.execute("DELETE FROM facts WHERE task=?1 AND key='untitled'", [id])?; }
            let (provider, place, account, model): (String, String, String, String) = tx.query_row("SELECT provider,place,account,model FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            crate::codex_panel::one_sign_in(&provider, &place, &account)?;
            let ultracode = f.ultracode.as_deref().unwrap_or_default().trim();
            claude_alone(ultracode, &provider)?;
            if !ultracode.is_empty() { set_fact(tx, id, "ultracode", ultracode)?; }
            else if f.ultracode.is_some() || provider != "claude" { tx.execute("DELETE FROM facts WHERE task=?1 AND key='ultracode'", [id])?; }
            let prev_goal = fact(tx, id, "goal_mode")?.as_deref() == Some("1");
            let prev_swarm = fact(tx, id, "swarm_mode")?.as_deref() == Some("1");
            let prev_orch = parse_obj(fact(tx, id, "agy.orchestrator")?);
            let next_goal = f.goal_mode.unwrap_or_else(|| prev_goal && (provider == "antigravity" || (provider == "codex" && place == "panel")));
            let next_swarm = f.swarm_mode.unwrap_or_else(|| prev_swarm && provider == "antigravity");
            let next_orch_raw = match &f.agy_orchestrator {
                Some(v) => v.clone(),
                None if provider == "antigravity" && crate::models::is_antigravity_orchestrator(&model) => prev_orch,
                None => None,
            };
            let next_orch = validate_modes(&provider, &place, &model, next_goal, next_swarm, next_orch_raw.as_ref())?;
            if provider == "antigravity" && crate::models::is_antigravity_orchestrator(&model) {
                tx.execute("UPDATE tasks SET effort='' WHERE id=?1", [id])?;
            }
            if next_goal { set_fact(tx, id, "goal_mode", "1")?; } else { tx.execute("DELETE FROM facts WHERE task=?1 AND key='goal_mode'", [id])?; }
            if next_swarm { set_fact(tx, id, "swarm_mode", "1")?; } else { tx.execute("DELETE FROM facts WHERE task=?1 AND key='swarm_mode'", [id])?; }
            if let Some(orch) = &next_orch { set_fact(tx, id, "agy.orchestrator", &orch.to_string())?; } else { tx.execute("DELETE FROM facts WHERE task=?1 AND key='agy.orchestrator'", [id])?; }
            // LongHoriZen counts these. Another provider it counts from the runs and from `continue`.
            let is = how(tx, id)?;
            if is.2 > 0 {
                let changed: serde_json::Map<String, Value> = [("model", &was.0, &is.0), ("effort", &was.1, &is.1)].into_iter()
                    .filter(|(_, from, to)| from != to).map(|(k, from, to)| (k.to_owned(), json!({ "from": from, "to": to }))).collect();
                if !changed.is_empty() { insert_event(tx, id, "edit", &Value::Object(changed).to_string())?; }
            }
            let cancelled = if (provider != was_provider || account != was_account) && fact_json::<Value>(tx, id, "schedule")?.is_some_and(|s| s["how"] == "after-reset") {
                unschedule(tx, id, "cancelled: the task's sign-in changed")?
            } else { false };
            if let Some(checks) = &f.checks {
                if checks.is_empty() { tx.execute("DELETE FROM facts WHERE task=?1 AND key LIKE 'checks%'", [id])?; }
                else { set_fact_json(tx, id, "checks", checks)?; tx.execute("DELETE FROM facts WHERE task=?1 AND key IN ('checks.state','checks.results')", [id])?; }
            }
            Ok(cancelled)
        })
    }

    pub fn schedule(&mut self, id: u32, schedule: &Value) -> Result<()> {
        self.tx(|tx| {
            let state: String = query_opt(tx, "SELECT state FROM tasks WHERE id=?1", [id], |r| r.get(0))?.context("Unknown task")?;
            ensure!(state == "queued", "Only a queued task that has not started can be scheduled. #{id} is {state}");
            let s = schedule.to_string();
            set_fact(tx, id, "schedule", &s)?;
            insert_event(tx, id, "schedule", &s)?;
            tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
            Ok(())
        })
    }
    pub fn unschedule(&mut self, id: u32, why: &str) -> Result<bool> {
        self.tx(|tx| { let h = unschedule(tx, id, why)?; if h { tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?; } Ok(h) })
    }
    pub fn take_schedule(&mut self, id: u32) -> Result<Taken> {
        self.tx(|tx| {
            let (state, kept): (String, Option<String>) = query_opt(tx, "SELECT state,(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='schedule') FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?.context("Unknown task")?;
            let Some(at) = kept.filter(|_| state == "queued").and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|s| s["at"].as_i64()) else { return Ok(Taken::Nothing) };
            if at > crate::util::time::now_i64() { return Ok(Taken::Early(u64::try_from(at).unwrap_or(0))); }
            if let Some(why) = Self::waits(tx, id)? { return Ok(Taken::Waits(why)); }
            if tx.query_row("SELECT count(*) FROM tasks WHERE state IN ('starting','running')", [], |r| r.get::<_, u32>(0))? >= capacity(tx)? { return Ok(Taken::NoSlot); }
            unschedule(tx, id, "taken: its time had come and a slot was free")?;
            tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
            Ok(Taken::Yes)
        })
    }
    fn load_runs(&self, filter_task: Option<u32>, active_only: bool, since: Option<i64>) -> Result<Vec<Run>> {
        let (lost_sql, run_sql, p): (&str, &str, Vec<i64>) = match (filter_task, active_only, since) {
            (Some(id), _, _) => ("SELECT task,value FROM facts WHERE key='runs.lost' AND task=?1", "SELECT task,attempt,provider,dir,started,ended FROM runs WHERE task=?1 ORDER BY started,attempt", vec![i64::from(id)]),
            (None, true, _) => ("SELECT f.task,f.value FROM facts f JOIN tasks t ON t.id=f.task WHERE f.key='runs.lost' AND t.state NOT IN ('done','queued')", "SELECT r.task,r.attempt,r.provider,r.dir,r.started,r.ended FROM runs r JOIN tasks t ON t.id=r.task WHERE t.state NOT IN ('done','queued') ORDER BY r.started,r.task,r.attempt", Vec::new()),
            (None, false, Some(from)) => ("SELECT task,value FROM facts WHERE key='runs.lost' AND task IN (SELECT task FROM runs WHERE ended IS NULL OR ended >= ?1)", "SELECT task,attempt,provider,dir,started,ended FROM runs WHERE ended IS NULL OR ended >= ?1 ORDER BY started,task,attempt", vec![from]),
            (None, false, None) => ("SELECT task,value FROM facts WHERE key='runs.lost'", "SELECT task,attempt,provider,dir,started,ended FROM runs ORDER BY started,task,attempt", Vec::new()),
        };
        let lost_by_task: HashMap<u32, HashSet<u32>> = query_vec(&self.db, lost_sql, params_from_iter(p.iter()), |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?
            .into_iter().filter_map(|(tid, raw)| Some((tid, serde_json::from_str::<Vec<u32>>(&raw).ok()?.into_iter().collect()))).collect();
        query_vec(&self.db, run_sql, params_from_iter(p.iter()), |r| {
            let (task, att): (u32, u32) = (r.get(0)?, r.get(1)?);
            Ok(Run { task, provider: r.get(2)?, dir: r.get(3)?, started: r.get::<_, i64>(4)?.max(0) as u64, ended: r.get::<_, Option<i64>>(5)?.map(|a| a.max(0) as u64), lost: lost_by_task.get(&task).is_some_and(|s| s.contains(&att)) })
        })
    }
    pub fn runs(&self) -> Result<Vec<Run>> { self.load_runs(None, false, None) }
    pub fn runs_for(&self, id: u32) -> Result<Vec<Run>> { self.load_runs(Some(id), false, None) }
    pub fn runs_active(&self) -> Result<Vec<Run>> { self.load_runs(None, true, None) }
    pub(crate) fn runs_since(&self, since: i64) -> Result<Vec<Run>> { self.load_runs(None, false, Some(since)) }
    pub fn release_holds(&mut self) -> Result<()> {
        let probe_fs = trusted_conn(&self.project, &self.db);
        self.release_holds_with_trust(probe_fs)
    }
    fn release_holds_with_trust(&mut self, probe_fs: bool) -> Result<()> {
        let now = crate::util::time::now_i64();
        if !exists(&self.db, "SELECT EXISTS(SELECT 1 FROM tickets WHERE claimed IS NULL AND issued < ?1-?2)", [now, TICKET_LIFE])? && !background::any_over(&self.db, now, probe_fs)? { return Ok(()); }
        self.tx(|tx| { let now = crate::util::time::now_i64(); background::release(tx, None, now, probe_fs)?; return_unopened(tx) })
    }

    /// Lightweight open-task projection for duplicate/overlap detection (no facts, turns, locks, or stats).
    pub fn open_tasks_for_overlap(&self) -> Result<Vec<Task>> {
        query_vec(&self.db, "SELECT id, title, state, prompt FROM tasks WHERE state<>'done' ORDER BY id", [], |r| Ok(Task { id: r.get(0)?, title: r.get(1)?, state: r.get(2)?, prompt: r.get(3)?, ..Task::default() }))
    }

    /// O(1) indexed query for the next ready, unscheduled queued task ID.
    pub fn next_ready(&mut self) -> Result<Option<u32>> {
        self.release_holds()?;
        query_opt(&self.db, &format!("SELECT id FROM tasks WHERE state='queued' AND {READY} AND {NOT_WAITING} ORDER BY id LIMIT 1"), [], |r| r.get(0))
    }

    /// Lightweight `(id, title, parent, state)` projection for `chat`.
    #[allow(clippy::type_complexity)]
    pub fn task_summaries(&self) -> Result<Vec<(u32, String, Option<u32>, String)>> {
        query_vec(&self.db, "SELECT id, title, parent, state FROM tasks ORDER BY id", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
    }

    /// Lightweight `(id, title, parent, state, held)` projection for `claim`.
    #[allow(clippy::type_complexity)]
    pub fn claim_cards(&self) -> Result<Vec<(u32, String, Option<u32>, String, bool)>> {
        query_vec(&self.db, "SELECT t.id, t.title, t.parent, t.state, EXISTS(SELECT 1 FROM endpoints e WHERE e.task=t.id AND e.attempt=t.attempt) FROM tasks t ORDER BY t.id", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
    }

    fn snapshot_inner(project: &Path, state: &Path, conn: &Connection, readonly: bool, probe_fs: bool) -> Result<(Snapshot, Vec<u32>)> {
        let (limit, deliver, deliver_target, now) = (capacity(conn)?, every(conn)?, deliver_target_pref(conn)?, crate::util::time::now_i64());
        let mut tasks = load_tasks_bulk(conn, None)?;
        let pid_starts: HashMap<u32, String> = if tasks.iter().any(|t| matches!(t.state.as_str(), "starting" | "running")) {
            query_vec(conn, "SELECT task, value FROM facts WHERE key='pid.start'", [], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?
                .into_iter().collect()
        } else { HashMap::new() };
        let mut occupied = 0usize;
        let mut closed = Vec::new();
        for t in &mut tasks {
            let ps = parse_pid_start(pid_starts.get(&t.id).map(String::as_str), t.attempt, t.pid);
            let (occ, dead) = finalize_task(project, state, t, now, readonly, probe_fs, ps)?;
            if occ { occupied += 1; }
            if dead { closed.push(t.id); }
        }
        let agy_stores = if tasks.iter().any(|t| t.provider == "antigravity" && !t.session.is_empty()) {
            crate::agy_swarm::stores()
        } else {
            Vec::new()
        };
        if !agy_stores.is_empty() {
            for t in &mut tasks {
                if t.provider == "antigravity" && !t.session.is_empty() {
                    t.swarm = crate::agy_swarm::load_summary_in(&agy_stores, &t.session);
                }
            }
        }
        let swarm_active_by_id: HashMap<u32, bool> = tasks.iter()
            .filter_map(|t| t.swarm.as_ref().map(|s| (t.id, crate::agy_swarm::is_active(s))))
            .collect();
        let nodes: Vec<GraphNode<'_>> = tasks.iter().map(|t| GraphNode {
            id: t.id, parent: t.parent, state: &t.state,
            provider: &t.provider, session: &t.session, agents_open: t.agents_open,
            reattaching: t.reattaching, base_group: t.group,
        }).collect();
        let related = compute_running_via(&nodes, |n| {
            swarm_active_by_id.get(&n.id).copied().unwrap_or(false)
                || crate::discover::agy_has_active_work_in(&agy_stores, n.session)
        });
        for (t, via) in tasks.iter_mut().zip(related) { t.running_via = via; }
        let unfinished: HashSet<u32> = tasks.iter().filter(|t| t.state != "done").map(|t| t.id).collect();
        for t in &mut tasks { t.ready = !t.needs.iter().any(|n| unfinished.contains(n)); }
        if tasks.iter().any(|t| t.delegation.is_some()) {
            let auto_on = delegation::on_by_default(conn);
            let all: Vec<_> = tasks.iter().map(|t| (t.id, t.parent, if t.state == "interrupted" { "running".to_owned() } else { t.state.clone() })).collect();
            let children = delegation::children_index(&all);
            let marked: HashMap<u32, Option<u32>> = tasks.iter().map(|t| (t.id, t.delegated_under)).collect();
            for t in &mut tasks {
                if let Some(kept) = t.delegation.take().filter(|k| delegation::counts_with(k, auto_on)) {
                    let under: Vec<_> = delegation::descendants_from(&children, t.id).into_iter().filter(|(id, _, _)| marked.get(id).copied().flatten() == Some(t.id)).collect();
                    t.delegation = Some(delegation::shown(&kept, &under, limit));
                }
            }
        }
        Ok((Snapshot { version: 1, limit, deliver, deliver_target, occupied, tasks }, closed))
    }

    pub fn snapshot_readonly_with_trust(&self, trusted: bool) -> Result<Snapshot> {
        Ok(Self::snapshot_inner(&self.project, &self.state, &self.db, true, trusted)?.0)
    }

    /// Mark this board as open in a window for as long as the file is kept. The system lets go of it however the process ends.
    pub(crate) fn hold_window(&self) -> Result<File> {
        let file = open_lock(&self.state.join("window.lock"), true)?.context("No window lock")?;
        file.lock_shared()?;
        Ok(file)
    }

    /// Whether a window shows the project's board. It is asked of the lock alone, so a board this version cannot read has an answer too.
    pub(crate) fn window_open(project: &Path) -> Result<bool> {
        // One look at a time: two at once would each take the other's lock for a window.
        static LOOK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = LOOK.lock().unwrap_or_else(|e| e.into_inner());
        match open_lock(&project.join(".entomatica").join("window.lock"), false)?.map(|f| f.try_lock()) {
            Some(Err(TryLockError::Error(e))) => Err(e.into()),
            Some(Err(TryLockError::WouldBlock)) => Ok(true),
            Some(Ok(())) | None => Ok(false),
        }
    }

    /// Whether a program is at work on this board. An interrupted task keeps its slot until the user settles it, so slots do not tell.
    pub(crate) fn working(&self) -> Result<bool> {
        Ok(self.snapshot_readonly()?.tasks.iter().any(|t| match t.state.as_str() {
            "starting" | "running" => true,
            "interrupted" => pid_alive_verified(t.pid, None),
            _ => t.watches_agents(),
        }))
    }

    pub fn snapshot_readonly(&self) -> Result<Snapshot> {
        self.snapshot_readonly_with_trust(trusted_conn(&self.project, &self.db))
    }

    fn reconcile_agy_live_with_trust(&mut self, trusted: bool) -> Result<()> {
        if !trusted { return Ok(()); }
        type CandRow = (u32, u32, bool, String, String, String, Option<u32>, i64, Option<i64>, i64, Option<String>, Option<String>, Option<String>);
        let rows: Vec<CandRow> = query_vec(
            &self.db,
            "SELECT id, attempt, isolated, state, attention, session, pid, updated, began, created, \
                    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='pid.start'), \
                    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agy.read'), \
                    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='external.session') \
             FROM tasks \
             WHERE provider='antigravity' \
               AND state IN ('starting','running') \
               AND place <> 'panel' \
               AND NOT EXISTS (SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NULL)",
            [],
            |r| Ok((
                r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?,
                r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?,
            )),
        )?;
        if rows.is_empty() { return Ok(()); }
        let Some(cli_store) = crate::agy::store().filter(|p| p.is_dir()) else { return Ok(()) };
        let mut claimed = self.sessions()?;
        let now = crate::util::time::now_i64();
        let mut log_cache = HashMap::new();
        for (id, attempt, isolated, _state, attention, session, pid, updated, began, created, pid_start_raw, agy_read_raw, ext_raw) in rows {
            let ps = parse_pid_start(pid_start_raw.as_deref(), attempt, pid);
            if !pid_alive_verified(pid, ps) { continue; }
            let is_external = ext_raw.as_deref() == Some("1");
            let read_val = agy_read_raw.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
            let read_conv = read_val.as_ref().and_then(|v| v.get("conversation").and_then(Value::as_str)).filter(|s| !s.is_empty()).map(str::to_owned);
            let read_pos = read_val.as_ref().and_then(|v| v.get("position").and_then(Value::as_u64)).unwrap_or(0);
            let (conv, need_attach) = if !session.is_empty() {
                (session, false)
            } else if let Some(rc) = read_conv.as_deref().filter(|rc| !claimed.contains(*rc)) {
                (rc.to_owned(), true)
            } else if let Some(p) = pid {
                if !is_external && now.saturating_sub(updated) < 15 { continue; }
                let from = began.unwrap_or(created).saturating_sub(60);
                let Some(found) = crate::agy::conversation_for_pid(&cli_store, p, from, &mut log_cache) else { continue };
                if claimed.contains(&found) { continue; }
                (found, true)
            } else {
                continue;
            };
            let summary = crate::discover::agy_summary_state_for(&cli_store, &conv);
            let sub_active = crate::agy_swarm::load_summary(&cli_store, &conv).is_some_and(|s| crate::agy_swarm::is_active(&s))
                || crate::discover::agy_has_active_work_in(std::slice::from_ref(&cli_store), &conv);
            let tx_info = crate::discover::agy_transcript_status_of(&cli_store, &conv);
            let tx_len = crate::agy::transcript(&cli_store, &conv).and_then(|p| fs::metadata(p).ok()).map_or(0, |m| m.len());
            let start_pos = if read_conv.as_deref() == Some(conv.as_str()) { read_pos } else { 0 };
            let folder = if isolated {
                let wt = crate::session::folder(&self.project, id);
                if wt.is_dir() { wt } else { self.project.clone() }
            } else {
                self.project.clone()
            };
            let folder_str = folder.to_string_lossy();
            if attention != "idle" && attention != "asked" {
                if sub_active || summary.as_ref().is_some_and(|s| s.busy || s.waiting) { continue; }
                let quiet_ok = is_external || need_attach || now.saturating_sub(updated) >= 15;
                let tx_review = matches!(tx_info, Some((crate::discover::FoundStatus::Review, mt)) if now >= (mt as i64).saturating_add(5)) && quiet_ok;
                let summary_idle = summary.as_ref().is_some_and(|s| s.explicit_idle && !s.busy && !s.waiting)
                    && tx_info.is_some_and(|(_, mt)| now >= (mt as i64).saturating_add(15))
                    && quiet_ok
                    && !pid.is_some_and(|p| crate::agy::pid_has_open_conv_db(&cli_store, p, &conv));
                if !tx_review && !summary_idle { continue; }
                let (mut events, new_pos) = if start_pos > 0 && tx_len > start_pos && tx_len - start_pos <= 64 * 1024 {
                    match crate::agy::read_settled(&cli_store, &conv, start_pos, None, true, true) {
                        Some(r) => (r.events, r.position),
                        None => (Vec::new(), tx_len),
                    }
                } else if tx_len > start_pos {
                    match crate::agy::last_settled_event(&cli_store, &conv) {
                        Some((ev, len)) => (ev.into_iter().collect(), len),
                        None => (Vec::new(), tx_len),
                    }
                } else {
                    (Vec::new(), tx_len)
                };
                if !matches!(events.last(), Some(crate::agy::Event::Ended(_) | crate::agy::Event::Error(_))) {
                    events.push(crate::agy::Event::Ended(String::new()));
                }
                let told_items: Vec<_> = events.iter().map(|ev| crate::heard::report(ev, &folder_str)).collect();
                let reports: Vec<_> = told_items.iter().map(|(_, item)| item.hooked()).collect();
                let at = json!({ "conversation": &conv, "position": new_pos }).to_string();
                if self.polled(id, attempt, &reports, ("agy.read", &at), need_attach.then_some(conv.as_str()))? {
                    if need_attach { claimed.insert(conv.clone()); }
                    for (name, item) in &told_items {
                        let _ = crate::hooks::after_ingested(self, "antigravity", id, name, item);
                    }
                }
            } else if attention == "idle" {
                let Some(ref sum) = summary else { continue };
                if sum.killed || !(sum.busy || sum.waiting) || tx_len <= start_pos { continue; }
                if !is_external && !sum.last_user_input.is_some_and(|lui| now >= lui.saturating_add(3)) { continue; }
                let ev = if sum.waiting { crate::agy::Event::Waiting(String::new()) } else { crate::agy::Event::Prompt(String::new()) };
                let (name, item) = crate::heard::report(&ev, &folder_str);
                let reports = [item.hooked()];
                let at = json!({ "conversation": &conv, "position": tx_len }).to_string();
                if self.polled(id, attempt, &reports, ("agy.read", &at), need_attach.then_some(conv.as_str()))? {
                    if need_attach { claimed.insert(conv.clone()); }
                    let _ = crate::hooks::after_ingested(self, "antigravity", id, name, &item);
                }
            }
        }
        Ok(())
    }

    pub fn snapshot_with_trust(&mut self, trusted: bool) -> Result<Snapshot> {
        self.release_holds_with_trust(trusted)?;
        let _ = self.reconcile_agy_live_with_trust(trusted);
        // Probe locks read-only first so we never create task-*.lock files for live/queued tasks.
        let tx = self.db.transaction()?;
        let (mut snap, closed) = Self::snapshot_inner(&self.project, &self.state, &tx, true, trusted)?;
        tx.commit()?;
        if closed.is_empty() { return Ok(snap); }
        let state = self.state.clone();
        let settled_ids: HashSet<u32> = self.tx(|tx| {
            let mut done = HashSet::new();
            for id in closed { if settle(tx, &state, id)? { done.insert(id); } }
            Ok(done)
        })?;
        // Update openers' unread counts in memory for any settled delegated tasks instead of re-hydrating the full board.
        if !settled_ids.is_empty() {
            let openers: Vec<u32> = snap.tasks.iter().filter(|t| settled_ids.contains(&t.id)).filter_map(|t| t.opened_by).collect();
            for opener in openers { if let Some(t) = snap.tasks.iter_mut().find(|x| x.id == opener) { t.unread = t.unread.saturating_add(1); } }
        }
        Ok(snap)
    }
    pub fn snapshot(&mut self) -> Result<Snapshot> {
        let trusted = trusted_conn(&self.project, &self.db);
        self.snapshot_with_trust(trusted)
    }

    fn load_task_readonly(db: &Connection, project: &Path, state: &Path, id: u32, probe_fs: bool) -> Result<(Task, bool)> {
        let now = crate::util::time::now_i64();
        let mut t = load_tasks_bulk(db, Some(id))?.into_iter().next().context("Unknown task")?;
        let ps = parse_pid_start(fact(db, id, "pid.start")?.as_deref(), t.attempt, t.pid);
        let (_, dead) = finalize_task(project, state, &mut t, now, true, probe_fs, ps)?;
        let agy_stores = if t.provider == "antigravity" && !t.session.is_empty() {
            let stores = crate::agy_swarm::stores();
            t.swarm = crate::agy_swarm::load_summary_in(&stores, &t.session);
            Some(stores)
        } else {
            None
        };
        if t.group == "review" {
            let rows = load_graph_rows(db, state, now, None)?;
            let stores = agy_stores.unwrap_or_else(|| {
                if rows.iter().any(|r| r.3 == "antigravity" && !r.4.is_empty()) {
                    crate::agy_swarm::stores()
                } else {
                    Vec::new()
                }
            });
            let self_swarm_active = t.swarm.as_ref().is_some_and(crate::agy_swarm::is_active);
            let nodes: Vec<GraphNode<'_>> = rows.iter().map(|r| GraphNode {
                id: r.0, parent: r.1, state: &r.2,
                provider: &r.3, session: &r.4, agents_open: r.5,
                reattaching: r.6, base_group: r.7,
            }).collect();
            let related = compute_running_via(&nodes, |n| {
                (n.id == t.id && self_swarm_active)
                    || crate::discover::agy_has_active_work_in(&stores, n.session)
            });
            t.running_via = rows.iter().zip(related).find(|(r, _)| r.0 == t.id).and_then(|(_, via)| via);
        }
        if !t.needs.is_empty() {
            t.ready = !db.prepare(&format!("SELECT EXISTS(SELECT 1 FROM tasks WHERE state<>'done' AND id IN ({}))", placeholders(t.needs.len())))?.query_row(params_from_iter(t.needs.iter()), |r| r.get::<_, bool>(0))?;
        }
        if let Some(kept) = t.delegation.take().filter(|k| delegation::counts(db, k)) {
            t.delegation = Some(delegation::shown(&kept, &delegation::opened_under(db, t.id)?, capacity(db)?));
        }
        Ok((t, dead))
    }

    pub fn task_readonly(&self, id: u32) -> Result<Task> {
        let probe_fs = trusted_conn(&self.project, &self.db);
        Ok(Self::load_task_readonly(&self.db, &self.project, &self.state, id, probe_fs)?.0)
    }

    /// O(1) single-task load without snapshotting the board.
    pub fn task(&mut self, id: u32) -> Result<Task> {
        let (now, probe_fs) = (crate::util::time::now_i64(), trusted_conn(&self.project, &self.db));
        if exists(&self.db, "SELECT EXISTS(SELECT 1 FROM tickets WHERE task=?1 AND claimed IS NULL AND issued < ?2-?3) OR EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND attention='background' AND state IN ('starting','running'))", params![id, now, TICKET_LIFE])? {
            self.tx(|tx| { background::release(tx, Some(id), crate::util::time::now_i64(), probe_fs)?; return_unopened(tx) })?;
        }
        let load = |db: &mut Connection, project: &Path, state: &Path| -> Result<(Task, bool)> {
            let tx = db.transaction()?;
            let res = Self::load_task_readonly(&tx, project, state, id, probe_fs)?;
            tx.commit()?;
            Ok(res)
        };
        let (mut t, dead) = load(&mut self.db, &self.project, &self.state)?;
        if dead {
            let state = self.state.clone();
            if self.tx(|tx| settle(tx, &state, id))? { t = load(&mut self.db, &self.project, &self.state)?.0; }
        }
        Ok(t)
    }

    pub fn change(&mut self, id: u32, command: &str) -> Result<&'static str> {
        let state_dir = self.state.clone();
        self.tx(|tx| {
            let (old, attempt): (String, u32) = query_opt(tx, "SELECT state,attempt FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?.context("Unknown task")?;
            let unopened = pending_start(tx, id, attempt)?;
            let next = match (command, old.as_str()) {
                ("done", "review" | "queued" | "failed") => "done",
                ("done", "starting" | "running") => bail!("Task #{id} is in a session. Mark it done once the session has ended: stop it, or, if it was lost, confirm that it stopped with  entomatica resolve {id}"),
                ("finish", "queued" | "review" | "failed" | "done") => "done",
                ("requeue", "review" | "failed" | "done") => "queued",
                ("requeue", "starting") if unopened => "queued",
                ("resolve", "starting" | "running") => { ensure!(try_owner(&state_dir, id)?.is_some(), "Task still has a live owner. Use its terminal"); "review" }
                _ => bail!("Cannot {command} task #{id} while it is {old}"),
            };
            tx.execute("UPDATE tasks SET state=?1,updated=unixepoch(),pid=NULL,attention='',exit_code=CASE WHEN ?1='queued' THEN NULL ELSE exit_code END,stopped=CASE WHEN ?1='queued' THEN 0 ELSE stopped END WHERE id=?2", params![next, id])?;
            if next == "queued" { exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='exit.signal'", [id])?; }
            if command == "resolve" { lose_runs(tx, id)?; }
            if command == "requeue" && old == "starting" { carry_over(tx, id, attempt)?; }
            cleanup_ended(tx, id, None, true, next == "done")?;
            insert_event(tx, id, "state", next)?;
            if command == "resolve" { delegation::settled(tx, id, "lost its session, which the user confirmed has stopped (Review)")?; }
            Ok(next)
        })
    }

    fn delete_in_tx(tx: &Connection, id: u32) -> Result<()> {
        if let Ok(Some(board_id)) = query_opt(tx, "SELECT value FROM prefs WHERE key='board'", [], |r| r.get::<_, String>(0)) { crate::home::token_remove(&board_id, id, None); }
        if crate::util::sql::table_exists(tx, "done_index")? { let _ = crate::search_index::mark_deleted(tx, id, crate::util::time::now_i64()); }
        insert_event(tx, id, "deleted", "")?;
        let kept = tx.last_insert_rowid();
        exec_c(tx, "DELETE FROM events WHERE (task=?1 OR kind='deleted') AND id<?2", params![id, kept])?;
        for table in ["notes", "endpoints", "tickets", "turns", "facts", "runs"] { tx.execute(&format!("DELETE FROM {table} WHERE task=?1"), [id])?; }
        exec_c(tx, "UPDATE notes SET sender=NULL WHERE sender=?1", [id])?;
        exec_c(tx, "UPDATE tasks SET parent=NULL WHERE parent=?1", [id])?;
        for (other_id, raw_needs) in query_vec(tx, "SELECT id, needs FROM tasks WHERE needs<>'' AND instr(','||replace(needs,' ','')||',', ?1)>0", [format!(",{id},")], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))? {
            let kept_needs: Vec<u32> = numbers(&raw_needs).into_iter().filter(|&n| n != id).collect();
            exec_c(tx, "UPDATE tasks SET needs=?1 WHERE id=?2", params![listed(&kept_needs), other_id])?;
        }
        set_mark(tx, id)?;
        exec_c(tx, "DELETE FROM tasks WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn delete(&mut self, id: u32) -> Result<()> {
        self.tx(|tx| {
            let state: String = query_opt(tx, "SELECT state FROM tasks WHERE id=?1", [id], |r| r.get(0))?.context("Unknown task")?;
            ensure!(!matches!(state.as_str(), "starting" | "running"), "Task #{id} is in a session. Stop it first");
            Self::delete_in_tx(tx, id)
        })
    }

    /// Deletes `id` for the session of `caller`, which opened it under its delegation. Only a task
    /// nobody has worked in goes this way: it is queued, never held a conversation or a run, and no
    /// other task is below it or waits for it. What was removed stays on `caller`'s record.
    pub fn delete_opened(&mut self, caller: u32, id: u32) -> Result<()> {
        self.tx(|tx| {
            let (state, session, title): (String, String, String) = query_opt(tx, "SELECT state, session, title FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.context("Unknown task")?;
            let ran = !session.is_empty() || exists(tx, "SELECT EXISTS(SELECT 1 FROM runs WHERE task=?1)", [id])?;
            ensure!(state == "queued" && !ran, "Task #{id} {}. Under delegation only a queued task that has never run is deleted. Nothing was deleted",
                if ran { "has run".to_owned() } else { format!("is {state}") });
            ensure!(!exists(tx, "SELECT EXISTS(SELECT 1 FROM tasks WHERE parent=?1)", [id])?, "Task #{id} has a task below it. Delete that one first. Nothing was deleted");
            let waiting: Option<u32> = query_opt(tx, "SELECT id FROM tasks WHERE needs<>'' AND instr(','||replace(needs,' ','')||',', ?1)>0 LIMIT 1", [format!(",{id},")], |r| r.get(0))?;
            if let Some(other) = waiting { bail!("Task #{other} waits for #{id}, and would no longer wait. Delete #{other} first, or leave this to the user. Nothing was deleted"); }
            Self::delete_in_tx(tx, id)?;
            delegation::note_deleted(tx, caller, id, &title)
        })
    }

    /// Atomically deletes `id` only if it is still `done`, has no remaining child tasks, and
    /// (when `before` is provided) its `updated` timestamp is still `> 0 && <= before`.
    pub fn delete_if_done_leaf(&mut self, id: u32, before: Option<i64>) -> Result<()> {
        self.tx(|tx| {
            let (state, updated): (String, i64) = query_opt(tx, "SELECT state, updated FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?.context("Unknown task")?;
            ensure!(state == "done", "Task #{id} is no longer done (it is {state}). Nothing was removed");
            if let Some(cutoff) = before { ensure!(updated > 0 && updated <= cutoff, "Task #{id} was updated recently. Nothing was removed"); }
            ensure!(!exists(tx, "SELECT EXISTS(SELECT 1 FROM tasks WHERE parent=?1)", [id])?, "Task #{id} has a child task. Nothing was removed");
            Self::delete_in_tx(tx, id)
        })
    }

    fn waits(db: &Connection, id: u32) -> Result<Option<String>> {
        let needs = numbers(&query_opt(db, "SELECT needs FROM tasks WHERE id=?1", [id], |r| r.get::<_, String>(0))?.unwrap_or_default());
        if needs.is_empty() { return Ok(None); }
        let unfinished: HashSet<u32> = query_vec_dyn(db, &format!("SELECT id FROM tasks WHERE state<>'done' AND id IN ({})", placeholders(needs.len())), params_from_iter(needs.iter()), |r| r.get(0))?.into_iter().collect();
        let open: Vec<String> = needs.into_iter().filter(|n| unfinished.contains(n)).map(|n| format!("#{n}")).collect();
        Ok((!open.is_empty()).then(|| format!("Task #{id} waits for {}, which {} not done. Nothing was started", open.join(", "), if open.len() == 1 { "is" } else { "are" })))
    }

    fn claim_slot(&mut self, chosen: Option<u32>, panel_key: Option<&str>, delegation_holder: Option<u32>) -> Result<Claim> {
        let state_dir = self.state.clone();
        let from_session = std::env::var_os("ENTOMATICA_TASK").is_some();
        let (place_sql, miss_msg) = match panel_key {
            Some(_) => ("AND place='panel'", "No matching queued panel task. Nothing was started"),
            None => ("", "No matching queued task. Nothing was started"),
        };
        for retry in 0..=10 {
            let claimed = self.tx(|tx| {
                if panel_key.is_some() { return_unopened(tx)?; }
                let used: u32 = tx.query_row("SELECT count(*) FROM tasks WHERE state IN ('starting','running')", [], |r| r.get(0))?;
                ensure!(used < capacity(tx)?, "No free slot. Check running and interrupted tasks with entomatica list");
                if let Some(id) = chosen { if let Some(why) = Self::waits(tx, id)? { bail!("{why}"); } }
                let (id, isolated, attempt, parent): (u32, bool, u32, Option<u32>) = query_opt(
                    tx,
                    &format!("SELECT id,isolated,attempt+1,CASE WHEN EXISTS(SELECT 1 FROM tasks p WHERE p.id=tasks.parent AND p.isolated=1) THEN parent END FROM tasks WHERE state='queued' {place_sql} AND (?1 IS NULL OR id=?1) AND {READY} AND (?1 IS NOT NULL OR {NOT_WAITING}) ORDER BY id LIMIT 1"),
                    [chosen], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?.context(miss_msg)?;
                // Atomically enforce delegation `running` cap inside the same IMMEDIATE transaction.
                let holder_to_check = delegation_holder.or_else(|| {
                    from_session.then(|| fact(tx, id, "delegation.holder").ok().flatten().and_then(|s| s.trim().parse::<u32>().ok())).flatten()
                });
                if let Some(h) = holder_to_check {
                    delegation::may_run_tx(tx, h)?;
                }
                let Some(owner) = try_owner(&state_dir, id)? else { return Ok(None) };
                match panel_key {
                    Some(key) => reset_for_attempt(tx, id, attempt, "waiting for an editor", TicketReset::Issue(key))?,
                    None => reset_for_attempt(tx, id, attempt, "starting", TicketReset::Delete)?,
                }
                Ok(Some(Claim { id, isolated, attempt, parent, _owner: owner }))
            })?;
            if let Some(c) = claimed { return Ok(c); }
            ensure!(retry < 10, "Another terminal already owns this task");
            std::thread::sleep(Duration::from_millis(50));
        }
        unreachable!()
    }

    pub fn claim(&mut self, chosen: Option<u32>) -> Result<Claim> { self.claim_slot(chosen, None, None) }
    pub fn claim_with_delegation(&mut self, chosen: Option<u32>, holder: Option<u32>) -> Result<Claim> { self.claim_slot(chosen, None, holder) }
    pub fn issue(&mut self, chosen: Option<u32>, key: &str) -> Result<(u32, u32)> { let c = self.claim_slot(chosen, Some(key), None)?; Ok((c.id, c.attempt)) }

    pub fn running(&self, lease: &Claim, pid: u32, planned: bool) -> Result<()> {
        let start_time = crate::program::process_start(pid);
        with_tx(&self.db, |tx| {
            let prev: Option<String> = query_opt(tx, "SELECT state FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running')", params![lease.id, lease.attempt], |r| r.get(0))?;
            let Some(prev) = prev else { bail!("Session ownership changed during startup"); };
            ensure!(tx.execute("UPDATE tasks SET state='running',pid=?1,reports=(?4 AND provider IN ('claude','codex')),updated=unixepoch() WHERE id=?2 AND attempt=?3 AND state IN ('starting','running')", params![pid, lease.id, lease.attempt, planned])? == 1, "Session ownership changed during startup");
            exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='panel.detached'", [lease.id])?;
            if let Some(st) = start_time {
                set_fact(tx, lease.id, "pid.start", &json!({ "pid": pid, "attempt": lease.attempt, "start": st }).to_string())?;
            }
            if prev == "starting" { insert_event(tx, lease.id, "state", "running")?; }
            let (provider, account, place): (String, String, String) = tx.query_row("SELECT provider,account,place FROM tasks WHERE id=?1", [lease.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            if !provider.is_empty() && (planned || place == "panel") {
                if let Ok(dir) = crate::limits::of(&provider, &account) {
                    let sql = if prev == "running" {
                        "INSERT OR IGNORE INTO runs(task,attempt,provider,dir,started) VALUES (?1,?2,?3,?4,unixepoch())"
                    } else {
                        "INSERT OR REPLACE INTO runs(task,attempt,provider,dir,started) VALUES (?1,?2,?3,?4,unixepoch())"
                    };
                    tx.execute(sql, params![lease.id, lease.attempt, provider, dir])?;
                }
            }
            Ok(())
        })
    }

    /// Cleanly detaches a panel owner during editor window reload without marking the task failed.
    /// The board holds the task in its current active state for `RELOAD_GRACE_SECS` while waiting
    /// for the reloaded window to re-attach via `attach_panel`.
    pub fn detached(&self, lease: &Claim, busy: bool, why: &str) -> Result<()> {
        with_tx(&self.db, |tx| {
            ensure!(
                exec_c(tx, "UPDATE tasks SET pid=NULL,updated=unixepoch() WHERE id=?1 AND attempt=?2 AND state IN ('starting','running')", params![lease.id, lease.attempt])? == 1,
                "Session ownership changed during detach"
            );
            let at = crate::util::time::now_i64();
            set_fact(tx, lease.id, "panel.detached", &json!({ "attempt": lease.attempt, "at": at, "busy": busy }).to_string())?;
            exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='pid.start'", [lease.id])?;
            let msg = if why.trim().is_empty() { "Editor window reloading; waiting to re-attach" } else { why.trim() };
            insert_event(tx, lease.id, "detach", msg)?;
            Ok(())
        })
    }

    /// Re-attaches a panel owner to an existing task with a recorded session (after window reload
    /// or reactivation of an active tab) without issuing a new prompt or creating a worktree.
    pub fn attach_panel(&mut self, id: u32, provider: &str) -> Result<(Claim, bool)> {
        let state_dir = self.state.clone();
        self.tx(|tx| {
            let (isolated, state, cur_provider, place, attempt, session, parent): (bool, String, String, String, u32, String, Option<u32>) = query_opt(
                tx,
                "SELECT isolated,state,provider,place,attempt,session,CASE WHEN EXISTS(SELECT 1 FROM tasks p WHERE p.id=tasks.parent AND p.isolated=1) THEN parent END FROM tasks WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )?.context("Unknown task")?;
            ensure!(cur_provider == provider, "Task #{id} runs on {}, not {provider}", if cur_provider.is_empty() { "no provider" } else { cur_provider.as_str() });
            ensure!(place == "panel", "Task #{id} opens in {place}, not in a panel");
            ensure!(!session.trim().is_empty(), "Task #{id} has no conversation to re-attach to");
            ensure!(!pending_start(tx, id, attempt)?, "Task #{id} is waiting to start in the editor. Let it open before trying to re-attach");
            let owner = try_owner(&state_dir, id)?.context("Another process already owns this task")?;
            if matches!(state.as_str(), "starting" | "running") && attempt > 0 {
                exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key IN ('panel.detached','external.session')", [id])?;
                exec_c(tx, "INSERT OR REPLACE INTO tickets(task,attempt,key,claimed) VALUES (?1,?2,'',unixepoch())", params![id, attempt])?;
                exec_c(tx, "UPDATE tasks SET state='running',stopped=0,updated=unixepoch() WHERE id=?1", [id])?;
                insert_event(tx, id, "attach", "re-attached in panel")?;
                Ok((Claim { id, isolated, attempt, parent, _owner: owner }, true))
            } else {
                let next_attempt = attempt + 1;
                exec_c(
                    tx,
                    "UPDATE tasks SET state='running',attempt=?1,updated=unixepoch(),pid=NULL,exit_code=NULL,attention='working',line='',stopped=0,began=coalesce(began,unixepoch()),flag='',reports=0 WHERE id=?2",
                    params![next_attempt, id],
                )?;
                exec_c(tx, "DELETE FROM endpoints WHERE task=?1", [id])?;
                exec_c(tx, "INSERT OR REPLACE INTO tickets(task,attempt,key,claimed) VALUES (?1,?2,'',unixepoch())", params![id, next_attempt])?;
                exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key IN ('limit','background','panel.detached','external.session')", [id])?;
                unschedule(tx, id, "started")?;
                insert_event(tx, id, "state", "re-attached in panel")?;
                Ok((Claim { id, isolated, attempt: next_attempt, parent, _owner: owner }, false))
            }
        })
    }

    /// Atomically adopts or reactivates a running/discovered workspace session onto the board.
    pub fn adopt_session(&mut self, req: &AdoptRequest) -> Result<AdoptResult> {
        let provider = req.provider.trim();
        ensure!(matches!(provider, "claude" | "codex" | "grok" | "antigravity"), "Unknown provider {provider}");
        let session = req.session.trim();
        ensure!(
            !session.is_empty() && session.len() <= 128 && session.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')),
            "Invalid session id"
        );
        let place = req.place.trim();
        ensure!(PLACES.contains(&place), "Invalid place {place}");
        let status = req.status.trim();
        ensure!(matches!(status, "running" | "needs-input" | "review"), "Invalid status {status}");
        let (attention, default_line) = match status {
            "needs-input" => ("asked", match provider {
                "antigravity" if place == "panel" => "Waiting for you in Antigravity's panel",
                "antigravity" => "Waiting for you in Antigravity",
                "codex" => "Waiting for you in Codex",
                "grok" => "Waiting for you in Grok",
                _ => "Waiting for you in Claude",
            }),
            "review" => ("idle", ""),
            _ => ("working", match provider {
                "antigravity" if place == "panel" => "Working in Antigravity's panel",
                "antigravity" => "Working in Antigravity",
                "codex" => "Working in Codex",
                "grok" => "Working in Grok",
                _ => "Working in Claude",
            }),
        };
        let clean_title = req.title.as_deref()
            .map(|t| t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|t| !t.is_empty())
            .map(|t| cut(&t, 120));
        let account = req.account.as_deref().map(str::trim).unwrap_or_default().to_owned();
        let transcript = req.transcript.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let cwd = req.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let is_panel_owned = place == "panel" && matches!(provider, "antigravity" | "codex" | "grok");
        if provider == "antigravity" {
            let agy_stores = crate::agy_swarm::stores();
            let parent_id = crate::agy_swarm::coordinator_of(&agy_stores, session)
                .map(|link| link.coordinator_id)
                .or_else(|| crate::discover::agy_parent_of(&agy_stores, session));
            if let Some(coordinator_session) = parent_id {
                let coordinator_task = self.tx(|tx| {
                    query_opt(
                        tx,
                        "SELECT id FROM tasks WHERE session=?1 ORDER BY updated DESC, id DESC LIMIT 1",
                        [&coordinator_session],
                        |r| r.get(0),
                    )
                })?;
                return Ok(AdoptResult::FoldedWorker {
                    coordinator_session,
                    coordinator_task,
                });
            }
        }
        let pid_start = req.pid.and_then(crate::program::process_start);
        let state_dir = self.state.clone();
        // Match active lock-owned unattached tasks outside the SQLite write transaction so FS/proc
        // lookups never hold the write lock.
        let matched_live_id: Option<u32> = {
            type LiveRow = (u32, u32, String, Option<u32>, Option<i64>, i64, Option<String>, Option<String>);
            let live_rows: Vec<LiveRow> = query_vec(
                &self.db,
                "SELECT id, attempt, provider, pid, began, created, \
                        (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='pid.start'), \
                        (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agy.read') \
                 FROM tasks WHERE state IN ('starting','running') AND session=''",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )?;
            let cli_store = (provider == "antigravity").then(crate::agy::store).flatten().filter(|p| p.is_dir());
            let mut log_cache = HashMap::new();
            let mut found = None;
            for (id, attempt, row_provider, row_pid, began, created, ps_raw, agy_read_raw) in live_rows {
                if is_unowned_readonly(&state_dir, id)? { continue; }
                let row_ps = parse_pid_start(ps_raw.as_deref(), attempt, row_pid);
                if let (Some(rp), Some(lp)) = (req.pid, row_pid) {
                    if rp == lp
                        && pid_start.zip(row_ps).is_none_or(|(a, b)| a == b)
                        && pid_alive_verified(Some(lp), row_ps)
                    {
                        found = Some(id);
                        break;
                    }
                }
                if provider == "antigravity" && row_provider == "antigravity" {
                    let read_match = agy_read_raw.as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .and_then(|v| v.get("conversation").and_then(Value::as_str).map(|c| c == session))
                        .unwrap_or(false);
                    if read_match {
                        found = Some(id);
                        break;
                    }
                    if let (Some(lp), Some(store)) = (row_pid.filter(|_| pid_alive_verified(row_pid, row_ps)), cli_store.as_deref()) {
                        let from = began.unwrap_or(created).saturating_sub(60);
                        if crate::agy::conversation_for_pid(store, lp, from, &mut log_cache).as_deref() == Some(session) {
                            found = Some(id);
                            break;
                        }
                    }
                }
            }
            found
        };
        self.tx(|tx| {
            let existing: Option<(u32, String, String, String, u32, String)> = query_opt(
                tx,
                "SELECT id,state,provider,place,attempt,attention FROM tasks WHERE session=?1 ORDER BY updated DESC, id DESC LIMIT 1",
                [session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )?;
            if let Some((id, state, cur_provider, cur_place, attempt, cur_attention)) = existing {
                if cur_provider != provider || pending_start(tx, id, attempt)? {
                    return Ok(AdoptResult::Unchanged { id });
                }
                if let Some(t) = &clean_title {
                    if fact(tx, id, "untitled")?.is_some() {
                        exec_c(tx, "UPDATE tasks SET title=?1 WHERE id=?2", params![t, id])?;
                        exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='untitled'", [id])?;
                        insert_event(tx, id, "title", t)?;
                    }
                }
                if let Some(tp) = &transcript { set_fact(tx, id, "transcript.path", tp)?; }
                let owned_by_lock = try_owner(&state_dir, id)?.is_none();
                if matches!(state.as_str(), "starting" | "running") && owned_by_lock {
                    return Ok(AdoptResult::AlreadyLive { id });
                }
                let panel_target = cur_place == "panel" && matches!(cur_provider.as_str(), "antigravity" | "codex" | "grok");
                if panel_target {
                    if matches!(state.as_str(), "starting" | "running") || req.is_active() {
                        return Ok(AdoptResult::NeedsAttach { id, created: false });
                    }
                    return Ok(AdoptResult::Unchanged { id });
                }
                if matches!(state.as_str(), "starting" | "running") {
                    let next_line = if cur_attention != attention && !default_line.is_empty() { Some(default_line) } else { None };
                    exec_c(
                        tx,
                        "UPDATE tasks SET attention=?1,line=coalesce(?2,line),pid=coalesce(?3,pid),updated=unixepoch() WHERE id=?4",
                        params![attention, next_line, req.pid, id],
                    )?;
                    set_fact(tx, id, "external.session", "1")?;
                    if let (Some(pid), Some(st)) = (req.pid, pid_start) {
                        set_fact(tx, id, "pid.start", &json!({ "pid": pid, "attempt": attempt, "start": st }).to_string())?;
                    }
                    return Ok(AdoptResult::Updated { id });
                }
                if req.is_active() {
                    let next_attempt = attempt + 1;
                    exec_c(
                        tx,
                        "UPDATE tasks SET state='running',attempt=?1,pid=?2,exit_code=NULL,attention=?3,line=?4,stopped=0,began=coalesce(began,unixepoch()),flag='',updated=unixepoch() WHERE id=?5",
                        params![next_attempt, req.pid, attention, default_line, id],
                    )?;
                    set_fact(tx, id, "external.session", "1")?;
                    if let (Some(pid), Some(st)) = (req.pid, pid_start) {
                        set_fact(tx, id, "pid.start", &json!({ "pid": pid, "attempt": next_attempt, "start": st }).to_string())?;
                    }
                    insert_event(tx, id, "state", "reactivated active session")?;
                    return Ok(AdoptResult::Reactivated { id });
                }
                return Ok(AdoptResult::Unchanged { id });
            }
            if let Some(live_id) = matched_live_id {
                let still_live = exists(
                    tx,
                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND state IN ('starting','running') AND session='')",
                    [live_id],
                )?;
                if still_live && try_owner(&state_dir, live_id)?.is_none() {
                    return Ok(AdoptResult::AlreadyLive { id: live_id });
                }
            }
            let dismissed = query_opt(tx, "SELECT value FROM prefs WHERE key='dismissed'", [], |r| r.get::<_, String>(0))?
                .map(|raw| crate::discover::Tombstones::from_json_str(&raw))
                .unwrap_or_default();
            if dismissed.contains(session) { return Ok(AdoptResult::Dismissed); }
            let mut id = tx.query_row("SELECT coalesce(max(id),0) FROM tasks", [], |r| r.get::<_, u32>(0))?.max(mark(tx)?) + 1;
            while state_dir.join("worktrees").join(id.to_string()).symlink_metadata().is_ok() { id += 1; }
            let fallback_title = match provider {
                "antigravity" => "Active Antigravity session",
                "codex" => "Active Codex session",
                "grok" => "Active Grok session",
                _ => "Active Claude session",
            };
            let title = clean_title.as_deref().unwrap_or(fallback_title);
            exec_c(
                tx,
                "INSERT INTO tasks(id,title,isolated,state,attempt,pid,updated,prompt,provider,model,effort,account,permission,place,parent,session,attention,line,stopped,created,began,reports,flag,needs) VALUES (?1,?2,0,'running',1,?3,unixepoch(),'',?4,'','',?5,'',?6,NULL,?7,?8,?9,0,unixepoch(),unixepoch(),0,'','')",
                params![id, title, if is_panel_owned { None } else { req.pid }, provider, account, place, session, attention, default_line],
            )?;
            set_mark(tx, id)?;
            if clean_title.is_none() { set_fact(tx, id, "untitled", "1")?; }
            set_fact(tx, id, "discovered", "1")?;
            if let Some(tp) = &transcript { set_fact(tx, id, "transcript.path", tp)?; }
            if let Some(dir) = &cwd { set_fact(tx, id, "discovered.cwd", dir)?; }
            insert_event(tx, id, "added", title)?;
            if is_panel_owned {
                let at = crate::util::time::now_i64();
                set_fact(tx, id, "panel.detached", &json!({ "attempt": 1u32, "at": at, "busy": req.is_active() }).to_string())?;
                Ok(AdoptResult::NeedsAttach { id, created: true })
            } else {
                set_fact(tx, id, "external.session", "1")?;
                if let (Some(pid), Some(st)) = (req.pid, pid_start) {
                    set_fact(tx, id, "pid.start", &json!({ "pid": pid, "attempt": 1u32, "start": st }).to_string())?;
                }
                Ok(AdoptResult::Adopted { id })
            }
        })
    }

    pub fn ended(&self, lease: &Claim, code: Option<i32>, said: Option<&str>) -> Result<()> {
        self.ended_with_signal(lease, code, None, said)
    }

    pub fn ended_with_signal(&self, lease: &Claim, code: Option<i32>, signal: Option<&str>, said: Option<&str>) -> Result<()> {
        let sig = signal.map(str::trim).filter(|s| !s.is_empty());
        with_tx(&self.db, |tx| {
            let held = exists(tx, "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND attempt=?2 AND attention='background' AND state IN ('starting','running'))", params![lease.id, lease.attempt])?;
            ensure!(tx.execute("UPDATE tasks SET state=CASE WHEN ?1=0 OR stopped=1 THEN 'review' ELSE 'failed' END,pid=NULL,exit_code=?1,attention='',updated=unixepoch() WHERE id=?2 AND attempt=?3 AND state IN ('starting','running')", params![code, lease.id, lease.attempt])? == 1, "Session ownership changed during exit");
            cleanup_ended(tx, lease.id, Some(lease.attempt), false, false)?;
            if held { insert_event(tx, lease.id, "background", "ended: its session ended")?; }
            let (state, stopped): (String, bool) = tx.query_row("SELECT state,stopped FROM tasks WHERE id=?1", [lease.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            if state == "failed" && code.is_none() {
                if let Some(s) = sig {
                    set_fact(tx, lease.id, "exit.signal", &json!({ "attempt": lease.attempt, "signal": s }).to_string())?;
                } else {
                    exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='exit.signal'", [lease.id])?;
                }
            } else {
                exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='exit.signal'", [lease.id])?;
            }
            let text = said.map(str::to_owned).unwrap_or_else(|| match (code, sig) {
                (Some(n), _) => format!("exit {n}"),
                (None, Some(s)) => format!("killed by {s}"),
                (None, None) => "no exit code".into(),
            });
            insert_event(tx, lease.id, "exit", &text)?;
            let how = match (state.as_str(), stopped) { (_, true) => "was stopped, and its session ended (Review)".into(), ("review", false) => "ended its session (Review)".into(), _ => format!("failed: its session ended with {text} (Failed)") };
            delegation::settled(tx, lease.id, &how)
        })
    }

    pub fn ask_stop(&mut self, id: u32) -> Result<&'static str> {
        crate::home::require(self)?;
        let state_dir = self.state.clone();
        let my_pid = std::process::id();
        self.tx(|tx| {
            type StopRow = (String, u32, bool, bool, bool, String, String, Option<u32>, Option<String>, Option<String>);
            let (state, attempt, unopened, opened, held, provider, place, pid, listens, pid_start_raw): StopRow = query_opt(tx,
                "SELECT state,attempt,EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NULL),EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NOT NULL),EXISTS(SELECT 1 FROM endpoints e WHERE e.task=tasks.id AND e.attempt=tasks.attempt),provider,place,pid,(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='stop.listens'),(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='pid.start') FROM tasks WHERE id=?1",
                [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)))?.context("Unknown task")?;
            ensure!(matches!(state.as_str(), "starting" | "running"), "Task #{id} has no session. It is {state}");
            ensure!(!unopened, "Task #{id} is waiting for an editor to open it. It returns to Queued by itself after two minutes, or now with  entomatica requeue {id}");
            let att_s = attempt.to_string();
            let owner: &'static str = match listens.as_deref().and_then(|v| v.split_once(' ')) {
                Some((at, k @ ("terminal" | "claude" | "antigravity" | "codex" | "grok"))) if at == att_s => match k { "terminal" => "terminal", "claude" => "claude", "antigravity" => "antigravity", "codex" => "codex", _ => "grok" },
                _ if opened && provider == "antigravity" => "antigravity",
                _ => "",
            };
            if try_owner(&state_dir, id)?.is_some() {
                if place != "panel" {
                    let rec_start = parse_pid_start(pid_start_raw.as_deref(), attempt, pid);
                    if let Some(p) = pid.filter(|&p| p > 0 && p != my_pid && pid_alive_verified(Some(p), rec_start)) { crate::finish::kill_pid_tree(p); }
                }
                lose_runs(tx, id)?;
                exec_c(tx, "UPDATE tasks SET state='review',pid=NULL,attention='',stopped=1,updated=unixepoch() WHERE id=?1", [id])?;
                cleanup_ended(tx, id, None, true, false)?;
                insert_event(tx, id, "stop", "stopped unowned session and moved to Review")?;
                delegation::settled(tx, id, "was stopped after its watcher ended (Review)")?;
                return Ok("settled");
            }
            let asked = match owner { "antigravity" => "asked of the editor window", "codex" => "asked of the process that runs its conversation in Codex's panel", "grok" => "asked of the process that runs its conversation in Grok's panel", "claude" => "asked of the process that runs its conversation in Claude Code's panel", _ => "asked of the command that runs it in its terminal" };
            ensure!(!held, "Task #{id} is held by a session holder, which is stopped through its pipe. Try  entomatica stop {id}  again");
            ensure!(!owner.is_empty(), "Task #{id} cannot take a stop from the board: it is still starting, or it was started by an earlier version of entomatica. Try again in a moment, or type and stop it in its own terminal");
            exec_c(tx, "UPDATE tasks SET stopped=1,updated=unixepoch() WHERE id=?1 AND attempt=?2", params![id, attempt])?;
            insert_event(tx, id, "stop", asked)?;
            Ok(owner)
        })
    }

    pub fn own_conversation(&mut self, id: u32, attempt: u32, conversation: &str) -> Result<bool> {
        self.tx(|tx| {
            // Restored tabs can report in any order. Only bind an empty card or confirm its original session.
            if exists(tx, "SELECT EXISTS(SELECT 1 FROM tasks WHERE id<>?1 AND session=?2)", params![id, conversation])?
                || tx.execute("UPDATE tasks SET session=?1,updated=unixepoch() WHERE id=?2 AND attempt=?3 AND state IN ('starting','running') AND (session='' OR session=?1)", params![conversation, id, attempt])? != 1 { return Ok(false); }
            insert_event(tx, id, "conversation", conversation)?;
            Ok(true)
        })
    }
    pub fn endpoint(&self, id: u32) -> Result<Endpoint> {
        let state: String = query_opt(&self.db, "SELECT state FROM tasks WHERE id=?1", [id], |r| r.get(0))?.context("Unknown task")?;
        ensure!(matches!(state.as_str(), "starting" | "running"), "Task #{id} has no session. It is {state}");
        let (name, stored_token, attempt): (String, String, u32) = query_opt(&self.db, "SELECT e.name,e.token,e.attempt FROM endpoints e JOIN tasks t ON t.id=e.task AND t.attempt=e.attempt WHERE e.task=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .with_context(|| format!("Task #{id} runs in its own terminal. Type and stop it there"))?;
        let token = if stored_token.is_empty() {
            let board_id = self.pref("board")?.context("This board has no identity for session key lookup")?;
            crate::home::token_get(&board_id, id, attempt)?.with_context(|| format!("Session key for task #{id} is missing from this user's Entomatica folder"))?
        } else { stored_token };
        Ok(Endpoint { name, token })
    }
    pub fn activity_window(&self, id: u32, width: i64, buckets: i64) -> Result<(Vec<(i64, bool)>, bool)> {
        let mut q = self.db.prepare("SELECT at,(kind='error' OR (kind='state' AND data='failed')) FROM events WHERE task=?1 ORDER BY id DESC")?;
        let mut rows = q.query([id])?;
        let (mut pts, mut older, mut from, w, b) = (Vec::new(), false, None::<i64>, width.max(1), buckets.max(1));
        while let Some(row) = rows.next()? {
            let (at, err): (i64, bool) = (row.get(0)?, row.get(1)?);
            let start = *from.get_or_insert_with(|| at.div_euclid(w).saturating_sub(b - 1).saturating_mul(w));
            if at < start { older = true; break; }
            pts.push((at, err));
        }
        Ok((pts, older))
    }
    pub fn children(&self, parent: u32) -> Result<Vec<Child>> {
        let now = crate::util::time::now_i64();
        let rows = load_graph_rows(&self.db, &self.state, now, Some(parent))?;
        let eff_group: HashMap<_, _> = rows.into_iter().map(|r| (r.0, (r.2, r.7))).collect();
        let raw = query_vec(&self.db, "SELECT id,parent,title,state,line FROM tasks WHERE parent=?1 ORDER BY id", [parent],
            |r| Ok((r.get::<_, u32>(0)?, r.get::<_, Option<u32>>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)))?;
        let kids = raw.into_iter().map(|(id, parent, title, fallback_state, line)| {
            let (state, grp) = eff_group.get(&id).cloned().unwrap_or((fallback_state, "queued"));
            Child { id, parent, title, state, group: grp, line }
        }).collect();
        Ok(kids)
    }
    pub fn billing_at_start(&self, id: u32, line: &str) -> Result<()> {
        with_tx(&self.db, |tx| {
            insert_event(tx, id, "billing", line)?;
            tx.execute("INSERT INTO facts(task,key,value) VALUES (?1,'limit',json_object('text',?2,'at',unixepoch(),'kind','billing')) ON CONFLICT(task,key) DO UPDATE SET value=excluded.value", params![id, line])?;
            tx.execute("UPDATE tasks SET flag='billing' WHERE id=?1", [id])?;
            Ok(())
        })
    }
    pub fn polled(&mut self, id: u32, attempt: u32, reports: &[Hooked], position: (&str, &str), attach: Option<&str>) -> Result<bool> {
        self.tx(|tx| {
            if !exists(tx, "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running'))", params![id, attempt])? { return Ok(false); }
            if let Some(conv) = attach {
                if exists(tx, "SELECT EXISTS(SELECT 1 FROM tasks WHERE id<>?1 AND session=?2)", params![id, conv])? { return Ok(false); }
                tx.execute("UPDATE tasks SET session=?1 WHERE id=?2", params![conv, id])?;
            }
            for h in reports { if !take(tx, id, attempt, h)? { return Ok(false); } }
            set_fact(tx, id, position.0, position.1)?;
            tx.execute("UPDATE tasks SET reports=1,began=coalesce(began,unixepoch()) WHERE id=?1", [id])?;
            Ok(true)
        })
    }
    pub fn stepped(&mut self, id: u32, attempt: u32, step: &Step) -> Result<bool> {
        self.tx(|tx| {
            if !exists(tx, "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running'))", params![id, attempt])? { return Ok(false); }
            add_step(tx, id, step)?;
            Ok(true)
        })
    }
    pub fn helped(&mut self, id: u32, before: &str, title: Option<&str>, say: impl FnOnce(Option<bool>) -> (String, String)) -> Result<Option<bool>> {
        self.tx(|tx| {
            let current: String = query_opt(tx, "SELECT title FROM tasks WHERE id=?1", [id], |r| r.get(0))?.context("Unknown task")?;
            let taken = title.map(|_| current == before);
            if let (Some(true), Some(t)) = (taken, title) {
                tx.execute("UPDATE tasks SET title=?1 WHERE id=?2", params![t, id])?;
                tx.execute("DELETE FROM facts WHERE task=?1 AND key='untitled'", [id])?;
            }
            let (data, text) = say(taken);
            insert_event(tx, id, "helper", &data)?;
            add_step(tx, id, &Step { text, fold: None })?;
            Ok(taken)
        })
    }

    pub fn detail(&self, id: u32, whole: bool) -> Result<Value> {
        Ok(self.detail_with_facts(id, whole)?.0)
    }

    pub(crate) fn detail_with_facts(&self, id: u32, whole: bool) -> Result<(Value, HashMap<String, String>)> {
        let facts: HashMap<String, String> = query_vec(&self.db, "SELECT key,value FROM facts WHERE task=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
        let get_json = |k: &str| facts.get(k).and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or(Value::Null);
        let mut activity = get_json("activity");
        if let Some(m) = activity.as_object_mut() { m.remove("last"); }
        let mut turns = self.turns(id, if whole { 200 } else { BRIEF_TURNS })?;
        if !whole { for t in &mut turns { t.prompt = cut(&t.prompt, BRIEF_TEXT); t.reply = cut(&t.reply, BRIEF_TEXT); } }
        let steps: Vec<Value> = facts.get("timeline").and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
        let skip = steps.len().saturating_sub(if whole { MOST_STEPS } else { BRIEF_STEPS });
        let timeline: Vec<Value> = steps[skip..].iter().map(|s| json!({"at": s["at"], "time": crate::util::time::local_hhmm(s["at"].as_i64().unwrap_or(0)), "text": s["text"], "n": s["n"]})).collect();
        let mut carried = get_json("continue");
        if let Some(m) = carried.as_object_mut() { m.remove("prompt"); }
        let val = json!({
            "id": id, "turns": turns, "activity": activity, "todos": get_json("todos"), "limit": get_json("limit"),
            "checks": get_json("checks"), "results": get_json("checks.results"), "finish": get_json("finish"),
            "delivery_count": get_json("delivery.count"), "continued": carried, "handoff": facts.get("handoff").cloned(),
            "ran": get_json("model"), "timeline": timeline, "context": get_json("context"), "vault": get_json("vault"),
            "transcript": get_json("transcript.cursor"), "review": get_json("review"), "issue": get_json("issue"),
        });
        Ok((val, facts))
    }

    pub fn search(&self, words: &[String], most: u32) -> Result<Vec<Value>> {
        ensure!(!words.is_empty(), "Name something to search for");
        let capped = most.clamp(1, 500);
        let mut sql = String::from("SELECT t.id,t.title,t.state,t.updated,t.prompt,t.line FROM tasks t WHERE 1=1");
        for i in 1..=words.len() {
            sql.push_str(&format!(" AND (t.title LIKE ?{i} ESCAPE '\\' OR t.prompt LIKE ?{i} ESCAPE '\\' OR t.line LIKE ?{i} ESCAPE '\\' OR EXISTS(SELECT 1 FROM turns u WHERE u.task=t.id AND (u.prompt LIKE ?{i} ESCAPE '\\' OR u.reply LIKE ?{i} ESCAPE '\\')))"));
        }
        sql.push_str(&format!(" ORDER BY t.updated DESC, t.id DESC LIMIT ?{}", words.len() + 1));
        let pats: Vec<String> = words.iter().map(|w| format!("%{}%", w.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))).collect();
        let mut params_vec: Vec<rusqlite::types::Value> = pats.iter().cloned().map(rusqlite::types::Value::Text).collect();
        params_vec.push(rusqlite::types::Value::Integer(i64::from(capped)));
        let rows: Vec<(u32, String, String, i64, String, String)> = query_vec_dyn(&self.db, &sql, params_from_iter(params_vec.iter()), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
        let (first, first_pat) = (words[0].to_lowercase(), &pats[0]);
        let find_line = |s: &str| s.lines().find(|l| l.to_lowercase().contains(&first)).map(|l| l.trim().to_owned());
        let mut matches_by_idx: Vec<Option<String>> = Vec::with_capacity(rows.len());
        let mut need_turn: Vec<u32> = Vec::new();
        for (id, title, _, _, prompt, line) in &rows {
            let found = find_line(title).or_else(|| find_line(prompt)).or_else(|| find_line(line));
            if found.is_none() { need_turn.push(*id); }
            matches_by_idx.push(found);
        }
        let mut turn_hits: HashMap<u32, String> = HashMap::new();
        for ch in need_turn.chunks(500) {
            let args: Vec<rusqlite::types::Value> = ch.iter().map(|&id| rusqlite::types::Value::Integer(i64::from(id))).chain([rusqlite::types::Value::Text(first_pat.clone())]).collect();
            let tsql = format!("SELECT task,prompt,reply FROM (SELECT task,prompt,reply,ROW_NUMBER() OVER (PARTITION BY task ORDER BY id DESC) AS rn FROM turns WHERE task IN ({}) AND (prompt LIKE ?{p} ESCAPE '\\' OR reply LIKE ?{p} ESCAPE '\\')) WHERE rn=1", placeholders(ch.len()), p = ch.len() + 1);
            for (tid, tp, tr) in query_vec_dyn(&self.db, &tsql, params_from_iter(args), |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
                if let Some(m) = find_line(&tp).or_else(|| find_line(&tr)) { turn_hits.insert(tid, m); }
            }
        }
        Ok(rows.into_iter().zip(matches_by_idx).map(|((id, title, state, updated, _, _), found)| {
            json!({"id": id, "title": title, "state": state, "updated": updated, "match": cut(found.or_else(|| turn_hits.remove(&id)).as_deref().unwrap_or_default(), 200)})
        }).collect())
    }

    pub fn prompt_once(&mut self, id: u32, attempt: u32) -> Result<Option<String>> {
        self.tx(|tx| {
            let Some(own) = query_opt(tx, "SELECT prompt FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running') AND NOT EXISTS(SELECT 1 FROM events WHERE task=?1 AND kind='prompt' AND data=?3)", params![id, attempt, attempt.to_string()], |r| r.get::<_, String>(0))? else { return Ok(None) };
            let prompt = opening(tx, id, attempt, &own)?;
            if prompt.trim().is_empty() { return Ok(None); }
            insert_event(tx, id, "prompt", &attempt.to_string())?;
            Ok(Some(prompt))
        })
    }

    pub fn unspoken(&self, id: u32) -> Result<bool> {
        let mut stmt = self.db.prepare_cached(
            "SELECT json_extract(data,'$.event'), json_extract(data,'$.source') FROM events WHERE task=?1 AND kind='hook' AND json_valid(data) ORDER BY id DESC",
        )?;
        let mut rows = stmt.query([id])?;
        while let Some(r) = rows.next()? {
            let ev: Option<String> = r.get(0)?;
            if ev.as_deref() != Some("SessionStart") { return Ok(false); }
            let src: Option<String> = r.get(1)?;
            if matches!(src.as_deref(), Some("startup" | "clear")) { return Ok(true); }
        }
        Ok(false)
    }

    pub fn forget_unbegun(&mut self, id: u32, session: &str) -> Result<bool> {
        self.tx(|tx| {
            let Some(att) = query_opt(tx, "UPDATE tasks SET session='' WHERE id=?1 AND session=?2 AND (state='queued' OR (state='starting' AND EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.claimed IS NULL))) RETURNING attempt", params![id, session], |r| r.get::<_, u32>(0))? else { return Ok(false) };
            carry_over(tx, id, att)?;
            insert_event(tx, id, "conversation", &format!("{session} closed before its first prompt and was never saved. The next start opens a new one"))?;
            Ok(true)
        })
    }

    pub fn twins(&self, id: u32, prompt: &str, since: i64) -> Result<bool> {
        let norm = prompt.trim().replace("\r\n", "\n");
        Ok(query_vec(&self.db, "SELECT prompt FROM tasks WHERE id<>?1 AND provider='antigravity' AND session='' AND (state IN ('starting','running') OR updated>=?2)", params![id, since], |r| r.get::<_, String>(0))?
            .iter().any(|o| o.trim().replace("\r\n", "\n") == norm))
    }

    pub fn take(&mut self, id: u32, key: &str) -> Result<Claim> {
        let state_dir = self.state.clone();
        self.tx(|tx| {
            let (isolated, attempt, parent): (bool, u32, Option<u32>) = query_opt(tx, "SELECT t.isolated,t.attempt,CASE WHEN EXISTS(SELECT 1 FROM tasks p WHERE p.id=t.parent AND p.isolated=1) THEN t.parent END FROM tickets k JOIN tasks t ON t.id=k.task AND t.attempt=k.attempt WHERE k.task=?1 AND k.key=?2 AND k.claimed IS NULL AND t.state='starting'", params![id, key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.context("That start is no longer waiting")?;
            let owner = try_owner(&state_dir, id)?.context("Another process already owns this task")?;
            tx.execute("UPDATE tickets SET claimed=unixepoch() WHERE task=?1", [id])?;
            Ok(Claim { id, isolated, attempt, parent, _owner: owner })
        })
    }

    pub fn adopt_resumed(&mut self, provider: &str, session: &str) -> Result<Option<Claim>> {
        let session = session.trim();
        if session.is_empty() { return Ok(None); }
        let state_dir = self.state.clone();
        self.tx(|tx| {
            return_unopened(tx)?;
            for id in query_vec(tx, "SELECT id FROM tasks WHERE provider=?1 AND session=?2 AND state IN ('starting','running')", params![provider, session], |r| r.get::<_, u32>(0))? {
                settle(tx, &state_dir, id)?;
            }
            let Some((id, isolated, attempt, parent)) = query_opt(tx, "SELECT id,isolated,attempt+1,CASE WHEN EXISTS(SELECT 1 FROM tasks p WHERE p.id=tasks.parent AND p.isolated=1) THEN parent END FROM tasks WHERE provider=?1 AND session=?2 AND state IN ('queued','review','failed','done') ORDER BY updated DESC, id DESC LIMIT 1", params![provider, session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))? else { return Ok(None) };
            let Some(owner) = try_owner(&state_dir, id)? else { return Ok(None) };
            reset_for_attempt(tx, id, attempt, "resumed in panel", TicketReset::ClaimedEmpty)?;
            Ok(Some(Claim { id, isolated, attempt, parent, _owner: owner }))
        })
    }

    pub fn known(&self, id: u32) -> Result<()> { ensure!(exists(&self.db, "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)", [id])?, "Unknown task"); Ok(()) }
    /// One message reached its task some other way than by being read.
    pub fn note_delivered(&self, note: i64) -> Result<()> { self.db.execute("UPDATE notes SET seen=1 WHERE id=?1", [note])?; Ok(()) }

    #[allow(clippy::type_complexity)]
    pub fn receive(&mut self, id: u32, receipts: bool) -> Result<Vec<(i64, Option<u32>, i64, String)>> {
        self.tx(|tx| {
            let notes: Vec<(i64, Option<u32>, i64, String)> = query_vec(tx, "SELECT id,sender,at,body FROM notes WHERE task=?1 AND seen=0 ORDER BY id", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            tx.execute("UPDATE notes SET seen=1 WHERE task=?1 AND seen=0", [id])?;
            if receipts {
                let title = query_opt(tx, "SELECT title FROM tasks WHERE id=?1", [id], |r| r.get::<_, String>(0))?.unwrap_or_default();
                for (_, sender, _, body) in &notes {
                    let Some(sender) = sender.filter(|&s| s != id) else { continue };
                    if body.starts_with(RECEIPT) || body.starts_with(delegation::SETTLED) { continue; }
                    tx.execute("INSERT INTO notes(task,sender,body) SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
                        params![sender, id, format!("{RECEIPT}task #{id} ({title}) read your message \"{}\"", cut(crate::util::text::first_line(body), 80))])?;
                }
            }
            Ok(notes)
        })
    }
}

// --- Hook report ingestion ---

fn inner_asks(tx: &Connection, id: u32, attempt: u32, h: &Hooked, before: (&str, &str), told: (Option<&str>, Option<&str>)) -> Result<Option<(String, String)>> {
    const KEY: &str = "asks.inner";
    let kept = fact_json::<Value>(tx, id, KEY)?.filter(|k| k["attempt"].as_u64() == Some(u64::from(attempt))).unwrap_or_default();
    let mut waiting = kept["waiting"].as_array().cloned().unwrap_or_default();
    let (mut was, mut said, now, mut over) = (kept["was"].as_str().unwrap_or_default().to_owned(), kept["line"].as_str().unwrap_or_default().to_owned(), crate::util::time::now_i64(), false);
    if let (Some(who), Some(call)) = (h.who, &h.asks) {
        if before.0 != "asked" || waiting.is_empty() { (was, said) = (if before.0.is_empty() { "working" } else { before.0 }.to_owned(), before.1.to_owned()); }
        waiting.push(json!({"agent": who, "call": call, "at": now}));
    } else if waiting.is_empty() {
        return Ok(None);
    } else if let Some(who) = h.who {
        let (began, ran) = (h.ran.map(|r| now - (r + 999) / 1000), h.tool.as_ref().map(|(_, c)| c.as_str()));
        waiting.retain(|ask| {
            let later = began.is_some_and(|b| b > ask["at"].as_i64().unwrap_or(0));
            ask["agent"].as_str() != Some(who) || !(h.agents < 0 || ran.is_some() && (ask["call"].as_str() == ran || later))
        });
        over = waiting.is_empty();
    } else if let (Some(_), Some(att)) = (h.turn, told.0) {
        (was, said) = (att.to_owned(), told.1.unwrap_or(before.1).to_owned());
    }
    if over {
        tx.execute("DELETE FROM facts WHERE task=?1 AND key=?2", params![id, KEY])?;
        return Ok((before.0 == "asked" && was != "asked").then_some((was, said)));
    }
    set_fact(tx, id, KEY, &json!({"attempt": attempt, "waiting": waiting, "was": was, "line": said}).to_string())?;
    Ok(None)
}

fn take(tx: &Connection, id: u32, attempt: u32, h: &Hooked) -> Result<bool> {
    let short = h.line.map(|l| l.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().chars().take(200).collect::<String>());
    let Some((before, cur_flag, before_line)) = query_opt(tx, "SELECT attention,flag,line FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running')", params![id, attempt], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? else { return Ok(false) };

    let (mut attention, mut line, mut hold) = (h.attention, short.clone(), None);
    if let (true, Some("idle"), Some(left)) = (h.stop, h.attention, h.background.as_ref()) {
        let mut agents = fact_json::<Value>(tx, id, "agents.open")?.filter(|s| s["attempt"].as_u64() == Some(u64::from(attempt))).unwrap_or_default();
        if left.no_agents && agents["open"].as_i64().unwrap_or(0) > 0 { agents["open"] = 0.into(); set_fact(tx, id, "agents.open", &agents.to_string())?; }
        let ids: Vec<&str> = agents["ids"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let (cmds, now) = (background::holding(left, &ids), crate::util::time::now_i64());
        let open = background::live(&agents, now);
        if !cmds.is_empty() || open > 0 {
            line = Some(background::words(cmds.len(), open));
            hold = Some(json!({"attempt": attempt, "since": now, "commands": cmds, "dir": left.outputs, "line": short, "agents": open}));
            attention = Some("background");
        }
    }
    let answered = inner_asks(tx, id, attempt, h, (&before, &before_line), (attention, line.as_deref()))?;
    if let Some((was, said)) = &answered { (attention, line) = (Some(was.as_str()), Some(said.clone())); }
    let changed = attention.is_some_and(|a| a != before);
    if h.reopened && attention.is_none() && before.is_empty() { attention = Some("idle"); }
    exec_c(tx, "UPDATE tasks SET attention=coalesce(?1,attention),line=coalesce(?2,line),session=CASE WHEN coalesce(?3,'')='' THEN session ELSE ?3 END,updated=unixepoch(),began=coalesce(began,unixepoch()),turned=CASE WHEN ?5 THEN unixepoch() ELSE turned END WHERE id=?4", params![attention, line, h.session, id, changed])?;
    if changed { insert_event(tx, id, "attention", attention.unwrap_or_default())?; }
    match (&hold, h.turn) {
        (Some(kept), _) => { set_fact(tx, id, "background", &kept.to_string())?; insert_event(tx, id, "background", &format!("held: {}", line.as_deref().unwrap_or_default()))?; }
        (None, Some(over)) if exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='background'", [id])? == 1 && before == "background" => {
            let why = match (over, h.stop) { (true, true) => "its next Stop left nothing running", (true, false) => "its turn stopped on an error or was interrupted", (false, _) if h.prompt.is_some() => "a new turn began", _ => "the session went on working" };
            insert_event(tx, id, "background", &format!("ended: {why}"))?;
        }
        _ => {}
    }
    let settled = match (changed, attention) { (true, Some("asked")) => Some("is asking a question and waits for an answer (Needs input)"), (true, Some("idle")) => Some("ended its turn and waits (Review)"), _ => None };
    if !h.note.is_empty() { insert_event(tx, id, "hook", &h.note)?; }
    if let Some(p) = h.prompt.map(str::trim).filter(|p| !p.is_empty()) { exec_c(tx, "INSERT INTO turns(task,attempt,prompt) VALUES (?1,?2,?3)", params![id, attempt, cut(p, TURN_TEXT)])?; }
    if let Some(r) = h.reply.map(str::trim).filter(|r| !r.is_empty()) {
        match query_opt(tx, "SELECT id FROM turns WHERE task=?1 AND attempt=?2 AND replied IS NULL ORDER BY id DESC LIMIT 1", params![id, attempt], |row| row.get::<_, i64>(0))? {
            Some(turn) => exec_c(tx, "UPDATE turns SET reply=?1,replied=unixepoch() WHERE id=?2", params![cut(r, TURN_TEXT), turn])?,
            None => exec_c(tx, "INSERT INTO turns(task,attempt,prompt,reply,replied) VALUES (?1,?2,'',?3,unixepoch())", params![id, attempt, cut(r, TURN_TEXT)])?,
        };
    }
    if let Some(how) = settled { delegation::settled(tx, id, how)?; }
    if let Some(todos) = &h.todos { set_fact(tx, id, "todos", &todos.to_string())?; }
    if let Some(step) = &h.step { add_step(tx, id, step)?; }
    if let Some(title) = h.title.as_deref() {
        let (cur, provider, unnamed): (String, String, bool) = tx.prepare_cached("SELECT title,provider,EXISTS(SELECT 1 FROM facts f WHERE f.task=tasks.id AND f.key='untitled') FROM tasks WHERE id=?1")?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        if unnamed && cur != title {
            exec_c(tx, "UPDATE tasks SET title=?1 WHERE id=?2", params![title, id])?;
            insert_event(tx, id, "title", title)?;
            let who = match provider.as_str() { "claude" => "Claude Code", "codex" => "Codex", "grok" => "Grok", "antigravity" => "Antigravity", _ => "" };
            let text = if who.is_empty() { format!("Titled: {title}") } else { format!("Titled by {who}: {title}") };
            add_step(tx, id, &Step { text, fold: None })?;
        }
    }
    if h.tool.is_some() || h.agents != 0 || h.prompt.is_some() || h.reply.is_some() {
        let mut seen = parse_obj(fact(tx, id, "activity")?).unwrap_or_else(|| json!({}));
        let inc = |s: &mut Value, k: &str| { s[k] = (s[k].as_i64().unwrap_or(0) + 1).into(); };
        if h.prompt.is_some() || h.reply.is_some() { (seen["same"], seen["last"]) = (0.into(), "".into()); }
        if h.prompt.is_some() { inc(&mut seen, "prompts"); }
        if h.agents > 0 { inc(&mut seen, "agents"); } else if h.agents < 0 { inc(&mut seen, "agentsEnded"); }
        if let Some((name, same_as)) = &h.tool {
            if !seen["tools"].is_object() { seen["tools"] = json!({}); }
            if seen["tools"].get(*name).is_some() || seen["tools"].as_object().map_or(0, serde_json::Map::len) < MOST_TOOLS { seen["tools"][*name] = (seen["tools"][*name].as_i64().unwrap_or(0) + 1).into(); }
            if h.failed { inc(&mut seen, "failed"); }
            seen["same"] = (if seen["last"].as_str() == Some(same_as.as_str()) { seen["same"].as_u64().unwrap_or(1) + 1 } else { 1 }).into();
            seen["last"] = same_as.clone().into();
            if let Some(file) = &h.file {
                let mut files = seen["files"].as_array().cloned().unwrap_or_default();
                files.retain(|f| f.as_str() != Some(file.as_str()));
                files.insert(0, file.clone().into());
                files.truncate(MOST_FILES);
                seen["files"] = files.into();
            }
        }
        let pref = query_opt(tx, "SELECT value FROM prefs WHERE key=?1", [crate::fence::REPEAT_PREF], |r| r.get::<_, String>(0))?;
        let paused = crate::fence::repeat_trips(seen["same"].as_u64().unwrap_or(0), crate::fence::repeat_threshold(pref.as_deref()));
        set_fact(tx, id, "activity", &seen.to_string())?;
        let flag = if paused || (cur_flag == "paused_repeating" && h.prompt.is_none()) { "paused_repeating" } else { "" };
        if flag != cur_flag { exec_c(tx, "UPDATE tasks SET flag=?1 WHERE id=?2", params![flag, id])?; }
    }
    for (msg, billing, flag) in [(h.limit, false, "limited"), (h.billing, true, "billing")] {
        if let Some(text) = msg {
            let sql = if billing { "INSERT INTO facts(task,key,value) VALUES (?1,'limit',json_object('text',?2,'at',unixepoch(),'kind','billing')) ON CONFLICT(task,key) DO UPDATE SET value=excluded.value" }
            else { "INSERT INTO facts(task,key,value) VALUES (?1,'limit',json_object('text',?2,'at',unixepoch())) ON CONFLICT(task,key) DO UPDATE SET value=excluded.value" };
            exec_c(tx, sql, params![id, text])?;
            if exec_c(tx, "UPDATE tasks SET flag=?1 WHERE id=?2 AND flag<>?1", params![flag, id])? == 1 && !billing { insert_event(tx, id, "limit", text)?; }
        }
    }
    match h.turn { Some(true) => set_fact(tx, id, "turn.over", &attempt.to_string())?, Some(false) => { exec_c(tx, "DELETE FROM facts WHERE task=?1 AND key='turn.over'", [id])?; } None => {} }
    let seen = if h.agents != 0 || h.inner { fact_json::<Value>(tx, id, "agents.open")?.filter(|s| s["attempt"].as_u64() == Some(u64::from(attempt))) } else { None };
    if h.agents != 0 || seen.is_some() {
        let seen = seen.unwrap_or_default();
        let num = |k: &str| seen[k].as_i64().unwrap_or(0).max(0);
        let (open, started, stopped) = ((num("open") + i64::from(h.agents.signum())).max(0), num("started") + i64::from(h.agents > 0), num("stopped") + i64::from(h.agents < 0));
        let mut ids = seen["ids"].as_array().cloned().unwrap_or_default();
        if let Some(a) = h.agent.as_deref().filter(|_| h.agents > 0) { if ids.len() < 50 && !ids.iter().any(|k| k.as_str() == Some(a)) { ids.push(a.into()); } }
        let now = crate::util::time::now_i64();
        set_fact(tx, id, "agents.open", &json!({"attempt": attempt, "open": open, "started": started, "stopped": stopped, "ids": ids, "heard": now}).to_string())?;
        if h.agents < 0 && (before == "background" || attention == Some("background")) { background::release(tx, Some(id), now, true)?; }
    }
    if h.stop && fact(tx, id, "deliver")?.is_some() {
        let mut c: Count = fact_json(tx, id, "delivery.count")?.unwrap_or_default();
        (c.turns, c.delivery_turns) = (c.turns + 1, c.delivery_turns + 1);
        set_fact_json(tx, id, "delivery.count", &c)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_for_tasks_returns_newest_per_task_oldest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        Board::init(&root, 2).unwrap();
        let mut db = Board::open(&root).unwrap();
        let t1 = db.add(Some("One"), true, false, &Fields::default()).unwrap();
        let t2 = db.add(Some("Two"), true, false, &Fields::default()).unwrap();
        let t3 = db.add(Some("Three"), true, false, &Fields::default()).unwrap();
        for i in 0..4 { db.record(t1, "note", &format!("a{i}")).unwrap(); }
        db.record(t2, "note", "b0").unwrap();
        let got = db.events_for_tasks(&[t1, t2, t3, t1], 2).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[&t1].iter().map(|e| e.data.as_str()).collect::<Vec<_>>(), vec!["a2", "a3"]);
        assert_eq!(got[&t2].iter().map(|e| e.data.as_str()).collect::<Vec<_>>(), vec!["Two", "b0"]);
        assert_eq!(got[&t3].len(), 1);
        assert!(db.events_for_tasks(&[], 5).unwrap().is_empty());
        assert!(db.events_for_tasks(&[t1], 0).unwrap().is_empty());
    }

    fn mk_node<'a>(id: u32, parent: Option<u32>, state: &'a str, attention: &'a str, agents_open: i64, reattaching: bool) -> GraphNode<'a> {
        GraphNode {
            id, parent, state, provider: "claude", session: "s",
            agents_open, reattaching, base_group: group(state, attention),
        }
    }

    #[test]
    fn running_via_describes_related_activity_on_review_cards_only() {
        // Parent review/idle + running subcard; review sibling; deep grandparent/grandchild.
        let nodes = vec![
            mk_node(1, None, "review", "", 0, false),
            mk_node(2, Some(1), "running", "idle", 0, false),
            mk_node(3, Some(2), "running", "working", 0, false),
            mk_node(4, Some(1), "review", "", 0, false),
            mk_node(5, Some(1), "queued", "", 0, false),
            mk_node(6, Some(1), "done", "", 0, false),
            mk_node(7, Some(1), "running", "asked", 0, false),
            mk_node(8, Some(1), "failed", "", 0, false),
        ];
        assert_eq!(
            compute_running_via(&nodes, |_| false),
            vec![Some("subcards"), Some("subcards"), None, Some("parent"), None, None, None, None]
        );

        // A review child and grandchild see the active parent. Done parents do not bridge siblings.
        let nodes = vec![
            mk_node(10, None, "running", "working", 0, false),
            mk_node(11, Some(10), "review", "", 0, false),
            mk_node(12, Some(11), "review", "", 0, false),
            mk_node(20, None, "done", "", 0, false),
            mk_node(21, Some(20), "running", "working", 0, false),
            mk_node(22, Some(20), "review", "", 0, false),
            mk_node(30, None, "review", "", 0, false),
            mk_node(31, Some(30), "done", "", 0, false),
            mk_node(32, Some(31), "running", "working", 0, false),
        ];
        assert_eq!(
            compute_running_via(&nodes, |_| false),
            vec![None, Some("parent"), Some("parent"), None, None, None, Some("subcards"), None, None]
        );

        // Agents take priority over subcards. An interrupted session counts only while reattaching.
        let nodes = vec![
            mk_node(40, None, "review", "", 1, false),
            mk_node(41, Some(40), "running", "working", 0, false),
            mk_node(42, None, "review", "", 0, false),
            mk_node(43, Some(42), "interrupted", "", 0, true),
            mk_node(44, None, "review", "", 0, false),
            mk_node(45, Some(44), "interrupted", "", 0, false),
        ];
        assert_eq!(
            compute_running_via(&nodes, |_| false),
            vec![Some("agents"), None, Some("subcards"), None, None, None]
        );

        // Cycle safety: self/mutual parent loop terminates cleanly.
        let nodes = vec![
            mk_node(50, Some(51), "review", "", 0, false),
            mk_node(51, Some(50), "running", "working", 0, false),
        ];
        assert_eq!(compute_running_via(&nodes, |_| false), vec![Some("subcards"), None]);
    }

    #[test]
    fn snapshot_task_and_children_agree_and_preserve_said() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        Board::init(&root, 4).unwrap();
        let mut db = Board::open(&root).unwrap();
        let parent = db.add(Some("Parent"), true, false, &Fields::default()).unwrap();
        let child = db.add(Some("Child"), true, false, &Fields { parent: Some(parent), ..Fields::default() }).unwrap();
        let sibling = db.add(Some("Sibling"), true, false, &Fields { parent: Some(parent), ..Fields::default() }).unwrap();
        let my_pid = std::process::id();
        let my_start = crate::program::process_start(my_pid).unwrap();
        db.db.execute("UPDATE tasks SET state='review',attempt=1,session='p' WHERE id=?1", [parent]).unwrap();
        db.db.execute("INSERT INTO turns(task,attempt,prompt,reply,replied) VALUES (?1,1,'hi','Parent summary',unixepoch())", [parent]).unwrap();
        db.db.execute("UPDATE tasks SET state='running',attempt=1,pid=?2,attention='working',session='c' WHERE id=?1", params![child, my_pid]).unwrap();
        db.set_fact(child, "external.session", "1").unwrap();
        db.set_fact(child, "pid.start", &json!({ "pid": my_pid, "attempt": 1, "start": my_start }).to_string()).unwrap();
        db.db.execute("UPDATE tasks SET state='review',attempt=1,session='s' WHERE id=?1", [sibling]).unwrap();
        db.db.execute("INSERT INTO turns(task,attempt,prompt,reply,replied) VALUES (?1,1,'hi','Sibling summary',unixepoch())", [sibling]).unwrap();

        let snap = db.snapshot_readonly().unwrap();
        let tp = snap.tasks.iter().find(|t| t.id == parent).unwrap();
        let ts = snap.tasks.iter().find(|t| t.id == sibling).unwrap();
        assert_eq!(snap.occupied, 1);
        assert_eq!((tp.group, tp.running_via, tp.said.as_deref()), ("review", Some("subcards"), Some("Parent summary")));
        assert_eq!((ts.group, ts.running_via, ts.said.as_deref()), ("review", Some("parent"), Some("Sibling summary")));
        assert!(!tp.watches_agents() && !ts.watches_agents());

        let shown_p = db.task_readonly(parent).unwrap();
        let shown_s = db.task_readonly(sibling).unwrap();
        assert_eq!((shown_p.group, shown_p.running_via, shown_p.said.as_deref()), ("review", Some("subcards"), Some("Parent summary")));
        assert_eq!((shown_s.group, shown_s.running_via, shown_s.said.as_deref()), ("review", Some("parent"), Some("Sibling summary")));

        let kids = db.children(parent).unwrap();
        let ks = kids.iter().find(|k| k.id == sibling).unwrap();
        assert_eq!(ks.group, "review");
        for (attention, lane) in [("asked", "needs-input"), ("idle", "review")] {
            db.db.execute("UPDATE tasks SET attention=?1 WHERE id=?2", params![attention, child]).unwrap();
            let waiting = db.snapshot_readonly().unwrap();
            assert_eq!(waiting.occupied, 1, "a live waiting session still has its slot");
            assert!(waiting.tasks.iter().all(|t| t.running_via.is_none()));
            assert_eq!(db.task_readonly(parent).unwrap().running_via, None);
            assert_eq!(db.task_readonly(child).unwrap().group, lane);
            assert_eq!(db.children(parent).unwrap().iter().find(|c| c.id == child).unwrap().group, lane);
        }
    }

    #[test]
    fn active_owned_pids_and_in_flight_agy_exclude_external_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        Board::init(&root, 4).unwrap();
        let mut db = Board::open(&root).unwrap();
        let my_pid = std::process::id();
        let my_start = crate::program::process_start(my_pid).unwrap();
        let fields = Fields { provider: Some("antigravity".into()), place: Some("terminal".into()), ..Fields::default() };

        // Owned unattached Antigravity task with agy.read.
        let owned = db.add(Some("Owned"), true, false, &fields).unwrap();
        let claim = db.claim(Some(owned)).unwrap();
        db.running(&claim, my_pid, true).unwrap();
        db.set_fact(owned, "pid.start", &json!({ "pid": my_pid, "attempt": claim.attempt, "start": my_start }).to_string()).unwrap();
        db.set_fact(owned, "agy.read", &json!({ "conversation": "conv-in-flight", "position": 0 }).to_string()).unwrap();

        // External (unowned) task must NOT appear in active_owned_pids or active_in_flight_agy_sessions.
        let ext = db.add(Some("External"), true, false, &fields).unwrap();
        db.db.execute("UPDATE tasks SET state='running', attempt=1, pid=?2, session='' WHERE id=?1", params![ext, my_pid]).unwrap();
        db.set_fact(ext, "external.session", "1").unwrap();
        db.set_fact(ext, "agy.read", &json!({ "conversation": "conv-external", "position": 0 }).to_string()).unwrap();

        let owned_pids = db.active_owned_pids().unwrap();
        let in_flight = db.active_in_flight_agy_sessions().unwrap();
        assert!(owned_pids.contains(&my_pid));
        assert!(in_flight.contains("conv-in-flight"));
        assert!(!in_flight.contains("conv-external"));
        drop(claim);
        assert!(db.active_owned_pids().unwrap().is_empty());
        assert!(db.active_in_flight_agy_sessions().unwrap().is_empty());
    }
}
