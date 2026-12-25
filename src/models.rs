//! Which models each provider's own program says it has, and what a model's name means. A list
//! is asked for only when the user says so (`models sync`), from the provider's own program:
//! `grok models`, `agy models`, Codex's app-server, and Claude Code's control request, which
//! sends no prompt and calls no model. The lists are kept in the command's own folder.
//!
//! Adapted from `src/models.ts`, `src/model-sync.ts`,
//! `src/claude-models.ts`, `claudeControlSession` in `src/usage.ts`, and the model parts of
//! `src/acp.ts` and `src/codex.ts`, in r-spring/entomatical `development/entomatica` at 1a7e7f0
//! (GNU GPL version 3, by its LICENSE file). What is kept: how each program is asked and how its
//! answer is read, how a name splits into a family and a version, that versions compare as
//! numbers, which id a short name runs, and the labels. What differs:
//!
//! - The names are read without a pattern library.
//! - Nothing is asked on a timer, and a session cannot ask. The VS Code sidebar asks when a form
//!   shows a provider whose list is missing or a day old, and says so there.
//! - One list is kept for a provider, not one for each sign-in.
//! - A model that is not on the kept list is passed on with a note. The original refused to
//!   start, and a list read wrongly would then stop every start. The four readers were compared
//!   with what the real programs answer on 2026-12-24.
//! - Asked with no account named, a program answers with the environment as it is, as a task
//!   with no account runs. The original always took Claude's keys and folder out of it.
//! - With no list kept, a name goes to the provider as it was typed. The original had Claude's
//!   four ids built in.
//! - Codex's models have the names Codex shows, and Grok's names and efforts come from the list
//!   Grok's program keeps in its own folder, since `grok models` prints neither.
//! - A report says each provider's permissions and efforts too, in that provider's own names.
use crate::board::{Board, Task};
use crate::home;
use crate::program;
use crate::provider::{self, PROVIDERS};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const CLAUDE_FAMILIES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
// Every effort a provider has been seen to list, least first.
const EVERY_EFFORT: [&str; 9] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];
const WAIT: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
pub struct Model {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    /// The effort the provider starts this model at, when it says.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default_effort: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

/// What one provider's program listed, and when.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Listed {
    pub at: i64,
    /// The sign-in that was asked. Empty for the provider's own.
    #[serde(default)]
    pub account: String,
    pub models: Vec<Model>,
}

type Kept = BTreeMap<String, Listed>;

fn file() -> Result<std::path::PathBuf> {
    Ok(home::dir()?.join("models.json"))
}

/// The lists kept from the last time each provider was asked.
pub fn kept() -> Result<Kept> {
    let file = file()?;
    if !file.exists() {
        return Ok(Kept::new());
    }
    Ok(serde_json::from_slice(&fs::read(&file)?).unwrap_or_default())
}

fn keep(all: &Kept) -> Result<()> {
    let file = file()?;
    fs::create_dir_all(home::dir()?)?;
    let fresh = file.with_extension(format!("{}.json.new", std::process::id()));
    fs::write(&fresh, serde_json::to_string_pretty(all)?)?;
    if let Err(error) = fs::rename(&fresh, &file) {
        let _ = fs::remove_file(&fresh);
        return Err(error.into());
    }
    Ok(())
}

/// Save models learned during an existing provider handshake (such as Claude's `initialize` or
/// Codex's `app-server` during `account sync`) without starting any extra provider call.
pub fn record_many(entries: Vec<(String, String, Vec<Model>)>, now: i64) -> Result<()> {
    let non_empty: Vec<_> = entries.into_iter().filter(|(_, _, m)| !m.is_empty()).collect();
    if non_empty.is_empty() {
        return Ok(());
    }
    let mut all = kept()?;
    for (provider, account, models) in non_empty {
        all.insert(provider, Listed { at: now, account, models });
    }
    keep(&all)
}

// "5-5" or "6.2" as numbers.
fn numbers(text: &str, between: char) -> Option<Vec<u64>> {
    let parts: Vec<&str> = text.split(between).collect();
    parts
        .iter()
        .map(|part| (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok()).flatten())
        .collect()
}

fn letters(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_lowercase())
}

fn effort_in(id: &str) -> Option<&'static str> {
    EFFORTS.into_iter().find(|effort| id.strip_suffix(effort).is_some_and(|rest| rest.ends_with('-')))
}

fn without_effort(id: &str) -> &str {
    match effort_in(id) {
        Some(effort) => &id[..id.len() - effort.len() - 1],
        None => id,
    }
}

/// The family (its short name) and the version of a model's id or short name on a provider.
pub fn parse(provider: &str, name: &str) -> Option<(String, Vec<u64>)> {
    let s = name.trim().to_ascii_lowercase();
    let family_version = |rest: &str, between: char| -> Option<(String, Vec<u64>)> {
        // `opus-5-5`: letters, then numbers.
        let (family, version) = rest.split_once('-')?;
        letters(family).then_some(())?;
        Some((family.to_owned(), numbers(version, between)?))
    };
    let version_family = |rest: &str| -> Option<(String, Vec<u64>)> {
        // `6.2-sol`: numbers, then letters.
        let (version, family) = rest.split_once('-')?;
        letters(family).then_some(())?;
        Some((family.to_owned(), numbers(version, '.')?))
    };
    match provider {
        "claude" => {
            let bare = s.strip_prefix("claude-").unwrap_or(&s);
            // Strip optional context-window suffix like `[1m]` when identifying family and version.
            let bare = match bare.split_once('[') {
                Some((head, tail)) if tail.ends_with(']') && tail.len() > 1 => head,
                _ => bare,
            };
            if CLAUDE_FAMILIES.contains(&bare) {
                return Some((bare.to_owned(), Vec::new()));
            }
            let (family, version) = family_version(bare, '-')?;
            (CLAUDE_FAMILIES.contains(&family.as_str()) || s.starts_with("claude-")).then_some((family, version))
        }
        "codex" => match s.strip_prefix("gpt-") {
            Some(rest) => version_family(rest),
            None => (letters(&s) && s != "gpt").then(|| (s.clone(), Vec::new())),
        },
        "grok" => match s.strip_prefix("grok-") {
            Some(rest) => {
                // `4.7`, `4.7-build`, `4.7-build-fast`.
                let (version, more) = rest.split_once('-').map_or((rest, None), |(v, more)| (v, Some(more)));
                let version = numbers(version, '.')?;
                let family = match more {
                    None => "grok".to_owned(),
                    Some(more) => {
                        let family = more.split('-').next().unwrap_or_default();
                        letters(family).then_some(())?;
                        family.to_owned()
                    }
                };
                Some((family, version))
            }
            None => letters(&s).then(|| (s.clone(), Vec::new())),
        },
        "antigravity" => {
            let base = without_effort(&s);
            if let Some(rest) = base.strip_prefix("claude-") {
                let (family, version) = family_version(rest, '-')?;
                return CLAUDE_FAMILIES.contains(&family.as_str()).then_some((family, version));
            }
            if let Some(rest) = base.strip_prefix("gemini-") {
                return version_family(rest);
            }
            if let Some(size) = base.strip_prefix("gpt-oss-").and_then(|rest| rest.strip_suffix('b')) {
                return Some(("gpt-oss".to_owned(), numbers(size, '.')?));
            }
            (letters(base) || base == "gpt-oss").then(|| (base.to_owned(), Vec::new()))
        }
        _ => None,
    }
}

