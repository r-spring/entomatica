//! Sign-in identity and allowance usage queried on demand via each provider's program (no prompt,
//! no model call, no timer).
//!
//! Email display reads Grok `auth.json` and Antigravity logs
//! read-only without extracting tokens; readings append to `history.rs`.

use crate::{history, home, limits, models::{self, Talk}, provider::{self, PROVIDERS}, util::{fsx, time}};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::VecDeque, env, ffi::OsString, fs, path::PathBuf, sync::{Mutex, OnceLock}, thread, time::{Duration, SystemTime}};

const CLAUDE_WAIT: Duration = Duration::from_secs(60);
const MAX_SYNC_WORKERS: usize = 6;
const WEEK: u32 = 7 * 24 * 60;
const NEARLY_FULL: f64 = 95.0;
pub const PASSED_OVER: u64 = 5 * 60 * 60;

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
pub struct Window {
    pub minutes: u32, pub used: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub resets: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub of: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Reading {
    pub provider: String,
    #[serde(default)] pub dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub signed_in: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub email: String,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub plan: String,
    #[serde(default)] pub windows: Vec<Window>,
    #[serde(default)] pub at: u64,
    #[serde(default)] pub asked: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub error: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub missing: bool,
}

#[derive(Clone)]
pub struct SignIn { pub provider: String, pub account: String, pub dir: String }
#[derive(Default)]
struct Who { signed_in: Option<bool>, email: String, plan: String }
struct Answer { who: Result<Who>, windows: Result<Vec<Window>>, models: Option<Vec<models::Model>> }

pub fn folder() -> Result<PathBuf> { Ok(home::dir()?.join("usage")) }
fn file(p: &str, dir: &str) -> Result<PathBuf> { Ok(folder()?.join(limits::file_name(p, dir))) }
fn text(v: &Value) -> String { v.as_str().unwrap_or_default().trim().to_owned() }
/// A sign-in past its limit can be said to have used more than all of it. It is full.
fn percent(v: &Value) -> Option<f64> { v.as_f64().filter(|p| p.is_finite() && *p >= 0.0).map(|p| p.min(100.0)) }
fn signed_out() -> anyhow::Error { anyhow::anyhow!("nobody is signed in") }
pub fn seconds(s: &str) -> Option<u64> { time::parse_iso8601_secs(s).and_then(|n| u64::try_from(n).ok()).filter(|&n| n > 0) }
type Stamp = Option<(Option<SystemTime>, u64)>;

#[derive(PartialEq, Eq)]
struct SignInKey {
    home: Option<OsString>,
    env_dirs: [String; 4],
    accounts: Stamp,
    order: Stamp,
    folders: Vec<Stamp>,
}

fn path_stamp(path: &std::path::Path) -> Stamp {
    fs::metadata(path).ok().map(|m| (m.modified().ok(), m.len()))
}

fn sign_in_key() -> SignInKey {
    let accounts = home::accounts_file().ok().and_then(|p| path_stamp(&p));
    let order = home::order_file().ok().and_then(|p| path_stamp(&p));
    let mut folders = Vec::with_capacity(6);
    for p in ["claude", "codex", "grok"] {
        for f in home::sign_in_folders(p) { folders.push(path_stamp(&f)); }
    }
    SignInKey {
        home: env::var_os("ENTOMATICA_HOME"),
        env_dirs: [limits::here("claude"), limits::here("codex"), limits::here("grok"), limits::here("antigravity")],
        accounts, order, folders,
    }
}

pub fn sign_ins() -> Vec<SignIn> {
    type SignInCache = Option<(SignInKey, Vec<SignIn>)>;
    static CACHE: OnceLock<Mutex<SignInCache>> = OnceLock::new();
    let key = sign_in_key();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((ref k, ref list)) = *guard {
            if *k == key { return list.clone(); }
        }
    }
    let fresh = sign_ins_from(&home::accounts().unwrap_or_default());
    if let Ok(mut guard) = cache.lock() { *guard = Some((key, fresh.clone())); }
    fresh
}
pub fn signed_in(p: &str, dir: &str) -> Option<bool> { kept(p, dir).and_then(|r| r.signed_in) }
pub fn called(s: &SignIn) -> String { if s.account.is_empty() { format!("{}'s own sign-in", s.provider) } else { s.account.clone() } }
/// Whether an allowance counts for a task that runs this model. Antigravity's are each for a group of
/// models, named by their families: "Claude and GPT models".
fn counts_for(provider: &str, w: &Window, model_low: &str) -> bool {
    if w.of.is_empty() { return true; }
    if model_low.is_empty() { return false; }
    let of = w.of.to_lowercase();
    if provider != "antigravity" { return model_low.contains(&of); }
    of.split(|c: char| !c.is_alphanumeric()).any(|word| !matches!(word, "" | "and" | "model" | "models") && model_low.contains(word))
}

