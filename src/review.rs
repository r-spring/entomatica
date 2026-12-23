//! Reviewing a task's diff (engine 0.21.0): "since my last review" and line notes (F227), a
//! fresh-context review task the user asks for (F216), and compact review evidence (F169).
//!
//! Adapted from the original app (src/review-changes.ts, review-editor.ts
//! and board.ts `diffReviewPrompt`, r-spring/entomatical development/entomatica at
//! 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file): the
//! incremental range (the reviewed commit is used only while the merge base is unchanged and it is
//! still an ancestor of the head), the diff flags, the 4 MiB cap that blocks Mark
//! reviewed, the 12,000 character limit on one batch of notes, the 320 character excerpt and the
//! read-only review prompt with its 48,000 character cap. Changed: the reviewed commit and the
//! notes are kept per task in the board's `review` fact rather than in editor storage, and a note
//! is a structured `{ id, file, line, side, body, created_at }` record instead of an editor
//! selection. The review task is described here and added by the caller, never started by it.
//!
//! Nothing here approves, commits, merges, finishes or edits a file. Git is only read.
//! The file depends on nothing else in the crate, so `tests/review.rs` can include it by path.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The board fact that holds a task's [`ReviewState`] as JSON.
pub const FACT: &str = "review";
/// A diff longer than this is cut, says so, and cannot be marked reviewed.
pub const PATCH_CAP: usize = 4 * 1024 * 1024;
/// The most diff a review task's prompt carries.
pub const PROMPT_CAP: usize = 48_000;
/// The most characters one batch of notes may send.
pub const SEND_CAP: usize = 12_000;
/// The most notes a task keeps.
pub const MOST_NOTES: usize = 200;
/// The longest note.
pub const NOTE_CAP: usize = 4_000;
/// The permission a review task runs with: read-only.
pub const REVIEW_PERMISSION: &str = "plan";
const EXCERPT_CAP: usize = 320;
const TOP_FILES: usize = 5;
/// The one line that keeps review, Done and delivery apart (F169).
pub const SEPARATE: &str =
    "Review, Done and delivery stay separate; Finish and Merge confirm before changing git.";

/// Which side of the diff a note's line number counts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Old,
    New,
}

impl Side {
    pub fn parse(text: &str) -> Result<Side> {
        match text.trim().to_ascii_lowercase().as_str() {
            "old" | "left" | "-" => Ok(Side::Old),
            "new" | "right" | "+" => Ok(Side::New),
            other => bail!("A note's side is old or new, not {other:?}"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Side::Old => "old",
            Side::New => "new",
        }
    }
}

/// One line note.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewNote {
    pub id: u32,
    pub file: String,
    pub line: u32,
    pub side: Side,
    pub body: String,
    pub created_at: u64,
}

/// What a task's review remembers: the commit last marked reviewed, the merge base it was
/// marked on, and the notes not yet sent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marked_at: Option<u64>,
    #[serde(default)]
    pub notes: Vec<ReviewNote>,
    /// The last note id given out, so a removed note's id is never reused.
    #[serde(default)]
    pub last_id: u32,
}

impl ReviewState {
    /// The state kept in the `review` fact. No fact is an empty review.
    pub fn from_fact(fact: Option<&str>) -> Result<Self> {
        match fact.map(str::trim).filter(|text| !text.is_empty()) {
            None => Ok(Self::default()),
            Some(text) => {
                serde_json::from_str(text).context("The task's review record is not valid JSON")
            }
        }
    }

