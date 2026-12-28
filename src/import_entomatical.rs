//! Non-destructive one-click importer from Entomatical (`.entomatical/tasks.json` and its
//! events/index logs) into Entomatica (`.entomatica/board.sqlite3`).
//!
//! Never modifies or deletes anything under `.entomatical/`. Idempotent via the
//! `imported.entomatical` fact on each imported task.
use crate::board::{background::plain_id, Board, PLACES};
use crate::provider::{PERMISSIONS, PROVIDERS};
use crate::util::{
    fsx,
    path::{is_symlink_or_reparse, is_unc_path, norm_key, path_inside},
    proc::{git_cmd, git_ok},
    text::{clip_chars, first_line as util_first_line, json_str, json_str_any},
    time::now_i64,
};
use crate::{agy, search_index, session};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};

const FACT_IMPORTED_ID: &str = "imported.entomatical";
const FACT_IMPORTED_META: &str = "imported.source";
const MAX_TIMELINE_STEPS: usize = 120;
const MAX_TURN_TEXT: usize = 16_000;
const MAX_FILES: usize = 50;
const MAX_LEGACY_JSON_BYTES: usize = 64 << 20;

#[derive(Debug, Clone)]
pub struct Options { pub dry_run: bool, pub open_only: bool, pub adopt_worktrees: bool, pub limit: u32, pub allow_bypass: bool }
impl Default for Options { fn default() -> Self { Self { dry_run: false, open_only: false, adopt_worktrees: true, limit: 4, allow_bypass: false } } }

#[derive(Debug, Clone, Serialize, Default)]
pub struct Report {
    pub dry_run: bool, pub initialized: bool, pub total: usize, pub imported: usize,
    pub imported_open: usize, pub imported_done: usize, pub skipped_existing: usize,
    pub skipped_done: usize, pub skipped_running: usize, pub turns_imported: usize,
    pub worktrees_adopted: usize, pub dirty_files_copied: usize,
    pub running_titles: Vec<String>, pub warnings: Vec<String>,
}

struct TurnRecord { at: i64, prompt: String, reply: String, replied: Option<i64> }
#[derive(Default)]
struct History { turns: Vec<TurnRecord>, tools: BTreeMap<String, i64>, files: Vec<String>, timeline: Vec<Value>, last_line: String }

impl History {
    fn record_file(&mut self, file: &str) {
        let t = file.trim();
        if t.is_empty() { return; }
        self.files.retain(|f| f != t);
        self.files.insert(0, t.to_owned());
        self.files.truncate(MAX_FILES);
    }
    fn record_step(&mut self, at: i64, text: String) {
        let c = clip_chars(&text, 120);
        if c.is_empty() { return; }
        self.timeline.push(json!({ "at": at, "text": c }));
        if self.timeline.len() > MAX_TIMELINE_STEPS { self.timeline.drain(0..self.timeline.len() - MAX_TIMELINE_STEPS); }
    }
    fn record_reply(&mut self, at: i64, replied: i64, text: &str) {
        let t = text.trim();
        if t.is_empty() { return; }
        self.last_line = t.to_owned();
        if let Some(open) = self.turns.iter_mut().rev().find(|x| x.replied.is_none()) {
            (open.reply, open.replied) = (t.to_owned(), Some(replied));
        } else {
            self.turns.push(TurnRecord { at, prompt: String::new(), reply: t.to_owned(), replied: Some(replied) });
        }
    }
}

fn classify_item(item: &Value, hex: &str, already: bool, open_only: bool, report: &mut Report) -> Option<&'static str> {
    if !hex.is_empty() && already { report.skipped_existing += 1; return None; }
    match json_str(item, "status").unwrap_or("") {
        "running" => { report.skipped_running += 1; report.running_titles.push(task_title(item, hex)); None }
        "done" if open_only => { report.skipped_done += 1; None }
        "done" => Some("done"),
        "review" | "needs-input" => Some("review"),
        "failed" | "interrupted" => Some("failed"),
        _ => Some("queued"),
    }
}

fn count_imported(report: &mut Report, state: &str) {
    report.imported += 1;
    if state == "done" { report.imported_done += 1; } else { report.imported_open += 1; }
}

fn clean_inline(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned()
}