fn kept(p: &str, dir: &str) -> Option<Reading> {
    let r: Reading = serde_json::from_slice(&fs::read(file(p, dir).ok()?).ok()?).ok()?;
    (r.provider == p && r.dir == dir).then_some(r)
}
/// A replacement login must not inherit the last user's identity or usage.
pub(crate) fn forget(p: &str, dir: &str) { if let Ok(f) = file(p, dir) { let _ = fs::remove_file(f); } }
fn keep(r: &Reading) -> Result<()> { fsx::write_json_atomic_private(&file(&r.provider, &r.dir)?, r, false)?; let _ = history::record(r); Ok(()) }
fn reset(v: &Value) -> Option<u64> {
    match v { Value::String(s) => seconds(s), Value::Number(_) => v.as_f64().filter(|a| a.is_finite() && *a > 0.0).map(|a| a.round() as u64), _ => None }
}

fn read_claude_who(printed: &str) -> Result<Who> {
    let from = printed.find('{').context("it printed no sign-in status")?;
    let status: Value = serde_json::from_str(printed[from..].trim()).context("its sign-in status could not be read")?;
    let signed_in = status["loggedIn"].as_bool().context("its sign-in status does not say whether it is signed in")?;
    let (mut plan, tier) = (text(&status["subscriptionType"]), text(&status["planTier"]));
    if plan == "max" && matches!(tier.as_str(), "max_5x" | "max_20x") { plan = tier.replace('_', " "); }
    Ok(Who { signed_in: Some(signed_in), email: text(&status["email"]).to_lowercase(), plan })
}

fn read_claude_usage(answer: &Value) -> Result<Vec<Window>> {
    let limits = &answer["rate_limits"];
    let rows = limits["limits"].as_array().map_or(&[][..], Vec::as_slice);
    let whole = |named: &Value, kind: &str, minutes: u32| -> Option<Window> {
        let listed = rows.iter().find(|r| r["kind"] == kind && r["scope"].is_null());
        let (used, resets) = match (percent(&named["utilization"]), listed) {
            (Some(u), _) => (u, reset(&named["resets_at"]).or_else(|| listed.and_then(|r| reset(&r["resets_at"])))),
            (None, Some(r)) => (percent(&r["percent"])?, reset(&r["resets_at"])),
            (None, None) => return None,
        };
        Some(Window { minutes, used, resets, of: String::new() })
    };
    let mut windows: Vec<Window> = [whole(&limits["five_hour"], "session", 300), whole(&limits["seven_day"], "weekly_all", WEEK)].into_iter().flatten().collect();
    for row in rows.iter().filter(|r| r["kind"] == "weekly_scoped") {
        if let Some(used) = percent(&row["percent"]) {
            let name = text(&row["scope"]["model"]["display_name"]);
            windows.push(Window { minutes: WEEK, used, resets: reset(&row["resets_at"]), of: if name.is_empty() { "One model".into() } else { name } });
        }
    }
    ensure!(!windows.is_empty() || limits["limits"].is_array(), "it did not say how much is used. Its version may not answer that");
    Ok(windows)
}

fn read_codex_who(answer: &Value) -> Who {
    let acct = &answer["account"];
    if acct.is_null() { return Who { signed_in: Some(false), ..Who::default() }; }
    let email = text(&acct["email"]).to_lowercase();
    let plan = match text(&acct["planType"]) { p if p.is_empty() && email.is_empty() => "API key".into(), p => p };
    Who { signed_in: Some(true), email, plan }
}

