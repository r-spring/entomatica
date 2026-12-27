//! Reviewing a task's diff (engine 0.21.0): "since my last review" and line notes (F227),
//! fresh-context review tasks (F216), and compact review evidence (F169).
//!
//! Adapted from `src/review-changes.ts`, `review-editor.ts`, and `board.ts` (`diffReviewPrompt`)
//! in r-spring/entomatical `development/entomatica` at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee
//! (GNU GPL version 3, LICENSE). Kept: incremental merge-base/ancestor rules, diff flags, 4 MiB
//! cap blocking Mark reviewed, 12,000-char notes cap, 320-char excerpts, and 48,000-char read-only
//! prompt. Changed: state/notes stored in `review` fact; review task described, never auto-started.
use crate::util::{proc::{git_cmd, git_ok, git_opt, run_with_timeout}, text::{clip_chars, truncate_chars}, time::now_u64};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const GIT_DIFF_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_RUN_CAP: usize = 16 << 20;

pub const FACT: &str = "review";
pub const PATCH_CAP: usize = 4 * 1024 * 1024;
pub const PROMPT_CAP: usize = 48_000;
pub const SEND_CAP: usize = 12_000;
pub const MOST_NOTES: usize = 200;
pub const NOTE_CAP: usize = 4_000;
pub const REVIEW_PERMISSION: &str = "plan";
const EXCERPT_CAP: usize = 320;
const TOP_FILES: usize = 5;
pub const SEPARATE: &str = "Review, Done and delivery stay separate; Finish and Merge confirm before changing git.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side { Old, New }

impl Side {
    pub fn parse(text: &str) -> Result<Side> {
        match text.trim().to_ascii_lowercase().as_str() {
            "old" | "left" | "-" => Ok(Side::Old),
            "new" | "right" | "+" => Ok(Side::New),
            other => bail!("A note's side is old or new, not {other:?}"),
        }
    }
    pub fn as_str(self) -> &'static str { match self { Side::Old => "old", Side::New => "new" } }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewNote { pub id: u32, pub file: String, pub line: u32, pub side: Side, pub body: String, pub created_at: u64 }

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewState {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub marked_at: Option<u64>,
    #[serde(default)] pub notes: Vec<ReviewNote>,
    #[serde(default)] pub last_id: u32,
}

impl ReviewState {
    pub fn from_fact(fact: Option<&str>) -> Result<Self> {
        match fact.map(str::trim).filter(|t| !t.is_empty()) {
            None => Ok(Self::default()),
            Some(t) => serde_json::from_str(t).context("The task's review record is not valid JSON"),
        }
    }
    /// Whether a task's review record says that somebody marked it reviewed.
    pub fn is_marked(fact: &str) -> bool { Self::from_fact(Some(fact)).is_ok_and(|s| s.marked_at.is_some()) }
    pub fn to_fact(&self) -> Result<String> { Ok(serde_json::to_string(self)?) }

    pub fn mark(&mut self, rev: &str, base: Option<&str>, now: u64) -> Result<()> {
        ensure!(is_oid(rev), "{rev:?} is not a full commit id");
        if let Some(b) = base { ensure!(is_oid(b), "{b:?} is not a full commit id"); }
        (self.rev, self.base, self.marked_at) = (Some(rev.to_owned()), base.map(str::to_owned), Some(now));
        Ok(())
    }

    pub fn add_note(&mut self, file: &str, line: u32, side: Side, body: &str, now: u64) -> Result<&ReviewNote> {
        let file = clean_path(file)?;
        ensure!(line >= 1, "A note's line starts at 1");
        let body = body.trim();
        ensure!(!body.is_empty(), "A note needs some text");
        ensure!(body.chars().count() <= NOTE_CAP, "A note is at most {NOTE_CAP} characters");
        ensure!(self.notes.len() < MOST_NOTES, "This review already has {MOST_NOTES} notes. Send or remove some first");
        let id = self.last_id.max(self.notes.iter().map(|n| n.id).max().unwrap_or(0)) + 1;
        self.last_id = id;
        self.notes.push(ReviewNote { id, file, line, side, body: body.to_owned(), created_at: now });
        Ok(self.notes.last().expect("just pushed"))
    }

