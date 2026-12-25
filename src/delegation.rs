//! Delegation: the user lets one task's session start, stop, edit and close the tasks it opened,
//! and those they opened, within limits the user sets. Every act is on the record of both tasks.
//!
//! The limits and their defaults (4 open at once, 100 opened in all, 4 levels deep, at most 8),
//! the rule that a permission never widens on the way down, the message a parent is left when a
//! task below it settles, and the conditions on closing a task whose work is in already follow
//! `src/orchestrator.ts` (`DEFAULT_CAPS`, the refusals of `add` and
//! `finish`) and `docs/parity/FEATURES.md` (F71, F117, F120, F153, F189), from
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE
//! file). The code is new. What changed: the limits are the user's alone, set with a verb on one
//! task, and can be changed and taken back; there is no plan to approve, no run, no coordinator and
//! no adopting or claiming; every task's session has a grant by default, which the user can turn off
//! for the board, and a session acts only on tasks opened below its own; a fourth limit counts how many of them run at once; closing needs the work in
//! the project's branch only, not on a remote; and nothing is typed into another session.
//!
//! This is a part of `board`, so that a grant, its limits and the tasks they count are read and
//! written inside the board's own transactions.
use super::{add_step, capacity, fact, set_fact, Board, Step};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

/// How many tasks opened under a grant may be open (not done) at once, unless the user says.
pub const OPEN: u32 = 4;
/// How many tasks may be opened under a grant in all.
pub const TOTAL: u32 = 100;
/// How many levels below the task that holds the grant a task may be opened.
pub const DEPTH: u32 = 4;
/// The deepest a grant can allow.
pub const MOST_DEPTH: u32 = 8;
// The lines of a task's record of delegation that are kept.
const MOST_LOG: usize = 400;
/// How the message a task is left when a task opened under a grant settles begins.
pub(crate) const SETTLED: &str = "Settled: ";

/// The limits a grant is given or changed with. None keeps what the grant has, or the default.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub open: Option<u32>,
    pub total: Option<u32>,
    pub depth: Option<u32>,
    pub running: Option<u32>,
}

/// Whether every task's session may open, start, stop, edit and close tasks of its own. It may,
/// unless the user turned it off for the board (`pref ui.auto_delegate` 0, false or off).
pub fn auto_delegate_enabled(db: &Board) -> bool {
    on_by_default(&db.db)
}

fn on_by_default(db: &Connection) -> bool {
    let kept: Option<String> = db
        .query_row("SELECT value FROM prefs WHERE key='ui.auto_delegate'", [], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    !matches!(kept.unwrap_or_default().trim().to_ascii_lowercase().as_str(), "0" | "false" | "off")
}

fn parse_limit(value: Option<&Value>, max: Option<u32>) -> Option<u32> {
    let n = value?.as_u64().and_then(|v| u32::try_from(v).ok())?;
    if n == 0 || max.is_some_and(|m| n > m) {
        return None;
    }
    Some(n)
}

/// Optional limit overrides for auto-delegation (`pref ui.auto_delegate_limits` as JSON).
/// Accepts any valid subset of `open`, `total`, `depth` (<= `MOST_DEPTH`), and `running`.
/// Falls back to `Limits::default()` if the preference is absent or invalid JSON.
pub fn auto_delegate_limits(db: &Board) -> Limits {
    let Some(raw) = db.pref("ui.auto_delegate_limits").ok().flatten() else {
        return Limits::default();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw.trim()) else {
        return Limits::default();
    };
    Limits {
        open: parse_limit(map.get("open"), None),
        total: parse_limit(map.get("total"), None),
        depth: parse_limit(map.get("depth"), Some(MOST_DEPTH)),
        running: parse_limit(map.get("running"), None),
    }
}

/// How wide a permission is, narrowest first. An empty one is the provider's own default, which
/// asks before it acts.
pub fn width(permission: &str) -> u32 {
    match permission.trim() {
        "plan" => 0,
        "edits" => 2,
        "auto" => 3,
        "bypass" => 4,
        _ => 1,
    }
}

fn said(permission: &str) -> String {
    if permission.trim().is_empty() {
        "the provider's own default".to_owned()
    } else {
        permission.trim().to_owned()
    }
}

fn grant(db: &Connection, id: u32) -> Result<Option<Value>> {
    Ok(fact(db, id, "delegation")?
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|kept| kept.is_object() && counts(db, kept)))
}

