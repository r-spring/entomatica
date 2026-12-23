//! Every reading of a sign-in's allowances, kept over time, and what is worked out from them: how
//! far a sign-in's windows moved while a task's sessions ran, each day's totals by sign-in and
//! task, and when a window runs out at the present rate.
//!
//! Adapted from the original app's `src/usage-history.ts` (`recordUsage`,
//! `appendBoundedJsonl`, `startReading`, `taskCost`, `dailyUsageRollup` and `burnRateEta`) and
//! the words of its `docs/parity/FEATURES.md` F51, F56, F173 and F213, r-spring/entomatical
//! `development/entomatica` at 1a7e7f0, GNU GPL version 3, by its LICENSE file. Its rules are kept:
//! a line is added when a reading differs from the last one kept or fifteen minutes have passed,
//! and the newest 2000 lines are kept once the file passes 1 MiB; a window whose reset had passed
//! at a start counts from 0, one that reset during a run or reads lower at its end gives no
//! number, and a run with no reading at either end is unknown; the rate is a straight line
//! through the readings of the present cycle, with the same thresholds. Rewritten in Rust. What
//! differs:
//!
//! - A reading is taken only when someone asks (`account sync`), so nothing is read when a session
//!   starts or ends. A run's readings are chosen from the history when they are needed: for its
//!   start, the newest reading taken at most fifteen minutes before it, or with none, the first
//!   one taken in its first two minutes (a client that asks for a reading as a task starts gets
//!   it seconds later); for its end, the first reading taken at most fifteen minutes after it;
//!   for a run still going, the newest reading taken since it started. With no such reading that
//!   end is unknown, and the run gives no number. A reading of another login on the same folder
//!   is no reading of this one.
//! - The history is one file for each sign-in in Entomatica's own home, beside its latest
//!   reading, and two commands that write it take turns under a lock.
//! - A day's runs on a sign-in overlap when their times do, which is worked out by comparing
//!   each pair, not by the original's sweep.

use std::{
    cell::RefCell,
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    board::{Board, Run, Task},
    limits,
    usage::{self, Reading, Window},
};

/// A reading is kept again, unchanged, after this long.
const REPEAT_AFTER: u64 = 15 * 60;
/// A file past this size is cut to its newest lines.
const COMPACT_BYTES: u64 = 1 << 20;
const KEEP_LINES: usize = 2000;
const COMPACT_TARGET_BYTES: usize = 512 * 1024;
/// How far from a run's start or end a reading may have been taken to stand for it.
pub const NEAR: u64 = 15 * 60;
/// How long after a run's start a reading may have been taken to stand for the start, when none
/// was taken before it.
const SOON: u64 = 2 * 60;
/// What the figures mean, in the original's words.
pub const SHARED: &str = "Account points moved while tasks ran; concurrent sessions on the same sign-in share its windows.";

/// One reading as the history keeps it.
#[derive(Serialize, Deserialize, Clone)]
pub struct Line {
    pub provider: String,
    #[serde(default)]
    pub dir: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub email: String,
    pub at: u64,
    #[serde(default)]
    pub windows: Vec<Window>,
}

/// Where a sign-in's history is kept: beside its latest reading, in Entomatica's own home.
pub fn file(provider: &str, dir: &str) -> Result<PathBuf> {
    let name = limits::file_name(provider, dir);
    let stem = name.strip_suffix(".json").unwrap_or(&name);
    Ok(usage::folder()?.join(format!("{stem}.history.jsonl")))
}

// The last whole line of a file, read from its tail.
fn newest(file: &Path) -> Option<Line> {
    let mut f = File::open(file).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(8192))).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    String::from_utf8_lossy(&tail)
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Line>(line).ok())
}