// Versions compare as numbers, part by part: 6.1 is newer than 6, which is newer than 5.6.
fn newer(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
    for at in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(at).map_or(-1, |n| *n as i128), b.get(at).map_or(-1, |n| *n as i128));
        if x != y {
            return x.cmp(&y);
        }
    }
    std::cmp::Ordering::Equal
}

/// Whether a name is one model's own id, and not a name the provider itself decides the meaning
/// of, such as `default` or `grok-4-latest`.
pub fn exact(provider: &str, id: &str) -> bool {
    let s = id.trim().to_ascii_lowercase();
    let moving = matches!(s.as_str(), "" | "default" | "auto" | "latest" | "best" | "recommended" | "preview")
        || s.ends_with("-latest")
        || s.ends_with("-preview");
    if moving {
        return false;
    }
    match (provider, parse(provider, &s)) {
        ("claude", parsed) => parsed.is_some_and(|(_, version)| !version.is_empty()) && s.starts_with("claude-"),
        (_, Some((_, version))) => !version.is_empty(),
        (_, None) => s.contains('-') || s.bytes().any(|b| b.is_ascii_digit()),
    }
}

/// The newest of the offered ids in a family. Of two with one version, the one with no effort in
/// its name wins, then the one at high.
fn newest(provider: &str, family: &str, offered: &[String]) -> Option<String> {
    let rank = |id: &str| match effort_in(id) {
        Some("low") => 0,
        Some("medium") => 1,
        Some("xhigh") => 2,
        Some("max") => 3,
        Some(_) => 4,
        None => 5,
    };
    offered
        .iter()
        .filter_map(|id| {
            let (found, version) = parse(provider, id)?;
            (found == family && !version.is_empty() && exact(provider, id)).then_some((id, version))
        })
        .max_by(|a, b| newer(&a.1, &b.1).then(rank(a.0).cmp(&rank(b.0))))
        .map(|(id, _)| id.clone())
}

/// The newest model the provider last listed, and does not hide, whose id has this word in it:
/// what a helper call runs by default. None when it listed none.
pub fn newest_with(provider: &str, word: &str) -> Result<Option<String>> {
    let kept = kept()?;
    let ids: Vec<String> = kept
        .get(provider)
        .map(|listed| {
            listed
                .models
                .iter()
                .filter(|m| !m.hidden && m.id.to_ascii_lowercase().contains(word))
                .map(|m| m.id.clone())
                .collect()
        })
        .unwrap_or_default();
    Ok(newest(provider, word, &ids).or_else(|| ids.first().cloned()))
}

fn family_label(family: &str) -> String {
    if family == "gpt-oss" {
        return "GPT-OSS".to_owned();
    }
    let mut letters = family.chars();
    match letters.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + letters.as_str(),
        None => String::new(),
    }
}

