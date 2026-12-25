use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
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
// The format a board file is brought up to when it is opened.
pub(crate) const FORMAT: i64 = 4;

// Full schema for newly created boards (format 4, including hot lookup indexes).
// Existing boards are upgraded through `UPGRADES` and keep their original `tasks(id)` definition;
// new boards use `INTEGER PRIMARY KEY AUTOINCREMENT` so deleted high IDs are never reused.
pub(crate) const BOARD_SCHEMA: &str = "
    CREATE TABLE settings (
        id INTEGER PRIMARY KEY CHECK(id=1),
        capacity INTEGER NOT NULL CHECK(capacity > 0)
    ) STRICT;
    CREATE TABLE tasks (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        title TEXT NOT NULL,
        isolated INTEGER NOT NULL CHECK(isolated IN (0,1)),
        state TEXT NOT NULL CHECK(state IN ('queued','starting','running','review','failed','done')),
        attempt INTEGER NOT NULL DEFAULT 0,
        pid INTEGER,
        exit_code INTEGER,
        updated INTEGER NOT NULL DEFAULT (unixepoch()),
        prompt TEXT NOT NULL DEFAULT '',
        provider TEXT NOT NULL DEFAULT '',
        model TEXT NOT NULL DEFAULT '',
        effort TEXT NOT NULL DEFAULT '',
        account TEXT NOT NULL DEFAULT '',
        permission TEXT NOT NULL DEFAULT '',
        place TEXT NOT NULL DEFAULT 'terminal',
        parent INTEGER,
        session TEXT NOT NULL DEFAULT '',
        attention TEXT NOT NULL DEFAULT '',
        line TEXT NOT NULL DEFAULT '',
        stopped INTEGER NOT NULL DEFAULT 0,
        created INTEGER NOT NULL DEFAULT 0,
        began INTEGER,
        reports INTEGER NOT NULL DEFAULT 0,
        flag TEXT NOT NULL DEFAULT '',
        turned INTEGER,
        needs TEXT NOT NULL DEFAULT ''
    ) STRICT;
    CREATE INDEX by_state ON tasks(state, id);
    CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        task INTEGER NOT NULL,
        at INTEGER NOT NULL DEFAULT (unixepoch()),
        kind TEXT NOT NULL,
        data TEXT NOT NULL DEFAULT ''
    ) STRICT;
    CREATE INDEX events_by_task ON events(task, id);
    CREATE TABLE endpoints (
        task INTEGER PRIMARY KEY,
        attempt INTEGER NOT NULL,
        name TEXT NOT NULL,
        token TEXT NOT NULL
    ) STRICT;
    CREATE TABLE notes (
        id INTEGER PRIMARY KEY,
        task INTEGER NOT NULL,
        sender INTEGER,
        at INTEGER NOT NULL DEFAULT (unixepoch()),
        body TEXT NOT NULL,
        seen INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE TABLE tickets (
        task INTEGER PRIMARY KEY,
        attempt INTEGER NOT NULL,
        key TEXT NOT NULL,
        issued INTEGER NOT NULL DEFAULT (unixepoch()),
        claimed INTEGER
    ) STRICT;
    CREATE TABLE prefs (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT, WITHOUT ROWID;
    CREATE TABLE turns (
        id INTEGER PRIMARY KEY,
        task INTEGER NOT NULL,
        attempt INTEGER NOT NULL,
        at INTEGER NOT NULL DEFAULT (unixepoch()),
        prompt TEXT NOT NULL,
        reply TEXT NOT NULL DEFAULT '',
        replied INTEGER
    ) STRICT;
    CREATE INDEX turns_by_task ON turns(task, id);
    CREATE TABLE facts (
        task INTEGER NOT NULL,
        key TEXT NOT NULL,
        value TEXT NOT NULL,
        PRIMARY KEY (task, key)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE runs (
        task INTEGER NOT NULL,
        attempt INTEGER NOT NULL,
        provider TEXT NOT NULL,
        dir TEXT NOT NULL,
        started INTEGER NOT NULL,
        ended INTEGER,
        PRIMARY KEY (task, attempt)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS tasks_by_parent ON tasks(parent, id);
    CREATE INDEX IF NOT EXISTS notes_by_task_seen ON notes(task, seen);
    CREATE INDEX IF NOT EXISTS tasks_by_session ON tasks(session) WHERE session<>'';
    CREATE INDEX IF NOT EXISTS runs_open_by_task ON runs(task) WHERE ended IS NULL;
";

// Each entry upgrades a board from the format of its index plus one. Every step only adds, so a
// command that opened the file before the upgrade keeps writing rows the new format accepts.
const UPGRADES: [&str; 3] = ["
    ALTER TABLE tasks ADD COLUMN prompt TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN provider TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN model TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN effort TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN account TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN permission TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN place TEXT NOT NULL DEFAULT 'terminal';
    ALTER TABLE tasks ADD COLUMN parent INTEGER;
    ALTER TABLE tasks ADD COLUMN session TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN attention TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN line TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN stopped INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE tasks ADD COLUMN created INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        task INTEGER NOT NULL,
        at INTEGER NOT NULL DEFAULT (unixepoch()),
        kind TEXT NOT NULL,
        data TEXT NOT NULL DEFAULT ''
    ) STRICT;
    CREATE INDEX events_by_task ON events(task, id);
    CREATE TABLE endpoints (
        task INTEGER PRIMARY KEY,
        attempt INTEGER NOT NULL,
        name TEXT NOT NULL,
        token TEXT NOT NULL
    ) STRICT;
    CREATE TABLE notes (
        id INTEGER PRIMARY KEY,
        task INTEGER NOT NULL,
        sender INTEGER,
        at INTEGER NOT NULL DEFAULT (unixepoch()),
        body TEXT NOT NULL,
        seen INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE TABLE tickets (
        task INTEGER PRIMARY KEY,
        attempt INTEGER NOT NULL,
        key TEXT NOT NULL,
        issued INTEGER NOT NULL DEFAULT (unixepoch()),
        claimed INTEGER
    ) STRICT;
    CREATE TABLE prefs (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT, WITHOUT ROWID;
", "
    ALTER TABLE tasks ADD COLUMN began INTEGER;
    ALTER TABLE tasks ADD COLUMN reports INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE tasks ADD COLUMN flag TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN turned INTEGER;
    ALTER TABLE tasks ADD COLUMN needs TEXT NOT NULL DEFAULT '';
    CREATE TABLE turns (
        id INTEGER PRIMARY KEY,
        task INTEGER NOT NULL,
        attempt INTEGER NOT NULL,
        at INTEGER NOT NULL DEFAULT (unixepoch()),
        prompt TEXT NOT NULL,
        reply TEXT NOT NULL DEFAULT '',
        replied INTEGER
    ) STRICT;
    CREATE INDEX turns_by_task ON turns(task, id);
    CREATE TABLE facts (
        task INTEGER NOT NULL,
        key TEXT NOT NULL,
        value TEXT NOT NULL,
        PRIMARY KEY (task, key)
    ) STRICT, WITHOUT ROWID;
", "
    CREATE TABLE runs (
        task INTEGER NOT NULL,
        attempt INTEGER NOT NULL,
        provider TEXT NOT NULL,
        dir TEXT NOT NULL,
        started INTEGER NOT NULL,
        ended INTEGER,
        PRIMARY KEY (task, attempt)
    ) STRICT;
"];

// Hot lookup indexes kept idempotent across existing format-4 boards.
const HOT_INDEXES: &str = "
    CREATE INDEX IF NOT EXISTS tasks_by_parent ON tasks(parent, id);
    CREATE INDEX IF NOT EXISTS notes_by_task_seen ON notes(task, seen);
    CREATE INDEX IF NOT EXISTS tasks_by_session ON tasks(session) WHERE session<>'';
    CREATE INDEX IF NOT EXISTS runs_open_by_task ON runs(task) WHERE ended IS NULL;
";

/// Where a task's session runs. The names are stored and appear in the snapshot.
pub const PLACES: [&str; 3] = ["terminal", "held", "panel"];

/// What a Claude task may be told of Ultracode, Claude Code's setting that has a session run
/// dynamic workflows (many agents in parallel) on every task. A task told neither leaves it to
/// Claude Code's own settings.
pub const ULTRACODE: [&str; 2] = ["on", "off"];

// How long an editor has to open a panel task before the start is treated as never having happened.
const TICKET_LIFE: i64 = 120;

/// A ticket nobody claimed in time is a start that never happened: put those tasks back in Queued.
fn return_unopened(tx: &Connection) -> Result<()> {
    tx.execute(
        "UPDATE tasks SET state='queued',updated=unixepoch() WHERE state='starting' AND id IN
         (SELECT task FROM tickets WHERE claimed IS NULL AND issued < unixepoch()-?1)",
        [TICKET_LIFE],
    )?;
    tx.execute(
        "DELETE FROM tickets WHERE claimed IS NULL AND issued < unixepoch()-?1",
        [TICKET_LIFE],
    )?;
    Ok(())
}

pub struct Board {
    pub project: PathBuf,
    state: PathBuf,
    db: Connection,
}

#[derive(Serialize, PartialEq)]
pub struct Snapshot {
    pub version: u32,
    pub limit: u32,
    /// Every this many turns a worktree task added from now on brings its work into the
    /// project's branch by itself. 0 is never.
    pub deliver: u32,
    pub occupied: usize,
    pub tasks: Vec<Task>,
}

#[derive(Serialize, PartialEq, Clone)]
pub struct Task {
    pub id: u32,
    pub title: String,
    pub isolated: bool,
    pub state: String,
    pub attempt: u32,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub updated: i64,
    // Added with format 2. A client written for the first snapshot ignores these.
    pub group: &'static str,
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub account: String,
    pub permission: String,
    /// Ultracode for the task's Claude sessions, as the user set it: `on`, `off`, or empty where
    /// Claude Code's own settings decide.
    pub ultracode: String,
    pub place: String,
    pub parent: Option<u32>,
    pub session: String,
    pub attention: String,
    pub line: String,
    pub stopped: bool,
    pub created: i64,
    /// A session the command holds can be watched, typed into and stopped from any terminal.
    pub held: bool,
    /// A panel task waiting for an editor to open it.
    pub ticket: bool,
    /// How many messages are waiting for the task.
    pub unread: u32,
    // Added with format 3.
    /// When this attempt's session first reported in. None until it has.
    pub began: Option<i64>,
    /// When the session last changed between working, asking and its turn being over.
    pub turned: Option<i64>,
    /// Something a person may want to look at in a running session that is not a question:
    /// `quiet` (it is working and has said nothing for ten minutes, or nothing for a minute since
    /// it started), `limited`, `billing` or `paused_repeating`.
    pub flag: String,
    /// The tasks this one waits for, by number. It starts once each is done.
    pub needs: Vec<u32>,
    /// Whether every task this one waits for is done.
    pub ready: bool,
    /// How the task's checks last went: `passed` or `failed`, and empty when it has none or they
    /// have not run since they were set or its work changed.
    pub checks: String,
    /// Whether the task has checks at all.
    pub has_checks: bool,
    /// How many lines of the session's own to-do list are not completed. A session that ended
    /// its turn with some still open may have stopped early.
    pub open_todos: u32,
    /// Whether someone typed the task's title, in `add` or `edit --title`. A task nobody named is
    /// titled for its prompt's first line, and a Claude task then takes the title Claude Code
    /// gives its conversation. A named task keeps its title, and names the conversation with it.
    pub named: bool,
    /// Every this many turns of its session, and when its session ends, the task's work is
    /// brought into the project's branch by itself. Absent for a task that is not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deliver: Option<u32>,
    /// Whether a delivery is due now, by the board's own rule, so that no client restates it.
    pub delivery_due: bool,
    /// Why a delivery that the count of turns has reached waits: one sentence, such as "A turn
    /// is under way". Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_waits: Option<String>,
    /// The last delivery that brought something in or was refused.
    pub delivery: Option<serde_json::Value>,
    /// A start the user scheduled for this queued task: `at` (seconds since 1970), `how`
    /// (`after-reset` or `at`), the sign-in it was worked out for (`provider`, `account`, `dir`),
    /// the window whose reset it waits for (`window`, empty for `at`), why that time (`why`), and
    /// `due`, whether the time has come. Absent for a task with none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<serde_json::Value>,
    /// How far its sign-in's windows moved while its sessions ran, filled in by
    /// `history::fill` where a client or a person reads it. Absent for a task that never ran on
    /// a sign-in, and in a snapshot taken for the board's own use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
    /// The user's grant of delegation on this task: `open`, `total`, `depth` and `running`, the
    /// limits; `since`, when it was given; and `used`, how much of each the tasks opened under it
    /// use now (`total` counts every one opened, `depth` the deepest). Absent for a task with none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegation: Option<serde_json::Value>,
    /// For a task a session opened under a grant: the task whose session opened it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened_by: Option<u32>,
    /// For the same: the task that holds the grant it was opened under.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegated_under: Option<u32>,
    /// The whole of what the session last said, for a task that waits for the user (Needs you and
    /// Review): what it said before the question it asks, with the question, or the answer that
    /// ended its last turn. Absent for any other task, so that the feed stays small.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
    /// For a Claude task whose turn ended while work it started still runs, held in the Running
    /// group: `since` (its Stop, seconds since 1970), `until` (the latest its commands hold it,
    /// or null while a sub-agent holds it, which has no latest),
    /// `commands` (background commands still held), `output` (when a held command last wrote its
    /// output, or null when none was found), `agents_open` (this attempt's sub-agents that still
    /// hold: started, not stopped, and heard from in the last 15 minutes), `agents_started`,
    /// `agents_stopped`, `agents_heard` (when one of them was last heard from, or null), and
    /// `waits`, the task's line. Absent for a task not held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<serde_json::Value>,
    /// Whether this task launches in Goal mode (Codex native goal in its panel, or Antigravity `/goal`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub goal_mode: bool,
    /// Whether this Antigravity task launches in Swarm mode (`/swarm`; may be combined with Goal mode).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub swarm_mode: bool,
    /// Per-role Planner and Executor model/effort overrides for an Antigravity Orchestrator model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_orchestrator: Option<serde_json::Value>,
    // What the session's last Stop left running, as the fact `background` keeps it for this attempt.
    #[serde(skip)]
    hold: Option<serde_json::Value>,
    // This attempt's sub-agents: `open`, `started`, `stopped`, their `ids`, and `heard`, when one
    // of them last reported.
    #[serde(skip)]
    agents: serde_json::Value,
    // What a held task's delivery waits on, in words.
    #[serde(skip)]
    held_by: Option<String>,
    // Whether this attempt's program was started with the hooks that report to the board.
    #[serde(skip)]
    reports: bool,
    // The turns counted for deliveries.
    #[serde(skip)]
    counted: Count,
    // Whether the main session's last word in this attempt ended a turn.
    #[serde(skip)]
    turn_over: bool,
    // Sub-agents of the session running now that were started and not yet reported ended.
    #[serde(skip)]
    agents_open: i64,
}

/// The turns a task with deliveries has ended: `turns` ever, for the commit message, and
/// `delivery_turns` since the last claim, against the task's `deliver`. `claimed_attempt` is the
/// session a delivery was last claimed in.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
pub(crate) struct Count {
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub delivery_turns: u32,
    #[serde(default)]
    pub claimed_attempt: u32,
}

/// Whether a task's work is due to be brought into the project's branch by itself.
pub(crate) enum Due {
    /// Not a task that is delivered by itself, and why.
    Off(&'static str),
    /// Not yet, and why.
    Waiting(String),
    /// It would be, but its session is still writing: what is.
    Writing(String),
    Due,
}

/// What a delivery was asked for: only if one is due, now, or now even while a session writes.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Asked {
    Due,
    Now,
    Anyway,
}

/// What came of asking to deliver: not due, and why, or go ahead with the task's count of turns.
pub(crate) enum Claimed {
    NotDue(String),
    Go { turns: u32 },
}

// What in a task's session may still be writing files: a turn under way, or sub-agents. None
// when nothing is. A turn is over only when the main session's last word in this attempt ended
// one, which `hooked` keeps as the fact `turn.over`. Only this attempt's sub-agents count, which
// `hooked` keeps as the fact `agents.open`: one whose end an earlier session never reported
// holds nothing back.
fn writing(t: &Task) -> Option<String> {
    // A turn that ended with work still running holds back what waits for a turn to be over.
    if let Some(what) = &t.held_by {
        return Some(what.clone());
    }
    if !t.turn_over {
        return Some("a turn is under way".to_owned());
    }
    match t.agents_open {
        1 => Some("1 sub-agent is still working".to_owned()),
        n if n > 1 => Some(format!("{n} sub-agents are still working")),
        _ => None,
    }
}

// The same as a sentence of its own, for a card.
fn sentence(what: &str) -> String {
    let mut chars = what.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

// The rule for a delivery by itself. `has_folder` says the task's own folder is there.
fn due(t: &Task, has_folder: bool) -> Due {
    let Some(every) = t.deliver else {
        return Due::Off("it is not delivered by itself");
    };
    if !t.isolated {
        return Due::Off("it works in the project folder itself");
    }
    if t.state == "done" {
        return Due::Off("it is done");
    }
    if !has_folder {
        return Due::Off("it has no folder");
    }
    let since = t.counted.delivery_turns;
    match t.state.as_str() {
        "starting" | "running" if since < every => Due::Waiting(format!(
            "{since} of {every} turns have ended since the last delivery"
        )),
        "starting" | "running" => match writing(t) {
            Some(what) => Due::Writing(what),
            None => Due::Due,
        },
        // A session that ended as usual, and began after the last claim or ended turns since it.
        "review" | "queued" if t.attempt > 0 && (t.attempt > t.counted.claimed_attempt || since > 0) => Due::Due,
        "interrupted" => Due::Waiting("its session was lost".to_owned()),
        "failed" => Due::Waiting("its session failed".to_owned()),
        _ => Due::Waiting("nothing has happened since the last delivery".to_owned()),
    }
}

/// One prompt a session was given, with the reply that ended its turn.
#[derive(Serialize)]
pub struct Turn {
    pub id: i64,
    pub attempt: u32,
    pub at: i64,
    pub prompt: String,
    pub reply: String,
    pub replied: Option<i64>,
}

/// One step of a session, in plain words. Steps of one kind that follow each other are kept as
/// one line with a count.
#[derive(Clone)]
pub struct Step {
    pub text: String,
    /// The kind of step, and the name its count is shown with.
    pub fold: Option<(String, String)>,
}

/// What one hook call says about a session, recorded together.
#[derive(Default)]
pub struct Hooked<'a> {
    /// The step this call was, for the task's timeline.
    pub step: Option<Step>,
    pub attention: Option<&'a str>,
    pub line: Option<&'a str>,
    pub session: Option<&'a str>,
    /// The JSON kept in the task's record of events.
    pub note: String,
    /// A prompt the session was just given.
    pub prompt: Option<&'a str>,
    /// The reply that ended a turn.
    pub reply: Option<&'a str>,
    /// A tool the session used: its name, and a mark that is the same for the same call.
    pub tool: Option<(&'a str, String)>,
    pub failed: bool,
    /// A file the tool changed.
    pub file: Option<String>,
    /// 1 when a sub-agent started, -1 when one ended.
    pub agents: i32,
    /// The session's own list of what it has left to do, when the call carried one.
    pub todos: Option<serde_json::Value>,
    /// What to show when the turn stopped because the account is at a usage limit.
    pub limit: Option<&'a str>,
    /// What to show when it stopped because the account cannot be billed.
    pub billing: Option<&'a str>,
    /// The title Claude Code gave the conversation. It becomes the task's title only while
    /// nobody has named the task.
    pub title: Option<String>,
    /// What the main session's word says of its turn: Some(true) that it ended one, Some(false)
    /// that it is at work. A sub-agent's word says neither.
    pub turn: Option<bool>,
    /// The main session ended a turn as usual (its Stop). Counted for deliveries.
    pub stop: bool,
    /// What a Claude Stop lists as left running. None for any other report.
    pub background: Option<background::Left>,
    /// The id of a sub-agent that started, when it has the plain form.
    pub agent: Option<String>,
    /// The report carries a sub-agent's id: one of the session's sub-agents was heard from.
    pub inner: bool,
    /// The sub-agent this report comes from.
    pub who: Option<&'a str>,
    /// The mark of the call a sub-agent asks permission for, the same as its `tool` has once it ran.
    pub asks: Option<String>,
    /// How long the tool ran, in milliseconds, without the time its permission took.
    pub ran: Option<i64>,
    /// The conversation was opened again, and no turn of it is under way.
    pub reopened: bool,
}

// A session that was started with hooks and has said nothing for this long may be waiting at a
// question of its own, before its first turn.
const UNSTARTED: i64 = 60;
const MOST_FILES: usize = 40;
const MOST_TOOLS: usize = 60;
// The lines of a task's timeline that are kept, and how many the feed sends.
const MOST_STEPS: usize = 80;
const BRIEF_STEPS: usize = 20;
/// The longest prompt or reply kept for a turn, in characters.
pub const TURN_TEXT: usize = 6000;
// What the feed sends of a task's turns: the newest of them, and the start of each text.
const BRIEF_TURNS: u32 = 20;
const BRIEF_TEXT: usize = 600;

#[derive(Serialize)]
pub struct Event {
    pub id: i64,
    pub task: u32,
    pub at: i64,
    pub kind: String,
    pub data: String,
}

/// A direct child of a task, as its parent's lanes show it (`Board::children`).
pub struct Child {
    pub id: u32,
    pub parent: Option<u32>,
    pub title: String,
    pub state: String,
    pub group: &'static str,
    pub line: String,
}

/// What `add` and `edit` may set besides the title.
#[derive(Default, Clone)]
pub struct Fields {
    pub prompt: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub account: Option<String>,
    pub permission: Option<String>,
    /// One of `ULTRACODE`, or empty to leave it to Claude Code's own settings.
    pub ultracode: Option<String>,
    pub place: Option<String>,
    pub parent: Option<u32>,
    /// The tasks this one waits for. An empty list clears them.
    pub after: Option<Vec<u32>>,
    /// Commands that say whether the work is acceptable, run in the task's folder. An empty list
    /// clears them.
    pub checks: Option<Vec<String>>,
    /// Who added the task: `user`, or `session #N`. Kept when a task is added, never changed.
    pub source: Option<String>,
    /// The task whose session adds this one. Under a grant of delegation its limits then apply.
    pub opener: Option<u32>,
    /// Whether this task launches in Goal mode (Codex panel or Antigravity).
    pub goal_mode: Option<bool>,
    /// Whether this Antigravity task launches in Swarm mode (may be combined with Goal mode).
    pub swarm_mode: Option<bool>,
    /// Antigravity Orchestrator Planner/Executor overrides. `Some(None)` clears them.
    pub agy_orchestrator: Option<Option<serde_json::Value>>,
}

// Every running terminal holds its own kernel lock until the final state is durable.
// A PID is display information. It never authorizes signalling a process.
pub struct Claim {
    pub id: u32,
    pub isolated: bool,
    pub attempt: u32,
    /// The task this one is a subtask of. Its work is where a subtask's own folder starts from.
    pub parent: Option<u32>,
    _owner: File,
}

pub struct Endpoint {
    pub name: String,
    pub token: String,
}

const COLUMNS: &str = "id,title,isolated,state,attempt,pid,exit_code,updated,prompt,provider,model,\
    effort,account,permission,place,parent,session,attention,line,stopped,created,\
    EXISTS(SELECT 1 FROM endpoints e WHERE e.task=tasks.id AND e.attempt=tasks.attempt),\
    EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NULL),\
    (SELECT count(*) FROM notes n WHERE n.task=tasks.id AND n.seen=0),\
    began,turned,flag,needs,reports,\
    coalesce((SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='checks.state'),''),\
    EXISTS(SELECT 1 FROM facts f WHERE f.task=tasks.id AND f.key='checks'),\
    (SELECT count(*) FROM facts f, json_each(CASE WHEN json_valid(f.value) THEN f.value ELSE '[]' END) j \
     WHERE f.task=tasks.id AND f.key='todos' \
     AND coalesce(json_extract(j.value,'$.status'),'pending')<>'completed'),\
    NOT EXISTS(SELECT 1 FROM facts f WHERE f.task=tasks.id AND f.key='untitled'),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='deliver'),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='delivery'),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='delivery.count'),\
    coalesce((SELECT f.value=CAST(tasks.attempt AS TEXT) FROM facts f WHERE f.task=tasks.id AND f.key='turn.over'),0),\
    coalesce((SELECT max(0,coalesce(json_extract(f.value,'$.open'),0)) FROM facts f \
     WHERE f.task=tasks.id AND f.key='agents.open' AND json_valid(f.value) \
     AND json_extract(f.value,'$.attempt')=tasks.attempt),0),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='schedule'),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='delegation'),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='delegation.opener'),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='delegation.holder'),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='background' AND json_valid(f.value) \
     AND json_extract(f.value,'$.attempt')=tasks.attempt),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agents.open' AND json_valid(f.value) \
     AND json_extract(f.value,'$.attempt')=tasks.attempt),\
    CASE WHEN state IN ('queued','done') THEN NULL \
     WHEN state IN ('starting','running') AND attention='asked' THEN \
     (SELECT json_extract(f.value,'$.text') FROM facts f WHERE f.task=tasks.id AND f.key='said' AND json_valid(f.value) \
     AND json_extract(f.value,'$.attempt')=tasks.attempt) \
     ELSE (SELECT u.reply FROM turns u WHERE u.task=tasks.id AND u.reply<>'' ORDER BY u.id DESC LIMIT 1) END,\
    EXISTS(SELECT 1 FROM facts f WHERE f.task=tasks.id AND f.key='goal_mode' AND f.value='1'),\
    EXISTS(SELECT 1 FROM facts f WHERE f.task=tasks.id AND f.key='swarm_mode' AND f.value='1'),\
    (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agy.orchestrator'),\
    coalesce((SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='ultracode'),'')";

// True for a queued task that has no scheduled start still to come, written for a query over
// `tasks`: `next` passes over one whose time has not come.
const NOT_WAITING: &str = "NOT EXISTS(SELECT 1 FROM facts f WHERE f.task=tasks.id AND f.key='schedule' \
    AND json_valid(f.value) AND coalesce(json_extract(f.value,'$.at'),0) > unixepoch())";

/// One run of a task's session on a sign-in: from the moment it was recorded running to the
/// moment its end was recorded. `ended` is None while it runs, or was lost and not resolved.
pub struct Run {
    pub task: u32,
    pub provider: String,
    pub dir: String,
    pub started: u64,
    pub ended: Option<u64>,
    /// Its session was lost and only resolved later, so when it really ended is not known.
    pub lost: bool,
}

/// What came of asking to take a task's scheduled start.
pub enum Taken {
    /// It is the caller's to start now. The schedule is gone.
    Yes,
    /// Its time has not come: when it does.
    Early(u64),
    /// Every slot is in use.
    NoSlot,
    /// It waits for other tasks, and why.
    Waits(String),
    /// It has no scheduled start: taken, cancelled or started already.
    Nothing,
}

// How a message that only says another was read begins.
const RECEIPT: &str = "Receipt: ";
// True for a task that waits for nothing still open, written for a query over `tasks`.
const READY: &str = "NOT EXISTS(SELECT 1 FROM tasks d WHERE d.state<>'done' \
    AND instr(','||tasks.needs||',', ','||d.id||',')>0)";
// What a new attempt at a task starts without.
const FRESH: &str = "began=NULL,turned=NULL,flag='',reports=0";

fn numbers(list: &str) -> Vec<u32> {
    list.split(',').filter_map(|n| n.trim().parse().ok()).collect()
}

fn listed(ids: &[u32]) -> String {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

// The highest task number this board has ever given out. A command from before format 3 did not
// keep it, so the highest number in use counts as well wherever this is read.
fn mark(db: &Connection) -> Result<u32> {
    let saved: Option<String> = db
        .query_row("SELECT value FROM prefs WHERE key='seq.task'", [], |r| r.get(0))
        .optional()?;
    Ok(saved.and_then(|v| v.parse().ok()).unwrap_or(0))
}

fn set_mark(db: &Connection, id: u32) -> Result<()> {
    db.execute(
        "INSERT INTO prefs(key,value) VALUES ('seq.task',?1) ON CONFLICT(key) DO UPDATE SET value=?1
         WHERE CAST(value AS INTEGER) < CAST(?1 AS INTEGER)",
        [id.to_string()],
    )?;
    Ok(())
}

fn fact(db: &Connection, task: u32, key: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT value FROM facts WHERE task=?1 AND key=?2",
            params![task, key],
            |r| r.get(0),
        )
        .optional()?)
}

fn set_fact(db: &Connection, task: u32, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO facts(task,key,value) VALUES (?1,?2,?3)
         ON CONFLICT(task,key) DO UPDATE SET value=?3",
        params![task, key, value],
    )?;
    Ok(())
}

// Forget a task's scheduled start, with why in its record of events. Whether it had one.
fn unschedule(db: &Connection, task: u32, why: &str) -> Result<bool> {
    let gone = db.execute("DELETE FROM facts WHERE task=?1 AND key='schedule'", [task])? == 1;
    if gone {
        db.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'schedule',?2)",
            params![task, why],
        )?;
    }
    Ok(gone)
}

// The prompt an attempt starts with. See `Board::opening`.
fn opening(db: &Connection, id: u32, attempt: u32, own: &str) -> Result<String> {
    let carried = fact(db, id, "continue")?
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(|carried| carried["attempt"].as_u64() == Some(u64::from(attempt)))
        .and_then(|carried| carried["prompt"].as_str().map(str::to_owned));
    Ok(carried.unwrap_or_else(|| own.to_owned()))
}

// One more line of a task's timeline. Steps of one kind in a row are one line with a count, and
// only the newest lines are kept.
fn add_step(db: &Connection, id: u32, step: &Step) -> Result<()> {
    let mut steps: Vec<serde_json::Value> = fact(db, id, "timeline")?
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let now: i64 = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
    let folded = match (steps.last_mut(), &step.fold) {
        (Some(last), Some((kind, name))) if last["kind"].as_str() == Some(kind.as_str()) => {
            let n = last["n"].as_u64().unwrap_or(1) + 1;
            last["n"] = n.into();
            last["at"] = now.into();
            last["text"] = format!("{name} ×{n}").into();
            true
        }
        _ => false,
    };
    if !folded {
        let kind = step.fold.as_ref().map(|(kind, _)| kind.clone());
        steps.push(serde_json::json!({
            "at": now, "text": cut(&step.text, 120), "n": 1, "kind": kind,
        }));
    }
    let extra = steps.len().saturating_sub(MOST_STEPS);
    steps.drain(..extra);
    set_fact(db, id, "timeline", &serde_json::Value::Array(steps).to_string())
}

fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

fn task(row: &Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        title: row.get(1)?,
        isolated: row.get(2)?,
        state: row.get(3)?,
        attempt: row.get(4)?,
        pid: row.get(5)?,
        exit_code: row.get(6)?,
        updated: row.get(7)?,
        group: "",
        prompt: row.get(8)?,
        provider: row.get(9)?,
        model: row.get(10)?,
        effort: row.get(11)?,
        account: row.get(12)?,
        permission: row.get(13)?,
        ultracode: row.get(48)?,
        place: row.get(14)?,
        parent: row.get(15)?,
        session: row.get(16)?,
        attention: row.get(17)?,
        line: row.get(18)?,
        stopped: row.get(19)?,
        created: row.get(20)?,
        held: row.get(21)?,
        ticket: row.get(22)?,
        unread: row.get(23)?,
        began: row.get(24)?,
        turned: row.get(25)?,
        flag: row.get(26)?,
        needs: numbers(&row.get::<_, String>(27)?),
        ready: true,
        reports: row.get(28)?,
        checks: row.get(29)?,
        has_checks: row.get(30)?,
        open_todos: row.get(31)?,
        named: row.get(32)?,
        deliver: row
            .get::<_, Option<String>>(33)?
            .and_then(|n| n.trim().parse::<u32>().ok())
            .filter(|n| *n > 0),
        delivery_due: false,
        delivery_waits: None,
        delivery: row
            .get::<_, Option<String>>(34)?
            .and_then(|text| serde_json::from_str(&text).ok()),
        counted: row
            .get::<_, Option<String>>(35)?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default(),
        turn_over: row.get(36)?,
        agents_open: row.get(37)?,
        schedule: row
            .get::<_, Option<String>>(38)?
            .and_then(|text| serde_json::from_str(&text).ok()),
        usage: None,
        delegation: row
            .get::<_, Option<String>>(39)?
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .filter(serde_json::Value::is_object),
        opened_by: row.get::<_, Option<String>>(40)?.and_then(|n| n.trim().parse().ok()),
        delegated_under: row.get::<_, Option<String>>(41)?.and_then(|n| n.trim().parse().ok()),
        said: row.get::<_, Option<String>>(44)?.filter(|text| !text.trim().is_empty()),
        background: None,
        goal_mode: row.get(45)?,
        swarm_mode: row.get(46)?,
        agy_orchestrator: row
            .get::<_, Option<String>>(47)?
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .filter(serde_json::Value::is_object),
        hold: row
            .get::<_, Option<String>>(42)?
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .filter(serde_json::Value::is_object),
        agents: row
            .get::<_, Option<String>>(43)?
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::json!({})),
        held_by: None,
    })
}