    pub fn to_fact(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    /// Remember a commit as reviewed. Use [`mark_reviewed`], which refuses an unclean review.
    pub fn mark(&mut self, rev: &str, base: Option<&str>, now: u64) -> Result<()> {
        ensure!(is_oid(rev), "{rev:?} is not a full commit id");
        if let Some(base) = base {
            ensure!(is_oid(base), "{base:?} is not a full commit id");
        }
        self.rev = Some(rev.to_owned());
        self.base = base.map(str::to_owned);
        self.marked_at = Some(now);
        Ok(())
    }

    pub fn add_note(
        &mut self,
        file: &str,
        line: u32,
        side: Side,
        body: &str,
        now: u64,
    ) -> Result<&ReviewNote> {
        let file = clean_path(file)?;
        ensure!(line >= 1, "A note's line starts at 1");
        let body = body.trim();
        ensure!(!body.is_empty(), "A note needs some text");
        ensure!(
            body.chars().count() <= NOTE_CAP,
            "A note is at most {NOTE_CAP} characters"
        );
        ensure!(
            self.notes.len() < MOST_NOTES,
            "This review already has {MOST_NOTES} notes. Send or remove some first"
        );
        let id = self.last_id.max(self.notes.iter().map(|n| n.id).max().unwrap_or(0)) + 1;
        self.last_id = id;
        self.notes.push(ReviewNote {
            id,
            file,
            line,
            side,
            body: body.to_owned(),
            created_at: now,
        });
        Ok(self.notes.last().expect("just pushed"))
    }

    pub fn remove_note(&mut self, id: u32) -> bool {
        let before = self.notes.len();
        self.notes.retain(|note| note.id != id);
        self.notes.len() != before
    }

    /// Drop every note. Returns how many there were.
    pub fn clear_notes(&mut self) -> usize {
        std::mem::take(&mut self.notes).len()
    }

    /// Forget the reviewed commit and the notes. Note ids keep counting.
    pub fn clear(&mut self) {
        *self = Self {
            last_id: self.last_id,
            ..Self::default()
        };
    }
}

/// A file a diff changed. `added` and `removed` are absent for a file that is not text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewFile {
    pub path: String,
    pub state: String,
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

/// A file with uncommitted work, from `git status`. `??` is untracked; its contents are omitted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalEntry {
    pub state: String,
    pub path: String,
}

/// The diff a review looks at.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewDiffSummary {
    /// The commit the diff starts from: the reviewed commit, or the merge base.
    pub from: String,
    pub head: String,
    /// The merge base with the project's branch, when known.
    pub base: Option<String>,
    /// Whether `from` is the commit last marked reviewed.
    pub incremental: bool,
    pub label: String,
    pub files: Vec<ReviewFile>,
    pub added: u64,
    pub removed: u64,
    pub patch: String,
    /// Whether either patch was cut at [`PATCH_CAP`].
    pub truncated: bool,
    /// Whether the task's folder had no uncommitted work.
    pub clean: bool,
    pub local: Vec<LocalEntry>,
    /// Staged and unstaged edits against the head, combined.
    pub local_patch: String,
}

/// The committed diff between two revisions, read in `repo`.
pub fn diff_since_last(repo: &Path, base_rev: &str, head_rev: &str) -> Result<ReviewDiffSummary> {
    let from = resolve(repo, base_rev)?;
    let head = resolve(repo, head_rev)?;
    let files = file_stats(repo, &from, &head)?;
    let (patch, truncated) = capped(&run(repo, &patch_args(&[&from, &head]))?);
    Ok(ReviewDiffSummary {
        added: files.iter().filter_map(|f| f.added).sum(),
        removed: files.iter().filter_map(|f| f.removed).sum(),
        from,
        head,
        base: None,
        incremental: false,
        label: "Diff".to_owned(),
        files,
        patch,
        truncated,
        clean: true,
        local: Vec::new(),
        local_patch: String::new(),
    })
}

