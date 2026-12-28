//! Delivers a task's work to local main and/or a remote while the task continues: commits loose
//! files on its branch (leaving out secret-like files), then syncs to local main, pushes the
//! worktree branch to the remote, or both.
//!
//! Adapted from `src/deliver.ts` (`deliver`, `deliveryDue`) and F108 in `docs/parity/FEATURES.md`,
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE
//! file). Shares git steps with `finish.rs`; claims delivery atomically before running git.
use crate::board::{Asked, Board, Claimed};
use crate::finish::{self, Bringing, Merged};
use crate::session::{attached, said, Git};
use crate::util::{path::plain_path, text::first_line, time::now_u64};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target { Local, Remote, Both }

impl Target {
    fn parse(raw: &str) -> Self {
        match raw.trim() { "remote" => Self::Remote, "both" => Self::Both, _ => Self::Local }
    }
}

#[derive(Default)]
struct Progress { committed: usize, skipped: Vec<String> }

struct Outcome { sha: String, files: usize, text: String }

fn remote_for_branch(project: &Path, onto: &str) -> Result<String> {
    if let Ok((remote, _)) = finish::follows(project, onto) { return Ok(remote); }
    let g = Git::new(project);
    let remotes: Vec<String> = g.ask(&["remote"]).unwrap_or_default().lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
    if remotes.iter().any(|r| r == "origin") { return Ok("origin".to_owned()); }
    if remotes.len() == 1 { return Ok(remotes.into_iter().next().unwrap()); }
    bail!("No git remote is configured for {onto}. Set an upstream or add an origin remote first")
}

fn merge_into_worktree(worktree: &Path, what: &str, name: &str, branch: &str) -> Result<()> {
    let wt = plain_path(worktree);
    match finish::merge(worktree, what, name, branch)? {
        Merged::Already | Merged::Merged => Ok(()),
        Merged::Clash(clash, out) => {
            let clash = if clash.is_empty() { String::new() } else { format!(": {clash}") };
            bail!("{name} and {branch} changed the same places{clash}. Nothing was delivered. Merge {name} into {branch} in {} (the task's own session can do it), and the next delivery brings it in. The task's folder is as it was\n{out}", wt.display())
        }
        Merged::UnrelatedHistories(out) => bail!("{name} and {branch} have unrelated Git histories (no shared base commit). Nothing was delivered. Reconcile {branch} with {name} in {}, then try again\n{out}", wt.display()),
        Merged::Failed(out) => bail!("Git could not merge {name} into {branch} in {}. Nothing was delivered\n{out}", wt.display()),
    }
}

fn bring(project: &Path, id: u32, title: &str, turns: u32, target: Target, progress: &mut Progress) -> Result<Option<Outcome>> {
    let branch = format!("entomatica/{id}");
    let worktree = attached(project, id, &branch)?;
    let onto = finish::ready(project, id, &branch)?;
    let committed = finish::commit_loose(&worktree, Bringing::Delivery, |files| finish::message(title, files, turns))?;
    progress.committed = committed.files.len();
    progress.skipped = committed.skipped;

    match target {
        Target::Local => {
            if progress.committed == 0 && finish::contains(project, &onto, &branch) { return Ok(None); }
            merge_into_worktree(&worktree, &onto, &onto, &branch)?;
            let (sha, files) = finish::forward(project, &onto, &branch, Bringing::Delivery)?;
            let text = format!("In the main folder at {sha}: {files} file{}", if files == 1 { "" } else { "s" });
            Ok(Some(Outcome { sha, files, text }))
        }
        Target::Remote => {
            let remote = remote_for_branch(project, &onto)?;
            let g_wt = Git::new(&worktree);
            let head = g_wt.ask(&["rev-parse", "HEAD"]).context("The task's worktree has no commit")?;
            let remote_ref = format!("refs/remotes/{remote}/{branch}");
            if progress.committed == 0 && g_wt.ask(&["rev-parse", "-q", "--verify", &remote_ref]).as_deref() == Some(head.as_str()) {
                return Ok(None);
            }
            let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
            let pushed = g_wt.out(&["push", "-q", "--", &remote, &refspec])?;
            if !pushed.status.success() {
                bail!("{remote}/{branch} refused the push. {branch} here has the commit, and it was not pushed\n{}", said(&pushed));
            }
            let sha = g_wt.ask(&["rev-parse", "--short", "HEAD"]).unwrap_or_default();
            let files = progress.committed;
            let text = format!("Pushed {branch} to {remote}/{branch} at {sha}");
            Ok(Some(Outcome { sha, files, text }))
        }
        Target::Both => {
            let (remote, theirs) = finish::follows(project, &onto)?;
            let name = format!("{remote}/{}", theirs.trim_start_matches("refs/heads/"));
            let tip = finish::fetch(&worktree, &remote, &theirs, &name)?;
            let g_proj = Git::new(project);
            if progress.committed == 0 && finish::contains(project, &onto, &branch) && g_proj.ok(&["merge-base", "--is-ancestor", &onto, &tip]) {
                return Ok(None);
            }
            merge_into_worktree(&worktree, &onto, &onto, &branch)?;
            merge_into_worktree(&worktree, &tip, &name, &branch)?;
            let (sha, files) = finish::forward(project, &onto, &branch, Bringing::Delivery)?;
            let refspec = format!("refs/heads/{onto}:{theirs}");
            let pushed = g_proj.out(&["push", "-q", "--", &remote, &refspec])?;
            if !pushed.status.success() {
                bail!("{name} refused the push. {onto} here has the work at {sha}, and it was not pushed\n{}", said(&pushed));
            }
            let text = format!("In the main folder and {name} at {sha}: {files} file{}", if files == 1 { "" } else { "s" });
            Ok(Some(Outcome { sha, files, text }))
        }
    }
}

