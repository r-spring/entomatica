//! Done tasks the user no longer wants on the board are removed after a number of days (F217):
//! `prune [--days N] [--dry-run]`, or the board's `ui.retention_days` preference. Nothing is
//! removed unless one of them says how long to keep them, and `--dry-run` only lists them.
//!
//! The original app prunes its board's artifacts after `entomatical.retention.doneDays`
//! (`pruneBoardArtifacts` in `src/board.ts`, r-spring/entomatical
//! `development/entomatica` at 1a7e7f0, GNU GPL version 3, by its LICENSE file), as
//! `docs/parity/FEATURES.md` describes it. No code is carried over. What
//! differs: a task is removed the way `delete ID` removes one, so its branch and folder (gone
//! already for a finished worktree task) are left alone; nothing runs on a timer; and a done task
//! is kept while a task that is kept names it as its parent.
//!
//! This file needs nothing else of the crate: the board is reached through `Store`, so that
//! `tests/guard_limits.rs` can include it by its path.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

/// The board preference that keeps done tasks this many days. Absent, empty, `0` or `off`
/// keeps them for good.
pub const PREF: &str = "ui.retention_days";
/// The most days that can be given: a hundred years.
pub const MOST_DAYS: u32 = 36_500;
const DAY: i64 = 24 * 60 * 60;

/// A task on the board, as much of it as pruning needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: u32,
    pub title: String,
    pub state: String,
    /// When it last changed, in seconds since 1970: for a done task, when it was done.
    pub updated: i64,
    pub parent: Option<u32>,
}

/// The board, as pruning reaches it.
pub trait Store {
    /// Every task on the board.
    fn rows(&mut self) -> Result<Vec<Row>>;
    /// Remove one task, as `delete ID` does.
    fn remove(&mut self, id: u32) -> Result<()>;
}

fn whole_days(text: &str) -> Option<u32> {
    text.trim().parse::<u32>().ok().filter(|n| (1..=MOST_DAYS).contains(n))
}

/// How many days done tasks are kept: `--days` when given, else the preference. None keeps them
/// for good.
pub fn days(flag: Option<&str>, pref: Option<&str>) -> Result<Option<u32>> {
    if let Some(given) = flag {
        return whole_days(given)
            .map(Some)
            .ok_or_else(|| anyhow!("--days takes a whole number of days from 1 to {MOST_DAYS}, not {given:?}"));
    }
    match pref.map(str::trim) {
        None | Some("" | "0") => Ok(None),
        Some(value) if value.eq_ignore_ascii_case("off") => Ok(None),
        Some(value) => whole_days(value).map(Some).ok_or_else(|| {
            anyhow!("The preference {PREF} is {value:?}: it takes a whole number of days from 1 to {MOST_DAYS}, or 0 for off")
        }),
    }
}

/// The done tasks older than `days` at `now`, in number order, less any that a task which stays
/// names as its parent.
pub fn due(rows: &[Row], days: u32, now: i64) -> Vec<Row> {
    let before = now.saturating_sub(i64::from(days).saturating_mul(DAY));
    let mut due: Vec<&Row> = rows.iter().filter(|r| r.state == "done" && r.updated > 0 && r.updated <= before).collect();
    // A parent stays while a child stays, and that child may itself have been due: go round
    // until nothing changes.
    loop {
        let stays = |id: u32| !due.iter().any(|r| r.id == id);
        let held: Vec<u32> = due
            .iter()
            .filter(|r| rows.iter().any(|child| child.parent == Some(r.id) && stays(child.id)))
            .map(|r| r.id)
            .collect();
        if held.is_empty() {
            break;
        }
        due.retain(|r| !held.contains(&r.id));
    }
    let mut due: Vec<Row> = due.into_iter().cloned().collect();
    due.sort_by_key(|r| r.id);
    due
}

/// What pruning did, or with `dry_run` would do.
#[derive(Debug)]
pub struct Report {
    pub days: u32,
    pub dry_run: bool,
    pub removed: Vec<Row>,
    /// Tasks that could not be removed, and why.
    pub failed: Vec<(u32, String)>,
}

// How many ancestor links lie above `id`, guarded against corrupt cycles.
fn depth(id: u32, rows: &[Row]) -> usize {
    let mut d = 0;
    let mut cur = rows.iter().find(|r| r.id == id).and_then(|r| r.parent);
    let mut seen = vec![id];
    while let Some(parent) = cur {
        if seen.contains(&parent) {
            break;
        }
        seen.push(parent);
        d += 1;
        cur = rows.iter().find(|r| r.id == parent).and_then(|r| r.parent);
    }
    d
}

/// Remove the done tasks older than `days`, or with `dry_run` only list them. Children are
/// removed before their parents; if a child cannot be removed its parent is kept too.
pub fn run(store: &mut impl Store, days: u32, dry_run: bool, now: i64) -> Result<Report> {
    let all = store.rows()?;
    let mut due = due(&all, days, now);
    due.sort_by_key(|r| (std::cmp::Reverse(depth(r.id, &all)), r.id));
    let mut report = Report { days, dry_run, removed: Vec::new(), failed: Vec::new() };
    let mut blocked_parents = std::collections::HashSet::new();
    for row in due {
        if dry_run {
            report.removed.push(row);
            continue;
        }
        if blocked_parents.contains(&row.id) {
            if let Some(parent) = row.parent {
                blocked_parents.insert(parent);
            }
            report.failed.push((row.id, "a child task could not be removed".to_owned()));
            continue;
        }
        match store.remove(row.id) {
            Ok(()) => report.removed.push(row),
            Err(error) => {
                if let Some(parent) = row.parent {
                    blocked_parents.insert(parent);
                }
                report.failed.push((row.id, format!("{error:#}")));
            }
        }
    }
    Ok(report)
}

impl Report {
    /// What happened, for a person.
    pub fn text(&self) -> String {
        let verb = if self.dry_run { "would be removed" } else { "removed" };
        let mut out = match self.removed.len() {
            0 => format!("No done task is older than {} days. Nothing was removed.", self.days),
            n => format!("{n} done task{} older than {} days {verb}:", if n == 1 { "" } else { "s" }, self.days),
        };
        for row in &self.removed {
            out.push_str(&format!("\n  #{} {}", row.id, row.title.chars().filter(|c| !c.is_control()).collect::<String>()));
        }
        for (id, why) in &self.failed {
            out.push_str(&format!("\n  #{id} was not removed: {why}"));
        }
        if self.dry_run && !self.removed.is_empty() {
            out.push_str("\nNothing was removed. Run it again without --dry-run to remove them.");
        }
        out
    }

    /// The same for a client.
    pub fn json(&self) -> Value {
        json!({
            "days": self.days,
            "dry_run": self.dry_run,
            "removed": self.removed.iter().map(|r| json!({ "id": r.id, "title": r.title, "updated": r.updated })).collect::<Vec<_>>(),
            "failed": self.failed.iter().map(|(id, why)| json!({ "id": id, "why": why })).collect::<Vec<_>>(),
        })
    }
}