fn read_codex_usage(answer: &Value) -> Result<Vec<Window>> {
    fn either<'a>(row: &'a Value, a: &str, b: &str) -> &'a Value { if row[a].is_null() { &row[b] } else { &row[a] } }
    let limits = &answer["rateLimits"];
    let mut windows: Vec<Window> = [&limits["primary"], &limits["secondary"]].into_iter().filter_map(|row| {
        let used = percent(either(row, "usedPercent", "used_percent"))?;
        let mins = either(row, "windowDurationMins", "window_minutes").as_f64().filter(|m| *m > 0.0 && *m < f64::from(u32::MAX))?;
        Some(Window { minutes: mins.round() as u32, used, resets: reset(either(row, "resetsAt", "resets_at")), of: String::new() })
    }).collect();
    ensure!(!windows.is_empty(), "it did not say how much is used");
    windows.sort_by_key(|w| w.minutes);
    Ok(windows)
}

fn read_grok_usage(answer: &Value) -> Result<Vec<Window>> {
    let (config, period) = (&answer["config"], &answer["config"]["currentPeriod"]);
    if period["type"].as_str().is_some_and(|k| k != "USAGE_PERIOD_TYPE_WEEKLY") { return Ok(Vec::new()); }
    let used = percent(&config["creditUsagePercent"]).filter(|_| period["type"] == "USAGE_PERIOD_TYPE_WEEKLY").context("it did not say how much of the week is used")?;
    Ok(vec![Window { minutes: WEEK, used, resets: reset(&period["end"]), of: String::new() }])
}

fn agy_minutes(window: &Value, name: &Value) -> Option<u32> {
    let w = text(window).to_lowercase();
    if matches!(w.as_str(), "weekly" | "week") { return Some(WEEK); }
    let digits: String = w.chars().take_while(char::is_ascii_digit).collect();
    if let Ok(count) = digits.parse::<u32>() {
        let each = match w[digits.len()..].trim() { "h" | "hour" | "hours" => Some(60), "d" | "day" | "days" => Some(1440), "m" | "min" | "minute" | "minutes" => Some(1), _ => None };
        if let Some(m) = each.and_then(|e| count.checked_mul(e)).filter(|&m| m > 0) { return Some(m); }
    }
    let name = text(name).to_lowercase().replace('-', " ");
    if name.contains("5 hour") || name.contains("five hour") { Some(300) } else if name.contains("weekly") || name.contains("7 day") { Some(WEEK) } else { None }
}

fn read_agy_usage(printed: &str) -> Result<Vec<Window>> {
    let from = printed.find('{').context("it printed no usage")?;
    let answer: Value = serde_json::from_str(printed[from..].trim()).context("its usage could not be read")?;
    let fail = || {
        let err = match &answer["error"] { Value::String(s) => s.trim().to_owned(), o => text(&o["message"]) };
        if !err.is_empty() { return err; }
        text(&answer["response"]).lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned)
            .unwrap_or_else(|| "it did not report its usage. It may be signed out".into())
    };
    if answer["status"].as_str().is_some_and(|s| !s.eq_ignore_ascii_case("SUCCESS")) { bail!("{}", fail()); }
    let mut windows = Vec::new();
    for group in answer["command"]["data"]["groups"].as_array().into_iter().flatten() {
        let mut inside: Vec<Window> = group["buckets"].as_array().into_iter().flatten().filter_map(|b| {
            if b["disabled"] == true { return None; }
            let minutes = agy_minutes(&b["window"], &b["name"])?;
            let left = b["remaining_fraction"].as_f64().filter(|l| (0.0..=1.0).contains(l))?;
            let used = if left <= 0.0 { 100.0 } else { (((1.0 - left) * 1000.0).round() / 10.0).min(99.9) };
            Some(Window { minutes, used, resets: reset(&b["reset_time"]), of: text(&group["name"]) })
        }).collect();
        inside.sort_by_key(|w| w.minutes);
        windows.extend(inside);
    }
    if windows.is_empty() { bail!("{}", fail()); }
    Ok(windows)
}

fn grok_identity_dir(account: &str) -> Option<PathBuf> {
    if account.is_empty() {
        crate::identity::default_grok_home()
    } else {
        home::account(account, "grok").ok().and_then(|a| {
            let trimmed = a.dir.trim();
            if trimmed.is_empty() {
                crate::identity::default_grok_home()
            } else {
                Some(PathBuf::from(trimmed))
            }
        })
    }
}

