//! A task's work reaches the project's branch while the task goes on: what is loose in its folder
//! is committed on its branch, the project's branch is merged into it there, and the project
//! folder is moved up to it by a fast-forward. Every few turns by itself, for a task the user
//! turned that on for, or when the user says.
//!
//! Adapted from `src/deliver.ts` (`deliver`, `deliveryDue`) and the F108
//! section of `docs/parity/FEATURES.md`, in r-spring/entomatical
//! `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE file). What is kept: the
//! three steps and their order; a new file that looks like a secret left uncommitted and named;
//! the index put back when a step fails before the commit exists; "(turn N)" in the commit
//! message; a fast-forward that never replaces an ignored file; a refusal, by name, when the main
//! folder has uncommitted changes to files the task changed; and a count of turns that starts
//! again with each claim, whatever the delivery then does. What differs:
//!
//! - Off unless the user turned it on, and never by itself for a task that was on the board
//!   before that, or for a subtask, unless the user opts it in.
//! - The engine decides when one is due and claims it in one transaction, so that two windows
//!   deliver once. It is held back while a turn is under way or a sub-agent is open.
//! - Git never runs inside a board transaction.
//! - A session never delivers: the user does, or the user's editor in the user's name.
//! - The steps are Finish's own (`finish.rs`), shared with it.
use crate::board::{Asked, Board, Claimed};
use crate::finish::{self, Bringing, Merged};
use crate::session::{attached, plain};
use anyhow::{bail, Result};
use serde_json::json;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

// What a delivery did before it ended, kept with a refusal as well.
#[derive(Default)]
struct Progress {
    committed: usize,
    skipped: Vec<String>,
}

// The three steps. None when the project's branch had all of the task's work already.
fn bring(project: &Path, id: u32, title: &str, turns: u32, progress: &mut Progress) -> Result<Option<(String, usize)>> {
    let branch = format!("entomatica/{id}");
    let worktree = attached(project, id, &branch)?;
    let onto = finish::ready(project, id, &branch)?;
    let committed = finish::commit_loose(&worktree, Bringing::Delivery, |files| {
        finish::message(title, files, turns)
    })?;
    progress.committed = committed.files.len();
    progress.skipped = committed.skipped;
    if progress.committed == 0 && finish::contains(project, &onto, &branch) {
        return Ok(None);
    }
    match finish::merge(&worktree, &onto, &onto, &branch)? {
        Merged::Already | Merged::Merged => {}
        Merged::Clash(clash, said) => {
            let clash = if clash.is_empty() { String::new() } else { format!(": {clash}") };
            bail!(
                "{onto} and {branch} changed the same places{clash}. Nothing was delivered. Merge {onto} into {branch} in {} (the task's own session can do it), and the next delivery brings it in. The task's folder is as it was\n{said}",
                plain(&worktree).display()
            );
        }
        Merged::UnrelatedHistories(said) => {
            bail!(
                "{onto} and {branch} have unrelated Git histories (no shared base commit). Nothing was delivered. Reconcile {branch} with {onto} in {}, then try again\n{said}",
                plain(&worktree).display()
            );
        }
        Merged::Failed(said) => {
            bail!(
                "Git could not merge {onto} into {branch} in {}. Nothing was delivered\n{said}",
                plain(&worktree).display()
            );
        }
    }
    finish::forward(project, &onto, &branch, Bringing::Delivery).map(Some)
}

/// Bring a task's work into the project's branch now, or with `Asked::Due` only when a delivery
/// is due. Returns the exit code: 0 when the work was delivered, was not due, or was all there
/// already. A refusal is an error, and is kept for the task.
pub fn deliver(db: &mut Board, id: u32, asked: Asked) -> Result<u8> {
    let title = db.task(id)?.title;
    let turns = match db.claim_delivery(id, asked)? {
        Claimed::NotDue(why) => {
            println!("Task #{id} is not due for delivery: {why}.");
            return Ok(0);
        }
        Claimed::Go { turns } => turns,
    };
    // The claim's transaction has ended. Git runs with none open: a commit runs git's hooks,
    // which can take a while, and a session's hook must never wait for them.
    let project = db.project.clone();
    let mut progress = Progress::default();
    let brought = bring(&project, id, &title, turns, &mut progress);
    let left_out = (!progress.skipped.is_empty()).then(|| {
        format!(
            "Left uncommitted in the task's folder, as they look like they hold secrets: {}",
            progress.skipped.join(", ")
        )
    });
    let (sha, files) = match &brought {
        Ok(None) => {
            println!("Nothing to deliver for task #{id}: the project's branch has all of its work.");
            if let Some(left_out) = &left_out {
                println!("{left_out}");
            }
            return Ok(0);
        }
        Ok(Some((sha, files))) => (Some(sha.clone()), *files),
        Err(_) => (None, 0),
    };
    let text = match (&brought, &sha) {
        (Ok(_), Some(sha)) => format!(
            "In the main folder at {sha}: {files} file{}",
            if files == 1 { "" } else { "s" }
        ),
        (Err(error), _) => {
            let said = format!("{error:#}");
            let first = said.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("it stopped");
            format!("Not delivered: {first}")
        }
        _ => String::new(),
    };
    let record = json!({
        "at": now(),
        "ok": brought.is_ok(),
        "sha": sha,
        "files": files,
        "committed": progress.committed,
        "skipped": progress.skipped,
        "text": text,
    });
    let kept = db.delivered(id, &record);
    match brought {
        Ok(_) => {
            println!("Delivered task #{id}. {text}.");
            if progress.committed > 0 {
                println!(
                    "Committed {} file{} on entomatica/{id} first.",
                    progress.committed,
                    if progress.committed == 1 { "" } else { "s" }
                );
            }
            if let Some(left_out) = &left_out {
                println!("{left_out}");
            }
            kept?;
            Ok(0)
        }
        Err(error) => {
            if let Some(left_out) = &left_out {
                println!("{left_out}");
            }
            kept?;
            Err(error)
        }
    }
}