/// Whether a kept grant counts. The one a task has by default, marked `auto`, does only while the
/// board has that on. One the user gave always does.
pub(super) fn counts(db: &Connection, grant: &Value) -> bool {
    grant["auto"] != true || on_by_default(db)
}

fn number(grant: &Value, key: &str) -> u32 {
    grant[key].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0)
}

// How many of the tasks opened under a grant may run at once: never more than the board's own
// limit as it stands now, which is all that counts when nobody named another.
fn at_once(grant: &Value, board_limit: u32) -> u32 {
    match number(grant, "running") {
        0 => board_limit,
        named => named.min(board_limit),
    }
}

fn parent(db: &Connection, id: u32) -> Result<Option<u32>> {
    Ok(db
        .query_row("SELECT parent FROM tasks WHERE id=?1", [id], |r| r.get::<_, Option<u32>>(0))
        .optional()?
        .flatten())
}

// The task whose grant a task opened at `id` falls under: `id` itself or the nearest task above it
// that holds one, with how many levels `id` is below it (0 for the holder itself).
fn holder(db: &Connection, id: u32) -> Result<Option<(u32, u32)>> {
    let mut at = Some(id);
    let mut levels = 0;
    let mut seen = Vec::new();
    while let Some(task) = at {
        if seen.contains(&task) {
            break;
        }
        seen.push(task);
        if grant(db, task)?.is_some() {
            return Ok(Some((task, levels)));
        }
        at = parent(db, task)?;
        levels += 1;
    }
    Ok(None)
}

/// Every task below `id` by parent, with its state and how many levels below it is.
pub(crate) fn descendants(all: &[(u32, Option<u32>, String)], id: u32) -> Vec<(u32, String, u32)> {
    let mut out: Vec<(u32, String, u32)> = Vec::new();
    let mut level = vec![id];
    let mut depth = 0;
    while !level.is_empty() && depth < 64 {
        depth += 1;
        let mut next = Vec::new();
        for (task, above, state) in all {
            if above.is_some_and(|p| level.contains(&p)) && *task != id && !out.iter().any(|(o, _, _)| o == task) {
                out.push((*task, state.clone(), depth));
                next.push(*task);
            }
        }
        level = next;
    }
    out
}

