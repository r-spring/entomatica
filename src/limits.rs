//! Where a session stopped at a usage limit, kept for each sign-in so that every board sees it.
//!
//! The original app keeps one limits record per provider login and refuses a limited account or
//! model (`src/limits.ts`, r-spring/entomatical `development/entomatica` at
//! 1a7e7f0, GNU GPL version 3). None of its code is used here. What is carried over is one record
//! per sign-in. What differs:
//!
//! - A stop is pointed out where a sign-in is picked. Nothing is refused, moved to another
//!   sign-in or started again.
//! - A note is what a session's own hook reported when its turn stopped, in the provider's
//!   words, with no reset time worked out. It goes when a turn on that sign-in next ends as
//!   usual, when the user forgets it, or after a week. What a sign-in's program says of its
//!   allowances when it is asked is kept apart, in `usage.rs`.
//! - A sign-in is the folder the provider's program keeps it in: the one the provider's own
//!   variable named where the session ran, or else its default. A default folder that a variable
//!   names outright is counted apart from the same folder unnamed, and a session that answers on
//!   a key from the environment is counted under its folder.
//! - Refusing a task on a sign-in at a limit is the user's choice, off unless the board's
//!   `ui.limits.strict` is on (`refusal`). A program that would not start because the account
//!   cannot be billed is told apart from a limit (`billing_at_start`). The rules themselves are
//!   in `limits/rules.rs`.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    home::{self, spelled},
    provider,
};

pub mod rules;

/// How long a stop is pointed out when no turn on that sign-in has ended since.
const KEPT: u64 = 7 * 24 * 60 * 60;

/// A turn that stopped at a usage limit.
#[derive(Serialize, Deserialize, Clone)]
pub struct Stop {
    pub provider: String,
    /// The sign-in's folder, in one spelling. Empty for the provider's default.
    #[serde(default)]
    pub dir: String,
    /// What the task's line said: the limit, and when it resets if the provider said.
    pub text: String,
    pub at: u64,
    #[serde(default)]
    pub task: u32,
    #[serde(default)]
    pub project: String,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Where the notes are kept: one small file for each sign-in.
pub fn folder() -> Result<PathBuf> {
    Ok(home::dir()?.join("limits"))
}

// A provider's name becomes part of a file's name, so only the four known ones are taken.
fn known(provider: &str) -> bool {
    provider::PROVIDERS.contains(&provider)
}

/// The name of the small file one sign-in has in a folder of such files. A folder's name is too
/// long for a file's, so it is numbered (FNV-1a, 64 bits); the folder itself is kept inside the
/// file and compared when it is read.
pub fn file_name(provider: &str, dir: &str) -> String {
    if dir.is_empty() {
        return format!("{provider}-default.json");
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in dir.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{provider}-{hash:016x}.json")
}

// Each sign-in has a small file of its own, so two sessions' hooks write the same file only when
// they are on the same sign-in.
fn file(provider: &str, dir: &str) -> Result<PathBuf> {
    Ok(folder()?.join(file_name(provider, dir)))
}

/// The folder of the sign-in this process itself would use: what a hook inside a session sees,
/// and what a task with no account gets when it is started from here.
pub fn here(provider: &str) -> String {
    match provider::sign_in(provider).0 {
        "" => String::new(),
        variable => env::var(variable).map(|dir| spelled(&dir)).unwrap_or_default(),
    }
}

/// The folder of the sign-in a task with this account would run on, started from here.
pub fn of(provider: &str, account: &str) -> Result<String> {
    if account.is_empty() {
        return Ok(here(provider));
    }
    Ok(spelled(&home::account(account, provider)?.dir))
}

/// Keep a stop for the sign-in this process runs on. A session's hook calls this, and a hook
/// must never fail its provider, so a note that cannot be written is not written.
pub fn note(provider: &str, text: &str, task: u32, project: &Path) {
    if !known(provider) {
        return;
    }
    let dir = here(provider);
    let _ = (|| -> Result<()> {
        let file = file(provider, &dir)?;
        fs::create_dir_all(folder()?)?;
        let stop = Stop {
            provider: provider.to_owned(),
            dir: dir.clone(),
            text: text.chars().filter(|c| !c.is_control()).collect(),
            at: now(),
            task,
            project: project.to_string_lossy().replace('\\', "/"),
        };
        // Written under a name of its own, so that another hook never reads half of this one.
        let fresh = file.with_extension(format!("{}.new", std::process::id()));
        fs::write(&fresh, serde_json::to_string(&stop)?)?;
        if fs::rename(&fresh, &file).is_err() {
            let _ = fs::remove_file(&fresh);
        }
        Ok(())
    })();
}

/// A turn on this process's sign-in ended as usual, so it is not at a limit now. Nothing is read.
pub fn ended(provider: &str) {
    if !known(provider) {
        return;
    }
    if let Ok(file) = file(provider, &here(provider)) {
        let _ = fs::remove_file(file);
    }
}

fn read(file: &Path) -> Option<Stop> {
    let stop: Stop = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    (now().saturating_sub(stop.at) <= KEPT).then_some(stop)
}

/// The stop standing against the sign-in a task with this account would run on, started from here.
pub fn standing(provider: &str, account: &str) -> Option<Stop> {
    standing_at(provider, &of(provider, account).ok()?)
}

/// The stop standing against the sign-in kept in this folder, in one spelling.
pub fn standing_at(provider: &str, dir: &str) -> Option<Stop> {
    if !known(provider) {
        return None;
    }
    read(&file(provider, dir).ok()?).filter(|stop| stop.dir == dir && stop.provider == provider)
}

/// Every stop still standing, the newest first.
pub fn all() -> Vec<Stop> {
    let Ok(folder) = folder() else {
        return Vec::new();
    };
    let mut all: Vec<Stop> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ending| ending == "json"))
        .filter_map(|path| read(&path))
        .collect();
    all.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.provider.cmp(&b.provider)));
    all
}