/// A task's diff for review: since the commit last marked reviewed when that still holds, or the
/// whole branch since it left `onto`. With a worktree, its head must be on `branch`, and its
/// uncommitted work is listed and diffed separately.
pub fn review_since_last(
    repo: &Path,
    worktree: Option<&Path>,
    onto: &str,
    branch: &str,
    state: &ReviewState,
) -> Result<ReviewDiffSummary> {
    let head = match worktree {
        Some(folder) => {
            let on = ask(folder, &["symbolic-ref", "--short", "HEAD"]);
            ensure!(
                on.as_deref() == Some(branch),
                "The task's folder is no longer on {branch}"
            );
            resolve(folder, "HEAD")?
        }
        None => resolve(repo, branch)?,
    };
    let onto = resolve(repo, onto)?;
    let base = ask(repo, &["merge-base", &onto, &head])
        .filter(|base| is_oid(base))
        .context("No common base for this review")?;
    let last = state.rev.as_deref().filter(|rev| is_oid(rev));
    let incremental = match last {
        Some(rev) if state.base.as_deref() == Some(base.as_str()) => ancestor(repo, rev, &head),
        _ => false,
    };
    let from = match (incremental, last) {
        (true, Some(rev)) => rev.to_owned(),
        _ => base.clone(),
    };
    let mut summary = diff_since_last(repo, &from, &head)?;
    summary.label = if incremental {
        "Since my last review"
    } else if last.is_some() {
        "Base changed or history unavailable. Showing the full branch."
    } else {
        "First review \u{b7} full branch"
    }
    .to_owned();
    summary.base = Some(base);
    summary.incremental = incremental;
    if let Some(folder) = worktree {
        summary.local = local_entries(folder)?;
        if !summary.local.is_empty() {
            let (local, cut) = capped(&run(folder, &patch_args(&["HEAD"]))?);
            summary.local_patch = local;
            summary.truncated |= cut;
        }
    }
    summary.clean = summary.local.is_empty();
    Ok(summary)
}

/// Whether a review may be marked: its folder clean and neither patch cut.
pub fn can_mark(summary: &ReviewDiffSummary) -> Result<()> {
    ensure!(
        summary.clean,
        "Only a clean review can be marked. Commit the local edits, then review again"
    );
    ensure!(
        !summary.truncated,
        "This diff was cut at 4 MiB ({PATCH_CAP} bytes), so it cannot be marked reviewed"
    );
    Ok(())
}

/// Remember the head of a clean, uncut review as reviewed. Notes are kept.
pub fn mark_reviewed(state: &mut ReviewState, summary: &ReviewDiffSummary, now: u64) -> Result<()> {
    can_mark(summary)?;
    state.mark(&summary.head, summary.base.as_deref(), now)
}

/// The text of the diff row a note points at, searching the committed patch, then the local one.
pub fn note_line<'a>(summary: &'a ReviewDiffSummary, note: &ReviewNote) -> Option<&'a str> {
    diff_line(&summary.patch, &note.file, note.line, note.side)
        .or_else(|| diff_line(&summary.local_patch, &note.file, note.line, note.side))
}

/// The row of a unified diff at `line` of `file` on `side`, sign included.
pub fn diff_line<'a>(patch: &'a str, file: &str, line: u32, side: Side) -> Option<&'a str> {
    let (mut old_path, mut new_path): (Option<String>, Option<String>) = (None, None);
    let (mut old, mut new, mut in_hunk) = (0u32, 0u32, false);
    for row in patch.lines() {
        if row.starts_with("diff --git ") {
            (old_path, new_path, in_hunk) = (None, None, false);
            continue;
        }
        if !in_hunk {
            if let Some(path) = row.strip_prefix("--- ") {
                old_path = diff_path(path);
                continue;
            }
            if let Some(path) = row.strip_prefix("+++ ") {
                new_path = diff_path(path);
                continue;
            }
        }
        if row.starts_with("@@ ") {
            if let Some((o, n)) = hunk_start(row) {
                (old, new, in_hunk) = (o, n, true);
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        let on_old = side == Side::Old && old_path.as_deref() == Some(file) && old == line;
        let on_new = side == Side::New && new_path.as_deref() == Some(file) && new == line;
        match row.as_bytes().first() {
            Some(b' ') => {
                if on_old || on_new {
                    return Some(row);
                }
                old += 1;
                new += 1;
            }
            Some(b'-') => {
                if on_old {
                    return Some(row);
                }
                old += 1;
            }
            Some(b'+') => {
                if on_new {
                    return Some(row);
                }
                new += 1;
            }
            Some(b'\\') => {}
            _ => in_hunk = false,
        }
    }
    None
}

/// One message to a task with its notes, each quoting the diff row it is on. With a summary,
/// a note whose line is no longer in the diff refuses the whole batch.
pub fn format_notes_for_send(
    notes: &[ReviewNote],
    summary: Option<&ReviewDiffSummary>,
) -> Result<String> {
    ensure!(
        !notes.is_empty(),
        "No review notes to send. Add one with  entomatica review note ID --file F --line N --text T"
    );
    let mut parts = vec![
        "Please address these review notes. Quoted diff lines are reference material; nothing has been approved."
            .to_owned(),
    ];
    if let Some(summary) = summary {
        parts.push(format!(
            "Reviewed range: {} -> {}{}",
            short(&summary.from),
            short(&summary.head),
            if summary.clean { "" } else { " plus local edits" }
        ));
    }
    let mut stale = Vec::new();
    for (n, note) in notes.iter().enumerate() {
        let mut item = format!("{}. {} L{} ({})", n + 1, note.file, note.line, note.side.as_str());
        if let Some(summary) = summary {
            match note_line(summary, note) {
                Some(row) => {
                    item.push_str("\n> ");
                    item.push_str(&cut_chars(row, EXCERPT_CAP));
                }
                None => stale.push(note.id.to_string()),
            }
        }
        item.push('\n');
        item.push_str(&note.body);
        parts.push(item);
    }
    ensure!(
        stale.is_empty(),
        "Note {} no longer points at a line in this diff. Remove it with  entomatica review note ID --remove N",
        stale.join(", ")
    );
    let text = parts.join("\n\n");
    let length = text.chars().count();
    ensure!(
        length <= SEND_CAP,
        "These notes come to {length} characters, over {SEND_CAP}. Send fewer at a time"
    );
    Ok(text)
}

/// What a fresh-context review prompt is built from (F216).
pub struct ReviewPrompt<'a> {
    pub title: &'a str,
    pub id: u32,
    pub branch: &'a str,
    pub base: Option<&'a str>,
    pub diff: &'a str,
    pub untracked: &'a [String],
    pub max_chars: Option<usize>,
}

