use crate::board::{local_dir, Board, Claim, Step, Task};
use crate::hold::{Ready, Spec};
use crate::util::{path as upath, proc as uproc};
use crate::{attach, ending, home, program, provider, tty};
use anyhow::{bail, ensure, Context, Result};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Hand a program the ordinary drive path whenever it names the same folder as a `\\?\` path.
pub fn plain(path: &Path) -> PathBuf { upath::plain_path(path) }

/// Scrubbed, windowless git runner that resolves `plain(cwd)` once instead of per call.
pub(crate) struct Git { dir: PathBuf }
impl Git {
    pub(crate) fn new(cwd: &Path) -> Self { Self { dir: plain(cwd) } }
    pub(crate) fn cmd(&self) -> Command { uproc::git_cmd(&self.dir) }
    pub(crate) fn out(&self, args: &[&str]) -> Result<Output> { Ok(self.cmd().args(args).output()?) }
    pub(crate) fn ok(&self, args: &[&str]) -> bool { self.cmd().args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) }
    pub(crate) fn ask(&self, args: &[&str]) -> Option<String> {
        let out = self.cmd().args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_owned())
    }
    pub(crate) fn read(&self, args: &[&str]) -> Result<String> {
        let out = self.out(args)?;
        ensure!(out.status.success(), "Could not verify Git checkout in {}", self.dir.display());
        Ok(String::from_utf8(out.stdout)?.trim_end_matches(['\r', '\n']).to_owned())
    }
}

pub(crate) fn git(cwd: &Path) -> Command { uproc::git_cmd(cwd) }
pub(crate) fn read_git(cwd: &Path, args: &[&str]) -> Result<String> { Git::new(cwd).read(args) }
pub(crate) fn branched(project: &Path, branch: &str) -> bool { Git::new(project).ok(&["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")]) }
pub(crate) fn folder(project: &Path, id: u32) -> PathBuf { project.join(".entomatica").join("worktrees").join(id.to_string()) }
pub(crate) fn record_pid_start(db: &Board, task: u32, attempt: u32, pid: u32) {
    if let Some(start) = program::process_start(pid) {
        let val = serde_json::json!({ "pid": pid, "attempt": attempt, "start": start }).to_string();
        let _ = db.set_fact(task, "pid.start", &val);
    }
}

pub(crate) const TRANSCRIPT_READER: &str = "transcript.reader";

pub(crate) fn said(output: &Output) -> String {
    let (a, b) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    match (a.trim(), b.trim()) { ("", s) | (s, "") => s.to_owned(), (x, y) => format!("{x}\n{y}") }
}

/// Resolve the `.git` directory of a checkout root without spawning `git` when possible.
pub(crate) fn git_dir_fast(cwd: &Path) -> Option<PathBuf> {
    let dot = cwd.join(".git");
    let meta = dot.symlink_metadata().ok()?;
    if meta.is_dir() { Some(dot) }
    else if meta.is_file() { fs::read_to_string(&dot).ok()?.trim_end_matches(['\r', '\n']).strip_prefix("gitdir: ").map(|t| cwd.join(t)) }
    else { None }
}

/// Is a merge, rebase, cherry-pick, or revert under way? Checks gitdir directly (0 subprocesses).
pub(crate) fn midway(cwd: &Path) -> bool {
    const HEADS: [&str; 4] = ["MERGE_HEAD", "REBASE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"];
    git_dir_fast(cwd).or_else(|| Git::new(cwd).ask(&["rev-parse", "--absolute-git-dir"]).map(PathBuf::from))
        .is_some_and(|dir| HEADS.iter().any(|name| dir.join(name).exists()))
}

fn top(cwd: &Path) -> Result<PathBuf> { Ok(PathBuf::from(read_git(cwd, &["rev-parse", "--show-toplevel"])?).canonicalize()?) }
fn common(cwd: &Path) -> Result<PathBuf> { Ok(PathBuf::from(read_git(cwd, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?).canonicalize()?) }

/// The junctions and folder links below `dir`, none of them entered.
#[cfg(windows)]
fn folder_links(dir: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        read => read.with_context(|| format!("Could not look for links in {}", plain(dir).display()))?,
    };
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink_dir() { found.push(entry.path()); } else if kind.is_dir() { folder_links(&entry.path(), found)?; }
    }
    Ok(())
}

/// Take down the junctions in a task's folder before git removes it: Git for Windows goes through one
/// and deletes what it leads to, such as the main folder's `node_modules`. Files the task committed
/// through a junction are put in its place, so git still finds the folder clean. Without `force`, a
/// folder with uncommitted changes keeps its junctions, and what has changed is returned: git must
/// then not be asked to remove it.
pub(crate) fn release_links(worktree: &Path, force: bool) -> Result<Vec<String>> {
    #[cfg(windows)]
    {
        let mut links = Vec::new();
        folder_links(worktree, &mut links)?;
        if links.is_empty() { return Ok(Vec::new()); }
        if !force {
            let changed = crate::finish::loose(worktree)?;
            if !changed.is_empty() { return Ok(changed.into_iter().map(|(_, p)| p).collect()); }
        }
        let g = Git::new(worktree);
        for link in links {
            fs::remove_dir(&link).with_context(|| format!("Could not take down the link {}, so the folder was not removed", plain(&link).display()))?;
            if force { continue; }
            let rel = link.strip_prefix(worktree)?.to_string_lossy().replace('\\', "/");
            let run = |args: &[&str]| -> Result<Output> { Ok(g.cmd().env("GIT_LITERAL_PATHSPECS", "1").args(args).args(["--", &rel]).output()?) };
            if !run(&["ls-files", "-z"])?.stdout.is_empty() {
                let put = run(&["checkout", "-q"])?;
                ensure!(put.status.success(), "Git could not put back the files of {rel} in {}\n{}", plain(worktree).display(), said(&put));
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (worktree, force);
    Ok(Vec::new())
}

/// How to delete a task's branch. `-d` compares it with its copy on the remote when it has one, and so
/// keeps a branch whose work is all in the project's branch: that is asked here instead.
pub(crate) fn drop_flag(project: &Path, branch: &str) -> &'static str {
    if Git::new(project).ok(&["merge-base", "--is-ancestor", &format!("refs/heads/{branch}"), "HEAD"]) { "-D" } else { "-d" }
}

/// Files in the project folder that git ignores and that merging `branch` would replace without a word.
fn ignored_in_the_way(project: &Path, branch: &str) -> Vec<String> {
    let g = Git::new(project);
    let list = |filter: &str, of: &[&str]| -> Vec<String> {
        let args = [&["diff", "--name-only", "--no-renames", "-z", filter][..], of].concat();
        g.ask(&args).unwrap_or_default().split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect()
    };
    let absent: std::collections::HashSet<String> = list("--diff-filter=A", &["HEAD", branch]).into_iter().collect();
    let mut seen = std::collections::HashSet::new();
    let candidates: Vec<String> = list("--diff-filter=d", &[&format!("HEAD...{branch}")]).into_iter().filter(|p| absent.contains(p)).filter_map(|path| {
        // What is there now may be a file where the branch has a folder.
        let ends = path.match_indices('/').map(|(at, _)| at).chain([path.len()]);
        ends.map(|end| &path[..end]).find(|p| project.join(p).symlink_metadata().is_ok_and(|m| p.len() == path.len() || !m.is_dir())).map(str::to_owned)
    }).filter(|p| seen.insert(p.clone())).collect();
    if candidates.is_empty() { return Vec::new(); }
    let mut cmd = g.cmd();
    cmd.args(["check-ignore", "--stdin", "-z"]);
    let stdin_data = candidates.join("\0").into_bytes();
    let Ok(run) = crate::util::proc::run_with_timeout(&mut cmd, Some(&stdin_data), std::time::Duration::from_secs(15), 4 << 20) else {
        return candidates.into_iter().filter(|p| g.ok(&["check-ignore", "-q", "--", p])).collect();
    };
    if run.timed_out || !matches!(run.exit_code, Some(0) | Some(1)) {
        return candidates.into_iter().filter(|p| g.ok(&["check-ignore", "-q", "--", p])).collect();
    }
    if run.exit_code == Some(1) { return Vec::new(); }
    let ignored: std::collections::HashSet<String> = String::from_utf8_lossy(&run.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    candidates.into_iter().filter(|p| ignored.contains(p)).collect()
}

/// Merge a task's branch in the project folder itself, or leave that folder as it was.
pub(crate) fn merge_in_project(project: &Path, branch: &str, onto: &str) -> Result<()> {
    let (g, lost) = (Git::new(project), ignored_in_the_way(project, branch));
    ensure!(lost.is_empty(), "{branch} adds files that are in the project folder already, where Git ignores them, so merging would replace them: {}. Move them away first. The project folder was not touched", lost.join(", "));
    // A user's `merge.ff=only` is about pulls, and would refuse every task once the project has moved on.
    let only = g.ask(&["config", "--get", "merge.ff"]).is_some_and(|v| v == "only");
    // The tree a merge of two sides should end with, to know what git wrote if it stops half way.
    let tree = if g.ok(&["merge-base", "--is-ancestor", "HEAD", branch]) { None } else {
        let out = g.out(&["merge-tree", "--write-tree", "--no-messages", "HEAD", branch])?;
        String::from_utf8_lossy(&out.stdout).lines().next().map(str::to_owned).filter(|t| !t.is_empty())
    };
    let undo = crate::finish::Undo::note(project, tree.as_deref().unwrap_or(branch))?;
    let merged = g.out(&[&["merge", "--no-edit"][..], if only { &["--ff"] } else { &[] }, &[branch]].concat())?;
    if merged.status.success() { return Ok(()); }
    if midway(project) { let _ = g.out(&["merge", "--abort"]); }
    bail!("Git could not merge {branch} into {onto}. The project folder {}\n{}", undo.back(project), said(&merged))
}

pub(crate) fn remove_worktree(project: &Path, id: u32, force: bool) -> Result<Output> {
    let (g, rel, worktree) = (Git::new(project), format!(".entomatica/worktrees/{id}"), folder(project, id));
    let changed = release_links(&worktree, force)?;
    ensure!(changed.is_empty(), "These files in {} are not committed: {}", plain(&worktree).display(), changed.join(", "));
    let out = if force { g.out(&["worktree", "remove", "--force", "--", &rel])? } else { g.out(&["worktree", "remove", "--", &rel])? };
    if out.status.success() { let _ = g.out(&["worktree", "prune"]); }
    Ok(out)
}

pub(crate) fn remove_worktree_and_branch(project: &Path, id: u32, branch: Option<&str>, force: bool) {
    let (g, wt) = (Git::new(project), folder(project, id));
    let _ = remove_worktree(project, id, force);
    if force && wt.symlink_metadata().is_ok() { let _ = fs::remove_dir_all(&wt); }
    let _ = g.out(&["worktree", "prune"]);
    if let Some(b) = branch.filter(|b| branched(project, b)) { let _ = g.out(&["branch", if force { "-D" } else { drop_flag(project, b) }, "--", b]); }
}

pub fn checkout(project: &Path, claim: &Claim) -> Result<PathBuf> {
    if !claim.isolated { return Ok(project.to_path_buf()); }
    ensure!(top(project)? == project, "Isolated tasks need a Git project root with an existing commit");
    let parent = project.join(".entomatica").join("worktrees");
    if !parent.try_exists()? { fs::create_dir_all(&parent)?; }
    local_dir(&parent)?;
    let (worktree, branch) = (parent.join(claim.id.to_string()), format!("entomatica/{}", claim.id));
    if (claim.attempt > 1 && clear_leftover(project, claim.id, &branch)?) || !worktree.try_exists()? {
        let (path, before, g) = (format!(".entomatica/worktrees/{}", claim.id), branched(project, &branch), Git::new(project));
        let added = if claim.attempt > 1 && before {
            g.out(&["worktree", "add", "--", &path, &branch])?
        } else {
            let base = claim.parent.map(|p| format!("entomatica/{p}")).filter(|p| branched(project, p)).unwrap_or_else(|| "HEAD".to_owned());
            g.out(&["worktree", "add", "-b", &branch, "--", &path, &base])?
        };
        if !added.status.success() {
            remove_worktree_and_branch(project, claim.id, (!before).then_some(branch.as_str()), true);
            bail!("Git could not create the folder for {branch}. What the attempt left was removed{}. No fallback to the main checkout\n{}",
                if before { ", and the branch that was already there is untouched" } else { "" }, String::from_utf8_lossy(&added.stderr).trim());
        }
    }
    // A session that works on a pull request leaves its folder on that branch, and goes on there.
    let worktree = own_folder(project, claim.id)?;
    let own = Git::new(&worktree).ask(&["symbolic-ref", "--short", "HEAD"]).as_deref() == Some(branch.as_str());
    ensure!(own || claim.attempt > 1, "Task #{}'s folder is not on {branch}, and the task has not run before", claim.id);
    // Safe turn-boundary sync: when resuming an existing clean worktree, bring in newer commits
    // from the project's branch only if a zero-touch merge-tree precheck shows zero conflicts.
    if own && claim.attempt > 1 {
        let _ = crate::conflicts::try_sync_clean_worktree(project, &worktree, &branch);
    }
    Ok(worktree)
}

pub(crate) fn transcript(db: &Board, id: u32) -> Option<(crate::transcripts::ProviderKind, PathBuf)> {
    let (provider, conversation, account, isolated) = db.transcript_source(id).ok()??;
    let kind = crate::transcripts::ProviderKind::of(&provider)?;
    if let Some(p) = db.fact(id, "transcript.path").ok().flatten().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) { return Some((kind, PathBuf::from(p))); }
    if provider != "claude" || conversation.is_empty() { return None; }
    let cwd = plain(&if isolated { folder(&db.project, id) } else { db.project.clone() });
    Some((kind, crate::discover::claude_transcript_path(&home::claude_dir(&account)?, &cwd.to_string_lossy(), &conversation)?))
}

pub(crate) fn start_failed(db: &Board, id: u32, output: &[u8], exit: Option<i32>) -> Result<Option<String>> {
    let Some(line) = crate::limits::billing_at_start(output, exit) else { return Ok(None) };
    db.billing_at_start(id, &line)?;
    Ok(Some(line))
}

pub(crate) fn settled(db: &mut Board, id: u32) -> Result<String> {
    let task = db.task(id)?;
    ensure!(task.isolated, "Task #{id} works in the project folder itself. It has no branch of its own");
    ensure!(!matches!(task.state.as_str(), "starting" | "running" | "interrupted"), "Task #{id} is in a session. Wait for it to end");
    Ok(format!("entomatica/{id}"))
}

pub(crate) fn belongs_to_repo(project: &Path, worktree: &Path) -> Result<bool> {
    Ok(worktree.join(".git").symlink_metadata().is_ok() && top(worktree)? == worktree && common(worktree)? == common(project)?)
}

fn let_go(project: &Path, worktree: &Path) -> Result<bool> {
    let link = worktree.join(".git");
    match link.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
        Ok(f) if !f.is_file() => return Ok(false),
        Ok(_) => {}
    }
    let text = fs::read_to_string(&link)?;
    let Some(target) = text.trim_end_matches(['\r', '\n']).strip_prefix("gitdir: ").map(|t| worktree.join(t)) else { return Ok(false) };
    if target.try_exists()? { return Ok(false); }
    let Some(records) = target.parent().filter(|d| d.file_name() == Some(OsStr::new("worktrees"))) else { return Ok(false) };
    let ours = common(project)?;
    Ok(records.parent().and_then(|d| d.canonicalize().ok()).is_some_and(|d| d == ours))
}

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);
struct Scratch(PathBuf);
impl Drop for Scratch { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

fn scratch(inside: &Path) -> Result<Scratch> {
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = inside.join(format!("entomatica-compare-{}-{at}-{}", std::process::id(), SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir(&dir)?;
    Ok(Scratch(dir))
}

fn unsaved(project: &Path, worktree: &Path, branch: &str) -> Result<Vec<String>> {
    let ours = common(project)?;
    let place = scratch(&ours)?;
    let (g, plain_ours, plain_wt, plain_idx) = (Git::new(worktree), plain(&ours), plain(worktree), plain(&place.0).join("index"));
    let run = |args: &[&str], input: &[u8], may_fail: bool| -> Result<Output> {
        let mut child = g.cmd()
            .args(["-c", "core.sparseCheckout=false", "-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false", "-c", "core.longpaths=true", "-c", "core.safecrlf=false"])
            .args(args).env("GIT_DIR", &plain_ours).env("GIT_WORK_TREE", &plain_wt).env("GIT_INDEX_FILE", &plain_idx)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        child.stdin.take().context("Git took no input")?.write_all(input)?;
        let out = child.wait_with_output()?;
        ensure!(may_fail || out.status.success(), "Git could not compare {} with {branch}\n{}", plain_wt.display(), said(&out));
        Ok(out)
    };
    run(&["read-tree", &format!("refs/heads/{branch}")], b"", false)?;
    ensure!(place.0.join("index").is_file(), "Git made no index to compare {} with", plain_wt.display());
    let (mut found, mut gone) = (Vec::new(), Vec::new());
    for entry in run(&["ls-files", "--stage", "-z"], b"", false)?.stdout.split(|&b| b == 0) {
        let Some(tab) = entry.iter().position(|&b| b == b'\t') else { continue };
        let name = &entry[tab + 1..];
        let Ok(path) = std::str::from_utf8(name) else { continue };
        if entry.starts_with(b"160000 ") {
            if fs::read_dir(worktree.join(path)).is_ok_and(|mut d| d.next().is_some()) { found.push(path.to_owned()); }
        } else if (path == ".gitignore" || path.ends_with("/.gitignore")) && worktree.join(path).symlink_metadata().is_err() {
            gone.extend_from_slice(name);
            gone.push(0);
        }
    }
    if !gone.is_empty() { run(&["update-index", "-z", "--skip-worktree", "--stdin"], &gone, false)?; }
    run(&["update-index", "-q", "--refresh"], b"", true)?;
    for args in [&["diff-files", "--name-only", "--diff-filter=d", "-z"][..], &["ls-files", "--others", "--exclude-standard", "-z"][..]] {
        let out = run(args, b"", false)?;
        ensure!(out.stderr.is_empty(), "Git could not read all of {}, so nothing more in it was deleted\n{}", plain_wt.display(), String::from_utf8_lossy(&out.stderr).trim());
        found.extend(out.stdout.split(|&b| b == 0).filter(|n| !n.is_empty()).map(|n| String::from_utf8_lossy(n).into_owned()));
    }
    Ok(found)
}

pub(crate) fn clear_leftover(project: &Path, id: u32, branch: &str) -> Result<bool> {
    let worktree = folder(project, id);
    if !worktree.try_exists()? { return Ok(false); }
    local_dir(&worktree)?;
    if !let_go(project, &worktree)? || !branched(project, branch) { return Ok(false); }
    let (shown, kept) = (plain(&worktree), unsaved(project, &worktree, branch)?);
    let nothing_unsaved = |kept: Vec<String>| -> Result<()> {
        ensure!(kept.is_empty(),
            "Task #{id}'s folder is no longer a Git worktree, and it holds files that {branch} does not have: {}{}. They were left where they are. Move what you want to keep out of {}, delete that folder, then try again",
            kept.iter().take(5).cloned().collect::<Vec<_>>().join(", "), if kept.len() > 5 { ", ..." } else { "" }, shown.display());
        Ok(())
    };
    nothing_unsaved(kept)?;
    let mut last = None;
    for wait in [0u64, 350, 800] {
        if wait > 0 {
            std::thread::sleep(Duration::from_millis(wait));
            // Something may have been saved there meanwhile.
            nothing_unsaved(unsaved(project, &worktree, branch)?)?;
        }
        match fs::remove_dir_all(&worktree) {
            Ok(()) => { last = None; break; }
            Err(e) if e.kind() == io::ErrorKind::NotFound => { last = None; break; }
            Err(e) => last = Some(e),
        }
    }
    if let Some(err) = last.filter(|_| !fs::read_dir(&worktree).is_ok_and(|mut d| d.next().is_none())) {
        bail!("Task #{id}'s leftover folder could not be deleted, because a program still has something in it open. Its work is safe in {branch}. Close what has {} open, then try again\n{err}", shown.display());
    }
    let _ = Git::new(project).out(&["worktree", "prune"]);
    Ok(true)
}

fn dirty_summary(worktree: &Path) -> String {
    match Git::new(worktree).ask(&["status", "--porcelain"]).map_or(0, |s| s.lines().filter(|l| !l.is_empty()).count()) {
        0 => "working tree is clean".into(),
        1 => "1 uncommitted change".into(),
        n => format!("{n} uncommitted changes"),
    }
}

/// The task's folder, once it is known to be a checkout of this repository, on whatever branch it is.
pub(crate) fn own_folder(project: &Path, id: u32) -> Result<PathBuf> {
    let worktree = folder(project, id);
    local_dir(&worktree)?;
    let shown = plain(&worktree);
    ensure!(worktree.join(".git").symlink_metadata().is_ok(), "Task #{id}'s worktree folder ({}) is missing its .git link (not a valid Git worktree). Inspect any leftover files there, remove the folder, and run  git worktree prune", shown.display());
    ensure!(top(&worktree)? == worktree && common(&worktree)? == common(project)?, "Task #{id}'s folder ({}) does not belong to this Git repository. Inspect it before retrying", shown.display());
    Ok(worktree)
}

pub(crate) fn attached(project: &Path, id: u32, branch: &str) -> Result<PathBuf> {
    let worktree = own_folder(project, id)?;
    let (shown, g) = (plain(&worktree), Git::new(&worktree));
    let Some(actual) = g.ask(&["symbolic-ref", "--short", "HEAD"]) else {
        let sha = g.ask(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
        bail!("Task #{id}'s worktree is in detached HEAD at {sha} instead of branch '{branch}' ({}). Keep any commits made there first, with: git -C \"{}\" switch -c NAME", dirty_summary(&worktree), shown.display());
    };
    ensure!(actual == branch, "Task #{id}'s worktree is checked out on branch '{actual}' instead of '{branch}' ({}). With all of it committed there, switch it back with: git -C \"{}\" checkout {branch}", dirty_summary(&worktree), shown.display());
    Ok(worktree)
}

/// Where a session left its folder when that is not the task's own branch, as with a pull request's.
pub(crate) struct Away { pub on: Option<String>, sha: String, unpushed: u32 }

impl Away {
    fn name(&self) -> String { self.on.clone().unwrap_or_else(|| format!("commit {}", self.sha.get(..8).unwrap_or(&self.sha))) }
    /// What the user has to know about it: Finish and Discard deal with the task's own branch alone.
    pub(crate) fn note(&self) -> String {
        let left = match self.unpushed { 0 => "all of it is on a remote".to_owned(), 1 => "1 commit there is on no remote".to_owned(), n => format!("{n} commits there are on no remote") };
        match &self.on {
            Some(on) => format!("Its folder was on {on}, which is kept and was not merged; {left}"),
            None => format!("Its folder was at {}, which another branch holds and which was not merged; {left}", self.name()),
        }
    }
}

/// `attached`, and also a folder that its session left on another branch, when nothing there can be
/// lost with the folder: all of it is committed, and a branch holds the commits.
pub(crate) fn attached_or_away(project: &Path, id: u32, branch: &str) -> Result<(PathBuf, Option<Away>)> {
    let worktree = own_folder(project, id)?;
    let g = Git::new(&worktree);
    let on = g.ask(&["symbolic-ref", "--short", "HEAD"]);
    if on.as_deref() == Some(branch) { return Ok((worktree, None)); }
    let rebasing = git_dir_fast(&worktree).is_some_and(|d| ["rebase-merge", "rebase-apply"].iter().any(|n| d.join(n).exists()));
    let clean = !rebasing && !midway(&worktree) && g.ask(&["status", "--porcelain"]).is_some_and(|s| s.is_empty());
    let held = on.is_some() || g.ask(&["for-each-ref", "--count=1", "--contains", "HEAD", "--format=%(refname)", "refs/heads", "refs/remotes"]).is_some_and(|s| !s.is_empty());
    let unpushed = g.ask(&["rev-list", "--count", "HEAD", "--not", "--remotes"]).and_then(|n| n.parse().ok());
    match (g.ask(&["rev-parse", "HEAD"]), unpushed) {
        (Some(sha), Some(unpushed)) if clean && held => Ok((worktree, Some(Away { on, sha, unpushed }))),
        // Its error says where the folder is, and what is loose there.
        _ => attached(project, id, branch).map(|w| (w, None)),
    }
}

/// Put such a folder back on the task's own branch. A file that only the other branch ignores would
/// count as the task's work there, so the folder then goes back to where it was.
pub(crate) fn come_home(worktree: &Path, branch: &str, away: &Away) -> Result<()> {
    let g = Git::new(worktree);
    let switched = g.out(&["checkout", "-q", branch, "--"])?;
    ensure!(switched.status.success(), "Git could not switch the task's folder from {} to {branch}\n{}", away.name(), said(&switched));
    let loose = g.read(&["status", "--porcelain"])?;
    if loose.is_empty() { return Ok(()); }
    let back = match &away.on { Some(on) => g.out(&["checkout", "-q", on, "--"])?, None => g.out(&["checkout", "-q", "--detach", &away.sha])? };
    ensure!(back.status.success(), "Git could not switch the task's folder back to {}\n{}", away.name(), said(&back));
    bail!("{} ignores files that {branch} does not, so they would be taken for the task's work. Move or delete them in {}:\n{loose}", away.name(), plain(worktree).display())
}

pub fn merge_with_review(db: &mut Board, id: u32, verdict: Option<&str>, evidence: Option<&str>) -> Result<()> {
    let branch = settled(db, id)?;
    ensure!(folder(&db.project, id).try_exists()?, "Task #{id} has no folder. It has not been started, or it was discarded");
    let worktree = attached(&db.project, id, &branch)?;
    let loose = read_git(&worktree, &["status", "--porcelain"])?;
    ensure!(loose.is_empty(), "Task #{id} has changes that are not committed, in {}. Commit or remove them there first.\n{loose}", plain(&worktree).display());
    let g = Git::new(&db.project);
    let onto = g.read(&["symbolic-ref", "--short", "HEAD"]).context("The project folder is not on a branch")?;
    ensure!(!midway(&db.project), "A merge is already under way in the project folder. Finish or abort it first");
    merge_in_project(&db.project, &branch, &onto)?;
    let head = g.read(&["rev-parse", "--short", "HEAD"])?;
    db.record(id, "merge", &format!("{branch} into {onto} at {head}"))?;
    crate::horizon::capture_outcome_warn(db, id, "merged", verdict, evidence, Some(&worktree));
    println!("Merged {branch} into {onto} at {head}. Nothing was pushed. The task's folder and branch are still there.");
    Ok(())
}

#[cfg(test)]
pub fn discard(db: &mut Board, id: u32, force: bool) -> Result<()> { discard_with_review(db, id, force, None, None) }

pub fn discard_with_review(db: &mut Board, id: u32, force: bool, verdict: Option<&str>, evidence: Option<&str>) -> Result<()> {
    let (branch, wt) = (settled(db, id)?, folder(&db.project, id));
    let (mut captured, mut left) = (false, None);
    if !clear_leftover(&db.project, id, &branch)? && wt.try_exists()? {
        let checked = if force {
            local_dir(&wt)?;
            ensure!(belongs_to_repo(&db.project, &wt)?, "Task #{id}'s folder ({}) is not a Git worktree of this repository. Inspect or remove it yourself", plain(&wt).display());
            wt.clone()
        } else {
            let (at, away) = attached_or_away(&db.project, id, &branch)?;
            left = away.map(|a| a.note());
            at
        };
        let can_capture_before = force || (
            Git::new(&checked).ask(&["status", "--porcelain"]).is_some_and(|s| s.is_empty())
                && (!branched(&db.project, &branch) || Git::new(&db.project).ok(&["merge-base", "--is-ancestor", &format!("refs/heads/{branch}"), "HEAD"]))
        );
        if can_capture_before {
            crate::horizon::capture_outcome_warn(db, id, "discarded", verdict, evidence, Some(checked.as_path()));
            captured = true;
        }
        let removed = remove_worktree(&db.project, id, force)?;
        ensure!(removed.status.success(), "Git kept the folder of task #{id}. Look at {}, or repeat with --force to lose what is not committed there.\n{}", plain(&checked).display(), said(&removed));
    }
    if branched(&db.project, &branch) {
        let deleted = Git::new(&db.project).out(&["branch", if force { "-D" } else { drop_flag(&db.project, &branch) }, "--", &branch])?;
        if !deleted.status.success() {
            db.record(id, "discard", "folder removed, branch kept")?;
            bail!("The folder is removed. Git kept branch {branch}, which is not merged. Merge it, or repeat with --force to lose it.\n{}", said(&deleted));
        }
    }
    db.record(id, "discard", &branch)?;
    if !captured {
        crate::horizon::capture_outcome_warn(db, id, "discarded", verdict, evidence, None);
    }
    println!("Removed the folder and branch of task #{id}.{}", left.map_or_else(String::new, |n| format!(" {n}.")));
    Ok(())
}

pub enum Program<'a> { Given(&'a OsStr, &'a [OsString]), Planned(provider::Plan, u32) }

fn maybe_apply_linux_cgroup_limit(db: &Board, task_id: Option<u32>, prog: PathBuf, args: Vec<String>) -> (PathBuf, Vec<String>) {
    #[cfg(target_os = "linux")]
    {
        let prov = task_id.and_then(|id| db.provider(id).ok()).unwrap_or_default();
        let pref = db.pref(crate::wsl::MEMORY_LIMITS_PREF).ok().flatten();
        if let Some(mb) = crate::wsl::resolve_board_memory_limit_mb(pref.as_deref(), &prov) {
            if let Some(wrapped) = crate::wsl::systemd_memory_wrap(&prog, &args, mb) {
                return wrapped;
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (db, task_id);
    (prog, args)
}

fn launch(db: &Board, claim: &Claim, program: Program) -> Result<(Child, Option<String>, Option<crate::heard::Plan>)> {
    let cwd = plain(&checkout(&db.project, claim)?);
    eprintln!("Task #{}   |   {}", claim.id, cwd.display());
    let (mut chosen, mut heard) = (None, None);
    let mut cmd = match program {
        Program::Given(prog, args) => { let mut c = Command::new(prog); c.args(args).envs(provider::identity(db, claim.id, claim.attempt)); c }
        Program::Planned(plan, attempt) => {
            ensure!(attempt == claim.attempt, "Task #{} changed while it was starting. Nothing was started. Try again", claim.id);
            if let Some(s) = &plan.session { db.set_session(claim.id, s)?; }
            chosen = plan.session;
            heard = crate::heard::Plan::new(db, claim.id, &plan.args, &cwd);
            let (prog, args) = maybe_apply_linux_cgroup_limit(db, Some(claim.id), plan.program, plan.args);
            let mut c = Command::new(&prog);
            c.args(&args).envs(plan.env);
            for name in plan.unset { c.env_remove(name); }
            c
        }
    };
    let child = cmd.current_dir(cwd).stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit())
        .spawn().context("Unable to start the requested program. Use its executable in your PATH")?;
    Ok((child, chosen, heard))
}

pub(crate) fn forget_unbegun(db: &mut Board, task: &Task) -> Result<bool> {
    if task.provider != "claude" || task.session.is_empty() || !db.unspoken(task.id)? || saved(&task.session) { return Ok(false); }
    db.forget_unbegun(task.id, &task.session)
}

fn saved(session: &str) -> bool {
    let (Ok(user), Ok(accounts)) = (home::user(), home::all_accounts()) else { return true };
    let mut folders = vec![user.join(".claude")];
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        folders.push(PathBuf::from(dir));
    }
    for a in accounts.into_iter().filter(|a| a.provider == "claude" && !a.dir.is_empty()) {
        let p = PathBuf::from(a.dir);
        if !folders.contains(&p) { folders.push(p); }
    }
    folders.iter().any(|folder| match fs::read_dir(folder.join("projects")) {
        Ok(projects) => projects.into_iter().any(|p| p.map_or(true, |p| crate::discover::claude_transcript_in(&p.path(), session).is_none_or(|f| f.try_exists().unwrap_or(true)))),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    })
}

fn sweep_orphan_keys() {
    const ORPHAN_AGE: Duration = Duration::from_secs(300);
    let Ok(dir) = home::folder("keys") else { return };
    let Ok(entries) = fs::read_dir(&dir) else { return };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        if name.len() != 32 || !name.bytes().all(|b| b.is_ascii_hexdigit()) { continue; }
        let Ok(meta) = entry.path().symlink_metadata() else { continue };
        if meta.is_file() && meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age > ORPHAN_AGE) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn ticket(db: &mut Board, id: u32) -> Result<u8> {
    let task = db.task(id)?;
    ensure!(matches!(task.provider.as_str(), "claude" | "codex" | "grok" | "antigravity"), "Only Claude's, Codex's, Grok's and Antigravity's panels are connected so far. Open task #{id} in a terminal the command holds with  entomatica edit {id} --place held");
    provider::one_sign_in(&task.provider, &task.place, &task.account)?;
    sweep_orphan_keys();
    let key = crate::wire::secret()?;
    home::key_put(&key, db, id)?;
    let (id, _) = match db.issue(Some(id), &key) {
        Ok(v) => v,
        Err(e) => {
            if let Ok(dir) = home::folder("keys") { let _ = fs::remove_file(dir.join(&key)); }
            return Err(e);
        }
    };
    forget_unbegun(db, &task)?;
    let panel = match task.provider.as_str() { "claude" => "Claude Code's", "codex" => "Codex's", "grok" => "Grok's", _ => "Antigravity's" };
    println!("Task #{id} is waiting for an editor to open it in {panel} panel. If none does within two minutes it returns to Queued. To return it now:  entomatica requeue {id}");
    Ok(0)
}

fn tell(line: &str) { let _ = writeln!(io::stderr(), "{line}"); }

pub fn run(db: &mut Board, chosen: Option<u32>, program: Program) -> Result<u8> {
    ensure!(io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal(), "Run agents in a visible interactive terminal. Redirected sessions are disabled");
    ensure!(!matches!(program, Program::Given(name, _) if name.is_empty()), "Specify a program after --");
    ctrlc::set_handler(|| {}).context("Could not set up interactive terminal control")?;
    let _watch = ending::closing::watch();
    let claim = db.claim(chosen)?;
    if let Err(e) = db.listens(&claim, "terminal") { tell(&format!("Task #{}: the board cannot be told that this terminal takes a stop. {e:#}", claim.id)); }
    let (planned, kept) = (matches!(program, Program::Planned(..)), tty::Kept::now());
    let (mut child, session, heard) = match launch(db, &claim, program) {
        Ok(s) => s,
        Err(err) => {
            db.finished(&claim, None).context("Start failed and the task needs manual resolution")?;
            let _ = start_failed(db, claim.id, format!("{err:#}").as_bytes(), None);
            return Err(err);
        }
    };
    if let Err(e) = db.running(&claim, child.id(), planned) { tell(&format!("Could not display the PID. Keeping this terminal attached until exit. {e}")); }
    record_pid_start(db, claim.id, claim.attempt, child.id());
    let watching = crate::procs::watch(db, claim.id, claim.attempt, child.id(), false);
    let follower = heard.map(|p| p.with_pid(child.id()).follow(&db.project, claim.id, claim.attempt));
    let (exit, end) = ending::wait(db, &claim, &mut child, true, |_| ())
        .map_err(|e| anyhow::anyhow!("Cannot confirm that the program stopped. Inspect task #{} before resolving it. {e}", claim.id))?;
    drop(follower);
    drop(watching);
    match end {
        ending::End::Exited => db.ended_with_signal(&claim, exit.code, exit.signal.as_deref(), None)?,
        ending::End::Asked => {
            let _ = db.stepped(claim.id, claim.attempt, &Step { text: ending::STOPPED.to_owned(), fold: None });
            db.ended(&claim, exit.code, Some("stopped: you asked with entomatica stop"))?;
        }
        ending::End::Closed => {
            db.stopping_as(&claim, "its terminal was closed")?;
            let _ = db.stepped(claim.id, claim.attempt, &Step { text: ending::CLOSED.to_owned(), fold: None });
            db.ended(&claim, exit.code, Some("closed: its terminal was closed"))?;
        }
    }
    if let Some(session) = session { db.forget_failed(claim.id, &session)?; }
    let id = claim.id;
    drop(claim);
    match end {
        ending::End::Closed => {}
        ending::End::Asked => {
            if let Some(kept) = kept { kept.restore(); }
            tell(&format!("Task #{id} was stopped: you asked with  entomatica stop. Its program and what it started were ended. It is in Review. No changes were committed or merged."));
        }
        ending::End::Exited if exit.code == Some(0) => tell(&format!("Task #{id} ready for review. No changes were committed or merged.")),
        ending::End::Exited => {
            if let Some(kept) = kept { kept.restore(); }
            let how = match (exit.code, exit.signal.as_deref()) {
                (Some(n), _) => format!("with exit code {n}"),
                (None, Some(sig)) => format!("after being killed by {sig}"),
                (None, None) => "with no exit code".into(),
            };
            tell(&format!("Task #{id} exited {how}. Use requeue to retry explicitly."));
        }
    }
    Ok(exit.code.and_then(|n| u8::try_from(n).ok()).unwrap_or(1))
}

pub fn start(db: &mut Board, mut spec: Spec, detach: bool) -> Result<u8> {
    const MAX_HOLDERS_LOG_BYTES: u64 = 2 * 1024 * 1024;
    // No window, a process group of its own, and out of the job of the panel whose session starts
    // it: that job ends all it holds with the panel, and this task goes on after it.
    #[cfg(windows)] const HOLDER_FLAGS: u32 = 0x0800_0000 | 0x200;
    #[cfg(windows)] const BREAKAWAY: u32 = 0x0100_0000;
    let here = io::stdin().is_terminal() && io::stdout().is_terminal();
    (spec.cols, spec.rows) = tty::size().filter(|_| here).unwrap_or((120, 40));
    (spec.program, spec.args) = program::line(Path::new(&spec.program), &spec.args)?;
    let (wrapped_prog, wrapped_args) = maybe_apply_linux_cgroup_limit(db, spec.id, PathBuf::from(&spec.program), spec.args);
    spec.program = wrapped_prog.to_string_lossy().into_owned();
    spec.args = wrapped_args;
    let (asked, proj) = (spec.id, plain(&db.project));
    let log_path = db.state_dir().join("holders.log");
    if log_path.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() > MAX_HOLDERS_LOG_BYTES) {
        let _ = fs::rename(&log_path, log_path.with_extension("log.1"));
    }
    let log = crate::util::fsx::open_private_options().create(true).append(true).open(&log_path)?;
    let mut holder = Command::new(std::env::current_exe()?);
    holder.arg("--project").arg(&proj).arg("__hold").current_dir(&proj).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::{io::AsRawHandle, process::CommandExt};
        holder.creation_flags(HOLDER_FLAGS | BREAKAWAY);
        #[link(name = "kernel32")] extern "system" { fn SetHandleInformation(h: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32; }
        for h in [io::stdin().as_raw_handle(), io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
            // SAFETY: this process's own standard handles; missing ones are ignored.
            unsafe { SetHandleInformation(h.cast(), 1, 0); }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid and signal(SIGINT, SIG_DFL) are async-signal-safe and touch only the child.
        unsafe {
            holder.pre_exec(|| {
                libc::setsid();
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    let spawned = holder.spawn().or_else(|e| {
        use std::os::windows::process::CommandExt;
        // Access denied: a job around this command lets nothing leave it.
        if e.raw_os_error() == Some(5) { holder.creation_flags(HOLDER_FLAGS).spawn() } else { Err(e) }
    });
    #[cfg(not(windows))]
    let spawned = holder.spawn();
    let mut holder = spawned.context("Could not start the session holder")?;
    {
        let mut to = holder.stdin.take().context("No pipe to the holder")?;
        to.write_all(serde_json::to_string(&spec)?.as_bytes())?;
        to.write_all(b"\n")?;
    }
    let (mut from, mut ready, mut line) = (BufReader::new(holder.stdout.take().context("No pipe from the holder")?), None, String::new());
    while ready.is_none() {
        line.clear();
        if from.read_line(&mut line)? == 0 { break; }
        ready = serde_json::from_str::<Ready>(line.trim()).ok();
    }
    let ready = ready.unwrap_or_else(|| Ready { error: "The session holder stopped before it could start. See .entomatica/holders.log".into(), ..Ready::default() });
    if !ready.ok {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut exited = false;
        while std::time::Instant::now() < deadline {
            match holder.try_wait() {
                Ok(Some(_)) => { exited = true; break; }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        if !exited {
            let _ = holder.kill();
            let _ = holder.wait();
        }
        if let Some(id) = asked { let _ = start_failed(db, id, ready.error.as_bytes(), None); }
        bail!("{}", ready.error);
    }
    if detach || !here {
        println!("Task #{0} is running. Watch and type with  entomatica attach {0}", ready.id);
        return Ok(0);
    }
    attach::attach(db, ready.id)
}