pub fn run(project: &Path, opts: Options) -> Result<Report> {
    let legacy_dir = project.join(".entomatical");
    ensure!(!is_symlink_or_reparse(&legacy_dir), "Refusing to read symlinked .entomatical directory");
    let tasks_path = legacy_dir.join("tasks.json");
    ensure!(!is_symlink_or_reparse(&tasks_path), "Refusing to read symlinked {}", tasks_path.display());
    if !tasks_path.is_file() { bail!("No Entomatical board found at {}", tasks_path.display()); }
    let raw_bytes = fsx::read_capped(&tasks_path, MAX_LEGACY_JSON_BYTES).with_context(|| format!("Could not read {}", tasks_path.display()))?;
    let parsed: Value = serde_json::from_slice(&raw_bytes)
        .with_context(|| format!("Could not parse {}", tasks_path.display()))?;
    let mut items: Vec<(usize, Value)> = match parsed {
        Value::Array(list) => list.into_iter().enumerate().collect(),
        Value::Object(mut m) => match m.remove("tasks") { Some(Value::Array(l)) => l.into_iter().enumerate().collect(), _ => bail!("Unrecognized Entomatical tasks.json format") },
        _ => bail!("Unrecognized Entomatical tasks.json format"),
    };
    items.sort_by_key(|(idx, t)| (parse_ts(t.get("createdAt")).unwrap_or(0), *idx));

    let board_exists = project.join(".entomatica").join("board.sqlite3").is_file();
    let mut report = Report { dry_run: opts.dry_run, total: items.len(), ..Report::default() };
    if opts.dry_run {
        let existing: HashSet<String> = if board_exists { existing_imported_ids(&Board::open(project)?)?.into_keys().collect() } else { HashSet::new() };
        report.initialized = !board_exists;
        for (_, item) in &items {
            let hex = json_str(item, "id").unwrap_or("");
            if !hex.is_empty() && !plain_id(hex) {
                report.warnings.push(format!("Skipped invalid legacy task id {hex:?}"));
                continue;
            }
            if let Some(st) = classify_item(item, hex, existing.contains(hex), opts.open_only, &mut report) { count_imported(&mut report, st); }
        }
        return Ok(report);
    }

    if !board_exists {
        Board::init(project, legacy_slot_limit(&legacy_dir).unwrap_or(opts.limit).max(1))?;
        // Never auto-trust an imported board: the user must inspect it and run `entomatica trust`.
        report.initialized = true;
    }

    let mut db = Board::open(project)?;
    let (mut id_map, index_fallback, now_ts) = (existing_imported_ids(&db)?, load_index_fallback(&legacy_dir), now_i64());
    let (mut pending_links, mut pending_worktrees) = (Vec::new(), Vec::new());

    {
        let tx = db.conn_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (_, item) in &items {
            let raw_hex = json_str(item, "id").unwrap_or("");
            if !raw_hex.is_empty() && !plain_id(raw_hex) {
                report.warnings.push(format!("Skipped task with invalid legacy id {raw_hex:?}"));
                continue;
            }
            let hex = raw_hex;
            let Some(state) = classify_item(item, hex, id_map.contains_key(hex), opts.open_only, &mut report) else { continue };
            let title = clean_inline(&task_title(item, hex));
            let title = if title.is_empty() { format!("Imported task {hex}") } else { title };
            let prompt = json_str(item, "prompt").unwrap_or("");
            let raw_provider = map_provider(item);
            let provider = if PROVIDERS.contains(&raw_provider.as_str()) {
                raw_provider
            } else {
                report.warnings.push(format!("Imported task {hex}: unknown provider {raw_provider:?} mapped to claude"));
                "claude".to_owned()
            };
            let model = clean_inline(json_str_any(item, &["model", "sentModel"]).unwrap_or(""));
            let effort = clean_inline(json_str(item, "effort").unwrap_or(""));
            let account = clean_inline(map_account(item, &provider));
            let raw_perm = clean_inline(json_str(item, "permission").unwrap_or(""));
            let mut downgraded_bypass = false;
            let permission = if raw_perm.is_empty() {
                String::new()
            } else if raw_perm == "bypass" && !opts.allow_bypass {
                downgraded_bypass = true;
                "ask".to_owned()
            } else if PERMISSIONS.contains(&raw_perm.as_str()) {
                raw_perm
            } else {
                report.warnings.push(format!("Imported task {hex}: unknown permission {raw_perm:?} cleared"));
                String::new()
            };
            let raw_place = map_place(item);
            let place = if PLACES.contains(&raw_place.as_str()) { raw_place } else { "terminal".to_owned() };
            let session = clean_inline(map_session(item));
            let branch = clean_inline(json_str(item, "branch").unwrap_or(""));
            let worktree = json_str(item, "worktree");
            let merged = item.get("merged").and_then(Value::as_bool).unwrap_or(false);
            let isolated = !branch.is_empty() || worktree.is_some() || json_str(item, "ranIn").is_some();
            let created = parse_ts(item.get("createdAt")).unwrap_or(now_ts);
            let updated = parse_ts(item.get("updatedAt")).or_else(|| parse_ts(item.get("statusAt"))).unwrap_or(created);
            let (began, turned) = (first_run_start(item).or((state != "queued").then_some(created)), parse_ts(item.get("statusAt")).or(Some(updated)));

            let mut history = extract_history(&legacy_dir, hex, &provider, &session, item, index_fallback.get(hex));
            if history.turns.is_empty() && !prompt.is_empty() {
                history.turns.push(TurnRecord { at: created, prompt: prompt.to_owned(), reply: history.last_line.clone(), replied: (!history.last_line.is_empty()).then_some(updated) });
            }
            let line = if history.last_line.is_empty() { String::new() } else { clip_chars(util_first_line(&history.last_line), 200) };
            let attempt = u32::from(state == "done" || state == "review" || !branch.is_empty() || !session.is_empty());
            let exit_code = matches!(state, "done" | "review").then_some(0i32);

            tx.execute(
                "INSERT INTO tasks (title, isolated, state, attempt, exit_code, updated, prompt,
                 provider, model, effort, account, permission, place, session, attention, line,
                 stopped, created, began, reports, flag, turned, needs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, '', ?15, 0, ?16, ?17, 0, '', ?18, '')",
                params![title, i32::from(isolated), state, attempt, exit_code, updated, prompt, provider, model, effort, account, permission, place, session, line, created, began, turned],
            )?;
            let new_id = u32::try_from(tx.last_insert_rowid())?;
            if downgraded_bypass {
                report.warnings.push(format!("Task #{new_id} ({hex}): downgraded imported permission 'bypass' to 'ask' (pass --allow-bypass to keep bypass)"));
            }
            if !hex.is_empty() { id_map.insert(hex.to_owned(), new_id); set_fact_tx(&tx, new_id, FACT_IMPORTED_ID, hex)?; }
            set_fact_tx(&tx, new_id, FACT_IMPORTED_META, &json!({ "from": "entomatical", "id": hex, "branch": &branch, "baseBranch": json_str(item, "baseBranch").unwrap_or(""), "merged": merged }).to_string())?;
            if provider == "claude" && item.get("ultracode").and_then(Value::as_bool) == Some(true) { set_fact_tx(&tx, new_id, "ultracode", "on")?; }
            if let Some(d) = item.get("delivery").filter(|v| v.is_object()) { set_fact_tx(&tx, new_id, "delivery", &d.to_string())?; }
            if !history.tools.is_empty() || !history.files.is_empty() || !history.turns.is_empty() {
                let tools: Map<String, Value> = history.tools.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
                set_fact_tx(&tx, new_id, "activity", &json!({ "prompts": history.turns.len(), "same": 0, "last": "", "tools": tools, "files": history.files }).to_string())?;
            }
            if !history.timeline.is_empty() { set_fact_tx(&tx, new_id, "timeline", &Value::Array(history.timeline).to_string())?; }
            for turn in &history.turns {
                tx.execute("INSERT INTO turns (task, attempt, at, prompt, reply, replied) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![new_id, attempt.max(1), turn.at, clip_chars(&turn.prompt, MAX_TURN_TEXT), clip_chars(&turn.reply, MAX_TURN_TEXT), turn.replied])?;
                report.turns_imported += 1;
            }
            tx.execute("INSERT INTO events (task, at, kind, data) VALUES (?1, ?2, 'imported', ?3)", params![new_id, now_ts, format!("Imported from Entomatical ({hex})")])?;
            if merged { tx.execute("INSERT INTO events (task, at, kind, data) VALUES (?1, ?2, 'merge', ?3)", params![new_id, updated, format!("Merged in Entomatical ({branch})")])?; }
            let parent_hex = json_str(item, "parentId").map(str::to_owned);
            let deps_hex: Vec<String> = string_array_field(item, "dependsOn").into_iter().chain(string_array_field(item, "needs")).collect();
            if parent_hex.is_some() || !deps_hex.is_empty() { pending_links.push((new_id, parent_hex, deps_hex)); }
            if opts.adopt_worktrees && state != "done" && !branch.is_empty() { pending_worktrees.push((new_id, hex.to_owned(), branch, worktree.map(str::to_owned))); }
            count_imported(&mut report, state);
        }
        for (new_id, parent_hex, deps_hex) in pending_links {
            if let Some(&pid) = parent_hex.as_ref().and_then(|h| id_map.get(h)).filter(|&&p| p != new_id) { tx.execute("UPDATE tasks SET parent=?1 WHERE id=?2", params![pid, new_id])?; }
            let mapped: Vec<String> = deps_hex.iter().filter_map(|h| id_map.get(h).copied()).filter(|&d| d != new_id).map(|d| d.to_string()).collect();
            if !mapped.is_empty() { tx.execute("UPDATE tasks SET needs=?1 WHERE id=?2", params![mapped.join(","), new_id])?; }
        }
        tx.commit()?;
    }

    for (new_id, hex, old_branch, old_wt) in pending_worktrees {
        match adopt_worktree(project, new_id, &hex, &old_branch, old_wt.as_deref()) {
            Ok((adopted, copied)) => { report.worktrees_adopted += usize::from(adopted); report.dirty_files_copied += copied; }
            Err(err) => report.warnings.push(format!("Task #{new_id} ({hex}): {err:#}")),
        }
    }
    if let Ok(backend) = search_index::ensure_schema(db.conn()) {
        if let Err(err) = search_index::sync_from_board_tables(db.conn(), now_ts, backend) { report.warnings.push(format!("Search index sync: {err:#}")); }
    }
    Ok(report)
}