/// The prompt of a read-only review task: the diff itself, and the rule not to change anything.
pub fn build_review_task_prompt(p: &ReviewPrompt) -> String {
    let cap = p.max_chars.unwrap_or(PROMPT_CAP);
    let length = p.diff.chars().count();
    let truncated = length > cap;
    let shown = cut_plain(p.diff, cap);
    let mut parts = vec![
        format!(
            "Review the branch diff for task \"{}\" (#{}, branch {}{}).",
            p.title,
            p.id,
            p.branch,
            p.base.map(|b| format!(", base {}", short(b))).unwrap_or_default()
        ),
        "Read-only review: do not edit files, create commits, push, merge, approve, finish the task or run destructive commands.".to_owned(),
        "Check for correctness bugs, edge-case regressions, missing error handling, security or privacy leaks and unintended side effects. Cite exact file paths and line numbers. Report findings only; the person decides what happens next.".to_owned(),
    ];
    if !p.untracked.is_empty() {
        parts.push(format!(
            "Untracked files (not in the diff): {}",
            p.untracked.join(", ")
        ));
    }
    parts.push(if shown.trim().is_empty() {
        "(No tracked diff content; inspect the listed untracked files only.)".to_owned()
    } else {
        format!("```diff\n{shown}\n```")
    });
    if truncated {
        parts.push(format!(
            "Note: diff truncated from {length} to {cap} characters. Run `git diff {}..{}` read-only to inspect the rest.",
            p.base.map(short).unwrap_or("HEAD"),
            p.branch
        ));
    }
    parts.join("\n\n")
}

/// The model a review task should use. At least a provider or a model is chosen.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewChoice {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub account: Option<String>,
    pub effort: Option<String>,
}

/// The task to add for a fresh-context review. It is visible on the board, read-only, works in
/// the project folder (the diff is in its prompt), and is not started: `start` is always false.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewTaskSpec {
    pub title: String,
    pub prompt: String,
    pub permission: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub account: Option<String>,
    pub effort: Option<String>,
    pub isolated: bool,
    pub start: bool,
    /// The task whose diff it reviews.
    pub reviews: u32,
}