/// Add a reading that was just taken to its sign-in's history, when it differs from the last one
/// kept there or fifteen minutes have passed. Two commands that keep one at the same moment take
/// turns under a lock beside the file, and each line is written whole in one write.
pub fn record(reading: &Reading) -> Result<()> {
    if reading.at == 0 || reading.at != reading.asked || reading.windows.is_empty() {
        return Ok(());
    }
    let file = file(&reading.provider, &reading.dir)?;
    fs::create_dir_all(usage::folder()?)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(file.with_extension("lock"))?;
    lock.lock()?;
    let line = Line {
        provider: reading.provider.clone(),
        dir: reading.dir.clone(),
        email: reading.email.clone(),
        at: reading.at,
        windows: reading.windows.clone(),
    };
    if let Some(last) = newest(&file) {
        let same = last.email == line.email && last.windows == line.windows;
        // Times are whole seconds, so a reading that differs is kept within the same second, after
        // the one before it.
        if line.at < last.at || (same && line.at - last.at < REPEAT_AFTER) {
            return Ok(());
        }
    }
    let mut text = serde_json::to_string(&line)?;
    text.push('\n');
    OpenOptions::new().create(true).append(true).open(&file)?.write_all(text.as_bytes())?;
    if fs::metadata(&file)?.len() > COMPACT_BYTES {
        compact(&file)?;
    }
    Ok(())
}

// Keep the newest lines of a file that has grown too long, written whole under a name of its own.
fn compact(file: &Path) -> Result<()> {
    let bytes = fs::read(file)?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let mut kept = &lines[lines.len().saturating_sub(KEEP_LINES)..];
    let mut size: usize = kept.iter().map(|line| line.len() + 1).sum();
    if size as u64 >= COMPACT_BYTES - 8 * 1024 {
        while kept.len() > 1 && size > COMPACT_TARGET_BYTES {
            size -= kept[0].len() + 1;
            kept = &kept[1..];
        }
    }
    let fresh = file.with_extension(format!("{}.new", std::process::id()));
    fs::write(&fresh, kept.join("\n") + "\n")?;
    if let Err(error) = fs::rename(&fresh, file) {
        let _ = fs::remove_file(&fresh);
        return Err(error.into());
    }
    Ok(())
}

type Kept = HashMap<PathBuf, (SystemTime, u64, Arc<Vec<Line>>)>;
// A feed reads the same histories every few seconds. Each is read again when it changes.
static READ: Mutex<Option<Kept>> = Mutex::new(None);

/// A sign-in's readings, the oldest first. A line that cannot be read, or is another sign-in's,
/// is left out.
pub fn read(provider: &str, dir: &str) -> Arc<Vec<Line>> {
    let Ok(file) = file(provider, dir) else {
        return Arc::default();
    };
    let Some(stamp) = fs::metadata(&file).ok().and_then(|m| Some((m.modified().ok()?, m.len()))) else {
        return Arc::default();
    };
    if let Ok(kept) = READ.lock() {
        if let Some((at, len, lines)) = kept.as_ref().and_then(|k| k.get(&file)) {
            if (*at, *len) == stamp {
                return lines.clone();
            }
        }
    }
    let bytes = fs::read(&file).unwrap_or_default();
    let mut lines: Vec<Line> = String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| serde_json::from_str::<Line>(line).ok())
        .filter(|line| line.provider == provider && line.dir == dir && line.at > 0)
        .collect();
    lines.sort_by_key(|line| line.at);
    let lines = Arc::new(lines);
    if let Ok(mut kept) = READ.lock() {
        let kept = kept.get_or_insert_with(HashMap::new);
        if kept.len() > 64 {
            kept.clear();
        }
        kept.insert(file, (stamp.0, stamp.1, lines.clone()));
    }
    lines
}

// ---------------------------------------------------------------------------------------------
// The clock of this computer, through SQLite, which knows the local time.

thread_local! {
    static CLOCK: RefCell<Option<rusqlite::Connection>> = RefCell::new(rusqlite::Connection::open_in_memory().ok());
}

fn ask_clock<T: rusqlite::types::FromSql>(sql: &str, value: &dyn rusqlite::ToSql) -> Option<T> {
    CLOCK.with(|clock| clock.borrow().as_ref()?.query_row(sql, [value], |r| r.get::<_, Option<T>>(0)).ok().flatten())
}

