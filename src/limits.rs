//! Usage-limit stops per sign-in, shared across boards.
//!
//! Inspired by `src/limits.ts` (r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL
//! version 3); none of its code is used here. Keeps one JSON file per sign-in (`dir` hashed via
//! FNV-1a), advises unless `ui.limits.strict` is on, and distinguishes billing failures.

use crate::{history, home::{self, spelled}, provider, schedule, util::{fsx, hash, path, time}};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{env, fs, io, path::{Path, PathBuf}};

pub mod rules;

/// How long a stop counts when its words name no reset, and the furthest reset they can name.
const KEPT: u64 = 24 * 60 * 60;
const FURTHEST: u64 = 32 * 24 * 60 * 60;
const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

#[derive(Serialize, Deserialize, Clone)]
pub struct Stop {
    pub provider: String,
    #[serde(default)] pub dir: String,
    pub text: String,
    pub at: u64,
    #[serde(default)] pub task: u32,
    #[serde(default)] pub project: String,
}

pub fn folder() -> Result<PathBuf> { Ok(home::dir()?.join("limits")) }
fn known(provider: &str) -> bool { provider::PROVIDERS.contains(&provider) }
fn file(provider: &str, dir: &str) -> Result<PathBuf> { Ok(folder()?.join(file_name(provider, dir))) }

pub fn file_name(provider: &str, dir: &str) -> String {
    if dir.is_empty() { format!("{provider}-default.json") }
    else { format!("{provider}-{}.json", hash::fnv1a_hex(dir.as_bytes())) }
}

pub fn here(provider: &str) -> String {
    match provider::sign_in(provider).0 {
        "" => String::new(),
        var => env::var(var).map(|dir| spelled(&dir)).unwrap_or_default(),
    }
}

pub fn of(provider: &str, account: &str) -> Result<String> {
    if account.is_empty() { Ok(here(provider)) } else { Ok(spelled(&home::account(account, provider)?.dir)) }
}

fn note_dir(provider: &str, dir: &str, text: &str, task: u32, project: &Path) {
    if !known(provider) { return; }
    let _ = (|| -> Result<()> {
        let stop = Stop {
            provider: provider.to_owned(), dir: dir.to_owned(),
            text: text.chars().filter(|c| !c.is_control()).collect(),
            at: time::now_u64(), task, project: path::forward(project),
        };
        fsx::write_json_atomic_private(&file(provider, dir)?, &stop, false)
    })();
}

#[allow(dead_code)]
pub fn note(provider: &str, text: &str, task: u32, project: &Path) {
    note_dir(provider, &here(provider), text, task, project);
}

pub(crate) fn note_for(provider: &str, account: &str, text: &str, task: u32, project: &Path) {
    let dir = of(provider, account).unwrap_or_else(|_| here(provider));
    note_dir(provider, &dir, text, task, project);
}

fn ended_dir(provider: &str, dir: &str) {
    if known(provider) { if let Ok(p) = file(provider, dir) { let _ = fs::remove_file(p); } }
}

#[allow(dead_code)]
pub fn ended(provider: &str) { ended_dir(provider, &here(provider)); }

pub(crate) fn ended_for(provider: &str, account: &str) {
    let dir = of(provider, account).unwrap_or_else(|_| here(provider));
    ended_dir(provider, &dir);
}
fn read(file: &Path) -> Option<Stop> {
    let stop: Stop = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    (time::now_u64() <= counts_until(&stop)).then_some(stop)
}

fn counts_until(stop: &Stop) -> u64 {
    schedule::named_reset(&stop.text, stop.at).filter(|&r| ahead(stop.at, r)).or_else(|| clock_reset(&stop.text, stop.at)).unwrap_or(stop.at.saturating_add(KEPT))
}
fn ahead(stopped: u64, reset: u64) -> bool { reset > stopped && reset - stopped <= FURTHEST }

/// The reset a stop's words give by the clock, on this computer's: "resets 8pm", "resets Dec 3, 8pm",
/// "Try again at Dec 5th, 2026 3:05 PM".
fn clock_reset(text: &str, stopped: u64) -> Option<u64> {
    let low = text.to_ascii_lowercase();
    let from = low.rfind("reset").or_else(|| low.rfind("try again at"))?;
    let words: Vec<&str> = low[from..].split(|c: char| !c.is_ascii_alphanumeric() && c != ':').filter(|w| !w.is_empty()).collect();
    let clock = words.iter().enumerate().find_map(|(i, w)| {
        let (digits, half) = match w.strip_suffix("am").map(|d| (d, "am")).or_else(|| w.strip_suffix("pm").map(|d| (d, "pm"))) {
            Some((d, half)) if !d.is_empty() => (d, half),
            _ => (*w, words.get(i + 1).copied().filter(|n| matches!(*n, "am" | "pm")).unwrap_or_default()),
        };
        if half.is_empty() && !digits.contains(':') { return None; }
        let (h, m) = digits.split_once(':').unwrap_or((digits, "0"));
        let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
        let hour = match half { "am" => h % 12, "pm" => h % 12 + 12, _ => h };
        (h < 24 && m < 60).then(|| format!("{hour:02}:{m:02}"))
    });
    let date = words.windows(2).find_map(|w| {
        let month = MONTHS.iter().position(|m| w[0].starts_with(m))? + 1;
        let day: u32 = w[1].trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse().ok().filter(|d| (1..=31).contains(d))?;
        Some(format!("{month:02}-{day:02}"))
    });
    let days: Vec<String> = match date {
        Some(date) => { let year: u32 = history::day(stopped).get(..4)?.parse().ok()?; vec![format!("{year}-{date}"), format!("{}-{date}", year + 1)] }
        None => { clock.as_ref()?; vec![history::day(stopped), history::day(stopped + 86_400)] }
    };
    let clock = clock.unwrap_or_else(|| "23:59".to_owned());
    days.iter().filter_map(|day| history::from_local(&format!("{day} {clock}"))).find(|&r| ahead(stopped, r))
}
pub fn standing(provider: &str, account: &str) -> Option<Stop> { standing_at(provider, &of(provider, account).ok()?) }
pub fn standing_at(provider: &str, dir: &str) -> Option<Stop> {
    if !known(provider) { return None; }
    read(&file(provider, dir).ok()?).filter(|s| s.dir == dir && s.provider == provider)
}

