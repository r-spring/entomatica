//! Non-destructive one-click importer from Entomatical (`.entomatical/tasks.json` and its
//! events/index logs) into Entomatica (`.entomatica/board.sqlite3`).
//!
//! Never modifies or deletes anything under `.entomatical/`. Idempotent via the
//! `imported.entomatical` fact on each imported task.
use crate::agy;
use crate::board::Board;
use crate::home;
use crate::search_index;
use crate::session;
use anyhow::{bail, Context, Result};
use rusqlite::{params, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const FACT_IMPORTED_ID: &str = "imported.entomatical";
const FACT_IMPORTED_META: &str = "imported.source";
const MAX_TIMELINE_STEPS: usize = 120;
const MAX_TURN_TEXT: usize = 16_000;
const MAX_FILES: usize = 50;

#[derive(Debug, Clone)]
pub struct Options {
    pub dry_run: bool,
    pub open_only: bool,
    pub adopt_worktrees: bool,
    pub limit: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dry_run: false,
            open_only: false,
            adopt_worktrees: true,
            limit: 4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Report {
    pub dry_run: bool,
    pub initialized: bool,
    pub total: usize,
    pub imported: usize,
    pub imported_open: usize,
    pub imported_done: usize,
    pub skipped_existing: usize,
    pub skipped_done: usize,
    pub skipped_running: usize,
    pub turns_imported: usize,
    pub worktrees_adopted: usize,
    pub dirty_files_copied: usize,
    pub running_titles: Vec<String>,
    pub warnings: Vec<String>,
}

struct TurnRecord {
    at: i64,
    prompt: String,
    reply: String,
    replied: Option<i64>,
}

struct History {
    turns: Vec<TurnRecord>,
    tools: BTreeMap<String, i64>,
    files: Vec<String>,
    timeline: Vec<Value>,
    last_line: String,
}

impl History {
    fn empty() -> Self {
        Self {
            turns: Vec::new(),
            tools: BTreeMap::new(),
            files: Vec::new(),
            timeline: Vec::new(),
            last_line: String::new(),
        }
    }

    fn record_file(&mut self, file: &str) {
        let trimmed = file.trim();
        if trimmed.is_empty() {
            return;
        }
        self.files.retain(|f| f != trimmed);
        self.files.insert(0, trimmed.to_owned());
        self.files.truncate(MAX_FILES);
    }

    fn record_step(&mut self, at: i64, text: String) {
        let clipped = clip(&text, 120);
        if clipped.is_empty() {
            return;
        }
        self.timeline.push(json!({ "at": at, "text": clipped }));
        if self.timeline.len() > MAX_TIMELINE_STEPS {
            let excess = self.timeline.len() - MAX_TIMELINE_STEPS;
            self.timeline.drain(0..excess);
        }
    }
}

pub fn run(project: &Path, opts: Options) -> Result<Report> {
    let legacy_dir = project.join(".entomatical");
    let tasks_path = legacy_dir.join("tasks.json");
    if !tasks_path.is_file() {
        bail!(
            "No Entomatical board found at {}",
            tasks_path.display()
        );
    }
    let raw = fs::read_to_string(&tasks_path)
        .with_context(|| format!("Could not read {}", tasks_path.display()))?;
    let parsed: Value = serde_json::from_str(&raw)
        .with_context(|| format!("Could not parse {}", tasks_path.display()))?;
    let mut items: Vec<(usize, Value)> = match parsed {
        Value::Array(list) => list.into_iter().enumerate().collect(),
        Value::Object(mut map) => match map.remove("tasks") {
            Some(Value::Array(list)) => list.into_iter().enumerate().collect(),
            _ => bail!("Unrecognized Entomatical tasks.json format"),
        },
        _ => bail!("Unrecognized Entomatical tasks.json format"),
    };
    // Sort chronologically so assigned integer IDs follow Entomatical history.
    items.sort_by_key(|(idx, task)| (parse_ts(task.get("createdAt")).unwrap_or(0), *idx));

    let board_exists = project.join(".entomatica").join("board.sqlite3").is_file();
    let mut report = Report {
        dry_run: opts.dry_run,
        total: items.len(),
        ..Report::default()
    };

    if opts.dry_run {
        let existing: HashSet<String> = if board_exists {
            let db = Board::open(project)?;
            existing_imported_ids(&db)?.into_keys().collect()
        } else {
            HashSet::new()
        };
        report.initialized = !board_exists;
        for (_, item) in &items {
            let hex = str_field(item, "id");
            if !hex.is_empty() && existing.contains(&hex) {
                report.skipped_existing += 1;
                continue;
            }
            let status = str_field(item, "status");
            match status.as_str() {
                "running" => {
                    report.skipped_running += 1;
                    report.running_titles.push(task_title(item, &hex));
                }
                "done" if opts.open_only => {
                    report.skipped_done += 1;
                }
                "done" => {
                    report.imported += 1;
                    report.imported_done += 1;
                }
                _ => {
                    report.imported += 1;
                    report.imported_open += 1;
                }
            }
        }
        return Ok(report);
    }

    if !board_exists {
        let limit = legacy_slot_limit(&legacy_dir).unwrap_or(opts.limit).max(1);
        Board::init(project, limit)?;
        let fresh = Board::open(project)?;
        home::trust(&fresh)?;
        report.initialized = true;
    }

    let mut db = Board::open(project)?;
    let mut id_map = existing_imported_ids(&db)?;
    let index_fallback = load_index_fallback(&legacy_dir);
    let now_ts = now_epoch();

    // Pending parent / dependency links to remap once all tasks have new IDs.
    let mut pending_links: Vec<(u32, Option<String>, Vec<String>)> = Vec::new();
    // Open worktree tasks to adopt after DB commit.
    let mut pending_worktrees: Vec<(u32, String, String, Option<String>)> = Vec::new();

    {
        let tx = db
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (_, item) in &items {
            let hex = str_field(item, "id");
            if !hex.is_empty() && id_map.contains_key(&hex) {
                report.skipped_existing += 1;
                continue;
            }
            let raw_status = str_field(item, "status");
            let state = match raw_status.as_str() {
                "running" => {
                    report.skipped_running += 1;
                    report.running_titles.push(task_title(item, &hex));
                    continue;
                }
                "done" if opts.open_only => {
                    report.skipped_done += 1;
                    continue;
                }
                "done" => "done",
                "review" | "needs-input" => "review",
                "failed" | "interrupted" => "failed",
                _ => "queued",
            };

            let title = task_title(item, &hex);
            let prompt = str_field(item, "prompt");
            let provider = map_provider(item);
            let model = first_non_empty(&[str_field(item, "model"), str_field(item, "sentModel")]);
            let effort = str_field(item, "effort");
            let account = map_account(item, &provider);
            let permission = str_field(item, "permission");
            let place = map_place(item);
            let session = map_session(item);
            let branch = str_field(item, "branch");
            let worktree = str_field(item, "worktree");
            let ran_in = str_field(item, "ranIn");
            let base_branch = str_field(item, "baseBranch");
            let merged = item.get("merged").and_then(Value::as_bool).unwrap_or(false);
            let isolated = !branch.is_empty() || !worktree.is_empty() || !ran_in.is_empty();

            let created = parse_ts(item.get("createdAt")).unwrap_or(now_ts);
            let updated = parse_ts(item.get("updatedAt"))
                .or_else(|| parse_ts(item.get("statusAt")))
                .unwrap_or(created);
            let began = first_run_start(item).or(if state == "queued" { None } else { Some(created) });
            let turned = parse_ts(item.get("statusAt")).or(Some(updated));

            let mut history = extract_history(&legacy_dir, &hex, &provider, &session, item, index_fallback.get(&hex));
            if history.turns.is_empty() && !prompt.trim().is_empty() {
                history.turns.push(TurnRecord {
                    at: created,
                    prompt: prompt.clone(),
                    reply: history.last_line.clone(),
                    replied: if history.last_line.is_empty() { None } else { Some(updated) },
                });
            }
            let line = if !history.last_line.is_empty() {
                first_line(&history.last_line, 200)
            } else {
                String::new()
            };
            // Mark attempt = 1 for tasks that already ran or have a branch to adopt so
            // session::checkout reuses entomatica/<id> on Resume instead of failing `-b`.
            let attempt: u32 = if state == "done" || state == "review" || !branch.is_empty() || !session.is_empty() {
                1
            } else {
                0
            };
            let exit_code: Option<i32> = if state == "done" || state == "review" { Some(0) } else { None };

            tx.execute(
                "INSERT INTO tasks (title, isolated, state, attempt, exit_code, updated, prompt,
                 provider, model, effort, account, permission, place, session, attention, line,
                 stopped, created, began, reports, flag, turned, needs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, '', ?15, 0, ?16, ?17, 0, '', ?18, '')",
                params![
                    title,
                    i32::from(isolated),
                    state,
                    attempt,
                    exit_code,
                    updated,
                    prompt,
                    provider,
                    model,
                    effort,
                    account,
                    permission,
                    place,
                    session,
                    line,
                    created,
                    began,
                    turned,
                ],
            )?;
            let new_id = u32::try_from(tx.last_insert_rowid())?;
            if !hex.is_empty() {
                id_map.insert(hex.clone(), new_id);
                set_fact_tx(&tx, new_id, FACT_IMPORTED_ID, &hex)?;
            }
            let meta = json!({
                "from": "entomatical",
                "id": hex,
                "branch": branch,
                "baseBranch": base_branch,
                "merged": merged,
            });
            set_fact_tx(&tx, new_id, FACT_IMPORTED_META, &meta.to_string())?;
            // A Claude card there can be told to start with Ultracode on (its F230).
            if provider == "claude" && item.get("ultracode").and_then(Value::as_bool) == Some(true) {
                set_fact_tx(&tx, new_id, "ultracode", "on")?;
            }

            if let Some(delivery) = item.get("delivery").filter(|v| v.is_object()) {
                set_fact_tx(&tx, new_id, "delivery", &delivery.to_string())?;
            }
            if !history.tools.is_empty() || !history.files.is_empty() || !history.turns.is_empty() {
                let mut tools_map = Map::new();
                for (k, v) in &history.tools {
                    tools_map.insert(k.clone(), json!(v));
                }
                let activity = json!({
                    "prompts": history.turns.len(),
                    "same": 0,
                    "last": "",
                    "tools": Value::Object(tools_map),
                    "files": history.files,
                });
                set_fact_tx(&tx, new_id, "activity", &activity.to_string())?;
            }
            if !history.timeline.is_empty() {
                set_fact_tx(&tx, new_id, "timeline", &Value::Array(history.timeline).to_string())?;
            }
            for turn in &history.turns {
                tx.execute(
                    "INSERT INTO turns (task, attempt, at, prompt, reply, replied) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        new_id,
                        attempt.max(1),
                        turn.at,
                        clip(&turn.prompt, MAX_TURN_TEXT),
                        clip(&turn.reply, MAX_TURN_TEXT),
                        turn.replied,
                    ],
                )?;
                report.turns_imported += 1;
            }
            tx.execute(
                "INSERT INTO events (task, at, kind, data) VALUES (?1, ?2, 'imported', ?3)",
                params![new_id, now_ts, format!("Imported from Entomatical ({hex})")],
            )?;
            if merged {
                tx.execute(
                    "INSERT INTO events (task, at, kind, data) VALUES (?1, ?2, 'merge', ?3)",
                    params![new_id, updated, format!("Merged in Entomatical ({branch})")],
                )?;
            }

            let parent_hex = non_empty(str_field(item, "parentId"));
            let deps_hex = string_array_field(item, "dependsOn")
                .into_iter()
                .chain(string_array_field(item, "needs"))
                .collect::<Vec<_>>();
            if parent_hex.is_some() || !deps_hex.is_empty() {
                pending_links.push((new_id, parent_hex, deps_hex));
            }

            if opts.adopt_worktrees && state != "done" && !branch.is_empty() {
                pending_worktrees.push((new_id, hex.clone(), branch, non_empty(worktree)));
            }

            report.imported += 1;
            if state == "done" {
                report.imported_done += 1;
            } else {
                report.imported_open += 1;
            }
        }

        // Pass 2: remap parentId and dependsOn/needs to new integer IDs.
        for (new_id, parent_hex, deps_hex) in pending_links {
            if let Some(p_hex) = parent_hex {
                if let Some(&parent_id) = id_map.get(&p_hex) {
                    if parent_id != new_id {
                        tx.execute("UPDATE tasks SET parent=?1 WHERE id=?2", params![parent_id, new_id])?;
                    }
                }
            }
            let mapped: Vec<String> = deps_hex
                .iter()
                .filter_map(|h| id_map.get(h).copied())
                .filter(|&dep| dep != new_id)
                .map(|dep| dep.to_string())
                .collect();
            if !mapped.is_empty() {
                tx.execute(
                    "UPDATE tasks SET needs=?1 WHERE id=?2",
                    params![mapped.join(","), new_id],
                )?;
            }
        }
        tx.commit()?;
    }

    // Adopt branches (and copy uncommitted files if dirty) for open worktree tasks.
    for (new_id, hex, old_branch, old_wt) in pending_worktrees {
        match adopt_worktree(project, new_id, &hex, &old_branch, old_wt.as_deref()) {
            Ok((adopted, copied)) => {
                if adopted {
                    report.worktrees_adopted += 1;
                }
                report.dirty_files_copied += copied;
            }
            Err(err) => {
                report.warnings.push(format!("Task #{new_id} ({hex}): {err:#}"));
            }
        }
    }

    // Index all imported Done cards into search_index so Search Tasks and reference ID work immediately.
    if let Ok(backend) = search_index::ensure_schema(db.conn()) {
        if let Err(err) = search_index::sync_from_board_tables(db.conn(), now_ts, backend) {
            report.warnings.push(format!("Search index sync: {err:#}"));
        }
    }

    Ok(report)
}

