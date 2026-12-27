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
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_PAIRWISE_TASKS: usize = 24;
const RADAR_THREADS: usize = 6;
const STALE_RADAR_AGE: Duration = Duration::from_secs(300);
static SNAP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Radar {
    pub onto: String,
    pub tasks: Vec<TaskRadar>,
    pub finish_order: Vec<u32>,
    pub clean_review: Vec<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Ephemeral per-scan Git object + index scratch directory so dirty snapshots and `merge-tree`
/// writes never leave permanent dangling blobs/trees/commits in the repo's `.git/objects`.
struct RadarScratch {
    dir: PathBuf,
    objs: PathBuf,
    alt_objs: String,
}

impl RadarScratch {
    fn new(common: &Path) -> Option<Self> {
        sweep_stale_radar_dirs(common);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let seq = SNAP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = common.join(format!("entomatica-radar-{}-{seq}-{stamp}", std::process::id()));
        let objs = dir.join("objects");
        fs::create_dir_all(&objs).ok()?;
        let alt_path = plain(&common.join("objects")).to_string_lossy().into_owned();
        let delim = if cfg!(windows) { ';' } else { ':' };
        let alt_objs = if alt_path.contains(delim) || alt_path.starts_with('"') {
            format!("\"{}\"", alt_path.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            alt_path
        };
        Some(Self { dir, objs, alt_objs })
    }

    fn apply_env(&self, cmd: &mut Command) {
        cmd.env("GIT_OBJECT_DIRECTORY", plain(&self.objs))
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.alt_objs);
    }
}

impl Drop for RadarScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn sweep_stale_radar_dirs(common: &Path) {
    let Ok(entries) = fs::read_dir(common) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.starts_with("entomatica-radar-") { continue; }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if !meta.is_dir() || crate::util::path::is_symlink_or_reparse(&path) { continue; }
        if meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age >= STALE_RADAR_AGE) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

fn git_readonly(cwd: &Path) -> Command {
    let mut cmd = git(cwd);
    cmd.arg("--no-optional-locks");
    cmd
}

fn git_readonly_scratch(cwd: &Path, scratch: Option<&RadarScratch>) -> Command {
    let mut cmd = git_readonly(cwd);
    if let Some(sc) = scratch {
        sc.apply_env(&mut cmd);
    }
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
/// touching `wt`'s real index, working files, or the shared `.git/objects` store.
/// Returns `parent_oid` directly when the resulting tree matches `parent_oid^{tree}` (stat-dirty
/// only), and `None` on any error so callers fall back to the committed branch tip.
fn snapshot_dirty_commit_in(
    project: &Path,
    common: &Path,
    scratch: &RadarScratch,
    wt: &Path,
    parent_oid: &str,
    parent_tree: &str,
) -> Option<String> {
    let seq = SNAP_SEQ.fetch_add(1, Ordering::Relaxed);
    let index = plain(&scratch.dir).join(format!("index-{seq}"));
    let git_dir = plain(common);
    let work_tree = plain(wt);

    let run = |args: &[&str]| -> Option<std::process::Output> {
        let mut cmd = git_readonly(wt);
        cmd.args([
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
        .env("GIT_INDEX_FILE", &index);
        scratch.apply_env(&mut cmd);
        let out = cmd.output().ok()?;
        out.status.success().then_some(out)
    };

    run(&["read-tree", parent_oid])?;
    run(&["add", "-A"])?;
    let tree_out = run(&["write-tree"])?;
    let _ = fs::remove_file(&index);
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_owned();
    if tree_oid.is_empty() {
        return None;
    }
    let same_tree = if !parent_tree.is_empty() {
        parent_tree == tree_oid
    } else {
        ask_ro(project, &["rev-parse", "--verify", &format!("{parent_oid}^{{tree}}")]).as_deref()
            == Some(tree_oid.as_str())
    };
    if same_tree {
        return Some(parent_oid.to_owned());
    }
    let commit_out = git_readonly_scratch(project, Some(scratch))
        .args(["commit-tree", &tree_oid, "-p", parent_oid, "-m", "entomatica radar snapshot"])
        .output()
        .ok()?;
    if !commit_out.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&commit_out.stdout).trim().to_owned();
    (!oid.is_empty()).then_some(oid)
}

fn entomatica_branch_oids(project: &Path) -> HashMap<String, (String, String)> {
    let Some(raw) = ask_ro(
        project,
        &[
            "for-each-ref",
            "--format=%(refname)%09%(objectname)%09%(tree)",
            "refs/heads/entomatica",
        ],
    ) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for line in raw.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(refname), Some(oid)) = (fields.next(), fields.next()) else { continue };
        let tree = fields.next().unwrap_or("").trim();
        let Some(short) = refname.strip_prefix("refs/heads/") else { continue };
        let oid = oid.trim();
        if !oid.is_empty() {
            map.insert(short.to_owned(), (oid.to_owned(), tree.to_owned()));
        }
    }
    map
}

#[derive(Default)]
struct ChangedPaths {
    files: HashSet<String>,
    ancestors: HashSet<String>,
    deleted_dirs: HashSet<String>,
}

fn insert_parent_dirs(set: &mut HashSet<String>, path: &str) {
    let mut cur = path;
    while let Some((dir, _)) = cur.rsplit_once('/') {
        if !set.insert(dir.to_owned()) {
            break;
        }
        cur = dir;
    }
}

fn sets_disjoint(a: &HashSet<String>, b: &HashSet<String>) -> bool {
    if a.len() <= b.len() {
        a.iter().all(|x| !b.contains(x))
    } else {
        b.iter().all(|x| !a.contains(x))
    }
}

impl ChangedPaths {
    fn disjoint(&self, other: &Self) -> bool {
        sets_disjoint(&self.files, &other.files)
            && sets_disjoint(&self.files, &other.ancestors)
            && sets_disjoint(&other.files, &self.ancestors)
            && sets_disjoint(&self.deleted_dirs, &other.ancestors)
            && sets_disjoint(&other.deleted_dirs, &self.ancestors)
    }
}

fn changed_paths_between(project: &Path, scratch: Option<&RadarScratch>, base: &str, tip: &str) -> Option<ChangedPaths> {
    let out = git_readonly_scratch(project, scratch)
        .args(["diff", "--name-status", "--no-renames", "-z", base, tip])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut paths = ChangedPaths::default();
    let mut parts = out.stdout.split(|b| *b == 0);
    while let Some(status) = parts.next() {
        if status.is_empty() {
            continue;
        }
        let Some(raw_path) = parts.next() else { break };
        if raw_path.is_empty() {
            continue;
        }
        let path = String::from_utf8_lossy(raw_path).into_owned();
        insert_parent_dirs(&mut paths.ancestors, &path);
        if status.starts_with(b"D") {
            insert_parent_dirs(&mut paths.deleted_dirs, &path);
        }
        paths.files.insert(path);
    }
    Some(paths)
}

fn parallel_map<T: Sync, R: Send>(
    items: &[T],
    max_threads: usize,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    if items.len() <= 1 || max_threads <= 1 {
        return items.iter().map(f).collect();
    }
    let workers = items.len().min(max_threads);
    let next = AtomicUsize::new(0);
    let mut slots: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
    thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        if idx >= items.len() {
                            break;
                        }
                        local.push((idx, f(&items[idx])));
                    }
                    local
                })
            })
            .collect();
        for h in handles {
            for (idx, val) in h.join().expect("radar worker panicked") {
                slots[idx] = Some(val);
            }
        }
    });
    slots.into_iter().map(|v| v.expect("worker produced result")).collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MergeSim {
    Clean,
    Conflicts(Vec<String>),
    Unavailable(String),
}