// What a held task waits on, as it stands now: its line, what a client reads, and what holds a
// delivery back. A task whose hold is over is left as it is, for `release` to end. A sub-agent
// that has gone silent holds no delivery back either.
fn fill_hold(t: &mut Task, now: i64) {
    t.agents_open = background::live(&t.agents, now);
    if let Some(background::Now::Held(hold)) = background::now_of(t, now) {
        let shown = hold.shown();
        t.line = shown["waits"].as_str().unwrap_or_default().to_owned();
        t.held_by = Some(hold.writing());
        t.background = Some(shown);
    }
}

// The board's five groups, so that every client sorts a task the same way. The names are the
// original board's card statuses.
fn group(state: &str, attention: &str) -> &'static str {
    match (state, attention) {
        ("interrupted", _) | ("failed", _) => "needs-input",
        ("starting" | "running", "asked") => "needs-input",
        ("starting" | "running", "idle") => "review",
        ("starting" | "running", _) => "running",
        ("review", _) => "review",
        ("done", _) => "done",
        _ => "queued",
    }
}

fn connect(state: &Path, create: bool) -> Result<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let db = Connection::open_with_flags(state.join("board.sqlite3"), flags)?;
    db.busy_timeout(Duration::from_secs(5))?;
    // FULL until the journal is known to be a write-ahead log: NORMAL is only safe with one.
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY; \
         PRAGMA cache_size=-8000; PRAGMA busy_timeout=5000;",
    )?;
    Ok(db)
}