fn existing_imported_ids(db: &Board) -> Result<HashMap<String, u32>> {
    let mut stmt = db.conn().prepare("SELECT value, task FROM facts WHERE key=?1")?;
    let rows = stmt.query_map([FACT_IMPORTED_ID], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?;
    rows.collect::<rusqlite::Result<HashMap<_, _>>>().map_err(Into::into)
}

fn set_fact_tx(tx: &rusqlite::Transaction, task: u32, key: &str, value: &str) -> Result<()> {
    tx.execute("INSERT OR REPLACE INTO facts(task, key, value) VALUES (?1, ?2, ?3)", params![task, key, value])?;
    Ok(())
}

fn legacy_slot_limit(legacy_dir: &Path) -> Option<u32> {
    let p = legacy_dir.join("settings.json");
    if is_symlink_or_reparse(&p) { return None; }
    let v: Value = serde_json::from_slice(&fsx::read_capped(&p, 1 << 20).ok()?).ok()?;
    v.get("maxConcurrent").or_else(|| v.get("limit")).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).filter(|&n| (1..=100).contains(&n))
}

/// A file's lines. One that is damaged is not the end of them.
fn lines_of(file: File) -> impl Iterator<Item = String> {
    BufReader::new(file).split(b'\n').map_while(Result::ok).map(|l| String::from_utf8_lossy(&l).into_owned())
}