pub fn deliver(db: &mut Board, id: u32, asked: Asked) -> Result<u8> {
    crate::home::require(db)?;
    let title = db.task(id)?.title;
    let blocks_push = crate::vault::blocks_remote_push(db)? || crate::vault::load_config(db)?.is_some();
    let mut target = Target::parse(&db.deliver_target()?);
    if blocks_push {
        match target {
            Target::Remote => bail!("Refusing remote delivery for task #{id}: a vault destination is configured for this board (remote git pushes are suppressed)."),
            Target::Both => {
                println!("Skipping remote push for task #{id} because a vault destination is configured for this board; delivering locally only.");
                target = Target::Local;
            }
            Target::Local => {}
        }
    }
    let _finish_lock = finish::acquire_finish_lock(db.state_dir())?;
    let turns = match db.claim_delivery(id, asked)? {
        Claimed::NotDue(why) => { println!("Task #{id} is not due for delivery: {why}."); return Ok(0); }
        Claimed::Go { turns } => turns,
    };
    let project = db.project.clone();
    let mut progress = Progress::default();
    let brought = bring(&project, id, &title, turns, target, &mut progress);
    let left_out = (!progress.skipped.is_empty()).then(|| {
        format!("Left uncommitted in the task's folder, as they look like they hold secrets: {}", progress.skipped.join(", "))
    });
    let (sha, files, ok_text) = match &brought {
        Ok(None) => {
            println!("Nothing to deliver for task #{id}: the project's branch has all of its work.");
            if let Some(s) = &left_out { println!("{s}"); }
            return Ok(0);
        }
        Ok(Some(out)) => (Some(out.sha.clone()), out.files, Some(out.text.clone())),
        Err(_) => (None, 0, None),
    };
    let text = match (&brought, ok_text) {
        (Ok(_), Some(text)) => text,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Fields;
    use crate::session::checkout;
    use std::fs;

    fn git(cwd: &Path, args: &[&str]) -> String {
        let out = Git::new(cwd).out(args).unwrap();
        assert!(out.status.success(), "git {args:?} failed: {}", said(&out));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn setup_repo_with_remote() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let remote = root.join("remote.git");
        let project = root.join("proj");
        fs::create_dir_all(&remote).unwrap();
        fs::create_dir_all(&project).unwrap();
        git(&remote, &["init", "--bare"]);
        git(&project, &["init", "-b", "main"]);
        git(&project, &["config", "user.name", "Test"]);
        git(&project, &["config", "user.email", "test@example.invalid"]);
        fs::write(project.join("init.txt"), "hello\n").unwrap();
        git(&project, &["add", "."]);
        git(&project, &["commit", "-m", "init"]);
        let remote_url = plain_path(&remote).to_string_lossy().replace('\\', "/");
        git(&project, &["remote", "add", "origin", &remote_url]);
        git(&project, &["push", "-u", "origin", "main"]);
        (tmp, project, remote)
    }

    #[test]
    fn deliver_supports_remote_only_and_both_targets_and_set_every_all() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, remote) = setup_repo_with_remote();
        let home_dir = project.parent().unwrap().join("home");
        fs::create_dir_all(&home_dir).unwrap();
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        let prev_task = std::env::var_os("ENTOMATICA_TASK");
        std::env::set_var("ENTOMATICA_HOME", &home_dir);
        std::env::remove_var("ENTOMATICA_TASK");
        let res = (|| -> Result<()> {
            Board::init(&project, 4)?;
            let mut db = Board::open(&project)?;
            crate::home::trust(&db)?;
            let id = db.add(Some("Auto sync task"), true, true, &Fields::default())?;
            db.set_every_all(1)?;
            assert_eq!(db.task(id)?.deliver, Some(1));

            let claim = db.claim(Some(id))?;
            let wt = checkout(&project, &claim)?;
            db.finished(&claim, Some(0))?;

            // Remote-only: commits and pushes entomatica/1 to origin without touching local main.
            db.set_deliver_target("remote")?;
            assert_eq!(db.snapshot()?.deliver_target, "remote");
            fs::write(wt.join("remote_only.txt"), "from wt\n")?;
            assert_eq!(deliver(&mut db, id, Asked::Now)?, 0);
            assert!(!project.join("remote_only.txt").exists(), "remote-only must not touch local main");
            assert!(!git(&remote, &["rev-parse", "refs/heads/entomatica/1"]).is_empty());

            // Both: commits, fast-forwards local main, and pushes origin/main.
            db.set_deliver_target("both")?;
            assert_eq!(db.snapshot()?.deliver_target, "both");
            fs::write(wt.join("both.txt"), "to both\n")?;
            assert_eq!(deliver(&mut db, id, Asked::Now)?, 0);
            assert!(project.join("both.txt").exists(), "both must fast-forward local main");
            assert_eq!(
                git(&project, &["rev-parse", "main"]),
                git(&remote, &["rev-parse", "refs/heads/main"]),
                "both must push main to origin"
            );

            // Turning off with set_every_all clears open worktree tasks too.
            db.set_every_all(0)?;
            assert_eq!(db.task(id)?.deliver, None);
            Ok(())
        })();
        match prev_home {
            Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
            None => std::env::remove_var("ENTOMATICA_HOME"),
        }
        match prev_task {
            Some(v) => std::env::set_var("ENTOMATICA_TASK", v),
            None => std::env::remove_var("ENTOMATICA_TASK"),
        }
        res.unwrap();
    }
}