/// Forget the stop kept for the sign-in a task with this account would run on. Says whether
/// there was one.
pub fn forget(provider: &str, account: &str) -> Result<bool> {
    anyhow::ensure!(known(provider), "Unknown provider {provider}");
    match fs::remove_file(file(provider, &of(provider, account)?)?) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The accounts as they are kept, each with the stop its sign-in was last seen at, if any.
pub fn accounts() -> Value {
    let rows = home::accounts()
        .unwrap_or_default()
        .iter()
        .map(|account| {
            let mut row = serde_json::to_value(account).unwrap_or_default();
            if let Some(stop) = standing(&account.provider, &account.name) {
                row["limit"] = json!({ "text": stop.text, "at": stop.at });
            }
            row
        })
        .collect();
    Value::Array(rows)
}

/// Every stop still standing, as a client reads it: which of the user's accounts its sign-in
/// goes by, and whether a task with no account, started from here, would run on it.
pub fn rows() -> Value {
    let accounts = home::accounts().unwrap_or_default();
    let rows = all()
        .iter()
        .map(|stop| {
            let names: Vec<&str> = accounts
                .iter()
                .filter(|a| a.provider == stop.provider && spelled(&a.dir) == stop.dir)
                .map(|a| a.name.as_str())
                .collect();
            json!({
                "provider": stop.provider,
                "dir": stop.dir,
                "accounts": names,
                "default": here(&stop.provider) == stop.dir,
                "text": stop.text,
                "at": stop.at,
                "task": stop.task,
                "project": stop.project,
            })
        })
        .collect();
    Value::Array(rows)
}


/// Whether what a program printed when it would not start says the account cannot be billed:
/// HTTP 402, a failed payment, a subscription past due, credit used up. Returns the task's line.
/// A program that exited as usual is not read, so words in an ordinary answer are not taken for
/// this. The words are the ones a session's hook reads (`hooks::billing`).
pub fn billing_at_start(output: &[u8], exit: Option<i32>) -> Option<String> {
    if exit == Some(0) {
        return None;
    }
    crate::hooks::billing(&rules::plain_output(output)).map(|said| format!("Did not start: a billing or subscription problem: {said}"))
}

/// Why task `id` is not started on the sign-in this account runs on, when the user turned
/// strict limits on and did not say to start it anyway. Nothing is read when they are off.
pub fn refusal(id: u32, provider: &str, account: &str, strict: bool, anyway: bool) -> Option<String> {
    if !strict || anyway {
        return None;
    }
    let stop = standing(provider, account)?;
    rules::strict_refusal(id, strict, anyway, Some((&stop.text, stop.at)), now())
}
