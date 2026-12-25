use crate::board::{local_dir, Board, Claim, Step, Task};
use anyhow::{bail, ensure, Context, Result};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use crate::hold::{Ready, Spec};
use crate::{attach, ending, home, program, provider, tty};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};

// A canonical Windows path starts with \\?\. cmd.exe refuses that as a working directory and falls
// back to the Windows folder, and other programs report a path their own project settings do not
// recognise. Hand a program the ordinary drive path whenever it names the same folder.
pub fn plain(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(rest) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            let drive = rest.as_bytes();
            if drive.len() >= 3
                && drive[0].is_ascii_alphabetic()
                && drive[1] == b':'
                && drive[2] == b'\\'
                && rest.len() < 248
            {
                let short = PathBuf::from(rest);
                if short.canonicalize().is_ok_and(|same| same == path) {
                    return short;
                }
            }
        }
    }
    path.to_path_buf()
}

/// Git, run in a folder. Every use captures what it says or gives it nothing, so it never has a
/// console window of its own.
pub(crate) fn git(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    program::windowless(&mut cmd);
    cmd.current_dir(plain(cwd));
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

pub(crate) fn read_git(cwd: &Path, args: &[&str]) -> Result<String> {
    let result = git(cwd).args(args).output()?;
    ensure!(
        result.status.success(),
        "Could not verify Git checkout in {}",
        cwd.display()
    );
    Ok(String::from_utf8(result.stdout)?
        .trim_end_matches(['\r', '\n'])
        .to_string())
}

fn top(cwd: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(read_git(cwd, &["rev-parse", "--show-toplevel"])?).canonicalize()?)
}

fn common(cwd: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(read_git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?)
    .canonicalize()?)
}

/// Is there a branch of this name?
pub(crate) fn branched(project: &Path, branch: &str) -> bool {
    git(project)
        .args(["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")])
        .output()
        .is_ok_and(|found| found.status.success())
}

// Take away what a failed attempt to make a task's folder left behind, and only that: the folder,
// which was not there before the attempt, and the branch if the attempt made it. A branch that was
// there before is never removed.
fn undo(project: &Path, worktree: &Path, path: &str, made: Option<&str>) {
    let _ = git(project)
        .args(["worktree", "remove", "--force", "--", path])
        .output();
    if worktree.symlink_metadata().is_ok() {
        let _ = fs::remove_dir_all(worktree);
    }
    let _ = git(project).args(["worktree", "prune"]).output();
    if let Some(branch) = made.filter(|branch| branched(project, branch)) {
        let _ = git(project).args(["branch", "-D", "--", branch]).output();
    }
}

pub fn checkout(project: &Path, claim: &Claim) -> Result<PathBuf> {
    if !claim.isolated {
        return Ok(project.to_path_buf());
    }
    ensure!(
        top(project)? == project,
        "Isolated tasks need a Git project root with an existing commit"
    );
    let parent = project.join(".entomatica").join("worktrees");
    if !parent.try_exists()? {
        fs::create_dir_all(&parent)?;
    }
    local_dir(&parent)?;
    let worktree = parent.join(claim.id.to_string());
    let branch = format!("entomatica/{}", claim.id);
    // A Finish that could not delete the whole folder leaves one git no longer knows. When the
    // branch holds all of it, it goes, and the folder is made again from the branch below.
    let cleared = claim.attempt > 1 && clear_leftover(project, claim.id, &branch)?;
    if cleared || !worktree.try_exists()? {
        let path = format!(".entomatica/worktrees/{}", claim.id);
        // A task that has run before, whose folder was removed and whose branch was kept, goes on
        // from that branch. A branch of this name that is there before the task's first start is
        // somebody else's, and git refuses it below.
        let before = branched(project, &branch);
        let kept = claim.attempt > 1 && before;
        let mut add = git(project);
        add.args(["worktree", "add"]);
        if kept {
            add.args(["--", &path, &branch]);
        } else {
            // A subtask starts from its parent's work when the parent has a branch of its own, and
            // otherwise from where the project is.
            let base = claim
                .parent
                .map(|parent| format!("entomatica/{parent}"))
                .filter(|parent| branched(project, parent))
                .unwrap_or_else(|| "HEAD".to_owned());
            add.args(["-b", &branch, "--", &path, &base]);
        }
        // What git prints is kept off this command's own output, which a holder uses to say that
        // it is ready.
        let added = add.output()?;
        if !added.status.success() {
            undo(project, &worktree, &path, (!before).then_some(branch.as_str()));
            bail!(
                "Git could not create the folder for {branch}. What the attempt left was removed{}. No fallback to the main checkout\n{}",
                if before { ", and the branch that was already there is untouched" } else { "" },
                String::from_utf8_lossy(&added.stderr).trim()
            );
        }
    }
    // Never reset, clean or silently reuse another project's checkout.
    let worktree = attached(project, claim.id, &branch)?;
    Ok(worktree)
}