// The tasks opened under the grant `holder` holds: below it by parent, and opened by a session
// under that grant. A task the user added there is not one of them.
fn opened_under(db: &Connection, holder: u32) -> Result<Vec<(u32, String, u32)>> {
    let all: Vec<(u32, Option<u32>, String)> = {
        let mut query = db.prepare("SELECT id,parent,state FROM tasks")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let marked: Vec<u32> = {
        let mut query = db.prepare("SELECT task FROM facts WHERE key='delegation.holder' AND value=?1")?;
        let rows = query.query_map([holder.to_string()], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    Ok(descendants(&all, holder)
        .into_iter()
        .filter(|(task, _, _)| marked.contains(task))
        .collect())
}

/// What a client is shown of a grant: its limits, when it was given, and how much of each is used.
/// The limit on running tasks is never more than the board's own.
pub(super) fn shown(grant: &Value, under: &[(u32, String, u32)], board_limit: u32) -> Value {
    json!({
        "open": number(grant, "open"),
        "total": number(grant, "total"),
        "depth": number(grant, "depth"),
        "running": at_once(grant, board_limit),
        "since": grant["at"],
        "used": {
            "open": under.iter().filter(|(_, state, _)| state != "done").count(),
            "total": number(grant, "opened"),
            "running": under.iter().filter(|(_, state, _)| matches!(state.as_str(), "starting" | "running")).count(),
            "depth": under.iter().map(|(_, _, depth)| *depth).max().unwrap_or(0),
        },
    })
}

// One line of a task's record of delegation, which keeps more than its timeline does.
fn log(db: &Connection, task: u32, by: Option<u32>, about: u32, text: &str) -> Result<()> {
    let mut lines: Vec<Value> = fact(db, task, "delegation.log")?
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let now: i64 = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
    lines.push(json!({ "at": now, "by": by, "task": about, "text": text }));
    let extra = lines.len().saturating_sub(MOST_LOG);
    lines.drain(..extra);
    set_fact(db, task, "delegation.log", &Value::Array(lines).to_string())
}

// One thing done under a grant, or to one, on a task's record: an event, a line of its timeline
// and a line of its record of delegation. `by` is the task whose session did it, None the user.
fn note_on(db: &Connection, task: u32, by: Option<u32>, about: u32, text: &str) -> Result<()> {
    let data = json!({ "by": by, "task": about, "text": text }).to_string();
    db.execute(
        "INSERT INTO events(task,kind,data) VALUES (?1,'delegation',?2)",
        params![task, data],
    )?;
    add_step(db, task, &Step { text: text.to_owned(), fold: None })?;
    log(db, task, by, about, text)
}

// The same, on both tasks: what the acting task's record says, and what the other's says.
fn both(db: &Connection, actor: u32, target: u32, mine: &str, theirs: &str) -> Result<()> {
    note_on(db, actor, Some(actor), target, mine)?;
    note_on(db, target, Some(actor), target, theirs)
}

fn limits_text(grant: &Value, board_limit: u32) -> String {
    format!(
        "{} open at once, {} in all, {} level{} deep, {} running at once",
        number(grant, "open"),
        number(grant, "total"),
        number(grant, "depth"),
        if number(grant, "depth") == 1 { "" } else { "s" },
        at_once(grant, board_limit),
    )
}

/// What `add` does under a grant, inside its transaction, before the task is there: the limits
/// of the grant the parent falls under, and the permission the task starts with. `opener` is the
/// task whose session adds it. Returns the grant's holder and the permission, or None when the
/// parent falls under no grant.
pub(super) fn admit(
    db: &Connection,
    parent_id: u32,
    opener: u32,
    permission: Option<&str>,
) -> Result<Option<(u32, String)>> {
    let Some((holder_id, levels)) = holder(db, parent_id)? else {
        return Ok(None);
    };
    // What it does goes on the opener's record, so the opener has to be a task of this board.
    let own: String = db
        .query_row("SELECT permission FROM tasks WHERE id=?1", [opener], |r| r.get(0))
        .optional()?
        .with_context(|| format!("Task #{opener}, whose session asks, is not on this board. Nothing was added"))?;
    let grant = grant(db, holder_id)?.context("The grant changed")?;
    let depth = levels + 1;
    let (open, total, deepest) = (number(&grant, "open"), number(&grant, "total"), number(&grant, "depth"));
    ensure!(
        depth <= deepest,
        "#{holder_id}'s delegation lets tasks be opened at most {deepest} level{} below it (depth limit {deepest}), and this one would be {depth} levels below. Nothing was added",
        if deepest == 1 { "" } else { "s" }
    );
    let under = opened_under(db, holder_id)?;
    let still = under.iter().filter(|(_, state, _)| state != "done").count();
    ensure!(
        still < open as usize,
        "#{holder_id}'s delegation lets {open} task{} opened under it be open at once (open limit {open}), and {still} are. Close one or wait for one to be done. Nothing was added",
        if open == 1 { "" } else { "s" }
    );
    let opened = number(&grant, "opened");
    ensure!(
        opened < total,
        "#{holder_id}'s delegation lets {total} task{} be opened under it in all (total limit {total}), and {opened} have been. Nothing was added",
        if total == 1 { "" } else { "s" }
    );
    // A permission never widens on the way down: no wider than its parent's, and no wider than
    // that of the task whose session opens it, as the original's `childPermission` holds a child
    // to its maker's own. A task given none starts with the narrower of the two.
    let theirs: String = db.query_row("SELECT permission FROM tasks WHERE id=?1", [parent_id], |r| r.get(0))?;
    let permission = match permission.map(str::trim) {
        Some(asked) if width(asked) > width(&theirs) => bail!(
            "A task opened under delegation starts with a permission no wider than its parent's, and #{parent_id} has {}. Nothing was added",
            said(&theirs)
        ),
        Some(asked) if width(asked) > width(&own) => bail!(
            "A task opened under delegation starts with a permission no wider than that of the task whose session opens it, and #{opener} has {}. Nothing was added",
            said(&own)
        ),
        Some(asked) => asked.to_owned(),
        None if width(&own) < width(&theirs) => own,
        None => theirs,
    };
    Ok(Some((holder_id, permission)))
}

/// What `add` records once the task is there: whose grant it was opened under and by which task,
/// one more task opened in all, and the act on both tasks' records.
pub(super) fn admitted(db: &Connection, opener: u32, holder_id: u32, id: u32, title: &str) -> Result<()> {
    set_fact(db, id, "delegation.holder", &holder_id.to_string())?;
    set_fact(db, id, "delegation.opener", &opener.to_string())?;
    if let Some(mut grant) = grant(db, holder_id)? {
        grant["opened"] = json!(number(&grant, "opened") + 1);
        set_fact(db, holder_id, "delegation", &grant.to_string())?;
    }
    let under = if holder_id == opener {
        "under its delegation".to_owned()
    } else {
        format!("under #{holder_id}'s delegation")
    };
    both(
        db,
        opener,
        id,
        &format!("Opened #{id} \"{title}\" {under}"),
        &format!("Opened by #{opener} {under}"),
    )
}

/// The message a task opened under a grant leaves the task that opened it when it settles, written
/// in the caller's transaction as `send` would leave it. `how` says how it settled. Nothing for a
/// task the user added.
pub(super) fn settled(db: &Connection, id: u32, how: &str) -> Result<()> {
    let Some(opener) = fact(db, id, "delegation.opener")?.and_then(|n| n.trim().parse::<u32>().ok()) else {
        return Ok(());
    };
    let title: String = db
        .query_row("SELECT title FROM tasks WHERE id=?1", [id], |r| r.get(0))
        .optional()?
        .unwrap_or_default();
    let reply: Option<String> = db
        .query_row(
            "SELECT reply FROM turns WHERE task=?1 AND reply<>'' ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let mut body = format!("{SETTLED}#{id} \"{title}\" {how}.");
    match reply {
        Some(reply) => {
            let lines: Vec<String> = reply
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .take(3)
                .map(|line| super::cut(line, 200))
                .collect();
            body.push_str("\nIts last answer begins:\n");
            body.push_str(&lines.join("\n"));
        }
        None => body.push_str("\nIt has given no answer the board heard."),
    }
    body.push_str(&format!("\nRead all of it with  show {id}"));
    // A task that opened it and has since been deleted has nobody to tell.
    let left: Option<i64> = db
        .query_row(
            "INSERT INTO notes(task,sender,body) SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM tasks WHERE id=?1) RETURNING id",
            params![opener, id, body],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(note) = left {
        db.execute(
            "INSERT INTO events(task,kind,data) VALUES (?1,'note',?2)",
            params![opener, note.to_string()],
        )?;
    }
    Ok(())
}

impl Board {
    /// The user lets a task's session act on the tasks it opens, within these limits, or changes
    /// the limits of a grant it has. Returns whether the grant is new, and the grant as kept.
    pub fn delegate(&mut self, id: u32, given: &Limits) -> Result<(bool, Value)> {
        self.grant_to(id, given, false)
    }

    // `auto` is the grant every task's session has by default: a task below that holds one of its
    // own keeps it, and the record does not say the user gave it.
    fn grant_to(&mut self, id: u32, given: &Limits, auto: bool) -> Result<(bool, Value)> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: String = tx
            .query_row("SELECT state FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .context("Unknown task")?;
        ensure!(state != "done", "Task #{id} is done. Nothing was changed");
        if let Some((above, _)) = holder(&tx, id)?.filter(|(above, _)| *above != id) {
            bail!("Task #{id} is below #{above}, which holds a grant of delegation, and the tasks it opens count against that one. Nothing was changed");
        }
        let all: Vec<(u32, Option<u32>, String)> = {
            let mut query = tx.prepare("SELECT id,parent,state FROM tasks")?;
            let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (inner, _, _) in descendants(&all, id) {
            ensure!(
                auto || grant(&tx, inner)?.is_none(),
                "Task #{inner}, below #{id}, holds a grant of delegation. Take that one back first with  entomatica delegate {inner} --off. Nothing was changed"
            );
        }
        let board_limit = capacity(&tx)?;
        let before = grant(&tx, id)?;
        let kept = |key: &str| before.as_ref().map(|g| number(g, key)).filter(|n| *n > 0);
        let open = given.open.or_else(|| kept("open")).unwrap_or(OPEN);
        let total = given.total.or_else(|| kept("total")).unwrap_or(TOTAL);
        let depth = given.depth.or_else(|| kept("depth")).unwrap_or(DEPTH);
        let running = given.running.or_else(|| kept("running"));
        ensure!(
            open > 0 && total > 0 && depth > 0 && running != Some(0),
            "Each limit is a positive number. Nothing was changed"
        );
        ensure!(
            depth <= MOST_DEPTH,
            "Tasks can be opened at most {MOST_DEPTH} levels deep. Nothing was changed"
        );
        ensure!(
            auto || given.running.is_none_or(|n| n <= board_limit),
            "At most {board_limit} of its tasks can run at once: that is the board's own limit, which  entomatica limit N  changes. Nothing was changed"
        );
        let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let mut kept_grant = json!({
            "open": open,
            "total": total,
            "depth": depth,
            "running": running,
            "opened": before.as_ref().map_or(0, |g| number(g, "opened")),
            "at": before.as_ref().and_then(|g| g["at"].as_i64()).unwrap_or(now),
        });
        if auto {
            kept_grant["auto"] = json!(true);
        }
        set_fact(&tx, id, "delegation", &kept_grant.to_string())?;
        let text = if auto {
            format!("May run subtasks of its own: {}", limits_text(&kept_grant, board_limit))
        } else if before.is_none() {
            format!("Delegation allowed by you: {}", limits_text(&kept_grant, board_limit))
        } else {
            format!("Delegation limits changed by you: {}", limits_text(&kept_grant, board_limit))
        };
        note_on(&tx, id, auto.then_some(id), id, &text)?;
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok((before.is_none(), kept_grant))
    }

    /// The user takes a grant back. The tasks opened under it stay as they are.
    pub fn undelegate(&mut self, id: u32) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            grant(&tx, id)?.is_some(),
            "Task #{id} has no grant of delegation. Nothing was changed"
        );
        tx.execute("DELETE FROM facts WHERE task=?1 AND key='delegation'", [id])?;
        note_on(&tx, id, None, id, "Delegation taken back by you")?;
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// A task's grant as a client is shown it, if it has one.
    pub fn grant(&self, id: u32) -> Result<Option<Value>> {
        let Some(kept) = grant(&self.db, id)? else {
            return Ok(None);
        };
        Ok(Some(shown(&kept, &opened_under(&self.db, id)?, capacity(&self.db)?)))
    }

    /// The task holding the grant that `id` falls under: `id` itself or a task above it.
    pub fn under_grant(&self, id: u32) -> Result<Option<u32>> {
        Ok(holder(&self.db, id)?.map(|(holder_id, _)| holder_id))
    }

    /// A task's record of what was done under a grant and to it, oldest first.
    pub fn delegation_log(&self, id: u32) -> Result<Value> {
        Ok(fact(&self.db, id, "delegation.log")?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!([])))
    }

    // Whether `target` is below `caller` and was opened by a session under a grant.
    fn below(&self, caller: u32, target: u32) -> Result<bool> {
        let all: Vec<(u32, Option<u32>, String)> = {
            let mut query = self.db.prepare("SELECT id,parent,state FROM tasks")?;
            let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        Ok(descendants(&all, caller).iter().any(|(task, _, _)| *task == target)
            && fact(&self.db, target, "delegation.holder")?.is_some())
    }

    /// Whether what a session of `caller` asks of `target` goes by delegation: `caller` holds a
    /// grant, or by the board's default `target` is one of the tasks below it that a session opened.
    pub fn delegator(&mut self, caller: u32, target: u32) -> Result<bool> {
        if grant(&self.db, caller)?.is_some() {
            return Ok(true);
        }
        if !auto_delegate_enabled(self) || !self.below(caller, target)? {
            return Ok(false);
        }
        self.maybe_auto_delegate(caller)?;
        Ok(true)
    }

    /// Whether a session of `caller` may do `what` to `target` under a grant: `caller` holds one,
    /// or the board lets every task delegate, and `target` was opened below it. The words of a refusal say which it was.
    pub fn acting(&self, caller: u32, target: u32, what: &str) -> Result<()> {
        ensure!(
            grant(&self.db, caller)?.is_some() || auto_delegate_enabled(self),
            "Only the user {what}, unless the user lets task #{caller} delegate with  entomatica delegate {caller}. From a session, leave a message with  entomatica send ID --text ..."
        );
        ensure!(
            target != caller,
            "Task #{caller} is this session's own task, and delegation reaches only the tasks it opened. Only the user {what} on it. Nothing was changed"
        );
        let known: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
            [target],
            |r| r.get(0),
        )?;
        ensure!(known, "Unknown task #{target}");
        ensure!(
            self.below(caller, target)?,
            "Task #{target} is not below #{caller}: delegation reaches only the tasks #{caller} opened under it and those they opened. Only the user {what} on it. Nothing was changed"
        );
        Ok(())
    }

    /// Whether one more of the tasks opened under `caller`'s grant may start now, by its limit on
    /// running tasks, which is never more than the board's own.
    pub fn may_run(&self, caller: u32) -> Result<()> {
        let kept = grant(&self.db, caller)?.context("The grant was taken back")?;
        let limit = at_once(&kept, capacity(&self.db)?);
        let running = opened_under(&self.db, caller)?
            .iter()
            .filter(|(_, state, _)| matches!(state.as_str(), "starting" | "running"))
            .count();
        ensure!(
            running < limit as usize,
            "#{caller}'s delegation lets {limit} task{} opened under it run at once (running limit {limit}), and {running} {}. Nothing was started",
            if limit == 1 { "" } else { "s" },
            if running == 1 { "does" } else { "do" }
        );
        Ok(())
    }

    /// Put one act of a session under a grant on both tasks' records.
    pub fn acted(&self, actor: u32, target: u32, mine: &str, theirs: &str) -> Result<()> {
        both(&self.db, actor, target, mine, theirs)
    }

    /// The grant every task's session has by default, given when it opens its first subtask.
    /// Nothing is done when the board has it turned off, or when the task holds a grant, falls
    /// under one above it (whose limits count), is done or is gone. Its limits hold back nothing
    /// but tasks without end: the board's own limit on running tasks still counts.
    pub fn maybe_auto_delegate(&mut self, opener_id: u32) -> Result<bool> {
        if !auto_delegate_enabled(self) || self.under_grant(opener_id)?.is_some() {
            return Ok(false);
        }
        let open: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND state<>'done')",
            [opener_id],
            |r| r.get(0),
        )?;
        if !open {
            return Ok(false);
        }
        // The board's own limit on running tasks may change later, so it is not kept as the task's.
        let limits = Limits { running: auto_delegate_limits(self).running, ..default_limits(self) };
        let (is_new, kept) = self.grant_to(opener_id, &limits, true)?;
        let data = json!({
            "open": number(&kept, "open"),
            "total": number(&kept, "total"),
            "depth": number(&kept, "depth"),
            "running": at_once(&kept, capacity(&self.db)?),
        })
        .to_string();
        self.record(opener_id, "auto_delegated", &data)?;
        Ok(is_new)
    }
}

/// The limits of the default grant: the user's (`pref ui.auto_delegate_limits`), else as many open
/// as in all and as deep as a grant can go.
pub fn default_limits(db: &Board) -> Limits {
    let mut limits = auto_delegate_limits(db);
    limits.open = limits.open.or(limits.total).or(Some(TOTAL));
    limits.depth = limits.depth.or(Some(MOST_DEPTH));
    let board = capacity(&db.db).unwrap_or(1);
    limits.running = Some(limits.running.map_or(board, |n| n.min(board)));
    limits
}

#[cfg(test)]
mod auto_delegate_tests {
    use super::*;
    use crate::board::Fields;

    fn board_with_task(limit: u32) -> (tempfile::TempDir, Board, u32) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        Board::init(&root, limit).unwrap();
        let mut db = Board::open(&root).unwrap();
        let id = db
            .add(Some("Parent"), true, false, &Fields::default())
            .unwrap();
        (tmp, db, id)
    }

    #[test]
    fn on_by_default_and_off_by_the_setting() {
        let (_tmp, mut db, id) = board_with_task(4);
        assert!(auto_delegate_enabled(&db));
        for off in ["0", "false", " Off "] {
            db.set_pref("ui.auto_delegate", off).unwrap();
            assert!(!auto_delegate_enabled(&db));
        }
        assert!(!db.maybe_auto_delegate(id).unwrap());
        assert!(db.grant(id).unwrap().is_none());
        let events = db.events(Some(id), 0, 50).unwrap();
        assert!(events.iter().all(|e| e.kind != "auto_delegated"));
        // A task that is gone is given nothing, and is no error.
        db.set_pref("ui.auto_delegate", "1").unwrap();
        assert!(!db.maybe_auto_delegate(999).unwrap());
    }

    // A subtask's session acts on the tasks below it, never on its parent or a sibling.
    #[test]
    fn a_subtask_runs_its_own_subtasks() {
        let (_tmp, mut db, lead) = board_with_task(4);
        assert!(db.maybe_auto_delegate(lead).unwrap());
        let mut under = |parent: u32| {
            db.add(Some("Sub"), true, false, &Fields { parent: Some(parent), opener: Some(parent), ..Fields::default() }).unwrap()
        };
        let child = under(lead);
        let sibling = under(lead);
        let inner = under(child);
        assert!(db.delegator(child, inner).unwrap());
        db.acting(child, inner, "stops a session").unwrap();
        db.acting(lead, inner, "stops a session").unwrap();
        for other in [lead, sibling] {
            assert!(!db.delegator(child, other).unwrap());
            assert!(db.acting(child, other, "stops a session").is_err());
        }
    }

    #[test]
    fn enabled_grants_logs_event_and_is_idempotent() {
        let (_tmp, mut db, id) = board_with_task(4);
        assert!(db.maybe_auto_delegate(id).unwrap());
        let grant = db.grant(id).unwrap().expect("grant should exist");
        assert_eq!(grant["open"], TOTAL);
        assert_eq!(grant["total"], TOTAL);
        assert_eq!(grant["depth"], MOST_DEPTH);
        assert_eq!(grant["running"], 4);

        let events = db.events(Some(id), 0, 50).unwrap();
        let auto_events: Vec<_> = events
            .iter()
            .filter(|e| e.kind == "auto_delegated")
            .collect();
        assert_eq!(auto_events.len(), 1);
        let payload: Value = serde_json::from_str(&auto_events[0].data).unwrap();
        assert_eq!(payload["open"], TOTAL);
        assert_eq!(payload["total"], TOTAL);
        assert_eq!(payload["depth"], MOST_DEPTH);
        assert_eq!(payload["running"], 4);

        // Calling again when already granted is a no-op.
        assert!(!db.maybe_auto_delegate(id).unwrap());
        let auto_events_after = db
            .events(Some(id), 0, 50)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "auto_delegated")
            .count();
        assert_eq!(auto_events_after, 1);
    }

    // Turned off for the board, it is off for a task whose session ran subtasks before that too.
    #[test]
    fn turned_off_it_is_off_for_a_task_that_had_it() {
        let (_tmp, mut db, id) = board_with_task(4);
        db.maybe_auto_delegate(id).unwrap();
        let child = db
            .add(Some("Sub"), true, false, &Fields { parent: Some(id), opener: Some(id), ..Fields::default() })
            .unwrap();
        db.acting(id, child, "stops a session").unwrap();

        db.set_pref("ui.auto_delegate", "0").unwrap();
        assert!(db.grant(id).unwrap().is_none());
        assert!(db.task(id).unwrap().delegation.is_none());
        assert_eq!(db.under_grant(child).unwrap(), None);
        assert!(!db.delegator(id, child).unwrap());
        assert!(db.acting(id, child, "stops a session").is_err());

        // A grant of the user's own counts all the same, and does not turn into a default one.
        db.delegate(id, &Limits { open: Some(2), ..Limits::default() }).unwrap();
        db.acting(id, child, "stops a session").unwrap();
        assert_eq!(db.grant(id).unwrap().unwrap()["open"], 2);
    }

    // Nobody set a limit on running subtasks, so the board's own counts, also after it changes.
    #[test]
    fn a_default_grant_follows_the_boards_limit() {
        let (_tmp, mut db, id) = board_with_task(1);
        db.maybe_auto_delegate(id).unwrap();
        for _ in 0..2 {
            let sub = db
                .add(Some("Sub"), true, false, &Fields { parent: Some(id), opener: Some(id), ..Fields::default() })
                .unwrap();
            db.db.execute("UPDATE tasks SET state='running' WHERE id=?1", [sub]).unwrap();
        }
        assert!(db.may_run(id).is_err());
        db.set_limit(3).unwrap();
        assert_eq!(db.grant(id).unwrap().unwrap()["running"], 3);
        db.may_run(id).unwrap();

        // One the user set is kept, and is never more than the board's.
        db.delegate(id, &Limits { running: Some(2), ..Limits::default() }).unwrap();
        assert!(db.may_run(id).unwrap_err().to_string().contains("(running limit 2), and 2 do"));
        db.set_limit(1).unwrap();
        assert_eq!(db.grant(id).unwrap().unwrap()["running"], 1);
        db.set_limit(9).unwrap();
        assert_eq!(db.grant(id).unwrap().unwrap()["running"], 2);
    }

    #[test]
    fn child_under_grant_never_auto_escalates() {
        let (_tmp, mut db, parent_id) = board_with_task(4);
        db.set_pref("ui.auto_delegate", "1").unwrap();
        assert!(auto_delegate_enabled(&db));
        assert!(db.maybe_auto_delegate(parent_id).unwrap());

        let child_id = db
            .add(
                Some("Child"),
                true,
                false,
                &Fields {
                    parent: Some(parent_id),
                    opener: Some(parent_id),
                    ..Fields::default()
                },
            )
            .unwrap();
        assert_eq!(db.under_grant(child_id).unwrap(), Some(parent_id));
        assert!(!db.maybe_auto_delegate(child_id).unwrap());
        assert!(db.grant(child_id).unwrap().is_none());
        let child_auto = db
            .events(Some(child_id), 0, 50)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "auto_delegated")
            .count();
        assert_eq!(child_auto, 0);
    }

    #[test]
    fn custom_limits_json_and_malformed_fallback() {
        let (_tmp, mut db, id) = board_with_task(4);
        assert_eq!(auto_delegate_limits(&db), Limits::default());

        // Malformed / non-object JSON falls back to defaults.
        for bad in ["{not json", "[1,2,3]", "null", ""] {
            db.set_pref("ui.auto_delegate_limits", bad).unwrap();
            assert_eq!(auto_delegate_limits(&db), Limits::default());
        }

        // Invalid individual fields are ignored; valid subset is preserved.
        db.set_pref(
            "ui.auto_delegate_limits",
            r#"{"open": 2, "total": 0, "depth": 99, "running": "bad"}"#,
        )
        .unwrap();
        assert_eq!(
            auto_delegate_limits(&db),
            Limits {
                open: Some(2),
                total: None,
                depth: None,
                running: None,
            }
        );

        // Valid custom subset applies on auto-delegation.
        db.set_pref("ui.auto_delegate", "1").unwrap();
        db.set_pref(
            "ui.auto_delegate_limits",
            r#"{"open": 2, "total": 15, "depth": 2, "running": 1}"#,
        )
        .unwrap();
        assert!(db.maybe_auto_delegate(id).unwrap());
        let grant = db.grant(id).unwrap().unwrap();
        assert_eq!(grant["open"], 2);
        assert_eq!(grant["total"], 15);
        assert_eq!(grant["depth"], 2);
        assert_eq!(grant["running"], 1);
    }
}