fn ask(provider: &str, account: &str) -> Answer {
    match provider {
        "claude" => {
            let (who, (windows, models)) = thread::scope(|scope| {
                let who_h = scope.spawn(|| {
                    Talk::start(provider, &["auth", "status"], account)
                        .and_then(Talk::all)
                        .and_then(|p| read_claude_who(&p))
                });
                let ctl_h = scope.spawn(|| {
                    let (mut models, refused) = (None, "it refused to say how much is used. Its version may not answer that");
                    let windows = (|| {
                        let mut talk = Talk::claude_control(account, CLAUDE_WAIT)?;
                        let parsed = models::read_claude(&talk.control("initialize", "initialize", refused)?["models"]);
                        if !parsed.is_empty() { models = Some(parsed); }
                        let fast = talk.control_raw("usage", json!({ "subtype": "get_usage", "skip_behaviors": true }))?;
                        let payload = if fast["response"]["subtype"] == "success" {
                            fast["response"]["response"].clone()
                        } else {
                            talk.control("usage-fallback", "get_usage", refused)?
                        };
                        read_claude_usage(&payload)
                    })();
                    (windows, models)
                });
                let who = who_h.join().unwrap_or_else(|_| Err(anyhow::anyhow!("auth status worker panicked")));
                let ctl = ctl_h.join().unwrap_or_else(|_| (Err(anyhow::anyhow!("usage worker panicked")), None));
                (who, ctl)
            });
            if matches!(&who, Ok(w) if w.signed_in == Some(false)) { return Answer { who, windows: Err(signed_out()), models: None }; }
            Answer { who, windows, models }
        }
        "codex" => {
            let (mut talk, acct) = match Talk::codex_app_server(account) {
                Ok(pair) => pair,
                Err(err) => return Answer { who: Err(anyhow::anyhow!("{err:#}")), windows: Err(err), models: None },
            };
            let who = read_codex_who(&acct);
            if who.signed_in == Some(false) { return Answer { who: Ok(who), windows: Err(signed_out()), models: None }; }
            let windows = talk.request(3, "account/rateLimits/read", json!({}), false).and_then(|a| read_codex_usage(&a));
            let models = talk.codex_models(4).ok().filter(|m| !m.is_empty());
            Answer { who: Ok(who), windows, models }
        }
        "grok" => {
            let windows = (|| {
                let mut talk = Talk::start(provider, &["agent", "stdio"], account)?;
                let hello = talk.request(1, "initialize", json!({ "protocolVersion": 1, "clientCapabilities": {}, "clientInfo": { "name": "entomatica", "version": env!("CARGO_PKG_VERSION") } }), true)?;
                ensure!(hello["protocolVersion"] == 1, "it speaks another version of the agent protocol");
                read_grok_usage(&talk.request(2, "_x.ai/billing", json!({}), true)?)
            })();
            let email = if windows.is_ok() {
                grok_identity_dir(account)
                    .and_then(|d| crate::identity::read_grok_identity(&d).email)
                    .unwrap_or_default()
            } else { String::new() };
            Answer { who: Ok(Who { signed_in: windows.is_ok().then_some(true), email, ..Who::default() }), windows, models: None }
        }
        "antigravity" => {
            let (windows, status_email) = thread::scope(|scope| {
                let win_h = scope.spawn(|| {
                    Talk::start(provider, &["usage", "--json"], account).and_then(Talk::all).and_then(|p| read_agy_usage(&p))
                });
                let who_h = scope.spawn(|| {
                    Talk::start(provider, &["login", "--status"], account)
                        .and_then(Talk::all)
                        .ok()
                        .and_then(|p| crate::identity::parse_agy_status_email(&p))
                });
                let windows = win_h.join().unwrap_or_else(|_| Err(anyhow::anyhow!("usage worker panicked")));
                let status_email = who_h.join().ok().flatten();
                (windows, status_email)
            });
            let email = if windows.is_ok() {
                status_email
                    .or_else(|| crate::identity::read_antigravity_identity_from_dirs(&crate::identity::default_antigravity_log_dirs()).email)
                    .unwrap_or_default()
            } else { String::new() };
            Answer { who: Ok(Who { signed_in: windows.is_ok().then_some(true), email, ..Who::default() }), windows, models: None }
        }
        other => {
            let unknown = || anyhow::anyhow!("Unknown provider {other}. Use one of: {}", PROVIDERS.join(", "));
            Answer { who: Err(unknown()), windows: Err(unknown()), models: None }
        }
    }
}

