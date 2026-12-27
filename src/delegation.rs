//! Delegation: lets a task's session start, stop, edit and close tasks it opened (and those they
//! opened) within limits, recording every act on both tasks.
//!
//! Defaults (4 open, 100 total, 4 levels deep, max 8), non-widening child permissions, settled
//! messages, and close conditions follow `src/orchestrator.ts` (`DEFAULT_CAPS`, `add`/`finish`
//! refusals) and `docs/parity/FEATURES.md` (F71, F117, F120, F153, F189) from
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3). New code:
//! per-task user limits, auto-delegation by default (disableable per board), fourth running-task
//! cap, local-branch close check, and no cross-session typing. Runs inside `board` transactions.
use super::{add_step, capacity, fact, set_fact, Board, Step};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};

pub const OPEN: u32 = 4;
pub const TOTAL: u32 = 100;
pub const DEPTH: u32 = 4;
pub const MOST_DEPTH: u32 = 8;
const MOST_LOG: usize = 400;
pub(crate) const SETTLED: &str = "Settled: ";

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits { pub open: Option<u32>, pub total: Option<u32>, pub depth: Option<u32>, pub running: Option<u32> }

#[derive(Default, Serialize, Deserialize)]
struct Grant {
    #[serde(default)] open: u32, #[serde(default)] total: u32, #[serde(default)] depth: u32,
    #[serde(default)] running: Option<u32>, #[serde(default)] opened: u32, #[serde(default)] at: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] auto: bool,
}

impl Grant {
    fn at_once(&self, board_limit: u32) -> u32 {
        self.running.filter(|&n| n > 0).map_or(board_limit, |n| n.min(board_limit))
    }
    fn limits_text(&self, board_limit: u32) -> String {
        format!("{} open at once, {} in all, {} level{} deep, {} running at once",
            self.open, self.total, self.depth, if self.depth == 1 { "" } else { "s" }, self.at_once(board_limit))
    }
    fn to_shown(&self, under: &[(u32, String, u32)], board_limit: u32) -> Value {
        json!({
            "open": self.open, "total": self.total, "depth": self.depth,
            "running": self.at_once(board_limit), "since": self.at,
            "used": {
                "open": under.iter().filter(|(_, s, _)| s != "done").count(),
                "total": self.opened,
                "running": under.iter().filter(|(_, s, _)| matches!(s.as_str(), "starting" | "running")).count(),
                "depth": under.iter().map(|(_, _, d)| *d).max().unwrap_or(0),
            },
        })
    }
}

pub fn auto_delegate_enabled(db: &Board) -> bool { on_by_default(&db.db) }
pub(super) fn on_by_default(db: &Connection) -> bool {
    let kept: Option<String> = db.query_row("SELECT value FROM prefs WHERE key='ui.auto_delegate'", [], |r| r.get(0)).optional().ok().flatten();
    !matches!(kept.unwrap_or_default().trim().to_ascii_lowercase().as_str(), "0" | "false" | "off")
}
fn parse_limit(value: Option<&Value>, max: Option<u32>) -> Option<u32> {
    value?.as_u64().and_then(|v| u32::try_from(v).ok()).filter(|&n| n > 0 && max.is_none_or(|m| n <= m))
}
pub fn auto_delegate_limits(db: &Board) -> Limits {
    let Some(Value::Object(map)) = db.pref("ui.auto_delegate_limits").ok().flatten().and_then(|r| serde_json::from_str::<Value>(r.trim()).ok()) else { return Limits::default() };
    Limits { open: parse_limit(map.get("open"), None), total: parse_limit(map.get("total"), None), depth: parse_limit(map.get("depth"), Some(MOST_DEPTH)), running: parse_limit(map.get("running"), None) }
}
pub fn width(permission: &str) -> u32 { match permission.trim() { "plan" => 0, "edits" => 2, "auto" => 3, "bypass" => 4, _ => 1 } }

/// Returns `true` if `asked` widens beyond `ceiling`. Switching from an explicit non-bypass
/// permission to provider default (`""`) is treated as widening because provider defaults can be
/// broader (e.g. Claude `defaultMode: "bypassPermissions"`).
pub fn widens(asked: &str, ceiling: &str) -> bool {
    let (a, c) = (asked.trim(), ceiling.trim());
    if a == c { return false; }
    if a.is_empty() && !c.is_empty() && c != "bypass" { return true; }
    width(a) > width(c)
}