/// Simulate merging `rev_a` and `rev_b` purely in Git's object database via
/// `git merge-tree --write-tree --name-only --no-messages -z`. Never touches any worktree.
fn simulate_merge_in(project: &Path, scratch: Option<&RadarScratch>, rev_a: &str, rev_b: &str) -> MergeSim {
    let Ok(out) = git_readonly_scratch(project, scratch)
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

fn parse_merge_tree_stdin_z(stdout: &[u8], expected: usize) -> Option<Vec<MergeSim>> {
    let fields: Vec<&[u8]> = stdout.split(|b| *b == 0).collect();
    let mut pos = 0usize;
    let mut results = Vec::with_capacity(expected);
    while results.len() < expected {
        let status = fields.get(pos)?;
        pos += 1;
        let _tree_oid = fields.get(pos)?;
        pos += 1;
        let mut files = Vec::new();
        loop {
            let raw = fields.get(pos)?;
            pos += 1;
            if raw.is_empty() {
                break;
            }
            let path = String::from_utf8_lossy(raw).into_owned();
            if !files.contains(&path) {
                files.push(path);
            }
        }
        match *status {
            b"1" => results.push(MergeSim::Clean),
            b"0" if !files.is_empty() => results.push(MergeSim::Conflicts(files)),
            _ => return None,
        }
    }
    // Ensure there are no unexpected trailing non-empty records.
    if fields[pos..].iter().any(|f| !f.is_empty()) {
        return None;
    }
    Some(results)
}

/// Simulate many merges in one `git merge-tree --stdin --write-tree --name-only --no-messages -z`
/// process. Falls back to per-pair `simulate_merge_in` if git rejects `--stdin`, exits non-zero,
/// or emits an unexpected record stream.
fn simulate_merges_batch_in(
    project: &Path,
    scratch: Option<&RadarScratch>,
    pairs: &[(&str, &str)],
) -> Vec<MergeSim> {
    if pairs.is_empty() {
        return Vec::new();
    }
    if pairs.len() == 1 {
        return vec![simulate_merge_in(project, scratch, pairs[0].0, pairs[0].1)];
    }
    let mut payload = String::with_capacity(pairs.len() * 84);
    for &(a, b) in pairs {
        payload.push_str(a);
        payload.push(' ');
        payload.push_str(b);
        payload.push('\n');
    }
    let mut cmd = git_readonly_scratch(project, scratch);
    cmd.args([
        "merge-tree",
        "--stdin",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "-z",
    ]);
    if let Ok(run) = crate::util::proc::run_with_timeout(
        &mut cmd,
        Some(payload.as_bytes()),
        Duration::from_secs(60),
        16 << 20,
    ) {
        if !run.timed_out && run.success() {
            if let Some(parsed) = parse_merge_tree_stdin_z(&run.stdout, pairs.len()) {
                return parsed;
            }
        }
    }
    parallel_map(pairs, RADAR_THREADS, |&(a, b)| simulate_merge_in(project, scratch, a, b))
}

pub(crate) fn simulate_merge(project: &Path, rev_a: &str, rev_b: &str) -> MergeSim {
    let scratch = common_git_dir(project).and_then(|c| RadarScratch::new(&c));
    simulate_merge_in(project, scratch.as_ref(), rev_a, rev_b)
}

/// Compute the zero-touch Conflict Radar for all open isolated tasks on the board.
pub fn radar(db: &mut Board) -> Result<Radar> {
    let project = db.project.clone();
    let onto = ask_ro(&project, &["symbolic-ref", "--short", "HEAD"])
        .context("The project folder is not on a branch")?;
    let onto_oid = ask_ro(&project, &["rev-parse", "--verify", "HEAD"])
        .unwrap_or_else(|| onto.clone());
    let snap = db.snapshot()?;
    let branch_oids = entomatica_branch_oids(&project);

    struct PrepJob<'a> {
        id: u32,
        state: &'a str,
        reviewable: bool,
        branch: String,
        parent_oid: String,
        parent_tree: String,
    }

    struct Candidate {
        id: u32,
        state: String,
        reviewable: bool,
        dirty: bool,
        ahead: u64,
        behind: u64,
        sim_ref: String,
        base_oid: Option<String>,
        changed: Option<ChangedPaths>,
        conflicts_with_main: Vec<String>,
        conflicts_with: Vec<PairConflict>,
        unavailable: Option<String>,
    }

    let jobs: Vec<PrepJob<'_>> = snap
        .tasks
        .iter()
        .filter(|t| t.isolated && t.state != "done")
        .filter_map(|task| {
            let branch = format!("entomatica/{}", task.id);
            let (parent_oid, parent_tree) = branch_oids.get(&branch)?.clone();
            let reviewable = task.state == "review"
                || (task.state == "running" && task.attention == "idle");
            Some(PrepJob {
                id: task.id,
                state: task.state.as_str(),
                reviewable,
                branch,
                parent_oid,
                parent_tree,
            })
        })
        .collect();

    let common = (!jobs.is_empty()).then(|| common_git_dir(&project)).flatten();
    let scratch = common.as_deref().and_then(RadarScratch::new);

    let mut items: Vec<Candidate> = parallel_map(&jobs, RADAR_THREADS, |job| {
        let wt = folder(&project, job.id);
        let has_wt = wt.join(".git").symlink_metadata().is_ok();
        let dirty = has_wt && worktree_dirty(&wt);
        let (behind, ahead) = ask_ro(
            &project,
            &[
                "rev-list",
                "--left-right",
                "--count",
                &format!("{onto_oid}...{}", job.parent_oid),
            ],
        )
        .map(|counts| {
            let mut it = counts.split_whitespace().map(|n| n.parse::<u64>().unwrap_or(0));
            (it.next().unwrap_or(0), it.next().unwrap_or(0))
        })
        .unwrap_or((0, 0));

        let sim_ref = if dirty {
            common
                .as_deref()
                .zip(scratch.as_ref())
                .and_then(|(c, sc)| {
                    snapshot_dirty_commit_in(&project, c, sc, &wt, &job.parent_oid, &job.parent_tree)
                })
                .unwrap_or_else(|| format!("refs/heads/{}", job.branch))
        } else {
            job.parent_oid.clone()
        };

        Candidate {
            id: job.id,
            state: job.state.to_owned(),
            reviewable: job.reviewable,
            dirty,
            ahead,
            behind,
            sim_ref,
            base_oid: None,
            changed: None,
            conflicts_with_main: Vec::new(),
            conflicts_with: Vec::new(),
            unavailable: None,
        }
    });

    let active_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.ahead > 0 || it.dirty)
        .map(|(idx, _)| idx)
        .collect();

    // Skip `merge-base` + `diff` when <= 1 candidate has changes.
    if active_indices.len() > 1 {
        let base_and_changed = parallel_map(&active_indices, RADAR_THREADS, |&idx| {
            let it = &items[idx];
            let base = if it.behind == 0 {
                Some(onto_oid.clone())
            } else {
                ask_ro(&project, &["merge-base", &onto_oid, &jobs[idx].parent_oid])
            };
            let ch = base
                .as_deref()
                .and_then(|b| changed_paths_between(&project, scratch.as_ref(), b, &it.sim_ref));
            (base, ch)
        });
        for (idx, (base, ch)) in active_indices.iter().copied().zip(base_and_changed) {
            items[idx].base_oid = base;
            items[idx].changed = ch;
        }
    }

    // Batch main + pairwise merge-tree checks via `--stdin` (with automatic per-pair fallback).
    let truncated = items.len() > MAX_PAIRWISE_TASKS;
    let mut warnings = Vec::new();
    if truncated {
        warnings.push(format!(
            "Pairwise conflict checks capped at {MAX_PAIRWISE_TASKS} of {} open tasks; remaining tasks were not checked pairwise.",
            items.len()
        ));
    }
    let limit = items.len().min(MAX_PAIRWISE_TASKS);
    let distinct_bases: HashSet<&str> = items[..limit]
        .iter()
        .filter(|it| it.ahead > 0 || it.dirty)
        .filter_map(|it| it.base_oid.as_deref())
        .collect();
    let onto_diffs: HashMap<String, Option<ChangedPaths>> = if distinct_bases.len() > 1 {
        let bases: Vec<String> = distinct_bases
            .into_iter()
            .filter(|&b| b != onto_oid)
            .map(str::to_owned)
            .collect();
        let diffs = parallel_map(&bases, RADAR_THREADS, |b| {
            changed_paths_between(&project, scratch.as_ref(), b, &onto_oid)
        });
        bases.into_iter().zip(diffs).collect()
    } else {
        HashMap::new()
    };

    let apply_main = |items: &mut [Candidate], indices: &[usize], sims: Vec<MergeSim>| {
        for (&idx, sim) in indices.iter().zip(sims) {
            match sim {
                MergeSim::Conflicts(files) => items[idx].conflicts_with_main = files,
                MergeSim::Clean => {}
                MergeSim::Unavailable(why) => items[idx].unavailable = Some(why),
            }
        }
    };

    let build_pairs = |items: &[Candidate]| -> Vec<(usize, usize)> {
        let mut pairs = Vec::new();
        for i in 0..limit {
            if items[i].ahead == 0 && !items[i].dirty {
                continue;
            }
            for j in (i + 1)..limit {
                if items[j].ahead == 0 && !items[j].dirty {
                    continue;
                }
                let disjoint = match (
                    &items[i].base_oid,
                    &items[j].base_oid,
                    &items[i].changed,
                    &items[j].changed,
                ) {
                    (Some(bi), Some(bj), Some(ci), Some(cj)) if ci.disjoint(cj) => {
                        if bi == bj {
                            true
                        } else if items[i].conflicts_with_main.is_empty()
                            && items[j].conflicts_with_main.is_empty()
                        {
                            let ok_i = bi == &onto_oid
                                || onto_diffs
                                    .get(bi)
                                    .and_then(Option::as_ref)
                                    .is_some_and(|od| ci.disjoint(od));
                            let ok_j = bj == &onto_oid
                                || onto_diffs
                                    .get(bj)
                                    .and_then(Option::as_ref)
                                    .is_some_and(|od| cj.disjoint(od));
                            ok_i && ok_j
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if !disjoint {
                    pairs.push((i, j));
                }
            }
        }
        pairs
    };

    let (pairs_to_sim, pair_results) = if onto_diffs.is_empty() {
        // Common single-base case: main + pairwise checks share a single `merge-tree --stdin` spawn.
        let pairs = build_pairs(&items);
        let mut batch: Vec<(&str, &str)> = Vec::with_capacity(active_indices.len() + pairs.len());
        for &idx in &active_indices {
            batch.push((onto_oid.as_str(), items[idx].sim_ref.as_str()));
        }
        for &(i, j) in &pairs {
            batch.push((items[i].sim_ref.as_str(), items[j].sim_ref.as_str()));
        }
        let mut all_results = simulate_merges_batch_in(&project, scratch.as_ref(), &batch);
        let pair_res = all_results.split_off(active_indices.len());
        apply_main(&mut items, &active_indices, all_results);
        (pairs, pair_res)
    } else {
        let main_batch: Vec<(&str, &str)> = active_indices
            .iter()
            .map(|&idx| (onto_oid.as_str(), items[idx].sim_ref.as_str()))
            .collect();
        let main_results = simulate_merges_batch_in(&project, scratch.as_ref(), &main_batch);
        apply_main(&mut items, &active_indices, main_results);
        let pairs = build_pairs(&items);
        let pair_batch: Vec<(&str, &str)> = pairs
            .iter()
            .map(|&(i, j)| (items[i].sim_ref.as_str(), items[j].sim_ref.as_str()))
            .collect();
        let pair_res = simulate_merges_batch_in(&project, scratch.as_ref(), &pair_batch);
        (pairs, pair_res)
    };

    for it in &items {
        if let Some(why) = &it.unavailable {
            warnings.push(format!("Task #{} merge check unavailable: {why}", it.id));
        }
    }
    for ((i, j), sim) in pairs_to_sim.into_iter().zip(pair_results) {
        match sim {
            MergeSim::Conflicts(files) => {
                let id_i = items[i].id;
                let id_j = items[j].id;
                items[i].conflicts_with.push(PairConflict { id: id_j, files: files.clone() });
                items[j].conflicts_with.push(PairConflict { id: id_i, files });
            }
            MergeSim::Unavailable(why) => {
                let (id_i, id_j) = (items[i].id, items[j].id);
                warnings.push(format!("Pairwise check #{id_i} vs #{id_j} unavailable: {why}"));
                if items[i].unavailable.is_none() { items[i].unavailable = Some(why.clone()); }
                if items[j].unavailable.is_none() { items[j].unavailable = Some(why); }
            }
            MergeSim::Clean => {}
        }
    }

    let mut ordered_idx: Vec<usize> = (0..items.len()).collect();
    ordered_idx.sort_by_key(|&idx| {
        let it = &items[idx];
        (
            it.unavailable.is_some(),
            !it.conflicts_with_main.is_empty(),
            it.conflicts_with.len(),
            it.conflicts_with_main.len(),
            it.id,
        )
    });
    let finish_order: Vec<u32> = ordered_idx.iter().map(|&idx| items[idx].id).collect();
    let clean_review: Vec<u32> = ordered_idx
        .iter()
        .filter(|&&idx| items[idx].reviewable && items[idx].conflicts_with_main.is_empty() && items[idx].unavailable.is_none())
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
            unavailable: it.unavailable,
        })
        .collect();

    Ok(Radar {
        onto,
        tasks,
        finish_order,
        clean_review,
        truncated,
        warnings,
    })
}

