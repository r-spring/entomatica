//! Who is signed in on each of the user's sign-ins and how much of its allowance is used, as the
//! provider's own program answers when it is asked.
//!
//! The original app keeps a reading for each account and asks for one every fifteen minutes
//! (`src/usage.ts`, `src/sessions.ts`, `src/codex.ts` and `src/acp.ts`,
//! r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL version 3, by its LICENSE
//! file). What is kept from there is what each program is asked and which fields of its answer
//! are read: Claude Code's `auth status` and its `get_usage` control request, Codex's
//! `account/read` and `account/rateLimits/read`, Grok's `_x.ai/billing`, and `agy usage --json`.
//! None of its code is used. What differs:
//!
//! - For email display only, Grok's `auth.json` and Antigravity's logs are read strictly
//!   read-only when their usage query succeeds; nothing in a provider's folder is written and
//!   no tokens are extracted.
//! - No reading is taken from a running session's status line or from what it prints.
//! - A reading is taken when the user or their client asks for one, with `account sync`. The
//!   command has no timer of its own.
//! - A sign-in that is not usable stays on the list, and why is said beside it.
//! - Each reading that is kept is also added to the sign-in's history beside it, from which the
//!   rate of use and what a task's sessions moved are worked out (`history.rs`).
//!
//! No prompt is sent and no model is called, as with `models sync`.

use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    history, home, limits,
    models::Talk,
    provider::{self, PROVIDERS},
};

/// Claude Code is slow to start, and is asked twice in one run.
const CLAUDE_WAIT: Duration = Duration::from_secs(60);
const WEEK: u32 = 7 * 24 * 60;

/// One allowance: how much of it is used and when it starts again.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
pub struct Window {
    /// How long it runs, in minutes: 300 for five hours, 10080 for a week.
    pub minutes: u32,
    /// How much is used, from 0 to 100.
    pub used: f64,
    /// When it starts again, in seconds since 1970, if the provider said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<u64>,
    /// What it counts, when that is not everything: one model, or a group of them.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub of: String,
}

/// What one sign-in's program last said.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Reading {
    pub provider: String,
    /// The sign-in's folder, in one spelling. Empty for the provider's default.
    #[serde(default)]
    pub dir: String,
    /// Whether someone is signed in. Absent when the program could not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub email: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plan: String,
    #[serde(default)]
    pub windows: Vec<Window>,
    /// When the allowances were last read, and when the program was last asked.
    #[serde(default)]
    pub at: u64,
    #[serde(default)]
    pub asked: u64,
    /// Why the last asking gave less than it should, in a line. Empty when all of it answered.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// The provider's program is not on this computer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Where the readings are kept: one small file for each sign-in.
pub fn folder() -> Result<PathBuf> {
    Ok(home::dir()?.join("usage"))
}

fn file(provider: &str, dir: &str) -> Result<PathBuf> {
    Ok(folder()?.join(limits::file_name(provider, dir)))
}

fn kept(provider: &str, dir: &str) -> Option<Reading> {
    let reading: Reading = serde_json::from_slice(&fs::read(file(provider, dir).ok()?).ok()?).ok()?;
    (reading.provider == provider && reading.dir == dir).then_some(reading)
}

fn keep(reading: &Reading) -> Result<()> {
    let file = file(&reading.provider, &reading.dir)?;
    fs::create_dir_all(folder()?)?;
    // Under a name of its own, so that a reader never sees half of one.
    let fresh = file.with_extension(format!("{}.new", std::process::id()));
    fs::write(&fresh, serde_json::to_string(reading)?)?;
    if let Err(error) = fs::rename(&fresh, &file) {
        let _ = fs::remove_file(&fresh);
        return Err(error.into());
    }
    // A history that cannot be written leaves the latest reading as it is.
    let _ = history::record(reading);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Reading what the programs answer.

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().trim().to_owned()
}

fn percent(value: &Value) -> Option<f64> {
    value.as_f64().filter(|p| p.is_finite() && (0.0..=100.0).contains(p))
}