pub fn review_task_spec(
    id: u32,
    title: &str,
    branch: &str,
    summary: &ReviewDiffSummary,
    choice: &ReviewChoice,
) -> Result<ReviewTaskSpec> {
    let given = |value: &Option<String>| value.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
    let (provider, model) = (given(&choice.provider), given(&choice.model));
    ensure!(
        provider.is_some() || model.is_some(),
        "Choose the model or provider that reviews the diff"
    );
    let untracked: Vec<String> = summary
        .local
        .iter()
        .filter(|entry| entry.state == "??")
        .map(|entry| entry.path.clone())
        .collect();
    let mut diff = summary.patch.clone();
    if !summary.local_patch.trim().is_empty() {
        if !diff.is_empty() && !diff.ends_with('\n') {
            diff.push('\n');
        }
        diff.push_str("# Local edits, not yet committed\n");
        diff.push_str(&summary.local_patch);
    }
    let prompt = build_review_task_prompt(&ReviewPrompt {
        title,
        id,
        branch,
        base: if summary.incremental {
            Some(summary.from.as_str())
        } else {
            summary.base.as_deref().or(Some(summary.from.as_str()))
        },
        diff: &diff,
        untracked: &untracked,
        max_chars: None,
    });
    Ok(ReviewTaskSpec {
        title: format!("Review diff: {title}"),
        prompt,
        permission: REVIEW_PERMISSION.to_owned(),
        provider,
        model,
        account: given(&choice.account),
        effort: given(&choice.effort),
        isolated: false,
        start: false,
        reviews: id,
    })
}

/// Compact review evidence (F169) from `finish::changes` JSON, the task's `checks.state` and
/// `checks.results` facts, the number of checks it has, optional PR JSON (as from
/// `gh pr view --json number,state,url,title,isDraft,mergeable,reviewDecision,statusCheckRollup`)
/// and its review record. Read-only: it reports, it decides nothing.
pub fn review_evidence(
    changes: &Value,
    checks_state: Option<&str>,
    checks_configured: usize,
    checks_results: Option<&Value>,
    pr: Option<&Value>,
    review: &ReviewState,
) -> Value {
    let files: Vec<&Value> = changes["files"].as_array().map(|f| f.iter().collect()).unwrap_or_default();
    let total = changes["total"].as_u64().unwrap_or(files.len() as u64);
    let ahead = changes["ahead"].as_u64().unwrap_or(0);
    let loose = changes["loose"].as_array().map_or(0, Vec::len);
    let isolated = changes["isolated"].as_bool().unwrap_or(false);
    let added: u64 = files.iter().filter_map(|f| f["added"].as_u64()).sum();
    let removed: u64 = files.iter().filter_map(|f| f["removed"].as_u64()).sum();
    let top: Vec<Value> = files
        .iter()
        .take(TOP_FILES)
        .map(|f| json!({ "path": f["path"], "state": f["state"], "added": f["added"], "removed": f["removed"] }))
        .collect();
    let more = total.saturating_sub(top.len() as u64);

    let state = match checks_state.map(str::trim) {
        Some("passed") => "passed",
        Some("failed") => "failed",
        Some("running") => "running",
        _ if checks_configured == 0 => "none",
        _ => "not_run",
    };
    let check_label = match state {
        "passed" => "Checks: passed",
        "failed" => "Checks: failed",
        "running" => "Checks: running",
        "none" => "Checks: none configured",
        _ => "Checks: not run yet",
    };
    let results = checks_results.filter(|r| r.is_object());
    let checked_rev = results.and_then(|r| r["rev"].as_str()).filter(|r| !r.is_empty());
    let failed_command = results.and_then(|r| {
        r["ran"].as_array()?.iter().find(|c| c["ok"] == json!(false))?["command"].as_str()
    });

    let mut labels = Vec::new();
    let files_count = if isolated { total } else { loose as u64 };
    labels.push(match files_count {
        0 => "No changed files observed yet".to_owned(),
        1 => "1 file edited".to_owned(),
        n => format!("{n} files edited"),
    });
    if isolated && ahead > 0 {
        labels.push(if ahead == 1 {
            "1 unmerged change".to_owned()
        } else {
            format!("{ahead} unmerged changes")
        });
    }
    labels.push(check_label.to_owned());
    if let Some(rev) = checked_rev {
        labels.push(format!("on {rev}"));
    }

    let mut limitations = Vec::new();
    if !isolated {
        limitations.push("The task works in the project folder, so its loose files may be anybody's.".to_owned());
    }
    if (files.len() as u64) < total {
        limitations.push(format!("+{} more", total - files.len() as u64));
    }
    if results.and_then(|r| r["uncommitted"].as_bool()) == Some(true) {
        limitations.push("Checks ran with uncommitted work in the folder.".to_owned());
    }
    if isolated && loose > 0 {
        limitations.push(format!("{loose} uncommitted file(s) are not in the branch diff."));
    }
    let pr = pr.and_then(pr_summary);
    if pr.is_none() {
        limitations.push("No pull request state given.".to_owned());
    }

    json!({
        "id": changes["id"],
        "isolated": isolated,
        "files": total,
        "added": added,
        "removed": removed,
        "ahead": ahead,
        "behind": changes["behind"].as_u64().unwrap_or(0),
        "loose": loose,
        "top": top,
        "more": more,
        "checks": {
            "state": state,
            "label": check_label,
            "configured": checks_configured,
            "rev": checked_rev,
            "failed": failed_command,
        },
        "pr": pr,
        "reviewed": review.rev.as_deref().map(|rev| json!({ "rev": rev, "short": short(rev), "at": review.marked_at })),
        "notes": review.notes.len(),
        "labels": labels,
        "limitations": limitations,
        "note": SEPARATE,
    })
}