fn load_index_fallback(legacy_dir: &Path) -> HashMap<String, Value> {
    let mut out = HashMap::new();
    let idx_dir = legacy_dir.join("index");
    if is_symlink_or_reparse(&idx_dir) { return out; }
    for name in ["backfill.jsonl", "cards.jsonl"] {
        let p = idx_dir.join(name);
        if is_symlink_or_reparse(&p) { continue; }
        let Ok(file) = File::open(&p) else { continue };
        for line in lines_of(file) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) { if let Some(id) = v.get("id").and_then(Value::as_str) { out.insert(id.to_owned(), v); } }
        }
    }
    out
}

fn extract_history(legacy_dir: &Path, hex: &str, provider: &str, session: &str, item: &Value, indexed: Option<&Value>) -> History {
    let mut history = History::default();
    let events_dir = legacy_dir.join("events");
    if plain_id(hex) && !is_symlink_or_reparse(&events_dir) {
        let ev_path = events_dir.join(format!("{hex}.jsonl"));
        if !is_symlink_or_reparse(&ev_path) {
            if let Ok(file) = File::open(&ev_path) {
                for line in lines_of(file) {
                    let Ok(ev) = serde_json::from_str::<Value>(&line) else { continue };
                    let at = ev.get("t").and_then(Value::as_i64).map(|ms| if ms > 10_000_000_000 { ms / 1000 } else { ms }).unwrap_or_else(now_i64);
                    match ev.get("hook_event_name").and_then(Value::as_str).unwrap_or_default() {
                        "UserPromptSubmit" => if let Some(p) = json_str(&ev, "prompt") {
                            history.turns.push(TurnRecord { at, prompt: p.to_owned(), reply: String::new(), replied: None });
                            history.record_step(at, format!("Prompt: {}", clip_chars(util_first_line(p), 80)));
                        },
                        "PostToolUse" | "PostToolUseFailure" => if let Some(tool) = ev.get("tool_name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            *history.tools.entry(tool.to_owned()).or_insert(0) += 1;
                            if let Some(fp) = ev.get("tool_input").and_then(|i| json_str_any(i, &["file_path", "path"])) { history.record_file(fp); }
                            history.record_step(at, tool.to_owned());
                        },
                        "Stop" => if let Some(reply) = json_str(&ev, "last_assistant_message") {
                            history.record_reply(at, at, reply);
                            history.record_step(at, format!("Reply: {}", clip_chars(util_first_line(reply), 80)));
                        },
                        "StopFailure" => if let Some(err) = json_str(&ev, "error") { history.record_step(at, format!("Error: {}", clip_chars(util_first_line(err), 80))); },
                        _ => {}
                    }
                }
            }
        }
    }
    if history.turns.is_empty() && provider == "antigravity" && !session.is_empty() {
        for root in [agy::panel_store(), agy::store()].into_iter().flatten() {
            let Some(first) = agy::read(&root, session, 0, None) else { continue };
            let second = agy::read(&root, session, first.position, Some(first.seen));
            let base_ts = parse_ts(item.get("createdAt")).unwrap_or_else(now_i64);
            let updated_ts = parse_ts(item.get("updatedAt")).unwrap_or(base_ts);
            for ev in first.events.into_iter().chain(second.into_iter().flat_map(|s| s.events)) {
                match ev {
                    agy::Event::Prompt(p) if !p.trim().is_empty() => history.turns.push(TurnRecord { at: base_ts, prompt: p.trim().to_owned(), reply: String::new(), replied: None }),
                    agy::Event::Tool { name, input } => {
                        *history.tools.entry(name).or_insert(0) += 1;
                        if let Some(fp) = input.get("file_path").and_then(Value::as_str) { history.record_file(fp); }
                    }
                    agy::Event::Ended(reply) => history.record_reply(base_ts, updated_ts, &reply),
                    agy::Event::Error(e) => history.record_step(base_ts, format!("Error: {}", clip_chars(util_first_line(&e), 80))),
                    agy::Event::Prompt(_) | agy::Event::Waiting(_) => {}
                }
            }
            if !history.turns.is_empty() { break; }
        }
    }
    if history.turns.is_empty() {
        if let Some(doc) = indexed {
            let (prompt, reply) = (json_str(doc, "prompt").unwrap_or("").to_owned(), json_str_any(doc, &["reply", "lastReply", "last", "summary"]).unwrap_or("").to_owned());
            if !reply.is_empty() { history.last_line = reply.clone(); }
            if !prompt.is_empty() || !reply.is_empty() {
                let at = parse_ts(item.get("createdAt")).unwrap_or_else(now_i64);
                history.turns.push(TurnRecord { at, prompt, reply, replied: parse_ts(item.get("updatedAt")).or(Some(at)) });
            }
        }
    }
    history
}