    pub fn remove_note(&mut self, id: u32) -> bool {
        let before = self.notes.len();
        self.notes.retain(|n| n.id != id);
        self.notes.len() != before
    }
    pub fn clear_notes(&mut self) -> usize { std::mem::take(&mut self.notes).len() }
    pub fn clear(&mut self) { *self = Self { last_id: self.last_id, ..Self::default() }; }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewFile { pub path: String, pub state: String, pub added: Option<u64>, pub removed: Option<u64> }

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalEntry { pub state: String, pub path: String }

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewDiffSummary {
    pub from: String, pub head: String, pub base: Option<String>, pub incremental: bool, pub label: String,
    pub files: Vec<ReviewFile>, pub added: u64, pub removed: u64, pub patch: String,
    pub truncated: bool, pub clean: bool, pub local: Vec<LocalEntry>, pub local_patch: String,
}

fn diff_resolved(repo: &Path, from: String, head: String) -> Result<ReviewDiffSummary> {
    let files = file_stats(repo, &from, &head)?;
    let (patch, truncated) = run_patch(repo, &[&from, &head])?;
    Ok(ReviewDiffSummary {
        added: files.iter().filter_map(|f| f.added).sum(),
        removed: files.iter().filter_map(|f| f.removed).sum(),
        from, head, base: None, incremental: false, label: "Diff".to_owned(),
        files, patch, truncated, clean: true, local: Vec::new(), local_patch: String::new(),
    })
}

pub fn diff_since_last(repo: &Path, base_rev: &str, head_rev: &str) -> Result<ReviewDiffSummary> {
    let (from, head) = (resolve(repo, base_rev)?, resolve(repo, head_rev)?);
    diff_resolved(repo, from, head)
}

pub fn review_since_last(repo: &Path, worktree: Option<&Path>, onto: &str, branch: &str, state: &ReviewState) -> Result<ReviewDiffSummary> {
    let head = match worktree {
        Some(folder) => {
            ensure!(git_opt(folder, &["symbolic-ref", "--short", "HEAD"]).as_deref() == Some(branch), "The task's folder is no longer on {branch}");
            resolve(folder, "HEAD")?
        }
        None => resolve(repo, branch)?,
    };
    let onto = resolve(repo, onto)?;
    let base = git_opt(repo, &["merge-base", &onto, &head]).filter(|b| is_oid(b)).context("No common base for this review")?;
    let last = state.rev.as_deref().filter(|r| is_oid(r));
    let incremental = last.is_some_and(|rev| state.base.as_deref() == Some(base.as_str()) && git_ok(repo, &["merge-base", "--is-ancestor", rev, &head]));
    let from = if incremental { last.unwrap().to_owned() } else { base.clone() };
    let mut summary = diff_resolved(repo, from, head)?;
    summary.label = if incremental { "Since my last review" } else if last.is_some() { "Base changed or history unavailable. Showing the full branch." } else { "First review \u{b7} full branch" }.to_owned();
    (summary.base, summary.incremental) = (Some(base), incremental);
    if let Some(folder) = worktree {
        summary.local = local_entries(folder)?;
        if !summary.local.is_empty() {
            let (local, cut) = run_patch(folder, &["HEAD"])?;
            summary.local_patch = local;
            summary.truncated |= cut;
        }
    }
    summary.clean = summary.local.is_empty();
    Ok(summary)
}

pub fn can_mark(summary: &ReviewDiffSummary) -> Result<()> {
    ensure!(summary.clean, "Only a clean review can be marked. Commit the local edits, then review again");
    ensure!(!summary.truncated, "This diff was cut at 4 MiB ({PATCH_CAP} bytes), so it cannot be marked reviewed");
    Ok(())
}

pub fn mark_reviewed(state: &mut ReviewState, summary: &ReviewDiffSummary, now: u64) -> Result<()> {
    can_mark(summary)?;
    state.mark(&summary.head, summary.base.as_deref(), now)
}

pub fn note_line<'a>(summary: &'a ReviewDiffSummary, note: &ReviewNote) -> Option<&'a str> {
    diff_line(&summary.patch, &note.file, note.line, note.side).or_else(|| diff_line(&summary.local_patch, &note.file, note.line, note.side))
}