pub(crate) fn said(output: &std::process::Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let more = String::from_utf8_lossy(&output.stderr);
    if !more.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(more.trim());
    }
    text
}

pub(crate) fn folder(project: &Path, id: u32) -> PathBuf {
    project
        .join(".entomatica")
        .join("worktrees")
        .join(id.to_string())
}

/// The fact a task keeps its transcript reader's place in, so that `show` reads only what a
/// session appended since it last looked. Apart from `transcript.cursor`, which `detail` shows.
pub(crate) const TRANSCRIPT_READER: &str = "transcript.reader";

/// The transcript a task's session writes, and the kind of reader it needs (F13, F204, F211):
/// the path its provider's own hook reported (`transcript.path`), or else, for a Claude task
/// with a conversation, the one file Claude Code keeps it in, worked out from the folder it ran
/// in. Nothing is listed or searched, and no other project's files are looked at.
pub(crate) fn transcript(db: &Board, id: u32) -> Option<(crate::transcripts::ProviderKind, PathBuf)> {
    let (provider, conversation, account, isolated) = db.transcript_source(id).ok()??;
    let kind = crate::transcripts::ProviderKind::of(&provider)?;
    if let Some(path) = db.fact(id, "transcript.path").ok().flatten() {
        let path = path.trim();
        if !path.is_empty() {
            return Some((kind, PathBuf::from(path)));
        }
    }
    if provider != "claude" || conversation.is_empty() {
        return None;
    }
    let dir = if account.is_empty() {
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home::user().ok().map(|user| user.join(".claude")))?
    } else {
        match home::account(&account, "claude").ok()?.dir {
            dir if dir.is_empty() => home::user().ok()?.join(".claude"),
            dir => PathBuf::from(dir),
        }
    };
    let cwd = plain(&if isolated { folder(&db.project, id) } else { db.project.clone() });
    let path = crate::discover::claude_transcript_path(&dir, &cwd.to_string_lossy(), &conversation)?;
    Some((kind, path))
}

/// A start that failed, with what its program printed and how it exited (F217). When the words
/// say the account cannot be billed, the task keeps a `billing` note, apart from usage limits.
/// Returns the task's line when it did. A program that exited as usual is never read.
pub(crate) fn start_failed(db: &Board, id: u32, output: &[u8], exit: Option<i32>) -> Result<Option<String>> {
    let Some(line) = crate::limits::billing_at_start(output, exit) else {
        return Ok(None);
    };
    db.billing_at_start(id, &line)?;
    Ok(Some(line))
}

// An isolated task between sessions, with its branch. Work is brought in or thrown away only
// when no program is still writing it.
pub(crate) fn settled(db: &mut Board, id: u32) -> Result<String> {
    let task = db.task(id)?;
    ensure!(
        task.isolated,
        "Task #{id} works in the project folder itself. It has no branch of its own"
    );
    ensure!(
        !matches!(task.state.as_str(), "starting" | "running" | "interrupted"),
        "Task #{id} is in a session. Wait for it to end"
    );
    Ok(format!("entomatica/{id}"))
}

// Does `worktree` have a valid `.git` link belonging to `project`'s repository?
pub(crate) fn belongs_to_repo(project: &Path, worktree: &Path) -> Result<bool> {
    if worktree.join(".git").symlink_metadata().is_err() {
        return Ok(false);
    }
    Ok(top(worktree)? == worktree && common(worktree)? == common(project)?)
}