fn safe_branch_name(branch: &str) -> bool {
    !branch.is_empty()
        && !branch.starts_with('-')
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn no_symlink_components(root: &Path, rel: &Path) -> bool {
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                cur.push(part);
                if is_symlink_or_reparse(&cur) { return false; }
            }
            _ => return false,
        }
    }
    true
}

fn resolve_contained_wt(project: &Path, hex: &str, old_wt: Option<&str>) -> Result<Option<PathBuf>> {
    let wt_root = project.join(".entomatical").join("wt");
    if !wt_root.is_dir() || is_symlink_or_reparse(&wt_root) { return Ok(None); }
    let wt_root_canon = fs::canonicalize(&wt_root).context("Canonicalizing legacy .entomatical/wt")?;
    let candidate = match old_wt {
        Some(raw) => {
            let norm_raw = raw.replace('\\', "/");
            let p = PathBuf::from(&norm_raw);
            ensure!(!is_unc_path(&p), "Refusing UNC legacy worktree path {raw:?}");
            let b = norm_raw.as_bytes();
            let win_abs = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
            if p.is_absolute() {
                p
            } else if win_abs && !cfg!(windows) {
                if !plain_id(hex) { return Ok(None); }
                wt_root.join(hex)
            } else {
                project.join(p)
            }
        }
        None => {
            if !plain_id(hex) { return Ok(None); }
            wt_root.join(hex)
        }
    };
    let candidate = if !candidate.exists() && plain_id(hex) && old_wt.is_some() {
        let fb = wt_root.join(hex);
        if fb.exists() { fb } else { candidate }
    } else {
        candidate
    };
    if !candidate.exists() { return Ok(None); }
    ensure!(!is_symlink_or_reparse(&candidate), "Refusing symlinked legacy worktree {}", candidate.display());
    let wt_canon = fs::canonicalize(&candidate).with_context(|| format!("Canonicalizing legacy worktree {}", candidate.display()))?;
    ensure!(
        path_inside(&wt_canon, &wt_root_canon) && norm_key(&wt_canon) != norm_key(&wt_root_canon),
        "Refusing legacy worktree {} outside {}",
        candidate.display(),
        wt_root.display()
    );
    Ok(wt_canon.is_dir().then_some(wt_canon))
}