fn existing_imported_ids(db: &Board) -> Result<HashMap<String, u32>> {
    let mut stmt = db
        .conn()
        .prepare("SELECT value, task FROM facts WHERE key=?1")?;
    let rows = stmt.query_map([FACT_IMPORTED_ID], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (hex, id) = row?;
        out.insert(hex, id);
    }
    Ok(out)
}

fn set_fact_tx(tx: &rusqlite::Transaction, task: u32, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO facts(task, key, value) VALUES (?1, ?2, ?3)",
        params![task, key, value],
    )?;
    Ok(())
}

fn legacy_slot_limit(legacy_dir: &Path) -> Option<u32> {
    let raw = fs::read_to_string(legacy_dir.join("settings.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    v.get("maxConcurrent")
        .or_else(|| v.get("limit"))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0 && n <= 100)
}

fn load_index_fallback(legacy_dir: &Path) -> HashMap<String, Value> {
    let mut out = HashMap::new();
    for name in ["backfill.jsonl", "cards.jsonl"] {
        let path = legacy_dir.join("index").join(name);
        let Ok(file) = File::open(path) else { continue };
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(id) = v.get("id").and_then(Value::as_str) {
                out.insert(id.to_owned(), v);
            }
        }
    }
    out
}

fn extract_history(
    legacy_dir: &Path,
    hex: &str,
    provider: &str,
    session: &str,
    item: &Value,
    indexed: Option<&Value>,
) -> History {
    let mut history = History::empty();
    // 1. Per-card hook event log (.entomatical/events/<hex>.jsonl)
    if !hex.is_empty() {
        let events_path = legacy_dir.join("events").join(format!("{hex}.jsonl"));
        if let Ok(file) = File::open(events_path) {
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                let Ok(ev) = serde_json::from_str::<Value>(&line) else { continue };
                let at = ev
                    .get("t")
                    .and_then(Value::as_i64)
                    .map(|ms| if ms > 10_000_000_000 { ms / 1000 } else { ms })
                    .unwrap_or_else(now_epoch);
                let name = ev.get("hook_event_name").and_then(Value::as_str).unwrap_or_default();
                match name {
                    "UserPromptSubmit" => {
                        let prompt = ev.get("prompt").and_then(Value::as_str).unwrap_or_default().trim();
                        if !prompt.is_empty() {
                            history.turns.push(TurnRecord {
                                at,
                                prompt: prompt.to_owned(),
                                reply: String::new(),
                                replied: None,
                            });
                            history.record_step(at, format!("Prompt: {}", first_line(prompt, 80)));
                        }
                    }
                    "PostToolUse" | "PostToolUseFailure" => {
                        let tool = ev.get("tool_name").and_then(Value::as_str).unwrap_or_default();
                        if !tool.is_empty() {
                            *history.tools.entry(tool.to_owned()).or_insert(0) += 1;
                            if let Some(fp) = ev
                                .get("tool_input")
                                .and_then(|i| i.get("file_path").or_else(|| i.get("path")))
                                .and_then(Value::as_str)
                            {
                                history.record_file(fp);
                            }
                            history.record_step(at, tool.to_owned());
                        }
                    }
                    "Stop" => {
                        let reply = ev
                            .get("last_assistant_message")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .trim();
                        if !reply.is_empty() {
                            history.last_line = reply.to_owned();
                            if let Some(open) = history.turns.iter_mut().rev().find(|t| t.replied.is_none()) {
                                open.reply = reply.to_owned();
                                open.replied = Some(at);
                            } else {
                                history.turns.push(TurnRecord {
                                    at,
                                    prompt: String::new(),
                                    reply: reply.to_owned(),
                                    replied: Some(at),
                                });
                            }
                            history.record_step(at, format!("Reply: {}", first_line(reply, 80)));
                        }
                    }
                    "StopFailure" => {
                        let err = ev.get("error").and_then(Value::as_str).unwrap_or_default().trim();
                        if !err.is_empty() {
                            history.record_step(at, format!("Error: {}", first_line(err, 80)));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 2. Antigravity transcript.jsonl when no hook events were recorded.
    if history.turns.is_empty() && provider == "antigravity" && !session.is_empty() {
        for root in [agy::panel_store(), agy::store()].into_iter().flatten() {
            let Some(first) = agy::read(&root, session, 0, None) else { continue };
            // Second read with same `seen` settles any trailing PLANNER_RESPONSE.
            let second = agy::read(&root, session, first.position, Some(first.seen));
            let base_ts = parse_ts(item.get("createdAt")).unwrap_or_else(now_epoch);
            let mut events = first.events;
            if let Some(more) = second {
                events.extend(more.events);
            }
            for ev in events {
                match ev {
                    agy::Event::Prompt(p) => {
                        let trimmed = p.trim();
                        if !trimmed.is_empty() {
                            history.turns.push(TurnRecord {
                                at: base_ts,
                                prompt: trimmed.to_owned(),
                                reply: String::new(),
                                replied: None,
                            });
                        }
                    }
                    agy::Event::Tool { name, input } => {
                        *history.tools.entry(name.clone()).or_insert(0) += 1;
                        if let Some(fp) = input.get("file_path").and_then(Value::as_str) {
                            history.record_file(fp);
                        }
                    }
                    agy::Event::Ended(reply) => {
                        let trimmed = reply.trim();
                        if !trimmed.is_empty() {
                            history.last_line = trimmed.to_owned();
                            if let Some(open) = history.turns.iter_mut().rev().find(|t| t.replied.is_none()) {
                                open.reply = trimmed.to_owned();
                                open.replied = Some(parse_ts(item.get("updatedAt")).unwrap_or(base_ts));
                            } else {
                                history.turns.push(TurnRecord {
                                    at: base_ts,
                                    prompt: String::new(),
                                    reply: trimmed.to_owned(),
                                    replied: Some(parse_ts(item.get("updatedAt")).unwrap_or(base_ts)),
                                });
                            }
                        }
                    }
                    agy::Event::Error(e) => {
                        history.record_step(base_ts, format!("Error: {}", first_line(&e, 80)));
                    }
                    agy::Event::Waiting(_) => {}
                }
            }
            if !history.turns.is_empty() {
                break;
            }
        }
    }

    // 3. Indexed summary fallback (.entomatical/index/cards.jsonl or backfill.jsonl).
    if history.turns.is_empty() {
        if let Some(doc) = indexed {
            let prompt = str_field(doc, "prompt");
            let reply = first_non_empty(&[
                str_field(doc, "reply"),
                str_field(doc, "lastReply"),
                str_field(doc, "summary"),
                str_field(doc, "outcome"),
            ]);
            if !reply.is_empty() {
                history.last_line = reply.clone();
            }
            if !prompt.is_empty() || !reply.is_empty() {
                let at = parse_ts(item.get("createdAt")).unwrap_or_else(now_epoch);
                history.turns.push(TurnRecord {
                    at,
                    prompt,
                    reply,
                    replied: parse_ts(item.get("updatedAt")).or(Some(at)),
                });
            }
        }
    }
    history
}

fn adopt_worktree(
    project: &Path,
    new_id: u32,
    hex: &str,
    old_branch: &str,
    old_wt: Option<&str>,
) -> Result<(bool, usize)> {
    // Check if old_branch exists in git.
    let verify = Command::new("git")
        .current_dir(project)
        .args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{old_branch}")])
        .output()?;
    if !verify.status.success() {
        return Ok((false, 0));
    }
    let new_branch = format!("entomatica/{new_id}");
    let exists = Command::new("git")
        .current_dir(project)
        .args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{new_branch}")])
        .output()?
        .status
        .success();
    if !exists {
        let created = Command::new("git")
            .current_dir(project)
            .args(["branch", &new_branch, old_branch])
            .output()?;
        if !created.status.success() {
            bail!(
                "git branch {new_branch} {old_branch} failed: {}",
                String::from_utf8_lossy(&created.stderr).trim()
            );
        }
    }

    // If the old worktree has uncommitted changes, materialize `.entomatica/worktrees/<new_id>`
    // and copy the modified/untracked files without touching `.entomatical/wt/<hex>`.
    let mut copied = 0usize;
    let wt_path = old_wt
        .map(PathBuf::from)
        .unwrap_or_else(|| project.join(".entomatical").join("wt").join(hex));
    if wt_path.is_dir() {
        let status = Command::new("git")
            .current_dir(&wt_path)
            .args(["status", "--porcelain", "-z"])
            .output()?;
        if status.status.success() && !status.stdout.is_empty() {
            let new_wt = session::folder(project, new_id);
            if !new_wt.exists() {
                if let Some(parent) = new_wt.parent() {
                    fs::create_dir_all(parent)?;
                }
                let rel = format!(".entomatica/worktrees/{new_id}");
                let added = Command::new("git")
                    .current_dir(project)
                    .args(["worktree", "add", "--", &rel, &new_branch])
                    .output()?;
                if !added.status.success() {
                    bail!(
                        "git worktree add {rel} failed: {}",
                        String::from_utf8_lossy(&added.stderr).trim()
                    );
                }
            }
            for entry in status.stdout.split(|&b| b == 0) {
                if entry.len() < 4 {
                    continue;
                }
                let xy = &entry[0..2];
                // Skip deleted files (D in worktree); copy added/modified/untracked files.
                if xy[1] == b'D' {
                    continue;
                }
                let rel_str = String::from_utf8_lossy(&entry[3..]);
                let rel_path = Path::new(rel_str.as_ref());
                if rel_path.is_absolute()
                    || rel_path
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    continue;
                }
                let src = wt_path.join(rel_path);
                if src.is_file() {
                    let dst = new_wt.join(rel_path);
                    if let Some(parent) = dst.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::copy(&src, &dst)?;
                    copied += 1;
                }
            }
        }
    }
    Ok((true, copied))
}

fn map_provider(item: &Value) -> String {
    let raw = str_field(item, "provider").to_ascii_lowercase();
    if !raw.is_empty() {
        return raw;
    }
    // Entomatical omitted `provider` on Claude cards.
    "claude".to_owned()
}

fn map_place(item: &Value) -> String {
    let raw = str_field(item, "launchIn").to_ascii_lowercase();
    match raw.as_str() {
        "panel" | "terminal" | "held" => raw,
        _ => {
            if item.get("panel").and_then(Value::as_bool) == Some(true)
                || item.get("providerPanel").is_some_and(Value::is_object)
            {
                "panel".to_owned()
            } else {
                "terminal".to_owned()
            }
        }
    }
}

fn map_session(item: &Value) -> String {
    if let Some(conv) = item
        .get("providerPanel")
        .and_then(|p| p.get("conversation"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return conv.to_owned();
    }
    str_field(item, "sessionId")
}

fn map_account(item: &Value, provider: &str) -> String {
    if provider == "antigravity" {
        return String::new();
    }
    let raw = str_field(item, "account");
    if raw.is_empty() || raw.contains('·') {
        return String::new();
    }
    raw
}

fn task_title(item: &Value, hex: &str) -> String {
    let title = str_field(item, "title");
    if !title.is_empty() {
        return title;
    }
    let prompt = str_field(item, "prompt");
    let first = first_line(&prompt, 120);
    if !first.is_empty() {
        return first;
    }
    format!("Imported task {hex}")
}

fn str_field(item: &Value, key: &str) -> String {
    item.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

fn non_empty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

fn first_non_empty(list: &[String]) -> String {
    list.iter()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_default()
}

fn string_array_field(item: &Value, key: &str) -> Vec<String> {
    item.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn first_run_start(item: &Value) -> Option<i64> {
    item.get("usageRuns")
        .and_then(Value::as_array)
        .and_then(|runs| runs.first())
        .and_then(|run| parse_ts(run.get("startedAt").or_else(|| run.get("at"))))
}

fn parse_ts(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::String(s) => crate::usage::seconds(s).and_then(|u| i64::try_from(u).ok()),
        Value::Number(n) => n.as_i64().map(|t| if t > 10_000_000_000 { t / 1000 } else { t }),
        _ => None,
    }
}

fn first_line(text: &str, max_chars: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    clip(line, max_chars)
}

fn clip(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn imports_done_and_open_cards_with_history_and_is_idempotent() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home_dir = tempdir().unwrap();
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        std::env::set_var("ENTOMATICA_HOME", home_dir.path());

        let legacy = root.join(".entomatical");
        fs::create_dir_all(legacy.join("events")).unwrap();
        fs::write(
            legacy.join("tasks.json"),
            serde_json::to_string(&json!([
                {
                    "id": "aa1111",
                    "title": "Done card with history",
                    "prompt": "Fix the parser",
                    "provider": "claude",
                    "model": "fable",
                    "ultracode": true,
                    "launchIn": "panel",
                    "status": "done",
                    "createdAt": "2026-12-20T10:00:00Z",
                    "updatedAt": "2026-12-20T10:30:00Z",
                    "merged": true,
                    "branch": "task/aa1111",
                    "sessionId": "sess-1"
                },
                {
                    "id": "bb2222",
                    "title": "Open review card",
                    "prompt": "Follow up on parser",
                    "provider": "antigravity",
                    "launchIn": "panel",
                    "status": "review",
                    "parentId": "aa1111",
                    "createdAt": "2026-12-21T10:00:00Z",
                    "updatedAt": "2026-12-21T11:00:00Z",
                    "providerPanel": { "conversation": "conv-2" }
                },
                {
                    "id": "cc3333",
                    "title": "Live running card",
                    "prompt": "Still going",
                    "status": "running",
                    "createdAt": "2026-12-22T10:00:00Z"
                }
            ]))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            legacy.join("events").join("aa1111.jsonl"),
            [
                json!({ "t": 1797760800000i64, "hook_event_name": "UserPromptSubmit", "prompt": "Fix the parser" }),
                json!({ "t": 1797760860000i64, "hook_event_name": "PostToolUse", "tool_name": "edit_file", "tool_input": { "file_path": "src/parser.rs" } }),
                json!({ "t": 1797760900000i64, "hook_event_name": "Stop", "last_assistant_message": "Fixed parser edge case." }),
            ]
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n")
                + "\n",
        )
        .unwrap();

        // Dry run creates nothing.
        let preview = run(
            &root,
            Options {
                dry_run: true,
                adopt_worktrees: false,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(preview.initialized);
        assert_eq!(preview.imported, 2);
        assert_eq!(preview.imported_done, 1);
        assert_eq!(preview.imported_open, 1);
        assert_eq!(preview.skipped_running, 1);
        assert!(!root.join(".entomatica").exists());

        // Real import preserves history, remaps parentId, and indexes done card.
        let res = run(
            &root,
            Options {
                dry_run: false,
                adopt_worktrees: false,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(res.initialized);
        assert_eq!(res.imported, 2);
        assert_eq!(res.turns_imported, 2);
        assert_eq!(res.skipped_running, 1);

        let mut db = Board::open(&root).unwrap();
        let t1 = db.task(1).unwrap();
        assert_eq!(t1.title, "Done card with history");
        assert_eq!(t1.state, "done");
        assert_eq!(t1.line, "Fixed parser edge case.");
        assert_eq!(t1.session, "sess-1");
        assert_eq!(t1.ultracode, "on");

        let t2 = db.task(2).unwrap();
        assert_eq!(t2.title, "Open review card");
        assert_eq!(t2.state, "review");
        assert_eq!(t2.parent, Some(1));
        assert_eq!(t2.session, "conv-2");

        // Search index finds the imported Done card.
        let backend = search_index::ensure_schema(db.conn()).unwrap();
        let hits = search_index::search(
            db.conn(),
            "parser edge case",
            &search_index::SearchOptions::default(),
            backend,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].task_id, 1);

        // Re-running is idempotent.
        let again = run(
            &root,
            Options {
                dry_run: false,
                adopt_worktrees: false,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(again.imported, 0);
        assert_eq!(again.skipped_existing, 2);
        assert_eq!(again.skipped_running, 1);

        match prev_home {
            Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
            None => std::env::remove_var("ENTOMATICA_HOME"),
        }
    }
}