/// A moment on this computer's clock, in the words `strftime` gives for a format.
pub fn local(at: u64, format: &str) -> String {
    let sql = format!("SELECT strftime('{}',?1,'unixepoch','localtime')", format.replace('\'', "''"));
    ask_clock::<String>(&sql, &(at as i64)).unwrap_or_default()
}

/// Seconds since 1970 of a time written on this computer's clock, as SQLite reads one:
/// 2026-12-20 14:30, or with a T, or with seconds.
pub fn from_local(written: &str) -> Option<u64> {
    ask_clock::<i64>("SELECT CAST(strftime('%s',?1,'utc') AS INTEGER)", &written).and_then(|at| u64::try_from(at).ok())
}

/// The day a moment fell on here, as 2026-12-20.
pub fn day(at: u64) -> String {
    local(at, "%Y-%m-%d")
}

/// A time as people read it: HH:MM today, with its day on another.
pub fn when(at: u64, now: u64) -> String {
    if day(at) == day(now) {
        local(at, "%H:%M")
    } else {
        local(at, "%Y-%m-%d %H:%M")
    }
}

// ---------------------------------------------------------------------------------------------
// What a run moved.

/// A window's name as the figures give it: "5-hour", "weekly", "Fable weekly".
pub fn name(window: &Window) -> String {
    let span = match window.minutes {
        m if m == 7 * 24 * 60 => "weekly".to_owned(),
        m if m % 1440 == 0 => format!("{}-day", m / 1440),
        m if m % 60 == 0 => format!("{}-hour", m / 60),
        m => format!("{m}-minute"),
    };
    if window.of.is_empty() {
        span
    } else {
        format!("{} {span}", window.of)
    }
}

fn same_window(a: &Window, b: &Window) -> bool {
    a.minutes == b.minutes && a.of == b.of
}

fn round(points: f64) -> f64 {
    (points * 10.0).round() / 10.0
}

#[derive(Clone, Copy, PartialEq)]
enum Moved {
    Points(f64),
    Reset,
    Unknown,
}

/// The readings that stand for a run's start and its end. None for a run with none at either
/// end, or with readings of two logins.
/// With no reading in the fifteen minutes before the start, the first one taken in the run's
/// first two minutes stands for it, while the run was still going: a reading asked for as a task
/// starts is taken seconds after it, and what the session used until then is left out.
fn ends(lines: &[Line], started: u64, ended: Option<u64>) -> Option<(&Line, &Line)> {
    let before = lines.iter().rposition(|l| l.at < started && started - l.at <= NEAR);
    let first = before.or_else(|| {
        lines
            .iter()
            .position(|l| l.at >= started && l.at - started <= SOON && ended.is_none_or(|ended| l.at <= ended))
    })?;
    let start = &lines[first];
    // A reading kept after the start's: one reading cannot stand for both ends.
    let later = &lines[first + 1..];
    let end = match ended {
        Some(ended) => later.iter().find(|l| l.at >= ended && l.at - ended <= NEAR)?,
        // So far: the newest reading since it started.
        None => later.iter().rev().find(|l| l.at >= started)?,
    };
    if !start.email.is_empty() && !end.email.is_empty() && start.email != end.email {
        return None;
    }
    Some((start, end))
}

/// What each window moved over one run. None for a run whose readings are unknown.
fn measure(lines: &[Line], started: u64, ended: Option<u64>) -> Option<Vec<(Window, Moved)>> {
    let (start, end) = ends(lines, started, ended)?;
    // A window whose reset had passed when the run started counted from nothing.
    let starts: Vec<Window> = start
        .windows
        .iter()
        .map(|w| match w.resets {
            Some(resets) if resets <= started => Window { used: 0.0, resets: None, ..w.clone() },
            _ => w.clone(),
        })
        .collect();
    let mut all: Vec<Window> = end.windows.clone();
    all.extend(starts.iter().filter(|s| !end.windows.iter().any(|e| same_window(s, e))).cloned());
    Some(
        all.into_iter()
            .map(|w| {
                let s = starts.iter().find(|s| same_window(s, &w));
                let e = end.windows.iter().find(|e| same_window(e, &w));
                let moved = match (s, e) {
                    (Some(s), Some(e)) => {
                        if s.resets.is_some_and(|resets| resets <= end.at) || e.used < s.used {
                            Moved::Reset
                        } else {
                            Moved::Points(e.used - s.used)
                        }
                    }
                    _ => Moved::Unknown,
                };
                (w, moved)
            })
            .collect(),
    )
}