fn adopt_worktree(project: &Path, new_id: u32, hex: &str, old_branch: &str, old_wt: Option<&str>) -> Result<(bool, usize)> {
    ensure!(safe_branch_name(old_branch), "Refusing unsafe legacy branch name {old_branch:?}");
    let old_ref = format!("refs/heads/{old_branch}");
    // No "--" here: with it git takes the name for a file's, and answers that there is no such branch.
    if !git_ok(project, &["rev-parse", "--verify", "--quiet", &old_ref]) { return Ok((false, 0)); }
    let new_branch = format!("entomatica/{new_id}");
    if !git_ok(project, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{new_branch}")]) {
        let out = git_cmd(project).args(["branch", "--", &new_branch, &old_ref]).output()?;
        if !out.status.success() { bail!("git branch {new_branch} {old_branch} failed: {}", String::from_utf8_lossy(&out.stderr).trim()); }
    }
    let mut copied = 0usize;
    if let Some(wt_path) = resolve_contained_wt(project, hex, old_wt)? {
        let status = git_cmd(&wt_path).args(["status", "--porcelain", "-z", "--untracked-files=all"]).output()?;
        ensure!(status.status.success(), "Its branch was brought along, but not its unsaved files: git status failed in {}: {}", wt_path.display(), String::from_utf8_lossy(&status.stderr).trim());
        if !status.stdout.is_empty() {
            let new_wt = session::folder(project, new_id);
            if !new_wt.exists() {
                if let Some(p) = new_wt.parent() { fs::create_dir_all(p)?; }
                let rel = format!(".entomatica/worktrees/{new_id}");
                let out = git_cmd(project).args(["worktree", "add", "--", &rel, &new_branch]).output()?;
                if !out.status.success() { bail!("git worktree add {rel} failed: {}", String::from_utf8_lossy(&out.stderr).trim()); }
            }
            let new_wt_canon = fs::canonicalize(&new_wt).context("Canonicalizing new worktree")?;
            let mut entries = status.stdout.split(|&b| b == 0);
            while let Some(entry) = entries.next() {
                if entry.len() < 4 { continue; }
                let xy = &entry[0..2];
                // Rename/copy entries carry a second NUL-terminated original path token; consume it.
                if matches!(xy[0], b'R' | b'C') || matches!(xy[1], b'R' | b'C') { let _ = entries.next(); }
                if xy[1] == b'D' { continue; }
                let rel_str = String::from_utf8_lossy(&entry[3..]);
                let rel_path = Path::new(rel_str.as_ref());
                if rel_path.is_absolute() || !no_symlink_components(&wt_path, rel_path) { continue; }
                let src = wt_path.join(rel_path);
                let Ok(meta) = fs::symlink_metadata(&src) else { continue };
                if !meta.file_type().is_file() || is_symlink_or_reparse(&src) { continue; }
                let Ok(src_canon) = fs::canonicalize(&src) else { continue };
                if !path_inside(&src_canon, &wt_path) { continue; }
                let dst = new_wt_canon.join(rel_path);
                if let Some(p) = dst.parent() {
                    if is_symlink_or_reparse(p) { continue; }
                    fs::create_dir_all(p)?;
                }
                if is_symlink_or_reparse(&dst) { continue; }
                fs::copy(&src_canon, &dst)?;
                copied += 1;
            }
        }
    }
    Ok((true, copied))
}