// A board this command owns keeps a write-ahead log, so that readers (a client's feed, `show`)
// never wait on a writer and a hook's commit is one append. `switch` turns it on; without it the
// journal is only asked about, for a caller that must not change a file it came across. The log
// is persistent in the file, and `VACUUM INTO` (the only copy made of a board) reads a consistent
// snapshot through it. A file system that refuses a log, or another program holding the file,
// leaves the journal as it was and durability at FULL.
fn journal(db: &Connection, switch: bool) -> Result<String> {
    let asked = if switch { "PRAGMA journal_mode=WAL" } else { "PRAGMA journal_mode" };
    let mode = db
        .query_row(asked, [], |r| r.get::<_, String>(0))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if mode == "wal" {
        db.execute_batch("PRAGMA synchronous=NORMAL;")?;
    }
    Ok(mode)
}

fn capacity(db: &Connection) -> Result<u32> {
    Ok(db.query_row("SELECT capacity FROM settings WHERE id=1", [], |r| r.get(0))?)
}

// The board's setting for deliveries: every this many turns, 0 for never. It is kept among the
// preferences under a name a client's `pref` cannot set, so that the file keeps its format.
fn every(db: &Connection) -> Result<u32> {
    let kept: Option<String> = db
        .query_row("SELECT value FROM prefs WHERE key='deliver'", [], |r| r.get(0))
        .optional()?;
    Ok(kept.and_then(|n| n.trim().parse().ok()).unwrap_or(0))
}