/// Seconds since 1970 of a time written as 2026-12-20T07:30:00Z, with or without parts of a
/// second, and with Z or an offset from it.
pub fn seconds(written: &str) -> Option<u64> {
    let t = written.trim();
    let b = t.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = t.get(from..to)?;
        part.bytes().all(|c| c.is_ascii_digit()).then(|| part.parse().ok()).flatten()
    };
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &t[19..];
    if let Some(parts) = rest.strip_prefix('.') {
        rest = parts.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let ahead = match rest {
        "" | "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let digits: String = rest[1..].chars().filter(|c| *c != ':').collect();
            if !(digits.len() == 2 || digits.len() == 4) || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let hours: i64 = digits[..2].parse().ok()?;
            let minutes: i64 = if digits.len() == 4 { digits[2..].parse().ok()? } else { 0 };
            sign * (hours * 3600 + minutes * 60)
        }
    };
    // The days since 1970 of a date, counted in whole 400-year turns of the calendar.
    let from_march = if month <= 2 { year - 1 } else { year };
    let turn = from_march.div_euclid(400);
    let in_turn = from_march - turn * 400;
    let in_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let days = turn * 146_097 + in_turn * 365 + in_turn / 4 - in_turn / 100 + in_year - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - ahead).ok().filter(|at| *at > 0)
}

fn reset(value: &Value) -> Option<u64> {
    match value {
        Value::String(written) => seconds(written),
        Value::Number(_) => value.as_f64().filter(|at| at.is_finite() && *at > 0.0).map(|at| at.round() as u64),
        _ => None,
    }
}

#[derive(Default)]
struct Who {
    signed_in: Option<bool>,
    email: String,
    plan: String,
}

/// What `claude auth status` prints: one JSON object, also when nobody is signed in.
fn read_claude_who(printed: &str) -> Result<Who> {
    let from = printed.find('{').context("it printed no sign-in status")?;
    let status: Value = serde_json::from_str(printed[from..].trim()).context("its sign-in status could not be read")?;
    let signed_in = status["loggedIn"].as_bool().context("its sign-in status does not say whether it is signed in")?;
    let mut plan = text(&status["subscriptionType"]);
    let tier = text(&status["planTier"]);
    if plan == "max" && (tier == "max_5x" || tier == "max_20x") {
        plan = tier.replace('_', " ");
    }
    Ok(Who { signed_in: Some(signed_in), email: text(&status["email"]).to_lowercase(), plan })
}

/// The `rate_limits` of Claude Code's answer to `get_usage`: the five hours and the week for
/// everything, then the week of each model that has one of its own.
fn read_claude_usage(answer: &Value) -> Result<Vec<Window>> {
    let limits = &answer["rate_limits"];
    let rows: &[Value] = limits["limits"].as_array().map_or(&[], Vec::as_slice);
    let whole = |named: &Value, kind: &str, minutes: u32| -> Option<Window> {
        let listed = rows.iter().find(|row| row["kind"] == kind && row["scope"].is_null());
        let (used, resets) = match (percent(&named["utilization"]), listed) {
            (Some(used), _) => (used, reset(&named["resets_at"]).or_else(|| listed.and_then(|row| reset(&row["resets_at"])))),
            (None, Some(row)) => (percent(&row["percent"])?, reset(&row["resets_at"])),
            (None, None) => return None,
        };
        Some(Window { minutes, used, resets, of: String::new() })
    };
    let mut windows: Vec<Window> = [whole(&limits["five_hour"], "session", 300), whole(&limits["seven_day"], "weekly_all", WEEK)]
        .into_iter()
        .flatten()
        .collect();
    for row in rows.iter().filter(|row| row["kind"] == "weekly_scoped") {
        if let Some(used) = percent(&row["percent"]) {
            let of = match text(&row["scope"]["model"]["display_name"]) {
                name if name.is_empty() => "One model".to_owned(),
                name => name,
            };
            windows.push(Window { minutes: WEEK, used, resets: reset(&row["resets_at"]), of });
        }
    }
    // A list with nothing in it is an answer: this sign-in has no allowance that is counted.
    ensure!(!windows.is_empty() || limits["limits"].is_array(), "it did not say how much is used. Its version may not answer that");
    Ok(windows)
}