/// The permission a subtask starts with when none was named: its parent's, or, where its own
/// provider has no such permission, the widest that provider has which is no wider.
pub(super) fn fit(inherited: String, provider: &str) -> Result<String> {
    let has = crate::provider::permissions(provider);
    if inherited.is_empty() || has.is_empty() || has.iter().any(|(p, ..)| *p == inherited) { return Ok(inherited); }
    has.iter().map(|(p, ..)| *p).filter(|p| !widens(p, &inherited)).max_by_key(|p| width(p)).map(str::to_owned)
        .with_context(|| format!("{provider} has no permission as narrow as its parent's, which is {inherited}. Nothing was added"))
}

/// What a task opened from a session gets if no permission is named for it: its parent's, but never one wider than
/// that of the task whose session opens it.
fn inherited(own: String, theirs: String) -> String { if widens(&theirs, &own) { own } else { theirs } }

fn said(p: &str) -> String { let t = p.trim(); if t.is_empty() { "the provider's own default".to_owned() } else { t.to_owned() } }
fn grant(db: &Connection, id: u32) -> Result<Option<Grant>> {
    Ok(fact(db, id, "delegation")?.and_then(|t| serde_json::from_str::<Grant>(&t).ok()).filter(|g| !g.auto || on_by_default(db)))
}
pub(super) fn counts(db: &Connection, grant: &Value) -> bool { grant["auto"] != true || on_by_default(db) }
pub(super) fn counts_with(grant: &Value, auto_on: bool) -> bool { grant["auto"] != true || auto_on }
fn parent(db: &Connection, id: u32) -> Result<Option<u32>> {
    Ok(db.query_row("SELECT parent FROM tasks WHERE id=?1", [id], |r| r.get::<_, Option<u32>>(0)).optional()?.flatten())
}

fn holder(db: &Connection, id: u32) -> Result<Option<(u32, u32)>> {
    let (mut at, mut levels, mut seen) = (Some(id), 0u32, HashSet::new());
    while let Some(task) = at {
        if !seen.insert(task) { break; }
        if grant(db, task)?.is_some() { return Ok(Some((task, levels))); }
        at = parent(db, task)?;
        levels += 1;
    }
    Ok(None)
}

/// Pre-indexed parent -> children adjacency map for O(N) multi-grant traversal.
pub(super) fn children_index<'a>(all: &'a [(u32, Option<u32>, String)]) -> HashMap<u32, Vec<(u32, &'a str)>> {
    let mut children: HashMap<u32, Vec<(u32, &'a str)>> = HashMap::new();
    for (task, above, state) in all {
        if let Some(p) = *above { children.entry(p).or_default().push((*task, state.as_str())); }
    }
    children
}

pub(super) fn descendants_from(children: &HashMap<u32, Vec<(u32, &str)>>, id: u32) -> Vec<(u32, String, u32)> {
    let (mut out, mut seen, mut queue) = (Vec::new(), HashSet::from([id]), VecDeque::from([(id, 0u32)]));
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= 64 { continue; }
        for &(kid, state) in children.get(&cur).into_iter().flatten() {
            if seen.insert(kid) { out.push((kid, state.to_owned(), depth + 1)); queue.push_back((kid, depth + 1)); }
        }
    }
    out
}

/// Every task below `id` by parent, with its state and how many levels below it is.
pub(crate) fn descendants(all: &[(u32, Option<u32>, String)], id: u32) -> Vec<(u32, String, u32)> {
    descendants_from(&children_index(all), id)
}

