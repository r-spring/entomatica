//! Background-work holds for Claude turns that end with commands or sub-agents still running.
//! Adapted from r-spring/entomatical `development/entomatica` @ 1a7e7f0 (GNU GPL version 3):
//! `background`/`BG_ID_RE` (`hook/hook.js`), `commandsLeft`/`activeCommands`/`busyCommands`
//! (`src/board.ts`), and `formatLiveHeartbeat` (`src/status-line.ts`).
use super::{add_step, delegation, task, Step, Task, COLUMNS};
use crate::util::{path as upath, text};
use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{path::Path, time::UNIX_EPOCH};

pub const QUIET: i64 = 30 * 60;
pub const MOST: i64 = 60 * 60;
pub const SILENT: i64 = 15 * 60;
const MOST_LISTED: usize = 50;
const MOST_FOLDERS: usize = 4096;

#[derive(Clone, Default)]
pub struct Left { pub commands: Vec<(String, String)>, pub dir: Option<String>, pub outputs: Option<String>, pub no_agents: bool }

fn is_scratch_root(dir: &Path) -> bool {
    if upath::is_unc_path(dir) || upath::is_symlink_or_reparse(dir) { return false; }
    let tmp = std::env::temp_dir();
    if upath::path_inside(dir, &tmp) { return true; }
    let key = upath::norm_key(dir);
    let low = key.to_ascii_lowercase();
    low.starts_with("/tmp/") || low == "/tmp" || low.starts_with("/private/tmp/") || low.starts_with("/var/folders/")
        || low.contains("/claude")
}

pub fn outputs(scratchpad: Option<&str>, session: &str) -> Option<String> {
    let raw = scratchpad.filter(|d| d.len() < 1024 && !d.chars().any(char::is_control))?;
    let sp = Path::new(raw);
    if !sp.is_absolute() || upath::is_unc_path(sp) || upath::is_symlink_or_reparse(sp) { return None; }
    let home = sp.parent()?;
    let is_dir = |d: &Path| !upath::is_symlink_or_reparse(d) && d.symlink_metadata().is_ok_and(|m| m.is_dir());
    let beside = home.join("tasks");
    if is_dir(&beside) { return beside.to_str().map(str::to_owned); }
    if !plain_id(session) { return None; }
    let grand = home.parent()?.parent()?;
    if !is_scratch_root(grand) { return None; }
    grand.read_dir().ok()?.flatten().take(MOST_FOLDERS)
        .map(|e| e.path().join(session).join("tasks")).find(|p| is_dir(p)).and_then(|p| p.to_str().map(str::to_owned))
}

pub fn plain_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn left(event: &Value) -> Left {
    let arr = event["background_tasks"].as_array();
    let commands = arr.into_iter().flatten().filter_map(|b| {
        let id = b.get("id")?.as_str().filter(|id| plain_id(id))?;
        Some((id.to_owned(), text::clip_chars(b.get("type").and_then(Value::as_str).unwrap_or_default(), 32)))
    }).take(MOST_LISTED).collect();
    let dir = event["scratchpad_dir"].as_str()
        .filter(|d| {
            let p = Path::new(d);
            d.len() < 1024 && !d.chars().any(char::is_control) && p.is_absolute() && !upath::is_unc_path(p)
        })
        .map(str::to_owned);
    let no_agents = arr.is_some_and(|l| l.iter().all(|b| matches!(b["type"].as_str(), Some("shell" | "monitor"))));
    Left { commands, dir, outputs: None, no_agents }
}

/// Whether less than `within` has gone by since a time. One further ahead than that comes from a clock
/// that was wrong and was set back: it counts for no more than one gone by.
fn recent(now: i64, at: i64, within: i64) -> bool { (now - at).abs() < within }

pub(super) fn live(agents: &Value, now: i64) -> i64 {
    match agents["heard"].as_i64() { Some(h) if recent(now, h, SILENT) => agents["open"].as_i64().unwrap_or(0).max(0), _ => 0 }
}

pub(super) fn holding(left: &Left, agents: &[&str]) -> Vec<Value> {
    // Only so many ids are kept. Past them a sub-agent is still told by its kind.
    let full = agents.len() >= MOST_LISTED;
    left.commands.iter().filter(|(id, kind)| kind != "monitor" && !agents.contains(&id.as_str()) && !(full && kind == "subagent"))
        .map(|(id, kind)| json!({ "id": id, "type": kind })).collect()
}