/// What one window moved over some runs.
#[derive(Serialize, Clone, PartialEq)]
pub struct Total {
    /// Its name as the figures give it: "5-hour", "weekly".
    pub window: String,
    pub minutes: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub of: String,
    /// Percentage points moved over the runs measured, to a tenth. None when none was.
    pub points: Option<f64>,
    /// Runs measured, runs that crossed a reset of this window, and runs whose readings did not
    /// have it at both ends.
    pub measured: u32,
    pub reset: u32,
    pub unknown: u32,
}

/// What some runs moved, window by window.
#[derive(Serialize, Clone, Default, PartialEq)]
pub struct Moves {
    pub windows: Vec<Total>,
    pub runs: u32,
    /// Runs with no reading near their start or their end, which give no number at all.
    pub unknown: u32,
}

impl Moves {
    // Add one run. Says whether any of it was unknown.
    fn add(&mut self, measured: Option<&[(Window, Moved)]>) -> bool {
        self.runs += 1;
        let Some(measured) = measured else {
            self.unknown += 1;
            return true;
        };
        let mut unknown = false;
        for (w, moved) in measured {
            let at = match self.windows.iter().position(|t| t.minutes == w.minutes && t.of == w.of) {
                Some(at) => at,
                None => {
                    self.windows.push(Total { window: name(w), minutes: w.minutes, of: w.of.clone(), points: None, measured: 0, reset: 0, unknown: 0 });
                    self.windows.len() - 1
                }
            };
            let total = &mut self.windows[at];
            match moved {
                Moved::Points(points) => {
                    total.points = Some(round(total.points.unwrap_or(0.0) + points));
                    total.measured += 1;
                }
                Moved::Reset => total.reset += 1,
                Moved::Unknown => {
                    total.unknown += 1;
                    unknown = true;
                }
            }
        }
        unknown
    }
}

fn points(points: f64) -> String {
    let shown = round(points);
    let number = if shown.fract() == 0.0 { format!("{shown:.0}") } else { format!("{shown:.1}") };
    format!("+{number} {}", if shown == 1.0 { "pt" } else { "pts" })
}