/// The `account` of Codex's answer to `account/read`. None is signed out.
fn read_codex_who(answer: &Value) -> Who {
    let account = &answer["account"];
    if account.is_null() {
        return Who { signed_in: Some(false), ..Who::default() };
    }
    let email = text(&account["email"]).to_lowercase();
    let plan = match text(&account["planType"]) {
        plan if plan.is_empty() && email.is_empty() => "API key".to_owned(),
        plan => plan,
    };
    Who { signed_in: Some(true), email, plan }
}

/// The `rateLimits` of Codex's answer to `account/rateLimits/read`: up to two windows.
fn read_codex_usage(answer: &Value) -> Result<Vec<Window>> {
    let limits = &answer["rateLimits"];
    let either = |row: &Value, a: &str, b: &str| if row[a].is_null() { row[b].clone() } else { row[a].clone() };
    let mut windows: Vec<Window> = [&limits["primary"], &limits["secondary"]]
        .into_iter()
        .filter_map(|row| {
            let used = percent(&either(row, "usedPercent", "used_percent"))?;
            let minutes = either(row, "windowDurationMins", "window_minutes").as_f64().filter(|m| *m > 0.0 && *m < f64::from(u32::MAX))?;
            let resets = either(row, "resetsAt", "resets_at").as_f64().filter(|at| *at > 0.0).map(|at| at.round() as u64);
            Some(Window { minutes: minutes.round() as u32, used, resets, of: String::new() })
        })
        .collect();
    ensure!(!windows.is_empty(), "it did not say how much is used");
    windows.sort_by_key(|w| w.minutes);
    Ok(windows)
}

/// Grok's answer to `_x.ai/billing`: how much of the week's credit is used. A plan that is not
/// counted by the week has nothing to show, and that is not an error.
fn read_grok_usage(answer: &Value) -> Result<Vec<Window>> {
    let config = &answer["config"];
    let period = &config["currentPeriod"];
    if period["type"].as_str().is_some_and(|kind| kind != "USAGE_PERIOD_TYPE_WEEKLY") {
        return Ok(Vec::new());
    }
    let used = percent(&config["creditUsagePercent"]).filter(|_| period["type"] == "USAGE_PERIOD_TYPE_WEEKLY");
    let used = used.context("it did not say how much of the week is used")?;
    Ok(vec![Window { minutes: WEEK, used, resets: reset(&period["end"]), of: String::new() }])
}

// "5h", "7d", "weekly", or a name that says which.
fn agy_minutes(window: &Value, name: &Value) -> Option<u32> {
    let written = text(window).to_lowercase();
    if written == "weekly" || written == "week" {
        return Some(WEEK);
    }
    let digits: String = written.chars().take_while(char::is_ascii_digit).collect();
    let unit = written[digits.len()..].trim();
    if let Ok(count) = digits.parse::<u32>() {
        let each = match unit {
            "h" | "hour" | "hours" => Some(60),
            "d" | "day" | "days" => Some(24 * 60),
            "m" | "min" | "minute" | "minutes" => Some(1),
            _ => None,
        };
        if let Some(each) = each {
            return count.checked_mul(each).filter(|minutes| *minutes > 0);
        }
    }
    let name = text(name).to_lowercase().replace('-', " ");
    if name.contains("5 hour") || name.contains("five hour") {
        Some(300)
    } else if name.contains("weekly") || name.contains("7 day") {
        Some(WEEK)
    } else {
        None
    }
}

/// What `agy usage --json` prints: groups of models, each with its windows and how much is left.
fn read_agy_usage(printed: &str) -> Result<Vec<Window>> {
    let from = printed.find('{').context("it printed no usage")?;
    let answer: Value = serde_json::from_str(printed[from..].trim()).context("its usage could not be read")?;
    let said = || -> Option<String> {
        let error = match &answer["error"] {
            Value::String(error) => error.trim().to_owned(),
            other => text(&other["message"]),
        };
        if !error.is_empty() {
            return Some(error);
        }
        text(&answer["response"]).lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_owned)
    };
    if answer["status"].as_str().is_some_and(|status| !status.eq_ignore_ascii_case("SUCCESS")) {
        bail!("{}", said().unwrap_or_else(|| "it did not report its usage. It may be signed out".to_owned()));
    }
    let mut windows = Vec::new();
    for group in answer["command"]["data"]["groups"].as_array().into_iter().flatten() {
        let mut inside: Vec<Window> = group["buckets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|bucket| {
                let minutes = agy_minutes(&bucket["window"], &bucket["name"])?;
                let left = bucket["remaining_fraction"].as_f64().filter(|left| (0.0..=1.0).contains(left))?;
                // Never shown as all used while some is left.
                let used = if left <= 0.0 { 100.0 } else { (((1.0 - left) * 1000.0).round() / 10.0).min(99.9) };
                Some(Window { minutes, used, resets: reset(&bucket["reset_time"]), of: text(&group["name"]) })
            })
            .collect();
        inside.sort_by_key(|w| w.minutes);
        windows.extend(inside);
    }
    if windows.is_empty() {
        bail!("{}", said().unwrap_or_else(|| "it did not report its usage. It may be signed out".to_owned()));
    }
    Ok(windows)
}