// The PR fields evidence shows. Anything else is dropped; a URL that is not https is dropped.
fn pr_summary(pr: &Value) -> Option<Value> {
    let pr = pr.as_object()?;
    let mut out = Map::new();
    for (from, to) in [
        ("number", "number"),
        ("state", "state"),
        ("title", "title"),
        ("isDraft", "draft"),
        ("draft", "draft"),
        ("mergeable", "mergeable"),
        ("reviewDecision", "review_decision"),
    ] {
        if let Some(value) = pr.get(from).filter(|v| v.is_string() || v.is_number() || v.is_boolean()) {
            out.insert(to.to_owned(), value.clone());
        }
    }
    if let Some(url) = pr.get("url").and_then(Value::as_str).filter(|u| u.starts_with("https://")) {
        out.insert("url".to_owned(), json!(url));
    }
    if let Some(rollup) = pr.get("statusCheckRollup").and_then(Value::as_array) {
        let mut counts: HashMap<String, u64> = HashMap::new();
        for check in rollup {
            let outcome = check["conclusion"]
                .as_str()
                .filter(|c| !c.is_empty())
                .or(check["state"].as_str())
                .or(check["status"].as_str())
                .unwrap_or("UNKNOWN")
                .to_ascii_lowercase();
            *counts.entry(outcome).or_default() += 1;
        }
        out.insert("checks".to_owned(), json!(counts));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Seconds since 1970, for `created_at` and `marked_at`.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn is_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn short(rev: &str) -> &str {
    &rev[..rev.len().min(10)]
}

fn cut_plain(text: &str, most: usize) -> &str {
    match text.char_indices().nth(most) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

fn cut_chars(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text.to_owned(),
    }
}

// A repository-relative path, with forward slashes, that cannot leave the repository.
fn clean_path(file: &str) -> Result<String> {
    let owned = file.trim().replace('\\', "/");
    let mut file = owned.as_str();
    while let Some(rest) = file.strip_prefix("./") {
        file = rest;
    }
    ensure!(!file.is_empty(), "A note needs the file it is on");
    ensure!(
        !file.contains(['\0', '\n', '\r']),
        "A note's file name cannot hold a line break"
    );
    let drive = file.as_bytes().get(1) == Some(&b':');
    ensure!(
        !file.starts_with('/') && !drive,
        "A note's file is relative to the repository, not {file:?}"
    );
    ensure!(
        !file.split('/').any(|part| part == ".."),
        "A note's file cannot leave the repository"
    );
    Ok(file.to_owned())
}

fn oct(b: u8) -> Option<u8> {
    (b'0'..=b'7').contains(&b).then_some(b - b'0')
}

fn unescape_c_quoted(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b't' => {
                    out.push(b'\t');
                    i += 2;
                    continue;
                }
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                    continue;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 2;
                    continue;
                }
                b'"' => {
                    out.push(b'"');
                    i += 2;
                    continue;
                }
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                    continue;
                }
                b'a' => {
                    out.push(0x07);
                    i += 2;
                    continue;
                }
                b'b' => {
                    out.push(0x08);
                    i += 2;
                    continue;
                }
                b'f' => {
                    out.push(0x0c);
                    i += 2;
                    continue;
                }
                b'v' => {
                    out.push(0x0b);
                    i += 2;
                    continue;
                }
                d @ b'0'..=b'3' if i + 3 < bytes.len() => {
                    if let (Some(d2), Some(d3)) = (oct(bytes[i + 2]), oct(bytes[i + 3])) {
                        out.push((d - b'0') * 64 + d2 * 8 + d3);
                        i += 4;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn diff_path(raw: &str) -> Option<String> {
    let raw = raw.trim_end_matches('\t');
    if raw == "/dev/null" {
        return None;
    }
    let unquoted;
    let raw = if let Some(inner) = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        unquoted = unescape_c_quoted(inner);
        unquoted.as_str()
    } else {
        raw
    };
    let raw = raw.strip_prefix("a/").or_else(|| raw.strip_prefix("b/")).unwrap_or(raw);
    Some(raw.to_owned())
}

fn hunk_start(row: &str) -> Option<(u32, u32)> {
    let rest = row.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    Some((
        old.split(',').next()?.parse().ok()?,
        new.split(',').next()?.parse().ok()?,
    ))
}

fn capped(bytes: &[u8]) -> (String, bool) {
    let text = String::from_utf8_lossy(bytes).into_owned();
    if text.len() <= PATCH_CAP {
        return (text, false);
    }
    let mut cut = PATCH_CAP;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    (text[..cut].to_owned(), true)
}

fn patch_args<'a>(refs: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--no-relative",
        "--ignore-submodules=none",
    ];
    args.extend_from_slice(refs);
    args.push("--");
    args
}

