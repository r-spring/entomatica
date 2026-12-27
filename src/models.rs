//! Provider model catalog, parsing, resolution, and on-demand sync (`grok models`, `agy models`,
//! Codex `app-server`, Claude Code `initialize` control request — no prompt, no model call).
//!
//! Adapted from `src/models.ts`, `src/model-sync.ts`, `src/claude-models.ts`, `src/usage.ts`,
//! `src/acp.ts`, and `src/codex.ts` in r-spring/entomatical `development/entomatica` at 1a7e7f0
//! (GNU GPL version 3, by its LICENSE file). Changes: regex-free parsing, no timer, single list
//! per provider, parallel `sync`, and provider-native labels/efforts/permissions.

use crate::board::{Board, Task};
use crate::provider::{self, PROVIDERS};
use crate::{home, program, util::fsx};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::{borrow::Cow, collections::BTreeMap, fs, sync::mpsc::{self, Receiver}, thread, time::{Duration, Instant}};

const CLAUDE_FAMILIES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const EVERY_EFFORT: [&str; 9] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];
const WAIT: Duration = Duration::from_secs(30);
const TALK_MAX_BYTES: usize = 8 << 20;
const CLAUDE_CONTROL_ARGS: [&str; 9] = [
    "--print", "--input-format", "stream-json", "--output-format", "stream-json",
    "--verbose", "--safe-mode", "--no-session-persistence", "--strict-mcp-config",
];
pub const STRICT_MODELS_PREF: &str = "ui.strict_models";

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
pub struct Model {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub default_effort: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub default: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub hidden: bool,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Listed { pub at: i64, #[serde(default)] pub account: String, pub models: Vec<Model> }

type Kept = BTreeMap<String, Listed>;

fn file() -> Result<std::path::PathBuf> { Ok(home::dir()?.join("models.json")) }
fn models_lock() -> Result<fs::File> {
    let f = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(file()?.with_extension("lock"))?;
    f.lock()?;
    Ok(f)
}
fn keep(all: &Kept) -> Result<()> { fsx::write_json_atomic(&file()?, all, true) }
pub fn kept() -> Result<Kept> { let p = file()?; Ok(if p.exists() { serde_json::from_slice(&fs::read(&p)?).unwrap_or_default() } else { Kept::new() }) }
pub fn record_many(entries: Vec<(String, String, Vec<Model>)>, now: i64) -> Result<()> {
    let non_empty: Vec<_> = entries.into_iter().filter(|(_, _, m)| !m.is_empty()).collect();
    if non_empty.is_empty() { return Ok(()); }
    let _guard = models_lock()?;
    let mut all = kept()?;
    for (p, account, models) in non_empty { all.insert(p, Listed { at: now, account, models }); }
    keep(&all)
}

fn numbers(s: &str, sep: char) -> Option<Vec<u64>> {
    s.split(sep).map(|p| (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse().ok()).flatten()).collect()
}
fn letters(s: &str) -> bool { !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase()) }
fn effort_in(id: &str) -> Option<&'static str> { EFFORTS.into_iter().find(|e| id.strip_suffix(e).is_some_and(|r| r.ends_with('-'))) }
fn without_effort(id: &str) -> &str { effort_in(id).map_or(id, |e| &id[..id.len() - e.len() - 1]) }
fn split_bracket(s: &str) -> (&str, Option<&str>) {
    match s.split_once('[') { Some((h, t)) if t.ends_with(']') && t.len() > 1 => (h, Some(&s[h.len()..])), _ => (s, None) }
}
fn in_order(efforts: &mut [String]) { efforts.sort_by_key(|e| EVERY_EFFORT.iter().position(|k| k == e).unwrap_or(EVERY_EFFORT.len())); }
fn family_label(f: &str) -> String {
    if f == "gpt-oss" { return "GPT-OSS".into(); }
    let mut c = f.chars();
    c.next().map_or_else(String::new, |ch| ch.to_ascii_uppercase().to_string() + c.as_str())
}
fn undated(id: &str) -> Cow<'_, str> {
    let (base, bracket) = split_bracket(id);
    match base.rsplit_once('-') {
        Some((rest, d)) if d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()) => bracket.map_or(Cow::Borrowed(rest), |suf| Cow::Owned(format!("{rest}{suf}"))),
        _ => Cow::Borrowed(id),
    }
}
pub fn strict_mode(db: &Board) -> bool {
    db.pref(STRICT_MODELS_PREF).ok().flatten().is_some_and(|v| { let t = v.trim(); t == "1" || t.eq_ignore_ascii_case("true") })
}
pub fn resolve(provider: &str, name: &str, listed: Option<&Listed>) -> (String, Option<String>) {
    let (id, note, _) = resolve_checked(provider, name, listed); (id, note)
}

pub fn parse(provider: &str, name: &str) -> Option<(String, Vec<u64>)> {
    let s = name.trim().to_ascii_lowercase();
    let fam_ver = |r: &str, sep: char| { let (f, v) = r.split_once('-')?; letters(f).then_some(())?; Some((f.to_owned(), numbers(v, sep)?)) };
    let ver_fam = |r: &str| { let (v, f) = r.split_once('-')?; letters(f).then_some(())?; Some((f.to_owned(), numbers(v, '.')?)) };
    match provider {
        "claude" => {
            let bare = split_bracket(s.strip_prefix("claude-").unwrap_or(&s)).0;
            if CLAUDE_FAMILIES.contains(&bare) { return Some((bare.to_owned(), Vec::new())); }
            let (f, v) = fam_ver(bare, '-')?;
            (CLAUDE_FAMILIES.contains(&f.as_str()) || s.starts_with("claude-")).then_some((f, v))
        }
        "codex" => match s.strip_prefix("gpt-") { Some(r) => ver_fam(r), None => (letters(&s) && s != "gpt").then(|| (s, Vec::new())) },
        "grok" => match s.strip_prefix("grok-") {
            Some(r) => {
                let (ver, more) = r.split_once('-').map_or((r, None), |(v, m)| (v, Some(m)));
                let version = numbers(ver, '.')?;
                let family = match more { None => "grok".into(), Some(m) => { let f = m.split('-').next().unwrap_or_default(); letters(f).then_some(())?; f.to_owned() } };
                Some((family, version))
            }
            None => letters(&s).then(|| (s, Vec::new())),
        },
        "antigravity" => {
            let base = without_effort(&s);
            if let Some(r) = base.strip_prefix("claude-") { let (f, v) = fam_ver(r, '-')?; return CLAUDE_FAMILIES.contains(&f.as_str()).then_some((f, v)); }
            if let Some(r) = base.strip_prefix("gemini-") { return ver_fam(r); }
            if let Some(sz) = base.strip_prefix("gpt-oss-").and_then(|r| r.strip_suffix('b')) { return Some(("gpt-oss".into(), numbers(sz, '.')?)); }
            (letters(base) || base == "gpt-oss").then(|| (base.to_owned(), Vec::new()))
        }
        _ => None,
    }
}

