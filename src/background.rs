//! A Claude turn that ends while work it started still runs: background commands its Stop lists,
//! or sub-agents of the attempt that started, have not stopped and were heard from in the last 15
//! minutes. Such a task is held in the Running group, with what it waits on in its line, instead
//! of going to Review at its Stop. The hold ends, and the task goes to Review once, when the
//! session's next Stop lists nothing and no sub-agent is open, when a new turn begins, when its
//! program ends, and when the work it waits on is over. A command holds until nothing was written
//! to its output for 30 minutes (counted from the Stop when no output is found), and for 60
//! minutes after the Stop at most. A sub-agent holds until it stops or has said nothing for 15
//! minutes, however long after the Stop that is.
//!
//! Adapted from r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by
//! its LICENSE file): `background` and `BG_ID_RE` in `hook/hook.js` (what is kept of a Stop's
//! `background_tasks`: each id, checked against that pattern, and its type, at most 50, never a
//! command or a description; and `scratchpad_dir`), `commandsLeft`, `activeCommands` and
//! `busyCommands` in `src/board.ts` (the output file beside the scratchpad, a `monitor` that holds
//! nothing, a listed id that is one of the session's sub-agents, the 30 and 60 minute limits), and
//! the figures `formatLiveHeartbeat` in `src/status-line.ts` draws. The code is new. What changed:
//! the hold is a fact of the task in the board, written by the hook in the same transaction as the
//! Stop, and not worked out from a file of events by the editor; a hold that ends by time is
//! written to the board by the first reader that sees its time has come, so that every reader
//! agrees; its end is recorded in the task's events and timeline with the reason; the folder of
//! the output files is looked for once, by the hook, and is the session's own temporary folder
//! where Claude Code keeps the scratchpad apart from it (`outputs`); a sub-agent is
//! heard from through the hook reports that carry its id, where the original read the time of its
//! transcript (`busySubagents`: started with no SubagentStop, and heard from in the last 15
//! minutes); and the session's process being gone ends the hold through the owner, which records
//! the session's end.
//!
//! This is a part of `board`, so that a hold is read and written inside the board's own
//! transactions.
use super::{add_step, delegation, task, Step, Task, COLUMNS};
use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;
use std::time::UNIX_EPOCH;

/// A held command that has written nothing for this long no longer holds its task.
pub const QUIET: i64 = 30 * 60;
/// No command holds a task longer than this after its Stop, whatever it writes.
pub const MOST: i64 = 60 * 60;
/// A sub-agent that has said nothing for this long no longer holds anything back. A crashed one
/// never reports its stop, some end with a Stop of their own and no SubagentStop, and a live one
/// reports at least once for each tool it uses, the longest of which runs 10 minutes.
pub const SILENT: i64 = 15 * 60;
// The most background commands kept from one Stop, as the original keeps.
const MOST_LISTED: usize = 50;

/// What a Claude Stop lists as left running: each background task's id and type, and the folder
/// it names as the session's scratchpad. Nothing else of it is kept. `outputs` is the folder those
/// commands' output is written in, which the hook looks for once (`outputs`, below).
#[derive(Clone, Default)]
pub struct Left {
    pub commands: Vec<(String, String)>,
    pub dir: Option<String>,
    pub outputs: Option<String>,
    /// The Stop gave its list, and nothing in it can be a sub-agent (`no_agents`).
    pub no_agents: bool,
}

// The most folders looked through for a session's own temporary folder.
const MOST_FOLDERS: usize = 4096;

/// Where Claude Code writes the output of a session's background commands, worked out once at
/// the Stop from the folder it names as the scratchpad. `tasks` beside the scratchpad, as Claude
/// Code 2.1.332 kept it and the original read it. Or, where the scratchpad is kept apart from the
/// session's own temporary folder (2.1.353 on Windows: `<temp>/s/<n>/scratchpad`, with the output
/// in `<temp>/<project>/<session>/tasks`), the `tasks` of the folder named by the session's id,
/// looked for among the folders of that temporary folder. Only the names of folders are read.
/// None when neither is there: the Stop is then the last word of its commands.
pub fn outputs(scratchpad: Option<&str>, session: &str) -> Option<String> {
    let home = Path::new(scratchpad?).parent()?;
    let folder = |dir: &Path| dir.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    let beside = home.join("tasks");
    if folder(&beside) {
        return beside.to_str().map(str::to_owned);
    }
    if !plain_id(session) {
        return None;
    }
    let temp = home.parent()?.parent()?;
    temp.read_dir()
        .ok()?
        .flatten()
        .take(MOST_FOLDERS)
        .map(|entry| entry.path().join(session).join("tasks"))
        .find(|tasks| folder(tasks))
        .and_then(|tasks| tasks.to_str().map(str::to_owned))
}