fn sign_ins_from(accounts: &[home::Account]) -> Vec<SignIn> {
    let orders = home::read_orders();
    let mut all = Vec::new();
    for provider in PROVIDERS {
        let mut theirs = vec![SignIn { provider: provider.to_owned(), account: String::new(), dir: limits::here(provider) }];
        for a in accounts.iter().filter(|a| a.provider == provider) {
            let dir = home::spelled(&a.dir);
            if !theirs.iter().any(|s| s.dir == dir) { theirs.push(SignIn { provider: provider.to_owned(), account: a.name.clone(), dir }); }
        }
        let order = home::order_from(&orders, provider);
        theirs.sort_by_key(|s| home::place(&order, &s.dir));
        all.extend(theirs);
    }
    all
}

pub fn called_at(provider: &str, dir: &str) -> String {
    called_at_in(&sign_ins(), provider, dir)
}

pub fn called_at_in(list: &[SignIn], provider: &str, dir: &str) -> String {
    match list.iter().find(|s| s.provider == provider && s.dir == dir) {
        Some(s) => called(s), None if dir.is_empty() => format!("{provider}'s own sign-in"), None => dir.to_owned(),
    }
}

pub fn next_reset(provider: &str, dir: &str, model: &str, at: u64) -> Option<(u64, String, &'static str)> {
    let (reading, model) = (kept(provider, dir)?, model.to_lowercase());
    let ahead = |w: &&Window| w.resets.is_some_and(|r| r > at);
    if let Some(w) = reading.windows.iter().filter(|w| counts_for(provider, w, &model)).max_by(|a, b| a.used.total_cmp(&b.used)).filter(ahead) {
        return Some((w.resets?, history::name(w), "most-used"));
    }
    let soonest = reading.windows.iter().filter(|w| counts_for(provider, w, &model)).filter(ahead).min_by_key(|w| w.resets)?;
    Some((soonest.resets?, history::name(soonest), "next"))
}

fn passed_over(s: &SignIn, reading: Option<&Reading>, model_low: &str, at: u64) -> Option<String> {
    if let Some(stop) = limits::standing_at(&s.provider, &s.dir) {
        return Some(format!("a session was seen to stop at a limit there {} min ago", at.saturating_sub(stop.at) / 60));
    }
    let reading = reading?;
    if reading.missing { return Some("its program is not on this computer".into()); }
    if reading.signed_in == Some(false) { return Some("nobody is signed in there".into()); }
    reading.windows.iter().find_map(|w| {
        let still = w.resets.map_or(at.saturating_sub(reading.at) < PASSED_OVER, |r| r > at);
        (counts_for(&s.provider, w, model_low) && still && w.used >= NEARLY_FULL).then(|| format!("its {} allowance is {}% used", label(w), w.used.round()))
    })
}

pub fn next(provider: &str, from: &str, model: &str, limited: &[(String, u64)]) -> (Option<SignIn>, Vec<(String, String)>) {
    let (at, here, model_low) = (time::now_u64(), kept(provider, from).map(|r| r.email).unwrap_or_default(), model.to_lowercase());
    let mut passed = Vec::new();
    for s in sign_ins().into_iter().filter(|s| s.provider == provider && s.dir != from) {
        let reading = kept(provider, &s.dir);
        let why = if !here.is_empty() && reading.as_ref().is_some_and(|r| r.email == here) { Some("it is the same login as the one the task is on".into()) }
            else if let Some((_, when)) = limited.iter().find(|(d, w)| *d == s.dir && at.saturating_sub(*w) < PASSED_OVER) { Some(format!("this task stopped at a limit there {} min ago", at.saturating_sub(*when) / 60)) }
            else { passed_over(&s, reading.as_ref(), &model_low, at) };
        match why { Some(w) => passed.push((called(&s), w)), None => return (Some(s), passed) }
    }
    (None, passed)
}

fn is_fresh(r: &Reading, now: u64, fresh: u64) -> bool {
    fresh > 0 && r.error.is_empty() && now.saturating_sub(r.asked) < fresh
}