// ---------------------------------------------------------------------------------------------
// Asking.

struct Answer {
    who: Result<Who>,
    windows: Result<Vec<Window>>,
    models: Option<Vec<crate::models::Model>>,
}

fn signed_out() -> anyhow::Error {
    anyhow::anyhow!("nobody is signed in")
}

fn ask(provider: &str, account: &str) -> Answer {
    match provider {
        "claude" => {
            let who = Talk::start(provider, &["auth", "status"], account).and_then(Talk::all).and_then(|printed| read_claude_who(&printed));
            if matches!(&who, Ok(who) if who.signed_in == Some(false)) {
                return Answer { who, windows: Err(signed_out()), models: None };
            }
            let mut models = None;
            let windows = (|| {
                let mut talk = Talk::start_for(
                    provider,
                    &["--print", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--safe-mode", "--no-session-persistence"],
                    account,
                    CLAUDE_WAIT,
                )?;
                for (id, subtype) in [("initialize", "initialize"), ("usage", "get_usage")] {
                    talk.say(&json!({ "type": "control_request", "request_id": id, "request": { "subtype": subtype } }))?;
                    let answer = talk.hear(|m| m["type"] == "control_response" && m["response"]["request_id"] == id)?;
                    ensure!(answer["response"]["subtype"] == "success", "it refused to say how much is used. Its version may not answer that");
                    if id == "initialize" {
                        let parsed = crate::models::read_claude(&answer["response"]["response"]["models"]);
                        if !parsed.is_empty() {
                            models = Some(parsed);
                        }
                    } else if id == "usage" {
                        return read_claude_usage(&answer["response"]["response"]);
                    }
                }
                bail!("it did not answer")
            })();
            Answer { who, windows, models }
        }
        "codex" => {
            let mut talk = match Talk::start(provider, &["app-server"], account) {
                Ok(talk) => talk,
                Err(error) => return Answer { who: Err(anyhow::anyhow!("{error:#}")), windows: Err(error), models: None },
            };
            let who = (|| {
                talk.request(1, "initialize", json!({ "clientInfo": { "name": "entomatica", "version": env!("CARGO_PKG_VERSION") }, "capabilities": {} }), false)?;
                talk.say(&json!({ "method": "initialized" }))?;
                Ok(read_codex_who(&talk.request(2, "account/read", json!({}), false)?))
            })();
            let windows = match &who {
                Ok(who) if who.signed_in == Some(false) => Err(signed_out()),
                Ok(_) => talk.request(3, "account/rateLimits/read", json!({}), false).and_then(|answer| read_codex_usage(&answer)),
                Err(error) => Err(anyhow::anyhow!("{error:#}")),
            };
            let models = if matches!(&who, Ok(who) if who.signed_in != Some(false)) {
                let mut rows: Vec<Value> = Vec::new();
                let mut cursor: Option<String> = None;
                let mut next_id = 4u64;
                let mut ok = true;
                for _ in 0..100 {
                    let params = match &cursor {
                        Some(cursor) => json!({ "cursor": cursor }),
                        None => json!({}),
                    };
                    match talk.request(next_id, "model/list", params, false) {
                        Ok(page) => {
                            next_id += 1;
                            rows.extend(page["data"].as_array().cloned().unwrap_or_default());
                            match page["nextCursor"].as_str().filter(|c| !c.is_empty() && cursor.as_deref() != Some(*c)) {
                                Some(more) => cursor = Some(more.to_owned()),
                                None => break,
                            }
                        }
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    let parsed = crate::models::read_codex(&rows);
                    (!parsed.is_empty()).then_some(parsed)
                } else {
                    None
                }
            } else {
                None
            };
            Answer { who, windows, models }
        }
        "grok" => {
            let windows = (|| {
                let mut talk = Talk::start(provider, &["agent", "stdio"], account)?;
                let hello = talk.request(
                    1,
                    "initialize",
                    json!({ "protocolVersion": 1, "clientCapabilities": {}, "clientInfo": { "name": "entomatica", "version": env!("CARGO_PKG_VERSION") } }),
                    true,
                )?;
                ensure!(hello["protocolVersion"] == 1, "it speaks another version of the agent protocol");
                read_grok_usage(&talk.request(2, "_x.ai/billing", json!({}), true)?)
            })();
            // It answers for its plan only when signed in; read email strictly read-only from auth.json.
            let email = if windows.is_ok() {
                let dir = if account.is_empty() {
                    crate::identity::default_grok_home()
                } else {
                    home::accounts()
                        .ok()
                        .and_then(|all| all.into_iter().find(|a| a.provider == "grok" && a.name == account))
                        .map(|a| std::path::PathBuf::from(a.dir))
                };
                dir.and_then(|d| crate::identity::read_grok_identity(&d).email)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let who = Ok(Who { signed_in: windows.is_ok().then_some(true), email, ..Who::default() });
            Answer { who, windows, models: None }
        }
        "antigravity" => {
            let windows = Talk::start(provider, &["usage", "--json"], account).and_then(Talk::all).and_then(|printed| read_agy_usage(&printed));
            let email = if windows.is_ok() {
                crate::identity::read_antigravity_identity_from_dirs(&crate::identity::default_antigravity_log_dirs())
                    .email
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let who = Ok(Who { signed_in: windows.is_ok().then_some(true), email, ..Who::default() });
            Answer { who, windows, models: None }
        }
        other => {
            let unknown = || anyhow::anyhow!("Unknown provider {other}. Use one of: {}", PROVIDERS.join(", "));
            Answer { who: Err(unknown()), windows: Err(unknown()), models: None }
        }
    }
}

/// One of the user's sign-ins: the account that starts a program on it, and its folder.
pub struct SignIn {
    pub provider: String,
    /// The account a program is started with. Empty for the provider's own sign-in here.
    pub account: String,
    pub dir: String,
}

/// Every sign-in a task could run on from here, each once: every provider's own, then the
/// accounts. Each provider's stand in the order the user gave them, which is the order they are
/// listed in and the order they are tried in when a task moves on from one at a limit.
pub fn sign_ins() -> Vec<SignIn> {
    let accounts = home::accounts().unwrap_or_default();
    let mut all: Vec<SignIn> = Vec::new();
    for provider in PROVIDERS {
        let mut theirs = vec![SignIn { provider: provider.to_owned(), account: String::new(), dir: limits::here(provider) }];
        for account in accounts.iter().filter(|a| a.provider == provider) {
            let dir = home::spelled(&account.dir);
            if !theirs.iter().any(|s| s.dir == dir) {
                theirs.push(SignIn { provider: provider.to_owned(), account: account.name.clone(), dir });
            }
        }
        let order = home::order(provider);
        theirs.sort_by_key(|sign_in| home::place(&order, &sign_in.dir));
        all.extend(theirs);
    }
    all
}

/// Whether somebody was signed in on a sign-in when its program was last asked. None when it was
/// never asked or could not say.
pub fn signed_in(provider: &str, dir: &str) -> Option<bool> {
    kept(provider, dir).and_then(|reading| reading.signed_in)
}

/// How full an allowance may be before a task is not moved on to its sign-in, and how long a
/// sign-in is passed over when nothing says when its allowance starts again. Both are the
/// original app's (`nextAccount` in `src/board.ts`).
const NEARLY_FULL: f64 = 95.0;
pub const PASSED_OVER: u64 = 5 * 60 * 60;

/// A sign-in as people call it: the first name it goes by, or that it is the provider's own.
pub fn called(sign_in: &SignIn) -> String {
    if sign_in.account.is_empty() {
        format!("{}'s own sign-in", sign_in.provider)
    } else {
        sign_in.account.clone()
    }
}

/// A sign-in named by its folder, as people call it. One no longer listed is named by its folder.
pub fn called_at(provider: &str, dir: &str) -> String {
    match sign_ins().iter().find(|s| s.provider == provider && s.dir == dir) {
        Some(sign_in) => called(sign_in),
        None if dir.is_empty() => format!("{provider}'s own sign-in"),
        None => dir.to_owned(),
    }
}

/// The reset a task waits for when it is scheduled to start after one, on the sign-in kept in
/// this folder: the reset of its most-used window that is still ahead, else its next reset of any
/// window. A window that counts only one model counts only for a task that runs it. Each comes
/// with its window's name.
pub fn next_reset(provider: &str, dir: &str, model: &str, at: u64) -> Option<(u64, String, &'static str)> {
    let reading = kept(provider, dir)?;
    let model = model.to_lowercase();
    let counts = |w: &&Window| w.of.is_empty() || (!model.is_empty() && model.contains(&w.of.to_lowercase()));
    let ahead = |w: &&Window| w.resets.is_some_and(|resets| resets > at);
    let most = reading.windows.iter().filter(counts).max_by(|a, b| a.used.total_cmp(&b.used));
    if let Some(w) = most.filter(ahead) {
        return Some((w.resets?, history::name(w), "most-used"));
    }
    let soonest = reading.windows.iter().filter(counts).filter(ahead).min_by_key(|w| w.resets)?;
    Some((soonest.resets?, history::name(soonest), "next"))
}

// Why a task is not moved on to this sign-in. None when it can be tried, and one that was never
// asked is tried: if it is at a limit too, the task can move on from there.
fn passed_over(sign_in: &SignIn, model: &str, at: u64) -> Option<String> {
    if let Some(stop) = limits::standing_at(&sign_in.provider, &sign_in.dir) {
        return Some(format!("a session was seen to stop at a limit there {} min ago", at.saturating_sub(stop.at) / 60));
    }
    let reading = kept(&sign_in.provider, &sign_in.dir)?;
    if reading.missing {
        return Some("its program is not on this computer".to_owned());
    }
    if reading.signed_in == Some(false) {
        return Some("nobody is signed in there".to_owned());
    }
    let model = model.to_lowercase();
    reading.windows.iter().find_map(|window| {
        // An allowance for one model counts only for a task that runs that model.
        let counts = window.of.is_empty() || (!model.is_empty() && model.contains(&window.of.to_lowercase()));
        let still = match window.resets {
            Some(resets) => resets > at,
            None => at.saturating_sub(reading.at) < PASSED_OVER,
        };
        (counts && still && window.used >= NEARLY_FULL).then(|| format!("its {} allowance is {}% used", label(window), window.used.round()))
    })
}

/// Where a task goes from a sign-in at a limit: the first of its provider's sign-ins, in the
/// user's order, that is not the one it is on, not the same login in another folder, not one the
/// task itself stopped at a limit on lately (`limited`: folder, and when), and not passed over
/// for what is known of it. Returns it, if there is one, and why each other was passed over.
pub fn next(provider: &str, from: &str, model: &str, limited: &[(String, u64)]) -> (Option<SignIn>, Vec<(String, String)>) {
    let at = now();
    let here = kept(provider, from).map(|reading| reading.email).unwrap_or_default();
    let mut passed = Vec::new();
    for sign_in in sign_ins().into_iter().filter(|s| s.provider == provider && s.dir != from) {
        let same_login = !here.is_empty() && kept(provider, &sign_in.dir).is_some_and(|reading| reading.email == here);
        let why = if same_login {
            Some("it is the same login as the one the task is on".to_owned())
        } else if let Some((_, when)) = limited.iter().find(|(dir, when)| *dir == sign_in.dir && at.saturating_sub(*when) < PASSED_OVER) {
            Some(format!("this task stopped at a limit there {} min ago", at.saturating_sub(*when) / 60))
        } else {
            passed_over(&sign_in, model, at)
        };
        match why {
            Some(why) => passed.push((called(&sign_in), why)),
            None => return (Some(sign_in), passed),
        }
    }
    (None, passed)
}

// Ask one sign-in's program and keep what it said beside what was known before.
fn read(sign_in: &SignIn) -> (Reading, Option<Vec<crate::models::Model>>) {
    let before = kept(&sign_in.provider, &sign_in.dir);
    let mut reading = before.clone().unwrap_or_default();
    reading.provider.clone_from(&sign_in.provider);
    reading.dir.clone_from(&sign_in.dir);
    reading.asked = now();
    reading.error.clear();
    reading.missing = provider::located(&sign_in.provider).is_err();
    if reading.missing {
        reading.signed_in = None;
        reading.windows.clear();
        reading.error = "its program is not on this computer".to_owned();
        return (reading, None);
    }
    let answer = ask(&sign_in.provider, &sign_in.account);
    let mut problems: Vec<String> = Vec::new();
    match answer.who {
        Ok(who) => {
            // Someone else's allowance is not this sign-in's.
            if who.signed_in == Some(false) || (!who.email.is_empty() && !reading.email.is_empty() && who.email != reading.email) {
                reading.windows.clear();
                reading.at = 0;
            }
            if who.signed_in.is_some() || reading.signed_in.is_none() {
                reading.signed_in = who.signed_in;
            }
            if who.signed_in.is_some() {
                reading.email = who.email;
                reading.plan = who.plan;
            }
        }
        Err(error) => problems.push(format!("{error:#}")),
    }
    match answer.windows {
        Ok(windows) => {
            reading.windows = windows;
            reading.at = reading.asked;
            // A program that says how much is used is signed in, whatever else it could not say.
            if reading.signed_in.is_none() {
                reading.signed_in = Some(true);
            }
        }
        Err(_) if reading.signed_in == Some(false) => problems.clear(),
        Err(error) => {
            let said = format!("{error:#}");
            if !problems.contains(&said) {
                problems.push(said);
            }
        }
    }
    reading.error = problems.join("; ").chars().filter(|c| !c.is_control()).take(300).collect();
    (reading, answer.models)
}

/// Ask the programs of the sign-ins named, all at once, and keep what each says. A sign-in asked
/// less than `fresh` seconds ago is left alone. Each comes back with whether it was asked.
pub fn sync(only: Option<&str>, account: Option<&str>, fresh: u64) -> Result<Vec<(SignIn, Reading, bool)>> {
    let mut wanted: Vec<SignIn> = sign_ins().into_iter().filter(|s| only.is_none_or(|p| s.provider == p)).collect();
    if let Some(name) = account {
        let provider = only.context("Name the provider the account is for with --provider")?;
        let dir = limits::of(provider, name)?;
        wanted.retain(|s| s.dir == dir);
        // Started as the account that was named, whichever name stands first for its folder.
        for sign_in in &mut wanted {
            name.clone_into(&mut sign_in.account);
        }
        ensure!(!wanted.is_empty(), "No {provider} sign-in goes by {name}");
    }
    let asked_at = now();
    let done: Vec<(SignIn, Reading, bool, Option<Vec<crate::models::Model>>)> = thread::scope(|scope| {
        let running: Vec<_> = wanted
            .into_iter()
            .map(|sign_in| {
                let provider = sign_in.provider.clone();
                let dir = sign_in.dir.clone();
                let account = sign_in.account.clone();
                let handle = scope.spawn(move || {
                    let recent = kept(&sign_in.provider, &sign_in.dir).filter(|r| fresh > 0 && asked_at.saturating_sub(r.asked) < fresh);
                    match recent {
                        Some(reading) => (sign_in, reading, false, None),
                        None => {
                            let (reading, models) = read(&sign_in);
                            (sign_in, reading, true, models)
                        }
                    }
                });
                (provider, dir, account, handle)
            })
            .collect();
        running
            .into_iter()
            .map(|(provider, dir, account, handle)| match handle.join() {
                Ok(entry) => entry,
                Err(_) => {
                    eprintln!("entomatica: usage sync worker panicked for {provider} ({dir})");
                    let mut reading = kept(&provider, &dir).unwrap_or_default();
                    reading.provider.clone_from(&provider);
                    reading.dir.clone_from(&dir);
                    reading.asked = asked_at;
                    reading.error = "sync worker panicked".to_owned();
                    (SignIn { provider, account, dir }, reading, true, None)
                }
            })
            .collect()
    });
    let mut discovered: Vec<(String, String, Vec<crate::models::Model>)> = Vec::new();
    let mut out = Vec::with_capacity(done.len());
    for (sign_in, reading, asked, models) in done {
        if asked {
            keep(&reading)?;
        }
        if let Some(models) = models {
            if !discovered.iter().any(|(p, _, _)| p == &sign_in.provider) {
                discovered.push((sign_in.provider.clone(), sign_in.account.clone(), models));
            }
        }
        out.push((sign_in, reading, asked));
    }
    let _ = crate::models::record_many(discovered, asked_at as i64);
    Ok(out)
}

/// A window's name as people say it: "5h", "week", "Fable week".
pub fn label(window: &Window) -> String {
    let span = match window.minutes {
        WEEK => "week".to_owned(),
        1440 => "day".to_owned(),
        minutes if minutes % 1440 == 0 => format!("{}d", minutes / 1440),
        minutes if minutes % 60 == 0 => format!("{}h", minutes / 60),
        minutes => format!("{minutes}m"),
    };
    if window.of.is_empty() {
        span
    } else {
        format!("{} {span}", window.of)
    }
}

/// Every sign-in a task could run on from here, as a client reads it: which accounts it goes by,
/// whether a task with no account would run on it, and what its program last said, if it was
/// ever asked.
pub fn rows() -> Value {
    let accounts = home::accounts().unwrap_or_default();
    let rows = sign_ins()
        .iter()
        .map(|sign_in| {
            let names: Vec<&str> = accounts
                .iter()
                .filter(|a| a.provider == sign_in.provider && home::spelled(&a.dir) == sign_in.dir)
                .map(|a| a.name.as_str())
                .collect();
            let reading = kept(&sign_in.provider, &sign_in.dir).unwrap_or_default();
            let mut row = serde_json::to_value(&reading).unwrap_or_default();
            // When each window reaches 100% at the present rate, where the history says so.
            if !reading.windows.is_empty() {
                let lines = history::read(&sign_in.provider, &sign_in.dir);
                let at = now();
                if let Some(windows) = row["windows"].as_array_mut() {
                    for (shown, window) in windows.iter_mut().zip(&reading.windows) {
                        if let Some((out, rate)) = history::runs_out(&lines, window, at) {
                            shown["runs_out"] = json!(out);
                            shown["rate"] = json!(rate);
                        }
                    }
                }
            }
            row["provider"] = json!(sign_in.provider);
            row["dir"] = json!(sign_in.dir);
            row["accounts"] = json!(names);
            row["default"] = json!(limits::here(&sign_in.provider) == sign_in.dir);
            row
        })
        .collect();
    Value::Array(rows)
}

/// The model a task can carry on with on the sign-in this account runs on, when its model's
/// family is at its own limit there and a family below has room (F48): a Fable task goes on
/// with Opus. `task_limit` is what the task's own last stop at a limit said, which counts when
/// the sign-in's own note has gone. Nothing is changed: the user's command carries it on.
pub fn fallback(provider: &str, account: &str, model: &str, task_limit: Option<&str>) -> Option<limits::rules::Fallback> {
    let dir = limits::of(provider, account).ok()?;
    fallback_at(provider, &dir, model, task_limit)
}

/// The same for the sign-in kept in this folder, in one spelling.
pub fn fallback_at(provider: &str, dir: &str, model: &str, task_limit: Option<&str>) -> Option<limits::rules::Fallback> {
    let stop = limits::standing_at(provider, dir);
    let reading = kept(provider, dir);
    let allowances: Vec<limits::rules::Allowance> = reading
        .iter()
        .flat_map(|r| r.windows.iter())
        .map(|w| limits::rules::Allowance { of: &w.of, used: w.used, resets: w.resets })
        .collect();
    let said = stop.as_ref().map(|s| s.text.as_str()).or(task_limit);
    limits::rules::fallback(provider, model, said, &allowances, reading.as_ref().map_or(0, |r| r.at), now())
}
