//! Sign-in allowance history, per-task deltas, daily usage rollups, and linear burn-rate ETA.
//!
//! Adapted from `src/usage-history.ts` and `docs/parity/FEATURES.md` F51, F56, F173, and F213 in
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, LICENSE). Kept:
//! dedup/15-min interval, 1 MiB / 2000-line compaction, reset/unknown rules, sweep-line
//! concurrency, and burn-rate ETA thresholds.
use crate::board::{Board, Run, Task};
use crate::limits;
use crate::usage::{self, Reading, Window};
use crate::util::{fsx::{read_capped, read_tail_bytes, read_tail_lines}, path::is_symlink_or_reparse, text::clip_chars, time::format_utc_day};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::{BTreeMap, HashMap, HashSet}, fs, io::Write, path::PathBuf, sync::{Arc, Mutex}, time::SystemTime};

const REPEAT_AFTER: u64 = 15 * 60;
const COMPACT_BYTES: u64 = 1 << 20;
const MAX_HISTORY_READ: usize = (4 * COMPACT_BYTES) as usize;
const KEEP_LINES: usize = 2000;
const COMPACT_TARGET_BYTES: usize = 512 * 1024;
pub const NEAR: u64 = 15 * 60;
const SOON: u64 = 2 * 60;
pub const SHARED: &str = "Account points moved while tasks ran; concurrent sessions on the same sign-in share its windows.";

#[derive(Serialize, Deserialize, Clone)]
pub struct Line {
    pub provider: String, #[serde(default)] pub dir: String,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub email: String,
    pub at: u64, #[serde(default)] pub windows: Vec<Window>,
}

pub fn file(provider: &str, dir: &str) -> Result<PathBuf> {
    let name = limits::file_name(provider, dir);
    Ok(usage::folder()?.join(format!("{}.history.jsonl", name.strip_suffix(".json").unwrap_or(&name))))
}

pub fn record(reading: &Reading) -> Result<()> {
    if reading.at == 0 || reading.at != reading.asked || reading.windows.is_empty() { return Ok(()); }
    let path = file(&reading.provider, &reading.dir)?;
    ensure!(!is_symlink_or_reparse(&path), "Refusing to write symlinked history file {}", path.display());
    fs::create_dir_all(usage::folder()?)?;
    let lock = crate::util::fsx::open_private_options().create(true).read(true).write(true).truncate(false).open(path.with_extension("lock"))?;
    lock.lock()?;
    let line = Line { provider: reading.provider.clone(), dir: reading.dir.clone(), email: reading.email.clone(), at: reading.at, windows: reading.windows.clone() };
    if let Some(last) = read_tail_lines(&path, 8192).ok().and_then(|ls| ls.into_iter().rev().find_map(|l| serde_json::from_str::<Line>(&l).ok())) {
        if line.at < last.at || (last.email == line.email && last.windows == line.windows && line.at - last.at < REPEAT_AFTER) { return Ok(()); }
    }
    crate::util::fsx::open_private_options().create(true).append(true).open(&path)?.write_all(format!("{}\n", serde_json::to_string(&line)?).as_bytes())?;
    if fs::symlink_metadata(&path)?.len() > COMPACT_BYTES {
        let (bytes, on_boundary) = read_tail_bytes(&path, MAX_HISTORY_READ)?;
        let text = String::from_utf8_lossy(&bytes);
        let mut iter = text.lines();
        if !on_boundary { let _ = iter.next(); }
        let lines: Vec<&str> = iter.filter(|l| !l.trim().is_empty()).collect();
        let mut kept = &lines[lines.len().saturating_sub(KEEP_LINES)..];
        let mut size: usize = kept.iter().map(|l| l.len() + 1).sum();
        if size as u64 >= COMPACT_BYTES - 8 * 1024 {
            while kept.len() > 1 && size > COMPACT_TARGET_BYTES { size -= kept[0].len() + 1; kept = &kept[1..]; }
        }
        crate::util::fsx::atomic_write_private(&path, format!("{}\n", kept.join("\n")).as_bytes())?;
    }
    Ok(())
}