fn map_provider(item: &Value) -> String { json_str(item, "provider").map(str::to_ascii_lowercase).unwrap_or_else(|| "claude".to_owned()) }
fn map_place(item: &Value) -> String {
    match json_str(item, "launchIn").map(str::to_ascii_lowercase).as_deref() {
        Some(p @ ("panel" | "terminal" | "held")) => p.to_owned(),
        _ if item.get("panel").and_then(Value::as_bool) == Some(true) || item.get("providerPanel").is_some_and(Value::is_object) => "panel".to_owned(),
        _ => "terminal".to_owned(),
    }
}
fn map_session(item: &Value) -> &str { ["providerPanel", "agyTerminal"].iter().find_map(|k| json_str(item.get(*k)?, "conversation")).or_else(|| json_str(item, "sessionId")).unwrap_or("") }
fn map_account<'a>(item: &'a Value, provider: &str) -> &'a str { if provider == "antigravity" { "" } else { json_str(item, "account").filter(|s| !s.contains('·')).unwrap_or("") } }
fn task_title(item: &Value, hex: &str) -> String {
    if let Some(t) = json_str(item, "title") { return t.to_owned(); }
    let first = clip_chars(util_first_line(json_str(item, "prompt").unwrap_or("")), 120);
    if !first.is_empty() { first } else { format!("Imported task {hex}") }
}
fn string_array_field(item: &Value, key: &str) -> Vec<String> {
    item.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
}
fn first_run_start(item: &Value) -> Option<i64> { item.get("usageRuns")?.as_array()?.first().and_then(|r| parse_ts(r.get("startedAt").or_else(|| r.get("at")))) }
fn parse_ts(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::String(s) => crate::usage::seconds(s).and_then(|u| i64::try_from(u).ok()),
        Value::Number(n) => n.as_i64().map(|t| if t > 10_000_000_000 { t / 1000 } else { t }),
        _ => None,
    }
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

    // Git names an untracked folder, not the files in it. They came across as nothing.
    #[test]
    fn files_in_a_new_folder_are_brought_along() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..], &["commit", "-q", "--allow-empty", "-m", "One"],
            &["worktree", "add", "-q", "-b", "entomatical/aa1111", ".entomatical/wt/aa1111"],
        ] {
            let git = git_cmd(&root).args(["-c", "user.name=T", "-c", "user.email=t@example.com"]).args(args).output().unwrap();
            assert!(git.status.success(), "{args:?}: {}", String::from_utf8_lossy(&git.stderr));
        }
        let old = root.join(".entomatical/wt/aa1111");
        fs::create_dir_all(old.join("new/deep")).unwrap();
        fs::write(old.join("new/deep/file.txt"), "kept").unwrap();
        let (_, copied) = adopt_worktree(&root, 1, "aa1111", "entomatical/aa1111", old.to_str()).unwrap();
        assert_eq!((copied, fs::read_to_string(session::folder(&root, 1).join("new/deep/file.txt")).ok().as_deref()), (1, Some("kept")));
    }

    #[test]
    fn the_word_for_how_a_card_ended_is_not_its_reply() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("events")).unwrap();
        let history = |doc: Value| extract_history(dir.path(), "aa1111", "claude", "", &json!({}), Some(&doc)).last_line;
        assert_eq!(history(json!({ "prompt": "Fix it", "outcome": "merged", "last": "It is fixed" })), "It is fixed");
        assert_eq!(history(json!({ "prompt": "Fix it", "outcome": "merged" })), "");
        assert_eq!(map_session(&json!({ "agyTerminal": { "conversation": "c1" } })), "c1");
        // One damaged line does not end the record.
        fs::write(dir.path().join("events/aa1111.jsonl"), b"\xff\xfe\n{\"t\":1,\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Fix it\"}\n").unwrap();
        assert_eq!(extract_history(dir.path(), "aa1111", "claude", "", &json!({}), None).turns.len(), 1);
    }
}