/// Has git let go of this folder? `git worktree remove` takes a folder's `.git` link and its own
/// record of the worktree even when a program with a file open there keeps it from deleting the
/// rest. What stays is a plain folder: no link, or one that names a record git no longer has.
fn let_go(project: &Path, worktree: &Path) -> Result<bool> {
    let link = worktree.join(".git");
    match link.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
        Ok(found) if !found.is_file() => return Ok(false),
        Ok(_) => {}
    }
    let text = fs::read_to_string(&link)?;
    let Some(target) = text.trim_end_matches(['\r', '\n']).strip_prefix("gitdir: ") else {
        return Ok(false);
    };
    let target = worktree.join(target);
    if target.try_exists()? {
        return Ok(false);
    }
    // Only a record of this repository counts. Another one may be on a drive that is away.
    let Some(records) = target.parent().filter(|dir| dir.file_name() == Some(OsStr::new("worktrees"))) else {
        return Ok(false);
    };
    let ours = common(project)?;
    Ok(records
        .parent()
        .and_then(|dir| dir.canonicalize().ok())
        .is_some_and(|dir| dir == ours))
}

/// The files in a folder git has let go of that its branch does not hold as they are: changed
/// ones, and new ones git does not ignore. The look is the one `git status` takes, through an
/// index of its own, so neither the project's index nor the folder is changed.
fn unsaved(project: &Path, worktree: &Path, branch: &str) -> Result<Vec<String>> {
    let ours = common(project)?;
    let place = scratch(&ours)?;
    let index = place.0.join("index");
    // Long paths are on because git otherwise passes over what is under one with a warning only.
    let run = |args: &[&str], input: &[u8], may_fail: bool| -> Result<std::process::Output> {
        let mut cmd = git(worktree);
        cmd.args(["-c", "core.sparseCheckout=false", "-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false"])
            .args(["-c", "core.longpaths=true", "-c", "core.safecrlf=false"])
            .args(args)
            .env("GIT_DIR", plain(&ours))
            .env("GIT_WORK_TREE", plain(worktree))
            .env("GIT_INDEX_FILE", plain(&place.0).join("index"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        // Dropped at once, so that git sees the end of it. The paths are written before anything
        // is read back: the one command given any prints nothing.
        child.stdin.take().context("Git took no input")?.write_all(input)?;
        let out = child.wait_with_output()?;
        ensure!(
            may_fail || out.status.success(),
            "Git could not compare {} with {branch}\n{}",
            plain(worktree).display(),
            said(&out)
        );
        Ok(out)
    };
    run(&["read-tree", &format!("refs/heads/{branch}")], b"", false)?;
    ensure!(index.is_file(), "Git made no index to compare {} with", plain(worktree).display());

    let mut found = Vec::new();
    // An ignore file that is gone already is read from the branch instead, which git does for an
    // entry marked skip-worktree. Without it, build output would look like new work.
    let mut gone = Vec::new();
    for entry in run(&["ls-files", "--stage", "-z"], b"", false)?.stdout.split(|byte| *byte == 0) {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let name = &entry[tab + 1..];
        let Ok(path) = std::str::from_utf8(name) else {
            continue;
        };
        if entry.starts_with(b"160000 ") {
            // Git does not look inside a submodule from here, so one with files in it is kept.
            if fs::read_dir(worktree.join(path)).is_ok_and(|mut dir| dir.next().is_some()) {
                found.push(path.to_owned());
            }
        } else if (path == ".gitignore" || path.ends_with("/.gitignore"))
            && worktree.join(path).symlink_metadata().is_err()
        {
            gone.extend_from_slice(name);
            gone.push(0);
        }
    }
    if !gone.is_empty() {
        run(&["update-index", "-z", "--skip-worktree", "--stdin"], &gone, false)?;
    }
    // It fails when a file differs, which is what the next command lists.
    run(&["update-index", "-q", "--refresh"], b"", true)?;
    for args in [
        // A file the branch has and the folder does not is one git had deleted already.
        &["diff-files", "--name-only", "--diff-filter=d", "-z"][..],
        &["ls-files", "--others", "--exclude-standard", "-z"][..],
    ] {
        let out = run(args, b"", false)?;
        // Git only warns about a folder or file it could not read, and what it did not read may
        // be somebody's work.
        ensure!(
            out.stderr.is_empty(),
            "Git could not read all of {}, so nothing more in it was deleted\n{}",
            plain(worktree).display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        found.extend(
            out.stdout
                .split(|byte| *byte == 0)
                .filter(|name| !name.is_empty())
                .map(|name| String::from_utf8_lossy(name).into_owned()),
        );
    }
    Ok(found)
}

// A new folder inside the repository's own .git, removed when it is dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scratch(inside: &Path) -> Result<Scratch> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |at| at.as_nanos());
    let dir = inside.join(format!("entomatica-compare-{}-{at}", std::process::id()));
    fs::create_dir(&dir)?;
    Ok(Scratch(dir))
}

/// Finish deleting a task's folder that git has let go of, when the task's branch holds everything
/// in it. Files git ignores go with it, as they do with `git worktree remove`. Returns whether
/// there was such a folder. One that holds anything else is left as it is, and the error names it.
/// An empty folder may stay, when a program such as a shell is in it: git can use it again.
pub(crate) fn clear_leftover(project: &Path, id: u32, branch: &str) -> Result<bool> {
    let worktree = folder(project, id);
    if !worktree.try_exists()? {
        return Ok(false);
    }
    local_dir(&worktree)?;
    if !let_go(project, &worktree)? || !branched(project, branch) {
        return Ok(false);
    }
    let shown = plain(&worktree);
    let kept = unsaved(project, &worktree, branch)?;
    ensure!(
        kept.is_empty(),
        "Task #{id}'s folder is no longer a Git worktree, and it holds files that {branch} does not have: {}{}. They were left where they are. Move what you want to keep out of {}, delete that folder, then try again",
        kept.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
        if kept.len() > 5 { ", ..." } else { "" },
        shown.display()
    );
    let mut last = None;
    for wait in [0u64, 350, 800] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        match fs::remove_dir_all(&worktree) {
            Ok(()) => last = None,
            Err(error) if error.kind() == io::ErrorKind::NotFound => last = None,
            Err(error) => last = Some(error),
        }
        if last.is_none() {
            break;
        }
    }
    let emptied = || fs::read_dir(&worktree).is_ok_and(|mut dir| dir.next().is_none());
    if let Some(error) = last.filter(|_| !emptied()) {
        bail!(
            "Task #{id}'s leftover folder could not be deleted, because a program still has something in it open. Its work is safe in {branch}. Close what has {} open, then try again\n{error}",
            shown.display()
        );
    }
    let _ = git(project).args(["worktree", "prune"]).output();
    Ok(true)
}

fn dirty_summary(worktree: &Path) -> String {
    let count = git(worktree)
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|line| !line.is_empty())
                .count()
        })
        .unwrap_or(0);
    if count == 0 {
        "working tree is clean".to_owned()
    } else {
        format!(
            "{count} uncommitted change{}",
            if count == 1 { "" } else { "s" }
        )
    }
}