pub fn diff_line<'a>(patch: &'a str, file: &str, line: u32, side: Side) -> Option<&'a str> {
    let (mut old_path, mut new_path, mut old, mut new, mut in_hunk) = (None, None, 0u32, 0u32, false);
    for row in patch.lines() {
        if row.starts_with("diff --git ") { (old_path, new_path, in_hunk) = (None, None, false); continue; }
        if !in_hunk {
            if let Some(p) = row.strip_prefix("--- ") { old_path = diff_path(p); continue; }
            if let Some(p) = row.strip_prefix("+++ ") { new_path = diff_path(p); continue; }
        }
        if row.starts_with("@@ ") { if let Some((o, n)) = hunk_start(row) { (old, new, in_hunk) = (o, n, true); } continue; }
        if !in_hunk { continue; }
        let on_old = side == Side::Old && old_path.as_deref() == Some(file) && old == line;
        let on_new = side == Side::New && new_path.as_deref() == Some(file) && new == line;
        match row.as_bytes().first() {
            Some(b' ') => { if on_old || on_new { return Some(row); } old += 1; new += 1; }
            Some(b'-') => { if on_old { return Some(row); } old += 1; }
            Some(b'+') => { if on_new { return Some(row); } new += 1; }
            Some(b'\\') => {}
            _ => in_hunk = false,
        }
    }
    None
}

/// Resolves all target `(file, line, side)` note locations in a single linear pass over `patch`.
fn index_note_lines<'a>(
    patch: &'a str,
    wanted: &HashMap<(&str, u32, Side), Vec<usize>>,
    found: &mut [Option<&'a str>],
) {
    if patch.is_empty() || wanted.is_empty() { return; }
    let mut remaining = found.iter().filter(|x| x.is_none()).count();
    if remaining == 0 { return; }
    let (mut old_path, mut new_path, mut old, mut new, mut in_hunk) = (None::<String>, None::<String>, 0u32, 0u32, false);
    for row in patch.lines() {
        if row.starts_with("diff --git ") { (old_path, new_path, in_hunk) = (None, None, false); continue; }
        if !in_hunk {
            if let Some(p) = row.strip_prefix("--- ") { old_path = diff_path(p); continue; }
            if let Some(p) = row.strip_prefix("+++ ") { new_path = diff_path(p); continue; }
        }
        if row.starts_with("@@ ") { if let Some((o, n)) = hunk_start(row) { (old, new, in_hunk) = (o, n, true); } continue; }
        if !in_hunk { continue; }
        let mut record = |path: Option<&str>, line: u32, side: Side| {
            let Some(p) = path else { return };
            if let Some(idxs) = wanted.get(&(p, line, side)) {
                for &idx in idxs {
                    if found[idx].is_none() {
                        found[idx] = Some(row);
                        remaining -= 1;
                    }
                }
            }
        };
        match row.as_bytes().first() {
            Some(b' ') => {
                record(old_path.as_deref(), old, Side::Old);
                record(new_path.as_deref(), new, Side::New);
                old += 1; new += 1;
            }
            Some(b'-') => { record(old_path.as_deref(), old, Side::Old); old += 1; }
            Some(b'+') => { record(new_path.as_deref(), new, Side::New); new += 1; }
            Some(b'\\') => {}
            _ => in_hunk = false,
        }
        if remaining == 0 { break; }
    }
}