pub(crate) fn sync_lock(p: &str, dir: &str) -> Result<fs::File> {
    let dir_path = folder()?;
    crate::util::path::ensure_private_dir(&dir_path)?;
    let name = limits::file_name(p, dir);
    let stem = name.strip_suffix(".json").unwrap_or(&name);
    let lock_path = dir_path.join(format!("{stem}.sync.lock"));
    ensure!(!crate::util::path::is_symlink_or_reparse(&lock_path), "Refusing to use symlinked sync lock file {}", lock_path.display());
    let f = crate::util::fsx::open_private_options().read(true).write(true).create(true).truncate(false).open(&lock_path)?;
    f.lock()?;
    Ok(f)
}

fn read(s: &SignIn) -> (Reading, Option<Vec<models::Model>>) {
    let mut r = kept(&s.provider, &s.dir).unwrap_or_default();
    r.provider.clone_from(&s.provider); r.dir.clone_from(&s.dir);
    r.error.clear(); r.missing = provider::located(&s.provider).is_err();
    if r.missing { r.asked = time::now_u64(); r.signed_in = None; r.windows.clear(); r.error = "its program is not on this computer".into(); return (r, None); }
    let answer = ask(&s.provider, &s.account);
    r.asked = time::now_u64();
    let mut problems = Vec::new();
    match answer.who {
        Ok(who) => {
            if who.signed_in == Some(false) || (!who.email.is_empty() && !r.email.is_empty() && who.email != r.email) { r.windows.clear(); r.at = 0; }
            if who.signed_in.is_some() || r.signed_in.is_none() { r.signed_in = who.signed_in; }
            if who.signed_in.is_some() { r.email = who.email; r.plan = who.plan; }
        }
        Err(err) => problems.push(format!("{err:#}")),
    }
    match answer.windows {
        Ok(windows) => { r.windows = windows; r.at = r.asked; if r.signed_in.is_none() { r.signed_in = Some(true); } }
        Err(_) if r.signed_in == Some(false) => problems.clear(),
        Err(err) => { let msg = format!("{err:#}"); if !problems.contains(&msg) { problems.push(msg); } }
    }
    r.error = problems.join("; ").chars().filter(|c| !c.is_control()).take(300).collect();
    (r, answer.models)
}

pub fn sync(only: Option<&str>, account: Option<&str>, fresh: u64) -> Result<Vec<(SignIn, Reading, bool)>> {
    let mut wanted: Vec<SignIn> = sign_ins_from(&home::accounts()?).into_iter().filter(|s| only.is_none_or(|p| s.provider == p)).collect();
    if let Some(name) = account {
        let provider = only.context("Name the provider the account is for with --provider")?;
        let dir = limits::of(provider, name)?;
        wanted.retain(|s| s.dir == dir);
        for s in &mut wanted { name.clone_into(&mut s.account); }
        ensure!(!wanted.is_empty(), "No {provider} sign-in goes by {name}");
    }
    let total = wanted.len();
    let workers = total.min(MAX_SYNC_WORKERS);
    let queue = Mutex::new(wanted.into_iter().enumerate().collect::<VecDeque<_>>());
    type SyncOutcome = (SignIn, Reading, bool, Option<Vec<models::Model>>, Result<()>);
    let results: Mutex<Vec<Option<SyncOutcome>>> =
        Mutex::new((0..total).map(|_| None).collect());
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some((idx, s)) = next else { break };
                let (p, d, a) = (s.provider.clone(), s.dir.clone(), s.account.clone());
                let item = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let _lock = match sync_lock(&s.provider, &s.dir) {
                        Ok(lock) => lock,
                        Err(e) => return (s, Reading::default(), false, None, Err(e.context("Could not lock account usage for refresh"))),
                    };
                    let check_at = time::now_u64();
                    match kept(&s.provider, &s.dir).filter(|r| is_fresh(r, check_at, fresh)) {
                        Some(r) => (s, r, false, None, Ok(())),
                        None => { let (r, m) = read(&s); let saved = keep(&r); (s, r, true, m, saved) }
                    }
                })).unwrap_or_else(|_| {
                    eprintln!("entomatica: usage sync worker panicked for {p} ({d})");
                    let mut r = kept(&p, &d).unwrap_or_default();
                    r.provider.clone_from(&p); r.dir.clone_from(&d); r.asked = time::now_u64(); r.error = "sync worker panicked".into();
                    let saved = keep(&r);
                    (SignIn { provider: p, account: a, dir: d }, r, true, None, saved)
                });
                if let Ok(mut out) = results.lock() { out[idx] = Some(item); }
            });
        }
    });
    let done: Vec<_> = results.into_inner().unwrap_or_default().into_iter().flatten().collect();
    let (mut discovered, mut out) = (Vec::new(), Vec::with_capacity(done.len()));
    for (s, reading, asked, models, saved) in done {
        saved?;
        if let Some(m) = models { if !discovered.iter().any(|(p, _, _)| p == &s.provider) { discovered.push((s.provider.clone(), s.account.clone(), m)); } }
        out.push((s, reading, asked));
    }
    let _ = models::record_many(discovered, time::now_u64() as i64);
    Ok(out)
}