fn idle_or_settled(db: &mut Board, id: u32) -> Result<String> {
    let task = db.task(id)?;
    ensure!(
        task.isolated,
        "Task #{id} works in the project folder itself. It has no branch of its own"
    );
    let active_turn = matches!(task.state.as_str(), "starting" | "interrupted")
        || (task.state == "running" && task.attention != "idle");
    ensure!(
        !active_turn,
        "Task #{id} is actively running a turn. Wait for its turn to end or stop it first"
    );
    Ok(format!("entomatica/{id}"))
}

fn commits_touching(worktree: &Path, range: &str, files: &[String]) -> Vec<String> {
    if files.is_empty() {
        return Vec::new();
    }
    let mut cmd = git_readonly(worktree);
    cmd.args(["log", "--oneline", "--no-merges", "-n", "12", range, "--"]);
    for f in files.iter().take(20) {
        cmd.arg(f);
    }
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn save_recovery_ref(project: &Path, id: u32, tip: &str) -> Option<String> {
    if tip.is_empty() {
        return None;
    }
    let short = &tip[..tip.len().min(12)];
    let refname = format!("refs/entomatica/finish-recovery/{id}/{short}");
    let ok = git(project)
        .args(["update-ref", &refname, tip])
        .output()
        .is_ok_and(|o| o.status.success());
    ok.then_some(refname)
}

/// Zero-touch pre-Finish and post-resolution verification (`entomatica finish-check ID`).
/// Purely read-only (`--no-optional-locks`): never modifies any worktree, index, or ref.
pub fn finish_check(
    db: &mut Board,
    id: u32,
    include_remote: bool,
    expect_ancestors: &[String],
) -> Result<Value> {
    let task = db.task(id)?;
    let project = db.project.clone();
    if !task.isolated {
        return Ok(json!({
            "id": id,
            "isolated": false,
            "ready_to_finish": true,
        }));
    }
    let branch = format!("entomatica/{id}");
    let onto = ask_ro(&project, &["symbolic-ref", "--short", "HEAD"])
        .context("The project folder is not on a branch")?;
    let has_branch = branched(&project, &branch);
    let wt = folder(&project, id);
    let has_folder = wt.join(".git").symlink_metadata().is_ok();
    let head = if has_folder {
        ask_ro(&wt, &["rev-parse", "HEAD"]).unwrap_or_default()
    } else if has_branch {
        ask_ro(&project, &["rev-parse", &format!("refs/heads/{branch}")]).unwrap_or_default()
    } else {
        String::new()
    };

    let midway = has_folder && finish::midway(&wt);
    let unmerged_files = if has_folder {
        unmerged_files(&wt)
    } else {
        Vec::new()
    };
    let loose_entries = if has_folder {
        finish::loose(&wt).unwrap_or_default()
    } else {
        Vec::new()
    };
    let dirty = !loose_entries.is_empty();
    let secret_files: Vec<String> = loose_entries
        .iter()
        .filter(|(state, path)| (state == "??" || state.contains(['A', 'R', 'C'])) && finish::secret_like(path))
        .map(|(_, path)| path.clone())
        .collect();
    let marker_files: Vec<String> = if has_folder {
        loose_entries
            .iter()
            .filter(|(state, path)| !state.contains('D') && finish::has_conflict_markers(&wt, path))
            .map(|(_, path)| path.clone())
            .collect()
    } else {
        Vec::new()
    };

    let common = common_git_dir(&project);
    let scratch = common.as_deref().and_then(RadarScratch::new);
    let sim_ref = if has_branch {
        if has_folder && dirty && !midway {
            common
                .as_deref()
                .zip(scratch.as_ref())
                .and_then(|(c, sc)| {
                    let parent_oid = ask_ro(&project, &["rev-parse", "--verify", &format!("refs/heads/{branch}")])?;
                    let parent_tree = ask_ro(&project, &["rev-parse", "--verify", &format!("{parent_oid}^{{tree}}")])?;
                    snapshot_dirty_commit_in(&project, c, sc, &wt, &parent_oid, &parent_tree)
                })
                .unwrap_or_else(|| format!("refs/heads/{branch}"))
        } else {
            format!("refs/heads/{branch}")
        }
    } else {
        String::new()
    };

    let (conflicts_with_main, main_unavailable) = if !has_branch || midway {
        (Vec::new(), None)
    } else {
        match simulate_merge_in(&project, scratch.as_ref(), &onto, &sim_ref) {
            MergeSim::Conflicts(files) => (files, None),
            MergeSim::Clean => (Vec::new(), None),
            MergeSim::Unavailable(why) => (Vec::new(), Some(why)),
        }
    };

    let mut remote_target: Option<String> = None;
    let mut conflicts_with_remote: Vec<String> = Vec::new();
    let mut remote_unavailable: Option<String> = None;
    let vault_on = crate::vault::blocks_remote_push(db).unwrap_or(false)
        || crate::vault::load_config(db).ok().flatten().is_some();
    if include_remote && !vault_on && has_branch && !midway {
        if let Ok((remote, theirs)) = finish::follows(&project, &onto) {
            let short_theirs = theirs.strip_prefix("refs/heads/").unwrap_or(&theirs);
            let tracking = format!("refs/remotes/{remote}/{short_theirs}");
            if ask_ro(&project, &["rev-parse", "-q", "--verify", &tracking]).is_some() {
                remote_target = Some(format!("{remote}/{short_theirs}"));
                match simulate_merge_in(&project, scratch.as_ref(), &tracking, &sim_ref) {
                    MergeSim::Conflicts(files) => conflicts_with_remote = files,
                    MergeSim::Clean => {}
                    MergeSim::Unavailable(why) => remote_unavailable = Some(why),
                }
            }
        }
    }

    let mut missing_ancestors = Vec::new();
    for sha in expect_ancestors {
        let trimmed = sha.trim();
        if trimmed.is_empty() {
            continue;
        }
        ensure!(!trimmed.starts_with('-'), "Expected ancestor revision must not start with '-': {trimmed:?}");
        if head.is_empty()
            || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f)
            || ask_ro(&project, &["rev-parse", "-q", "--verify", &format!("{trimmed}^{{commit}}")]).is_none()
            || ask_ro(&project, &["merge-base", "--is-ancestor", trimmed, &head]).is_none()
        {
            missing_ancestors.push(trimmed.to_owned());
        }
    }
    let ancestors_ok = missing_ancestors.is_empty();
    let unavailable = main_unavailable.as_deref().or(remote_unavailable.as_deref()).map(str::to_owned);
    let ready_to_finish = has_branch
        && !midway
        && unmerged_files.is_empty()
        && marker_files.is_empty()
        && secret_files.is_empty()
        && conflicts_with_main.is_empty()
        && conflicts_with_remote.is_empty()
        && unavailable.is_none()
        && ancestors_ok;

    Ok(json!({
        "id": id,
        "isolated": true,
        "onto": onto,
        "branch": branch,
        "has_branch": has_branch,
        "has_folder": has_folder,
        "head": head,
        "midway": midway,
        "unmerged_files": unmerged_files,
        "marker_files": marker_files,
        "dirty": dirty,
        "secret_files": secret_files,
        "conflicts_with_main": conflicts_with_main,
        "remote_target": remote_target,
        "conflicts_with_remote": conflicts_with_remote,
        "unavailable": unavailable,
        "ancestors_ok": ancestors_ok,
        "missing_ancestors": missing_ancestors,
        "ready_to_finish": ready_to_finish,
    }))
}

