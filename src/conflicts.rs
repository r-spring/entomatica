//! Zero-touch Conflict Radar (`git merge-tree --write-tree`), engine-prepared conflict
//! resolution (`prepare-resolve`), and safe turn-boundary sync (`sync-main`).
//!
//! Conflict detection runs purely inside Git's object database without modifying any worktree or
//! index. Dirty worktrees are snapshotted through an ephemeral `GIT_INDEX_FILE` inside `.git`
//! using `--no-optional-locks` so live agents never contend on `.git/index.lock`.
use crate::board::Board;
use crate::finish::{self, Bringing};
use crate::session::{attached, branched, folder, git, plain, said, settled};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_PAIRWISE_TASKS: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairConflict {
    pub id: u32,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskRadar {
    pub id: u32,
    pub state: String,
    pub dirty: bool,
    pub ahead: u64,
    pub behind: u64,
    pub conflicts_with_main: Vec<String>,
    pub conflicts_with: Vec<PairConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Radar {
    pub onto: String,
    pub tasks: Vec<TaskRadar>,
    pub finish_order: Vec<u32>,
    pub clean_review: Vec<u32>,
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_readonly(cwd: &Path) -> Command {
    let mut cmd = git(cwd);
    cmd.arg("--no-optional-locks");
    cmd
}

fn ask_ro(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = git_readonly(cwd).args(args).output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_owned()
    })
}

fn common_git_dir(project: &Path) -> Option<PathBuf> {
    let raw = ask_ro(project, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    PathBuf::from(raw).canonicalize().ok()
}

fn worktree_dirty(wt: &Path) -> bool {
    let Ok(out) = git_readonly(wt)
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
    else {
        return false;
    };
    out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty()
}

/// Build an ephemeral commit object capturing all tracked + untracked changes in `wt` without
/// touching `wt`'s real index or working files. Returns `None` on any error so callers fall back
/// to the committed branch tip.
fn snapshot_dirty_commit(project: &Path, wt: &Path, branch: &str) -> Option<String> {
    let common = common_git_dir(project)?;
    let parent_oid = ask_ro(project, &["rev-parse", "--verify", &format!("refs/heads/{branch}")])?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = common.join(format!("entomatica-radar-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).ok()?;
    let _guard = TempDir(dir.clone());
    let index = plain(&dir).join("index");
    let git_dir = plain(&common);
    let work_tree = plain(wt);

    let run = |args: &[&str]| -> Option<std::process::Output> {
        let out = git_readonly(wt)
            .args([
                "-c",
                "core.sparseCheckout=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "-c",
                "core.safecrlf=false",
            ])
            .args(args)
            .env("GIT_DIR", &git_dir)
            .env("GIT_WORK_TREE", &work_tree)
            .env("GIT_INDEX_FILE", &index)
            .output()
            .ok()?;
        out.status.success().then_some(out)
    };

    run(&["read-tree", &parent_oid])?;
    run(&["add", "-A"])?;
    let tree_out = run(&["write-tree"])?;
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_owned();
    if tree_oid.is_empty() {
        return None;
    }
    let commit_out = git_readonly(project)
        .args(["commit-tree", &tree_oid, "-p", &parent_oid, "-m", "entomatica radar snapshot"])
        .output()
        .ok()?;
    if !commit_out.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&commit_out.stdout).trim().to_owned();
    (!oid.is_empty()).then_some(oid)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MergeSim {
    Clean,
    Conflicts(Vec<String>),
    Unavailable(String),
}

/// Simulate merging `rev_a` and `rev_b` purely in Git's object database via
/// `git merge-tree --write-tree --name-only --no-messages -z`. Never touches any worktree.
pub(crate) fn simulate_merge(project: &Path, rev_a: &str, rev_b: &str) -> MergeSim {
    let Ok(out) = git_readonly(project)
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            rev_a,
            rev_b,
        ])
        .output()
    else {
        return MergeSim::Unavailable("Could not invoke git merge-tree".to_owned());
    };
    if out.status.success() {
        return MergeSim::Clean;
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if out.status.code() == Some(1) && !out.stdout.is_empty() {
        let mut fields = out.stdout.split(|b| *b == 0);
        // Field 0 is the resulting tree OID.
        let _tree_oid = fields.next();
        let mut files = Vec::new();
        for raw in fields {
            if raw.is_empty() {
                break;
            }
            let path = String::from_utf8_lossy(raw).into_owned();
            if !files.contains(&path) {
                files.push(path);
            }
        }
        if !files.is_empty() {
            return MergeSim::Conflicts(files);
        }
    }
    MergeSim::Unavailable(if stderr.is_empty() {
        "git merge-tree could not simulate this merge".to_owned()
    } else {
        stderr
    })
}

/// Compute the zero-touch Conflict Radar for all open isolated tasks on the board.
pub fn radar(db: &mut Board) -> Result<Radar> {
    let project = db.project.clone();
    let onto = ask_ro(&project, &["symbolic-ref", "--short", "HEAD"])
        .context("The project folder is not on a branch")?;
    let snap = db.snapshot()?;

    struct Candidate {
        id: u32,
        state: String,
        reviewable: bool,
        dirty: bool,
        ahead: u64,
        behind: u64,
        sim_ref: String,
        conflicts_with_main: Vec<String>,
        conflicts_with: Vec<PairConflict>,
    }

    let mut items = Vec::new();
    for task in &snap.tasks {
        if !task.isolated || task.state == "done" {
            continue;
        }
        let branch = format!("entomatica/{}", task.id);
        if !branched(&project, &branch) {
            continue;
        }
        let wt = folder(&project, task.id);
        let has_wt = wt.join(".git").symlink_metadata().is_ok();
        let dirty = has_wt && worktree_dirty(&wt);
        let (behind, ahead) = ask_ro(
            &project,
            &["rev-list", "--left-right", "--count", &format!("{onto}...{branch}")],
        )
        .map(|counts| {
            let mut it = counts.split_whitespace().map(|n| n.parse::<u64>().unwrap_or(0));
            (it.next().unwrap_or(0), it.next().unwrap_or(0))
        })
        .unwrap_or((0, 0));

        let sim_ref = if dirty {
            snapshot_dirty_commit(&project, &wt, &branch)
                .unwrap_or_else(|| format!("refs/heads/{branch}"))
        } else {
            format!("refs/heads/{branch}")
        };

        let conflicts_with_main = if ahead == 0 && !dirty {
            Vec::new()
        } else {
            match simulate_merge(&project, &onto, &sim_ref) {
                MergeSim::Conflicts(files) => files,
                MergeSim::Clean | MergeSim::Unavailable(_) => Vec::new(),
            }
        };

        let reviewable = task.state == "review"
            || (task.state == "running" && task.attention == "idle");
        items.push(Candidate {
            id: task.id,
            state: task.state.clone(),
            reviewable,
            dirty,
            ahead,
            behind,
            sim_ref,
            conflicts_with_main,
            conflicts_with: Vec::new(),
        });
    }

    // Pairwise simulation across open tasks that actually have changes against `onto`.
    let limit = items.len().min(MAX_PAIRWISE_TASKS);
    for i in 0..limit {
        if items[i].ahead == 0 && !items[i].dirty {
            continue;
        }
        for j in (i + 1)..limit {
            if items[j].ahead == 0 && !items[j].dirty {
                continue;
            }
            if let MergeSim::Conflicts(files) =
                simulate_merge(&project, &items[i].sim_ref, &items[j].sim_ref)
            {
                let id_i = items[i].id;
                let id_j = items[j].id;
                items[i].conflicts_with.push(PairConflict {
                    id: id_j,
                    files: files.clone(),
                });
                items[j].conflicts_with.push(PairConflict {
                    id: id_i,
                    files,
                });
            }
        }
    }

    let mut ordered_idx: Vec<usize> = (0..items.len()).collect();
    ordered_idx.sort_by_key(|&idx| {
        let it = &items[idx];
        (
            !it.conflicts_with_main.is_empty(),
            it.conflicts_with.len(),
            it.conflicts_with_main.len(),
            it.id,
        )
    });
    let finish_order: Vec<u32> = ordered_idx.iter().map(|&idx| items[idx].id).collect();
    let clean_review: Vec<u32> = ordered_idx
        .iter()
        .filter(|&&idx| items[idx].reviewable && items[idx].conflicts_with_main.is_empty())
        .map(|&idx| items[idx].id)
        .collect();

    let tasks = items
        .into_iter()
        .map(|it| TaskRadar {
            id: it.id,
            state: it.state,
            dirty: it.dirty,
            ahead: it.ahead,
            behind: it.behind,
            conflicts_with_main: it.conflicts_with_main,
            conflicts_with: it.conflicts_with,
        })
        .collect();

    Ok(Radar {
        onto,
        tasks,
        finish_order,
        clean_review,
    })
}

/// Engine-prepared conflict resolution for task `id`:
/// commits loose changes in its worktree, runs `git merge <onto>` WITHOUT aborting on conflict,
/// and leaves the conflict markers in place so the user or resumed session only has to resolve
/// files and commit. Never calls a model and releases `finish.lock` immediately.
pub fn prepare_resolve(db: &mut Board, id: u32) -> Result<Value> {
    let _lock = finish::acquire_finish_lock(db.state_dir())?;
    let branch = settled(db, id)?;
    let task = db.task(id)?;
    let project = db.project.clone();
    let onto = finish::ready(&project, id, &branch)?;
    let worktree = attached(&project, id, &branch)?;

    if finish::midway(&worktree) {
        let files = unmerged_files(&worktree);
        ensure!(
            !files.is_empty(),
            "A merge is already in progress in {} with no conflicted files left. Commit or abort it there first",
            plain(&worktree).display()
        );
        return Ok(json!({
            "id": id,
            "status": "conflicts",
            "onto": onto,
            "branch": branch,
            "files": files,
            "already_merging": true,
        }));
    }

    let committed = finish::commit_loose(&worktree, Bringing::Finish, |files| {
        finish::message(&task.title, files, 0)
    })?;

    if finish::ask(&worktree, &["merge-base", "--is-ancestor", &onto, "HEAD"]).is_some() {
        return Ok(json!({
            "id": id,
            "status": "up_to_date",
            "onto": onto,
            "branch": branch,
            "committed": committed.files.len(),
            "files": [],
        }));
    }
    if finish::ask(&worktree, &["merge-base", &onto, "HEAD"]).is_none() {
        bail!(
            "{onto} and {branch} have unrelated Git histories (no shared base commit), so merge cannot be prepared automatically"
        );
    }

    let msg = format!("Merge {onto} into {branch}");
    let merged = git(&worktree)
        .args(["merge", "--no-edit", "-m", &msg, &onto])
        .output()?;
    if merged.status.success() {
        db.record(id, "sync", &format!("merged {onto} cleanly into {branch}"))?;
        return Ok(json!({
            "id": id,
            "status": "clean",
            "onto": onto,
            "branch": branch,
            "committed": committed.files.len(),
            "files": [],
        }));
    }

    let files = unmerged_files(&worktree);
    if !files.is_empty() && finish::midway(&worktree) {
        db.record(
            id,
            "prepare-resolve",
            &format!("left merge conflicts with {onto} marked in {}", files.join(", ")),
        )?;
        return Ok(json!({
            "id": id,
            "status": "conflicts",
            "onto": onto,
            "branch": branch,
            "committed": committed.files.len(),
            "files": files,
            "already_merging": false,
        }));
    }

    if finish::midway(&worktree) {
        let _ = git(&worktree).args(["merge", "--abort"]).output();
    }
    bail!(
        "Git could not prepare the merge of {onto} into {branch} in {}\n{}",
        plain(&worktree).display(),
        said(&merged)
    )
}

fn unmerged_files(worktree: &Path) -> Vec<String> {
    finish::ask(worktree, &["diff", "--name-only", "--diff-filter=U"])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Safe turn-boundary sync for a worktree: prechecks with `git merge-tree` and only merges `onto`
/// into `branch` when the worktree is completely clean and the simulated merge has zero conflicts.
/// Never touches dirty files or leaves conflict markers behind.
pub(crate) fn try_sync_clean_worktree(project: &Path, worktree: &Path, branch: &str) -> Result<Value> {
    let Some(onto) = finish::ask(project, &["symbolic-ref", "--short", "HEAD"]) else {
        return Ok(json!({ "status": "skipped", "reason": "detached_project" }));
    };
    if onto == branch || finish::midway(worktree) {
        return Ok(json!({ "status": "skipped", "reason": "midway" }));
    }
    if !finish::loose(worktree)?.is_empty() {
        return Ok(json!({ "status": "skipped", "reason": "dirty", "onto": onto, "branch": branch }));
    }
    if finish::ask(worktree, &["merge-base", "--is-ancestor", &onto, "HEAD"]).is_some() {
        return Ok(json!({ "status": "up_to_date", "onto": onto, "branch": branch }));
    }
    match simulate_merge(project, &onto, branch) {
        MergeSim::Clean => {}
        MergeSim::Conflicts(files) => {
            return Ok(json!({
                "status": "skipped",
                "reason": "conflict",
                "onto": onto,
                "branch": branch,
                "files": files,
            }));
        }
        MergeSim::Unavailable(why) => {
            return Ok(json!({
                "status": "skipped",
                "reason": "unavailable",
                "detail": why,
            }));
        }
    }
    let msg = format!("Merge {onto} into {branch}");
    let merged = git(worktree)
        .args(["merge", "--no-edit", "-m", &msg, &onto])
        .output()?;
    if !merged.status.success() {
        if finish::midway(worktree) {
            let _ = git(worktree).args(["merge", "--abort"]).output();
        }
        return Ok(json!({
            "status": "skipped",
            "reason": "merge_failed",
            "detail": said(&merged),
        }));
    }
    Ok(json!({ "status": "synced", "onto": onto, "branch": branch }))
}

/// CLI entrypoint for `entomatica sync-main ID`.
pub fn sync_main(db: &mut Board, id: u32) -> Result<Value> {
    let branch = settled(db, id)?;
    let project = db.project.clone();
    let _onto = finish::ready(&project, id, &branch)?;
    let worktree = attached(&project, id, &branch)?;
    let res = try_sync_clean_worktree(&project, &worktree, &branch)?;
    if res.get("status").and_then(Value::as_str) == Some("synced") {
        let onto = res.get("onto").and_then(Value::as_str).unwrap_or("main");
        db.record(id, "sync", &format!("synced {onto} into {branch}"))?;
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Fields;

    fn git_ok(cwd: &Path, args: &[&str]) -> String {
        let out = git(cwd).args(args).output().expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            said(&out)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn init_repo(dir: &Path) {
        git_ok(dir, &["init", "-b", "main"]);
        git_ok(dir, &["config", "user.name", "Test"]);
        git_ok(dir, &["config", "user.email", "test@example.com"]);
        fs::write(dir.join("hub.txt"), "line1\nline2\nline3\n").unwrap();
        fs::write(dir.join("other.txt"), "alpha\n").unwrap();
        git_ok(dir, &["add", "."]);
        git_ok(dir, &["commit", "-qm", "Initial"]);
    }

    fn setup_board() -> (tempfile::TempDir, PathBuf, Board) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project = root.join("repo");
        fs::create_dir_all(&project).unwrap();
        init_repo(&project);
        Board::init(&project, 4).unwrap();
        let db = Board::open(&project).unwrap();
        (tmp, project, db)
    }

    #[test]
    fn radar_detects_main_and_pairwise_conflicts_including_dirty_worktrees_without_mutating() {
        let (_tmp, project, mut db) = setup_board();
        let id1 = db.add(Some("Card 1"), true, true, &Fields::default()).unwrap();
        let id2 = db.add(Some("Card 2"), true, true, &Fields::default()).unwrap();
        let id3 = db.add(Some("Card 3"), true, true, &Fields::default()).unwrap();

        let c1 = db.claim(Some(id1)).unwrap();
        let wt1 = crate::session::checkout(&project, &c1).unwrap();
        let c2 = db.claim(Some(id2)).unwrap();
        let wt2 = crate::session::checkout(&project, &c2).unwrap();
        let c3 = db.claim(Some(id3)).unwrap();
        let wt3 = crate::session::checkout(&project, &c3).unwrap();

        // Card 1 edits hub.txt (committed), Card 2 edits hub.txt (uncommitted/dirty!), Card 3 edits other.txt.
        fs::write(wt1.join("hub.txt"), "card1-line1\nline2\nline3\n").unwrap();
        git_ok(&wt1, &["add", "."]);
        git_ok(&wt1, &["commit", "-qm", "Card 1 edit"]);
        db.finished(&c1, Some(0)).unwrap();

        fs::write(wt2.join("hub.txt"), "card2-line1\nline2\nline3\n").unwrap();
        // Leave wt2 dirty intentionally!
        db.finished(&c2, Some(0)).unwrap();

        fs::write(wt3.join("other.txt"), "card3-alpha\n").unwrap();
        git_ok(&wt3, &["add", "."]);
        git_ok(&wt3, &["commit", "-qm", "Card 3 edit"]);
        db.finished(&c3, Some(0)).unwrap();

        // Advance main on hub.txt so both Card 1 and dirty Card 2 conflict with main, while Card 3 stays clean.
        fs::write(project.join("hub.txt"), "main-line1\nline2\nline3\n").unwrap();
        git_ok(&project, &["add", "."]);
        git_ok(&project, &["commit", "-qm", "Main edit"]);

        let r = radar(&mut db).unwrap();
        assert_eq!(r.onto, "main");
        let t1 = r.tasks.iter().find(|t| t.id == id1).unwrap();
        let t2 = r.tasks.iter().find(|t| t.id == id2).unwrap();
        let t3 = r.tasks.iter().find(|t| t.id == id3).unwrap();

        assert_eq!(t1.conflicts_with_main, vec!["hub.txt"]);
        assert!(t2.dirty, "dirty worktree must be reported dirty");
        assert_eq!(t2.conflicts_with_main, vec!["hub.txt"], "dirty edits must be detected by radar");
        assert!(t1.conflicts_with.iter().any(|p| p.id == id2 && p.files == vec!["hub.txt"]));
        assert!(t2.conflicts_with.iter().any(|p| p.id == id1 && p.files == vec!["hub.txt"]));
        assert!(t3.conflicts_with_main.is_empty());
        assert!(t3.conflicts_with.is_empty());
        assert_eq!(r.clean_review, vec![id3]);
        assert_eq!(r.finish_order[0], id3);

        // Verify zero mutation of dirty worktree wt2.
        assert_eq!(fs::read_to_string(wt2.join("hub.txt")).unwrap(), "card2-line1\nline2\nline3\n");
        assert!(!finish::midway(&wt2));
    }

    #[test]
    fn prepare_resolve_leaves_conflict_markers_and_sync_main_skips_conflicts_or_dirty() {
        let (_tmp, project, mut db) = setup_board();
        let id1 = db.add(Some("Conflicted"), true, true, &Fields::default()).unwrap();
        let id2 = db.add(Some("Clean"), true, true, &Fields::default()).unwrap();

        let c1 = db.claim(Some(id1)).unwrap();
        let wt1 = crate::session::checkout(&project, &c1).unwrap();
        let c2 = db.claim(Some(id2)).unwrap();
        let wt2 = crate::session::checkout(&project, &c2).unwrap();

        fs::write(wt1.join("hub.txt"), "branch1\nline2\nline3\n").unwrap();
        db.finished(&c1, Some(0)).unwrap();

        fs::write(wt2.join("other.txt"), "branch2\n").unwrap();
        git_ok(&wt2, &["add", "."]);
        git_ok(&wt2, &["commit", "-qm", "Clean edit"]);
        db.finished(&c2, Some(0)).unwrap();

        fs::write(project.join("hub.txt"), "main-change\nline2\nline3\n").unwrap();
        git_ok(&project, &["add", "."]);
        git_ok(&project, &["commit", "-qm", "Main change"]);

        // sync-main skips dirty wt1 untouched.
        let s1 = sync_main(&mut db, id1).unwrap();
        assert_eq!(s1["status"], "skipped");
        assert_eq!(s1["reason"], "dirty");

        // sync-main cleanly merges main into clean non-conflicting wt2.
        let s2 = sync_main(&mut db, id2).unwrap();
        assert_eq!(s2["status"], "synced");
        assert_eq!(
            fs::read_to_string(wt2.join("hub.txt")).unwrap().replace("\r\n", "\n"),
            "main-change\nline2\nline3\n"
        );

        // prepare-resolve commits loose wt1 work and leaves conflict markers in hub.txt.
        let prep = prepare_resolve(&mut db, id1).unwrap();
        assert_eq!(prep["status"], "conflicts");
        assert_eq!(prep["files"], json!(["hub.txt"]));
        assert!(finish::midway(&wt1), "worktree must remain in merge state with markers");
        let text = fs::read_to_string(wt1.join("hub.txt")).unwrap();
        assert!(text.contains("<<<<<<<") && text.contains(">>>>>>>"), "{text}");
    }
}