// The task's own folder, checked to be this project's and still on the task's branch.
pub(crate) fn attached(project: &Path, id: u32, branch: &str) -> Result<PathBuf> {
    let worktree = folder(project, id);
    local_dir(&worktree)?;
    let shown = plain(&worktree);
    ensure!(
        worktree.join(".git").symlink_metadata().is_ok(),
        "Task #{id}'s worktree folder ({}) is missing its .git link (not a valid Git worktree). Inspect any leftover files there, remove the folder, and run  git worktree prune",
        shown.display()
    );
    ensure!(
        top(&worktree)? == worktree && common(&worktree)? == common(project)?,
        "Task #{id}'s folder ({}) does not belong to this Git repository. Inspect it before retrying",
        shown.display()
    );
    let sym = git(&worktree)
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()?;
    if !sym.status.success() {
        let sha = read_git(&worktree, &["rev-parse", "--short", "HEAD"])
            .unwrap_or_else(|_| "unknown".to_owned());
        bail!(
            "Task #{id}'s worktree is in detached HEAD at {sha} instead of branch '{branch}' ({}). Switch it back with: git -C \"{}\" checkout {branch}",
            dirty_summary(&worktree),
            shown.display()
        );
    }
    let actual = String::from_utf8_lossy(&sym.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    ensure!(
        actual == branch,
        "Task #{id}'s worktree is checked out on branch '{actual}' instead of '{branch}' ({}). Switch it back with: git -C \"{}\" checkout {branch}",
        dirty_summary(&worktree),
        shown.display()
    );
    Ok(worktree)
}

/// Bring an isolated task's branch into the branch the project is on, with optional human review
/// verdict/evidence for LongHoriZen capture. Nothing is committed for the user, nothing is pushed,
/// and the task's folder and branch stay.
pub fn merge_with_review(
    db: &mut Board,
    id: u32,
    verdict: Option<&str>,
    evidence: Option<&str>,
) -> Result<()> {
    let branch = settled(db, id)?;
    ensure!(
        folder(&db.project, id).try_exists()?,
        "Task #{id} has no folder. It has not been started, or it was discarded"
    );
    let worktree = attached(&db.project, id, &branch)?;
    let loose = read_git(&worktree, &["status", "--porcelain"])?;
    ensure!(
        loose.is_empty(),
        "Task #{id} has changes that are not committed, in {}. Commit or remove them there first.\n{loose}",
        plain(&worktree).display()
    );
    let onto = read_git(&db.project, &["symbolic-ref", "--short", "HEAD"])
        .context("The project folder is not on a branch")?;
    let already_merging = git(&db.project)
        .args(["rev-parse", "-q", "--verify", "MERGE_HEAD"])
        .output()?
        .status
        .success();
    ensure!(
        !already_merging,
        "A merge is already under way in the project folder. Finish or abort it first"
    );
    let merged = git(&db.project)
        .args(["merge", "--no-edit", &branch])
        .output()?;
    if !merged.status.success() {
        // Leave the project as it was found.
        let midway = git(&db.project)
            .args(["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .output()?
            .status
            .success();
        if midway {
            git(&db.project).args(["merge", "--abort"]).output()?;
        }
        bail!(
            "Git could not merge {branch} into {onto}. The project folder is as it was.\n{}",
            said(&merged)
        );
    }
    let head = read_git(&db.project, &["rev-parse", "--short", "HEAD"])?;
    db.record(id, "merge", &format!("{branch} into {onto} at {head}"))?;
    crate::horizon::capture_outcome_warn(db, id, "merged", verdict, evidence, Some(&worktree));
    println!("Merged {branch} into {onto} at {head}. Nothing was pushed. The task's folder and branch are still there.");
    Ok(())
}

/// Remove an isolated task's folder and branch. Git refuses to lose work that is not committed or
/// not merged, unless the user says to.
#[cfg(test)]
pub fn discard(db: &mut Board, id: u32, force: bool) -> Result<()> {
    discard_with_review(db, id, force, None, None)
}

/// Like [`discard`], with optional human review verdict/evidence for LongHoriZen capture.
pub fn discard_with_review(
    db: &mut Board,
    id: u32,
    force: bool,
    verdict: Option<&str>,
    evidence: Option<&str>,
) -> Result<()> {
    let branch = settled(db, id)?;
    let pre_worktree = Some(folder(&db.project, id));
    let cleared = clear_leftover(&db.project, id, &branch)?;
    if !cleared && folder(&db.project, id).try_exists()? {
        let worktree = if force {
            let wt = folder(&db.project, id);
            local_dir(&wt)?;
            ensure!(
                belongs_to_repo(&db.project, &wt)?,
                "Task #{id}'s folder ({}) is not a Git worktree of this repository. Inspect or remove it yourself",
                plain(&wt).display()
            );
            wt
        } else {
            attached(&db.project, id, &branch)?
        };
        let mut remove = git(&db.project);
        remove.args(["worktree", "remove"]);
        if force {
            remove.arg("--force");
        }
        let removed = remove
            .arg("--")
            .arg(format!(".entomatica/worktrees/{id}"))
            .output()?;
        ensure!(
            removed.status.success(),
            "Git kept the folder of task #{id}. Look at {}, or repeat with --force to lose what is not committed there.\n{}",
            plain(&worktree).display(),
            said(&removed)
        );
        let _ = git(&db.project).args(["worktree", "prune"]).output();
    }
    let exists = git(&db.project)
        .args(["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")])
        .output()?
        .status
        .success();
    if exists {
        let deleted = git(&db.project)
            .args(["branch", if force { "-D" } else { "-d" }, &branch])
            .output()?;
        if !deleted.status.success() {
            db.record(id, "discard", "folder removed, branch kept")?;
            bail!(
                "The folder is removed. Git kept branch {branch}, which is not merged. Merge it, or repeat with --force to lose it.\n{}",
                said(&deleted)
            );
        }
    }
    db.record(id, "discard", &branch)?;
    crate::horizon::capture_outcome_warn(
        db,
        id,
        "discarded",
        verdict,
        evidence,
        pre_worktree.as_deref(),
    );
    println!("Removed the folder and branch of task #{id}.");
    Ok(())
}

/// What a foreground session runs.
pub enum Program<'a> {
    /// A program the user named on this command line.
    Given(&'a OsStr, &'a [OsString]),
    /// The task's own provider, prepared for the given attempt before the task was taken, so that a
    /// task that cannot start is still queued.
    Planned(provider::Plan, u32),
}

fn launch(db: &Board, claim: &Claim, program: Program) -> Result<(Child, Option<String>, Option<crate::heard::Plan>)> {
    let cwd = plain(&checkout(&db.project, claim)?);
    eprintln!("Task #{}   |   {}", claim.id, cwd.display());
    let mut chosen = None;
    let mut heard = None;
    let mut command = match program {
        // The user's current invocation supplies the program and arguments.
        Program::Given(program, args) => {
            let mut command = Command::new(program);
            command
                .args(args)
                .envs(provider::identity(db, claim.id, claim.attempt));
            command
        }
        // The task's own provider. Its program is one of a fixed few, found by its full path. The
        // board supplies only the words it is told: prompt, model, effort, permission.
        Program::Planned(plan, attempt) => {
            ensure!(
                attempt == claim.attempt,
                "Task #{} changed while it was starting. Nothing was started. Try again",
                claim.id
            );
            if let Some(session) = &plan.session {
                db.set_session(claim.id, session)?;
            }
            chosen = plan.session;
            // Before the program starts, for its start is when its record may begin.
            heard = crate::heard::Plan::new(db, claim.id, &plan.args, &cwd);
            let mut command = Command::new(&plan.program);
            command.args(&plan.args).envs(plan.env);
            for name in plan.unset {
                command.env_remove(name);
            }
            command
        }
    };
    let child = command
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .context("Unable to start the requested program. Use its executable in your PATH")?;
    Ok((child, chosen, heard))
}

/// Before a start: a Claude conversation that closed before its first prompt was never saved, so
/// it cannot be resumed, and a panel asked for it opens an empty one the board does not know.
/// Forget it, so that this start opens a new one with the task's prompt. Only when the record
/// shows that nothing was said in it and no Claude folder has its file. On any doubt it is kept.
pub(crate) fn forget_unbegun(db: &mut Board, task: &Task) -> Result<bool> {
    if task.provider != "claude" || task.session.is_empty() || !db.unspoken(task.id)? || saved(&task.session) {
        return Ok(false);
    }
    db.forget_unbegun(task.id, &task.session)
}

// Whether any of the user's Claude folders has this conversation, under any project. A folder
// that cannot be read counts as having it.
fn saved(session: &str) -> bool {
    let (Ok(user), Ok(_)) = (home::user(), home::accounts()) else {
        return true;
    };
    let mut folders = vec![user.join(".claude")];
    folders.extend(
        crate::usage::sign_ins()
            .into_iter()
            .filter(|s| s.provider == "claude" && !s.dir.is_empty())
            .map(|s| PathBuf::from(s.dir)),
    );
    folders.iter().any(|folder| {
        let projects = match std::fs::read_dir(folder.join("projects")) {
            Ok(projects) => projects,
            Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
        };
        projects.into_iter().any(|project| match project {
            Ok(project) => crate::discover::claude_transcript_in(&project.path(), session).is_none_or(|file| file.try_exists().unwrap_or(true)),
            Err(_) => true,
        })
    })
}

/// Set a panel task aside for an editor to open. The provider's own extension starts the session.
/// This command only issues the ticket and the one-time key that lets the panel's wrapper adopt it:
/// `entomatica-claude` for Claude's panel, and for Antigravity's the `panel ID` owner that the
/// editor window runs.
pub fn ticket(db: &mut Board, id: u32) -> Result<u8> {
    let task = db.task(id)?;
    ensure!(
        matches!(task.provider.as_str(), "claude" | "codex" | "grok" | "antigravity"),
        "Only Claude's, Codex's, Grok's and Antigravity's panels are connected so far. Open task #{id} in a terminal the command holds with  entomatica edit {id} --place held"
    );
    crate::codex_panel::one_sign_in(&task.provider, &task.place, &task.account)?;
    let key = crate::wire::secret()?;
    home::key_put(&key, db, id)?;
    forget_unbegun(db, &task)?;
    let (id, _) = db.issue(Some(id), &key)?;
    let panel = match task.provider.as_str() {
        "claude" => "Claude Code's",
        "codex" => "Codex's",
        "grok" => "Grok's",
        _ => "Antigravity's",
    };
    println!(
        "Task #{id} is waiting for an editor to open it in {panel} panel. If none does within two minutes it returns to Queued. To return it now:  entomatica requeue {id}"
    );
    Ok(0)
}

pub fn run(db: &mut Board, chosen: Option<u32>, program: Program) -> Result<u8> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal(),
        "Run agents in a visible interactive terminal. Redirected sessions are disabled"
    );
    ensure!(
        !matches!(program, Program::Given(name, _) if name.is_empty()),
        "Specify a program after --"
    );
    // Ctrl+C reaches the child through the foreground terminal. Keep its owner alive to record exit.
    ctrlc::set_handler(|| {}).context("Could not set up interactive terminal control")?;
    // A terminal that closes is noticed, not obeyed at once, so that the end is recorded. Made
    // before the claim, so that it is dropped after it: the lock goes before the system is told
    // that the end is recorded.
    let _watch = ending::closing::watch();
    let claim = db.claim(chosen)?;
    // A stop the user asks for is looked for in the board while the program runs.
    if let Err(error) = db.listens(&claim, "terminal") {
        tell(&format!("Task #{}: the board cannot be told that this terminal takes a stop. {error:#}", claim.id));
    }
    let planned = matches!(program, Program::Planned(..));
    // How the terminal was set, to put back after a program that was ended could not.
    let kept = tty::Kept::now();
    let (mut child, session, heard) = match launch(db, &claim, program) {
        Ok(started) => started,
        Err(err) => {
            db.finished(&claim, None)
                .context("Start failed and the task needs manual resolution")?;
            let _ = start_failed(db, claim.id, format!("{err:#}").as_bytes(), None);
            return Err(err);
        }
    };
    if let Err(error) = db.running(&claim, child.id(), planned) {
        // A busy store cannot be allowed to orphan an already started session.
        tell(&format!("Could not display the PID. Keeping this terminal attached until exit. {error}"));
    }
    // A session that tells the board nothing itself is followed in its program's own record.
    let follower = heard.map(|plan| plan.follow(&db.project, claim.id, claim.attempt));
    let (code, end) = match ending::wait(db, &claim, &mut child, true) {
        Ok(waited) => waited,
        Err(e) => bail!("Cannot confirm that the program stopped. Inspect task #{} before resolving it. {e}", claim.id),
    };
    // The last of the program's own record is read while the board still has the session.
    drop(follower);
    match end {
        ending::End::Exited => db.finished(&claim, code)?,
        ending::End::Asked => {
            let _ = db.stepped(claim.id, claim.attempt, &Step { text: ending::STOPPED.to_owned(), fold: None });
            db.ended(&claim, code, Some("stopped: you asked with entomatica stop"))?;
        }
        ending::End::Closed => {
            // Closing the terminal was the user's own act: a stop, not a failure.
            db.stopping_as(&claim, "its terminal was closed")?;
            let _ = db.stepped(claim.id, claim.attempt, &Step { text: ending::CLOSED.to_owned(), fold: None });
            db.ended(&claim, code, Some("closed: its terminal was closed"))?;
        }
    }
    if let Some(session) = session {
        db.forget_failed(claim.id, &session)?;
    }
    // The board says the session is over, so give the task up at once.
    let id = claim.id;
    drop(claim);
    match end {
        // Nobody is left to read it.
        ending::End::Closed => {}
        ending::End::Asked => {
            if let Some(kept) = kept {
                kept.restore();
            }
            tell(&format!(
                "Task #{id} was stopped: you asked with  entomatica stop. Its program and what it started were ended. It is in Review. No changes were committed or merged."
            ));
        }
        ending::End::Exited if code == Some(0) => {
            tell(&format!("Task #{id} ready for review. No changes were committed or merged."));
        }
        ending::End::Exited => {
            let how = code.map_or_else(|| "with no exit code".to_owned(), |n| format!("with exit code {n}"));
            tell(&format!("Task #{id} exited {how}. Use requeue to retry explicitly."));
        }
    }
    Ok(code.and_then(|n| u8::try_from(n).ok()).unwrap_or(1))
}