pub fn label(w: &Window) -> String {
    let span = match w.minutes { WEEK => "week".into(), 1440 => "day".into(), m if m % 1440 == 0 => format!("{}d", m / 1440), m if m % 60 == 0 => format!("{}h", m / 60), m => format!("{m}m") };
    if w.of.is_empty() { span } else { format!("{} {span}", w.of) }
}

pub fn rows() -> Value {
    rows_for(&home::accounts().unwrap_or_default())
}

pub fn rows_for(accounts: &[home::Account]) -> Value {
    let at = time::now_u64();
    Value::Array(sign_ins_from(accounts).iter().map(|s| {
        let names: Vec<&str> = accounts.iter().filter(|a| a.provider == s.provider && home::spelled(&a.dir) == s.dir).map(|a| a.name.as_str()).collect();
        let reading = kept(&s.provider, &s.dir).unwrap_or_default();
        let mut row = serde_json::to_value(&reading).unwrap_or_default();
        if !reading.windows.is_empty() {
            let lines = history::read(&s.provider, &s.dir);
            if let Some(windows) = row["windows"].as_array_mut() {
                for (shown, w) in windows.iter_mut().zip(&reading.windows) {
                    if let Some((out, rate)) = history::runs_out(&lines, w, at) { shown["runs_out"] = json!(out); shown["rate"] = json!(rate); }
                }
            }
        }
        row["provider"] = json!(s.provider); row["dir"] = json!(s.dir);
        row["accounts"] = json!(names); row["default"] = json!(limits::here(&s.provider) == s.dir);
        row
    }).collect())
}

pub fn fallback(provider: &str, account: &str, model: &str, task_limit: Option<&str>) -> Option<limits::rules::Fallback> {
    fallback_at(provider, &limits::of(provider, account).ok()?, model, task_limit)
}