/// The windows' figures in a line: "+4 pts 5-hour · +1 pt weekly", "5-hour: reset during the
/// task". Empty when no window has anything to say.
pub fn moved(windows: &[Total], what: &str) -> String {
    windows
        .iter()
        .filter_map(|t| match t.points {
            Some(p) if t.reset > 0 => Some(format!("{} {} (and a reset during the {what})", points(p), t.window)),
            Some(p) => Some(format!("{} {}", points(p), t.window)),
            None if t.reset > 0 => Some(format!("{}: reset during the {what}", t.window)),
            None => None,
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What a task's sessions moved on their sign-ins, as the board's JSON carries it: the windows,
/// how many runs and how many of them are unknown, and whether one is still going (`open`), so
/// that the figures are so far. None for a task that never ran on a sign-in. `kept` holds the
/// readings of each sign-in a run was on.
fn task_moves(runs: &[&Run], kept: &HashMap<(&str, &str), Arc<Vec<Line>>>) -> Option<Value> {
    if runs.is_empty() {
        return None;
    }
    let mut moves = Moves::default();
    for run in runs {
        let lines = kept.get(&(run.provider.as_str(), run.dir.as_str()));
        // A lost session's run ended when it was resolved, perhaps hours after it died: unknown.
        let measured = lines.filter(|_| !run.lost).and_then(|lines| measure(lines, run.started, run.ended));
        moves.add(measured.as_deref());
    }
    let open = runs.last().is_some_and(|run| run.ended.is_none());
    let mut value = serde_json::to_value(&moves).unwrap_or_default();
    value["open"] = json!(open);
    Some(value)
}

/// Fill in what each task's sessions moved, for a client or a person to read.
pub fn fill(board: &Board, tasks: &mut [Task]) -> Result<()> {
    let runs = board.runs()?;
    // A feed asks this every couple of seconds, and a board keeps every run it ever had: each
    // sign-in's readings are looked up once, however many runs were on it.
    let mut kept: HashMap<(&str, &str), Arc<Vec<Line>>> = HashMap::new();
    for run in &runs {
        kept.entry((run.provider.as_str(), run.dir.as_str()))
            .or_insert_with(|| read(&run.provider, &run.dir));
    }
    for task in tasks {
        let theirs: Vec<&Run> = runs.iter().filter(|run| run.task == task.id).collect();
        task.usage = task_moves(&theirs, &kept);
    }
    Ok(())
}

/// What `show` says of a task's figures: the line, and what it means.
pub fn said(usage: &Value) -> Option<(String, String)> {
    let moves: Vec<Total> = usage["windows"]
        .as_array()?
        .iter()
        .filter_map(|w| {
            Some(Total {
                window: w["window"].as_str()?.to_owned(),
                minutes: w["minutes"].as_u64()? as u32,
                of: w["of"].as_str().unwrap_or_default().to_owned(),
                points: w["points"].as_f64(),
                measured: w["measured"].as_u64().unwrap_or(0) as u32,
                reset: w["reset"].as_u64().unwrap_or(0) as u32,
                unknown: w["unknown"].as_u64().unwrap_or(0) as u32,
            })
        })
        .collect();
    let runs = usage["runs"].as_u64()?;
    let unknown = usage["unknown"].as_u64().unwrap_or(0);
    let open = usage["open"] == true;
    let line = moved(&moves, "task");
    if line.is_empty() {
        return Some((
            format!("Account usage: unknown{}", if open { " so far" } else { "" }),
            format!(
                "No reading of its sign-in was taken within {} min before a run started and after it ended. Readings are taken with  entomatica account sync",
                NEAR / 60
            ),
        ));
    }
    let mut note = "What its sign-in moved while this task ran: other sessions on the same sign-in count too.".to_owned();
    if unknown > 0 {
        note.push_str(&format!(
            " {unknown} of {runs} runs had no reading within {} min of its start or end, so this is a part.",
            NEAR / 60
        ));
    } else if moves.iter().any(|t| t.unknown > 0) {
        note.push_str(" A window was not in the readings at both ends of every run, so its figure is a part.");
    }
    Some((format!("Account usage moved {line}{}.", if open { " so far" } else { "" }), note))
}

// ---------------------------------------------------------------------------------------------
// The days.

/// For each of the last `days` local days, each sign-in a run on this board ended on, and each
/// task under it: the points each window moved, with how many runs were measured, crossed a
/// reset or are unknown, and marks for runs that overlapped another task's on the same sign-in
/// (`concurrent`) and runs that crossed midnight (`crossed_midnight`). A run belongs to the day it
/// ended. The newest day first.
pub fn daily(board: &Board, tasks: &[Task], days: u32, now: u64) -> Result<Value> {
    let runs = board.runs()?;
    let from = day(now.saturating_sub(u64::from(days.max(1) - 1) * 86_400));
    struct Seen<'a> {
        run: &'a Run,
        day: String,
        concurrent: bool,
        crossed: bool,
    }
    let mut seen: Vec<Seen> = Vec::new();
    for run in &runs {
        let Some(ended) = run.ended else { continue };
        let ended_on = day(ended);
        if ended_on < from {
            continue;
        }
        // Another task's session on the same sign-in at the same time, finished or not.
        let concurrent = runs.iter().any(|other| {
            other.task != run.task
                && other.provider == run.provider
                && other.dir == run.dir
                && other.started < ended
                && run.started < other.ended.unwrap_or(now)
        });
        seen.push(Seen { run, crossed: day(run.started) != ended_on, day: ended_on, concurrent });
    }
    let mut day_names: Vec<String> = seen.iter().map(|s| s.day.clone()).collect();
    day_names.sort_unstable_by(|a, b| b.cmp(a));
    day_names.dedup();
    let mut out = Vec::new();
    for on in day_names {
        let mut sign_ins: Vec<((String, String), Vec<&Seen>)> = Vec::new();
        for s in seen.iter().filter(|s| s.day == on) {
            let key = (s.run.provider.clone(), s.run.dir.clone());
            match sign_ins.iter_mut().find(|(k, _)| *k == key) {
                Some((_, list)) => list.push(s),
                None => sign_ins.push((key, vec![s])),
            }
        }
        let mut rows = Vec::new();
        for ((provider, dir), list) in sign_ins {
            let lines = read(&provider, &dir);
            let mut whole = Moves::default();
            let mut by_task: Vec<(u32, Moves, bool, bool)> = Vec::new();
            for s in &list {
                let measured = if s.run.lost { None } else { measure(&lines, s.run.started, s.run.ended) };
                whole.add(measured.as_deref());
                let at = match by_task.iter().position(|(id, ..)| *id == s.run.task) {
                    Some(at) => at,
                    None => {
                        by_task.push((s.run.task, Moves::default(), false, false));
                        by_task.len() - 1
                    }
                };
                let entry = &mut by_task[at];
                entry.1.add(measured.as_deref());
                entry.2 |= s.concurrent;
                entry.3 |= s.crossed;
            }
            // The task that moved the first window most comes first.
            let first = |m: &Moves| m.windows.first().and_then(|t| t.points).unwrap_or(-1.0);
            by_task.sort_by(|a, b| first(&b.1).total_cmp(&first(&a.1)).then(a.0.cmp(&b.0)));
            let task_rows: Vec<Value> = by_task
                .iter()
                .map(|(id, moves, concurrent, crossed)| {
                    let title = tasks.iter().find(|t| t.id == *id).map(|t| t.title.clone());
                    json!({
                        "id": id,
                        "title": title.clone().unwrap_or_default(),
                        "deleted": title.is_none(),
                        "windows": moves.windows,
                        "runs": moves.runs,
                        "unknown": moves.unknown,
                        "concurrent": concurrent,
                        "crossed_midnight": crossed,
                    })
                })
                .collect();
            rows.push(json!({
                "provider": provider,
                "dir": dir,
                "called": usage::called_at(&provider, &dir),
                "windows": whole.windows,
                "runs": whole.runs,
                "unknown": whole.unknown,
                "concurrent": list.iter().any(|s| s.concurrent),
                "crossed_midnight": list.iter().any(|s| s.crossed),
                "tasks": task_rows,
            }));
        }
        out.push(json!({ "day": on, "sign_ins": rows }));
    }
    Ok(json!({ "days": out, "from": from, "note": SHARED }))
}

// The marks and counts of a row of the table.
fn marks(row: &Value) -> String {
    let mut said = Vec::new();
    let runs = row["runs"].as_u64().unwrap_or(0);
    said.push(format!("{runs} run{}", if runs == 1 { "" } else { "s" }));
    let unknown = row["unknown"].as_u64().unwrap_or(0);
    if unknown > 0 {
        said.push(format!("{unknown} unknown"));
    }
    for w in row["windows"].as_array().into_iter().flatten() {
        let reset = w["reset"].as_u64().unwrap_or(0);
        if reset > 0 && w["points"].is_number() {
            said.push(format!("{reset} crossed a {} reset", w["window"].as_str().unwrap_or_default()));
        }
    }
    if row["concurrent"] == true {
        said.push("concurrent".to_owned());
    }
    if row["crossed_midnight"] == true {
        said.push("crossed midnight".to_owned());
    }
    said.join(", ")
}

/// The days as a short table, for people.
pub fn table(daily: &Value) -> String {
    let mut out = Vec::new();
    let days = daily["days"].as_array().cloned().unwrap_or_default();
    if days.is_empty() {
        out.push(format!("No task ran on a sign-in since {}.", daily["from"].as_str().unwrap_or_default()));
        return out.join("\n");
    }
    let figures = |row: &Value| -> String {
        let windows: Vec<Total> = serde_json::from_value::<Vec<Value>>(row["windows"].clone())
            .unwrap_or_default()
            .iter()
            .filter_map(|w| {
                Some(Total {
                    window: w["window"].as_str()?.to_owned(),
                    minutes: 0,
                    of: String::new(),
                    points: w["points"].as_f64(),
                    measured: 0,
                    reset: w["reset"].as_u64().unwrap_or(0) as u32,
                    unknown: 0,
                })
            })
            .collect();
        match moved(&windows, "day") {
            line if line.is_empty() => "unknown".to_owned(),
            line => line,
        }
    };
    for d in &days {
        out.push(d["day"].as_str().unwrap_or_default().to_owned());
        for row in d["sign_ins"].as_array().into_iter().flatten() {
            let called = format!("{} ({})", row["called"].as_str().unwrap_or_default(), row["provider"].as_str().unwrap_or_default());
            out.push(format!("  {:<34} {}   {}", crate::view::clean(&called), figures(row), marks(row)));
            for task in row["tasks"].as_array().into_iter().flatten() {
                let title = match task["title"].as_str().unwrap_or_default() {
                    "" => "(deleted)".to_owned(),
                    title => crate::view::clean(title),
                };
                let name: String = format!("#{} {title}", task["id"]).chars().take(32).collect();
                out.push(format!("    {name:<32} {}   {}", figures(task), marks(task)));
            }
        }
    }
    out.push(String::new());
    out.push(SHARED.to_owned());
    out.join("\n")
}

// ---------------------------------------------------------------------------------------------
// When a window runs out.

/// When a window reaches 100% at the present rate, and that rate in points an hour, by the
/// original's rule: a straight line through the readings of the present cycle taken within the
/// last 2 hours for a window measured in hours, or 12 hours for a longer one; at least two of
/// them, five minutes apart, that rose by a point or more; the last at 20% or more and under
/// 100%; a rate of half a point an hour or more; and only when the time found is before the
/// window's own reset.
pub fn runs_out(lines: &[Line], window: &Window, now: u64) -> Option<(u64, f64)> {
    let lookback: u64 = if window.minutes < 1440 { 2 * 3600 } else { 12 * 3600 };
    let points: Vec<(u64, f64, Option<u64>)> = lines
        .iter()
        .filter(|l| l.at <= now + 60 && l.at + lookback >= now)
        .filter_map(|l| l.windows.iter().find(|w| same_window(w, window)).map(|w| (l.at, w.used, w.resets)))
        .collect();
    if points.len() < 2 {
        return None;
    }
    let last = *points.last()?;
    let resets = last.2.filter(|resets| *resets > now)?;
    if last.1 < 20.0 || last.1 >= 100.0 {
        return None;
    }
    let mut cycle = vec![last];
    for p in points.iter().rev().skip(1) {
        let next = cycle[cycle.len() - 1];
        if p.2.is_some_and(|r| r.abs_diff(resets) > 120) || p.1 > next.1 + 10.0 {
            break;
        }
        cycle.push(*p);
    }
    cycle.reverse();
    let first = cycle[0];
    if cycle.len() < 2 || last.0 - first.0 < 300 || last.1 - first.1 < 1.0 {
        return None;
    }
    let n = cycle.len() as f64;
    let mean_x = cycle.iter().map(|p| (p.0 - first.0) as f64).sum::<f64>() / n;
    let mean_y = cycle.iter().map(|p| p.1).sum::<f64>() / n;
    let (mut sxx, mut sxy) = (0.0, 0.0);
    for p in &cycle {
        let dx = (p.0 - first.0) as f64 - mean_x;
        sxx += dx * dx;
        sxy += dx * (p.1 - mean_y);
    }
    let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
    let per_hour = slope * 3600.0;
    if !slope.is_finite() || slope <= 0.0 || per_hour < 0.5 {
        return None;
    }
    let at = (last.0 as f64 + (100.0 - last.1) / slope).round();
    (at.is_finite() && at > now as f64 && at < resets as f64).then_some((at as u64, round(per_hour)))
}