pub(super) fn opened_under(db: &Connection, holder: u32) -> Result<Vec<(u32, String, u32)>> {
    const SQL: &str = "WITH RECURSIVE tree(id,state,depth) AS (\
        SELECT id,state,1 FROM tasks WHERE parent=?1 AND id!=?1 \
        UNION SELECT t.id,t.state,tree.depth+1 FROM tasks t JOIN tree ON t.parent=tree.id WHERE tree.depth<64 AND t.id!=?1\
      ) SELECT tree.id,tree.state,MIN(tree.depth) FROM tree \
        JOIN facts f ON f.task=tree.id AND f.key='delegation.holder' AND f.value=?2 GROUP BY tree.id,tree.state";
    let mut stmt = db.prepare(SQL)?;
    let rows = stmt.query_map(params![holder, holder.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn shown(grant: &Value, under: &[(u32, String, u32)], board_limit: u32) -> Value {
    serde_json::from_value::<Grant>(grant.clone()).unwrap_or_default().to_shown(under, board_limit)
}

fn note_on(db: &Connection, task: u32, by: Option<u32>, about: u32, text: &str) -> Result<()> {
    let data = json!({ "by": by, "task": about, "text": text }).to_string();
    db.execute("INSERT INTO events(task,kind,data) VALUES (?1,'delegation',?2)", params![task, data])?;
    add_step(db, task, &Step { text: text.to_owned(), fold: None })?;
    let mut lines: Vec<Value> = fact(db, task, "delegation.log")?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let now: i64 = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
    lines.push(json!({ "at": now, "by": by, "task": about, "text": text }));
    lines.drain(..lines.len().saturating_sub(MOST_LOG));
    set_fact(db, task, "delegation.log", &Value::Array(lines).to_string())
}

fn both(db: &Connection, actor: u32, target: u32, mine: &str, theirs: &str) -> Result<()> {
    note_on(db, actor, Some(actor), target, mine)?;
    note_on(db, target, Some(actor), target, theirs)
}

/// The deleted task's own record is gone with it, so its title is kept on the record of `actor`.
pub(super) fn note_deleted(db: &Connection, actor: u32, target: u32, title: &str) -> Result<()> {
    note_on(db, actor, Some(actor), target, &format!("Deleted #{target} \"{title}\", which had never run"))
}

pub(super) fn admit(db: &Connection, parent_id: u32, opener: u32, permission: Option<&str>) -> Result<Option<(u32, String)>> {
    let Some((holder_id, levels)) = holder(db, parent_id)? else { return Ok(None) };
    let own: String = db.query_row("SELECT permission FROM tasks WHERE id=?1", [opener], |r| r.get(0))
        .optional()?.with_context(|| format!("Task #{opener}, whose session asks, is not on this board. Nothing was added"))?;
    let g = grant(db, holder_id)?.context("The grant changed")?;
    let depth = levels + 1;
    ensure!(depth <= g.depth, "#{holder_id}'s delegation lets tasks be opened at most {} level{} below it (depth limit {}), and this one would be {depth} levels below. Nothing was added",
        g.depth, if g.depth == 1 { "" } else { "s" }, g.depth);
    let still = opened_under(db, holder_id)?.iter().filter(|(_, s, _)| s != "done").count();
    ensure!(still < g.open as usize, "#{holder_id}'s delegation lets {} task{} opened under it be open at once (open limit {}), and {still} are. Close one or wait for one to be done. Nothing was added",
        g.open, if g.open == 1 { "" } else { "s" }, g.open);
    ensure!(g.opened < g.total, "#{holder_id}'s delegation lets {} task{} be opened under it in all (total limit {}), and {} have been. Nothing was added",
        g.total, if g.total == 1 { "" } else { "s" }, g.total, g.opened);
    let theirs: String = db.query_row("SELECT permission FROM tasks WHERE id=?1", [parent_id], |r| r.get(0))?;
    let perm = match permission.map(str::trim) {
        Some(a) if widens(a, &theirs) => bail!("A task opened under delegation starts with a permission no wider than its parent's, and #{parent_id} has {}. Nothing was added", said(&theirs)),
        Some(a) if widens(a, &own) => bail!("A task opened under delegation starts with a permission no wider than that of the task whose session opens it, and #{opener} has {}. Nothing was added", said(&own)),
        Some(a) => a.to_owned(),
        None => inherited(own, theirs),
    };
    Ok(Some((holder_id, perm)))
}

/// Enforces non-widening permission inheritance whenever a task is added from a session (`opener`),
/// even if the target parent has no active delegation grant (prevents narrowing escape).
pub(super) fn check_permission_ceiling(db: &Connection, opener: u32, parent_id: Option<u32>, permission: Option<&str>) -> Result<String> {
    let own: String = db.query_row("SELECT permission FROM tasks WHERE id=?1", [opener], |r| r.get(0))
        .optional()?.with_context(|| format!("Task #{opener}, whose session asks, is not on this board. Nothing was added"))?;
    let theirs: Option<String> = match parent_id {
        Some(p) => db.query_row("SELECT permission FROM tasks WHERE id=?1", [p], |r| r.get(0)).optional()?,
        None => None,
    };
    let perm = match permission.map(str::trim) {
        Some(a) if widens(a, &own) => bail!(
            "Only the user can give a task a wider permission than this session's own task has, which is {}. Nothing was added",
            said(&own)
        ),
        Some(a) if theirs.as_deref().is_some_and(|t| widens(a, t)) => bail!(
            "A task opened from a session starts with a permission no wider than its parent's, and #{} has {}. Nothing was added",
            parent_id.unwrap_or(0),
            said(theirs.as_deref().unwrap_or_default())
        ),
        Some(a) => a.to_owned(),
        None => match theirs {
            Some(t) => inherited(own, t),
            None => own,
        },
    };
    Ok(perm)
}

pub(super) fn may_run_tx(db: &Connection, caller: u32) -> Result<()> {
    let kept = grant(db, caller)?.context("The grant was taken back")?;
    let limit = kept.at_once(capacity(db)?);
    let running = opened_under(db, caller)?.iter().filter(|(_, s, _)| matches!(s.as_str(), "starting" | "running")).count();
    ensure!(running < limit as usize, "#{caller}'s delegation lets {limit} task{} opened under it run at once (running limit {limit}), and {running} {}. Nothing was started",
        if limit == 1 { "" } else { "s" }, if running == 1 { "does" } else { "do" });
    Ok(())
}

pub(super) fn admitted(db: &Connection, opener: u32, holder_id: u32, id: u32, title: &str) -> Result<()> {
    set_fact(db, id, "delegation.holder", &holder_id.to_string())?;
    set_fact(db, id, "delegation.opener", &opener.to_string())?;
    if let Some(mut g) = grant(db, holder_id)? {
        g.opened += 1;
        set_fact(db, holder_id, "delegation", &serde_json::to_string(&g)?)?;
    }
    let under = if holder_id == opener { "under its delegation".to_owned() } else { format!("under #{holder_id}'s delegation") };
    both(db, opener, id, &format!("Opened #{id} \"{title}\" {under}"), &format!("Opened by #{opener} {under}"))
}

pub(super) fn settled(db: &Connection, id: u32, how: &str) -> Result<()> {
    let Some(opener) = fact(db, id, "delegation.opener")?.and_then(|n| n.trim().parse::<u32>().ok()) else { return Ok(()) };
    let title: String = db.query_row("SELECT title FROM tasks WHERE id=?1", [id], |r| r.get(0)).optional()?.unwrap_or_default();
    let reply: Option<String> = db.query_row("SELECT reply FROM turns WHERE task=?1 AND reply<>'' ORDER BY id DESC LIMIT 1", [id], |r| r.get(0)).optional()?;
    let mut body = format!("{SETTLED}#{id} \"{title}\" {how}.");
    match reply {
        Some(r) => {
            let lines: Vec<String> = r.lines().map(str::trim).filter(|l| !l.is_empty()).take(3).map(|l| super::cut(l, 200)).collect();
            body.push_str("\nIts last answer begins:\n");
            body.push_str(&lines.join("\n"));
        }
        None => body.push_str("\nIt has given no answer the board heard."),
    }
    body.push_str(&format!("\nRead all of it with  show {id}"));
    if let Some(note) = db.query_row(
        "INSERT INTO notes(task,sender,body) SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM tasks WHERE id=?1) RETURNING id",
        params![opener, id, body], |r| r.get::<_, i64>(0),
    ).optional()? {
        db.execute("INSERT INTO events(task,kind,data) VALUES (?1,'note',?2)", params![opener, note.to_string()])?;
    }
    Ok(())
}

impl Board {
    pub fn delegate(&mut self, id: u32, given: &Limits) -> Result<(bool, Value)> { self.grant_to(id, given, false) }

    fn grant_to(&mut self, id: u32, given: &Limits, auto: bool) -> Result<(bool, Value)> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: String = tx.query_row("SELECT state FROM tasks WHERE id=?1", [id], |r| r.get(0)).optional()?.context("Unknown task")?;
        ensure!(state != "done", "Task #{id} is done. Nothing was changed");
        if let Some((above, _)) = holder(&tx, id)?.filter(|(a, _)| *a != id) {
            bail!("Task #{id} is below #{above}, which holds a grant of delegation, and the tasks it opens count against that one. Nothing was changed");
        }
        if !auto {
            const INNER_SQL: &str = "WITH RECURSIVE tree(id,depth) AS (\
                SELECT id,1 FROM tasks WHERE parent=?1 AND id!=?1 \
                UNION SELECT t.id,tree.depth+1 FROM tasks t JOIN tree ON t.parent=tree.id WHERE tree.depth<64 AND t.id!=?1\
              ) SELECT f.task,f.value FROM tree JOIN facts f ON f.task=tree.id AND f.key='delegation'";
            let mut stmt = tx.prepare(INNER_SQL)?;
            let inner: Vec<(u32, String)> = stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            for (inner_id, raw) in inner {
                let active = serde_json::from_str::<Grant>(&raw).ok().is_some_and(|g| !g.auto || on_by_default(&tx));
                ensure!(!active, "Task #{inner_id}, below #{id}, holds a grant of delegation. Take that one back first with  entomatica delegate {inner_id} --off. Nothing was changed");
            }
        }
        let board_limit = capacity(&tx)?;
        let before = grant(&tx, id)?;
        let open = given.open.or_else(|| before.as_ref().map(|g| g.open).filter(|&n| n > 0)).unwrap_or(OPEN);
        let total = given.total.or_else(|| before.as_ref().map(|g| g.total).filter(|&n| n > 0)).unwrap_or(TOTAL);
        let depth = given.depth.or_else(|| before.as_ref().map(|g| g.depth).filter(|&n| n > 0)).unwrap_or(DEPTH);
        let raw_running = given.running.or_else(|| before.as_ref().and_then(|g| g.running).filter(|&n| n > 0));
        ensure!(open > 0 && total > 0 && depth > 0 && raw_running != Some(0), "Each limit is a positive number. Nothing was changed");
        ensure!(depth <= MOST_DEPTH, "Tasks can be opened at most {MOST_DEPTH} levels deep. Nothing was changed");
        ensure!(auto || given.running.is_none_or(|n| n <= board_limit),
            "At most {board_limit} of its tasks can run at once: that is the board's own limit, which  entomatica limit N  changes. Nothing was changed");
        ensure!(auto || raw_running.is_none_or(|n| n <= open),
            "At most {open} of its tasks can run at once: the open limit is {open}. Nothing was changed");
        let running = if auto { raw_running.map(|n| n.min(open)) } else { raw_running };
        let now: i64 = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let kept_grant = Grant {
            open, total, depth, running,
            opened: before.as_ref().map_or(0, |g| g.opened),
            at: Some(before.as_ref().and_then(|g| g.at).unwrap_or(now)),
            auto,
        };
        set_fact(&tx, id, "delegation", &serde_json::to_string(&kept_grant)?)?;
        let prefix = if auto { "May run subtasks of its own" } else if before.is_none() { "Delegation allowed by you" } else { "Delegation limits changed by you" };
        note_on(&tx, id, auto.then_some(id), id, &format!("{prefix}: {}", kept_grant.limits_text(board_limit)))?;
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok((before.is_none(), serde_json::to_value(&kept_grant)?))
    }

    pub fn undelegate(&mut self, id: u32) -> Result<()> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(grant(&tx, id)?.is_some(), "Task #{id} has no grant of delegation. Nothing was changed");
        tx.execute("DELETE FROM facts WHERE task=?1 AND key='delegation'", [id])?;
        note_on(&tx, id, None, id, "Delegation taken back by you")?;
        tx.execute("UPDATE tasks SET updated=unixepoch() WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn grant(&self, id: u32) -> Result<Option<Value>> {
        let Some(kept) = grant(&self.db, id)? else { return Ok(None) };
        Ok(Some(kept.to_shown(&opened_under(&self.db, id)?, capacity(&self.db)?)))
    }

    pub fn under_grant(&self, id: u32) -> Result<Option<u32>> { Ok(holder(&self.db, id)?.map(|(h, _)| h)) }

    pub fn delegation_log(&self, id: u32) -> Result<Value> {
        Ok(fact(&self.db, id, "delegation.log")?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!([])))
    }

    fn below(&self, caller: u32, target: u32) -> Result<bool> {
        if caller == target || fact(&self.db, target, "delegation.holder")?.is_none() { return Ok(false); }
        const SQL: &str = "WITH RECURSIVE anc(id,depth) AS (\
            SELECT parent,1 FROM tasks WHERE id=?1 AND parent IS NOT NULL \
            UNION SELECT t.parent,anc.depth+1 FROM tasks t JOIN anc ON t.id=anc.id WHERE t.parent IS NOT NULL AND anc.depth<64\
          ) SELECT EXISTS(SELECT 1 FROM anc WHERE id=?2)";
        Ok(self.db.query_row(SQL, params![target, caller], |r| r.get(0))?)
    }

    pub fn delegator(&mut self, caller: u32, target: u32) -> Result<bool> {
        if holder(&self.db, caller)?.is_some() { return Ok(self.below(caller, target)?); }
        if !auto_delegate_enabled(self) || !self.below(caller, target)? { return Ok(false); }
        self.maybe_auto_delegate(caller)?;
        Ok(true)
    }

    pub fn acting(&self, caller: u32, target: u32, what: &str) -> Result<()> {
        ensure!(holder(&self.db, caller)?.is_some() || auto_delegate_enabled(self),
            "Only the user {what}, unless the user lets task #{caller} delegate with  entomatica delegate {caller}. From a session, leave a message with  entomatica send ID --text ...");
        ensure!(target != caller,
            "Task #{caller} is this session's own task, and delegation reaches only the tasks it opened. Only the user {what} on it. Nothing was changed");
        let known: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)", [target], |r| r.get(0))?;
        ensure!(known, "Unknown task #{target}");
        ensure!(self.below(caller, target)?,
            "Task #{target} is not below #{caller}: delegation reaches only the tasks #{caller} opened under it and those they opened. Only the user {what} on it. Nothing was changed");
        Ok(())
    }

    pub fn may_run(&self, caller: u32) -> Result<()> { may_run_tx(&self.db, caller) }

    pub fn acted(&self, actor: u32, target: u32, mine: &str, theirs: &str) -> Result<()> { both(&self.db, actor, target, mine, theirs) }

    pub fn maybe_auto_delegate(&mut self, opener_id: u32) -> Result<bool> {
        if !auto_delegate_enabled(self) || self.under_grant(opener_id)?.is_some() { return Ok(false); }
        let open: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND state<>'done')", [opener_id], |r| r.get(0))?;
        if !open { return Ok(false); }
        let limits = Limits { running: auto_delegate_limits(self).running, ..default_limits(self) };
        let (is_new, kept_val) = self.grant_to(opener_id, &limits, true)?;
        let kept: Grant = serde_json::from_value(kept_val)?;
        let data = json!({ "open": kept.open, "total": kept.total, "depth": kept.depth, "running": kept.at_once(capacity(&self.db)?) }).to_string();
        self.record(opener_id, "auto_delegated", &data)?;
        Ok(is_new)
    }
}