type Kept = HashMap<PathBuf, (SystemTime, u64, Arc<Vec<Line>>)>;
static READ: Mutex<Option<Kept>> = Mutex::new(None);

pub fn read(provider: &str, dir: &str) -> Arc<Vec<Line>> {
    let Ok(path) = file(provider, dir) else { return Arc::default() };
    if is_symlink_or_reparse(&path) { return Arc::default(); }
    let Some(stamp) = fs::symlink_metadata(&path).ok().filter(|m| m.is_file()).and_then(|m| Some((m.modified().ok()?, m.len()))) else { return Arc::default() };
    if let Ok(k) = READ.lock() {
        if let Some((a, l, ls)) = k.as_ref().and_then(|m| m.get(&path)) { if (*a, *l) == stamp { return ls.clone(); } }
    }
    let bytes = read_capped(&path, MAX_HISTORY_READ).unwrap_or_default();
    let mut lines: Vec<Line> = String::from_utf8_lossy(&bytes).lines().filter_map(|l| serde_json::from_str::<Line>(l).ok())
        .filter(|l| l.provider == provider && l.dir == dir && l.at > 0).collect();
    lines.sort_by_key(|l| l.at);
    let lines = Arc::new(lines);
    if let Ok(mut k) = READ.lock() {
        let map = k.get_or_insert_with(HashMap::new);
        if map.len() > 64 { map.clear(); }
        map.insert(path, (stamp.0, stamp.1, lines.clone()));
    }
    lines
}

// ---- Local clock (shared lazy in-memory SQLite) + sorted binary-searched day boundaries

static CLOCK: Mutex<Option<rusqlite::Connection>> = Mutex::new(None);

fn with_clock<T>(f: impl FnOnce(&rusqlite::Connection) -> Option<T>) -> Option<T> {
    let mut g = CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() { *g = rusqlite::Connection::open_in_memory().ok(); }
    f(g.as_ref()?)
}

pub fn local(at: u64, format: &str) -> String {
    let Ok(ts) = i64::try_from(at) else { return String::new() };
    with_clock(|c| c.query_row("SELECT strftime(?2,?1,'unixepoch','localtime')", rusqlite::params![ts, format], |r| r.get::<_, Option<String>>(0)).ok().flatten()).unwrap_or_default()
}
pub fn from_local(written: &str) -> Option<u64> {
    with_clock(|c| c.query_row("SELECT CAST(strftime('%s',?1,'utc') AS INTEGER)", [written], |r| r.get::<_, Option<i64>>(0)).ok().flatten())
        .and_then(|at| u64::try_from(at).ok())
}
pub fn day(at: u64) -> String { local(at, "%Y-%m-%d") }
pub fn when(at: u64, now: u64) -> String { if day(at) == day(now) { local(at, "%H:%M") } else { local(at, "%Y-%m-%d %H:%M") } }

#[derive(Default)]
struct DayCache(Vec<(i64, i64, String)>);
impl DayCache {
    fn bounds(&mut self, at: u64) -> (i64, i64, String) {
        let t = i64::try_from(at).unwrap_or(i64::MAX);
        let pos = self.0.partition_point(|&(s, _, _)| s <= t);
        if pos > 0 {
            let (s, e, ref d) = self.0[pos - 1];
            if t >= s && t < e { return (s, e, d.clone()); }
        }
        let hit = with_clock(|c| c.query_row(
            "SELECT d, CAST(strftime('%s',d,'utc') AS INTEGER), CAST(strftime('%s',d,'+1 day','utc') AS INTEGER) FROM (SELECT date(?1,'unixepoch','localtime') AS d)",
            [t], |r| Ok((r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(0)?)),
        ).ok()).unwrap_or_else(|| { let s = t.div_euclid(86_400) * 86_400; (s, s + 86_400, format_utc_day(t)) });
        let ins = self.0.partition_point(|&(s, _, _)| s < hit.0);
        if self.0.get(ins).is_none_or(|&(s, _, _)| s != hit.0) {
            self.0.insert(ins, hit.clone());
        }
        hit
    }
}