/// An id the board keeps and builds a file name from: 1 to 64 letters, digits, `_` or `-`, the
/// pattern `BG_ID_RE` of the original.
pub fn plain_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Whether a Stop says that no sub-agent is at work. Claude Code lists everything still in flight
/// there, and an empty list when nothing is. So a list with nothing in it but shells and monitors
/// ends the sub-agents that never reported their stop, as one stopped with TaskStop does not. An
/// entry of any other type may be a sub-agent or a workflow that runs some, and a Stop without the
/// list says nothing.
fn no_agents(event: &Value) -> bool {
    event["background_tasks"]
        .as_array()
        .is_some_and(|list| list.iter().all(|b| matches!(b["type"].as_str(), Some("shell" | "monitor"))))
}

/// What a Stop's input lists as left running.
pub fn left(event: &Value) -> Left {
    let commands = event["background_tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let id = b.get("id")?.as_str().filter(|id| plain_id(id))?;
            let kind: String = b.get("type").and_then(Value::as_str).unwrap_or_default().chars().take(32).collect();
            Some((id.to_owned(), kind))
        })
        .take(MOST_LISTED)
        .collect();
    // A folder on this computer only: every reader of the board looks at a file beside it, and one
    // on a network share that does not answer would keep them all waiting.
    let dir = event["scratchpad_dir"]
        .as_str()
        .filter(|dir| dir.len() < 1024 && !dir.chars().any(char::is_control) && Path::new(dir).is_absolute())
        .filter(|dir| !dir.starts_with("\\\\") && !dir.starts_with("//"))
        .map(str::to_owned);
    Left { commands, dir, outputs: None, no_agents: no_agents(event) }
}

/// This attempt's sub-agents that hold something back now: those that started and have not
/// stopped, while one of them was heard from in the last 15 minutes. `agents` is the fact
/// `agents.open`. One written before `heard` was kept counts for nothing.
pub(super) fn live(agents: &Value, now: i64) -> i64 {
    match agents["heard"].as_i64() {
        Some(heard) if now - heard < SILENT => agents["open"].as_i64().unwrap_or(0).max(0),
        _ => 0,
    }
}

/// The commands that hold a task: not a `monitor`, which is a watcher that lasts the whole
/// session (a Panel orchestrator's listener held its card for good in the original, F132), and
/// not one of the session's own sub-agents, which are counted as sub-agents.
pub(super) fn holding(left: &Left, agents: &[&str]) -> Vec<Value> {
    left.commands
        .iter()
        .filter(|(id, kind)| kind != "monitor" && !agents.contains(&id.as_str()))
        .map(|(id, kind)| json!({ "id": id, "type": kind }))
        .collect()
}

/// When a held command last wrote its output, in seconds since 1970: the time of `<id>.output`
/// in the folder the hook found for the session's output (`outputs`). Only the file's time is
/// read, never what is in it, and only for an id of the plain form, in a folder that is absolute,
/// and when the file is a plain file and not a link.
fn written(dir: Option<&str>, id: &str) -> Option<i64> {
    if !plain_id(id) {
        return None;
    }
    let dir = Path::new(dir?);
    if !dir.is_absolute() {
        return None;
    }
    let file = dir.join(format!("{id}.output"));
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let at = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(at.as_secs()).ok()
}

/// What a held task waits on, as it stands.
pub(super) struct Hold {
    since: i64,
    commands: usize,
    output: Option<i64>,
    open: i64,
    started: i64,
    stopped: i64,
    spoke: Option<i64>,
}

/// A held task, now: still held, or its hold is over and why, in words that follow "Review: ".
pub(super) enum Now {
    Held(Hold),
    Over(String),
}