/// "Fable 5.2", "Sol 6.2": a versioned id's name and version, for a menu. Any other name as it is.
pub fn label(provider: &str, id: &str) -> String {
    match parse(provider, id) {
        Some((family, version)) if !version.is_empty() => {
            // A date at the end of an id is not part of the version.
            let shown: Vec<String> = version.iter().filter(|n| **n < 10_000_000).map(u64::to_string).collect();
            let suffix = if provider == "claude" {
                id.split_once('[')
                    .filter(|(_, tail)| tail.ends_with(']') && tail.len() > 1)
                    .map(|(_, tail)| format!(" [{}]", &tail[..tail.len() - 1]))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            format!("{} {}{}", family_label(&family), shown.join("."), suffix)
        }
        _ => id.to_owned(),
    }
}

// An id without the date some end with: `claude-opus-5-5-20261001`.
fn undated(id: &str) -> &str {
    match id.rsplit_once('-') {
        Some((rest, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => id,
    }
}

/// The board preference that refuses unlisted models when a provider has a cached model list.
pub const STRICT_MODELS_PREF: &str = "ui.strict_models";

/// Whether strict model checking is enabled (`ui.strict_models` is `"1"` or ASCII case-insensitive `"true"`).
pub fn strict_mode(db: &Board) -> bool {
    db.pref(STRICT_MODELS_PREF).ok().flatten().is_some_and(|v| {
        let trimmed = v.trim();
        trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
    })
}

/// The id a task's model runs as, and a note when the provider did not list it.
///
/// With no list kept for the provider the name goes as it is. A short name (`opus`, `sol`) runs
/// the newest listed id of its family. An id that is listed runs as it is.
pub fn resolve(provider: &str, name: &str, listed: Option<&Listed>) -> (String, Option<String>) {
    let (id, note, _) = resolve_checked(provider, name, listed);
    (id, note)
}

// Same as `resolve`, plus whether the model was absent from a non-empty cached list.
fn resolve_checked(provider: &str, name: &str, listed: Option<&Listed>) -> (String, Option<String>, bool) {
    let name = name.trim();
    let Some(listed) = listed.filter(|listed| !listed.models.is_empty() && !name.is_empty()) else {
        return (name.to_owned(), None, false);
    };
    let low = name.to_ascii_lowercase();
    // Antigravity is given its effort apart from its model, and lists an id for each effort. A
    // name with no effort in it means the model, at whatever effort the task asks for.
    let wanted = effort_in(&low).filter(|_| provider == "antigravity");
    let whole = provider != "antigravity" || wanted.is_some();
    let (mut every, mut offered): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for model in &listed.models {
        let id = if whole { model.id.clone() } else { without_effort(&model.id).to_owned() };
        if !every.contains(&id) {
            every.push(id.clone());
        }
        if !model.hidden && !offered.contains(&id) {
            offered.push(id);
        }
    }
    // An id the provider lists runs as it is, one it hides included.
    if every.contains(&low) && exact(provider, &low) {
        return (low, None, false);
    }
    let found = match (provider, parse(provider, &low)) {
        ("claude", Some((family, version))) => {
            if version.is_empty() {
                // The id without the date some are listed with, as the original hands it over.
                let plain: Vec<String> = offered.iter().map(|id| undated(id).to_owned()).collect();
                newest(provider, &family, &plain)
            } else {
                // `opus-5-5` is `claude-opus-5-5`.
                let full = if low.starts_with("claude-") { low.clone() } else { format!("claude-{low}") };
                offered.iter().find(|id| undated(id) == undated(&full)).cloned()
            }
        }
        (_, Some((family, _))) => {
            let among: Vec<String> = match wanted {
                Some(effort) => offered.iter().filter(|id| effort_in(id) == Some(effort)).cloned().collect(),
                None => offered.clone(),
            };
            newest(provider, &family, &among)
        }
        (_, None) => None,
    };
    match found {
        Some(id) => (id, None, false),
        None if every.contains(&low) => (
            name.to_owned(),
            Some(format!(
                "{name} is a name {provider} decides the meaning of itself, not one model's own id. It is passed on as it is. See  entomatica models --provider {provider}"
            )),
            false,
        ),
        None => (
            name.to_owned(),
            Some(format!(
                "{provider} did not list the model {name} when it was last asked. It is passed on as it is. See  entomatica models --provider {provider}"
            )),
            true,
        ),
    }
}

fn record_started(db: &Board, task: &Task, id: &str, note: Option<&str>) -> Result<()> {
    let mut ran = json!({ "name": task.model, "id": id, "attempt": task.attempt });
    if let Some(note) = note {
        ran["note"] = json!(note);
    }
    db.set_fact(task.id, "model", &ran.to_string())
}

/// Returns the id a task's model starts as (and a note when unlisted), refusing an unlisted model
/// when `ui.strict_models` is enabled, `allow_unlisted` is `false`, `task.model` is non-empty,
/// and the provider has a non-empty cached model list.
pub fn started_checked(db: &Board, task: &Task, allow_unlisted: bool) -> Result<(String, Option<String>)> {
    if task.model.is_empty() {
        return Ok((String::new(), None));
    }
    let kept = kept()?;
    let (id, note, unlisted) = resolve_checked(&task.provider, &task.model, kept.get(&task.provider));
    if unlisted && strict_mode(db) && !allow_unlisted {
        bail!(
            "Model '{}' is not listed for {} (strict model checking is enabled via {}). \
             Run `entomatica models sync` to refresh the model list, or allow it for this task with `entomatica edit {} --allow-unlisted`.",
            task.model.trim(),
            task.provider,
            STRICT_MODELS_PREF,
            task.id
        );
    }
    record_started(db, task, &id, note.as_deref())?;
    Ok((id, note))
}

/// `id<TAB>name`, a line a model.
pub fn read_agy(text: &str) -> Vec<Model> {
    text.lines()
        .filter_map(|line| {
            let (id, name) = line.split_once('\t')?;
            let (id, name) = (id.trim(), name.trim());
            let plain = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
            (plain && !name.is_empty() && !name.contains('\t')).then(|| Model { id: id.to_owned(), label: name.to_owned(), ..Model::default() })
        })
        .collect()
}

/// `* grok-4.7 (default)` or `- grok-4.6`, a line a model, and perhaps `Default model: ID`.
pub fn read_grok(text: &str) -> Vec<Model> {
    let mut models: Vec<Model> = Vec::new();
    let mut named = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(id) = line.strip_prefix("Default model:") {
            named = Some(id.trim().to_owned());
            continue;
        }
        let Some(rest) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) else {
            continue;
        };
        let rest = rest.trim_start();
        let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || "_.-".contains(*c)).collect();
        let after = &rest[id.len()..];
        if id.is_empty() || !(after.is_empty() || after.starts_with(char::is_whitespace)) {
            continue;
        }
        models.push(Model {
            label: label("grok", &id),
            default: after.to_ascii_lowercase().contains("(default)"),
            id,
            ..Model::default()
        });
    }
    if !models.iter().any(|m| m.default) {
        if let Some(model) = named.and_then(|id| models.iter_mut().find(|m| m.id == id)) {
            model.default = true;
        }
    }
    models
}

/// Give Grok's models the names and the efforts in the list its program keeps
/// (`models_cache.json`, in its own folder). A model that is not in it stays as it is.
pub fn detail_grok(models: &mut [Model], cache: &Value) {
    for model in models {
        let info = &cache["models"][&model.id]["info"];
        if let Some(name) = info["name"].as_str().map(str::trim).filter(|name| !name.is_empty()) {
            model.label = name.to_owned();
        }
        let levels = info["reasoning_efforts"].as_array().map(Vec::as_slice).unwrap_or_default();
        model.efforts = levels.iter().filter_map(|e| e["value"].as_str()).filter(|e| !e.is_empty()).map(str::to_owned).collect();
        in_order(&mut model.efforts);
        model.default_effort = levels
            .iter()
            .find(|e| e["default"] == true)
            .and_then(|e| e["value"].as_str())
            .unwrap_or_default()
            .to_owned();
    }
}

// Grok's own folder, as the sign-in asked has it.
fn grok_cache(account: &str) -> Option<Value> {
    let named = provider::sign_in_env("grok", account).ok()?.0.into_iter().find(|(name, _)| name == "GROK_HOME").map(|(_, dir)| dir.into());
    let own = || std::env::var_os("GROK_HOME").filter(|dir| !dir.is_empty() && account.is_empty()).map(std::path::PathBuf::from);
    let folder = named.or_else(own).or_else(|| Some(home::user().ok()?.join(".grok")))?;
    serde_json::from_slice(&fs::read(folder.join("models_cache.json")).ok()?).ok()
}

// Least effort first. One that is not known here goes last.
fn in_order(efforts: &mut [String]) {
    efforts.sort_by_key(|effort| EVERY_EFFORT.iter().position(|known| known == effort).unwrap_or(EVERY_EFFORT.len()));
}

/// A provider's own name for an effort.
pub fn effort_name(provider: &str, effort: &str) -> String {
    match (provider, effort) {
        ("claude", "xhigh") => "Extra high".to_owned(),
        ("antigravity", "xhigh") => "XHigh".to_owned(),
        (_, "xhigh") => "Extra High".to_owned(),
        _ => family_label(effort),
    }
}