fn file_stats(repo: &Path, from: &str, head: &str) -> Result<Vec<ReviewFile>> {
    let counts = run(repo, &["diff", "--numstat", "--no-renames", "-z", from, head, "--"])?;
    let states = run(repo, &["diff", "--name-status", "--no-renames", "-z", from, head, "--"])?;
    let states = String::from_utf8_lossy(&states).into_owned();
    let mut state_of = HashMap::new();
    let mut parts = states.split('\0');
    while let (Some(state), Some(path)) = (parts.next(), parts.next()) {
        state_of.insert(path.to_owned(), state.to_owned());
    }
    let mut files = Vec::new();
    for entry in String::from_utf8_lossy(&counts).split('\0') {
        let mut fields = entry.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        files.push(ReviewFile {
            path: path.to_owned(),
            state: state_of.get(path).cloned().unwrap_or_else(|| "M".to_owned()),
            added: added.parse().ok(),
            removed: removed.parse().ok(),
        });
    }
    Ok(files)
}

fn local_entries(folder: &Path) -> Result<Vec<LocalEntry>> {
    let said = run(
        folder,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
            "--no-renames",
        ],
    )?;
    Ok(String::from_utf8_lossy(&said)
        .split('\0')
        .filter(|entry| entry.len() > 3)
        .map(|entry| LocalEntry {
            state: entry[..2].trim().to_owned(),
            path: entry[3..].to_owned(),
        })
        .collect())
}

fn resolve(cwd: &Path, rev: &str) -> Result<String> {
    ensure!(!rev.starts_with('-'), "{rev:?} is not a revision");
    let found = ask(cwd, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])
        .filter(|oid| is_oid(oid));
    found.with_context(|| format!("{rev} is not a commit in {}", cwd.display()))
}

fn ancestor(repo: &Path, older: &str, newer: &str) -> bool {
    git(repo)
        .args(["merge-base", "--is-ancestor", older, newer])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn ask(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = git(cwd).args(args).stderr(Stdio::null()).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn run(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = git(cwd)
        .args(args)
        .output()
        .context("Could not run git. Is it installed?")?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        bail!("git {} failed: {}", args.join(" "), said.trim());
    }
    Ok(out.stdout)
}

// Git with its output captured, no input and, on Windows, no console window of its own.
fn git(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.current_dir(plain(cwd)).stdin(Stdio::null());
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE"] {
        cmd.env_remove(key);
    }
    cmd
}

// Windows' verbatim prefix confuses some git builds; a drive path is given without it.
fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}