/// Engine-prepared conflict resolution for task `id`:
/// commits loose changes in its worktree, saves a recovery ref, runs `git merge <onto>` (and
/// `<remote>/<onto>` when `include_remote` is true) WITHOUT aborting on conflict, and leaves the
/// conflict markers in place so the user or task session only has to resolve files and commit.
/// Works on both stopped tasks and idle running sessions (`attention == "idle"`). Never calls a
/// model and releases `finish.lock` immediately.
pub fn prepare_resolve(db: &mut Board, id: u32, include_remote: bool) -> Result<Value> {
    let _lock = finish::acquire_finish_lock(db.state_dir())?;
    let branch = idle_or_settled(db, id)?;
    let task = db.task(id)?;
    let project = db.project.clone();
    let onto = finish::ready(&project, id, &branch)?;
    let worktree = attached(&project, id, &branch)?;

    if finish::midway(&worktree) {
        let files = unmerged_files(&worktree);
        if !files.is_empty() {
            let task_tip = finish::ask(&worktree, &["rev-parse", "HEAD"]).unwrap_or_default();
            let base_tip = finish::ask(&worktree, &["rev-parse", "MERGE_HEAD"]).unwrap_or_default();
            let ours_commits = if !task_tip.is_empty() && !base_tip.is_empty() {
                commits_touching(&worktree, &format!("{base_tip}..{task_tip}"), &files)
            } else {
                Vec::new()
            };
            let theirs_commits = if !task_tip.is_empty() && !base_tip.is_empty() {
                commits_touching(&worktree, &format!("{task_tip}..{base_tip}"), &files)
            } else {
                Vec::new()
            };
            return Ok(json!({
                "id": id,
                "status": "conflicts",
                "onto": onto,
                "target": onto,
                "branch": branch,
                "task_tip": task_tip,
                "base_tip": base_tip,
                "files": files,
                "ours_commits": ours_commits,
                "theirs_commits": theirs_commits,
                "already_merging": true,
            }));
        }
        // Zero unmerged files remain; let commit_loose complete a clean resolved merge (or fail if
        // conflict markers or a rebase/cherry-pick are still present).
    }

    let committed = finish::commit_loose(&worktree, Bringing::Finish, |files| {
        finish::message(&task.title, files, 0)
    })?;
    let task_tip = finish::ask(&worktree, &["rev-parse", "HEAD"]).unwrap_or_default();
    let recovery_ref = save_recovery_ref(&project, id, &task_tip);

    let mut did_merge = false;
    let try_target = |target_rev: &str, target_name: &str, db: &Board| -> Result<Option<Value>> {
        if finish::ask(&worktree, &["merge-base", "--is-ancestor", target_rev, "HEAD"]).is_some() {
            return Ok(None);
        }
        if finish::ask(&worktree, &["merge-base", target_rev, "HEAD"]).is_none() {
            bail!(
                "{target_name} and {branch} have unrelated Git histories (no shared base commit), so merge cannot be prepared automatically"
            );
        }
        let msg = format!("Merge {target_name} into {branch}");
        let merged = git(&worktree)
            .args(["merge", "--ff", "--no-edit", "-m", &msg, target_rev])
            .output()?;
        if merged.status.success() {
            db.record(id, "sync", &format!("merged {target_name} cleanly into {branch}"))?;
            return Ok(Some(json!({ "merged": true })));
        }
        let files = unmerged_files(&worktree);
        if !files.is_empty() && finish::midway(&worktree) {
            let base_tip = finish::ask(&worktree, &["rev-parse", "MERGE_HEAD"])
                .unwrap_or_else(|| target_rev.to_owned());
            let ours_commits = if !task_tip.is_empty() && !base_tip.is_empty() {
                commits_touching(&worktree, &format!("{base_tip}..{task_tip}"), &files)
            } else {
                Vec::new()
            };
            let theirs_commits = if !task_tip.is_empty() && !base_tip.is_empty() {
                commits_touching(&worktree, &format!("{task_tip}..{base_tip}"), &files)
            } else {
                Vec::new()
            };
            db.record(
                id,
                "prepare-resolve",
                &format!("left merge conflicts with {target_name} marked in {}", files.join(", ")),
            )?;
            return Ok(Some(json!({
                "id": id,
                "status": "conflicts",
                "onto": onto,
                "target": target_name,
                "branch": branch,
                "task_tip": task_tip,
                "base_tip": base_tip,
                "recovery_ref": recovery_ref,
                "committed": committed.files.len(),
                "files": files,
                "ours_commits": ours_commits,
                "theirs_commits": theirs_commits,
                "already_merging": false,
            })));
        }
        if finish::midway(&worktree) {
            let _ = git(&worktree).args(["merge", "--abort"]).output();
        }
        bail!(
            "Git could not prepare the merge of {target_name} into {branch} in {}\n{}",
            plain(&worktree).display(),
            said(&merged)
        )
    };

    if let Some(res) = try_target(&onto, &onto, db)? {
        if res.get("status").and_then(Value::as_str) == Some("conflicts") {
            return Ok(res);
        }
        did_merge = true;
    }

    let vault_dest = crate::vault::load_config(db)?;
    let vault_blocks = crate::vault::blocks_remote_push(db)? || vault_dest.is_some();
    if include_remote && !vault_blocks {
        if let Ok((remote, theirs)) = finish::follows(&project, &onto) {
            let remote_name = format!("{remote}/{}", theirs.trim_start_matches("refs/heads/"));
            let tip = finish::fetch(&worktree, &remote, &theirs, &remote_name)?;
            if let Some(res) = try_target(&tip, &remote_name, db)? {
                if res.get("status").and_then(Value::as_str) == Some("conflicts") {
                    return Ok(res);
                }
                did_merge = true;
            }
        }
    }

    Ok(json!({
        "id": id,
        "status": if did_merge { "clean" } else { "up_to_date" },
        "onto": onto,
        "target": onto,
        "branch": branch,
        "task_tip": task_tip,
        "recovery_ref": recovery_ref,
        "committed": committed.files.len(),
        "files": [],
    }))
}

