//! Delivers a task's work to the project's branch while the task continues: commit loose files on
//! its branch, merge the project branch into it, and fast-forward the project folder.
//!
//! Adapted from `src/deliver.ts` (`deliver`, `deliveryDue`) and F108 in `docs/parity/FEATURES.md`,
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE
//! file). Shares git steps with `finish.rs`; claims delivery atomically before running git.
use crate::board::{Asked, Board, Claimed};
use crate::finish::{self, Bringing, Merged};
use crate::session::attached;
use crate::util::{path::plain_path, text::first_line, time::now_u64};
use anyhow::{bail, Result};
use serde_json::json;
use std::path::Path;

#[derive(Default)]
struct Progress { committed: usize, skipped: Vec<String> }

fn bring(project: &Path, id: u32, title: &str, turns: u32, progress: &mut Progress) -> Result<Option<(String, usize)>> {
    let branch = format!("entomatica/{id}");
    let worktree = attached(project, id, &branch)?;
    let onto = finish::ready(project, id, &branch)?;
    let committed = finish::commit_loose(&worktree, Bringing::Delivery, |files| finish::message(title, files, turns))?;
    progress.committed = committed.files.len();
    progress.skipped = committed.skipped;
    if progress.committed == 0 && finish::contains(project, &onto, &branch) { return Ok(None); }
    let wt = plain_path(&worktree);
    match finish::merge(&worktree, &onto, &onto, &branch)? {
        Merged::Already | Merged::Merged => {}
        Merged::Clash(clash, said) => {
            let clash = if clash.is_empty() { String::new() } else { format!(": {clash}") };
            bail!("{onto} and {branch} changed the same places{clash}. Nothing was delivered. Merge {onto} into {branch} in {} (the task's own session can do it), and the next delivery brings it in. The task's folder is as it was\n{said}", wt.display());
        }
        Merged::UnrelatedHistories(said) => bail!("{onto} and {branch} have unrelated Git histories (no shared base commit). Nothing was delivered. Reconcile {branch} with {onto} in {}, then try again\n{said}", wt.display()),
        Merged::Failed(said) => bail!("Git could not merge {onto} into {branch} in {}. Nothing was delivered\n{said}", wt.display()),
    }
    finish::forward(project, &onto, &branch, Bringing::Delivery).map(Some)
}

pub fn deliver(db: &mut Board, id: u32, asked: Asked) -> Result<u8> {
    let title = db.task(id)?.title;
    let turns = match db.claim_delivery(id, asked)? {
        Claimed::NotDue(why) => { println!("Task #{id} is not due for delivery: {why}."); return Ok(0); }
        Claimed::Go { turns } => turns,
    };
    let project = db.project.clone();
    let mut progress = Progress::default();
    let brought = bring(&project, id, &title, turns, &mut progress);
    let left_out = (!progress.skipped.is_empty()).then(|| {
        format!("Left uncommitted in the task's folder, as they look like they hold secrets: {}", progress.skipped.join(", "))
    });
    let (sha, files) = match &brought {
        Ok(None) => {
            println!("Nothing to deliver for task #{id}: the project's branch has all of its work.");
            if let Some(s) = &left_out { println!("{s}"); }
            return Ok(0);
        }
        Ok(Some((sha, files))) => (Some(sha.clone()), *files),
        Err(_) => (None, 0),
    };
    let text = match (&brought, &sha) {
        (Ok(_), Some(sha)) => format!("In the main folder at {sha}: {files} file{}", if files == 1 { "" } else { "s" }),
        (Err(e), _) => {
            let said = format!("{e:#}");
            let line = first_line(&said);
            format!("Not delivered: {}", if line.is_empty() { "it stopped" } else { line })
        }
        _ => String::new(),
    };
    let record = json!({
        "at": now_u64(), "ok": brought.is_ok(), "sha": sha, "files": files,
        "committed": progress.committed, "skipped": progress.skipped, "text": text,
    });
    let kept = db.delivered(id, &record);
    if let Some(s) = &left_out { if brought.is_err() { println!("{s}"); } }
    match brought {
        Ok(_) => {
            println!("Delivered task #{id}. {text}.");
            if progress.committed > 0 {
                println!("Committed {} file{} on entomatica/{id} first.", progress.committed, if progress.committed == 1 { "" } else { "s" });
            }
            if let Some(s) = &left_out { println!("{s}"); }
            kept?;
            Ok(0)
        }
        Err(error) => { kept?; Err(error) }
    }
}
