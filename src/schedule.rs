//! A start the user schedules for a queued task: after its sign-in's next reset, or at a time.
//!
//! Adapted from the original app's `scheduleAfterReset`, `cancelScheduledStart` and `checkResets`
//! in `src/board.ts`, `resetHeadroomAdvice` in
//! `src/usage-history.ts`, and the words of F173 in its
//! `docs/parity/FEATURES.md`, r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL
//! version 3, by its LICENSE file. Rewritten in Rust. What differs:
//!
//! - The command has no timer and starts nothing itself. An editor window takes a start whose
//!   time has come with `schedule ID --take`, which succeeds for exactly one caller, and then
//!   starts the task where it opens, as Start does.
//! - A reset is chosen in this order: the one the task's own stop at a limit named, when that is
//!   still ahead and the task is still on the sign-in it stopped on; else the reset of the
//!   sign-in's most-used window, when ahead; else its next reset of any window. A stop's words
//!   name a reset only as a time with its zone (2026-12-20T07:30:00Z) or as a span from the stop
//!   ("in 2 hours 5 minutes"): a clock time with a named zone, such as Claude Code's "resets 8pm
//!   (America/Vancouver)", is not read, since this command has no table of zones.
//! - A time can also be given with `--at`.

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

use crate::{
    board::{Board, Task},
    history, limits, usage,
};

/// The reset a stop's words name, in seconds since 1970: a time with its zone, or a span from
/// the stop. None when they name neither.
pub fn named_reset(text: &str, stopped: u64) -> Option<u64> {
    let words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(|w| w.trim_matches(|c: char| matches!(c, '.' | ';' | '(' | ')' | '"' | '\'')).to_owned())
        .filter(|w| !w.is_empty())
        .collect();
    for word in &words {
        let zoned = word.ends_with(['Z', 'z']) || word.get(19..).is_some_and(|rest| rest.contains(['+', '-']));
        if zoned {
            if let Some(at) = usage::seconds(word) {
                return Some(at);
            }
        }
    }
    let lower: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    for (i, word) in lower.iter().enumerate() {
        if word != "in" {
            continue;
        }
        let mut total = 0u64;
        let mut j = i + 1;
        while j < lower.len() {
            let digits: String = lower[j].chars().take_while(char::is_ascii_digit).collect();
            let Ok(count) = digits.parse::<u64>() else { break };
            let mut unit = lower[j][digits.len()..].to_owned();
            if unit.is_empty() {
                j += 1;
                unit = lower.get(j).cloned().unwrap_or_default();
            }
            let each = match unit.as_str() {
                "d" | "day" | "days" => 86_400,
                "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
                "m" | "min" | "mins" | "minute" | "minutes" => 60,
                _ => break,
            };
            total += count * each;
            j += 1;
            if lower.get(j).is_some_and(|w| w == "and") {
                j += 1;
            }
        }
        if total > 0 {
            return Some(stopped + total);
        }
    }
    None
}

/// The time `--at` names: seconds since 1970, a time with its zone, a date and time on this
/// computer's clock (2026-12-21 08:00), or a time of day (08:00), which is the next one to come.
pub fn at(written: &str, now: u64) -> Result<u64> {
    let written = written.trim();
    let usage = "Use --at with a time still to come: 08:00, 2026-12-21 08:00, 2026-12-21T08:00:00Z, or seconds since 1970";
    let found = if !written.is_empty() && written.bytes().all(|b| b.is_ascii_digit()) {
        written.parse().ok()
    } else if written.len() > 19 && (written.ends_with(['Z', 'z']) || written.get(19..).is_some_and(|rest| rest.contains(['+', '-']))) {
        usage::seconds(written)
    } else if let Some((hour, minute)) = written.split_once(':').filter(|_| written.len() <= 5) {
        let (hour, minute): (u32, u32) = (hour.parse().ok().context(usage)?, minute.parse().ok().context(usage)?);
        ensure!(hour < 24 && minute < 60 && written.len() >= 4, "{usage}");
        let today = history::from_local(&format!("{} {hour:02}:{minute:02}", history::day(now)));
        today.map(|at| if at <= now { at + 86_400 } else { at })
    } else {
        history::from_local(written)
    };
    let at = found.context(usage)?;
    ensure!(at > now, "{} has passed. {usage}", history::when(at, now));
    Ok(at)
}

/// The schedule `--after-reset` keeps for a task: the reset it waits for, the sign-in it was
/// worked out for, and why. Refused when no reset still to come is known.
pub fn after_reset(db: &Board, task: &Task, now: u64) -> Result<Value> {
    let dir = limits::of(&task.provider, &task.account)?;
    let called = usage::called_at(&task.provider, &dir);
    // The task's own stop at a limit, while it is still on the sign-in it stopped on.
    let moved_on = db
        .fact(task.id, "continue")?
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|c| c["attempt"].as_u64() == Some(u64::from(task.attempt) + 1))
        .is_some_and(|c| c["from"]["provider"] != task.provider.as_str() || c["from"]["account"] != task.account.as_str());
    let stop = db
        .fact(task.id, "limit")?
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|limit| limit["kind"] != "billing" && !moved_on)
        .and_then(|limit| named_reset(limit["text"].as_str()?, limit["at"].as_u64()?))
        .filter(|at| *at > now);
    let (at, window, why) = match stop {
        Some(at) => (at, String::new(), "the reset its own stop at a limit named".to_owned()),
        None => match usage::next_reset(&task.provider, &dir, &task.model, now) {
            Some((at, window, "most-used")) => (at, window.clone(), format!("the reset of its most-used window, {window}")),
            Some((at, window, _)) => (at, window.clone(), format!("the next reset of any of its windows, {window}")),
            None => bail!("No upcoming reset time is known for {called}. Refresh usage or start it directly"),
        },
    };
    Ok(json!({
        "at": at, "how": "after-reset", "provider": task.provider, "account": task.account, "dir": dir,
        "called": called, "window": window, "why": why, "made": now,
    }))
}

/// The schedule `--at` keeps.
pub fn at_time(task: &Task, at: u64, now: u64) -> Result<Value> {
    let dir = limits::of(&task.provider, &task.account).unwrap_or_default();
    Ok(json!({
        "at": at, "how": "at", "provider": task.provider, "account": task.account, "dir": dir,
        "called": usage::called_at(&task.provider, &dir), "window": "", "why": "the time you gave", "made": now,
    }))
}