// ---- Per-run & per-task deltas

pub fn name(w: &Window) -> String {
    let span = match w.minutes {
        m if m == 7 * 24 * 60 => "weekly".to_owned(),
        m if m % 1440 == 0 => format!("{}-day", m / 1440),
        m if m % 60 == 0 => format!("{}-hour", m / 60),
        m => format!("{m}-minute"),
    };
    if w.of.is_empty() { span } else { format!("{} {span}", w.of) }
}

fn same_window(a: &Window, b: &Window) -> bool { a.minutes == b.minutes && a.of == b.of }
fn round(p: f64) -> f64 { (p * 10.0).round() / 10.0 }
#[derive(Clone, Copy, PartialEq)]
enum Moved { Points(f64), Reset, Unknown }

/// Binary-searches sorted `lines` for start/end readings around a run.
fn ends(lines: &[Line], started: u64, ended: Option<u64>) -> Option<(&Line, &Line)> {
    let p = lines.partition_point(|l| l.at < started);
    let first = (p > 0 && started - lines[p - 1].at <= NEAR).then(|| p - 1)
        .or_else(|| (p < lines.len() && lines[p].at - started <= SOON && ended.is_none_or(|e| lines[p].at <= e)).then_some(p))?;
    let (start, later) = (&lines[first], &lines[first + 1..]);
    let end = match ended {
        Some(e) => later.get(later.partition_point(|l| l.at < e)).filter(|l| l.at - e <= NEAR)?,
        None => later.last().filter(|l| l.at >= started)?,
    };
    if !start.email.is_empty() && !end.email.is_empty() && start.email != end.email { return None; }
    Some((start, end))
}

