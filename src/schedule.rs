//! Scheduled starts for queued tasks: after a sign-in's next reset, or at an explicit time.
//! Adapted from `src/board.ts`, `src/usage-history.ts`, and F173 (`docs/parity/FEATURES.md`),
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL v3). Rewritten in Rust.
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use crate::{board::{Board, Task}, history, limits, usage};

const AT_USAGE: &str = "Use --at with a time still to come: 08:00, 2026-12-21 08:00, 2026-12-21T08:00:00Z, or seconds since 1970";
const MAX_UNIX_SECS: u64 = 253_402_300_799; // 9999-12-31T23:59:59Z (safe for i64 and date formatting)
fn is_zoned_iso(s: &str) -> bool { s.ends_with(['Z', 'z']) || s.get(19..).is_some_and(|r| r.contains(['+', '-'])) }
fn fact_json(db: &Board, id: u32, key: &str) -> Result<Option<Value>> { Ok(db.fact(id, key)?.and_then(|t| serde_json::from_str(&t).ok())) }
#[allow(clippy::too_many_arguments)]
fn schedule_json(t: &Task, at: u64, how: &str, dir: &str, called: &str, window: &str, why: &str, now: u64) -> Value {
    json!({ "at": at, "how": how, "provider": &t.provider, "account": &t.account, "dir": dir, "called": called, "window": window, "why": why, "made": now })
}

fn unit_secs(unit: &str) -> Option<u64> {
    match unit.to_ascii_lowercase().as_str() {
        "d" | "day" | "days" => Some(86_400),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60),
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1),
        _ => None,
    }
}

enum Num { Int(u64), Dec(f64) }

fn parse_num_prefix(s: &str) -> Option<(Num, usize)> {
    let b = s.as_bytes();
    let int_end = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if int_end == 0 { return None; }
    if b.get(int_end) == Some(&b'.') {
        let frac_end = int_end + 1 + b[int_end + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if frac_end > int_end + 1 {
            let v: f64 = s[..frac_end].parse().ok()?;
            return (v.is_finite() && (0.0..=1e9).contains(&v)).then_some((Num::Dec(v), frac_end));
        }
    }
    s[..int_end].parse::<u64>().ok().map(|n| (Num::Int(n), int_end))
}

fn scale_secs(n: Num, each: u64) -> Option<u64> {
    match n {
        Num::Int(c) => c.checked_mul(each),
        Num::Dec(v) => {
            let secs = (v * each as f64).round();
            (secs.is_finite() && secs >= 0.0 && secs <= (MAX_UNIX_SECS as f64)).then_some(secs as u64)
        }
    }
}

fn parse_compound_token(tok: &str) -> Option<u64> {
    let (mut rem, mut sum) = (tok, 0u64);
    while !rem.is_empty() {
        let (num, num_end) = parse_num_prefix(rem)?;
        let rest = &rem[num_end..];
        let unit_end = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        if unit_end == 0 { return None; }
        let each = unit_secs(&rest[..unit_end])?;
        sum = sum.checked_add(scale_secs(num, each)?)?;
        rem = &rest[unit_end..];
    }
    Some(sum)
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
            let Some((num, num_end)) = parse_num_prefix(tok) else { break };
            let (part, step) = if num_end == tok.len() {
                let Some(each) = words.get(j + 1).copied().and_then(unit_secs) else { break };
                let Some(s) = scale_secs(num, each) else { break };
                (s, 2)
            } else {
                let Some(s) = parse_compound_token(tok) else { break };
                (s, 1)
            };
            let Some(next) = total.checked_add(part) else { break };
            total = next;
            j += step;
            if words.get(j).is_some_and(|w| w.eq_ignore_ascii_case("and")) { j += 1; }
        }
        if total > 0 { return stopped.checked_add(total); }
    }
    None
}

/// The time `--at` names: Unix seconds, zoned ISO, local date-time, or next local `HH:MM`.
pub fn at(written: &str, now: u64) -> Result<u64> {
    let s = written.trim();
    let found = if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) { s.parse::<u64>().ok().filter(|&n| n <= MAX_UNIX_SECS) }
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
    let at = found.filter(|&n| n <= MAX_UNIX_SECS).context(AT_USAGE)?;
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
