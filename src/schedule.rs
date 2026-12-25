//! Scheduled starts for queued tasks: after a sign-in's next reset, or at an explicit time.
//! Adapted from `src/board.ts`, `src/usage-history.ts`, and F173 (`docs/parity/FEATURES.md`),
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL v3). Rewritten in Rust.
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use crate::{board::{Board, Task}, history, limits, usage};

const AT_USAGE: &str = "Use --at with a time still to come: 08:00, 2026-12-21 08:00, 2026-12-21T08:00:00Z, or seconds since 1970";
fn is_zoned_iso(s: &str) -> bool { s.ends_with(['Z', 'z']) || s.get(19..).is_some_and(|r| r.contains(['+', '-'])) }
fn fact_json(db: &Board, id: u32, key: &str) -> Result<Option<Value>> { Ok(db.fact(id, key)?.and_then(|t| serde_json::from_str(&t).ok())) }
fn schedule_json(t: &Task, at: u64, how: &str, dir: &str, called: &str, window: &str, why: &str, now: u64) -> Value {
    json!({ "at": at, "how": how, "provider": &t.provider, "account": &t.account, "dir": dir, "called": called, "window": window, "why": why, "made": now })
}

/// The reset a stop's words name (Unix seconds): a zoned timestamp or a span from `stopped`.
pub fn named_reset(text: &str, stopped: u64) -> Option<u64> {
    let words: Vec<&str> = text.split(|c: char| c.is_whitespace() || c == ',')
        .map(|w| w.trim_matches(|c: char| matches!(c, '.' | ';' | '(' | ')' | '"' | '\''))).filter(|w| !w.is_empty()).collect();
    if let Some(at) = words.iter().filter(|w| is_zoned_iso(w)).find_map(|w| usage::seconds(w)) { return Some(at); }
    for (i, w) in words.iter().enumerate() {
        if !w.eq_ignore_ascii_case("in") { continue; }
        let (mut total, mut j) = (0u64, i + 1);
        while j < words.len() {
            let tok = words[j];
            let end = tok.bytes().take_while(u8::is_ascii_digit).count();
            let Ok(count) = tok[..end].parse::<u64>() else { break };
            let unit = if end < tok.len() { &tok[end..] } else { j += 1; words.get(j).copied().unwrap_or("") };
            let each = match unit.to_ascii_lowercase().as_str() {
                "d" | "day" | "days" => 86_400u64, "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
                "m" | "min" | "mins" | "minute" | "minutes" => 60, _ => break,
            };
            let Some(next) = count.checked_mul(each).and_then(|s| total.checked_add(s)) else { break };
            total = next;
            j += 1;
            if words.get(j).is_some_and(|w| w.eq_ignore_ascii_case("and")) { j += 1; }
        }
        if total > 0 { return stopped.checked_add(total); }
    }
    None
}

/// The time `--at` names: Unix seconds, zoned ISO, local date-time, or next local `HH:MM`.
pub fn at(written: &str, now: u64) -> Result<u64> {
    let s = written.trim();
    let found = if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) { s.parse().ok() }
    else if s.len() > 19 && is_zoned_iso(s) { usage::seconds(s) }
    else if let Some((h, m)) = s.split_once(':').filter(|_| s.len() <= 5) {
        let (hour, minute): (u32, u32) = (h.parse().ok().context(AT_USAGE)?, m.parse().ok().context(AT_USAGE)?);
        ensure!(hour < 24 && minute < 60 && s.len() >= 4, "{AT_USAGE}");
        let today = history::day(now);
        history::from_local(&format!("{today} {hour:02}:{minute:02}")).and_then(|t| if t > now { Some(t) } else {
            let next = history::day(now.saturating_add(86_400));
            let tomorrow = if next == today { history::day(now.saturating_add(90_000)) } else { next };
            history::from_local(&format!("{tomorrow} {hour:02}:{minute:02}"))
        })
    } else { history::from_local(s) };
    let at = found.context(AT_USAGE)?;
    ensure!(at > now, "{} has passed. {AT_USAGE}", history::when(at, now));
    Ok(at)
}

/// The schedule `--after-reset` keeps for a task. Refused when no upcoming reset is known.
pub fn after_reset(db: &Board, task: &Task, now: u64) -> Result<Value> {
    let dir = limits::of(&task.provider, &task.account)?;
    let called = usage::called_at(&task.provider, &dir);
    let moved_on = fact_json(db, task.id, "continue")?.filter(|c| c["attempt"].as_u64() == Some(u64::from(task.attempt) + 1))
        .is_some_and(|c| c["from"]["provider"] != task.provider.as_str() || c["from"]["account"] != task.account.as_str());
    let stop = fact_json(db, task.id, "limit")?.filter(|l| l["kind"] != "billing" && !moved_on)
        .and_then(|l| named_reset(l["text"].as_str()?, l["at"].as_u64()?)).filter(|&at| at > now);
    let (at, window, why) = match stop {
        Some(at) => (at, String::new(), "the reset its own stop at a limit named".to_owned()),
        None => match usage::next_reset(&task.provider, &dir, &task.model, now) {
            Some((at, w, "most-used")) => (at, w.clone(), format!("the reset of its most-used window, {w}")),
            Some((at, w, _)) => (at, w.clone(), format!("the next reset of any of its windows, {w}")),
            None => bail!("No upcoming reset time is known for {called}. Refresh usage or start it directly"),
        },
    };
    Ok(schedule_json(task, at, "after-reset", &dir, &called, &window, &why, now))
}

/// The schedule `--at` keeps.
pub fn at_time(task: &Task, at: u64, now: u64) -> Result<Value> {
    let dir = limits::of(&task.provider, &task.account).unwrap_or_default();
    Ok(schedule_json(task, at, "at", &dir, &usage::called_at(&task.provider, &dir), "", "the time you gave", now))
}