fn written(dir: Option<&str>, id: &str) -> Option<i64> {
    let raw = dir.filter(|d| plain_id(id) && d.len() < 1024 && !d.chars().any(char::is_control))?;
    let p = Path::new(raw);
    if !p.is_absolute() || upath::is_unc_path(p) || upath::is_symlink_or_reparse(p) { return None; }
    let file = p.join(format!("{id}.output"));
    if upath::is_symlink_or_reparse(&file) { return None; }
    let meta = file.symlink_metadata().ok().filter(|m| m.is_file())?;
    i64::try_from(meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

pub(super) struct Hold { since: i64, commands: usize, output: Option<i64>, open: i64, started: i64, stopped: i64, spoke: Option<i64> }
pub(super) enum Now { Held(Hold), Over(String) }

fn what(commands: usize, open: i64) -> String {
    let mut p = Vec::new();
    if commands > 0 { p.push(format!("{commands} {}", if commands == 1 { "background command" } else { "background commands" })); }
    if open > 0 { p.push(format!("{open} {}", if open == 1 { "sub-agent" } else { "sub-agents" })); }
    p.join(" and ")
}

pub(super) fn words(commands: usize, open: i64) -> String { format!("Waiting on {}", what(commands, open)) }

impl Hold {
    pub(super) fn writing(&self) -> String {
        let verb = if self.commands + self.open.max(0) as usize == 1 { "is" } else { "are" };
        match (self.commands, self.open) {
            (_, 0) => format!("{} {verb} still running", what(self.commands, 0)),
            (0, _) => format!("{} {verb} still working", what(0, self.open)),
            _ => format!("{} are still at work", what(self.commands, self.open)),
        }
    }
    pub(super) fn shown(&self) -> Value {
        json!({
            "since": self.since, "until": (self.open == 0).then_some(self.since + MOST),
            "commands": self.commands, "output": self.output,
            "agents_open": self.open, "agents_started": self.started,
            "agents_stopped": self.stopped, "agents_heard": self.spoke,
            "waits": words(self.commands, self.open),
        })
    }
}

pub(super) fn now_of(t: &Task, now: i64, probe_fs: bool) -> Option<Now> {
    (t.attention == "background" && matches!(t.state.as_str(), "starting" | "running"))
        .then(|| eval_now(t.hold.as_ref(), &t.agents, now, probe_fs)).flatten()
}

fn eval_now(hold: Option<&Value>, agents: &Value, now: i64, probe_fs: bool) -> Option<Now> {
    let kept = hold?;
    let (since, dir) = (kept["since"].as_i64()?, kept["dir"].as_str());
    let list: Vec<&str> = kept["commands"].as_array().into_iter().flatten().filter_map(|c| c["id"].as_str()).collect();
    let output = if probe_fs { list.iter().filter_map(|id| written(dir, id)).max() } else { None };
    let heard = output.map_or(since, |at| at.max(since));
    let num = |k: &str| agents[k].as_i64().unwrap_or(0).max(0);
    let (open, started, stopped, young) = (live(agents, now), num("started"), num("stopped"), recent(now, since, MOST));
    let cmds_on = !list.is_empty() && young && recent(now, heard, QUIET);
    if cmds_on || open > 0 {
        return Some(Now::Held(Hold { since, commands: if cmds_on { list.len() } else { 0 }, output, open, started, stopped, spoke: agents["heard"].as_i64() }));
    }
    let waited = kept["agents"].as_i64().unwrap_or(0).max(0);
    let mut why = Vec::new();
    if !list.is_empty() {
        why.push(if young {
            format!("its background {} nothing for 30 minutes", if list.len() == 1 { "command wrote" } else { "commands wrote" })
        } else { "60 minutes have passed since its turn ended".into() });
    }
    if waited > 0 {
        let who = if waited > 1 { "sub-agents" } else { "sub-agent" };
        why.push(if num("open") == 0 { format!("its {who} stopped") } else { format!("its {who} said nothing for 15 minutes") });
    }
    Some(Now::Over(if why.is_empty() { "its background work ended".into() } else { why.join(" and ") }))
}

pub(super) fn release(tx: &Connection, only: Option<u32>, now: i64, probe_fs: bool) -> Result<u32> {
    let held: Vec<Task> = {
        let mut q = tx.prepare_cached(&format!("SELECT {COLUMNS} FROM tasks WHERE attention='background' AND state IN ('starting','running') AND (?1 IS NULL OR id=?1) ORDER BY id"))?;
        let rows = q.query_map([only], task)?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut ended = 0;
    for t in held {
        let Some(Now::Over(why)) = now_of(&t, now, probe_fs) else { continue; };
        let line = t.hold.as_ref().and_then(|k| k["line"].as_str()).unwrap_or_default();
        if tx.execute("UPDATE tasks SET attention='idle',line=?1,turned=unixepoch() WHERE id=?2 AND attempt=?3 AND attention='background'", params![line, t.id, t.attempt])? != 1 { continue; }
        tx.execute("DELETE FROM facts WHERE task=?1 AND key='background'", [t.id])?;
        tx.execute("INSERT INTO events(task,kind,data) VALUES (?1,'attention','idle')", [t.id])?;
        tx.execute("INSERT INTO events(task,kind,data) VALUES (?1,'background',?2)", params![t.id, format!("ended: {why}")])?;
        add_step(tx, t.id, &Step { text: format!("Review: {why}"), fold: None })?;
        delegation::settled(tx, t.id, "ended its turn and waits (Review)")?;
        ended += 1;
    }
    Ok(ended)
}

pub(super) fn any_over(db: &Connection, now: i64, probe_fs: bool) -> Result<bool> {
    let mut q = db.prepare_cached(
        "SELECT (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='background' AND json_valid(f.value) AND json_extract(f.value,'$.attempt')=tasks.attempt), \
         (SELECT f.value FROM facts f WHERE f.task=tasks.id AND f.key='agents.open' AND json_valid(f.value) AND json_extract(f.value,'$.attempt')=tasks.attempt) \
         FROM tasks WHERE attention='background' AND state IN ('starting','running')",
    )?;
    let parse = |s: Option<String>| s.and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(Value::is_object);
    for row in q.query_map([], |r| Ok((parse(r.get(0)?), parse(r.get(1)?).unwrap_or_else(|| json!({})))))? {
        let (hold, agents) = row?;
        if matches!(eval_now(hold.as_ref(), &agents, now, probe_fs), Some(Now::Over(_))) { return Ok(true); }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The board keeps the ids of an attempt's first 50 sub-agents. A later one that a Stop lists is
    // counted by its own start and stop, as those are, and is no background command.
    #[test]
    fn a_sub_agent_past_those_kept_by_id_is_no_command() {
        let stop = |id: &str, kind: &str| left(&json!({ "background_tasks": [{ "id": id, "type": kind }] }));
        let ids: Vec<String> = (0..MOST_LISTED).map(|n| format!("a{n}")).collect();
        let full: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(holding(&stop("b1", "shell"), &full).len(), 1);
        assert_eq!(holding(&stop("a1", "subagent"), &full).len(), 0);
        // One the board never saw start is still something at work.
        assert_eq!(holding(&stop("a9", "subagent"), &["a1"]).len(), 1);
        assert_eq!(holding(&stop("a50", "subagent"), &full).len(), 0, "The 51st is no command");
    }

    // A clock that was wrong and was set back leaves times to come behind it. They hold a task no
    // longer than the same time gone by would, and never for the days until they come.
    #[test]
    fn a_time_to_come_holds_nothing_for_good() {
        let now = 1_800_000_000;
        for (heard, open) in [(now - 60, 1), (now + 60, 1), (now - SILENT, 0), (now + 86_400, 0)] {
            assert_eq!(live(&json!({ "open": 1, "heard": heard }), now), open, "heard {} s ago", now - heard);
        }
        for (since, on) in [(now - 60, true), (now + 60, true), (now - MOST, false), (now + 86_400, false)] {
            let kept = json!({ "since": since, "commands": [{ "id": "b1", "type": "shell" }], "agents": 0 });
            assert_eq!(matches!(eval_now(Some(&kept), &json!({}), now, false), Some(Now::Held(_))), on, "since {} s ago", now - since);
        }
    }
}