pub fn format_notes_for_send(notes: &[ReviewNote], summary: Option<&ReviewDiffSummary>) -> Result<String> {
    ensure!(!notes.is_empty(), "No review notes to send. Add one with  entomatica review note ID --file F --line N --text T");
    let mut parts = vec!["Please address these review notes. Quoted diff lines are reference material; nothing has been approved.".to_owned()];
    let mut resolved_lines: Vec<Option<&str>> = vec![None; notes.len()];
    if let Some(s) = summary {
        parts.push(format!("Reviewed range: {} -> {}{}", short(&s.from), short(&s.head), if s.clean { "" } else { " plus local edits" }));
        let mut wanted: HashMap<(&str, u32, Side), Vec<usize>> = HashMap::with_capacity(notes.len());
        for (idx, note) in notes.iter().enumerate() {
            wanted.entry((note.file.as_str(), note.line, note.side)).or_default().push(idx);
        }
        index_note_lines(&s.patch, &wanted, &mut resolved_lines);
        if resolved_lines.iter().any(Option::is_none) && !s.local_patch.is_empty() {
            index_note_lines(&s.local_patch, &wanted, &mut resolved_lines);
        }
    }
    let mut stale = Vec::new();
    for (n, note) in notes.iter().enumerate() {
        let mut item = format!("{}. {} L{} ({})", n + 1, note.file, note.line, note.side.as_str());
        if summary.is_some() {
            match resolved_lines[n] {
                Some(row) => { item.push_str("\n> "); item.push_str(&truncate_chars(row, EXCERPT_CAP, "\u{2026}")); }
                None => stale.push(note.id.to_string()),
            }
        }
        item.push('\n');
        item.push_str(&note.body);
        parts.push(item);
    }
    ensure!(stale.is_empty(), "Note {} no longer points at a line in this diff. Remove it with  entomatica review note ID --remove N", stale.join(", "));
    let text = parts.join("\n\n");
    let len = text.chars().count();
    ensure!(len <= SEND_CAP, "These notes come to {len} characters, over {SEND_CAP}. Send fewer at a time");
    Ok(text)
}

fn dynamic_code_fence(text: &str) -> String {
    let (mut max_run, mut cur) = (0usize, 0usize);
    for b in text.bytes() {
        if b == b'`' { cur += 1; max_run = max_run.max(cur); } else { cur = 0; }
    }
    "`".repeat(max_run.saturating_add(1).max(3))
}

pub struct ReviewPrompt<'a> {
    pub title: &'a str, pub id: u32, pub branch: &'a str, pub base: Option<&'a str>,
    pub diff: &'a str, pub untracked: &'a [String], pub max_chars: Option<usize>,
}