// A line for the terminal that is never a failure: the terminal may have closed.
fn tell(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

/// Start a task in a terminal that a separate holder process owns, then show it here. The session
/// keeps running when this terminal or the editor closes. Come back with `attach`.
pub fn start(db: &mut Board, mut spec: Spec, detach: bool) -> Result<u8> {
    let here = io::stdin().is_terminal() && io::stdout().is_terminal();
    let (cols, rows) = tty::size().filter(|_| here).unwrap_or((120, 40));
    (spec.cols, spec.rows) = (cols, rows);
    let (shown, args) = program::line(Path::new(&spec.program), &spec.args)?;
    (spec.program, spec.args) = (shown, args);
    let asked = spec.id;

    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(db.state_dir().join("holders.log"))?;
    let mut holder = Command::new(std::env::current_exe()?);
    holder
        .arg("--project")
        .arg(plain(&db.project))
        .arg("__hold")
        .current_dir(plain(&db.project))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A console of its own, and none shared with this terminal: closing the terminal or
        // pressing Ctrl+C here must not reach the holder. The console has no window, and every
        // program the holder starts shares it. A holder with no console at all would give each
        // of them a new console, and a new window on the user's desktop.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        holder.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        // Windows hands a new process every handle marked for passing on, not only the three it
        // is given. A holder that kept this command's own output open would make whoever started
        // this command wait for the whole session before seeing it finish.
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
        }
        const PASS_ON: u32 = 1;
        for handle in [
            io::stdin().as_raw_handle(),
            io::stdout().as_raw_handle(),
            io::stderr().as_raw_handle(),
        ] {
            // SAFETY: these are this process's own standard handles. A missing one is ignored.
            unsafe {
                SetHandleInformation(handle.cast(), PASS_ON, 0);
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A session of its own, so that the terminal hanging up does not end the holder.
        // SAFETY: setsid is async-signal-safe and touches nothing shared with the parent.
        unsafe {
            holder.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let mut holder = holder
        .spawn()
        .context("Could not start the session holder")?;
    {
        let mut to = holder.stdin.take().context("No pipe to the holder")?;
        to.write_all(serde_json::to_string(&spec)?.as_bytes())?;
        to.write_all(b"\n")?;
    }
    // The holder's one line of news. Anything else a program wrote to the same pipe first is
    // passed over.
    let mut from = BufReader::new(holder.stdout.take().context("No pipe from the holder")?);
    let mut ready = None;
    let mut line = String::new();
    while ready.is_none() {
        line.clear();
        if from.read_line(&mut line)? == 0 {
            break;
        }
        ready = serde_json::from_str::<Ready>(line.trim()).ok();
    }
    let ready = ready.unwrap_or_else(|| Ready {
        error: "The session holder stopped before it could start. See .entomatica/holders.log"
            .into(),
        ..Ready::default()
    });
    if !ready.ok {
        if let Some(id) = asked {
            let _ = start_failed(db, id, ready.error.as_bytes(), None);
        }
        bail!("{}", ready.error);
    }
    if detach || !here {
        println!(
            "Task #{0} is running. Watch and type with  entomatica attach {0}",
            ready.id
        );
        return Ok(0);
    }
    attach::attach(db, ready.id)
}