fn newer(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
    (0..a.len().max(b.len()))
        .map(|i| a.get(i).map_or(-1, |&n| n as i128).cmp(&b.get(i).map_or(-1, |&n| n as i128)))
        .find(|&c| c != std::cmp::Ordering::Equal).unwrap_or(std::cmp::Ordering::Equal)
}

pub fn exact(provider: &str, id: &str) -> bool {
    let s = id.trim().to_ascii_lowercase();
    if matches!(s.as_str(), "" | "default" | "auto" | "latest" | "best" | "recommended" | "preview") || s.ends_with("-latest") || s.ends_with("-preview") { return false; }
    match (provider, parse(provider, &s)) {
        ("claude", p) => p.is_some_and(|(_, v)| !v.is_empty()) && s.starts_with("claude-"),
        (_, Some((_, v))) => !v.is_empty(),
        (_, None) => s.contains('-') || s.bytes().any(|b| b.is_ascii_digit()),
    }
}

fn newest(provider: &str, family: &str, offered: &[String]) -> Option<String> {
    let rank = |id: &str| match effort_in(id) { Some("low") => 0, Some("medium") => 1, Some("xhigh") => 2, Some("max") => 3, Some(_) => 4, None => 5 };
    offered.iter().filter_map(|id| parse(provider, id).filter(|(f, v)| f == family && !v.is_empty() && exact(provider, id)).map(|(_, v)| (id, v)))
        .max_by(|a, b| newer(&a.1, &b.1).then_with(|| rank(a.0).cmp(&rank(b.0)))).map(|(id, _)| id.clone())
}
pub fn newest_with(provider: &str, word: &str) -> Result<Option<String>> {
    let ids: Vec<String> = kept()?.get(provider).map(|l| l.models.iter().filter(|m| !m.hidden && m.id.to_ascii_lowercase().contains(word)).map(|m| m.id.clone()).collect()).unwrap_or_default();
    Ok(newest(provider, word, &ids).or_else(|| ids.into_iter().next()))
}
pub fn label(provider: &str, id: &str) -> String {
    match parse(provider, id) {
        Some((family, version)) if !version.is_empty() => {
            let shown: Vec<String> = version.iter().filter(|&&n| n < 10_000_000).map(u64::to_string).collect();
            let suf = if provider == "claude" { split_bracket(id).1.map_or_else(String::new, |b| format!(" {b}")) } else { String::new() };
            format!("{} {}{}", family_label(&family), shown.join("."), suf)
        }
        _ => id.to_owned(),
    }
}

fn resolve_checked(provider: &str, name: &str, listed: Option<&Listed>) -> (String, Option<String>, bool) {
    let name = name.trim();
    let Some(listed) = listed.filter(|l| !l.models.is_empty() && !name.is_empty()) else { return (name.to_owned(), None, false); };
    let low = name.to_ascii_lowercase();
    let wanted = effort_in(&low).filter(|_| provider == "antigravity");
    let whole = provider != "antigravity" || wanted.is_some();
    let (mut every, mut offered) = (Vec::new(), Vec::new());
    for m in &listed.models {
        let id = if whole { m.id.clone() } else { without_effort(&m.id).to_owned() };
        let id_low = id.to_ascii_lowercase();
        if !every.contains(&id_low) { every.push(id_low); }
        if !m.hidden && !offered.contains(&id) { offered.push(id); }
    }
    if every.contains(&low) && exact(provider, &low) { return (low, None, false); }
    let found = match (provider, parse(provider, &low)) {
        ("claude", Some((f, v))) if v.is_empty() => {
            // One listed both with and without a mark such as [1m] is taken as it was asked for.
            let mark = split_bracket(&low).1;
            let ids: Vec<String> = offered.iter().map(|id| undated(id).into_owned()).collect();
            newest(provider, &f, &ids).map(|top| {
                let asked = format!("{}{}", split_bracket(&top).0, mark.unwrap_or_default());
                if ids.contains(&asked) { asked } else { top }
            })
        }
        ("claude", Some(_)) => {
            let full = if low.starts_with("claude-") { low.clone() } else { format!("claude-{low}") };
            let want = undated(&full);
            offered.iter().find(|id| undated(id).eq_ignore_ascii_case(&want)).cloned()
        }
        (_, Some((f, v))) if v.is_empty() => {
            let among = match wanted { Some(e) => offered.into_iter().filter(|id| effort_in(id) == Some(e)).collect(), None => offered };
            newest(provider, &f, &among)
        }
        (_, Some(_)) | (_, None) => None,
    };
    match found {
        Some(id) => (id, None, false),
        None if every.contains(&low) => (name.to_owned(), Some(format!("{name} is a name {provider} decides the meaning of itself, not one model's own id. It is passed on as it is. See  entomatica models --provider {provider}")), false),
        None => (name.to_owned(), Some(format!("{provider} did not list the model {name} when it was last asked. It is passed on as it is. See  entomatica models --provider {provider}")), true),
    }
}

pub fn started_checked(db: &Board, task: &Task, allow_unlisted: bool) -> Result<(String, Option<String>)> {
    if task.model.is_empty() { return Ok((String::new(), None)); }
    let (id, note, unlisted) = resolve_checked(&task.provider, &task.model, kept()?.get(&task.provider));
    if unlisted && strict_mode(db) && !allow_unlisted {
        bail!("Model '{}' is not listed for {} (strict model checking is enabled via {}). \
             Run `entomatica models sync` to refresh the model list, or allow it for this task with `entomatica edit {} --allow-unlisted`.",
            task.model.trim(), task.provider, STRICT_MODELS_PREF, task.id);
    }
    let mut ran = json!({ "name": task.model, "id": id, "attempt": task.attempt });
    if let Some(n) = &note { ran["note"] = json!(n); }
    db.set_fact(task.id, "model", &ran.to_string())?;
    Ok((id, note))
}