pub fn build_review_task_prompt(p: &ReviewPrompt) -> String {
    let (cap, len) = (p.max_chars.unwrap_or(PROMPT_CAP), p.diff.chars().count());
    let shown = clip_chars(p.diff, cap);
    let mut parts = vec![
        format!("Review the branch diff for task \"{}\" (#{}, branch {}{}).", p.title, p.id, p.branch, p.base.map(|b| format!(", base {}", short(b))).unwrap_or_default()),
        "Read-only review: do not edit files, create commits, push, merge, approve, finish the task or run destructive commands.".to_owned(),
        "Check for correctness bugs, edge-case regressions, missing error handling, security or privacy leaks and unintended side effects. Cite exact file paths and line numbers. Report findings only; the person decides what happens next.".to_owned(),
    ];
    if !p.untracked.is_empty() { parts.push(format!("Untracked files (not in the diff): {}", p.untracked.join(", "))); }
    let fence = dynamic_code_fence(&shown);
    parts.push(if shown.trim().is_empty() { "(No tracked diff content; inspect the listed untracked files only.)".to_owned() } else { format!("{fence}diff\n{shown}\n{fence}") });
    if len > cap {
        parts.push(format!("Note: diff truncated from {len} to {cap} characters. Run `git diff {}..{}` read-only to inspect the rest.", p.base.map(short).unwrap_or_else(|| "HEAD".to_owned()), p.branch));
    }
    parts.join("\n\n")
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewChoice { pub provider: Option<String>, pub model: Option<String>, pub account: Option<String>, pub effort: Option<String> }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewTaskSpec {
    pub title: String, pub prompt: String, pub permission: String,
    pub provider: Option<String>, pub model: Option<String>, pub account: Option<String>, pub effort: Option<String>,
    pub isolated: bool, pub start: bool, pub reviews: u32,
}

pub fn review_task_spec(id: u32, title: &str, branch: &str, summary: &ReviewDiffSummary, choice: &ReviewChoice) -> Result<ReviewTaskSpec> {
    let given = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let (provider, model) = (given(&choice.provider), given(&choice.model));
    ensure!(provider.is_some() || model.is_some(), "Choose the model or provider that reviews the diff");
    let untracked: Vec<String> = summary.local.iter().filter(|e| e.state == "??").map(|e| e.path.clone()).collect();
    let mut diff = summary.patch.clone();
    if !summary.local_patch.trim().is_empty() {
        if !diff.is_empty() && !diff.ends_with('\n') { diff.push('\n'); }
        diff.push_str("# Local edits, not yet committed\n");
        diff.push_str(&summary.local_patch);
    }
    let base = if summary.incremental { Some(summary.from.as_str()) } else { summary.base.as_deref().or(Some(summary.from.as_str())) };
    let prompt = build_review_task_prompt(&ReviewPrompt { title, id, branch, base, diff: &diff, untracked: &untracked, max_chars: None });
    Ok(ReviewTaskSpec {
        title: format!("Review diff: {title}"), prompt, permission: REVIEW_PERMISSION.to_owned(),
        provider, model, account: given(&choice.account), effort: given(&choice.effort), isolated: false, start: false, reviews: id,
    })
}

pub fn review_evidence(changes: &Value, checks_state: Option<&str>, checks_configured: usize, checks_results: Option<&Value>, pr: Option<&Value>, review: &ReviewState) -> Value {
    let files: Vec<&Value> = changes["files"].as_array().map(|f| f.iter().collect()).unwrap_or_default();
    let (total, ahead, loose) = (changes["total"].as_u64().unwrap_or(files.len() as u64), changes["ahead"].as_u64().unwrap_or(0), changes["loose"].as_array().map_or(0, Vec::len));
    let isolated = changes["isolated"].as_bool().unwrap_or(false);
    let (added, removed): (u64, u64) = (files.iter().filter_map(|f| f["added"].as_u64()).sum(), files.iter().filter_map(|f| f["removed"].as_u64()).sum());
    let top: Vec<Value> = files.iter().take(TOP_FILES).map(|f| json!({ "path": f["path"], "state": f["state"], "added": f["added"], "removed": f["removed"] })).collect();
    let (state, check_label) = match checks_state.map(str::trim) {
        Some("passed") => ("passed", "Checks: passed"),
        Some("failed") => ("failed", "Checks: failed"),
        Some("running") => ("running", "Checks: running"),
        _ if checks_configured == 0 => ("none", "Checks: none configured"),
        _ => ("not_run", "Checks: not run yet"),
    };
    let results = checks_results.filter(|r| r.is_object());
    let checked_rev = results.and_then(|r| r["rev"].as_str()).filter(|r| !r.is_empty());
    let failed_cmd = results.and_then(|r| r["ran"].as_array()?.iter().find(|c| c["ok"] == json!(false))?["command"].as_str());
    let mut labels = vec![match if isolated { total } else { loose as u64 } {
        0 => "No changed files observed yet".to_owned(), 1 => "1 file edited".to_owned(), n => format!("{n} files edited"),
    }];
    if isolated && ahead > 0 { labels.push(if ahead == 1 { "1 unmerged change".to_owned() } else { format!("{ahead} unmerged changes") }); }
    labels.push(check_label.to_owned());
    if let Some(rev) = checked_rev { labels.push(format!("on {rev}")); }
    let mut limitations = Vec::new();
    if !isolated { limitations.push("The task works in the project folder, so its loose files may be anybody's.".to_owned()); }
    if (files.len() as u64) < total { limitations.push(format!("+{} more", total - files.len() as u64)); }
    if results.and_then(|r| r["uncommitted"].as_bool()) == Some(true) { limitations.push("Checks ran with uncommitted work in the folder.".to_owned()); }
    if isolated && loose > 0 { limitations.push(format!("{loose} uncommitted file(s) are not in the branch diff.")); }
    let pr = pr.and_then(pr_summary);
    if pr.is_none() { limitations.push("No pull request state given.".to_owned()); }
    json!({
        "id": changes["id"], "isolated": isolated, "files": total, "added": added, "removed": removed,
        "ahead": ahead, "behind": changes["behind"].as_u64().unwrap_or(0), "loose": loose, "top": top,
        "more": total.saturating_sub(top.len() as u64),
        "checks": { "state": state, "label": check_label, "configured": checks_configured, "rev": checked_rev, "failed": failed_cmd },
        "pr": pr, "reviewed": review.rev.as_deref().map(|rev| json!({ "rev": rev, "short": short(rev), "at": review.marked_at })),
        "notes": review.notes.len(), "labels": labels, "limitations": limitations, "note": SEPARATE,
    })
}

fn pr_summary(pr: &Value) -> Option<Value> {
    let pr = pr.as_object()?;
    let mut out = Map::new();
    for (from, to) in [("number", "number"), ("state", "state"), ("title", "title"), ("isDraft", "draft"), ("draft", "draft"), ("mergeable", "mergeable"), ("reviewDecision", "review_decision")] {
        if let Some(v) = pr.get(from).filter(|v| v.is_string() || v.is_number() || v.is_boolean()) { out.insert(to.to_owned(), v.clone()); }
    }
    if let Some(u) = pr.get("url").and_then(Value::as_str).filter(|u| u.starts_with("https://")) { out.insert("url".to_owned(), json!(u)); }
    if let Some(rollup) = pr.get("statusCheckRollup").and_then(Value::as_array) {
        let mut counts: HashMap<String, u64> = HashMap::new();
        for c in rollup {
            let o = c["conclusion"].as_str().filter(|s| !s.is_empty()).or(c["state"].as_str()).or(c["status"].as_str()).unwrap_or("UNKNOWN").to_ascii_lowercase();
            *counts.entry(o).or_default() += 1;
        }
        out.insert("checks".to_owned(), json!(counts));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

pub fn now() -> u64 { now_u64() }
pub fn is_oid(text: &str) -> bool { matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) }
fn short(rev: &str) -> String { clip_chars(rev, 10) }

fn clean_path(file: &str) -> Result<String> {
    let owned = file.trim().replace('\\', "/");
    let mut file = owned.as_str();
    while let Some(r) = file.strip_prefix("./") { file = r; }
    ensure!(!file.is_empty(), "A note needs the file it is on");
    ensure!(!file.contains(['\0', '\n', '\r']), "A note's file name cannot hold a line break");
    ensure!(!file.starts_with('/') && file.as_bytes().get(1) != Some(&b':'), "A note's file is relative to the repository, not {file:?}");
    ensure!(!file.split('/').any(|p| p == ".."), "A note's file cannot leave the repository");
    Ok(file.to_owned())
}

fn unescape_c_quoted(s: &str) -> String {
    const ESCAPES: &[(u8, u8)] = &[(b't', b'\t'), (b'n', b'\n'), (b'r', b'\r'), (b'"', b'"'), (b'\\', b'\\'), (b'a', 0x07), (b'b', 0x08), (b'f', 0x0c), (b'v', 0x0b)];
    let oct = |b: u8| (b'0'..=b'7').contains(&b).then_some(b - b'0');
    let (bytes, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            if let Some(&(_, mapped)) = ESCAPES.iter().find(|&&(k, _)| k == bytes[i + 1]) { out.push(mapped); i += 2; continue; }
            if (b'0'..=b'3').contains(&bytes[i + 1]) && i + 3 < bytes.len() {
                if let (Some(d2), Some(d3)) = (oct(bytes[i + 2]), oct(bytes[i + 3])) {
                    out.push((bytes[i + 1] - b'0') * 64 + d2 * 8 + d3);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn diff_path(raw: &str) -> Option<String> {
    let raw = raw.trim_end_matches('\t');
    if raw == "/dev/null" { return None; }
    let unquoted;
    let raw = if let Some(inner) = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) { unquoted = unescape_c_quoted(inner); unquoted.as_str() } else { raw };
    Some(raw.strip_prefix("a/").or_else(|| raw.strip_prefix("b/")).unwrap_or(raw).to_owned())
}

fn hunk_start(row: &str) -> Option<(u32, u32)> {
    let (old, rest) = row.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    Some((old.split(',').next()?.parse().ok()?, new.split(',').next()?.parse().ok()?))
}

/// Streams `git diff` stdout up to `PATCH_CAP + 1` bytes with a hard timeout so oversized or
/// stalled diffs never buffer unboundedly in RAM or hang indefinitely.
fn run_patch(cwd: &Path, refs: &[&str]) -> Result<(String, bool)> {
    let mut args = vec!["-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--no-color", "--src-prefix=a/", "--dst-prefix=b/", "--no-relative", "--ignore-submodules=none"];
    args.extend_from_slice(refs);
    args.push("--");
    let mut cmd = git(cwd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.args(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("Could not run git. Is it installed?")?;
    let (out_tx, out_rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.take((PATCH_CAP + 1) as u64).read_to_end(&mut buf);
            let _ = out_tx.send(buf);
        });
    } else { drop(out_tx); }
    let (err_tx, err_rx) = mpsc::channel();
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err.take(64 * 1024).read_to_end(&mut b);
            let _ = err_tx.send(b);
        });
    } else { drop(err_tx); }
    let deadline = Instant::now() + GIT_DIFF_TIMEOUT;
    let mut buf = None;
    let mut timed_out = false;
    loop {
        if buf.is_none() {
            if let Ok(b) = out_rx.try_recv() {
                if b.len() > PATCH_CAP {
                    crate::program::end_tree(&mut child, true);
                    buf = Some(b);
                    break;
                }
                buf = Some(b);
            }
        }
        if child.try_wait()?.is_some() { break; }
        if Instant::now() >= deadline {
            timed_out = true;
            crate::program::end_tree(&mut child, true);
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let status = child.wait()?;
    let mut buf = buf.or_else(|| out_rx.recv_timeout(Duration::from_secs(5)).ok()).unwrap_or_default();
    let err = err_rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
    ensure!(!timed_out, "git {} timed out after {}s", args.join(" "), GIT_DIFF_TIMEOUT.as_secs());
    let truncated = buf.len() > PATCH_CAP;
    if truncated { buf.truncate(PATCH_CAP); }
    if !truncated && !status.success() { bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&err).trim()); }
    let text = String::from_utf8_lossy(&buf).into_owned();
    if !truncated && text.len() <= PATCH_CAP { return Ok((text, false)); }
    let mut cut = text.len().min(PATCH_CAP);
    while !text.is_char_boundary(cut) { cut -= 1; }
    Ok((text[..cut].to_owned(), true))
}

fn file_stats(repo: &Path, from: &str, head: &str) -> Result<Vec<ReviewFile>> {
    let counts = run(repo, &["diff", "--numstat", "--no-renames", "-z", from, head, "--"])?;
    let states = run(repo, &["diff", "--name-status", "--no-renames", "-z", from, head, "--"])?;
    let states_s = String::from_utf8_lossy(&states);
    let (mut state_of, mut parts) = (HashMap::new(), states_s.split('\0'));
    while let (Some(st), Some(p)) = (parts.next(), parts.next()) { state_of.insert(p.to_owned(), st.to_owned()); }
    Ok(String::from_utf8_lossy(&counts).split('\0').filter_map(|e| {
        let mut f = e.splitn(3, '\t');
        let (added, removed, path) = (f.next()?, f.next()?, f.next()?);
        Some(ReviewFile { state: state_of.get(path).cloned().unwrap_or_else(|| "M".to_owned()), path: path.to_owned(), added: added.parse().ok(), removed: removed.parse().ok() })
    }).collect())
}

fn local_entries(folder: &Path) -> Result<Vec<LocalEntry>> {
    let said = run(folder, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--ignore-submodules=none", "--no-renames"])?;
    Ok(String::from_utf8_lossy(&said).split('\0').filter(|e| e.len() > 3 && e.is_char_boundary(2) && e.is_char_boundary(3)).map(|e| LocalEntry { state: e[..2].trim().to_owned(), path: e[3..].to_owned() }).collect())
}

fn resolve(cwd: &Path, rev: &str) -> Result<String> {
    ensure!(!rev.starts_with('-'), "{rev:?} is not a revision");
    git_opt(cwd, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]).filter(|o| is_oid(o)).with_context(|| format!("{rev} is not a commit in {}", cwd.display()))
}

fn run(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = git(cwd);
    cmd.args(args);
    let res = run_with_timeout(&mut cmd, None, GIT_DIFF_TIMEOUT, GIT_RUN_CAP).context("Could not run git. Is it installed?")?;
    ensure!(!res.timed_out, "git {} timed out after {}s", args.join(" "), GIT_DIFF_TIMEOUT.as_secs());
    if !res.success() { bail!("git {} failed: {}", args.join(" "), res.stderr_text().trim()); }
    Ok(res.stdout)
}

fn git(cwd: &Path) -> Command { let mut c = git_cmd(cwd); c.stdin(Stdio::null()); c }