fn measure(lines: &[Line], started: u64, ended: Option<u64>) -> Option<Vec<(Window, Moved)>> {
    let (start, end) = ends(lines, started, ended)?;
    let eff = |w: &Window| if w.resets.is_some_and(|r| r <= started) { (0.0, None) } else { (w.used, w.resets) };
    let mut out: Vec<(Window, Moved)> = end.windows.iter().map(|e| {
        let m = match start.windows.iter().find(|s| same_window(s, e)) {
            Some(s) => {
                let (su, sr) = eff(s);
                if sr.is_some_and(|r| r <= end.at) || e.used < su { Moved::Reset } else { Moved::Points(e.used - su) }
            }
            None => Moved::Unknown,
        };
        (e.clone(), m)
    }).collect();
    for s in &start.windows {
        if !end.windows.iter().any(|e| same_window(s, e)) { out.push((s.clone(), Moved::Unknown)); }
    }
    Some(out)
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Total {
    pub window: String, #[serde(default)] pub minutes: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub of: String,
    #[serde(default)] pub points: Option<f64>, #[serde(default)] pub measured: u32,
    #[serde(default)] pub reset: u32, #[serde(default)] pub unknown: u32,
}

#[derive(Serialize, Clone, Default, PartialEq)]
pub struct Moves { pub windows: Vec<Total>, pub runs: u32, pub unknown: u32 }

impl Moves {
    fn add(&mut self, measured: Option<&[(Window, Moved)]>) {
        self.runs += 1;
        let Some(measured) = measured else { self.unknown += 1; return };
        for (w, m) in measured {
            let at = self.windows.iter().position(|t| t.minutes == w.minutes && t.of == w.of).unwrap_or_else(|| {
                self.windows.push(Total { window: name(w), minutes: w.minutes, of: w.of.clone(), points: None, measured: 0, reset: 0, unknown: 0 });
                self.windows.len() - 1
            });
            let t = &mut self.windows[at];
            match m {
                Moved::Points(p) => { t.points = Some(round(t.points.unwrap_or(0.0) + p)); t.measured += 1; }
                Moved::Reset => t.reset += 1,
                Moved::Unknown => t.unknown += 1,
            }
        }
    }
}

pub fn moved(windows: &[Total], what: &str) -> String {
    let pts = |p: f64| {
        let s = round(p);
        let n = if s.fract() == 0.0 { format!("{s:.0}") } else { format!("{s:.1}") };
        format!("+{n} {}", if s == 1.0 { "pt" } else { "pts" })
    };
    windows.iter().filter_map(|t| match t.points {
        Some(p) if t.reset > 0 => Some(format!("{} {} (and a reset during the {what})", pts(p), t.window)),
        Some(p) => Some(format!("{} {}", pts(p), t.window)),
        None if t.reset > 0 => Some(format!("{}: reset during the {what}", t.window)),
        None => None,
    }).collect::<Vec<_>>().join(" · ")
}

pub fn fill(board: &Board, tasks: &mut [Task]) -> Result<()> {
    if tasks.is_empty() { return Ok(()); }
    let runs = if tasks.len() == 1 { board.runs_for(tasks[0].id)? } else { board.runs()? };
    if runs.is_empty() { return Ok(()); }
    let (mut kept, mut by_task): (HashMap<(&str, &str), Arc<Vec<Line>>>, HashMap<u32, Vec<&Run>>) = (HashMap::new(), HashMap::new());
    for r in &runs {
        kept.entry((r.provider.as_str(), r.dir.as_str())).or_insert_with(|| read(&r.provider, &r.dir));
        by_task.entry(r.task).or_default().push(r);
    }
    for t in tasks {
        t.usage = by_task.get(&t.id).filter(|rs| !rs.is_empty()).map(|rs| {
            let mut moves = Moves::default();
            for r in rs { moves.add(kept.get(&(r.provider.as_str(), r.dir.as_str())).filter(|_| !r.lost).and_then(|ls| measure(ls, r.started, r.ended)).as_deref()); }
            let mut v = serde_json::to_value(&moves).unwrap_or_default();
            v["open"] = json!(rs.last().is_some_and(|r| r.ended.is_none()));
            v
        });
    }
    Ok(())
}

pub fn said(usage: &Value) -> Option<(String, String)> {
    let moves: Vec<Total> = serde_json::from_value(usage.get("windows")?.clone()).ok()?;
    let (runs, unknown, open) = (usage["runs"].as_u64()?, usage["unknown"].as_u64().unwrap_or(0), usage["open"] == true);
    let line = moved(&moves, "task");
    if line.is_empty() {
        return Some((
            format!("Account usage: unknown{}", if open { " so far" } else { "" }),
            format!("No reading of its sign-in was taken within {} min before a run started and after it ended. Readings are taken with  entomatica account sync", NEAR / 60),
        ));
    }
    let mut note = "What its sign-in moved while this task ran: other sessions on the same sign-in count too.".to_owned();
    if unknown > 0 { note.push_str(&format!(" {unknown} of {runs} runs had no reading within {} min of its start or end, so this is a part.", NEAR / 60)); }
    else if moves.iter().any(|t| t.unknown > 0) { note.push_str(" A window was not in the readings at both ends of every run, so its figure is a part."); }
    Some((format!("Account usage moved {line}{}.", if open { " so far" } else { "" }), note))
}

// ---- Daily rollup: O(Runs log Runs) sweep-line concurrency + cached local day bounds

fn concurrent_flags(runs: &[Run], now: u64) -> Vec<bool> {
    let mut flags = vec![false; runs.len()];
    let mut groups: HashMap<(&str, &str), Vec<(u64, u8, usize)>> = HashMap::new();
    for (idx, r) in runs.iter().enumerate() {
        let end = r.ended.unwrap_or(now);
        if r.started < end { groups.entry((r.provider.as_str(), r.dir.as_str())).or_default().extend([(r.started, 1, idx), (end, 0, idx)]); }
    }
    for mut evs in groups.into_values() {
        evs.sort_unstable();
        let (mut active, mut unmarked) = (HashMap::<u32, usize>::new(), HashSet::<usize>::new());
        for (_, kind, idx) in evs {
            let task = runs[idx].task;
            if kind == 1 {
                *active.entry(task).or_insert(0) += 1;
                if active.len() >= 2 { flags[idx] = true; for u in unmarked.drain() { flags[u] = true; } } else { unmarked.insert(idx); }
            } else {
                unmarked.remove(&idx);
                if let Some(c) = active.get_mut(&task) { *c -= 1; if *c == 0 { active.remove(&task); } }
            }
        }
    }
    flags
}

pub fn daily(board: &Board, tasks: &[Task], days: u32, now: u64) -> Result<Value> {
    let runs = board.runs()?;
    let (concurrent, titles) = (concurrent_flags(&runs, now), tasks.iter().map(|t| (t.id, t.title.as_str())).collect::<HashMap<_, _>>());
    let mut cache = DayCache::default();
    let (from_start, _, from) = cache.bounds(now.saturating_sub(u64::from(days.max(1) - 1) * 86_400));
    let mut by_day: BTreeMap<String, Vec<(&Run, bool, bool)>> = BTreeMap::new();
    for (idx, run) in runs.iter().enumerate() {
        let Some(ended) = run.ended.filter(|&e| e as i64 >= from_start) else { continue };
        let (s_day, e_day, on) = cache.bounds(ended);
        if on >= from { by_day.entry(on).or_default().push((run, concurrent[idx], (run.started as i64) < s_day || (run.started as i64) >= e_day)); }
    }
    let out: Vec<Value> = by_day.into_iter().rev().map(|(on, list)| {
        let mut sign_ins: Vec<((&str, &str), Vec<(&Run, bool, bool)>)> = Vec::new();
        for item in list {
            let k = (item.0.provider.as_str(), item.0.dir.as_str());
            match sign_ins.iter_mut().find(|(x, _)| *x == k) { Some((_, l)) => l.push(item), None => sign_ins.push((k, vec![item])) }
        }
        let rows: Vec<Value> = sign_ins.into_iter().map(|((provider, dir), list)| {
            let lines = read(provider, dir);
            let (mut whole, mut map): (Moves, HashMap<u32, (Moves, bool, bool)>) = (Moves::default(), HashMap::new());
            for &(r, conc, cross) in &list {
                let m = (!r.lost).then(|| measure(&lines, r.started, r.ended)).flatten();
                whole.add(m.as_deref());
                let e = map.entry(r.task).or_default();
                e.0.add(m.as_deref()); e.1 |= conc; e.2 |= cross;
            }
            let primary = whole.windows.first().map(|w| (w.minutes, w.of.as_str()));
            let score = |m: &Moves| primary.and_then(|(min, of)| m.windows.iter().find(|t| t.minutes == min && t.of == of)).and_then(|t| t.points).unwrap_or(-1.0);
            let mut by_task: Vec<_> = map.into_iter().collect();
            by_task.sort_by(|a, b| score(&b.1.0).total_cmp(&score(&a.1.0)).then(a.0.cmp(&b.0)));
            let task_rows: Vec<Value> = by_task.into_iter().map(|(id, (m, conc, cross))| {
                let title = titles.get(&id).copied();
                json!({ "id": id, "title": title.unwrap_or_default(), "deleted": title.is_none(), "windows": m.windows, "runs": m.runs, "unknown": m.unknown, "concurrent": conc, "crossed_midnight": cross })
            }).collect();
            json!({
                "provider": provider, "dir": dir, "called": usage::called_at(provider, dir),
                "windows": whole.windows, "runs": whole.runs, "unknown": whole.unknown,
                "concurrent": list.iter().any(|s| s.1), "crossed_midnight": list.iter().any(|s| s.2), "tasks": task_rows,
            })
        }).collect();
        json!({ "day": on, "sign_ins": rows })
    }).collect();
    Ok(json!({ "days": out, "from": from, "note": SHARED }))
}

fn marks(row: &Value) -> String {
    let (runs, unknown) = (row["runs"].as_u64().unwrap_or(0), row["unknown"].as_u64().unwrap_or(0));
    let mut s = vec![format!("{runs} run{}", if runs == 1 { "" } else { "s" })];
    if unknown > 0 { s.push(format!("{unknown} unknown")); }
    for w in row["windows"].as_array().into_iter().flatten() {
        if let Some(r) = w["reset"].as_u64().filter(|&r| r > 0 && w["points"].is_number()) {
            s.push(format!("{r} crossed a {} reset", w["window"].as_str().unwrap_or_default()));
        }
    }
    if row["concurrent"] == true { s.push("concurrent".to_owned()); }
    if row["crossed_midnight"] == true { s.push("crossed midnight".to_owned()); }
    s.join(", ")
}

pub fn table(daily: &Value) -> String {
    let days = daily["days"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if days.is_empty() { return format!("No task ran on a sign-in since {}.", daily["from"].as_str().unwrap_or_default()); }
    let fig = |r: &Value| { let l = moved(&serde_json::from_value::<Vec<Total>>(r["windows"].clone()).unwrap_or_default(), "day"); if l.is_empty() { "unknown".to_owned() } else { l } };
    let mut out = Vec::new();
    for d in days {
        out.push(d["day"].as_str().unwrap_or_default().to_owned());
        for row in d["sign_ins"].as_array().into_iter().flatten() {
            let called = format!("{} ({})", row["called"].as_str().unwrap_or_default(), row["provider"].as_str().unwrap_or_default());
            out.push(format!("  {:<34} {}   {}", crate::view::clean(&called), fig(row), marks(row)));
            for t in row["tasks"].as_array().into_iter().flatten() {
                let title = match t["title"].as_str().unwrap_or_default() { "" => "(deleted)".to_owned(), s => crate::view::clean(s) };
                out.push(format!("    {:<32} {}   {}", clip_chars(&format!("#{} {title}", t["id"]), 32), fig(t), marks(t)));
            }
        }
    }
    out.extend([String::new(), SHARED.to_owned()]);
    out.join("\n")
}

pub fn runs_out(lines: &[Line], window: &Window, now: u64) -> Option<(u64, f64)> {
    let lookback: u64 = if window.minutes < 1440 { 2 * 3600 } else { 12 * 3600 };
    let (lo, hi) = (lines.partition_point(|l| l.at.saturating_add(lookback) < now), lines.partition_point(|l| l.at <= now.saturating_add(60)));
    let pts: Vec<_> = lines[lo..hi].iter().filter_map(|l| l.windows.iter().find(|w| same_window(w, window)).map(|w| (l.at, w.used, w.resets))).collect();
    let last = *pts.last().filter(|_| pts.len() >= 2)?;
    let resets = last.2.filter(|&r| r > now && (20.0..100.0).contains(&last.1))?;
    let mut cycle = vec![last];
    for p in pts.iter().rev().skip(1) {
        if p.2.is_some_and(|r| r.abs_diff(resets) > 120) || p.1 > cycle[cycle.len() - 1].1 + 10.0 { break; }
        cycle.push(*p);
    }
    cycle.reverse();
    let first = cycle[0];
    if cycle.len() < 2 || last.0 - first.0 < 300 || last.1 - first.1 < 1.0 { return None; }
    let n = cycle.len() as f64;
    let (mx, my) = (cycle.iter().map(|p| (p.0 - first.0) as f64).sum::<f64>() / n, cycle.iter().map(|p| p.1).sum::<f64>() / n);
    let (sxx, sxy) = cycle.iter().fold((0.0, 0.0), |(xx, xy), p| { let dx = (p.0 - first.0) as f64 - mx; (xx + dx * dx, xy + dx * (p.1 - my)) });
    let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
    let per_hour = slope * 3600.0;
    if !slope.is_finite() || slope <= 0.0 || per_hour < 0.5 { return None; }
    let at = (last.0 as f64 + (100.0 - last.1) / slope).round();
    (at.is_finite() && at > now as f64 && at < resets as f64).then_some((at as u64, round(per_hour)))
}