pub fn read_agy(text: &str) -> Vec<Model> {
    text.lines().filter_map(|l| {
        let (id, name) = l.split_once('\t')?;
        let (id, name) = (id.trim(), name.trim());
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) && !name.is_empty() && !name.contains('\t'))
            .then(|| Model { id: id.to_owned(), label: name.to_owned(), ..Model::default() })
    }).collect()
}
pub fn read_grok(text: &str) -> Vec<Model> {
    let (mut models, mut named): (Vec<Model>, Option<String>) = (Vec::new(), None);
    for line in text.lines().map(str::trim) {
        if let Some(id) = line.strip_prefix("Default model:") { named = Some(id.trim().to_owned()); continue; }
        let Some(rest) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")).map(str::trim_start) else { continue };
        let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || "_.-".contains(*c)).collect();
        let after = &rest[id.len()..];
        if id.is_empty() || !(after.is_empty() || after.starts_with(char::is_whitespace)) { continue; }
        models.push(Model { label: label("grok", &id), default: after.to_ascii_lowercase().contains("(default)"), id, ..Model::default() });
    }
    if !models.iter().any(|m| m.default) { if let Some(m) = named.and_then(|id| models.iter_mut().find(|m| m.id == id)) { m.default = true; } }
    models
}
pub fn detail_grok(models: &mut [Model], cache: &Value) {
    for m in models {
        let info = &cache["models"][&m.id]["info"];
        if let Some(name) = info["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) { m.label = name.to_owned(); }
        let levels = info["reasoning_efforts"].as_array().map_or(&[][..], Vec::as_slice);
        m.efforts = levels.iter().filter_map(|e| e["value"].as_str()).filter(|e| !e.is_empty()).map(str::to_owned).collect();
        in_order(&mut m.efforts);
        m.default_effort = levels.iter().find(|e| e["default"] == true).and_then(|e| e["value"].as_str()).unwrap_or_default().to_owned();
    }
}
fn grok_cache(account: &str) -> Option<Value> {
    let named = provider::sign_in_env("grok", account).ok()?.0.into_iter().find(|(k, _)| k == "GROK_HOME").map(|(_, d)| d.into());
    let own = || std::env::var_os("GROK_HOME").filter(|d| !d.is_empty() && account.is_empty()).map(std::path::PathBuf::from);
    serde_json::from_slice(&fs::read(named.or_else(own).or_else(|| Some(home::user().ok()?.join(".grok")))?.join("models_cache.json")).ok()?).ok()
}
pub fn effort_name(provider: &str, effort: &str) -> String {
    match (provider, effort) { ("claude", "xhigh") => "Extra high".into(), ("antigravity", "xhigh") => "XHigh".into(), (_, "xhigh") => "Extra High".into(), _ => family_label(effort) }
}
fn efforts_from_choices(provider: &str, shown: &[Value]) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for e in shown.iter().flat_map(|c| c["efforts"].as_array().into_iter().flatten().filter_map(Value::as_str)) {
        if !all.iter().any(|k| k == e) { all.push(e.to_owned()); }
    }
    if all.is_empty() {
        let known: &[&str] = match provider {
            "codex" => &["low", "medium", "high", "xhigh", "max", "ultra"], "grok" => &["low", "medium", "high", "xhigh"],
            "antigravity" => &["none", "low", "medium", "high", "xhigh", "max"], _ => &EFFORTS,
        };
        all = known.iter().map(|&e| e.to_owned()).collect();
    }
    in_order(&mut all); all
}
#[cfg(test)]
fn efforts_of(provider: &str, listed: &Listed) -> Vec<String> { efforts_from_choices(provider, &choices(provider, listed)) }

pub fn read_claude(rows: &Value) -> Vec<Model> {
    let rows: Vec<&Value> = rows.as_array().map(|r| r.iter().filter(|v| v.is_object()).collect()).unwrap_or_default();
    let mut models: Vec<Model> = Vec::new();
    for row in rows.iter().filter(|r| r["value"] != "default").chain(rows.iter().filter(|r| r["value"] == "default")) {
        let id = row["resolvedModel"].as_str().or_else(|| row["value"].as_str()).unwrap_or_default().trim().to_ascii_lowercase();
        if !exact("claude", &id) { continue; }
        let is_default = row["value"] == "default";
        if let Some(known) = models.iter_mut().find(|m| m.id == id) { known.default |= is_default; continue; }
        let shown = row["displayName"].as_str().map(str::trim).filter(|s| !s.is_empty() && !is_default);
        models.push(Model {
            label: shown.map_or_else(|| label("claude", &id), str::to_owned),
            efforts: row["supportedEffortLevels"].as_array().map(|l| l.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned).collect()).unwrap_or_default(),
            default: is_default, id, ..Model::default()
        });
    }
    models
}

pub fn read_codex(rows: &[Value]) -> Vec<Model> {
    let mut models: Vec<Model> = rows.iter().filter_map(|row| {
        let id = row["model"].as_str()?.to_owned();
        let shown = row["displayName"].as_str().map(str::trim).filter(|s| !s.is_empty());
        Some(Model {
            label: shown.map_or_else(|| label("codex", &id), str::to_owned),
            default_effort: row["defaultReasoningEffort"].as_str().unwrap_or_default().to_owned(),
            efforts: row["supportedReasoningEfforts"].as_array()
                .map(|a| a.iter().filter_map(|e| e.as_str().or_else(|| e["reasoningEffort"].as_str())).map(str::to_owned).collect()).unwrap_or_default(),
            default: row["isDefault"] == true, hidden: row["hidden"] == true, id,
        })
    }).collect();
    models.sort_by_key(|m| m.hidden);
    models
}

pub(crate) struct Talk { child: Child, to: Option<ChildStdin>, from: Receiver<String>, until: Instant }