pub fn all() -> Vec<Stop> {
    let Ok(dir) = folder() else { return Vec::new() };
    let mut all: Vec<Stop> = fs::read_dir(dir).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|p| read(&p)).collect();
    all.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.provider.cmp(&b.provider)));
    all
}

pub fn forget(provider: &str, account: &str) -> Result<bool> {
    anyhow::ensure!(known(provider), "Unknown provider {provider}");
    match fs::remove_file(file(provider, &of(provider, account)?)?) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub fn accounts() -> Value {
    accounts_for(&home::accounts().unwrap_or_default())
}

pub fn accounts_for(accounts: &[home::Account]) -> Value {
    Value::Array(accounts.iter().map(|account| {
        let mut row = serde_json::to_value(account).unwrap_or_default();
        let dir = if account.name.is_empty() { here(&account.provider) } else { spelled(&account.dir) };
        if let Some(stop) = standing_at(&account.provider, &dir) {
            row["limit"] = json!({ "text": stop.text, "at": stop.at });
        }
        row
    }).collect())
}

pub fn rows() -> Value {
    rows_for(&home::accounts().unwrap_or_default())
}

pub fn rows_for(accounts: &[home::Account]) -> Value {
    Value::Array(all().iter().map(|stop| {
        let names: Vec<&str> = accounts.iter()
            .filter(|a| a.provider == stop.provider && spelled(&a.dir) == stop.dir)
            .map(|a| a.name.as_str()).collect();
        json!({
            "provider": stop.provider, "dir": stop.dir, "accounts": names,
            "default": here(&stop.provider) == stop.dir, "text": stop.text,
            "at": stop.at, "task": stop.task, "project": stop.project,
        })
    }).collect())
}

pub fn billing_at_start(output: &[u8], exit: Option<i32>) -> Option<String> {
    (exit != Some(0)).then(|| {
        crate::hooks::billing(&rules::plain_output(output))
            .map(|said| format!("Did not start: a billing or subscription problem: {said}"))
    })?
}

pub fn refusal(id: u32, provider: &str, account: &str, strict: bool, anyway: bool) -> Option<String> {
    if !strict || anyway { return None; }
    let stop = standing(provider, account)?;
    rules::strict_refusal(id, strict, anyway, Some((&stop.text, stop.at)), time::now_u64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_counts_until_the_reset_it_names_or_for_a_day() {
        let (dir, now) = (tempfile::tempdir().unwrap(), time::now_u64());
        let counts = |text: &str, hours_ago: u64| {
            let file = dir.path().join("stop.json");
            let stop = Stop { provider: "claude".into(), dir: String::new(), text: text.into(), at: now - hours_ago * 3600, task: 1, project: String::new() };
            fs::write(&file, serde_json::to_vec(&stop).unwrap()).unwrap();
            read(&file).is_some()
        };
        assert_eq!([counts("You've hit your limit", 23), counts("You've hit your limit", 25)], [true, false]);
        assert_eq!([counts("Limit reached. Try again in 3 days", 48), counts("Limit reached. Try again in 2 hours", 3)], [true, false]);
        // A day written as Claude writes it, two days from now, for a stop of two days ago.
        let day = history::day(now + 2 * 86_400);
        let (month, date): (usize, u32) = (day[5..7].parse().unwrap(), day[8..].parse().unwrap());
        assert!(counts(&format!("Weekly limit: resets {} {date}, 8pm (America/Vancouver)", MONTHS[month - 1]), 48));
    }

    #[test]
    fn a_reset_is_read_as_the_providers_write_it() {
        let at = |s: &str| history::from_local(s).unwrap();
        let stopped = at("2026-12-01 21:30");
        for (text, reset) in [
            ("stopped at the weekly limit: resets Dec 3, 8pm", Some("2026-12-03 20:00")),
            ("resets 11:15pm (America/Vancouver)", Some("2026-12-01 23:15")),
            ("limit reached, resets 8pm", Some("2026-12-02 20:00")),
            ("Try again at Dec 5th, 2026 3:05 PM.", Some("2026-12-05 15:05")),
            ("resets Jan 2, 12am", Some("2027-01-02 00:00")),
            ("You've hit your limit", None),
        ] {
            assert_eq!(clock_reset(text, stopped), reset.map(at), "{text}");
        }
    }
}