fn format(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

// Bring an older board up to this command's format in place. Two commands opening the same old
// board take turns: the second finds the work done and changes nothing.
fn upgrade(db: &mut Connection, state: &Path) -> Result<()> {
    let found = format(db)?;
    if found == FORMAT {
        return Ok(());
    }
    if (1..FORMAT).contains(&found) {
        // An older command cannot open the board afterwards, so a copy from before is kept
        // beside it. The upgrade only adds, and is not held up by a copy that cannot be made.
        let folder = state.join("backup");
        let copy = folder.join(format!("board-format-{found}.sqlite3"));
        if std::fs::create_dir_all(&folder).is_ok() && !copy.exists() {
            let _ = db.execute(
                "VACUUM INTO ?1",
                [crate::session::plain(&copy).to_string_lossy()],
            );
        }
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut at = format(&tx)?;
    ensure!(
        (1..=FORMAT).contains(&at),
        "This board was written by a newer entomatica. Update the command. Existing data left in place"
    );
    while at < FORMAT {
        tx.execute_batch(UPGRADES[(at - 1) as usize])?;
        at += 1;
        tx.execute_batch(&format!("PRAGMA user_version = {at}"))?;
    }
    tx.commit()?;
    Ok(())
}

// Do not let a checkout redirect runtime files into a different workspace.
pub fn local_dir(dir: &Path) -> Result<()> {
    ensure!(
        dir.is_dir() && dir.canonicalize()? == dir,
        "Expected a local directory at {}",
        dir.display()
    );
    Ok(())
}

// Is the program a session recorded still running? A number that another program has since been
// given reads as running too, which errs toward showing the task as lost and never as ended.
#[cfg(unix)]
fn alive(pid: Option<u32>) -> bool {
    let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()).filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: signal 0 only asks whether the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn alive(pid: Option<u32>) -> bool {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    let Some(pid) = pid.filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: the handle is opened for a query only and closed before returning.
    unsafe {
        let process = OpenProcess(QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut code = 0u32;
        let running = GetExitCodeProcess(process, &mut code) != 0 && code == STILL_ACTIVE;
        CloseHandle(process);
        running
    }
}

// Is a session whose owner went without a word over as well? It is once the program it ran has
// gone. An Antigravity conversation, and one in Codex's or Grok's panel, runs in that app's own
// server: the number kept is its owner's, and says nothing of the conversation. No number means the
// owner went before it recorded one. Neither is ever taken as over: only the user can say.
fn over(provider: &str, place: &str, pid: Option<u32>) -> bool {
    let elsewhere = provider == "antigravity" || (place == "panel" && provider != "claude");
    !elsewhere && pid.is_some() && !alive(pid)
}

// Record the end of a session that is over (`over`) and whose owner did not. Everything is read
// again here, inside the caller's write, since the owner may have recorded the end meanwhile or a
// new attempt begun. False, having changed nothing, when there is nothing to record.
fn settle(tx: &Connection, state: &Path, id: u32) -> Result<bool> {
    let found: Option<(String, String, Option<u32>, bool, bool)> = tx
        .query_row(
            "SELECT provider,place,pid,
             EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NULL),
             EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NOT NULL)
             FROM tasks WHERE id=?1 AND state IN ('starting','running')",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((provider, place, pid, unopened, adopted)) = found else {
        return Ok(false);
    };
    if unopened || !over(&provider, &place, pid) || try_owner(state, id)?.is_none() {
        return Ok(false);
    }
    // An editor ends a panel conversation by ending the program that ran it, which then cannot say
    // so. That is seen at once. Any other owner that went without a word may have gone hours ago.
    let (event, how) = if adopted {
        ("the editor closed the conversation", "ended: the editor closed its conversation (Review)")
    } else {
        lose_runs(tx, id)?;
        (
            "its program had ended, and nothing was left to record it",
            "ended: its program had gone (Review)",
        )
    };
    tx.execute(
        "UPDATE tasks SET state='review',pid=NULL,attention='',updated=unixepoch() WHERE id=?1",
        [id],
    )?;
    tx.execute("DELETE FROM endpoints WHERE task=?1", [id])?;
    tx.execute("DELETE FROM facts WHERE task=?1 AND key='background'", [id])?;
    tx.execute("INSERT INTO events(task,kind,data) VALUES (?1,'exit',?2)", params![id, event])?;
    tx.execute("UPDATE runs SET ended=unixepoch() WHERE task=?1 AND ended IS NULL", [id])?;
    delegation::settled(tx, id, how)?;
    Ok(true)
}

// Keep a task's open runs as lost. Their end is recorded now, which may be hours after it came, so
// their usage counts as unknown and not as all that other sessions moved in those hours.
fn lose_runs(tx: &Connection, id: u32) -> Result<()> {
    let open: Vec<u32> = {
        let mut query = tx.prepare("SELECT attempt FROM runs WHERE task=?1 AND ended IS NULL")?;
        let rows = query.query_map([id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if open.is_empty() {
        return Ok(());
    }
    let mut lost: Vec<u32> = fact(tx, id, "runs.lost")?
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    lost.extend(open);
    lost.sort_unstable();
    lost.dedup();
    set_fact(tx, id, "runs.lost", &serde_json::to_string(&lost)?)
}

fn try_owner(dir: &Path, id: u32) -> Result<Option<File>> {
    let path = dir.join(format!("task-{id}.lock"));
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            meta.is_file() && path.canonicalize()? == path,
            "Invalid session lock"
        );
    }
    // A lock file that is gone (a board copied without it, a tidy-up) has no owner. It is made
    // again, so that the answer is "nobody holds this" and not a failure to list the board.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

// Read-only owner probe: never creates a missing lock file. Returns true when nobody owns it.
fn is_unowned_readonly(dir: &Path, id: u32) -> Result<bool> {
    let path = dir.join(format!("task-{id}.lock"));
    match path.symlink_metadata() {
        Ok(meta) => ensure!(
            meta.is_file() && path.canonicalize()? == path,
            "Invalid session lock"
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
    }
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(false)
        .truncate(false)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
    };
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// The title of a task added without one: the first line of its prompt that has words, as one
/// line of at most 60 characters, or `Untitled`. A line that is only a comment, such as the one
/// naming the handoff doc a prompt came from, is not a title.
pub fn prompt_title(prompt: &str) -> String {
    const MOST: usize = 60;
    let line = prompt
        .lines()
        .map(|line| {
            line.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .find(|line| {
            let comment = line.starts_with("<!--") && line.ends_with("-->");
            !comment && line.chars().any(char::is_alphanumeric)
        });
    match line {
        None => "Untitled".to_owned(),
        Some(line) if line.chars().count() <= MOST => line,
        Some(line) => {
            let kept: String = line.chars().take(MOST - 1).collect();
            format!("{}…", kept.trim_end())
        }
    }
}

// Ultracode is told only to a task of Claude's.
fn claude_alone(ultracode: &str, provider: &str) -> Result<()> {
    ensure!(
        ultracode.is_empty() || provider == "claude",
        "Ultracode is Claude Code's own, so only a task with --provider claude takes it"
    );
    Ok(())
}

fn one_line(text: &str, what: &str) -> Result<String> {
    let text = text.trim();
    ensure!(
        !text.chars().any(char::is_control),
        "Supply a one-line {what}"
    );
    Ok(text.to_owned())
}

impl crate::vault::VaultBoard for Board {
    fn project(&self) -> &Path {
        &self.project
    }

    fn pref(&self, key: &str) -> Result<Option<String>> {
        self.pref(key)
    }

    fn is_trusted(&self) -> Result<bool> {
        crate::home::trusted(self)
    }
}

impl crate::prune::Store for Board {
    fn rows(&mut self) -> Result<Vec<crate::prune::Row>> {
        Ok(self
            .snapshot()?
            .tasks
            .into_iter()
            .map(|t| crate::prune::Row {
                id: t.id,
                title: t.title,
                state: t.state,
                updated: t.updated,
                parent: t.parent,
            })
            .collect())
    }

    fn remove(&mut self, id: u32) -> Result<()> {
        self.delete(id)
    }
}

impl Board {
    pub fn init(project: &Path, limit: u32) -> Result<()> {
        let state = project.join(".entomatica");
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&state)
            .context("Cannot initialize .entomatica. An existing board is never replaced")?;
        // A project may not be Entomatica's own checkout. Keep its local state out of Git.
        File::create_new(state.join(".gitignore"))?.write_all(b"*\n")?;
        let db = connect(&state, true)?;
        journal(&db, true)?;
        db.execute_batch(&format!(
            "BEGIN IMMEDIATE; PRAGMA application_id = {APP_ID}; {BOARD_SCHEMA} PRAGMA user_version = {FORMAT};"
        ))?;
        db.execute("INSERT INTO settings(id,capacity) VALUES (1,?1)", [limit])?;
        db.execute_batch("COMMIT")?;
        Ok(())
    }

    pub fn open(project: &Path) -> Result<Self> {
        let state = project.join(".entomatica");
        local_dir(&state).context("Open the project root or run entomatica init first")?;
        let mut db = connect(&state, false)?;
        let app: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        ensure!(
            app == APP_ID,
            "Unrecognized board format. Existing data left in place"
        );
        // Outside any transaction: the journal cannot change inside one.
        journal(&db, true)?;
        upgrade(&mut db, &state)?;
        db.execute_batch(HOT_INDEXES)?;
        Ok(Self {
            project: project.into(),
            state,
            db,
        })
    }

    /// Open a board only if it is already in this command's format, for a caller that must not
    /// change a file it merely came across.
    pub fn current(project: &Path) -> Result<Option<Self>> {
        let state = project.join(".entomatica");
        if local_dir(&state).is_err() {
            return Ok(None);
        }
        let db = connect(&state, false)?;
        let app: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        if app != APP_ID || format(&db)? != FORMAT {
            return Ok(None);
        }
        journal(&db, false)?;
        Ok(Some(Self {
            project: project.into(),
            state,
            db,
        }))
    }

    /// The private folder beside the board file, for locks and session logs.
    pub fn state_dir(&self) -> &Path {
        &self.state
    }

    pub fn set_limit(&self, limit: u32) -> Result<()> {
        self.db
            .execute("UPDATE settings SET capacity=?1 WHERE id=1", [limit])?;
        Ok(())
    }

    /// Every how many turns a worktree task added from now on delivers its work. 0 is never.
    pub fn set_every(&self, turns: u32) -> Result<()> {
        self.db.execute(
            "INSERT INTO prefs(key,value) VALUES ('deliver',?1) ON CONFLICT(key) DO UPDATE SET value=?1",
            [turns.to_string()],
        )?;
        Ok(())
    }

    /// Have one task deliver its work every this many turns, or with 0 not by itself.
    pub fn set_deliver(&mut self, id: u32, turns: u32) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (isolated, state): (bool, String) = tx
            .query_row("SELECT isolated,state FROM tasks WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .context("Unknown task")?;
        if turns == 0 {
            tx.execute("DELETE FROM facts WHERE task=?1 AND key='deliver'", [id])?;
        } else {
            ensure!(
                isolated,
                "Task #{id} works in the project folder itself, so it has nothing to deliver"
            );
            ensure!(state != "done", "Task #{id} is done");
            set_fact(&tx, id, "deliver", &turns.to_string())?;
        }
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Decide in one short transaction whether a task's work goes to the project's branch now,
    /// and claim it: the count of turns since the last claim goes back to 0, and the session it
    /// was claimed in is kept, whatever the delivery then does. Two windows asking at once
    /// deliver once. Nothing is claimed while the session is writing. A refusal is an error.
    pub(crate) fn claim_delivery(&mut self, id: u32, asked: Asked) -> Result<Claimed> {
        let has_folder = crate::session::folder(&self.project, id).is_dir();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A turn held for its background work waits for its hold to end, which may have ended by
        // time since anyone looked.
        let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        background::release(&tx, Some(id), now)?;
        let mut t = tx
            .query_row(&format!("SELECT {COLUMNS} FROM tasks WHERE id=?1"), [id], task)
            .optional()?
            .context("Unknown task")?;
        fill_hold(&mut t, now);
        // As the snapshot reads a session whose owner is gone.
        if matches!(t.state.as_str(), "starting" | "running")
            && !t.ticket
            && try_owner(&self.state, id)?.is_some()
        {
            t.state = if over(&t.provider, &t.place, t.pid) {
                "review".to_owned()
            } else {
                "interrupted".to_owned()
            };
        }
        if asked == Asked::Due {
            let why = match due(&t, has_folder) {
                Due::Due => None,
                Due::Off(why) => Some(why.to_owned()),
                Due::Waiting(why) | Due::Writing(why) => Some(why),
            };
            if let Some(why) = why {
                return Ok(Claimed::NotDue(why));
            }
        } else {
            ensure!(
                t.isolated,
                "Task #{id} works in the project folder itself, so it has nothing to deliver"
            );
            ensure!(
                t.state != "done",
                "Task #{id} is done. Its work was brought in when it finished"
            );
            ensure!(
                has_folder,
                "Task #{id} has no folder. It has not been started, or its folder was removed"
            );
            if asked == Asked::Now {
                ensure!(
                    t.state != "interrupted",
                    "Task #{id}'s session was lost, and its program may still be writing. Resolve it first, or deliver what is written so far with  entomatica deliver {id} --anyway"
                );
                if matches!(t.state.as_str(), "starting" | "running") {
                    if let Some(what) = writing(&t) {
                        bail!(
                            "In task #{id}'s session {what}, so nothing was delivered. Deliver what is written so far with  entomatica deliver {id} --anyway"
                        );
                    }
                }
            }
        }
        let turns = t.counted.turns;
        if t.deliver.is_some() {
            let count = Count {
                turns,
                delivery_turns: 0,
                claimed_attempt: t.attempt,
            };
            set_fact(&tx, id, "delivery.count", &serde_json::to_string(&count)?)?;
        }
        tx.commit()?;
        Ok(Claimed::Go { turns })
    }

    /// Keep what the last delivery did or why it was refused, as the fact `delivery`, an event
    /// and a line of the timeline. Its `text` is the line.
    pub(crate) fn delivered(&mut self, id: u32, record: &serde_json::Value) -> Result<()> {
        let text = record["text"].as_str().unwrap_or_default().to_owned();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let there: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)", [id], |r| r.get(0))?;
        ensure!(there, "Task #{id} was deleted while its work was delivered");
        set_fact(&tx, id, "delivery", &record.to_string())?;
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'delivery',?2)",
            params![id, text],
        )?;
        add_step(&tx, id, &Step { text, fold: None })?;
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    fn check(&self, f: &Fields) -> Result<()> {
        for (value, what) in [
            (&f.provider, "provider"),
            (&f.model, "model"),
            (&f.effort, "effort"),
            (&f.account, "account"),
            (&f.permission, "permission mode"),
        ] {
            if let Some(v) = value {
                one_line(v, what)?;
            }
        }
        if let Some(place) = &f.place {
            ensure!(
                PLACES.contains(&place.as_str()),
                "A task opens in one of: {}",
                PLACES.join(", ")
            );
        }
        if let Some(word) = f.ultracode.as_deref().map(str::trim).filter(|word| !word.is_empty()) {
            ensure!(ULTRACODE.contains(&word), "Ultracode is one of: {}", ULTRACODE.join(", "));
        }
        if let Some(parent) = f.parent {
            let known: Option<u32> = self
                .db
                .query_row("SELECT id FROM tasks WHERE id=?1", [parent], |r| r.get(0))
                .optional()?;
            ensure!(known.is_some(), "Unknown parent task #{parent}");
        }
        for needed in f.after.iter().flatten() {
            let known: Option<u32> = self
                .db
                .query_row("SELECT id FROM tasks WHERE id=?1", [needed], |r| r.get(0))
                .optional()?;
            ensure!(known.is_some(), "Unknown task #{needed} to wait for");
        }
        if let Some(checks) = &f.checks {
            ensure!(checks.len() <= 20, "A task can have at most 20 checks");
            for command in checks {
                ensure!(
                    !one_line(command, "check")?.is_empty() && command.len() <= 2000,
                    "A check is one command line of at most 2,000 characters"
                );
            }
        }
        Ok(())
    }

    fn validate_modes(
        provider: &str,
        place: &str,
        model: &str,
        goal_mode: bool,
        swarm_mode: bool,
        agy_orchestrator: Option<&serde_json::Value>,
    ) -> Result<Option<serde_json::Value>> {
        if goal_mode {
            ensure!(
                matches!(provider, "codex" | "antigravity"),
                "Goal mode is only available for Codex and Antigravity tasks"
            );
            if provider == "codex" {
                ensure!(
                    place == "panel",
                    "Codex Goal mode requires Codex's panel (--place panel)"
                );
            }
        }
        if swarm_mode {
            ensure!(
                provider == "antigravity",
                "Swarm mode is only available for Antigravity tasks"
            );
        }
        if let Some(raw) = agy_orchestrator {
            let norm = crate::models::normalize_agy_orchestrator(raw)?;
            if let Some(norm) = norm {
                ensure!(
                    provider == "antigravity",
                    "Orchestrator planner/executor settings apply only to Antigravity tasks"
                );
                ensure!(
                    crate::models::is_antigravity_orchestrator(model),
                    "Orchestrator planner/executor settings apply only to Antigravity Orchestrator models"
                );
                return Ok(Some(norm));
            }
        }
        Ok(None)
    }

    /// Queue a task. With no title it is titled for its prompt, and is not named. `named` says
    /// that the title given was typed by someone, and not made for them.
    pub fn add(&mut self, title: Option<&str>, named: bool, isolated: bool, f: &Fields) -> Result<u32> {
        let named = named && title.is_some();
        let title = match title {
            Some(title) => one_line(title, "title")?,
            None => prompt_title(f.prompt.as_deref().unwrap_or_default()),
        };
        ensure!(!title.is_empty(), "Supply a one-line title");
        self.check(f)?;
        let text = |v: &Option<String>| v.clone().unwrap_or_default().trim().to_owned();
        let provider_str = text(&f.provider);
        let place_str = f.place.clone().unwrap_or_else(|| "terminal".into());
        let model_str = text(&f.model);
        let goal_mode = f.goal_mode == Some(true);
        let swarm_mode = f.swarm_mode == Some(true);
        let agy_orch = Self::validate_modes(
            &provider_str,
            &place_str,
            &model_str,
            goal_mode,
            swarm_mode,
            f.agy_orchestrator.as_ref().and_then(Option::as_ref),
        )?;
        let effort_str = if provider_str == "antigravity" && crate::models::is_antigravity_orchestrator(&model_str) {
            String::new()
        } else {
            text(&f.effort)
        };
        crate::codex_panel::one_sign_in(
            &provider_str,
            &place_str,
            &text(&f.account),
        )?;
        let ultracode = text(&f.ultracode);
        claude_alone(&ultracode, &text(&f.provider))?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A session that opens a task under a task that falls under a grant of delegation is held
        // to that grant's limits, and the task starts with a permission no wider than its parent's
        // or the session's own.
        let admitted = match (f.opener, f.parent) {
            (Some(opener), Some(parent)) => delegation::admit(&tx, parent, opener, f.permission.as_deref())?,
            _ => None,
        };
        let permission = match &admitted {
            Some((_, permission)) => permission.clone(),
            None => text(&f.permission),
        };
        // A task's number names its branch, its folder and its place in every record, so a number
        // is never given out twice: not after the newest task is deleted, and not while a folder
        // or a branch of that number is still there from a board that did not keep count.
        let used: u32 = tx.query_row("SELECT coalesce(max(id),0) FROM tasks", [], |r| r.get(0))?;
        let mut id = used.max(mark(&tx)?) + 1;
        while self
            .state
            .join("worktrees")
            .join(id.to_string())
            .symlink_metadata()
            .is_ok()
            || (isolated && crate::session::branched(&self.project, &format!("entomatica/{id}")))
        {
            id += 1;
        }
        tx.execute(
            "INSERT INTO tasks(id,title,isolated,state,prompt,provider,model,effort,account,permission,place,parent,created,needs)
             VALUES (?1,?2,?3,'queued',?4,?5,?6,?7,?8,?9,?10,?11,unixepoch(),?12)",
            params![
                id,
                title,
                isolated,
                f.prompt.clone().unwrap_or_default(),
                provider_str,
                model_str,
                effort_str,
                text(&f.account),
                permission,
                place_str,
                f.parent,
                listed(f.after.as_deref().unwrap_or_default()),
            ],
        )?;
        set_mark(&tx, id)?;
        if goal_mode {
            set_fact(&tx, id, "goal_mode", "1")?;
        }
        if swarm_mode {
            set_fact(&tx, id, "swarm_mode", "1")?;
        }
        if let Some(orch) = &agy_orch {
            set_fact(&tx, id, "agy.orchestrator", &orch.to_string())?;
        }
        if let Some(checks) = f.checks.as_ref().filter(|c| !c.is_empty()) {
            set_fact(&tx, id, "checks", &serde_json::to_string(checks)?)?;
        }
        if let Some(source) = &f.source {
            set_fact(&tx, id, "source", source)?;
        }
        if !ultracode.is_empty() {
            set_fact(&tx, id, "ultracode", &ultracode)?;
        }
        // Only a task nobody named has this fact, so a task added before it was kept is named.
        if !named {
            set_fact(&tx, id, "untitled", "1")?;
        }
        // Delivered by itself only when the user had turned that on before the task was added. A
        // subtask's work comes together with its parent's when the parent finishes.
        let deliver = every(&tx)?;
        if isolated && f.parent.is_none() && deliver > 0 {
            set_fact(&tx, id, "deliver", &deliver.to_string())?;
        }
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'added',?2)",
            params![id, title],
        )?;
        if let (Some((holder, _)), Some(opener)) = (&admitted, f.opener) {
            delegation::admitted(&tx, opener, *holder, id, &title)?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Change a task. A live session keeps what it started with, so while one runs, or is being
    /// started, only the title changes: it is the board's name for the task, and a session reads
    /// it only when it starts (Claude's `--name` for a new conversation). Returns whether a start
    /// scheduled after a reset was cancelled, because the task's sign-in changed.
    pub fn edit(&mut self, id: u32, title: Option<&str>, f: &Fields) -> Result<bool> {
        self.check(f)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (state, was_provider, was_account): (String, String, String) = tx
            .query_row("SELECT state,provider,account FROM tasks WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?
            .context("Unknown task")?;
        let starts = [
            &f.prompt,
            &f.provider,
            &f.model,
            &f.effort,
            &f.account,
            &f.permission,
            &f.ultracode,
            &f.place,
        ]
        .iter()
        .any(|v| v.is_some())
            || f.parent.is_some()
            || f.after.is_some()
            || f.checks.is_some()
            || f.goal_mode.is_some()
            || f.swarm_mode.is_some()
            || f.agy_orchestrator.is_some();
        ensure!(
            !(starts && matches!(state.as_str(), "starting" | "running")),
            "Task #{id} is in a session. Only its title can change until the session ends: stop it before changing how it starts"
        );
        if let Some(title) = title {
            let title = one_line(title, "title")?;
            ensure!(!title.is_empty(), "Supply a one-line title");
            tx.execute("UPDATE tasks SET title=?1 WHERE id=?2", params![title, id])?;
            // A title someone gave stays: the provider's own title no longer replaces it.
            tx.execute("DELETE FROM facts WHERE task=?1 AND key='untitled'", [id])?;
        }
        for (column, value) in [
            ("prompt", &f.prompt),
            ("provider", &f.provider),
            ("model", &f.model),
            ("effort", &f.effort),
            ("account", &f.account),
            ("permission", &f.permission),
            ("place", &f.place),
        ] {
            if let Some(v) = value {
                let v = if column == "prompt" { v.as_str() } else { v.trim() };
                tx.execute(
                    &format!("UPDATE tasks SET {column}=?1 WHERE id=?2"),
                    params![v, id],
                )?;
            }
        }
        if let Some(parent) = f.parent {
            ensure!(parent != id, "A task cannot be its own parent");
            tx.execute("UPDATE tasks SET parent=?1 WHERE id=?2", params![parent, id])?;
        }
        if let Some(after) = &f.after {
            // Two tasks that wait for each other would both wait for ever.
            let mut reach = after.clone();
            let mut seen = Vec::new();
            while let Some(next) = reach.pop() {
                ensure!(
                    next != id,
                    "Task #{id} cannot wait for a task that waits for it"
                );
                if seen.contains(&next) {
                    continue;
                }
                seen.push(next);
                let theirs: Option<String> = tx
                    .query_row("SELECT needs FROM tasks WHERE id=?1", [next], |r| r.get(0))
                    .optional()?;
                reach.extend(numbers(&theirs.unwrap_or_default()));
            }
            tx.execute(
                "UPDATE tasks SET needs=?1 WHERE id=?2",
                params![listed(after), id],
            )?;
        }
        // What the task now says of its provider, place, model and sign-in, taken together.
        let (provider, place, account, model): (String, String, String, String) = tx.query_row(
            "SELECT provider,place,account,model FROM tasks WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        crate::codex_panel::one_sign_in(&provider, &place, &account)?;
        // Ultracode is Claude Code's own, so a task moved to another provider is told nothing of it.
        let ultracode = f.ultracode.as_deref().unwrap_or_default().trim();
        claude_alone(ultracode, &provider)?;
        if !ultracode.is_empty() {
            set_fact(&tx, id, "ultracode", ultracode)?;
        } else if f.ultracode.is_some() || provider != "claude" {
            tx.execute("DELETE FROM facts WHERE task=?1 AND key='ultracode'", [id])?;
        }
        let prev_goal = fact(&tx, id, "goal_mode")?.as_deref() == Some("1");
        let prev_swarm = fact(&tx, id, "swarm_mode")?.as_deref() == Some("1");
        let prev_orch = fact(&tx, id, "agy.orchestrator")?
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .filter(serde_json::Value::is_object);
        let next_goal = match f.goal_mode {
            Some(v) => v,
            None => prev_goal && (provider == "antigravity" || (provider == "codex" && place == "panel")),
        };
        let next_swarm = match f.swarm_mode {
            Some(v) => v,
            None => prev_swarm && provider == "antigravity",
        };
        let next_orch_raw = match &f.agy_orchestrator {
            Some(v) => v.clone(),
            None => {
                if provider == "antigravity" && crate::models::is_antigravity_orchestrator(&model) {
                    prev_orch
                } else {
                    None
                }
            }
        };
        let next_orch = Self::validate_modes(
            &provider,
            &place,
            &model,
            next_goal,
            next_swarm,
            next_orch_raw.as_ref(),
        )?;
        if provider == "antigravity" && crate::models::is_antigravity_orchestrator(&model) {
            tx.execute("UPDATE tasks SET effort='' WHERE id=?1", [id])?;
        }
        if next_goal {
            set_fact(&tx, id, "goal_mode", "1")?;
        } else {
            tx.execute("DELETE FROM facts WHERE task=?1 AND key='goal_mode'", [id])?;
        }
        if next_swarm {
            set_fact(&tx, id, "swarm_mode", "1")?;
        } else {
            tx.execute("DELETE FROM facts WHERE task=?1 AND key='swarm_mode'", [id])?;
        }
        if let Some(orch) = &next_orch {
            set_fact(&tx, id, "agy.orchestrator", &orch.to_string())?;
        } else {
            tx.execute("DELETE FROM facts WHERE task=?1 AND key='agy.orchestrator'", [id])?;
        }
        // A reset belongs to the sign-in it was read on. A time the user gave stays.
        let mut cancelled = false;
        if provider != was_provider || account != was_account {
            let after_reset = fact(&tx, id, "schedule")?
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .is_some_and(|s| s["how"] == "after-reset");
            if after_reset {
                cancelled = unschedule(&tx, id, "cancelled: the task's sign-in changed")?;
            }
        }
        if let Some(checks) = &f.checks {
            if checks.is_empty() {
                tx.execute(
                    "DELETE FROM facts WHERE task=?1 AND key LIKE 'checks%'",
                    [id],
                )?;
            } else {
                set_fact(&tx, id, "checks", &serde_json::to_string(checks)?)?;
                tx.execute(
                    "DELETE FROM facts WHERE task=?1 AND key IN ('checks.state','checks.results')",
                    [id],
                )?;
            }
        }
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(cancelled)
    }

    /// Keep a start the user scheduled for a queued task that has no session running or being
    /// started. Nothing is started here. A schedule made before is replaced.
    pub fn schedule(&mut self, id: u32, schedule: &serde_json::Value) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: String = tx
            .query_row("SELECT state FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .context("Unknown task")?;
        ensure!(
            state == "queued",
            "Only a queued task that has not started can be scheduled. #{id} is {state}"
        );
        set_fact(&tx, id, "schedule", &schedule.to_string())?;
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'schedule',?2)",
            params![id, schedule.to_string()],
        )?;
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Forget a task's scheduled start, saying why in its record. Returns whether it had one.
    pub fn unschedule(&mut self, id: u32, why: &str) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let had = unschedule(&tx, id, why)?;
        if had {
            tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        }
        tx.commit()?;
        Ok(had)
    }

    /// Take a task's scheduled start for the caller to start it now, in one short transaction, so
    /// that of two windows that ask at once exactly one is answered yes. Yes only once its time
    /// has come, while it waits for no other task and a slot is free; then the schedule is gone.
    /// Any other answer changes nothing.
    pub fn take_schedule(&mut self, id: u32) -> Result<Taken> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (state, kept): (String, Option<String>) = tx
            .query_row(
                "SELECT state,(SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='schedule') FROM tasks WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context("Unknown task")?;
        let Some(at) = kept
            .filter(|_| state == "queued")
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|s| s["at"].as_i64())
        else {
            return Ok(Taken::Nothing);
        };
        let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        if at > now {
            return Ok(Taken::Early(u64::try_from(at).unwrap_or(0)));
        }
        if let Some(why) = Self::waits(&tx, id)? {
            return Ok(Taken::Waits(why));
        }
        let used: u32 = tx.query_row(
            "SELECT count(*) FROM tasks WHERE state IN ('starting','running')",
            [],
            |r| r.get(0),
        )?;
        if used >= capacity(&tx)? {
            return Ok(Taken::NoSlot);
        }
        unschedule(&tx, id, "taken: its time had come and a slot was free")?;
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(Taken::Yes)
    }

    /// Every run of a session on a sign-in this board has recorded, the oldest first.
    pub fn runs(&self) -> Result<Vec<Run>> {
        let mut query = self
            .db
            .prepare(
                "SELECT task,attempt,provider,dir,started,ended,EXISTS(SELECT 1 FROM facts f, json_each(CASE WHEN \
                 json_valid(f.value) THEN f.value ELSE '[]' END) j WHERE f.task=runs.task AND f.key='runs.lost' \
                 AND j.value=runs.attempt) FROM runs ORDER BY started,task,attempt",
            )?;
        let rows = query.query_map([], |r| {
            Ok(Run {
                task: r.get(0)?,
                provider: r.get(2)?,
                dir: r.get(3)?,
                started: r.get::<_, i64>(4)?.max(0) as u64,
                ended: r.get::<_, Option<i64>>(5)?.map(|at| at.max(0) as u64),
                lost: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// End every hold of a turn's background work whose time has come, and every wait for a panel
    /// that never opened, so that whoever reads the board first records it, once, and every reader
    /// after sees the same. The command has no timer: each reader calls this, and it writes only
    /// when a hold or a wait is over.
    pub fn release_holds(&mut self) -> Result<()> {
        let now: i64 = self.db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let unopened: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tickets WHERE claimed IS NULL AND issued < ?1-?2)",
            [now, TICKET_LIFE],
            |r| r.get(0),
        )?;
        if !unopened && !background::any_over(&self.db, now)? {
            return Ok(());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        background::release(&tx, None, now)?;
        return_unopened(&tx)?;
        tx.commit()?;
        Ok(())
    }

fn snapshot_inner(project: &Path, state: &Path, conn: &Connection, readonly: bool) -> Result<(Snapshot, Vec<u32>)> {
        let limit = capacity(conn)?;
        let deliver = every(conn)?;
        let now: i64 = conn.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let mut tasks: Vec<Task> = Vec::new();
        let mut occupied = 0;
        let mut closed = Vec::new();
        {
            let mut query = conn.prepare_cached(&format!("SELECT {COLUMNS} FROM tasks ORDER BY id"))?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let mut t = task(row)?;
                // What is said about a session's manner applies only while this command can see
                // the session: one that reports, has an owner and is not waiting for an editor.
                let stored = std::mem::take(&mut t.flag);
                if matches!(t.state.as_str(), "running" | "starting") {
                    occupied += 1;
                    if t.reports && !t.ticket {
                        t.flag = match t.began {
                            None if now - t.updated >= UNSTARTED => "quiet".to_owned(),
                            None => String::new(),
                            // Named, so that a word an older command stored says nothing.
                            Some(_) if matches!(stored.as_str(), "limited" | "billing" | "paused_repeating") => stored,
                            Some(_) if t.attention == "working" => crate::limits::rules::quiet(now - t.updated)
                                .map(str::to_owned)
                                .unwrap_or_default(),
                            Some(_) => String::new(),
                        };
                    }
                    // A crashed owner may have left a live child: the task then shows as
                    // interrupted and keeps its slot until that program ends or the user resolves
                    // it. A panel task waiting for an editor has no owner yet.
                    let unowned = if readonly {
                        !t.ticket && is_unowned_readonly(state, t.id)?
                    } else {
                        !t.ticket && try_owner(state, t.id)?.is_some()
                    };
                    if unowned {
                        if over(&t.provider, &t.place, t.pid) {
                            occupied -= 1;
                            closed.push(t.id);
                            t.state = "review".to_owned();
                            t.pid = None;
                            t.attention = String::new();
                        } else {
                            t.state = "interrupted".to_owned();
                        }
                        t.held = false;
                        t.flag = String::new();
                    }
                } else {
                    t.held = false;
                }
                fill_hold(&mut t, now);
                t.group = group(&t.state, &t.attention);
                if !matches!(t.group, "needs-input" | "review") {
                    t.said = None;
                }
                // A schedule belongs to a queued task. One left on any other is not shown.
                if t.state != "queued" {
                    t.schedule = None;
                }
                if let Some(schedule) = t.schedule.as_mut().filter(|s| s.is_object()) {
                    let at = schedule["at"].as_i64().unwrap_or(0);
                    schedule["due"] = serde_json::json!(at <= now);
                }
                if t.deliver.is_some() {
                    let has_folder = crate::session::folder(project, t.id).is_dir();
                    match due(&t, has_folder) {
                        Due::Due => t.delivery_due = true,
                        Due::Writing(what) => t.delivery_waits = Some(sentence(&what)),
                        Due::Off(_) | Due::Waiting(_) => {}
                    }
                }
                tasks.push(t);
            }
        }
        // A task that waits for others is ready once each of them is done. One that was deleted
        // no longer holds anything back.
        let unfinished: HashSet<u32> = tasks
            .iter()
            .filter(|t| t.state != "done")
            .map(|t| t.id)
            .collect();
        for t in &mut tasks {
            t.ready = !t.needs.iter().any(|n| unfinished.contains(n));
        }
        // A grant is shown with how much of each limit the tasks opened under it use. A lost
        // session still holds its slot, so it counts as running.
        if tasks.iter().any(|t| t.delegation.is_some()) {
            let all: Vec<(u32, Option<u32>, String)> = tasks
                .iter()
                .map(|t| {
                    let state = if t.state == "interrupted" { "running".to_owned() } else { t.state.clone() };
                    (t.id, t.parent, state)
                })
                .collect();
            let marked: HashMap<u32, Option<u32>> =
                tasks.iter().map(|t| (t.id, t.delegated_under)).collect();
            for t in &mut tasks {
                if let Some(kept) = t.delegation.take().filter(|kept| delegation::counts(conn, kept)) {
                    let under: Vec<(u32, String, u32)> = delegation::descendants(&all, t.id)
                        .into_iter()
                        .filter(|(id, _, _)| marked.get(id).copied().flatten() == Some(t.id))
                        .collect();
                    t.delegation = Some(delegation::shown(&kept, &under, limit));
                }
            }
        }
        Ok((
            Snapshot {
                version: 1,
                limit,
                deliver,
                occupied,
                tasks,
            },
            closed,
        ))
    }

    pub fn snapshot_readonly(&self) -> Result<Snapshot> {
        let (snapshot, _) = Self::snapshot_inner(&self.project, &self.state, &self.db, true)?;
        Ok(snapshot)
    }

    pub fn snapshot(&mut self) -> Result<Snapshot> {
        self.release_holds()?;
        let tx = self.db.transaction()?;
        let (snapshot, closed) = Self::snapshot_inner(&self.project, &self.state, &tx, false)?;
        tx.commit()?;
        if closed.is_empty() {
            return Ok(snapshot);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in closed {
            settle(&tx, &self.state, id)?;
        }
        // Read again, for what an owner recorded in the meantime.
        let (snapshot, _) = Self::snapshot_inner(&self.project, &self.state, &tx, false)?;
        tx.commit()?;
        Ok(snapshot)
    }

    pub fn task(&mut self, id: u32) -> Result<Task> {
        self.snapshot()?
            .tasks
            .into_iter()
            .find(|t| t.id == id)
            .context("Unknown task")
    }

    pub fn change(&mut self, id: u32, command: &str) -> Result<&'static str> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old: String = tx
            .query_row("SELECT state FROM tasks WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .context("Unknown task")?;
        // A panel task no editor has opened yet has not started anything, so it can go straight back.
        let unopened: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tickets WHERE task=?1 AND claimed IS NULL)",
            [id],
            |r| r.get(0),
        )?;
        let next = match (command, old.as_str()) {
            // The user may decide a task is finished without running it again. A session that
            // runs, is being started or was lost and not resolved is still "starting" or
            // "running" here, and is refused below.
            ("done", "review" | "queued" | "failed") => "done",
            ("done", "starting" | "running") => bail!(
                "Task #{id} is in a session. Mark it done once the session has ended: stop it, or, if it was lost, confirm that it stopped with  entomatica resolve {id}"
            ),
            // Work that has been brought into the project is done, whatever its session came to.
            ("finish", "queued" | "review" | "failed" | "done") => "done",
            ("requeue", "review" | "failed" | "done") => "queued",
            ("requeue", "starting") if unopened => "queued",
            ("resolve", "starting" | "running") => {
                ensure!(
                    try_owner(&self.state, id)?.is_some(),
                    "Task still has a live owner. Use its terminal"
                );
                "review"
            }
            _ => bail!("Cannot {command} task #{id} while it is {old}"),
        };
        tx.execute(
            "UPDATE tasks SET state=?1,updated=unixepoch(),pid=NULL,attention='',
             exit_code=CASE WHEN ?1='queued' THEN NULL ELSE exit_code END,
             stopped=CASE WHEN ?1='queued' THEN 0 ELSE stopped END WHERE id=?2",
            params![next, id],
        )?;
        tx.execute("DELETE FROM endpoints WHERE task=?1", [id])?;
        tx.execute("DELETE FROM tickets WHERE task=?1", [id])?;
        tx.execute("DELETE FROM facts WHERE task=?1 AND key='background'", [id])?;
        if command == "resolve" {
            lose_runs(&tx, id)?;
        }
        tx.execute(
            "UPDATE runs SET ended=unixepoch() WHERE task=?1 AND ended IS NULL",
            [id],
        )?;
        // A task that is done starts no more.
        if next == "done" {
            tx.execute("DELETE FROM facts WHERE task=?1 AND key='schedule'", [id])?;
        }
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'state',?2)",
            params![id, next],
        )?;
        if command == "resolve" {
            delegation::settled(&tx, id, "lost its session, which the user confirmed has stopped (Review)")?;
        }
        tx.commit()?;
        Ok(next)
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.db
    }

    pub(crate) fn conn_mut(&mut self) -> &mut Connection {
        &mut self.db
    }

    /// Remove a task that is not in a session. Its worktree and branch are left alone.
    pub fn delete(&mut self, id: u32) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: String = tx
            .query_row("SELECT state FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .context("Unknown task")?;
        ensure!(
            !matches!(state.as_str(), "starting" | "running"),
            "Task #{id} is in a session. Stop it first"
        );
        // Preserve Done-card search tombstone only after validating the task can be deleted (F181).
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='done_index')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            let now_ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            let _ = crate::search_index::mark_deleted(&tx, id, now_ts);
        }
        // The newest event is never removed, so that an event's number is never used twice and a
        // client that reads on from the last number it saw misses nothing. One line saying the
        // task is gone is written first and kept. The line kept for an earlier deletion can go.
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'deleted','')",
            [id],
        )?;
        let kept = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM events WHERE (task=?1 OR kind='deleted') AND id<?2",
            params![id, kept],
        )?;
        for table in ["notes", "endpoints", "tickets", "turns", "facts"] {
            tx.execute(&format!("DELETE FROM {table} WHERE task=?1"), [id])?;
        }
        tx.execute("UPDATE tasks SET parent=NULL WHERE parent=?1", [id])?;
        // The number stays taken: its branch and folder may still be there.
        set_mark(&tx, id)?;
        tx.execute("DELETE FROM tasks WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    // Why a queued task may not start yet, if it waits for others.
    fn waits(db: &Connection, id: u32) -> Result<Option<String>> {
        let needs: Option<String> = db
            .query_row("SELECT needs FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .optional()?;
        let mut open = Vec::new();
        for needed in numbers(&needs.unwrap_or_default()) {
            let state: Option<String> = db
                .query_row("SELECT state FROM tasks WHERE id=?1", [needed], |r| r.get(0))
                .optional()?;
            if state.is_some_and(|s| s != "done") {
                open.push(format!("#{needed}"));
            }
        }
        Ok((!open.is_empty()).then(|| {
            format!(
                "Task #{id} waits for {}, which {} not done. Nothing was started",
                open.join(", "),
                if open.len() == 1 { "is" } else { "are" }
            )
        }))
    }

    pub fn claim(&mut self, chosen: Option<u32>) -> Result<Claim> {
        // Serialize only the admission decision. No lock on SQLite is held while a program runs.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let used: u32 = tx.query_row(
            "SELECT count(*) FROM tasks WHERE state IN ('starting','running')",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            used < capacity(&tx)?,
            "No free slot. Check running and interrupted tasks with entomatica list"
        );
        if let Some(id) = chosen {
            if let Some(why) = Self::waits(&tx, id)? {
                bail!("{why}");
            }
        }
        // The next task is the oldest queued one that waits for nothing still open. A subtask's
        // folder starts from its parent's branch only when the parent has a folder of its own.
        // A task named by number starts now, whatever was scheduled for it.
        let (id,isolated,attempt,parent): (u32,bool,u32,Option<u32>) = tx.query_row(
            &format!("SELECT id,isolated,attempt+1,
                CASE WHEN EXISTS(SELECT 1 FROM tasks p WHERE p.id=tasks.parent AND p.isolated=1) THEN parent END
             FROM tasks WHERE state='queued' AND (?1 IS NULL OR id=?1) AND {READY}
             AND (?1 IS NOT NULL OR {NOT_WAITING}) ORDER BY id LIMIT 1"),
            [chosen], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        ).optional()?.context("No matching queued task. Nothing was started")?;
        // A queued task has no session. One that ended a moment ago may still be held by the
        // process that ran it, for the instant between recording the end and letting go.
        let mut owner = try_owner(&self.state, id)?;
        for _ in 0..10 {
            if owner.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            owner = try_owner(&self.state, id)?;
        }
        let owner = owner.context("Another terminal already owns this task")?;
        tx.execute(
            &format!("UPDATE tasks SET state='starting',attempt=?1,updated=unixepoch(),pid=NULL,exit_code=NULL,
             attention='',line='',stopped=0,{FRESH} WHERE id=?2"),
            params![attempt, id],
        )?;
        tx.execute("DELETE FROM endpoints WHERE task=?1", [id])?;
        tx.execute("DELETE FROM tickets WHERE task=?1", [id])?;
        tx.execute("DELETE FROM facts WHERE task=?1 AND key='limit'", [id])?;
        unschedule(&tx, id, "started")?;
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'state','starting')",
            [id],
        )?;
        tx.commit()?;
        Ok(Claim {
            id,
            isolated,
            attempt,
            parent,
            _owner: owner,
        })
    }

    /// Record that the session's program is running. `planned` says the command started the
    /// task's own provider itself. Claude and Codex are then started with hooks that tell the
    /// board what the session is doing, so that silence from one of them means something.
    pub fn running(&self, lease: &Claim, pid: u32, planned: bool) -> Result<()> {
        let count = self.db.execute(
            "UPDATE tasks SET state='running',pid=?1,reports=(?4 AND provider IN ('claude','codex')),
             updated=unixepoch() WHERE id=?2 AND attempt=?3 AND state='starting'",
            params![pid,lease.id,lease.attempt,planned],
        )?;
        ensure!(count == 1, "Session ownership changed during startup");
        self.record(lease.id, "state", "running")?;
        // The run on the task's sign-in, for what its windows moved meanwhile: when the program
        // is the task's own provider, started from here or by an editor's panel. A program the
        // user named runs on no known sign-in.
        let (provider, account, place): (String, String, String) = self.db.query_row(
            "SELECT provider,account,place FROM tasks WHERE id=?1",
            [lease.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if !provider.is_empty() && (planned || place == "panel") {
            if let Ok(dir) = crate::limits::of(&provider, &account) {
                self.db.execute(
                    "INSERT OR REPLACE INTO runs(task,attempt,provider,dir,started) VALUES (?1,?2,?3,?4,unixepoch())",
                    params![lease.id, lease.attempt, provider, dir],
                )?;
            }
        }
        Ok(())
    }

    /// Record how a session ended. A stop the user asked for is not a failure.
    pub fn finished(&self, lease: &Claim, code: Option<i32>) -> Result<()> {
        self.ended(lease, code, None)
    }

    /// The same, with what the record of events says of the end in place of the exit code.
    pub fn ended(&self, lease: &Claim, code: Option<i32>, said: Option<&str>) -> Result<()> {
        // A turn held for its background work is over with its session.
        let held: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND attempt=?2 AND attention='background' AND state IN ('starting','running'))",
            params![lease.id, lease.attempt],
            |r| r.get(0),
        )?;
        let count = self.db.execute(
            "UPDATE tasks SET state=CASE WHEN ?1=0 OR stopped=1 THEN 'review' ELSE 'failed' END,
             pid=NULL,exit_code=?1,attention='',updated=unixepoch()
             WHERE id=?2 AND attempt=?3 AND state IN ('starting','running')",
            params![code, lease.id, lease.attempt],
        )?;
        ensure!(count == 1, "Session ownership changed during exit");
        self.db.execute("DELETE FROM facts WHERE task=?1 AND key='background'", [lease.id])?;
        if held {
            self.record(lease.id, "background", "ended: its session ended")?;
        }
        self.db.execute(
            "DELETE FROM endpoints WHERE task=?1 AND attempt=?2",
            params![lease.id, lease.attempt],
        )?;
        self.db.execute(
            "UPDATE runs SET ended=unixepoch() WHERE task=?1 AND attempt=?2 AND ended IS NULL",
            params![lease.id, lease.attempt],
        )?;
        let text = match said {
            Some(said) => said.to_owned(),
            None => code.map_or_else(|| "no exit code".to_owned(), |n| format!("exit {n}")),
        };
        self.record(lease.id, "exit", &text)?;
        // The task that opened it under a grant is told how it ended.
        let (state, stopped): (String, bool) = self.db.query_row(
            "SELECT state,stopped FROM tasks WHERE id=?1",
            [lease.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let how = match (state.as_str(), stopped) {
            (_, true) => "was stopped, and its session ended (Review)".to_owned(),
            ("review", false) => "ended its session (Review)".to_owned(),
            _ => format!("failed: its session ended with {text} (Failed)"),
        };
        delegation::settled(&self.db, lease.id, &how)?;
        Ok(())
    }

    /// Whether the user asked for this attempt's session to end. A request belongs to its
    /// attempt: every new attempt starts without one.
    pub fn stop_asked(&self, id: u32, attempt: u32) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT stopped FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running')",
                params![id, attempt],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Say that the process that owns this attempt looks in the board for a stop request: one
    /// that waits on a provider's program in a terminal (`terminal`), in Claude Code's panel
    /// (`claude`), or a Codex or an Antigravity panel task's owner (`codex`, `antigravity`). Kept with the attempt, so
    /// a later attempt is never taken for one that listens.
    pub fn listens(&self, lease: &Claim, owner: &str) -> Result<()> {
        set_fact(&self.db, lease.id, "stop.listens", &format!("{} {owner}", lease.attempt))
    }

    /// Whether this task's session runs in Claude Code's panel, by the word of the process that
    /// owns it (`listens`).
    pub fn in_claude_panel(&self, task: &Task) -> Result<bool> {
        Ok(task.state == "running"
            && fact(&self.db, task.id, "stop.listens")?.is_some_and(|said| said == format!("{} claude", task.attempt)))
    }

    /// Say that the process that owns this attempt also looks in the board for a line of the
    /// user's, and gives it to the session as their next prompt: `entomatica-claude`, which holds
    /// the input of a conversation in Claude Code's panel. Kept with the attempt, so that a session
    /// an earlier version opened is never left a line nobody takes.
    pub fn takes_lines(&self, lease: &Claim) -> Result<()> {
        set_fact(&self.db, lease.id, "line.taker", &lease.attempt.to_string())
    }

    /// Leave a line of the user's for a session in Claude Code's panel. Its owner finds it on its
    /// next look at the board (`line_left`), at least once a second. Refused unless the session's
    /// turn is over: a line would not answer what it asks, and would cut into a turn under way.
    pub fn leave_line(&mut self, id: u32, text: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (attempt, attention, stopped): (u32, String, bool) = tx
            .query_row(
                "SELECT attempt,attention,stopped FROM tasks WHERE id=?1 AND state='running'",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .with_context(|| format!("Task #{id} has no session"))?;
        ensure!(!stopped, "Task #{id} is stopping");
        ensure!(attention != "asked", "Task #{id} is waiting for your answer. Give it in its panel");
        ensure!(attention == "idle", "Task #{id} is at work. It takes a line once its turn is over");
        ensure!(
            fact(&tx, id, "line.taker")?.is_some_and(|taker| taker == attempt.to_string()),
            "Task #{id}'s conversation was opened by an earlier version of entomatica, which takes no line from the board"
        );
        // One left for an earlier attempt is nobody's, and this one takes its place.
        let waits: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM facts WHERE task=?1 AND key='line.left' AND json_extract(value,'$.attempt')=?2)",
            params![id, attempt],
            |r| r.get(0),
        )?;
        ensure!(!waits, "Another line is on its way to task #{id}");
        let left = serde_json::json!({ "attempt": attempt, "text": text });
        set_fact(&tx, id, "line.left", &left.to_string())?;
        tx.commit()?;
        Ok(())
    }

    /// The line left for this attempt's session, for its owner. It is taken by being removed, so
    /// that it goes in at most once, and never after it was taken back.
    pub fn line_left(&self, id: u32, attempt: u32) -> Result<Option<String>> {
        // Looked for every half second, and only looked at while there is none: removing takes the
        // board's one place for a writer.
        if fact(&self.db, id, "line.left")?.is_none() {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row(
                "DELETE FROM facts WHERE task=?1 AND key='line.left' AND json_extract(value,'$.attempt')=?2
                 RETURNING json_extract(value,'$.text')",
                params![id, attempt],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Take back the line left for a task. False once its session has it.
    pub fn take_line_back(&self, id: u32) -> Result<bool> {
        Ok(self
            .db
            .execute("DELETE FROM facts WHERE task=?1 AND key='line.left'", [id])?
            == 1)
    }

    /// Ask the process that owns a session that has no pipe to end it: one in the foreground of a
    /// terminal, one in Claude Code's panel, or an Antigravity panel task, run by an editor
    /// window. The request is kept with the attempt (`stopped`). The owner finds it on its next
    /// look at the board, at least once a second, ends the program, or passes the request to the
    /// window, and records the end. A new attempt starts without it. Refused when no owner that
    /// listens is alive: a task no window has opened yet is taken back with requeue, and one
    /// whose owner has gone is resolved. Returns which kind of owner was asked.
    pub fn ask_stop(&mut self, id: u32) -> Result<&'static str> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (state, attempt, unopened, opened, held, provider, listens): (String, u32, bool, bool, bool, String, Option<String>) = tx
            .query_row(
                "SELECT state,attempt,
                 EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NULL),
                 EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NOT NULL),
                 EXISTS(SELECT 1 FROM endpoints e WHERE e.task=tasks.id AND e.attempt=tasks.attempt),
                 provider,
                 (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='stop.listens')
                 FROM tasks WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?
            .context("Unknown task")?;
        ensure!(
            matches!(state.as_str(), "starting" | "running"),
            "Task #{id} has no session. It is {state}"
        );
        ensure!(
            !unopened,
            "Task #{id} is waiting for an editor to open it. It returns to Queued by itself after two minutes, or now with  entomatica requeue {id}"
        );
        // Which owner says it listens, for this attempt. An Antigravity panel task opened by
        // 0.13.0, which did not say so, listens all the same.
        let owner = match listens.as_deref().and_then(|v| v.split_once(' ')) {
            Some((at, "terminal")) if at == attempt.to_string() => "terminal",
            Some((at, "claude")) if at == attempt.to_string() => "claude",
            Some((at, "antigravity")) if at == attempt.to_string() => "antigravity",
            Some((at, "codex")) if at == attempt.to_string() => "codex",
            _ if opened && provider == "antigravity" => "antigravity",
            _ => "",
        };
        if try_owner(&self.state, id)?.is_some() {
            match owner {
                "antigravity" => bail!(
                    "Task #{id} has no owner: the editor window that had it has gone. Confirm that its conversation has stopped in Antigravity's panel, then  entomatica resolve {id}"
                ),
                "codex" => bail!(
                    "Task #{id} has no owner: the process that ran it for Codex's panel has gone. Confirm in Codex's panel that its turn has stopped, then  entomatica resolve {id}"
                ),
                "claude" => bail!(
                    "Task #{id} has no owner: the process that ran it for Claude Code's panel has gone. Confirm that its conversation has stopped, then  entomatica resolve {id}"
                ),
                _ => bail!(
                    "Task #{id} has no owner: the process that ran its session has gone. Confirm that its program has stopped, then  entomatica resolve {id}"
                ),
            }
        }
        ensure!(
            !held,
            "Task #{id} is held by a session holder, which is stopped through its pipe. Try  entomatica stop {id}  again"
        );
        ensure!(
            !owner.is_empty(),
            "Task #{id} cannot take a stop from the board: it is still starting, or it was started by an earlier version of entomatica. Try again in a moment, or type and stop it in its own terminal"
        );
        tx.execute(
            "UPDATE tasks SET stopped=1,updated=unixepoch() WHERE id=?1 AND attempt=?2",
            params![id, attempt],
        )?;
        let asked = match owner {
            "antigravity" => "asked of the editor window",
            "claude" => "asked of the process that runs its conversation in Claude Code's panel",
            "codex" => "asked of the process that runs its conversation in Codex's panel",
            _ => "asked of the command that runs it in its terminal",
        };
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'stop',?2)",
            params![id, asked],
        )?;
        tx.commit()?;
        Ok(owner)
    }

    /// Make a conversation the task's own for the attempt in a session, unless another task has
    /// it. False, having changed nothing, when it is another task's or the attempt is over.
    pub fn own_conversation(&mut self, id: u32, attempt: u32, conversation: &str) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let theirs: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id<>?1 AND session=?2)",
            params![id, conversation],
            |r| r.get(0),
        )?;
        if theirs {
            return Ok(false);
        }
        let changed = tx.execute(
            "UPDATE tasks SET session=?1,updated=unixepoch() WHERE id=?2 AND attempt=?3 AND state IN ('starting','running')",
            params![conversation, id, attempt],
        )?;
        if changed != 1 {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'conversation',?2)",
            params![id, conversation],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Note that the user asked for this session to end, before it is ended.
    pub fn stopping(&self, lease: &Claim) -> Result<()> {
        self.stopping_as(lease, "")
    }

    /// The same, with why, for the record of events.
    pub fn stopping_as(&self, lease: &Claim, why: &str) -> Result<()> {
        self.db.execute(
            "UPDATE tasks SET stopped=1,updated=unixepoch() WHERE id=?1 AND attempt=?2",
            params![lease.id, lease.attempt],
        )?;
        self.record(lease.id, "stop", why)?;
        Ok(())
    }

    pub fn publish(&self, lease: &Claim, endpoint: &Endpoint) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO endpoints(task,attempt,name,token) VALUES (?1,?2,?3,?4)",
            params![lease.id, lease.attempt, endpoint.name, endpoint.token],
        )?;
        Ok(())
    }

    /// How to reach the command that holds this task's session, if one does.
    pub fn endpoint(&self, id: u32) -> Result<Endpoint> {
        let state: String = self
            .db
            .query_row("SELECT state FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .context("Unknown task")?;
        ensure!(
            matches!(state.as_str(), "starting" | "running"),
            "Task #{id} has no session. It is {state}"
        );
        self.db
            .query_row(
                "SELECT e.name,e.token FROM endpoints e JOIN tasks t ON t.id=e.task AND t.attempt=e.attempt WHERE e.task=?1",
                [id],
                |r| {
                    Ok(Endpoint {
                        name: r.get(0)?,
                        token: r.get(1)?,
                    })
                },
            )
            .optional()?
            .with_context(|| {
                format!("Task #{id} runs in its own terminal. Type and stop it there")
            })
    }

    pub fn record(&self, id: u32, kind: &str, data: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,?2,?3)",
            params![id, kind, data],
        )?;
        Ok(())
    }

    pub fn events(&self, id: Option<u32>, after: i64, limit: u32) -> Result<Vec<Event>> {
        let mut query = self.db.prepare(
            "SELECT id,task,at,kind,data FROM events WHERE (?1 IS NULL OR task=?1) AND id>?2 ORDER BY id LIMIT ?3",
        )?;
        let rows = query.query_map(params![id, after, limit], |r| {
            Ok(Event {
                id: r.get(0)?,
                task: r.get(1)?,
                at: r.get(2)?,
                kind: r.get(3)?,
                data: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One task's newest `limit` events, oldest first: a walk back along the task's index that
    /// never reads the rest of its history.
    pub fn recent_events(&self, id: u32, limit: u32) -> Result<Vec<Event>> {
        let mut query = self.db.prepare(
            "SELECT id,task,at,kind,data FROM (SELECT id,task,at,kind,data FROM events WHERE task=?1 ORDER BY id DESC LIMIT ?2) ORDER BY id",
        )?;
        let rows = query.query_map(params![id, limit], |r| {
            Ok(Event {
                id: r.get(0)?,
                task: r.get(1)?,
                at: r.get(2)?,
                kind: r.get(3)?,
                data: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The moments of one task's events that fall in its newest `buckets` slots of `width`
    /// seconds, newest first, each with whether it was an error, and whether any event is older
    /// than that window. Only a time and a flag are read for each, and the walk back along the
    /// task's index stops at the first event before the window, so a long history costs nothing.
    /// Events are numbered in the order they were written, at the time they were written; a
    /// clock set back while a session ran can only shorten the window, never widen it.
    pub fn activity_window(&self, id: u32, width: i64, buckets: i64) -> Result<(Vec<(i64, bool)>, bool)> {
        let mut query = self.db.prepare(
            "SELECT at,(kind='error' OR (kind='state' AND data='failed')) FROM events WHERE task=?1 ORDER BY id DESC",
        )?;
        let mut rows = query.query([id])?;
        let (mut points, mut older, mut from) = (Vec::new(), false, None::<i64>);
        while let Some(row) = rows.next()? {
            let at: i64 = row.get(0)?;
            let error: bool = row.get(1)?;
            let start = *from.get_or_insert_with(|| {
                at.div_euclid(width.max(1)).saturating_sub(buckets.max(1) - 1).saturating_mul(width.max(1))
            });
            if at < start {
                older = true;
                break;
            }
            points.push((at, error));
        }
        Ok((points, older))
    }

    /// The direct children of a task, by id, as lanes show them: one query on the tasks that
    /// name it as their parent, never a snapshot of the whole board. A session whose owner has
    /// gone is shown as over or as interrupted, as the snapshot shows it.
    pub fn children(&self, parent: u32) -> Result<Vec<Child>> {
        let mut query = self.db.prepare(
            "SELECT id,parent,title,state,attention,line,
             EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.attempt=tasks.attempt AND k.claimed IS NULL),
             provider,place,pid
             FROM tasks WHERE parent=?1 ORDER BY id",
        )?;
        let rows = query.query_map([parent], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, Option<u32>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, bool>(6)?,
                (r.get::<_, String>(7)?, r.get::<_, String>(8)?, r.get::<_, Option<u32>>(9)?),
            ))
        })?;
        let mut kids = Vec::new();
        for row in rows {
            let (id, parent, title, mut state, mut attention, line, ticket, (provider, place, pid)) = row?;
            if matches!(state.as_str(), "starting" | "running") && !ticket && try_owner(&self.state, id)?.is_some() {
                if over(&provider, &place, pid) {
                    state = "review".to_owned();
                    attention = String::new();
                } else {
                    state = "interrupted".to_owned();
                }
            }
            let group = group(&state, &attention);
            kids.push(Child { id, parent, title, state, group, line });
        }
        Ok(kids)
    }

    /// A start that did not happen because the account cannot be billed (F217): kept on the task
    /// as a `billing` event and as its limit note, marked as billing so that it is never taken
    /// for a usage limit, and never written to the sign-in's limit notes.
    pub fn billing_at_start(&self, id: u32, line: &str) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'billing',?2)",
            params![id, line],
        )?;
        tx.execute(
            "INSERT INTO facts(task,key,value) VALUES (?1,'limit',json_object('text',?2,'at',unixepoch(),'kind','billing'))
             ON CONFLICT(task,key) DO UPDATE SET value=excluded.value",
            params![id, line],
        )?;
        tx.execute("UPDATE tasks SET flag='billing' WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// What is needed to find a task's own transcript without a snapshot: its provider, the
    /// conversation's name, its account, and whether it works in a worktree of its own.
    pub fn transcript_source(&self, id: u32) -> Result<Option<(String, String, String, bool)>> {
        Ok(self
            .db
            .query_row(
                "SELECT provider,session,account,isolated FROM tasks WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?)
    }

    pub fn last_event(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row("SELECT coalesce(max(id),0) FROM events", [], |r| r.get(0))?)
    }

    /// The newest events, oldest first. Ids have gaps where a task was deleted, so the count is
    /// taken from the rows themselves.
    pub fn latest(&self, limit: u32) -> Result<Vec<Event>> {
        let after: i64 = self.db.query_row(
            "SELECT coalesce(min(id),1)-1 FROM (SELECT id FROM events ORDER BY id DESC LIMIT ?1)",
            [limit],
            |r| r.get(0),
        )?;
        self.events(None, after, limit)
    }

    /// Changes whenever another connection commits to the board, which is far cheaper to ask
    /// than a snapshot.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self.db.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    /// What a session reports about itself through one call of its provider's hooks: whether it
    /// is working, asking or done with its turn, the prompt it was given, the reply that ended a
    /// turn, and what it used. All of it is recorded together. A report from an earlier attempt at
    /// the task is ignored. Returns whether the report was taken.
    pub fn hooked(&mut self, id: u32, attempt: u32, h: &Hooked) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !take(&tx, id, attempt, h)? {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }

    /// Record what was read of a session's own record, in order, and where the reading got to
    /// (a fact: its key and value), all in one transaction: a read that is recorded is never read
    /// again, and one that is not is read again. `attach` makes a conversation the task's own,
    /// unless another task already has it. Returns false, having recorded nothing, when the task
    /// is not in a session of this attempt or the conversation is another task's.
    pub fn polled(
        &mut self,
        id: u32,
        attempt: u32,
        reports: &[Hooked],
        position: (&str, &str),
        attach: Option<&str>,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let running: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running'))",
            params![id, attempt],
            |r| r.get(0),
        )?;
        if !running {
            return Ok(false);
        }
        if let Some(conversation) = attach {
            let theirs: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE id<>?1 AND session=?2)",
                params![id, conversation],
                |r| r.get(0),
            )?;
            if theirs {
                return Ok(false);
            }
            tx.execute("UPDATE tasks SET session=?1 WHERE id=?2", params![conversation, id])?;
        }
        for h in reports {
            if !take(&tx, id, attempt, h)? {
                return Ok(false);
            }
        }
        set_fact(&tx, id, position.0, position.1)?;
        // From now on the session is heard from, and what is said of its manner applies.
        tx.execute(
            "UPDATE tasks SET reports=1,began=coalesce(began,unixepoch()) WHERE id=?1",
            [id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Add a line to the timeline of a task that is in a session of this attempt, and nothing
    /// else. Returns whether it was added.
    pub fn stepped(&mut self, id: u32, attempt: u32, step: &Step) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let running: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running'))",
            params![id, attempt],
            |r| r.get(0),
        )?;
        if !running {
            return Ok(false);
        }
        add_step(&tx, id, step)?;
        tx.commit()?;
        Ok(true)
    }
}

// The permissions this attempt's sub-agents wait for, and what the task was doing beside them. The
// main session may say nothing for minutes while its sub-agents work, so a sub-agent's request is
// over when that sub-agent goes on: the call it asked for ran, a call it began later ran (the
// request was refused), or it stopped. A call that began before the request ran beside it and says
// nothing of it. Returns the attention and line the task goes back to when the last such request
// is over and nothing of the main session's own is being asked.
fn inner_asks(
    tx: &rusqlite::Transaction,
    id: u32,
    attempt: u32,
    h: &Hooked,
    before: (&str, &str),
    told: (Option<&str>, Option<&str>),
) -> Result<Option<(String, String)>> {
    const KEY: &str = "asks.inner";
    let kept = fact(tx, id, KEY)?
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(|kept| kept["attempt"].as_u64() == Some(u64::from(attempt)))
        .unwrap_or_default();
    let mut waiting = kept["waiting"].as_array().cloned().unwrap_or_default();
    let text = |key: &str| kept[key].as_str().unwrap_or_default().to_owned();
    let (mut was, mut said) = (text("was"), text("line"));
    let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
    let mut over = false;
    if let (Some(who), Some(call)) = (h.who, &h.asks) {
        if before.0 != "asked" || waiting.is_empty() {
            was = if before.0.is_empty() { "working" } else { before.0 }.to_owned();
            said = before.1.to_owned();
        }
        waiting.push(serde_json::json!({ "agent": who, "call": call, "at": now }));
    } else if waiting.is_empty() {
        return Ok(None);
    } else if let Some(who) = h.who {
        let began = h.ran.map(|ran| now - (ran + 999) / 1000);
        let ran = h.tool.as_ref().map(|(_, call)| call.as_str());
        waiting.retain(|ask| {
            let later = began.is_some_and(|began| began > ask["at"].as_i64().unwrap_or(0));
            ask["agent"].as_str() != Some(who) || !(h.agents < 0 || ran.is_some() && (ask["call"].as_str() == ran || later))
        });
        over = waiting.is_empty();
    } else if let (Some(_), Some(attention)) = (h.turn, told.0) {
        // The main session's own word: what the task goes back to is this now.
        was = attention.to_owned();
        said = told.1.unwrap_or(before.1).to_owned();
    }
    if over {
        tx.execute("DELETE FROM facts WHERE task=?1 AND key=?2", params![id, KEY])?;
        return Ok((before.0 == "asked" && was != "asked").then_some((was, said)));
    }
    let kept = serde_json::json!({ "attempt": attempt, "waiting": waiting, "was": was, "line": said });
    set_fact(tx, id, KEY, &kept.to_string())?;
    Ok(None)
}

// One report of a session, inside the caller's transaction. False when the task is not in a
// session of this attempt, and then nothing was written.
fn take(tx: &rusqlite::Transaction, id: u32, attempt: u32, h: &Hooked) -> Result<bool> {
    {
        let short = h.line.map(|l| {
            let flat: String = l
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            flat.trim().chars().take(200).collect::<String>()
        });
        let Some((before, current_flag, before_line)) = tx
            .query_row(
                "SELECT attention,flag,line FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running')",
                params![id, attempt],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?
        else {
            return Ok(false);
        };
        // A Claude turn that ends while work it started still runs is held
        // in the Running group: its background commands other than a monitor, and this attempt's
        // sub-agents that started, have not stopped and were heard from in the last 15 minutes.
        // Its line says what it waits on.
        let (mut attention, mut line) = (h.attention, short.clone());
        let mut hold = None;
        if let (true, Some("idle"), Some(left)) = (h.stop, h.attention, h.background.as_ref()) {
            let mut agents = fact(tx, id, "agents.open")?
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .filter(|seen| seen["attempt"].as_u64() == Some(u64::from(attempt)))
                .unwrap_or_default();
            // Nothing in flight can be a sub-agent: those still counted ended without a word.
            if left.no_agents && agents["open"].as_i64().unwrap_or(0) > 0 {
                agents["open"] = 0.into();
                set_fact(tx, id, "agents.open", &agents.to_string())?;
            }
            let ids: Vec<&str> = agents["ids"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).collect();
            let commands = background::holding(left, &ids);
            let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
            let open = background::live(&agents, now);
            if !commands.is_empty() || open > 0 {
                line = Some(background::words(commands.len(), open));
                hold = Some(serde_json::json!({
                    "attempt": attempt, "since": now, "commands": commands, "dir": left.outputs, "line": short,
                    "agents": open,
                }));
                attention = Some("background");
            }
        }
        let answered = inner_asks(tx, id, attempt, h, (&before, &before_line), (attention, line.as_deref()))?;
        if let Some((was, said)) = &answered {
            (attention, line) = (Some(was.as_str()), Some(said.clone()));
        }
        let changed = attention.is_some_and(|a| a != before);
        // One opened again waits for the user, in Review and not in Running. No turn ended, so no
        // event says that one did: nobody is notified, and the task that opened it is not told.
        // Anything the session already said of itself in this attempt stands.
        if h.reopened && attention.is_none() && before.is_empty() {
            attention = Some("idle");
        }
        tx.execute(
            "UPDATE tasks SET attention=coalesce(?1,attention),line=coalesce(?2,line),
             session=CASE WHEN coalesce(?3,'')='' THEN session ELSE ?3 END,updated=unixepoch(),
             began=coalesce(began,unixepoch()),turned=CASE WHEN ?5 THEN unixepoch() ELSE turned END
             WHERE id=?4",
            params![attention, line, h.session, id, changed],
        )?;
        if changed {
            tx.execute(
                "INSERT INTO events(task,kind,data) VALUES (?1,'attention',?2)",
                params![id, attention],
            )?;
        }
        // What the session's last Stop left running, for this attempt; any other word of the main
        // session ends a hold, and the record says how.
        match (&hold, h.turn) {
            (Some(kept), _) => {
                set_fact(tx, id, "background", &kept.to_string())?;
                tx.execute(
                    "INSERT INTO events(task,kind,data) VALUES (?1,'background',?2)",
                    params![id, format!("held: {}", line.as_deref().unwrap_or_default())],
                )?;
            }
            (None, Some(over)) => {
                let had = tx.execute("DELETE FROM facts WHERE task=?1 AND key='background'", [id])? == 1;
                if had && before == "background" {
                    let why = match (over, h.stop) {
                        (true, true) => "its next Stop left nothing running",
                        (true, false) => "its turn stopped on an error or was interrupted",
                        (false, _) if h.prompt.is_some() => "a new turn began",
                        (false, _) => "the session went on working",
                    };
                    tx.execute(
                        "INSERT INTO events(task,kind,data) VALUES (?1,'background',?2)",
                        params![id, format!("ended: {why}")],
                    )?;
                }
            }
            (None, None) => {}
        }
        // The answer of this turn is in before the task that opened it is told it settled.
        let settled = match (changed, attention) {
            (true, Some("asked")) => Some("is asking a question and waits for an answer (Needs input)"),
            (true, Some("idle")) => Some("ended its turn and waits (Review)"),
            _ => None,
        };
        if !h.note.is_empty() {
            tx.execute(
                "INSERT INTO events(task,kind,data) VALUES (?1,'hook',?2)",
                params![id, h.note],
            )?;
        }
        if let Some(prompt) = h.prompt.map(str::trim).filter(|p| !p.is_empty()) {
            tx.execute(
                "INSERT INTO turns(task,attempt,prompt) VALUES (?1,?2,?3)",
                params![id, attempt, cut(prompt, TURN_TEXT)],
            )?;
        }
        if let Some(reply) = h.reply.map(str::trim).filter(|r| !r.is_empty()) {
            // The reply belongs to the newest prompt that has none. A turn nobody saw the prompt
            // of, such as one typed before the hooks were in place, gets a line of its own.
            let open: Option<i64> = tx
                .query_row(
                    "SELECT id FROM turns WHERE task=?1 AND attempt=?2 AND replied IS NULL ORDER BY id DESC LIMIT 1",
                    params![id, attempt],
                    |r| r.get(0),
                )
                .optional()?;
            match open {
                Some(turn) => tx.execute(
                    "UPDATE turns SET reply=?1,replied=unixepoch() WHERE id=?2",
                    params![cut(reply, TURN_TEXT), turn],
                )?,
                None => tx.execute(
                    "INSERT INTO turns(task,attempt,prompt,reply,replied) VALUES (?1,?2,'',?3,unixepoch())",
                    params![id, attempt, cut(reply, TURN_TEXT)],
                )?,
            };
        }
        if let Some(how) = settled {
            delegation::settled(tx, id, how)?;
        }
        if let Some(todos) = &h.todos {
            set_fact(&tx, id, "todos", &todos.to_string())?;
        }
        if let Some(step) = &h.step {
            add_step(&tx, id, step)?;
        }
        // The provider's own title for the conversation, for a task nobody has named.
        if let Some(title) = h.title.as_deref() {
            let (current, unnamed): (String, bool) = tx.query_row(
                "SELECT title,EXISTS(SELECT 1 FROM facts f WHERE f.task=tasks.id AND f.key='untitled') FROM tasks WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if unnamed && current != title {
                tx.execute("UPDATE tasks SET title=?1 WHERE id=?2", params![title, id])?;
                tx.execute(
                    "INSERT INTO events(task,kind,data) VALUES (?1,'title',?2)",
                    params![id, title],
                )?;
                let text = format!("Titled by Claude Code: {title}");
                add_step(&tx, id, &Step { text, fold: None })?;
            }
        }
        if h.tool.is_some() || h.agents != 0 || h.prompt.is_some() || h.reply.is_some() {
            let mut seen: serde_json::Value = fact(&tx, id, "activity")?
                .and_then(|text| serde_json::from_str(&text).ok())
                .filter(serde_json::Value::is_object)
                .unwrap_or_else(|| serde_json::json!({}));
            let count = |seen: &mut serde_json::Value, key: &str, by: i64| {
                let now = seen[key].as_i64().unwrap_or(0) + by;
                seen[key] = now.into();
            };
            // A new prompt or the end of a turn starts the count of repeated calls again.
            if h.prompt.is_some() || h.reply.is_some() {
                seen["same"] = 0.into();
                seen["last"] = "".into();
            }
            if h.prompt.is_some() {
                count(&mut seen, "prompts", 1);
            }
            if h.agents > 0 {
                count(&mut seen, "agents", 1);
            } else if h.agents < 0 {
                count(&mut seen, "agentsEnded", 1);
            }
            if let Some((name, same_as)) = &h.tool {
                if !seen["tools"].is_object() {
                    seen["tools"] = serde_json::json!({});
                }
                let known = seen["tools"].as_object().map_or(0, serde_json::Map::len);
                if seen["tools"].get(*name).is_some() || known < MOST_TOOLS {
                    let now = seen["tools"][*name].as_i64().unwrap_or(0) + 1;
                    seen["tools"][*name] = now.into();
                }
                if h.failed {
                    count(&mut seen, "failed", 1);
                }
                let again = seen["last"].as_str() == Some(same_as.as_str());
                let run = if again { seen["same"].as_u64().unwrap_or(1) + 1 } else { 1 };
                seen["same"] = run.into();
                seen["last"] = same_as.clone().into();
                if let Some(file) = &h.file {
                    let mut files: Vec<serde_json::Value> = seen["files"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    files.retain(|f| f.as_str() != Some(file.as_str()));
                    files.insert(0, file.clone().into());
                    files.truncate(MOST_FILES);
                    seen["files"] = files.into();
                }
            }
            let threshold = crate::fence::repeat_threshold(
                tx.query_row(
                    "SELECT value FROM prefs WHERE key=?1",
                    [crate::fence::REPEAT_PREF],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .as_deref(),
            );
            let run = seen["same"].as_u64().unwrap_or(0);
            let paused = crate::fence::repeat_trips(run, threshold);
            set_fact(&tx, id, "activity", &seen.to_string())?;
            // `hooks.rs` owns the `paused_repeating` event and stop request via `repeat.window`.
            // Keep `tasks.flag = 'paused_repeating'` until a new prompt starts so a follow-up
            // Stop/reply or failed stop never overwrites it.
            let flag = if paused {
                "paused_repeating"
            } else if current_flag == "paused_repeating" && h.prompt.is_none() {
                "paused_repeating"
            } else {
                ""
            };
            if flag != current_flag {
                tx.execute(
                    "UPDATE tasks SET flag=?1 WHERE id=?2",
                    params![flag, id],
                )?;
            }
        }
        if let Some(limit) = h.limit {
            tx.execute(
                "INSERT INTO facts(task,key,value) VALUES (?1,'limit',json_object('text',?2,'at',unixepoch()))
                 ON CONFLICT(task,key) DO UPDATE SET value=excluded.value",
                params![id, limit],
            )?;
            tx.execute("UPDATE tasks SET flag='limited' WHERE id=?1", [id])?;
        }
        if let Some(billing) = h.billing {
            tx.execute(
                "INSERT INTO facts(task,key,value) VALUES (?1,'limit',json_object('text',?2,'at',unixepoch(),'kind','billing'))
                 ON CONFLICT(task,key) DO UPDATE SET value=excluded.value",
                params![id, billing],
            )?;
            tx.execute("UPDATE tasks SET flag='billing' WHERE id=?1", [id])?;
        }
        // Whether a turn is over is kept for this attempt, so that a delivery never runs while
        // the session may be writing.
        match h.turn {
            Some(true) => set_fact(&tx, id, "turn.over", &attempt.to_string())?,
            Some(false) => {
                tx.execute("DELETE FROM facts WHERE task=?1 AND key='turn.over'", [id])?;
            }
            None => {}
        }
        // The sub-agents of this attempt's session that are still at work, apart from the
        // running total in `activity`: one an earlier session never reported ended is not this
        // session's, and holds no delivery back.
        // With them, how many started and stopped in this attempt, the ids of those that
        // started, which a Stop may also list as background tasks, and when one of them was last
        // heard from: its start, its stop, or any report that carries a sub-agent's id. One whose
        // end is never reported holds nothing once it has gone silent (`background::live`).
        let seen = if h.agents != 0 || h.inner {
            fact(&tx, id, "agents.open")?
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .filter(|seen| seen["attempt"].as_u64() == Some(u64::from(attempt)))
        } else {
            None
        };
        // A word from a sub-agent this attempt never saw start is not kept: it holds nothing.
        if h.agents != 0 || seen.is_some() {
            let seen = seen.unwrap_or_default();
            let number = |key: &str| seen[key].as_i64().unwrap_or(0).max(0);
            let open = (number("open") + i64::from(h.agents.signum())).max(0);
            let (started, stopped) = match h.agents.signum() {
                1 => (number("started") + 1, number("stopped")),
                -1 => (number("started"), number("stopped") + 1),
                _ => (number("started"), number("stopped")),
            };
            let mut ids: Vec<serde_json::Value> = seen["ids"].as_array().cloned().unwrap_or_default();
            if let Some(agent) = h.agent.as_deref().filter(|_| h.agents > 0) {
                if ids.len() < 50 && !ids.iter().any(|known| known.as_str() == Some(agent)) {
                    ids.push(agent.into());
                }
            }
            let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
            set_fact(
                &tx,
                id,
                "agents.open",
                &serde_json::json!({
                    "attempt": attempt, "open": open, "started": started, "stopped": stopped, "ids": ids, "heard": now,
                })
                .to_string(),
            )?;
            // The last sub-agent a held turn waited on has stopped.
            if h.agents < 0 && (before == "background" || attention == Some("background")) {
                background::release(tx, Some(id), now)?;
            }
        }
        if h.stop && fact(&tx, id, "deliver")?.is_some() {
            let mut count: Count = fact(&tx, id, "delivery.count")?
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default();
            count.turns += 1;
            count.delivery_turns += 1;
            set_fact(tx, id, "delivery.count", &serde_json::to_string(&count)?)?;
        }
        Ok(true)
    }
}

impl Board {
    /// The prompts a task's sessions were given, oldest first, each with the reply that ended
    /// its turn. The newest `most` of them.
    pub fn turns(&self, id: u32, most: u32) -> Result<Vec<Turn>> {
        let mut query = self.db.prepare(
            "SELECT id,attempt,at,prompt,reply,replied FROM
             (SELECT * FROM turns WHERE task=?1 ORDER BY id DESC LIMIT ?2) ORDER BY id",
        )?;
        let rows = query.query_map(params![id, most], |r| {
            Ok(Turn {
                id: r.get(0)?,
                attempt: r.get(1)?,
                at: r.get(2)?,
                prompt: r.get(3)?,
                reply: r.get(4)?,
                replied: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One thing the board keeps about a task besides its row: its checks, how they went, what
    /// its sessions used, its list of things left to do.
    /// A task's attention as stored: `working`, `asked`, `idle`, `background` or empty.
    pub fn attention(&self, id: u32) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT attention FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .unwrap_or_default())
    }

    pub fn fact(&self, id: u32, key: &str) -> Result<Option<String>> {
        fact(&self.db, id, key)
    }

    pub fn set_fact(&self, id: u32, key: &str, value: &str) -> Result<()> {
        set_fact(&self.db, id, key, value)
    }

    /// Whether someone typed the task's title. See `Task::named`.
    pub fn named(&self, id: u32) -> Result<bool> {
        Ok(fact(&self.db, id, "untitled")?.is_none())
    }

    /// What came of a helper call that asked for a task's title. A title that came back is taken,
    /// and the task becomes named, only when the title is still `before`, the one it had when
    /// the call started: one changed meanwhile is newer and stays. `say` is told what happened
    /// (Some(true) taken, Some(false) kept, None no title came) and gives the `helper` event's
    /// data and the timeline's line. Returns what happened.
    pub fn helped(
        &mut self,
        id: u32,
        before: &str,
        title: Option<&str>,
        say: impl FnOnce(Option<bool>) -> (String, String),
    ) -> Result<Option<bool>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: String = tx
            .query_row("SELECT title FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .context("Unknown task")?;
        let taken = title.map(|_| current == before);
        if let (Some(true), Some(title)) = (taken, title) {
            tx.execute("UPDATE tasks SET title=?1 WHERE id=?2", params![title, id])?;
            tx.execute("DELETE FROM facts WHERE task=?1 AND key='untitled'", [id])?;
        }
        let (data, text) = say(taken);
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'helper',?2)",
            params![id, data],
        )?;
        add_step(&tx, id, &Step { text, fold: None })?;
        tx.commit()?;
        Ok(taken)
    }

    /// What a client shows when a task is open, beyond the snapshot: its prompts and replies,
    /// what its sessions used and changed, its own to-do list, and its checks with their results.
    /// `whole` gives every turn kept, in full. Without it, as the feed sends it each time a
    /// session reports, the newest turns come with the start of each prompt and answer.
    pub fn detail(&self, id: u32, whole: bool) -> Result<serde_json::Value> {
        let facts: HashMap<String, String> = {
            let mut query = self
                .db
                .prepare_cached("SELECT key, value FROM facts WHERE task=?1")?;
            let rows = query.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let json = |key: &str| -> serde_json::Value {
            facts
                .get(key)
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or(serde_json::Value::Null)
        };
        let mut activity = json("activity");
        if let Some(seen) = activity.as_object_mut() {
            // How the count of repeated calls is kept is not a client's business.
            seen.remove("last");
        }
        let mut turns = self.turns(id, if whole { 200 } else { BRIEF_TURNS })?;
        if !whole {
            for turn in &mut turns {
                turn.prompt = cut(&turn.prompt, BRIEF_TEXT);
                turn.reply = cut(&turn.reply, BRIEF_TEXT);
            }
        }
        // Each line of the timeline with the time on this computer's clock. How lines are folded
        // together is not a client's business.
        let kept = facts
            .get("timeline")
            .filter(|text| serde_json::from_str::<Vec<serde_json::Value>>(text).is_ok())
            .cloned()
            .unwrap_or_else(|| "[]".to_owned());
        let most = if whole { MOST_STEPS } else { BRIEF_STEPS };
        let timeline: String = self.db.query_row(
            "SELECT coalesce(json_group_array(json_object('at',at,'time',strftime('%H:%M',at,'unixepoch','localtime'),'text',text,'n',n)),'[]')
             FROM (SELECT * FROM (SELECT j.key place,json_extract(j.value,'$.at') at,json_extract(j.value,'$.text') text,json_extract(j.value,'$.n') n
                   FROM json_each(?1) j ORDER BY j.key DESC LIMIT ?2) ORDER BY place)",
            params![kept, most as i64],
            |r| r.get(0),
        )?;
        let timeline: serde_json::Value = serde_json::from_str(&timeline)?;
        // The prompt a continuation starts with is long, and is among the turns once it is given.
        let mut carried = json("continue");
        if let Some(carried) = carried.as_object_mut() {
            carried.remove("prompt");
        }
        Ok(serde_json::json!({
            "id": id,
            "turns": turns,
            "activity": activity,
            "todos": json("todos"),
            "limit": json("limit"),
            "checks": json("checks"),
            "results": json("checks.results"),
            "finish": json("finish"),
            "delivery_count": json("delivery.count"),
            "continued": carried,
            "handoff": facts.get("handoff").cloned(),
            "ran": json("model"),
            "timeline": timeline,
            "context": json("context"),
            "vault": json("vault"),
            "transcript": json("transcript.cursor"),
            "review": json("review"),
            "issue": json("issue"),
        }))
    }

    /// The tasks whose title, prompt, last line, prompts or replies hold every word, newest
    /// first, each with the line that matched.
    pub fn search(&self, words: &[String], most: u32) -> Result<Vec<serde_json::Value>> {
        ensure!(!words.is_empty(), "Name something to search for");
        // The words are matched as they are written: % and _ are not wildcards here.
        let like = |word: &str| {
            format!(
                "%{}%",
                word.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
            )
        };
        let mut sql = String::from(
            "WITH searchable AS MATERIALIZED (\
             SELECT t.id,t.title,t.state,t.updated,\
             t.title||char(10)||t.prompt||char(10)||t.line||char(10)||\
             coalesce((SELECT group_concat(u.prompt||char(10)||u.reply,char(10)) FROM turns u WHERE u.task=t.id),'') AS all_text \
             FROM tasks t) \
             SELECT id,title,state,updated,all_text FROM searchable WHERE 1=1",
        );
        for i in 0..words.len() {
            sql.push_str(&format!(" AND all_text LIKE ?{} ESCAPE '\\'", i + 1));
        }
        sql.push_str(&format!(" ORDER BY updated DESC, id DESC LIMIT {most}"));
        let patterns: Vec<String> = words.iter().map(|w| like(w)).collect();
        let mut query = self.db.prepare(&sql)?;
        let first = words[0].to_lowercase();
        let rows = query.query_map(rusqlite::params_from_iter(patterns.iter()), |r| {
            let text: String = r.get(4)?;
            // The line that holds the first word, so that the person sees why it matched.
            let found = text
                .lines()
                .find(|line| line.to_lowercase().contains(&first))
                .unwrap_or_default()
                .trim();
            Ok(serde_json::json!({
                "id": r.get::<_, u32>(0)?,
                "title": r.get::<_, String>(1)?,
                "state": r.get::<_, String>(2)?,
                "updated": r.get::<_, i64>(3)?,
                "match": cut(found, 200),
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The task's prompt, the first time it is asked for in this attempt and never again, so that
    /// a prompt is typed into a session once however often the session restarts its own turn.
    pub fn prompt_once(&mut self, id: u32, attempt: u32) -> Result<Option<String>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prompt: Option<String> = tx
            .query_row(
                "SELECT prompt FROM tasks WHERE id=?1 AND attempt=?2 AND state IN ('starting','running')
                 AND NOT EXISTS(SELECT 1 FROM events WHERE task=?1 AND kind='prompt' AND data=?3)",
                params![id, attempt, attempt.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let prompt = match prompt {
            Some(own) => Some(opening(&tx, id, attempt, &own)?),
            None => None,
        };
        let Some(prompt) = prompt.filter(|p| !p.trim().is_empty()) else {
            return Ok(None);
        };
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'prompt',?2)",
            params![id, attempt.to_string()],
        )?;
        tx.commit()?;
        Ok(Some(prompt))
    }

    /// The prompt an attempt at a task starts with: the task's own, or the one written to carry
    /// it on in a new conversation, when that was asked for this attempt.
    pub fn opening(&self, id: u32, attempt: u32, own: &str) -> Result<String> {
        opening(&self.db, id, attempt, own)
    }

    /// The newest event of a kind that a task has.
    pub fn newest(&self, id: u32, kind: &str) -> Result<Option<Event>> {
        Ok(self
            .db
            .query_row(
                "SELECT id,task,at,kind,data FROM events WHERE task=?1 AND kind=?2 ORDER BY id DESC LIMIT 1",
                params![id, kind],
                |r| {
                    Ok(Event {
                        id: r.get(0)?,
                        task: r.get(1)?,
                        at: r.get(2)?,
                        kind: r.get(3)?,
                        data: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// One fact of every task that has it, in task order.
    pub fn facts(&self, key: &str) -> Result<Vec<(u32, String)>> {
        let mut query = self
            .db
            .prepare("SELECT task,value FROM facts WHERE key=?1 ORDER BY task")?;
        let rows = query.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The day a moment fell on, by this computer's own clock.
    pub fn day(&self, at: i64) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT strftime('%Y-%m-%d',?1,'unixepoch','localtime')", [at], |r| r.get(0))?)
    }

    /// The time on this computer's own clock, in the words `strftime` gives for a format.
    pub fn clock(&self, format: &str) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT strftime(?1,'now','localtime')", [format], |r| r.get(0))?)
    }

    pub fn pref(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM prefs WHERE key=?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_pref(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO prefs(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2",
            params![key, value],
        )?;
        Ok(())
    }

    /// Every preference whose name starts with the prefix, in name order.
    pub fn prefs(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let mut query = self.db.prepare(
            "SELECT key,value FROM prefs WHERE substr(key,1,length(?1))=?1 ORDER BY key",
        )?;
        let rows = query.query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Returns whether there was one to remove.
    pub fn clear_pref(&self, key: &str) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM prefs WHERE key=?1", [key])? == 1)
    }

    /// Remember the provider's own name for the conversation a session started.
    pub fn set_session(&self, id: u32, session: &str) -> Result<()> {
        self.db.execute(
            "UPDATE tasks SET session=?1 WHERE id=?2",
            params![session, id],
        )?;
        Ok(())
    }

    /// Drop a conversation name this command chose itself when the start it was chosen for
    /// failed, so that the next start does not try to resume a conversation that never began.
    pub fn forget_failed(&self, id: u32, session: &str) -> Result<()> {
        self.db.execute(
            "UPDATE tasks SET session='' WHERE id=?1 AND session=?2 AND state='failed'",
            params![id, session],
        )?;
        Ok(())
    }

    /// Whether a Claude task's conversation started and closed again before anything was said in
    /// it: after the newest start of a new one, the record holds no other word from its hooks.
    /// False when the record does not show that start.
    pub fn unspoken(&self, id: u32) -> Result<bool> {
        Ok(self.db.query_row(
            "WITH said AS (SELECT id,json_extract(data,'$.event') AS event,json_extract(data,'$.source') AS source
                           FROM events WHERE task=?1 AND kind='hook' AND json_valid(data)),
                  began AS (SELECT max(id) AS id FROM said WHERE event='SessionStart' AND source IN ('startup','clear'))
             SELECT (SELECT id FROM began) IS NOT NULL
                AND NOT EXISTS(SELECT 1 FROM said WHERE id>(SELECT id FROM began) AND event<>'SessionStart')",
            [id],
            |r| r.get(0),
        )?)
    }

    /// Forget a conversation that never began, so that the next start opens a new one. The
    /// record keeps its name. A prompt written to carry the task on, which that conversation was
    /// to be given, goes to the next attempt.
    pub fn forget_unbegun(&mut self, id: u32, session: &str) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempt: Option<u32> = tx
            .query_row(
                "UPDATE tasks SET session='' WHERE id=?1 AND session=?2 AND (state='queued' OR (state='starting'
                 AND EXISTS(SELECT 1 FROM tickets k WHERE k.task=tasks.id AND k.claimed IS NULL))) RETURNING attempt",
                params![id, session],
                |r| r.get(0),
            )
            .optional()?;
        let Some(attempt) = attempt else {
            return Ok(false);
        };
        if let Some(mut carried) = fact(&tx, id, "continue")?
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .filter(|carried| carried["attempt"].as_u64() == Some(u64::from(attempt)))
        {
            carried["attempt"] = (attempt + 1).into();
            set_fact(&tx, id, "continue", &carried.to_string())?;
        }
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'conversation',?2)",
            params![id, format!("{session} closed before its first prompt and was never saved. The next start opens a new one")],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// The provider a task runs on.
    pub fn provider(&self, id: u32) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT provider FROM tasks WHERE id=?1", [id], |r| r.get(0))?)
    }

    /// Every conversation a task of this board has as its own, whatever its provider.
    pub fn sessions(&self) -> Result<std::collections::HashSet<String>> {
        let mut query = self.db.prepare("SELECT session FROM tasks WHERE session<>''")?;
        let found = query.query_map([], |r| r.get::<_, String>(0))?;
        Ok(found.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether another Antigravity task of this board with no conversation of its own was given
    /// the same prompt, and is in a session or has changed since `since` (seconds since 1970):
    /// its conversation could not be told from this one's.
    pub fn twins(&self, id: u32, prompt: &str, since: i64) -> Result<bool> {
        let mut query = self.db.prepare(
            "SELECT prompt FROM tasks WHERE id<>?1 AND provider='antigravity' AND session=''
             AND (state IN ('starting','running') OR updated>=?2)",
        )?;
        let prompts = query.query_map(params![id, since], |r| r.get::<_, String>(0))?;
        let same = |text: &str| text.trim().replace("\r\n", "\n") == prompt.trim().replace("\r\n", "\n");
        for other in prompts {
            if same(&other?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How many messages are waiting for a task. Without `receipts`, only those that say more
    /// than that a message of its own was read: nothing a session should be woken for.
    pub fn unread(&self, id: u32, receipts: bool) -> Result<u32> {
        Ok(self.db.query_row(
            "SELECT count(*) FROM notes WHERE task=?1 AND seen=0
             AND (?2 OR substr(body,1,length(?3))<>?3)",
            params![id, receipts, RECEIPT],
            |r| r.get(0),
        )?)
    }

    /// Set a queued panel task aside for an editor to open. The slot is taken now. No process owns
    /// the task until a provider's panel starts and claims the ticket with its one-time key.
    pub fn issue(&mut self, chosen: Option<u32>, key: &str) -> Result<(u32, u32)> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        return_unopened(&tx)?;
        let used: u32 = tx.query_row(
            "SELECT count(*) FROM tasks WHERE state IN ('starting','running')",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            used < capacity(&tx)?,
            "No free slot. Check running and interrupted tasks with entomatica list"
        );
        if let Some(id) = chosen {
            if let Some(why) = Self::waits(&tx, id)? {
                bail!("{why}");
            }
        }
        let (id, attempt): (u32, u32) = tx
            .query_row(
                &format!("SELECT id,attempt+1 FROM tasks WHERE state='queued' AND place='panel' AND (?1 IS NULL OR id=?1) AND {READY}
                 AND (?1 IS NOT NULL OR {NOT_WAITING}) ORDER BY id LIMIT 1"),
                [chosen],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context("No matching queued panel task. Nothing was started")?;
        let mut owner = try_owner(&self.state, id)?;
        for _ in 0..10 {
            if owner.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            owner = try_owner(&self.state, id)?;
        }
        ensure!(
            owner.is_some(),
            "Another terminal already owns this task"
        );
        tx.execute(
            &format!("UPDATE tasks SET state='starting',attempt=?1,updated=unixepoch(),pid=NULL,exit_code=NULL,
             attention='',line='',stopped=0,{FRESH} WHERE id=?2"),
            params![attempt, id],
        )?;
        tx.execute("DELETE FROM endpoints WHERE task=?1", [id])?;
        tx.execute("DELETE FROM facts WHERE task=?1 AND key='limit'", [id])?;
        unschedule(&tx, id, "started")?;
        tx.execute(
            "INSERT OR REPLACE INTO tickets(task,attempt,key) VALUES (?1,?2,?3)",
            params![id, attempt, key],
        )?;
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'state','waiting for an editor')",
            [id],
        )?;
        tx.commit()?;
        Ok((id, attempt))
    }

    /// The oldest ticket still waiting for this provider's panel, with the key that proves this
    /// command issued it. A panel resuming a conversation is matched by that conversation's name.
    /// One provider's panel never takes a task meant for another's.
    pub fn waiting(&self, provider: &str, session: Option<&str>) -> Result<Option<(u32, String)>> {
        Ok(self
            .db
            .query_row(
                "SELECT k.task,k.key FROM tickets k JOIN tasks t ON t.id=k.task AND t.attempt=k.attempt
                 WHERE k.claimed IS NULL AND k.issued >= unixepoch()-?1 AND t.state='starting'
                 AND t.session=coalesce(?2,'') AND t.provider=?3 ORDER BY k.issued,k.task LIMIT 1",
                params![TICKET_LIFE, session, provider],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// The key of the ticket still waiting for this task's panel, when it is this provider's.
    pub fn ticket_for(&self, id: u32, provider: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT k.key FROM tickets k JOIN tasks t ON t.id=k.task AND t.attempt=k.attempt
                 WHERE k.task=?1 AND k.claimed IS NULL AND k.issued >= unixepoch()-?2 AND t.state='starting'
                 AND t.provider=?3",
                params![id, TICKET_LIFE, provider],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Claim a waiting ticket for the process that will run the task's session.
    pub fn take(&mut self, id: u32, key: &str) -> Result<Claim> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (isolated, attempt, parent): (bool, u32, Option<u32>) = tx
            .query_row(
                "SELECT t.isolated,t.attempt,
                    CASE WHEN EXISTS(SELECT 1 FROM tasks p WHERE p.id=t.parent AND p.isolated=1) THEN t.parent END
                 FROM tickets k JOIN tasks t ON t.id=k.task AND t.attempt=k.attempt
                 WHERE k.task=?1 AND k.key=?2 AND k.claimed IS NULL AND t.state='starting'",
                params![id, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .context("That start is no longer waiting")?;
        let owner =
            try_owner(&self.state, id)?.context("Another process already owns this task")?;
        tx.execute(
            "UPDATE tickets SET claimed=unixepoch() WHERE task=?1",
            [id],
        )?;
        tx.commit()?;
        Ok(Claim {
            id,
            isolated,
            attempt,
            parent,
            _owner: owner,
        })
    }

    /// Adopt a panel conversation that is resuming a task's known session when no active ticket
    /// matched (for example after a ticket expired while the panel showed history, when the user
    /// resumed the conversation directly from the panel, or when an editor that was ended opens
    /// its tabs again, before anyone read the board). Never steals a live session.
    pub fn adopt_resumed(&mut self, provider: &str, session: &str) -> Result<Option<Claim>> {
        let session = session.trim();
        if session.is_empty() {
            return Ok(None);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // First, so that a late resume adopts cleanly, and so does one of a session that was ended
        // with its editor and is still stored as running.
        return_unopened(&tx)?;
        let left: Vec<u32> = {
            let mut query =
                tx.prepare("SELECT id FROM tasks WHERE provider=?1 AND session=?2 AND state IN ('starting','running')")?;
            let rows = query.query_map(params![provider, session], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in left {
            settle(&tx, &self.state, id)?;
        }
        let found: Option<(u32, bool, u32, Option<u32>)> = tx
            .query_row(
                "SELECT id, isolated, attempt+1,
                    CASE WHEN EXISTS(SELECT 1 FROM tasks p WHERE p.id=tasks.parent AND p.isolated=1) THEN parent END
                 FROM tasks
                 WHERE provider=?1 AND session=?2 AND state IN ('queued','review','failed','done')
                 ORDER BY updated DESC, id DESC LIMIT 1",
                params![provider, session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((id, isolated, attempt, parent)) = found else {
            return Ok(None);
        };
        let Some(owner) = try_owner(&self.state, id)? else {
            return Ok(None);
        };
        tx.execute(
            &format!("UPDATE tasks SET state='starting',attempt=?1,updated=unixepoch(),pid=NULL,exit_code=NULL,
             attention='',line='',stopped=0,{FRESH} WHERE id=?2"),
            params![attempt, id],
        )?;
        tx.execute("DELETE FROM endpoints WHERE task=?1", [id])?;
        // Opened by an editor's panel, as a claimed ticket says of any other. Its key opens nothing.
        tx.execute(
            "INSERT OR REPLACE INTO tickets(task,attempt,key,claimed) VALUES (?1,?2,'',unixepoch())",
            params![id, attempt],
        )?;
        tx.execute("DELETE FROM facts WHERE task=?1 AND key IN ('limit','background')", [id])?;
        unschedule(&tx, id, "started")?;
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'state','resumed in panel')",
            [id],
        )?;
        tx.commit()?;
        Ok(Some(Claim {
            id,
            isolated,
            attempt,
            parent,
            _owner: owner,
        }))
    }

    /// Leave a message for a task. A held session gets it typed; any session can read its own.
    pub fn note(&self, id: u32, sender: Option<u32>, body: &str) -> Result<i64> {
        ensure!(!body.trim().is_empty(), "Supply a message");
        let known: Option<u32> = self
            .db
            .query_row("SELECT id FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .optional()?;
        ensure!(known.is_some(), "Unknown task");
        Ok(self.db.query_row(
            "INSERT INTO notes(task,sender,body) VALUES (?1,?2,?3) RETURNING id",
            params![id, sender, body],
            |r| r.get(0),
        )?)
    }

    /// Take the unread messages for a task and mark them read. With `receipts`, the task itself
    /// is the reader: each session that left it a message is told the message was read, so that
    /// it need not ask. A receipt is never answered with another.
    pub fn receive(
        &mut self,
        id: u32,
        receipts: bool,
    ) -> Result<Vec<(i64, Option<u32>, i64, String)>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let notes: Vec<(i64, Option<u32>, i64, String)> = {
            let mut query =
                tx.prepare("SELECT id,sender,at,body FROM notes WHERE task=?1 AND seen=0 ORDER BY id")?;
            let rows = query.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        tx.execute("UPDATE notes SET seen=1 WHERE task=?1 AND seen=0", [id])?;
        if receipts {
            let title: String = tx
                .query_row("SELECT title FROM tasks WHERE id=?1", [id], |r| r.get(0))
                .optional()?
                .unwrap_or_default();
            for (_, sender, _, body) in &notes {
                let Some(sender) = sender.filter(|s| *s != id) else {
                    continue;
                };
                // Nor is the board's word that a task settled, which its session did not write.
                if body.starts_with(RECEIPT) || body.starts_with(delegation::SETTLED) {
                    continue;
                }
                let first = body
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or_default();
                // A sender that has since been deleted has nobody to tell.
                tx.execute(
                    "INSERT INTO notes(task,sender,body) SELECT ?1,?2,?3
                     WHERE EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
                    params![
                        sender,
                        id,
                        format!(
                            "{RECEIPT}task #{id} ({title}) read your message \"{}\"",
                            cut(first, 80)
                        )
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(notes)
    }
}