fn unmerged_files(worktree: &Path) -> Vec<String> {
    let Ok(out) = git_readonly(worktree)
        .args(["diff", "--name-only", "--diff-filter=U", "-z"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    out.stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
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
        .args(["merge", "--ff", "--no-edit", "-m", &msg, &onto])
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
        let prep = prepare_resolve(&mut db, id1, false).unwrap();
        assert_eq!(prep["status"], "conflicts");
        assert_eq!(prep["files"], json!(["hub.txt"]));
        assert!(prep["task_tip"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(prep["base_tip"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(prep["recovery_ref"].as_str().is_some_and(|s| s.starts_with("refs/entomatica/finish-recovery/")));
        assert!(finish::midway(&wt1), "worktree must remain in merge state with markers");
        let text = fs::read_to_string(wt1.join("hub.txt")).unwrap();
        assert!(text.contains("<<<<<<<") && text.contains(">>>>>>>"), "{text}");

        // finish_check sees midway conflict before resolution, and ready_to_finish after resolution.
        let chk_before = finish_check(&mut db, id1, false, &[]).unwrap();
        assert_eq!(chk_before["midway"], true);
        assert_eq!(chk_before["unmerged_files"], json!(["hub.txt"]));
        assert_eq!(chk_before["ready_to_finish"], false);

        fs::write(wt1.join("hub.txt"), "branch1+main-change\nline2\nline3\n").unwrap();
        git_ok(&wt1, &["add", "hub.txt"]);
        git_ok(&wt1, &["commit", "--no-edit"]);
        let expect = vec![
            prep["task_tip"].as_str().unwrap().to_owned(),
            prep["base_tip"].as_str().unwrap().to_owned(),
        ];
        let chk_after = finish_check(&mut db, id1, false, &expect).unwrap();
        assert_eq!(chk_after["midway"], false);
        assert_eq!(chk_after["ancestors_ok"], true);
        assert_eq!(chk_after["ready_to_finish"], true);
    }

    #[test]
    fn prepare_resolve_allows_idle_running_session_and_detects_remote_conflicts() {
        let (_tmp, project, mut db) = setup_board();
        let bare = _tmp.path().join("origin.git");
        git_ok(_tmp.path(), &["init", "--bare", "-b", "main", bare.to_str().unwrap()]);
        git_ok(&project, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git_ok(&project, &["push", "-u", "origin", "main"]);

        let id = db.add(Some("Idle panel task"), true, true, &Fields::default()).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        let wt = crate::session::checkout(&project, &claim).unwrap();
        db.running(&claim, 4242, false).unwrap();
        db.hooked(
            id,
            claim.attempt,
            &crate::board::Hooked {
                attention: Some("idle"),
                line: Some("Done"),
                note: "{}".to_owned(),
                ..Default::default()
            },
        )
        .unwrap();

        fs::write(wt.join("hub.txt"), "task-edit\nline2\nline3\n").unwrap();
        git_ok(&wt, &["add", "."]);
        git_ok(&wt, &["commit", "-qm", "Task edit"]);

        // Push a conflicting commit directly to origin/main from a second clone so local main is clean
        // while origin/main conflicts.
        let other = _tmp.path().join("other");
        git_ok(_tmp.path(), &["clone", bare.to_str().unwrap(), other.to_str().unwrap()]);
        git_ok(&other, &["config", "user.name", "Other"]);
        git_ok(&other, &["config", "user.email", "other@example.com"]);
        fs::write(other.join("hub.txt"), "remote-edit\nline2\nline3\n").unwrap();
        git_ok(&other, &["add", "."]);
        git_ok(&other, &["commit", "-qm", "Remote edit"]);
        git_ok(&other, &["push", "origin", "main"]);

        // Without stopping the idle running session, prepare_resolve(include_remote=true) fetches and
        // marks the origin/main conflict.
        let prep = prepare_resolve(&mut db, id, true).unwrap();
        assert_eq!(prep["status"], "conflicts");
        assert_eq!(prep["target"], "origin/main");
        assert_eq!(prep["files"], json!(["hub.txt"]));
        assert!(finish::midway(&wt));
    }

    #[test]
    fn batched_merge_tree_matches_single_pair() {
        let (_tmp, project, _db) = setup_board();
        let base = ask_ro(&project, &["rev-parse", "HEAD"]).unwrap();
        git_ok(&project, &["checkout", "-qb", "t1", &base]);
        fs::write(project.join("hub.txt"), "t1\nline2\nline3\n").unwrap();
        git_ok(&project, &["add", "hub.txt"]);
        git_ok(&project, &["commit", "-qm", "t1"]);
        let c1 = ask_ro(&project, &["rev-parse", "HEAD"]).unwrap();

        git_ok(&project, &["checkout", "-qb", "t2", &base]);
        fs::write(project.join("hub.txt"), "t2\nline2\nline3\n").unwrap();
        git_ok(&project, &["add", "hub.txt"]);
        git_ok(&project, &["commit", "-qm", "t2"]);
        let c2 = ask_ro(&project, &["rev-parse", "HEAD"]).unwrap();

        git_ok(&project, &["checkout", "-qb", "t3", &base]);
        fs::write(project.join("other.txt"), "clean\n").unwrap();
        git_ok(&project, &["add", "other.txt"]);
        git_ok(&project, &["commit", "-qm", "t3"]);
        let c3 = ask_ro(&project, &["rev-parse", "HEAD"]).unwrap();

        let scratch = common_git_dir(&project).and_then(|c| RadarScratch::new(&c));
        let pairs = [
            (c1.as_str(), c3.as_str()),
            (c1.as_str(), c2.as_str()),
            (c2.as_str(), c3.as_str()),
        ];
        let batched = simulate_merges_batch_in(&project, scratch.as_ref(), &pairs);
        let single: Vec<MergeSim> = pairs
            .iter()
            .map(|&(a, b)| simulate_merge_in(&project, scratch.as_ref(), a, b))
            .collect();
        assert_eq!(batched, single);
        assert_eq!(batched[0], MergeSim::Clean);
        assert_eq!(batched[1], MergeSim::Conflicts(vec!["hub.txt".to_owned()]));
        assert_eq!(batched[2], MergeSim::Clean);
    }
}