pub fn fallback_at(provider: &str, dir: &str, model: &str, task_limit: Option<&str>) -> Option<limits::rules::Fallback> {
    let (stop, reading) = (limits::standing_at(provider, dir), kept(provider, dir));
    let allowances: Vec<_> = reading.iter().flat_map(|r| r.windows.iter())
        .map(|w| limits::rules::Allowance { of: &w.of, used: w.used, resets: w.resets }).collect();
    limits::rules::fallback(provider, model, stop.as_ref().map(|s| s.text.as_str()).or(task_limit), &allowances, reading.as_ref().map_or(0, |r| r.at), time::now_u64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_past_its_limit_is_full() {
        assert_eq!([json!(104.5), json!(100), json!(12.5)].map(|v| percent(&v)), [Some(100.0), Some(100.0), Some(12.5)]);
        assert_eq!([json!(-1), json!(null), json!("7")].map(|v| percent(&v)), [None, None, None]);
    }

    // Antigravity counts models in groups, named by their families.
    #[test]
    fn an_antigravity_group_counts_for_the_models_of_its_families() {
        let of = |of: &str| Window { minutes: 300, used: 100.0, resets: None, of: of.into() };
        let counts = |p: &str, group: &str, model: &str| counts_for(p, &of(group), model);
        for (group, model, does) in [
            ("Gemini Models", "gemini-4-neon-high", true), ("Gemini Models", "claude-opus-5-5-low", false),
            ("Claude and GPT models", "claude-opus-5-5-low", true), ("Claude and GPT models", "gpt-oss-120b", true),
            ("Claude and GPT models", "gemini-4-neon-high", false), ("Gemini Models", "", false),
        ] { assert_eq!(counts("antigravity", group, model), does, "{group}: {model}"); }
        assert!(counts("claude", "Opus", "claude-opus-5-6") && !counts("claude", "Fable", "claude-opus-5-6") && counts("claude", "", ""));
    }

    #[test]
    fn agy_disabled_buckets_are_skipped() {
        let printed = json!({
            "status": "SUCCESS",
            "command": { "data": { "groups": [
                { "name": "Gemini Models", "buckets": [
                    { "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 0.9, "reset_time": "2099-01-03T01:09:37Z" },
                    { "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 0.5, "reset_time": "2099-01-01T01:09:37Z" },
                ] },
                { "name": "Claude and GPT models", "buckets": [
                    { "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 0.0, "reset_time": "2099-01-02T01:09:37Z" },
                    { "name": "Five Hour Limit Remaining", "window": "5h", "disabled": true, "remaining_fraction": 1.0 },
                ] },
            ] } }
        }).to_string();
        let ws = read_agy_usage(&printed).unwrap();
        assert_eq!(ws.len(), 3);
        assert!(ws.iter().any(|w| w.of == "Gemini Models" && w.minutes == 300));
        assert!(ws.iter().any(|w| w.of == "Gemini Models" && w.minutes == WEEK));
        assert!(ws.iter().any(|w| w.of == "Claude and GPT models" && w.minutes == WEEK && w.used == 100.0));
        assert!(!ws.iter().any(|w| w.of == "Claude and GPT models" && w.minutes == 300));
    }

    #[test]
    fn fresh_skips_only_error_free_recent_readings() {
        let ok_in = Reading { asked: 1000, signed_in: Some(true), ..Reading::default() };
        let ok_out = Reading { asked: 1000, signed_in: Some(false), ..Reading::default() };
        let errored = Reading { asked: 1000, signed_in: Some(true), error: "timed out".into(), ..Reading::default() };
        assert!(is_fresh(&ok_in, 1059, 60));
        assert!(is_fresh(&ok_out, 1059, 60));
        assert!(!is_fresh(&ok_in, 1060, 60));
        assert!(!is_fresh(&ok_in, 1010, 0));
        assert!(!is_fresh(&errored, 1010, 60));
    }

    #[cfg(unix)]
    #[test]
    fn grok_empty_dir_account_uses_default_home_and_sync_lock_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        let prev_user = std::env::var_os("HOME");
        let prev_grok = std::env::var_os("GROK_HOME");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let ento = root.join("ento");
        let user = root.join("user");
        fs::create_dir_all(&user).unwrap();
        std::env::set_var("ENTOMATICA_HOME", &ento);
        std::env::set_var("HOME", &user);
        std::env::remove_var("GROK_HOME");

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Register a named Grok account with an empty default dir.
            home::account_add(home::Account {
                name: "work".into(),
                provider: "grok".into(),
                dir: String::new(),
                found: false,
                hidden: false,
            })
            .unwrap();
            assert_eq!(grok_identity_dir("work"), Some(user.join(".grok")));

            // sync_lock must create 0o700 dir and 0o600 lock file, and reject symlinked lock files.
            let lock = sync_lock("grok", "").unwrap();
            let dir_path = folder().unwrap();
            let dir_mode = fs::symlink_metadata(&dir_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            let name = limits::file_name("grok", "");
            let stem = name.strip_suffix(".json").unwrap_or(&name);
            let lock_path = dir_path.join(format!("{stem}.sync.lock"));
            let file_mode = fs::symlink_metadata(&lock_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            drop(lock);

            fs::remove_file(&lock_path).unwrap();
            let decoy = root.join("decoy");
            fs::write(&decoy, b"x").unwrap();
            std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
            assert!(sync_lock("grok", "").is_err());
            assert!(matches!(sync(Some("grok"), Some(""), 60), Err(e) if e.to_string().contains("Could not lock")));
        }));

        match prev_home { Some(v) => std::env::set_var("ENTOMATICA_HOME", v), None => std::env::remove_var("ENTOMATICA_HOME") }
        match prev_user { Some(v) => std::env::set_var("HOME", v), None => std::env::remove_var("HOME") }
        match prev_grok { Some(v) => std::env::set_var("GROK_HOME", v), None => std::env::remove_var("GROK_HOME") }
        if let Err(p) = outcome { std::panic::resume_unwind(p); }
    }
}