/// The efforts to offer when no model is named: every one the provider's models were listed with,
/// or, with no such list, what its program takes.
fn efforts_of(provider: &str, listed: &Listed) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for choice in choices(provider, listed) {
        for effort in choice["efforts"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !all.iter().any(|known| known == effort) {
                all.push(effort.to_owned());
            }
        }
    }
    if all.is_empty() {
        let known: &[&str] = match provider {
            "codex" => &["low", "medium", "high", "xhigh", "max", "ultra"],
            "grok" => &["low", "medium", "high", "xhigh"],
            "antigravity" => &["none", "low", "medium", "high", "xhigh", "max"],
            _ => &EFFORTS,
        };
        all = known.iter().map(|effort| (*effort).to_owned()).collect();
    }
    in_order(&mut all);
    all
}

/// The `models` of Claude Code's answer to `initialize`: each row's `resolvedModel`, or else its
/// `value`, when that is one model's own id.
pub fn read_claude(rows: &Value) -> Vec<Model> {
    let rows: Vec<&Value> = rows.as_array().map(|rows| rows.iter().filter(|row| row.is_object()).collect()).unwrap_or_default();
    let mut models: Vec<Model> = Vec::new();
    // The row named `default` comes last, so that a model has the name of its own row.
    let ordered = rows.iter().filter(|r| r["value"] != "default").chain(rows.iter().filter(|r| r["value"] == "default"));
    for row in ordered {
        let id = row["resolvedModel"].as_str().or_else(|| row["value"].as_str()).unwrap_or_default().trim().to_ascii_lowercase();
        if !exact("claude", &id) {
            continue;
        }
        if let Some(known) = models.iter_mut().find(|m| m.id == id) {
            // The row named `default` says which of the others the program starts on.
            known.default |= row["value"] == "default";
            continue;
        }
        let shown = row["displayName"].as_str().map(str::trim).filter(|name| !name.is_empty() && row["value"] != "default");
        models.push(Model {
            label: shown.map_or_else(|| label("claude", &id), str::to_owned),
            efforts: row["supportedEffortLevels"]
                .as_array()
                .map(|levels| levels.iter().filter_map(Value::as_str).filter(|l| !l.is_empty()).map(str::to_owned).collect())
                .unwrap_or_default(),
            default: row["value"] == "default",
            id,
            ..Model::default()
        });
    }
    models
}

