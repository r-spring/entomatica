//! Usage-limit stops per sign-in, shared across boards.
//!
//! Inspired by `src/limits.ts` (r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL
//! version 3); none of its code is used here. Keeps one JSON file per sign-in (`dir` hashed via
//! FNV-1a), advises unless `ui.limits.strict` is on, and distinguishes billing failures.

use crate::{home::{self, spelled}, provider, util::{fsx, hash, path, time}};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{env, fs, io, path::{Path, PathBuf}};

pub mod rules;

const KEPT: u64 = 7 * 24 * 60 * 60;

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
    (time::now_u64().saturating_sub(stop.at) <= KEPT).then_some(stop)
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
    Value::Array(home::accounts().unwrap_or_default().iter().map(|account| {
        let mut row = serde_json::to_value(account).unwrap_or_default();
        let dir = if account.name.is_empty() { here(&account.provider) } else { spelled(&account.dir) };
        if let Some(stop) = standing_at(&account.provider, &dir) {
            row["limit"] = json!({ "text": stop.text, "at": stop.at });
        }
        row
    }).collect())
}

pub fn rows() -> Value {
    let accounts = home::accounts().unwrap_or_default();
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