pub fn default_limits(db: &Board) -> Limits {
    let mut limits = auto_delegate_limits(db);
    let total = limits.total.unwrap_or(TOTAL);
    limits.open = Some(limits.open.unwrap_or(total).min(total));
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
        let id = db.add(Some("Parent"), true, false, &Fields::default()).unwrap();
        (tmp, db, id)
    }

    #[test]
    fn on_by_default_and_off_by_the_setting() {
        let (_tmp, mut db, id) = board_with_task(4);
        assert!(auto_delegate_enabled(&db));
        for off in ["0", "false", " Off "] { db.set_pref("ui.auto_delegate", off).unwrap(); assert!(!auto_delegate_enabled(&db)); }
        assert!(!db.maybe_auto_delegate(id).unwrap());
        assert!(db.grant(id).unwrap().is_none());
        assert!(db.events(Some(id), 0, 50).unwrap().iter().all(|e| e.kind != "auto_delegated"));
        db.set_pref("ui.auto_delegate", "1").unwrap();
        assert!(!db.maybe_auto_delegate(999).unwrap());
    }

    #[test]
    fn a_subtask_runs_its_own_subtasks() {
        let (_tmp, mut db, lead) = board_with_task(4);
        assert!(db.maybe_auto_delegate(lead).unwrap());
        let mut under = |p: u32| db.add(Some("Sub"), true, false, &Fields { parent: Some(p), opener: Some(p), ..Fields::default() }).unwrap();
        let (child, sibling) = (under(lead), under(lead));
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
        assert_eq!((&grant["open"], &grant["total"], &grant["depth"], &grant["running"]), (&json!(TOTAL), &json!(TOTAL), &json!(MOST_DEPTH), &json!(4)));
        let events = db.events(Some(id), 0, 50).unwrap();
        let auto_events: Vec<_> = events.iter().filter(|e| e.kind == "auto_delegated").collect();
        assert_eq!(auto_events.len(), 1);
        let payload: Value = serde_json::from_str(&auto_events[0].data).unwrap();
        assert_eq!((&payload["open"], &payload["total"], &payload["depth"], &payload["running"]), (&json!(TOTAL), &json!(TOTAL), &json!(MOST_DEPTH), &json!(4)));
        assert!(!db.maybe_auto_delegate(id).unwrap());
        assert_eq!(db.events(Some(id), 0, 50).unwrap().into_iter().filter(|e| e.kind == "auto_delegated").count(), 1);
    }

    #[test]
    fn turned_off_it_is_off_for_a_task_that_had_it() {
        let (_tmp, mut db, id) = board_with_task(4);
        db.maybe_auto_delegate(id).unwrap();
        let child = db.add(Some("Sub"), true, false, &Fields { parent: Some(id), opener: Some(id), ..Fields::default() }).unwrap();
        db.acting(id, child, "stops a session").unwrap();
        db.set_pref("ui.auto_delegate", "0").unwrap();
        assert!(db.grant(id).unwrap().is_none());
        assert!(db.task(id).unwrap().delegation.is_none());
        assert_eq!(db.under_grant(child).unwrap(), None);
        assert!(!db.delegator(id, child).unwrap());
        assert!(db.acting(id, child, "stops a session").is_err());
        db.delegate(id, &Limits { open: Some(2), ..Limits::default() }).unwrap();
        db.acting(id, child, "stops a session").unwrap();
        assert_eq!(db.grant(id).unwrap().unwrap()["open"], 2);
    }

    #[test]
    fn a_default_grant_follows_the_boards_limit() {
        let (_tmp, mut db, id) = board_with_task(1);
        db.maybe_auto_delegate(id).unwrap();
        for _ in 0..2 {
            let sub = db.add(Some("Sub"), true, false, &Fields { parent: Some(id), opener: Some(id), ..Fields::default() }).unwrap();
            db.db.execute("UPDATE tasks SET state='running' WHERE id=?1", [sub]).unwrap();
        }
        assert!(db.may_run(id).is_err());
        db.set_limit(3).unwrap();
        assert_eq!(db.grant(id).unwrap().unwrap()["running"], 3);
        db.may_run(id).unwrap();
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
        let child_id = db.add(Some("Child"), true, false, &Fields { parent: Some(parent_id), opener: Some(parent_id), ..Fields::default() }).unwrap();
        assert_eq!(db.under_grant(child_id).unwrap(), Some(parent_id));
        assert!(!db.maybe_auto_delegate(child_id).unwrap());
        assert!(db.grant(child_id).unwrap().is_none());
        assert_eq!(db.events(Some(child_id), 0, 50).unwrap().into_iter().filter(|e| e.kind == "auto_delegated").count(), 0);
    }

    const PERMISSIONS: [&str; 5] = ["plan", "", "edits", "auto", "bypass"];

    #[test]
    fn a_providers_default_counts_as_wider_than_any_permission_but_bypass() {
        let wider: Vec<_> = PERMISSIONS.iter().flat_map(|a| PERMISSIONS.iter().map(move |c| (*a, *c))).filter(|(a, c)| widens(a, c)).collect();
        assert_eq!(wider, [
            ("", "plan"), ("", "edits"), ("", "auto"),
            ("edits", "plan"), ("edits", ""),
            ("auto", "plan"), ("auto", ""), ("auto", "edits"),
            ("bypass", "plan"), ("bypass", ""), ("bypass", "edits"), ("bypass", "auto"),
        ]);
        assert!(!widens(" edits ", "edits"));
    }

    // With a grant of delegation and without one, for every permission of the two tasks and every one asked for.
    #[test]
    fn a_session_never_opens_a_task_with_more_than_its_own_permission() {
        let (_tmp, mut db, opener) = board_with_task(4);
        let parent = db.add(Some("Other"), true, false, &Fields::default()).unwrap();
        db.delegate(parent, &Limits::default()).unwrap();
        let named = |p: &str| if p.is_empty() { "the provider's own default".to_owned() } else { p.to_owned() };
        for own in PERMISSIONS {
            db.db.execute("UPDATE tasks SET permission=?2 WHERE id=?1", params![opener, own]).unwrap();
            assert_eq!(check_permission_ceiling(&db.db, opener, None, None).unwrap(), own);
            for theirs in PERMISSIONS {
                db.db.execute("UPDATE tasks SET permission=?2 WHERE id=?1", params![parent, theirs]).unwrap();
                let ask = |asked: Option<&str>| [
                    check_permission_ceiling(&db.db, opener, Some(parent), asked),
                    admit(&db.db, parent, opener, asked).map(|a| { let (holder, given) = a.unwrap(); assert_eq!(holder, parent); given }),
                ];
                for given in ask(None) {
                    let given = given.unwrap();
                    assert!(!widens(&given, own), "{own:?} opened {given:?} under {theirs:?}");
                    assert_eq!(given, if widens(theirs, own) { own } else { theirs });
                }
                for asked in PERMISSIONS {
                    for given in ask(Some(asked)) {
                        match given {
                            Ok(given) => assert!(given == asked && !widens(asked, own) && !widens(asked, theirs), "{own:?} opened {asked:?} under {theirs:?}"),
                            Err(why) => {
                                let why = why.to_string();
                                assert!(why.ends_with("Nothing was added"), "{why}");
                                assert!((widens(asked, own) && why.contains(&named(own))) || (widens(asked, theirs) && why.contains(&named(theirs))), "{own:?}, {theirs:?}, {asked:?}: {why}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn limits_hold_and_the_ones_not_named_stay() {
        let (_tmp, mut db, lead) = board_with_task(4);
        db.delegate(lead, &Limits { open: Some(3), total: Some(5), depth: Some(1), running: Some(2) }).unwrap();
        let log = db.delegation_log(lead).unwrap();
        assert_eq!(log[0]["text"], "Delegation allowed by you: 3 open at once, 5 in all, 1 level deep, 2 running at once");
        db.delegate(lead, &Limits { open: Some(4), ..Limits::default() }).unwrap();
        let kept = db.grant(lead).unwrap().unwrap();
        assert_eq!((&kept["open"], &kept["total"], &kept["depth"], &kept["running"]), (&json!(4), &json!(5), &json!(1), &json!(2)));
        let mut under = |p: u32| db.add(Some("Sub"), true, false, &Fields { parent: Some(p), opener: Some(p), ..Fields::default() });
        let child = under(lead).unwrap();
        assert!(under(child).unwrap_err().to_string().contains("this one would be 2 levels below"));
        // A task that the user put below it is not one that it opened.
        let users = db.add(Some("The user's"), true, false, &Fields { parent: Some(lead), ..Fields::default() }).unwrap();
        assert!(db.acting(lead, users, "stops a session").is_err());
        db.acting(lead, child, "stops a session").unwrap();
    }

    #[test]
    fn a_grant_below_another_is_taken_back_first() {
        let (_tmp, mut db, lead) = board_with_task(4);
        let child = db.add(Some("Sub"), true, false, &Fields { parent: Some(lead), ..Fields::default() }).unwrap();
        db.delegate(child, &Limits::default()).unwrap();
        assert!(db.delegate(lead, &Limits::default()).unwrap_err().to_string().contains(&format!("entomatica delegate {child} --off")));
        db.undelegate(child).unwrap();
        db.delegate(lead, &Limits::default()).unwrap();
        assert!(db.delegate(child, &Limits::default()).unwrap_err().to_string().contains(&format!("is below #{lead}")));
        db.db.execute("UPDATE tasks SET state='done' WHERE id=?1", [lead]).unwrap();
        assert!(db.delegate(lead, &Limits::default()).unwrap_err().to_string().contains("is done"));
    }

    #[test]
    fn custom_limits_json_and_malformed_fallback() {
        let (_tmp, mut db, id) = board_with_task(4);
        assert_eq!(auto_delegate_limits(&db), Limits::default());
        for bad in ["{not json", "[1,2,3]", "null", ""] {
            db.set_pref("ui.auto_delegate_limits", bad).unwrap();
            assert_eq!(auto_delegate_limits(&db), Limits::default());
        }
        db.set_pref("ui.auto_delegate_limits", r#"{"open": 2, "total": 0, "depth": 99, "running": "bad"}"#).unwrap();
        assert_eq!(auto_delegate_limits(&db), Limits { open: Some(2), total: None, depth: None, running: None });
        db.set_pref("ui.auto_delegate", "1").unwrap();
        db.set_pref("ui.auto_delegate_limits", r#"{"open": 2, "total": 15, "depth": 2, "running": 1}"#).unwrap();
        assert!(db.maybe_auto_delegate(id).unwrap());
        let grant = db.grant(id).unwrap().unwrap();
        assert_eq!((&grant["open"], &grant["total"], &grant["depth"], &grant["running"]), (&json!(2), &json!(15), &json!(2), &json!(1)));
    }
}