/// The rows of Codex's `model/list`. The ones it hides come last.
pub fn read_codex(rows: &[Value]) -> Vec<Model> {
    let mut models: Vec<Model> = rows
        .iter()
        .filter_map(|row| {
            let id = row["model"].as_str()?.to_owned();
            let shown = row["displayName"].as_str().map(str::trim).filter(|name| !name.is_empty());
            Some(Model {
                label: shown.map_or_else(|| label("codex", &id), str::to_owned),
                default_effort: row["defaultReasoningEffort"].as_str().unwrap_or_default().to_owned(),
                efforts: row["supportedReasoningEfforts"]
                    .as_array()
                    .map(|all| {
                        all.iter()
                            .filter_map(|e| e.as_str().or_else(|| e["reasoningEffort"].as_str()))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                default: row["isDefault"] == true,
                hidden: row["hidden"] == true,
                id,
            })
        })
        .collect();
    models.sort_by_key(|m| m.hidden);
    models
}

/// A provider's program, spoken to a line at a time, and ended when this is dropped. It is
/// started in the user's own folder, as the sign-in named, and told nothing but what is said to
/// it here: no prompt goes with it.
pub(crate) struct Talk {
    child: Child,
    to: Option<ChildStdin>,
    from: Receiver<String>,
    until: Instant,
}

impl Talk {
    pub(crate) fn start(provider: &str, args: &[&str], account: &str) -> Result<Self> {
        Self::start_for(provider, args, account, WAIT)
    }

    /// The same, with its own limit on how long the whole exchange may take.
    pub(crate) fn start_for(provider: &str, args: &[&str], account: &str, wait: Duration) -> Result<Self> {
        let found = provider::located(provider)?;
        let words: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let (shown, args) = program::line(&found, &words)?;
        let mut command = Command::new(shown);
        program::windowless(&mut command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Asked from the user's own folder, so that no project's settings or hooks take part.
        command.current_dir(home::user()?);
        // As the sign-in named, and not as a task's session, whatever session it was asked from.
        provider::as_sign_in(&mut command, provider, account)?;
        let mut child = command.spawn().with_context(|| format!("Could not start {}", found.display()))?;
        let out = child.stdout.take().context("No output from the program")?;
        let (send, from) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self { to: child.stdin.take(), child, from, until: Instant::now() + wait })
    }

    pub(crate) fn say(&mut self, message: &Value) -> Result<()> {
        let to = self.to.as_mut().context("The program is not listening")?;
        writeln!(to, "{message}").and_then(|()| to.flush()).context("The program could not be given the request")
    }

    // The next line that is the JSON the caller is waiting for.
    pub(crate) fn hear(&mut self, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            let left = self.until.saturating_duration_since(Instant::now());
            let line = match self.from.recv_timeout(left) {
                Ok(line) => line,
                Err(mpsc::RecvTimeoutError::Timeout) => bail!("it did not answer in time"),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("it closed before answering"),
            };
            if let Some(message) = serde_json::from_str::<Value>(&line).ok().filter(&wanted) {
                return Ok(message);
            }
        }
    }

    /// Ask by number and wait for the answer with that number, as Codex's app-server and an
    /// agent on the Agent Client Protocol are spoken to. The second wants JSON-RPC's own field.
    pub(crate) fn request(&mut self, id: u64, method: &str, params: Value, versioned: bool) -> Result<Value> {
        let mut message = json!({ "id": id, "method": method, "params": params });
        if versioned {
            message["jsonrpc"] = json!("2.0");
        }
        self.say(&message)?;
        let answer = self.hear(|m| m["id"] == id && (m.get("result").is_some() || m.get("error").is_some()))?;
        if let Some(error) = answer.get("error").filter(|error| !error.is_null()) {
            bail!("it answered {method} with: {}", error["message"].as_str().unwrap_or("an error"));
        }
        Ok(answer["result"].clone())
    }

    // Everything the program prints before it ends by itself.
    pub(crate) fn all(mut self) -> Result<String> {
        self.to = None;
        let mut text = String::new();
        loop {
            let left = self.until.saturating_duration_since(Instant::now());
            match self.from.recv_timeout(left) {
                Ok(line) => {
                    text.push_str(&line);
                    text.push('\n');
                }
                Err(mpsc::RecvTimeoutError::Timeout) => bail!("it did not answer in time"),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let status = self.child.wait()?;
        ensure!(status.success() || !text.trim().is_empty(), "it ended with {status}");
        Ok(text)
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        // With nothing more to read, a program that was listening ends by itself.
        self.to = None;
        if matches!(self.child.try_wait(), Ok(None)) {
            // On Windows a program started through a batch file is a child of the command
            // interpreter, and ending that alone would leave it running.
            #[cfg(windows)]
            if let Ok(taskkill) = program::find(std::ffi::OsStr::new("taskkill")) {
                let _ = program::windowless(&mut Command::new(taskkill))
                    .args(["/PID", &self.child.id().to_string(), "/T", "/F"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// Ask a provider's own program which models it has. No prompt is sent and no model is called.
pub fn ask(provider: &str, account: &str) -> Result<Vec<Model>> {
    let models = match provider {
        "grok" => {
            let mut models = read_grok(&Talk::start(provider, &["models"], account)?.all()?);
            if let Some(cache) = grok_cache(account) {
                detail_grok(&mut models, &cache);
            }
            models
        }
        "antigravity" => read_agy(&Talk::start(provider, &["models"], account)?.all()?),
        "claude" => {
            let mut talk = Talk::start(
                provider,
                &["--print", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--safe-mode", "--no-session-persistence"],
                account,
            )?;
            talk.say(&json!({ "type": "control_request", "request_id": "initialize", "request": { "subtype": "initialize" } }))?;
            let answer = talk.hear(|m| m["type"] == "control_response" && m["response"]["request_id"] == "initialize")?;
            ensure!(answer["response"]["subtype"] == "success", "it refused the request for its models");
            read_claude(&answer["response"]["response"]["models"])
        }
        "codex" => {
            let mut talk = Talk::start(provider, &["app-server"], account)?;
            let mut next = 0;
            let mut request = |talk: &mut Talk, method: &str, params: Value| -> Result<Value> {
                next += 1;
                let id = next;
                talk.say(&json!({ "id": id, "method": method, "params": params }))?;
                let answer = talk.hear(|m| m["id"] == id && (m.get("result").is_some() || m.get("error").is_some()))?;
                if let Some(error) = answer.get("error") {
                    bail!("it answered {method} with: {}", error["message"].as_str().unwrap_or("an error"));
                }
                Ok(answer["result"].clone())
            };
            request(&mut talk, "initialize", json!({ "clientInfo": { "name": "entomatica", "version": env!("CARGO_PKG_VERSION") }, "capabilities": {} }))?;
            talk.say(&json!({ "method": "initialized" }))?;
            let account = request(&mut talk, "account/read", json!({}))?;
            ensure!(!account["account"].is_null(), "it is signed out");
            let mut rows: Vec<Value> = Vec::new();
            let mut cursor: Option<String> = None;
            // A list comes a page at a time. A hundred pages is far more than any list has.
            for _ in 0..100 {
                let params = match &cursor {
                    Some(cursor) => json!({ "cursor": cursor }),
                    None => json!({}),
                };
                let page = request(&mut talk, "model/list", params)?;
                rows.extend(page["data"].as_array().cloned().unwrap_or_default());
                match page["nextCursor"].as_str().filter(|c| !c.is_empty() && cursor.as_deref() != Some(*c)) {
                    Some(more) => cursor = Some(more.to_owned()),
                    None => break,
                }
            }
            read_codex(&rows)
        }
        other => bail!("Unknown provider {other}. Use one of: {}", PROVIDERS.join(", ")),
    };
    ensure!(!models.is_empty(), "it listed no models");
    Ok(models)
}

/// Ask the providers named, keep what each lists, and say how each went. A provider that could
/// not be asked keeps the list it had.
pub fn sync(providers: &[&str], account: &str, now: i64) -> Result<Vec<(String, Result<usize, String>)>> {
    let mut went = Vec::new();
    for provider in providers {
        match ask(provider, account) {
            Ok(models) => {
                went.push(((*provider).to_owned(), Ok(models.len())));
                // Read again now: another provider may have been listed while this one was asked.
                let mut all = kept()?;
                all.insert((*provider).to_owned(), Listed { at: now, account: account.to_owned(), models });
                keep(&all)?;
            }
            Err(error) => went.push(((*provider).to_owned(), Err(format!("{error:#}")))),
        }
    }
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
        "gemini-4-neon" => "Gemini Neon",
        "gemini-4-carbon" => "Gemini Carbon",
        "gemini-4-argon" => "Gemini Argon",
        "gemini-helium" => "Gemini Helium",
        "gemini-4-hydrogen" => "Gemini Hydrogen",
        "claude-opus-5-5" => "Claude Opus 5.5",
        "claude-sonnet-5-5" => "Claude Sonnet 5.5",
        _ => "",
    }
}

fn agy_fallback_efforts(id: &str) -> Vec<String> {
    let list: &[&str] = match id {
        "gemini-4-neon" | "gemini-helium" | "gemini-4-hydrogen" => &["low", "medium", "high", "xhigh"],
        _ => &["low", "medium", "high"],
    };
    list.iter().map(|e| (*e).to_owned()).collect()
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
    let Some(obj) = raw.as_object() else {
        bail!("Antigravity Orchestrator settings must be a JSON object");
    };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        ensure!(
            matches!(k.as_str(), "planner" | "plannerEffort" | "executor" | "executorEffort"),
            "Unknown Antigravity Orchestrator setting {k}"
        );
        if v.is_null() {
            continue;
        }
        let Some(s) = v.as_str() else {
            bail!("Antigravity Orchestrator setting {k} must be a string");
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            continue;
        }
        ensure!(
            trimmed.len() <= 200 && !trimmed.chars().any(char::is_control),
            "Invalid Antigravity Orchestrator setting {k}"
        );
        let value = if matches!(k.as_str(), "plannerEffort" | "executorEffort") {
            let low = trimmed.to_ascii_lowercase();
            ensure!(
                EFFORTS.contains(&low.as_str()),
                "Unknown Antigravity Orchestrator effort {trimmed}. Use one of: {}",
                EFFORTS.join(", ")
            );
            low
        } else {
            trimmed.to_owned()
        };
        out.insert(k.clone(), Value::String(value));
    }
    Ok((!out.is_empty()).then_some(Value::Object(out)))
}

struct AgyOrchEntry {
    id: String,
    label: String,
    efforts: Vec<String>,
}

fn agy_orchestrator_catalog(listed: Option<&Listed>) -> (Vec<AgyOrchEntry>, Vec<AgyOrchEntry>, BTreeMap<String, String>, String) {
    let grouped: Vec<AgyOrchEntry> = listed
        .map(|l| choices("antigravity", l))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| {
            let id = c["value"].as_str()?.to_owned();
            let label = c["label"].as_str().unwrap_or(&id).to_owned();
            let efforts: Vec<String> = c["efforts"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            (!efforts.is_empty()).then_some(AgyOrchEntry { id, label, efforts })
        })
        .collect();
    let pick = |ids: &[&str]| -> Vec<AgyOrchEntry> {
        if grouped.is_empty() {
            return ids
                .iter()
                .map(|id| AgyOrchEntry {
                    id: (*id).to_owned(),
                    label: {
                        let fb = agy_fallback_label(id);
                        if fb.is_empty() { (*id).to_owned() } else { fb.to_owned() }
                    },
                    efforts: agy_fallback_efforts(id),
                })
                .collect();
        }
        ids.iter()
            .filter_map(|id| {
                grouped.iter().find(|g| g.id == *id).map(|g| AgyOrchEntry {
                    id: g.id.clone(),
                    label: g.label.clone(),
                    efforts: g.efforts.clone(),
                })
            })
            .collect()
    };
    let has_argon = grouped.iter().any(|g| g.id == "gemini-4-argon");
    let mut planner_ids: Vec<&str> = AGY_ORCH_PLANNERS.to_vec();
    if has_argon {
        planner_ids.push("gemini-4-argon");
    }
    let planners = pick(&planner_ids);
    let executors = pick(&AGY_ORCH_EXECUTORS);
    let mut default_planner_for = BTreeMap::new();
    for orch in [
        "gemini-pro-orchestrator-neon",
        "gemini-pro-orchestrator",
        "gemini-pro-orchestrator-argon",
    ] {
        if let Some(def) = agy_orchestrator_default_planner(orch, has_argon) {
            if planners.iter().any(|p| p.id == def) {
                default_planner_for.insert(orch.to_owned(), def.to_owned());
            }
        }
    }
    let default_executor = executors
        .iter()
        .find(|e| e.id == "gemini-helium")
        .or_else(|| executors.iter().find(|e| e.id == "gemini-4-hydrogen"))
        .or_else(|| executors.first())
        .map(|e| e.id.clone())
        .unwrap_or_else(|| "gemini-helium".to_owned());
    (planners, executors, default_planner_for, default_executor)
}

/// Planner and executor model/effort choices offered for Antigravity Orchestrator models.
pub fn antigravity_orchestrator_options(listed: &Listed) -> Value {
    let (planners, executors, default_planner_for, default_executor) = agy_orchestrator_catalog(Some(listed));
    let pack = |list: Vec<AgyOrchEntry>| -> Vec<Value> {
        list.into_iter()
            .map(|e| json!({ "id": e.id, "label": e.label, "efforts": e.efforts }))
            .collect()
    };
    json!({
        "planners": pack(planners),
        "executors": pack(executors),
        "defaultPlannerFor": default_planner_for,
        "defaultExecutor": default_executor,
    })
}

/// The `--settings` JSON object (`{"orchestrator":{"planner":...,"executor":...}}`) for `agy`
/// when an Antigravity Orchestrator task sets custom Planner/Executor models or efforts.
pub fn antigravity_orchestrator_settings(model: &str, cfg: &Value, listed: Option<&Listed>) -> Result<Option<Value>> {
    let Some(norm) = normalize_agy_orchestrator(cfg)? else {
        return Ok(None);
    };
    ensure!(
        is_antigravity_orchestrator(model),
        "Orchestrator planner/executor settings apply only to Antigravity Orchestrator models"
    );
    let (planners, executors, default_planner_for, default_executor) = agy_orchestrator_catalog(listed);
    let get = |key: &str| norm.get(key).and_then(Value::as_str);
    let resolve_role = |role: &str, base: &str, effort: Option<&str>, list: &[AgyOrchEntry]| -> Result<String> {
        let Some(entry) = list.iter().find(|e| e.id == base) else {
            let valid: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();
            bail!("Unknown Orchestrator {role} {base}. Valid {role}s: {}", if valid.is_empty() { "none".to_owned() } else { valid.join(", ") });
        };
        let eff = effort.unwrap_or_else(|| {
            if entry.efforts.iter().any(|e| e == AGY_ORCH_DEFAULT_EFFORT) {
                AGY_ORCH_DEFAULT_EFFORT
            } else {
                entry.efforts.first().map(String::as_str).unwrap_or(AGY_ORCH_DEFAULT_EFFORT)
            }
        });
        ensure!(
            entry.efforts.iter().any(|e| e == eff),
            "Unknown {role} effort {eff} for {base}. Valid levels: {}",
            entry.efforts.join(", ")
        );
        let variant_id = format!("{base}-{eff}");
        let label = listed
            .and_then(|l| l.models.iter().find(|m| m.id == variant_id))
            .map(|m| m.label.trim())
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .unwrap_or(variant_id);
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

/// What each provider listed when it was last asked, with what a menu offers for it.
pub fn report(only: Option<&str>) -> Result<Value> {
    let all = kept()?;
    let rows: Vec<Value> = PROVIDERS
        .iter()
        .filter(|provider| only.is_none_or(|only| only == **provider))
        .map(|provider| {
            let listed = all.get(*provider).cloned().unwrap_or_default();
            let efforts = efforts_of(provider, &listed);
            let names: BTreeMap<&str, String> = EVERY_EFFORT.iter().map(|effort| (*effort, effort_name(provider, effort))).collect();
            let permissions: Vec<Value> = provider::permissions(provider)
                .iter()
                .map(|(word, name, about)| json!({ "value": word, "label": name, "about": about }))
                .collect();
            let mut row = json!({
                "provider": provider,
                "at": listed.at,
                "account": listed.account,
                "choices": choices(provider, &listed),
                "models": listed.models,
                "efforts": efforts,
                "effort_names": names,
                "permissions": permissions,
                "panel_takes_permission": provider::panel_takes_permission(provider),
                "ultracode": provider::takes_ultracode(provider, &efforts),
            });
            if *provider == "antigravity" {
                row["orchestrator"] = antigravity_orchestrator_options(&listed);
            }
            row
        })
        .collect();
    Ok(json!({ "providers": rows }))
}

/// What a client's model menu offers for a provider: each choice with the id it runs, its name
/// and version, the efforts it takes, and whether a session on it can run with Ultracode.
pub fn choices(provider: &str, listed: &Listed) -> Vec<Value> {
    let listed = Listed {
        models: listed.models.iter().filter(|m| exact(provider, &m.id)).cloned().collect(),
        ..listed.clone()
    };
    let listed = &listed;
    let offered: Vec<String> = listed.models.iter().map(|m| m.id.clone()).collect();
    let choice = |value: &str, model: &Model, efforts: &[String]| {
        json!({
            "value": value,
            "id": model.id,
            "label": if model.label.is_empty() { label(provider, &model.id) } else { model.label.clone() },
            "efforts": efforts,
            "default_effort": model.default_effort,
            "ultracode": provider::takes_ultracode(provider, efforts),
            "default": model.default,
            "hidden": model.hidden,
        })
    };
    match provider {
        // The four short names, each with the newest id it runs, then everything else listed.
        "claude" => {
            let plain: Vec<String> = offered.iter().map(|id| undated(id).to_owned()).collect();
            let current: Vec<(&str, Option<&Model>)> = CLAUDE_FAMILIES
                .iter()
                .map(|family| {
                    let id = newest(provider, family, &plain);
                    (*family, id.and_then(|id| listed.models.iter().find(|m| undated(&m.id) == id)))
                })
                .collect();
            let mut out: Vec<Value> = current
                .iter()
                .filter_map(|(family, model)| {
                    let model = (*model)?;
                    let id = undated(&model.id).to_owned();
                    let named = Model { label: label(provider, &id), id, ..model.clone() };
                    Some(choice(family, &named, &model.efforts))
                })
                .collect();
            out.extend(
                listed
                    .models
                    .iter()
                    .filter(|m| !current.iter().any(|(_, known)| known.is_some_and(|known| known.id == m.id)))
                    .map(|m| choice(&m.id, m, &m.efforts)),
            );
            out
        }
        // One choice for a model, with the efforts its ids end in.
        "antigravity" => {
            let mut out: Vec<(String, String, Vec<String>)> = Vec::new();
            for model in &listed.models {
                let effort = effort_in(&model.id);
                let base = without_effort(&model.id).to_owned();
                let name = match (effort, model.label.rfind('(')) {
                    (Some(_), Some(at)) if model.label.trim_end().ends_with(')') => model.label[..at].trim_end().to_owned(),
                    _ => model.label.clone(),
                };
                let at = match out.iter().position(|(id, _, _)| *id == base) {
                    Some(at) => at,
                    None => {
                        out.push((base, name, Vec::new()));
                        out.len() - 1
                    }
                };
                if let Some(effort) = effort.filter(|e| !out[at].2.iter().any(|known| known == e)) {
                    out[at].2.push(effort.to_owned());
                }
            }
            out.into_iter()
                .map(|(id, name, mut efforts)| {
                    efforts.sort_by_key(|effort| EFFORTS.iter().position(|known| known == effort));
                    choice(&id, &Model { id: id.clone(), label: name, ..Model::default() }, &efforts)
                })
                .collect()
        }
        _ => listed.models.iter().map(|m| choice(&m.id, m, &m.efforts)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Fields;
    use std::ffi::OsString;
    use std::path::Path;
    use std::sync::MutexGuard;

    struct TestBoard {
        _lock: MutexGuard<'static, ()>,
        previous_home: Option<OsString>,
        _temp: tempfile::TempDir,
        home: std::path::PathBuf,
        db: Board,
    }

    impl TestBoard {
        fn new() -> Self {
            let lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let home = root.join("home");
            let project = root.join("repo");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&project).unwrap();
            let previous_home = std::env::var_os("ENTOMATICA_HOME");
            std::env::set_var("ENTOMATICA_HOME", &home);
            Board::init(&project, 2).unwrap();
            let db = Board::open(&project).unwrap();
            Self {
                _lock: lock,
                previous_home,
                _temp: temp,
                home,
                db,
            }
        }

        fn add_task(&mut self, provider: &str, model: &str) -> Task {
            let id = self
                .db
                .add(
                    Some("Model check"),
                    true,
                    false,
                    &Fields {
                        provider: Some(provider.to_owned()),
                        model: Some(model.to_owned()),
                        ..Fields::default()
                    },
                )
                .unwrap();
            self.db.task(id).unwrap()
        }

        fn home(&self) -> &Path {
            &self.home
        }
    }

    impl Drop for TestBoard {
        fn drop(&mut self) {
            match &self.previous_home {
                Some(value) => std::env::set_var("ENTOMATICA_HOME", value),
                None => std::env::remove_var("ENTOMATICA_HOME"),
            }
        }
    }

    fn write_models(home: &Path, payload: Value) {
        fs::write(home.join("models.json"), serde_json::to_vec(&payload).unwrap()).unwrap();
    }

    #[test]
    fn names_and_efforts_are_the_providers_own() {
        let codex = read_codex(&[
            json!({ "model": "gpt-6.2-sol", "displayName": "GPT-6.2-Sol", "defaultReasoningEffort": "medium",
                "supportedReasoningEfforts": [{ "reasoningEffort": "medium" }, { "reasoningEffort": "ultra" }] }),
            json!({ "model": "gpt-6-luna", "supportedReasoningEfforts": [{ "reasoningEffort": "low" }] }),
        ]);
        assert_eq!((codex[0].label.as_str(), codex[0].default_effort.as_str()), ("GPT-6.2-Sol", "medium"));
        assert_eq!(codex[1].label, "Luna 6");
        // With no model named, every effort its models take is offered, least first. With no list,
        // what its program takes is.
        let listed = Listed { models: codex, ..Listed::default() };
        assert_eq!(efforts_of("codex", &listed), ["low", "medium", "ultra"]);
        assert_eq!(efforts_of("grok", &Listed::default()), ["low", "medium", "high", "xhigh"]);
        assert_eq!(["claude", "codex", "grok", "antigravity"].map(|p| effort_name(p, "xhigh")), ["Extra high", "Extra High", "Extra High", "XHigh"]);
        // Every permission offered is one the board takes, and no two start Codex alike.
        for provider in PROVIDERS {
            assert!(provider::permissions(provider).iter().all(|(word, ..)| provider::PERMISSIONS.contains(word)), "{provider}");
        }
        let starts: std::collections::BTreeSet<_> = provider::permissions("codex").iter().map(|(word, ..)| provider::codex_limits(word)).collect();
        assert_eq!(starts.len(), provider::permissions("codex").len());
    }

    #[test]
    fn strict_mode_parses_pref_values() {
        let env = TestBoard::new();
        assert!(!strict_mode(&env.db));

        for truthy in ["1", "true", "TRUE", " True "] {
            env.db.set_pref(STRICT_MODELS_PREF, truthy).unwrap();
            assert!(strict_mode(&env.db), "expected true for {truthy:?}");
        }
        for falsy in ["", "0", "false", "no", "yes"] {
            env.db.set_pref(STRICT_MODELS_PREF, falsy).unwrap();
            assert!(!strict_mode(&env.db), "expected false for {falsy:?}");
        }
    }

    #[test]
    fn default_off_allows_unlisted_model_with_note() {
        let mut env = TestBoard::new();
        write_models(
            env.home(),
            json!({
                "claude": {
                    "at": 1,
                    "account": "",
                    "models": [{ "id": "claude-opus-5-5" }]
                }
            }),
        );
        let t = env.add_task("claude", "claude-nonexistent-9-9");

        let (id, note) = started_checked(&env.db, &t, false).unwrap();
        assert_eq!(id, "claude-nonexistent-9-9");
        let note = note.expect("unlisted note expected");
        assert!(note.contains("did not list"), "{note}");
        let recorded: Value = serde_json::from_str(&env.db.fact(t.id, "model").unwrap().unwrap()).unwrap();
        assert_eq!(recorded["id"], "claude-nonexistent-9-9");
        assert_eq!(recorded["note"], note);
    }

    #[test]
    fn strict_on_refuses_unlisted_model_unless_allowed() {
        let mut env = TestBoard::new();
        write_models(
            env.home(),
            json!({
                "claude": {
                    "at": 1,
                    "account": "",
                    "models": [{ "id": "claude-opus-5-5" }]
                }
            }),
        );
        env.db.set_pref(STRICT_MODELS_PREF, "true").unwrap();
        let t = env.add_task("claude", "claude-nonexistent-9-9");

        let err = started_checked(&env.db, &t, false).unwrap_err().to_string();
        assert!(err.contains("--allow-unlisted"), "{err}");
        assert!(err.contains("entomatica models sync"), "{err}");
        assert!(env.db.fact(t.id, "model").unwrap().is_none());

        let (id, note) = started_checked(&env.db, &t, true).unwrap();
        assert_eq!(id, "claude-nonexistent-9-9");
        assert!(note.is_some());
        assert!(env.db.fact(t.id, "model").unwrap().is_some());
    }

    #[test]
    fn strict_on_allows_listed_model_and_empty_or_missing_cache() {
        let mut env = TestBoard::new();
        env.db.set_pref(STRICT_MODELS_PREF, "1").unwrap();

        // Missing cache file.
        let t_missing = env.add_task("claude", "claude-anything-1-0");
        assert_eq!(
            started_checked(&env.db, &t_missing, false).unwrap(),
            ("claude-anything-1-0".to_owned(), None)
        );

        // Empty cached list for provider.
        write_models(
            env.home(),
            json!({
                "claude": { "at": 1, "account": "", "models": [] }
            }),
        );
        assert_eq!(
            started_checked(&env.db, &t_missing, false).unwrap(),
            ("claude-anything-1-0".to_owned(), None)
        );

        // Non-empty cache with listed model (exact and family short name) and listed moving alias.
        write_models(
            env.home(),
            json!({
                "claude": {
                    "at": 1,
                    "account": "",
                    "models": [{ "id": "claude-opus-5-5" }]
                },
                "grok": {
                    "at": 1,
                    "account": "",
                    "models": [{ "id": "grok-4-latest" }]
                }
            }),
        );
        let t_exact = env.add_task("claude", "claude-opus-5-5");
        assert_eq!(
            started_checked(&env.db, &t_exact, false).unwrap(),
            ("claude-opus-5-5".to_owned(), None)
        );
        let t_family = env.add_task("claude", "opus");
        assert_eq!(
            started_checked(&env.db, &t_family, false).unwrap(),
            ("claude-opus-5-5".to_owned(), None)
        );
        let t_alias = env.add_task("grok", "grok-4-latest");
        let (alias_id, alias_note) = started_checked(&env.db, &t_alias, false).unwrap();
        assert_eq!(alias_id, "grok-4-latest");
        assert!(alias_note.is_some());

        // Empty model name always passes.
        let t_empty = env.add_task("claude", "");
        assert_eq!(
            started_checked(&env.db, &t_empty, false).unwrap(),
            (String::new(), None)
        );
    }

    #[test]
    fn claude_bracket_suffix_and_codex_display_name_and_record_many() {
        let _env = TestBoard::new();
        assert!(exact("claude", "claude-opus-5-6[1m]"));
        assert_eq!(label("claude", "claude-opus-5-6[1m]"), "Opus 5.6 [1m]");

        let claude = read_claude(&json!([
            { "value": "default", "displayName": "Default", "resolvedModel": "claude-opus-5-6[1m]", "supportedEffortLevels": ["high", "max"] },
            { "value": "sonnet", "displayName": "Sonnet 5.6", "resolvedModel": "claude-sonnet-5-6", "supportedEffortLevels": ["low", "medium", "high"] },
        ]));
        assert_eq!(claude.len(), 2);
        assert_eq!(claude[0].id, "claude-sonnet-5-6");
        assert_eq!(claude[1].id, "claude-opus-5-6[1m]");
        assert!(claude[1].default);

        let codex = read_codex(&[
            json!({ "model": "gpt-6.2-sol", "displayName": "GPT-6.2 Sol", "isDefault": true }),
            json!({ "model": "gpt-6.1-sol", "hidden": true }),
        ]);
        assert_eq!(codex[0].label, "GPT-6.2 Sol");
        assert_eq!(codex[1].label, "Sol 6.1");

        record_many(
            vec![
                ("claude".to_owned(), String::new(), claude),
                ("codex".to_owned(), String::new(), codex),
                ("grok".to_owned(), String::new(), Vec::new()),
            ],
            1234,
        )
        .unwrap();
        let all = kept().unwrap();
        assert_eq!(all["claude"].models.len(), 2);
        assert_eq!(all["codex"].models.len(), 2);
        assert!(!all.contains_key("grok"));
    }

    #[test]
    fn antigravity_orchestrator_catalog_and_settings_use_listed_models_and_efforts() {
        let listed = Listed {
            at: 1,
            account: String::new(),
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
        assert_eq!(
            opts["executors"][0]["efforts"],
            json!(["medium", "high", "xhigh"])
        );

        let settings = antigravity_orchestrator_settings(
            "gemini-pro-orchestrator-neon",
            &json!({ "plannerEffort": "xhigh", "executorEffort": "medium" }),
            Some(&listed),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            settings,
            json!({ "orchestrator": { "planner": "Gemini Neon (XHigh)", "executor": "Gemini Helium (Medium)" } })
        );

        let err = antigravity_orchestrator_settings(
            "gemini-pro-orchestrator",
            &json!({ "plannerEffort": "xhigh" }),
            Some(&listed),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Unknown planner effort xhigh"), "{err}");
    }
}