impl Talk {
    pub(crate) fn start(provider: &str, args: &[&str], account: &str) -> Result<Self> { Self::start_for(provider, args, account, WAIT) }
    pub(crate) fn claude_control(account: &str, wait: Duration) -> Result<Self> { Self::start_for("claude", &CLAUDE_CONTROL_ARGS, account, wait) }
    pub(crate) fn start_for(provider: &str, args: &[&str], account: &str, wait: Duration) -> Result<Self> {
        let found = provider::located(provider)?;
        let (shown, args) = program::line(&found, &args.iter().map(|&a| a.to_owned()).collect::<Vec<_>>())?;
        let mut cmd = Command::new(shown);
        program::windowless(&mut cmd).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).current_dir(home::user()?);
        provider::as_sign_in(&mut cmd, provider, account)?;
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setpgid(0, 0) is async-signal-safe and isolates child+grandchildren for clean teardown.
            unsafe { cmd.pre_exec(|| { libc::setpgid(0, 0); Ok(()) }); }
        }
        let mut child = cmd.spawn().with_context(|| format!("Could not start {}", found.display()))?;
        let out = child.stdout.take().context("No output from the program")?;
        let (send, from) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(out);
            let mut total = 0usize;
            loop {
                match crate::relay::read_line_bounded(&mut reader, 1 << 20) {
                    crate::relay::LineRead::Eof => break,
                    crate::relay::LineRead::TooLong | crate::relay::LineRead::BadUtf8 => continue,
                    crate::relay::LineRead::Line(mut line) => {
                        if line.ends_with('\n') { line.pop(); if line.ends_with('\r') { line.pop(); } }
                        total = total.saturating_add(line.len() + 1);
                        if total > TALK_MAX_BYTES { break; }
                        if send.send(line).is_err() { break; }
                    }
                }
            }
        });
        Ok(Self { to: child.stdin.take(), child, from, until: Instant::now() + wait })
    }
    pub(crate) fn control_raw(&mut self, id: &str, request: Value) -> Result<Value> {
        self.say(&json!({ "type": "control_request", "request_id": id, "request": request }))?;
        self.hear(|m| m["type"] == "control_response" && m["response"]["request_id"] == id)
    }
    pub(crate) fn control(&mut self, id: &str, subtype: &str, refused: &str) -> Result<Value> {
        let ans = self.control_raw(id, json!({ "subtype": subtype }))?;
        ensure!(ans["response"]["subtype"] == "success", "{refused}");
        Ok(ans["response"]["response"].clone())
    }
    pub(crate) fn codex_app_server(account: &str) -> Result<(Self, Value)> {
        let mut talk = Self::start("codex", &["app-server"], account)?;
        talk.request(1, "initialize", json!({ "clientInfo": { "name": "entomatica", "version": env!("CARGO_PKG_VERSION") }, "capabilities": {} }), false)?;
        talk.say(&json!({ "method": "initialized" }))?;
        let acct = talk.request(2, "account/read", json!({}), false)?;
        Ok((talk, acct))
    }
    pub(crate) fn codex_models(&mut self, mut next_id: u64) -> Result<Vec<Model>> {
        let (mut rows, mut cursor): (Vec<Value>, Option<String>) = (Vec::new(), None);
        for _ in 0..100 {
            let page = self.request(next_id, "model/list", cursor.as_ref().map_or_else(|| json!({}), |c| json!({ "cursor": c })), false)?;
            next_id += 1;
            rows.extend(page["data"].as_array().cloned().unwrap_or_default());
            match page["nextCursor"].as_str().filter(|c| !c.is_empty() && cursor.as_deref() != Some(*c)) { Some(m) => cursor = Some(m.to_owned()), None => break }
        }
        Ok(read_codex(&rows))
    }
    pub(crate) fn say(&mut self, message: &Value) -> Result<()> {
        let to = self.to.as_mut().context("The program is not listening")?;
        writeln!(to, "{message}").and_then(|()| to.flush()).context("The program could not be given the request")
    }
    pub(crate) fn hear(&mut self, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            let line = match self.from.recv_timeout(self.until.saturating_duration_since(Instant::now())) {
                Ok(l) => l, Err(mpsc::RecvTimeoutError::Timeout) => bail!("it did not answer in time"), Err(mpsc::RecvTimeoutError::Disconnected) => bail!("it closed before answering"),
            };
            if let Some(msg) = serde_json::from_str::<Value>(&line).ok().filter(&wanted) { return Ok(msg); }
        }
    }
    pub(crate) fn request(&mut self, id: u64, method: &str, params: Value, versioned: bool) -> Result<Value> {
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if versioned { msg["jsonrpc"] = json!("2.0"); }
        self.say(&msg)?;
        let ans = self.hear(|m| m["id"] == id && (m.get("result").is_some() || m.get("error").is_some()))?;
        if let Some(err) = ans.get("error").filter(|e| !e.is_null()) { bail!("it answered {method} with: {}", err["message"].as_str().unwrap_or("an error")); }
        Ok(ans["result"].clone())
    }
    pub(crate) fn all(mut self) -> Result<String> {
        self.to = None;
        let mut text = String::new();
        loop {
            match self.from.recv_timeout(self.until.saturating_duration_since(Instant::now())) {
                Ok(l) => {
                    if text.len().saturating_add(l.len() + 1) <= TALK_MAX_BYTES {
                        text.push_str(&l);
                        text.push('\n');
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => bail!("it did not answer in time"),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let status = loop {
            match self.child.try_wait()? {
                Some(s) => break s,
                None if Instant::now() >= self.until => {
                    program::end_tree(&mut self.child, true);
                    bail!("it did not finish in time");
                }
                None => thread::sleep(Duration::from_millis(10)),
            }
        };
        ensure!(status.success() || !text.trim().is_empty(), "it ended with {status}");
        Ok(text)
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        self.to = None;
        let deadline = Instant::now() + Duration::from_millis(60);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline { thread::sleep(Duration::from_millis(5)); }
        if matches!(self.child.try_wait(), Ok(None)) { program::end_tree(&mut self.child, true); }
        let wait_until = Instant::now() + Duration::from_millis(200);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < wait_until { thread::sleep(Duration::from_millis(10)); }
    }
}

pub fn ask(provider: &str, account: &str) -> Result<Vec<Model>> {
    let models = match provider {
        "grok" => { let mut m = read_grok(&Talk::start(provider, &["models"], account)?.all()?); if let Some(c) = grok_cache(account) { detail_grok(&mut m, &c); } m }
        "antigravity" => read_agy(&Talk::start(provider, &["models"], account)?.all()?),
        "claude" => read_claude(&Talk::claude_control(account, WAIT)?.control("initialize", "initialize", "it refused the request for its models")?["models"]),
        "codex" => { let (mut t, acct) = Talk::codex_app_server(account)?; ensure!(!acct["account"].is_null(), "it is signed out"); t.codex_models(3)? }
        other => bail!("Unknown provider {other}. Use one of: {}", PROVIDERS.join(", ")),
    };
    ensure!(!models.is_empty(), "it listed no models");
    Ok(models)
}

pub fn sync(providers: &[&str], account: &str, now: i64) -> Result<Vec<(String, Result<usize, String>)>> {
    let results: Vec<(String, Result<Vec<Model>, String>)> = thread::scope(|scope| {
        let handles: Vec<_> = providers.iter().map(|&p| (p, scope.spawn(move || ask(p, account).map_err(|e| format!("{e:#}"))))).collect();
        handles.into_iter().map(|(p, h)| (p.to_owned(), h.join().unwrap_or_else(|_| Err("sync worker panicked".into())))).collect()
    });
    let has_ok = results.iter().any(|(_, r)| r.is_ok());
    let _guard = if has_ok { Some(models_lock()?) } else { None };
    let mut all = if has_ok { Some(kept()?) } else { None };
    let mut went = Vec::with_capacity(results.len());
    for (p, res) in results {
        match res {
            Ok(models) => { went.push((p.clone(), Ok(models.len()))); if let Some(map) = all.as_mut() { map.insert(p, Listed { at: now, account: account.to_owned(), models }); } }
            Err(err) => went.push((p, Err(err))),
        }
    }
    if let Some(map) = all { keep(&map)?; }
    Ok(went)
}

/// Whether `model` is an Antigravity Orchestrator preset id (`gemini-pro-orchestrator*`).
pub fn is_antigravity_orchestrator(model: &str) -> bool {
    let s = model.trim().to_ascii_lowercase();
    s == "gemini-pro-orchestrator"
        || s.strip_prefix("gemini-pro-orchestrator-")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

const AGY_ORCH_PLANNERS: [&str; 3] = ["gemini-4-neon", "gemini-4-carbon", "claude-opus-5-5"];
const AGY_ORCH_EXECUTORS: [&str; 4] = ["gemini-helium", "gemini-4-hydrogen", "gemini-4-neon", "claude-sonnet-5-5"];
const AGY_ORCH_DEFAULT_EFFORT: &str = "high";

fn agy_fallback_label(id: &str) -> &'static str {
    match id {
        "gemini-4-neon" => "Gemini Neon", "gemini-4-carbon" => "Gemini Carbon",
        "gemini-4-argon" => "Gemini Argon", "gemini-helium" => "Gemini Helium",
        "gemini-4-hydrogen" => "Gemini Hydrogen", "claude-opus-5-5" => "Claude Opus 5.5",
        "claude-sonnet-5-5" => "Claude Sonnet 5.5", _ => "",
    }
}

fn agy_fallback_efforts(id: &str) -> Vec<String> {
    let list: &[&str] = match id {
        "gemini-4-neon" | "gemini-helium" | "gemini-4-hydrogen" => &["low", "medium", "high", "xhigh"],
        _ => &["low", "medium", "high"],
    };
    list.iter().map(|&e| e.to_owned()).collect()
}

fn agy_orchestrator_default_planner(model: &str, has_argon: bool) -> Option<&'static str> {
    match model.trim().to_ascii_lowercase().as_str() {
        "gemini-pro-orchestrator-neon" => Some("gemini-4-neon"),
        "gemini-pro-orchestrator" => Some("gemini-4-carbon"),
        "gemini-pro-orchestrator-argon" if has_argon => Some("gemini-4-argon"),
        _ => None,
    }
}

/// Normalize and validate an Antigravity Orchestrator config object
/// (`{ planner?, plannerEffort?, executor?, executorEffort? }`). Returns `None` when empty.
pub fn normalize_agy_orchestrator(raw: &Value) -> Result<Option<Value>> {
    let Some(obj) = raw.as_object() else { bail!("Antigravity Orchestrator settings must be a JSON object"); };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        ensure!(matches!(k.as_str(), "planner" | "plannerEffort" | "executor" | "executorEffort"), "Unknown Antigravity Orchestrator setting {k}");
        if v.is_null() { continue; }
        let Some(s) = v.as_str() else { bail!("Antigravity Orchestrator setting {k} must be a string"); };
        let trimmed = s.trim();
        if trimmed.is_empty() { continue; }
        ensure!(trimmed.len() <= 200 && !trimmed.chars().any(char::is_control), "Invalid Antigravity Orchestrator setting {k}");
        let value = if matches!(k.as_str(), "plannerEffort" | "executorEffort") {
            let low = trimmed.to_ascii_lowercase();
            ensure!(EFFORTS.contains(&low.as_str()), "Unknown Antigravity Orchestrator effort {trimmed}. Use one of: {}", EFFORTS.join(", "));
            low
        } else {
            trimmed.to_owned()
        };
        out.insert(k.clone(), Value::String(value));
    }
    Ok((!out.is_empty()).then_some(Value::Object(out)))
}

struct AgyOrchEntry { id: String, label: String, efforts: Vec<String> }

fn agy_orchestrator_catalog(listed: Option<&Listed>) -> (Vec<AgyOrchEntry>, Vec<AgyOrchEntry>, BTreeMap<String, String>, String) {
    let grouped: Vec<AgyOrchEntry> = listed.map(|l| choices("antigravity", l)).unwrap_or_default().into_iter().filter_map(|c| {
        let id = c["value"].as_str()?.to_owned();
        let label = c["label"].as_str().unwrap_or(&id).to_owned();
        let efforts: Vec<String> = c["efforts"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
        (!efforts.is_empty()).then_some(AgyOrchEntry { id, label, efforts })
    }).collect();
    let pick = |ids: &[&str]| -> Vec<AgyOrchEntry> {
        if grouped.is_empty() {
            return ids.iter().map(|&id| {
                let fb = agy_fallback_label(id);
                AgyOrchEntry { id: id.to_owned(), label: if fb.is_empty() { id.to_owned() } else { fb.to_owned() }, efforts: agy_fallback_efforts(id) }
            }).collect();
        }
        ids.iter().filter_map(|&id| grouped.iter().find(|g| g.id == id).map(|g| AgyOrchEntry { id: g.id.clone(), label: g.label.clone(), efforts: g.efforts.clone() })).collect()
    };
    let has_argon = grouped.iter().any(|g| g.id == "gemini-4-argon");
    let mut planner_ids: Vec<&str> = AGY_ORCH_PLANNERS.to_vec();
    if has_argon { planner_ids.push("gemini-4-argon"); }
    let (planners, executors) = (pick(&planner_ids), pick(&AGY_ORCH_EXECUTORS));
    let mut default_planner_for = BTreeMap::new();
    for orch in ["gemini-pro-orchestrator-neon", "gemini-pro-orchestrator", "gemini-pro-orchestrator-argon"] {
        if let Some(def) = agy_orchestrator_default_planner(orch, has_argon) {
            if planners.iter().any(|p| p.id == def) { default_planner_for.insert(orch.to_owned(), def.to_owned()); }
        }
    }
    let default_executor = executors.iter().find(|e| e.id == "gemini-helium")
        .or_else(|| executors.iter().find(|e| e.id == "gemini-4-hydrogen"))
        .or_else(|| executors.first())
        .map_or_else(|| "gemini-helium".to_owned(), |e| e.id.clone());
    (planners, executors, default_planner_for, default_executor)
}

/// Planner and executor model/effort choices offered for Antigravity Orchestrator models.
pub fn antigravity_orchestrator_options(listed: &Listed) -> Value {
    let (planners, executors, default_planner_for, default_executor) = agy_orchestrator_catalog(Some(listed));
    let pack = |list: Vec<AgyOrchEntry>| -> Vec<Value> {
        list.into_iter().map(|e| json!({ "id": e.id, "label": e.label, "efforts": e.efforts })).collect()
    };
    json!({
        "planners": pack(planners), "executors": pack(executors),
        "defaultPlannerFor": default_planner_for, "defaultExecutor": default_executor,
    })
}

/// The `--settings` JSON object (`{"orchestrator":{"planner":...,"executor":...}}`) for `agy`
/// when an Antigravity Orchestrator task sets custom Planner/Executor models or efforts.
pub fn antigravity_orchestrator_settings(model: &str, cfg: &Value, listed: Option<&Listed>) -> Result<Option<Value>> {
    let Some(norm) = normalize_agy_orchestrator(cfg)? else { return Ok(None); };
    ensure!(is_antigravity_orchestrator(model), "Orchestrator planner/executor settings apply only to Antigravity Orchestrator models");
    let (planners, executors, default_planner_for, default_executor) = agy_orchestrator_catalog(listed);
    let get = |key: &str| norm.get(key).and_then(Value::as_str);
    let resolve_role = |role: &str, base: &str, effort: Option<&str>, list: &[AgyOrchEntry]| -> Result<String> {
        let Some(entry) = list.iter().find(|e| e.id == base) else {
            let valid: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();
            bail!("Unknown Orchestrator {role} {base}. Valid {role}s: {}", if valid.is_empty() { "none".to_owned() } else { valid.join(", ") });
        };
        let eff = effort.unwrap_or_else(|| {
            if entry.efforts.iter().any(|e| e == AGY_ORCH_DEFAULT_EFFORT) { AGY_ORCH_DEFAULT_EFFORT }
            else { entry.efforts.first().map_or(AGY_ORCH_DEFAULT_EFFORT, String::as_str) }
        });
        ensure!(entry.efforts.iter().any(|e| e == eff), "Unknown {role} effort {eff} for {base}. Valid levels: {}", entry.efforts.join(", "));
        let variant_id = format!("{base}-{eff}");
        let label = listed.and_then(|l| l.models.iter().find(|m| m.id == variant_id))
            .map(|m| m.label.trim()).filter(|l| !l.is_empty()).map(str::to_owned).unwrap_or(variant_id);
        Ok(label)
    };
    let mut orch = serde_json::Map::new();
    let model_low = model.trim().to_ascii_lowercase();
    if get("planner").is_some() || get("plannerEffort").is_some() {
        let base = get("planner")
            .or_else(|| default_planner_for.get(&model_low).map(String::as_str))
            .with_context(|| format!("Choose a Planner model for {model} before setting Planner effort"))?;
        orch.insert("planner".to_owned(), Value::String(resolve_role("planner", base, get("plannerEffort"), &planners)?));
    }
    if get("executor").is_some() || get("executorEffort").is_some() {
        let base = get("executor").unwrap_or(&default_executor);
        orch.insert("executor".to_owned(), Value::String(resolve_role("executor", base, get("executorEffort"), &executors)?));
    }
    Ok((!orch.is_empty()).then(|| json!({ "orchestrator": Value::Object(orch) })))
}

pub fn report(only: Option<&str>) -> Result<Value> {
    let all = kept()?;
    let rows: Vec<Value> = PROVIDERS.iter().filter(|&&p| only.is_none_or(|o| o == p)).map(|&p| {
        let listed = all.get(p).cloned().unwrap_or_default();
        let shown = choices(p, &listed);
        let efforts = efforts_from_choices(p, &shown);
        let names: BTreeMap<&str, String> = EVERY_EFFORT.iter().map(|&e| (e, effort_name(p, e))).collect();
        let perms: Vec<Value> = provider::permissions(p).iter().map(|(w, n, a)| json!({ "value": w, "label": n, "about": a })).collect();
        let mut row = json!({ "provider": p, "at": listed.at, "account": listed.account, "choices": shown, "models": listed.models,
            "efforts": efforts, "effort_names": names, "permissions": perms, "panel_takes_permission": provider::panel_takes_permission(p),
            "ultracode": provider::takes_ultracode(p, &efforts) });
        if p == "antigravity" { row["orchestrator"] = antigravity_orchestrator_options(&listed); }
        row
    }).collect();
    Ok(json!({ "providers": rows }))
}

pub fn choices(provider: &str, listed: &Listed) -> Vec<Value> {
    let models: Vec<&Model> = listed.models.iter().filter(|m| exact(provider, &m.id)).collect();
    let choice = |val: &str, m: &Model, efforts: &[String]| json!({
        "value": val, "id": m.id, "label": if m.label.is_empty() { label(provider, &m.id) } else { m.label.clone() },
        "efforts": efforts, "default_effort": m.default_effort, "ultracode": provider::takes_ultracode(provider, efforts),
        "default": m.default, "hidden": m.hidden,
    });
    match provider {
        "claude" => {
            let plain: Vec<String> = models.iter().map(|m| undated(&m.id).into_owned()).collect();
            let current: Vec<(&str, Option<&Model>)> = CLAUDE_FAMILIES.iter()
                .map(|&f| (f, newest(provider, f, &plain).and_then(|id| models.iter().copied().find(|m| undated(&m.id).as_ref() == id.as_str())))).collect();
            let mut out: Vec<Value> = current.iter().filter_map(|&(f, m)| {
                let m = m?; let id = undated(&m.id).into_owned();
                Some(choice(f, &Model { label: label(provider, &id), id, ..m.clone() }, &m.efforts))
            }).collect();
            out.extend(models.iter().filter(|m| !current.iter().any(|(_, k)| k.is_some_and(|k| k.id == m.id))).map(|m| choice(&m.id, m, &m.efforts)));
            out
        }
        "antigravity" => {
            let mut out: Vec<(String, String, Vec<String>)> = Vec::new();
            for m in models {
                let (effort, base) = (effort_in(&m.id), without_effort(&m.id).to_owned());
                let name = match (effort, m.label.rfind('(')) { (Some(_), Some(i)) if m.label.trim_end().ends_with(')') => m.label[..i].trim_end().to_owned(), _ => m.label.clone() };
                let i = out.iter().position(|(id, _, _)| *id == base).unwrap_or_else(|| { out.push((base, name, Vec::new())); out.len() - 1 });
                if let Some(e) = effort.filter(|e| !out[i].2.iter().any(|k| k == e)) { out[i].2.push(e.to_owned()); }
            }
            out.into_iter().map(|(id, name, mut efforts)| {
                efforts.sort_by_key(|e| EFFORTS.iter().position(|k| k == e));
                choice(&id, &Model { id: id.clone(), label: name, ..Model::default() }, &efforts)
            }).collect()
        }
        _ => models.iter().map(|m| choice(&m.id, m, &m.efforts)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Fields;
    use std::{ffi::OsString, path::Path, sync::MutexGuard};

    struct TestBoard { _lock: MutexGuard<'static, ()>, prev: Option<OsString>, _temp: tempfile::TempDir, home: std::path::PathBuf, db: Board }
    impl TestBoard {
        fn new() -> Self {
            let lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let (home, project) = (root.join("home"), root.join("repo"));
            fs::create_dir_all(&home).unwrap(); fs::create_dir_all(&project).unwrap();
            let prev = std::env::var_os("ENTOMATICA_HOME");
            std::env::set_var("ENTOMATICA_HOME", &home);
            Board::init(&project, 2).unwrap();
            Self { _lock: lock, prev, _temp: temp, home, db: Board::open(&project).unwrap() }
        }
        fn add_task(&mut self, provider: &str, model: &str) -> Task {
            let id = self.db.add(Some("Model check"), true, false, &Fields { provider: Some(provider.into()), model: Some(model.into()), ..Fields::default() }).unwrap();
            self.db.task(id).unwrap()
        }
        fn home(&self) -> &Path { &self.home }
    }
    impl Drop for TestBoard {
        fn drop(&mut self) { match &self.prev { Some(v) => std::env::set_var("ENTOMATICA_HOME", v), None => std::env::remove_var("ENTOMATICA_HOME") } }
    }
    fn write_models(home: &Path, payload: Value) { fs::write(home.join("models.json"), serde_json::to_vec(&payload).unwrap()).unwrap(); }

    #[test]
    fn names_and_efforts_are_the_providers_own() {
        let codex = read_codex(&[
            json!({ "model": "gpt-6.2-sol", "displayName": "GPT-6.2-Sol", "defaultReasoningEffort": "medium", "supportedReasoningEfforts": [{ "reasoningEffort": "medium" }, { "reasoningEffort": "ultra" }] }),
            json!({ "model": "gpt-6-luna", "supportedReasoningEfforts": [{ "reasoningEffort": "low" }] }),
        ]);
        assert_eq!((codex[0].label.as_str(), codex[0].default_effort.as_str(), codex[1].label.as_str()), ("GPT-6.2-Sol", "medium", "Luna 6"));
        assert_eq!(efforts_of("codex", &Listed { models: codex, ..Listed::default() }), ["low", "medium", "ultra"]);
        assert_eq!(efforts_of("grok", &Listed::default()), ["low", "medium", "high", "xhigh"]);
        assert_eq!(["claude", "codex", "grok", "antigravity"].map(|p| effort_name(p, "xhigh")), ["Extra high", "Extra High", "Extra High", "XHigh"]);
        for p in PROVIDERS { assert!(provider::permissions(p).iter().all(|(w, ..)| provider::PERMISSIONS.contains(w)), "{p}"); }
        let starts: std::collections::BTreeSet<_> = provider::permissions("codex").iter().map(|(w, ..)| provider::codex_limits(w)).collect();
        assert_eq!(starts.len(), provider::permissions("codex").len());
    }
    #[test]
    fn strict_mode_parses_pref_values() {
        let env = TestBoard::new();
        assert!(!strict_mode(&env.db));
        for v in ["1", "true", "TRUE", " True "] { env.db.set_pref(STRICT_MODELS_PREF, v).unwrap(); assert!(strict_mode(&env.db), "{v:?}"); }
        for v in ["", "0", "false", "no", "yes"] { env.db.set_pref(STRICT_MODELS_PREF, v).unwrap(); assert!(!strict_mode(&env.db), "{v:?}"); }
    }
    #[test]
    fn default_off_allows_unlisted_model_with_note() {
        let mut env = TestBoard::new();
        write_models(env.home(), json!({ "claude": { "at": 1, "account": "", "models": [{ "id": "claude-opus-5-5" }] } }));
        let t = env.add_task("claude", "claude-nonexistent-9-9");
        let (id, note) = started_checked(&env.db, &t, false).unwrap();
        let note = note.expect("unlisted note expected");
        assert!(id == "claude-nonexistent-9-9" && note.contains("did not list"), "{note}");
        let rec: Value = serde_json::from_str(&env.db.fact(t.id, "model").unwrap().unwrap()).unwrap();
        assert_eq!((rec["id"].as_str(), rec["note"].as_str()), (Some("claude-nonexistent-9-9"), Some(note.as_str())));
    }
    #[test]
    fn strict_on_refuses_unlisted_model_unless_allowed() {
        let mut env = TestBoard::new();
        write_models(env.home(), json!({ "claude": { "at": 1, "account": "", "models": [{ "id": "claude-opus-5-5" }] } }));
        env.db.set_pref(STRICT_MODELS_PREF, "true").unwrap();
        let t = env.add_task("claude", "claude-nonexistent-9-9");
        let err = started_checked(&env.db, &t, false).unwrap_err().to_string();
        assert!(err.contains("--allow-unlisted") && err.contains("entomatica models sync") && env.db.fact(t.id, "model").unwrap().is_none(), "{err}");
        let (id, note) = started_checked(&env.db, &t, true).unwrap();
        assert!(id == "claude-nonexistent-9-9" && note.is_some() && env.db.fact(t.id, "model").unwrap().is_some());
    }
    #[test]
    fn strict_on_allows_listed_model_and_empty_or_missing_cache() {
        let mut env = TestBoard::new();
        env.db.set_pref(STRICT_MODELS_PREF, "1").unwrap();
        let t_missing = env.add_task("claude", "claude-anything-1-0");
        assert_eq!(started_checked(&env.db, &t_missing, false).unwrap(), ("claude-anything-1-0".into(), None));
        write_models(env.home(), json!({ "claude": { "at": 1, "account": "", "models": [] } }));
        assert_eq!(started_checked(&env.db, &t_missing, false).unwrap(), ("claude-anything-1-0".into(), None));
        write_models(env.home(), json!({ "claude": { "at": 1, "account": "", "models": [{ "id": "claude-opus-5-5" }] }, "grok": { "at": 1, "account": "", "models": [{ "id": "grok-4-latest" }] } }));
        for (p, m, exp) in [("claude", "claude-opus-5-5", "claude-opus-5-5"), ("claude", "opus", "claude-opus-5-5"), ("claude", "", "")] {
            let t = env.add_task(p, m); assert_eq!(started_checked(&env.db, &t, false).unwrap(), (exp.into(), None));
        }
        let t_alias = env.add_task("grok", "grok-4-latest");
        let (alias_id, alias_note) = started_checked(&env.db, &t_alias, false).unwrap();
        assert!(alias_id == "grok-4-latest" && alias_note.is_some());
    }
    #[test]
    fn claude_bracket_suffix_and_codex_display_name_and_record_many() {
        let _env = TestBoard::new();
        assert!(exact("claude", "claude-opus-5-6[1m]") && label("claude", "claude-opus-5-6[1m]") == "Opus 5.6 [1m]" && undated("claude-opus-5-5-20261001[1m]") == "claude-opus-5-5[1m]");
        let claude = read_claude(&json!([
            { "value": "default", "displayName": "Default", "resolvedModel": "claude-opus-5-6[1m]", "supportedEffortLevels": ["high", "max"] },
            { "value": "sonnet", "displayName": "Sonnet 5.6", "resolvedModel": "claude-sonnet-5-6", "supportedEffortLevels": ["low", "medium", "high"] },
        ]));
        assert_eq!((claude.len(), claude[0].id.as_str(), claude[1].id.as_str(), claude[1].default), (2, "claude-sonnet-5-6", "claude-opus-5-6[1m]", true));
        let codex = read_codex(&[json!({ "model": "gpt-6.2-sol", "displayName": "GPT-6.2 Sol", "isDefault": true }), json!({ "model": "gpt-6.1-sol", "hidden": true })]);
        assert_eq!((codex[0].label.as_str(), codex[1].label.as_str()), ("GPT-6.2 Sol", "Sol 6.1"));
        record_many(vec![("claude".into(), String::new(), claude), ("codex".into(), String::new(), codex), ("grok".into(), String::new(), Vec::new())], 1234).unwrap();
        let all = kept().unwrap();
        assert_eq!((all["claude"].models.len(), all["codex"].models.len(), all.contains_key("grok")), (2, 2, false));
    }
    #[test]
    fn a_family_name_picks_the_long_context_only_when_it_is_asked_for() {
        let models = ["claude-opus-5-6", "claude-opus-5-6[1m]", "claude-opus-5-5"].map(|id| Model { id: id.into(), ..Model::default() }).to_vec();
        let listed = Listed { models, ..Listed::default() };
        assert_eq!(["opus", "opus[1m]"].map(|name| resolve("claude", name, Some(&listed)).0), ["claude-opus-5-6", "claude-opus-5-6[1m]"]);
        // Listed only with it, that is the one there is.
        let only = Listed { models: vec![Model { id: "claude-opus-5-6[1m]".into(), ..Model::default() }], ..Listed::default() };
        assert_eq!(resolve("claude", "opus", Some(&only)).0, "claude-opus-5-6[1m]");
    }

    #[test]
    fn antigravity_orchestrator_catalog_and_settings_use_listed_models_and_efforts() {
        let listed = Listed {
            at: 1, account: String::new(),
            models: read_agy(
                "gemini-4-neon-low\tGemini Neon (Low)\n\
                 gemini-4-neon-medium\tGemini Neon (Medium)\n\
                 gemini-4-neon-high\tGemini Neon (High)\n\
                 gemini-4-neon-xhigh\tGemini Neon (XHigh)\n\
                 gemini-4-carbon-high\tGemini Carbon (High)\n\
                 gemini-helium-medium\tGemini Helium (Medium)\n\
                 gemini-helium-high\tGemini Helium (High)\n\
                 gemini-helium-xhigh\tGemini Helium (XHigh)\n\
                 gemini-4-hydrogen-high\tGemini Hydrogen (High)\n\
                 gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n\
                 gemini-pro-orchestrator\tOrchestrator (Carbon)\n",
            ),
        };
        assert!(is_antigravity_orchestrator("gemini-pro-orchestrator-neon"));
        assert!(is_antigravity_orchestrator("gemini-pro-orchestrator"));
        assert!(!is_antigravity_orchestrator("gemini-4-neon"));
        let opts = antigravity_orchestrator_options(&listed);
        assert_eq!(opts["defaultExecutor"], "gemini-helium");
        assert_eq!(opts["defaultPlannerFor"]["gemini-pro-orchestrator-neon"], "gemini-4-neon");
        assert_eq!(opts["defaultPlannerFor"]["gemini-pro-orchestrator"], "gemini-4-carbon");
        assert_eq!(opts["executors"][0]["efforts"], json!(["medium", "high", "xhigh"]));
        let settings = antigravity_orchestrator_settings(
            "gemini-pro-orchestrator-neon",
            &json!({ "plannerEffort": "xhigh", "executorEffort": "medium" }),
            Some(&listed),
        ).unwrap().unwrap();
        assert_eq!(settings, json!({ "orchestrator": { "planner": "Gemini Neon (XHigh)", "executor": "Gemini Helium (Medium)" } }));
        let err = antigravity_orchestrator_settings(
            "gemini-pro-orchestrator",
            &json!({ "plannerEffort": "xhigh" }),
            Some(&listed),
        ).unwrap_err().to_string();
        assert!(err.contains("Unknown planner effort xhigh"), "{err}");
    }

    #[test]
    fn strict_models_refuses_unlisted_versioned_codex_grok_and_antigravity_models() {
        let mut env = TestBoard::new();
        write_models(env.home(), json!({
            "codex": { "at": 1, "account": "", "models": [{ "id": "gpt-6.2-sol" }] },
            "grok": { "at": 1, "account": "", "models": [{ "id": "grok-4" }] },
            "antigravity": { "at": 1, "account": "", "models": [{ "id": "gemini-4-neon-high" }] }
        }));
        env.db.set_pref(STRICT_MODELS_PREF, "1").unwrap();
        for (provider, model) in [
            ("codex", "gpt-99.9-sol"),
            ("grok", "grok-3"),
            ("antigravity", "gemini-2.0-pro"),
            ("antigravity", "gemini-4-neon-low"),
        ] {
            let t = env.add_task(provider, model);
            assert!(started_checked(&env.db, &t, false).is_err(), "{provider} {model} should be refused under strict_models");
        }
        // Unversioned family aliases and listed models still resolve cleanly.
        for (provider, model, expected) in [
            ("codex", "sol", "gpt-6.2-sol"),
            ("codex", "gpt-6.2-sol", "gpt-6.2-sol"),
            ("grok", "grok-4", "grok-4"),
            ("antigravity", "neon", "gemini-4-neon"),
            ("antigravity", "gemini-4-neon", "gemini-4-neon"),
        ] {
            let t = env.add_task(provider, model);
            assert_eq!(started_checked(&env.db, &t, false).unwrap(), (expected.into(), None), "{provider} {model}");
        }
    }
}
