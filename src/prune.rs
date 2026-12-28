//! Done-task retention pruning (F217): `prune [--days N] [--dry-run]` or `ui.retention_days`.
//! Concept follows `pruneBoardArtifacts` in `src/board.ts` (r-spring/entomatical
//! `development/entomatica` @ 1a7e7f0, GNU GPL version 3). Keeps done parents of retained tasks.
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const PREF: &str = "ui.retention_days";
pub const MOST_DAYS: u32 = 36_500;
const DAY: i64 = 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq)]
pub struct Row { pub id: u32, pub title: String, pub state: String, pub updated: i64, pub parent: Option<u32> }

pub trait Store {
    fn rows(&mut self) -> Result<Vec<Row>>;
    fn remove(&mut self, id: u32) -> Result<()>;
    /// Atomically removes `id` only if it is still `done`, last updated at or before `before`,
    /// and has no remaining children. Defaults to [`Self::remove`] for in-memory/test stores.
    fn remove_due(&mut self, id: u32, before: i64) -> Result<()> {
        let _ = before;
        self.remove(id)
    }
    /// Runs a batch of removals inside one transaction when supported by the store.
    fn in_tx<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> { f(self) }
}

#[derive(Debug)]
pub struct Report { pub days: u32, pub dry_run: bool, pub removed: Vec<Row>, pub failed: Vec<(u32, String)> }

fn whole_days(s: &str) -> Option<u32> { s.trim().parse::<u32>().ok().filter(|n| (1..=MOST_DAYS).contains(n)) }

pub fn days(flag: Option<&str>, pref: Option<&str>) -> Result<Option<u32>> {
    if let Some(g) = flag {
        return whole_days(g).map(Some).ok_or_else(|| anyhow!("--days takes a whole number of days from 1 to {MOST_DAYS}, not {g:?}"));
    }
    match pref.map(str::trim) {
        None | Some("" | "0") => Ok(None),
        Some(v) if v.eq_ignore_ascii_case("off") => Ok(None),
        Some(v) => whole_days(v).map(Some).ok_or_else(|| anyhow!("The preference {PREF} is {v:?}: it takes a whole number of days from 1 to {MOST_DAYS}, or 0 for off")),
    }
}

/// Done tasks older than `days` at `now` (ID-ordered), excluding ancestors of any retained task.
pub fn due(rows: &[Row], days: u32, now: i64) -> Vec<Row> {
    let before = now.saturating_sub(i64::from(days).saturating_mul(DAY));
    let parents: HashMap<u32, Option<u32>> = rows.iter().map(|r| (r.id, r.parent)).collect();
    let mut due_ids: HashSet<u32> = rows.iter().filter(|r| r.state == "done" && r.updated > 0 && r.updated <= before).map(|r| r.id).collect();
    for r in rows {
        if due_ids.contains(&r.id) { continue; }
        let mut cur = r.parent;
        while let Some(p) = cur {
            if !due_ids.remove(&p) { break; }
            cur = parents.get(&p).copied().flatten();
        }
    }
    let mut out: Vec<Row> = rows.iter().filter(|r| due_ids.contains(&r.id)).cloned().collect();
    out.sort_by_key(|r| r.id);
    out
}

fn depth(id: u32, parents: &HashMap<u32, Option<u32>>) -> usize {
    let (mut d, mut cur, mut seen) = (0, parents.get(&id).copied().flatten(), HashSet::from([id]));
    while let Some(p) = cur { if !seen.insert(p) { break; } d += 1; cur = parents.get(&p).copied().flatten(); }
    d
}

pub fn run(store: &mut impl Store, days: u32, dry_run: bool, now: i64) -> Result<Report> {
    let before = now.saturating_sub(i64::from(days).saturating_mul(DAY));
    let all = store.rows()?;
    let parents: HashMap<u32, Option<u32>> = all.iter().map(|r| (r.id, r.parent)).collect();
    let mut list = due(&all, days, now);
    list.sort_by_key(|r| (std::cmp::Reverse(depth(r.id, &parents)), r.id));
    let (mut report, mut blocked) = (Report { days, dry_run, removed: Vec::new(), failed: Vec::new() }, HashSet::new());
    if dry_run {
        report.removed = list;
        return Ok(report);
    }
    if !list.is_empty() {
        store.in_tx(|store| {
            for row in list {
                let fail = if blocked.contains(&row.id) { Some("a child task could not be removed".into()) }
                    else { store.remove_due(row.id, before).err().map(|e| format!("{e:#}")) };
                match fail {
                    None => report.removed.push(row),
                    Some(why) => { if let Some(p) = row.parent { blocked.insert(p); } report.failed.push((row.id, why)); }
                }
            }
            Ok(())
        })?;
    }
    Ok(report)
}

impl Report {
    pub fn text(&self) -> String {
        let verb = if self.dry_run { "would be removed" } else { "removed" };
        let mut out = match self.removed.len() {
            0 => format!("No done task is older than {} days. Nothing was removed.", self.days),
            n => format!("{n} done task{} older than {} days {verb}:", if n == 1 { "" } else { "s" }, self.days),
        };
        for r in &self.removed { out.push_str(&format!("\n  #{} {}", r.id, r.title.chars().filter(|c| !c.is_control()).collect::<String>())); }
        for (id, why) in &self.failed { out.push_str(&format!("\n  #{id} was not removed: {why}")); }
        if self.dry_run && !self.removed.is_empty() { out.push_str("\nNothing was removed. Run it again without --dry-run to remove them."); }
        out
    }

    pub fn json(&self) -> Value {
        json!({
            "days": self.days, "dry_run": self.dry_run,
            "removed": self.removed.iter().map(|r| json!({ "id": r.id, "title": r.title, "updated": r.updated })).collect::<Vec<_>>(),
            "failed": self.failed.iter().map(|(id, why)| json!({ "id": id, "why": why })).collect::<Vec<_>>(),
        })
    }
}