fn counted(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

// "2 background commands and 1 sub-agent".
fn what(commands: usize, open: i64) -> String {
    let mut parts = Vec::new();
    if commands > 0 {
        parts.push(counted(commands, "background command", "background commands"));
    }
    if open > 0 {
        parts.push(counted(open as usize, "sub-agent", "sub-agents"));
    }
    parts.join(" and ")
}

/// The line of a held task: "Waiting on 2 background commands", "Waiting on 1 sub-agent".
pub(super) fn words(commands: usize, open: i64) -> String {
    format!("Waiting on {}", what(commands, open))
}

impl Hold {
    /// What a delivery waits on, as `writing` says it.
    pub(super) fn writing(&self) -> String {
        let total = self.commands + self.open.max(0) as usize;
        match (self.commands, self.open) {
            (_, 0) => format!("{} {} still running", what(self.commands, 0), if total == 1 { "is" } else { "are" }),
            (0, _) => format!("{} {} still working", what(0, self.open), if total == 1 { "is" } else { "are" }),
            _ => format!("{} are still at work", what(self.commands, self.open)),
        }
    }

    /// What a client reads of it, `background` on the task.
    pub(super) fn shown(&self) -> Value {
        json!({
            "since": self.since,
            // The latest its commands hold it. None while a sub-agent does: that has no latest.
            "until": (self.open == 0).then_some(self.since + MOST),
            "commands": self.commands,
            "output": self.output,
            "agents_open": self.open,
            "agents_started": self.started,
            "agents_stopped": self.stopped,
            "agents_heard": self.spoke,
            "waits": words(self.commands, self.open),
        })
    }
}

/// Whether a task is held now, and if its hold is over, why. None for a task that is not held:
/// one whose session's last Stop left nothing running, or that is not in a session.
pub(super) fn now_of(t: &Task, now: i64) -> Option<Now> {
    if t.attention != "background" || !matches!(t.state.as_str(), "starting" | "running") {
        return None;
    }
    eval_now(t.hold.as_ref(), &t.agents, now)
}

fn eval_now(hold: Option<&Value>, agents: &Value, now: i64) -> Option<Now> {
    let kept = hold?;
    let since = kept["since"].as_i64()?;
    let dir = kept["dir"].as_str();
    let list: Vec<&str> = kept["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str())
        .collect();
    let output = list.iter().filter_map(|id| written(dir, id)).max();
    let heard = output.map_or(since, |at| at.max(since));
    let number = |key: &str| agents[key].as_i64().unwrap_or(0).max(0);
    // Only the sub-agents heard from lately hold: one whose end was never reported does not.
    let (open, started, stopped) = (live(agents, now), number("started"), number("stopped"));
    let young = now - since < MOST;
    let commands_on = !list.is_empty() && young && now - heard < QUIET;
    // The 60 minutes are the commands' alone, as in the original: a server that keeps logging
    // must not hold a task for good, and a sub-agent holds for as long as it is heard from.
    let agents_on = open > 0;
    if commands_on || agents_on {
        return Some(Now::Held(Hold {
            since,
            commands: if commands_on { list.len() } else { 0 },
            output,
            open,
            started,
            stopped,
            spoke: agents["heard"].as_i64(),
        }));
    }
    // Each thing the hold waited on, and how that ended. `agents` is how many sub-agents held
    // when the turn ended.
    let waited = kept["agents"].as_i64().unwrap_or(0).max(0);
    let mut why = Vec::new();
    if !list.is_empty() {
        why.push(if young {
            format!(
                "its background {} nothing for 30 minutes",
                if list.len() == 1 { "command wrote" } else { "commands wrote" }
            )
        } else {
            "60 minutes have passed since its turn ended".to_owned()
        });
    }
    if waited > 0 || list.is_empty() {
        let who = if waited > 1 { "sub-agents" } else { "sub-agent" };
        why.push(if number("open") == 0 {
            format!("its {who} stopped")
        } else {
            format!("its {who} said nothing for 15 minutes")
        });
    }
    Some(Now::Over(why.join(" and ")))
}

/// End every hold whose time has come, or only task `only`'s, inside the caller's transaction:
/// the task goes to Review once, with the reason in its events and its timeline, and the task
/// that opened it under a grant is told it settled. How many ended.
pub(super) fn release(tx: &Connection, only: Option<u32>, now: i64) -> Result<u32> {
    let held: Vec<Task> = {
        let mut query = tx.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM tasks WHERE attention='background' AND state IN ('starting','running') \
             AND (?1 IS NULL OR id=?1) ORDER BY id"
        ))?;
        let rows = query.query_map([only], task)?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut ended = 0;
    for t in held {
        let Some(Now::Over(why)) = now_of(&t, now) else {
            continue;
        };
        // The line goes back to the last answer, which the hold had replaced.
        let line = t.hold.as_ref().and_then(|kept| kept["line"].as_str()).unwrap_or_default().to_owned();
        let changed = tx.execute(
            "UPDATE tasks SET attention='idle',line=?1,turned=unixepoch() WHERE id=?2 AND attempt=?3 AND attention='background'",
            params![line, t.id, t.attempt],
        )?;
        if changed != 1 {
            continue;
        }
        tx.execute("DELETE FROM facts WHERE task=?1 AND key='background'", [t.id])?;
        tx.execute("INSERT INTO events(task,kind,data) VALUES (?1,'attention','idle')", [t.id])?;
        tx.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'background',?2)",
            params![t.id, format!("ended: {why}")],
        )?;
        add_step(tx, t.id, &Step { text: format!("Review: {why}"), fold: None })?;
        delegation::settled(tx, t.id, "ended its turn and waits (Review)")?;
        ended += 1;
    }
    Ok(ended)
}

/// Whether any hold's time has come, read without writing anything.
pub(super) fn any_over(db: &Connection, now: i64) -> Result<bool> {
    let mut query = db.prepare_cached(
        "SELECT id,attempt,\
         (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='background' AND json_valid(f.value) \
          AND json_extract(f.value,'$.attempt')=tasks.attempt),\
         (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agents.open' AND json_valid(f.value) \
          AND json_extract(f.value,'$.attempt')=tasks.attempt) \
         FROM tasks WHERE attention='background' AND state IN ('starting','running')",
    )?;
    let rows = query.query_map([], |row| {
        let _id: u32 = row.get(0)?;
        let _attempt: u32 = row.get(1)?;
        let hold = row
            .get::<_, Option<String>>(2)?
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object);
        let agents = row
            .get::<_, Option<String>>(3)?
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        Ok((hold, agents))
    })?;
    for row in rows {
        let (hold, agents) = row?;
        if matches!(eval_now(hold.as_ref(), &agents, now), Some(Now::Over(_))) {
            return Ok(true);
        }
    }
    Ok(false)
}
