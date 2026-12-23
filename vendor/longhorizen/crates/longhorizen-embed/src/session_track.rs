//! Native Rust replacement for `lh_track.py` and `longhorizon_stop_guard.py`.
//!
//! Manages `~/.longhorizen/active-sessions.json` and evaluates the cross-provider Stop hook
//! for Antigravity (`{"decision":"stop"}` / `{"decision":"continue","reason":"..."}`) and
//! Claude/Codex/Grok (`{}` / `{"decision":"block","reason":"..."}`).

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use longhorizen_core::types::Sha256Hex;
use longhorizen_store::HubDb;
use longhorizen_store::outcomes_io::atomic_write;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Age threshold after which tracked session entries expire (48 hours).
pub const STALE_SECONDS: i64 = 48 * 3600;
/// Maximum age for unbound working-directory fallback matching in the Stop guard (12 hours).
pub const FALLBACK_MAX_AGE_SECONDS: i64 = 12 * 3600;
/// Cooldown between repeated Stop-guard nudges or after an explicit checkpoint (120 seconds).
pub const NUDGE_COOLDOWN_SECONDS: i64 = 120;
/// Maximum number of Stop-guard nudges emitted for a single open receipt.
pub const MAX_NUDGES: u32 = 2;

/// One active tracked receipt recorded in `active-sessions.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSessionEntry {
    /// Positive SQLite receipt sequence ID from `start`.
    pub receipt: i64,
    /// Hub project name.
    pub project: String,
    /// Hub task key/name.
    pub task: String,
    /// Actor/session label recorded for the receipt.
    pub actor: String,
    /// Provider session or conversation ID (`""` when unbound).
    #[serde(default)]
    pub session_id: String,
    /// Worktree card identifier (`""` when unbound).
    #[serde(default)]
    pub card_id: String,
    /// Normalized working directory path.
    #[serde(default)]
    pub cwd: String,
    /// Provider identifier (`"claude"`, `"codex"`, `"grok"`, `"antigravity"`, or `"unknown"`).
    #[serde(default = "default_unknown")]
    pub provider: String,
    /// Explicit SQLite DB path override stored with the entry (`""` for default).
    #[serde(default)]
    pub db: String,
    /// Unix epoch seconds when the receipt was started.
    pub started_at: i64,
    /// Unix epoch seconds of the latest checkpoint, if any.
    #[serde(default)]
    pub checkpoint_at: Option<i64>,
    /// Unix epoch seconds of the latest Stop-guard nudge, if any.
    #[serde(default)]
    pub nudged_at: Option<i64>,
    /// Total number of Stop-guard nudges sent for this receipt.
    #[serde(default)]
    pub nudge_count: u32,
    /// Latest checkpoint event sequence already acknowledged by the Stop guard.
    #[serde(default)]
    pub seen_checkpoint_seq: i64,
}

fn default_unknown() -> String {
    "unknown".to_string()
}

/// Loads non-stale entries from `active-sessions.json`, tolerating float epoch timestamps from Python.
///
/// Returns an empty vector when the file does not exist or cannot be parsed.
pub fn load_active_sessions(path: &Path) -> Vec<ActiveSessionEntry> {
    load_active_sessions_at(path, now_unix_secs())
}

fn load_active_sessions_at(path: &Path, now_secs: i64) -> Vec<ActiveSessionEntry> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(entries) = root.get("entries").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(entries.len());
    for item in entries {
        let Some(entry) = parse_entry_value(item, now_secs) else {
            continue;
        };
        if now_secs.saturating_sub(entry.started_at) <= STALE_SECONDS {
            out.push(entry);
        }
    }
    out
}

/// Atomically saves active session entries to `active-sessions.json`.
pub fn save_active_sessions(path: &Path, entries: &[ActiveSessionEntry]) -> Result<()> {
    let payload = json!({
        "version": 1,
        "entries": entries,
    });
    let mut text = serde_json::to_string_pretty(&payload)?;
    text.push('\n');
    atomic_write(path, text.as_bytes())
}

/// Detects an Entomatical card ID from `ENTOMATICAL_TASK` or a `.entomatical/wt/<card_id>` worktree path.
pub fn detect_card_id(cwd: &str) -> Option<String> {
    if let Ok(env_card) = std::env::var("ENTOMATICAL_TASK") {
        let trimmed = env_card.trim();
        if is_valid_card_id(trimmed) {
            return Some(trimmed.to_string());
        }
    }
    detect_card_id_from_path(cwd)
}

/// Detects the hub project name from a worktree path or nearest enclosing `.git` directory.
pub fn detect_project(cwd: &str) -> String {
    let root = match split_worktree_path(cwd) {
        Some((repo_root, _)) => PathBuf::from(repo_root),
        None => Path::new(cwd)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(cwd)),
    };
    let mut cur = root.as_path();
    let mut resolved = root.clone();
    for _ in 0..12 {
        if cur.join(".git").exists() {
            resolved = cur.to_path_buf();
            break;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent;
    }
    resolved
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace")
        .to_string()
}

/// Builds the hub actor/session identifier matching `lh_track.py:build_actor`.
///
/// Returns `None` when `ENTOMATICAL_TASK` is set (so the hub derives the card actor directly).
pub fn build_actor(
    explicit_session: Option<&str>,
    card_id: &str,
    session_id: &str,
    project: &str,
    cwd_norm: &str,
) -> Option<String> {
    if std::env::var("ENTOMATICAL_TASK")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return None;
    }
    if !card_id.is_empty() {
        return Some(format!("card/{card_id}"));
    }
    if let Some(explicit) = explicit_session.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(explicit.to_string());
    }
    if !session_id.is_empty() {
        let prefix: String = session_id.chars().take(16).collect();
        return Some(format!("lh/{prefix}"));
    }
    let digest = Sha256Hex::hash_bytes(cwd_norm.as_bytes()).to_hex();
    let short: String = digest.chars().take(8).collect();
    Some(format!("lh/{project}-{short}"))
}

/// Finds the matching active session entry using `lh_track.py` precedence rules.
pub fn find_matching_entry<'a>(
    entries: &'a [ActiveSessionEntry],
    receipt: Option<i64>,
    session_id: &str,
    card_id: &str,
    cwd_norm: &str,
) -> Option<&'a ActiveSessionEntry> {
    if let Some(target) = receipt {
        return entries.iter().rev().find(|e| e.receipt == target);
    }
    if !session_id.is_empty()
        && let Some(found) = entries.iter().rev().find(|e| e.session_id == session_id)
    {
        return Some(found);
    }
    if !card_id.is_empty()
        && let Some(found) = entries.iter().rev().find(|e| e.card_id == card_id)
    {
        return Some(found);
    }
    if let Some(found) = entries
        .iter()
        .rev()
        .find(|e| e.session_id.is_empty() && e.card_id.is_empty() && e.cwd == cwd_norm)
    {
        return Some(found);
    }
    entries.iter().rev().find(|e| e.cwd == cwd_norm)
}

/// Removes the matching active session entry from `path` and returns it if one matched.
pub fn clear_active_session(
    path: &Path,
    receipt: Option<i64>,
    session_id: &str,
    card_id: &str,
    cwd_norm: &str,
) -> Result<Option<ActiveSessionEntry>> {
    let entries = load_active_sessions(path);
    let Some(matched) =
        find_matching_entry(&entries, receipt, session_id, card_id, cwd_norm).cloned()
    else {
        return Ok(None);
    };
    let remaining: Vec<ActiveSessionEntry> = entries
        .into_iter()
        .filter(|e| e.receipt != matched.receipt)
        .collect();
    save_active_sessions(path, &remaining)?;
    Ok(Some(matched))
}

/// Normalizes a filesystem path for cross-session matching (forward slashes, collapsed `.`/`..`, lowercase on Windows).
pub fn norm_path(value: &str) -> String {
    let cleaned = from_uri(value);
    if cleaned.is_empty() {
        return String::new();
    }
    let normalized_seps = cleaned.replace('\\', "/");
    let raw = Path::new(&normalized_seps);
    let joined = if raw.is_absolute() || has_windows_drive(&normalized_seps) {
        PathBuf::from(&normalized_seps)
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&normalized_seps))
            .unwrap_or_else(|_| PathBuf::from(&normalized_seps))
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => parts.push(p.as_os_str().to_string_lossy().into_owned()),
            Component::RootDir => {
                if parts.is_empty() {
                    parts.push(String::new());
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            Component::Normal(seg) => parts.push(seg.to_string_lossy().into_owned()),
        }
    }
    let joined_str = parts.join("/").replace('\\', "/");
    let trimmed = if joined_str.len() > 1 {
        joined_str.trim_end_matches('/').to_string()
    } else {
        joined_str
    };
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed
    }
}

/// Evaluates the cross-provider Stop hook and returns the exact JSON response line.
///
/// Fails open on any error (malformed stdin JSON, missing state, unreadable DB).
/// Honors `LONGHORIZEN_STOP_GUARD=off`.
pub fn evaluate_stop_guard(
    provider_arg: Option<&str>,
    stdin_json: &str,
    state_path: &Path,
    db_override: Option<&Path>,
) -> String {
    let event: Value = serde_json::from_str(stdin_json.trim())
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let provider = detect_hook_provider(provider_arg, &event);

    if std::env::var("LONGHORIZEN_STOP_GUARD")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("off"))
    {
        return allow_output(&provider);
    }
    if should_skip_event(&provider, &event) {
        return allow_output(&provider);
    }

    let now = now_unix_secs();
    let mut entries = load_active_sessions_at(state_path, now);
    if entries.is_empty() {
        return allow_output(&provider);
    }

    let mut dirs = Vec::new();
    if let Some(cwd) = event.get("cwd").and_then(Value::as_str)
        && !cwd.trim().is_empty()
    {
        dirs.push(cwd.to_string());
    }
    if let Some(ws) = event.get("workspacePaths").and_then(Value::as_array) {
        for item in ws {
            if let Some(s) = item.as_str()
                && !s.trim().is_empty()
            {
                dirs.push(s.to_string());
            }
        }
    }
    if dirs.is_empty()
        && let Ok(cwd) = std::env::current_dir()
    {
        dirs.push(cwd.to_string_lossy().into_owned());
    }

    let session_id = first_non_empty(&[
        event.get("conversationId").and_then(Value::as_str),
        event.get("session_id").and_then(Value::as_str),
        event.get("sessionId").and_then(Value::as_str),
    ])
    .or_else(|| env_non_empty("GROK_SESSION_ID"))
    .or_else(|| env_non_empty("CLAUDE_SESSION_ID"))
    .or_else(|| env_non_empty("CODEX_THREAD_ID"))
    .unwrap_or_default();

    let card_id = detect_card_id_from_dirs(&dirs).unwrap_or_default();
    let Some(idx) = match_guard_entry_index(&entries, &session_id, &card_id, &dirs, &provider, now)
    else {
        return allow_output(&provider);
    };

    let receipt = entries[idx].receipt;
    let project = entries[idx].project.clone();
    let task = entries[idx].task.clone();
    let db_file = resolve_guard_db(&entries[idx], db_override);

    let status = db_receipt_status(&db_file, &mut entries[idx]);
    match status {
        ReceiptDbStatus::Submitted => {
            entries.retain(|e| e.receipt != receipt);
            let _ = save_active_sessions(state_path, &entries);
            return allow_output(&provider);
        }
        ReceiptDbStatus::Checkpointed => {
            entries[idx].checkpoint_at = Some(now);
            let _ = save_active_sessions(state_path, &entries);
            return allow_output(&provider);
        }
        ReceiptDbStatus::Open | ReceiptDbStatus::Unknown => {}
    }

    if let Some(chk_at) = entries[idx].checkpoint_at
        && now.saturating_sub(chk_at) <= NUDGE_COOLDOWN_SECONDS
    {
        return allow_output(&provider);
    }

    if entries[idx].nudge_count >= MAX_NUDGES {
        return allow_output(&provider);
    }
    if let Some(nudged_at) = entries[idx].nudged_at
        && now.saturating_sub(nudged_at) < NUDGE_COOLDOWN_SECONDS
    {
        return allow_output(&provider);
    }

    entries[idx].nudge_count = entries[idx].nudge_count.saturating_add(1);
    entries[idx].nudged_at = Some(now);
    let _ = save_active_sessions(state_path, &entries);

    let reason = format!(
        "LongHoriZen receipt #{receipt} ({project} / {task}) is still open. \
If the task is finished, run `longhorizen track submit {receipt} --result \"<summary>\"` \
and report receipt #{receipt}. If pausing for user input, run \
`longhorizen track checkpoint {receipt} --progress \"...\" --constraints \"...\" --next-step \"...\"` \
(or `clear {receipt}` if tracking was cancelled)."
    );
    nudge_output(&provider, &reason)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReceiptDbStatus {
    Submitted,
    Checkpointed,
    Open,
    Unknown,
}

fn db_receipt_status(db_file: &Path, entry: &mut ActiveSessionEntry) -> ReceiptDbStatus {
    if !db_file.is_file() || entry.project.is_empty() || entry.task.is_empty() {
        return ReceiptDbStatus::Unknown;
    }
    let Ok(db) = HubDb::open(db_file) else {
        return ReceiptDbStatus::Unknown;
    };
    let Ok(events) = db.history(&entry.project, Some(&entry.task), None) else {
        return ReceiptDbStatus::Unknown;
    };

    let receipt = entry.receipt;
    let mut latest_checkpoint_seq: Option<i64> = None;
    for ev in events {
        let seq = ev.seq.get();
        if seq <= receipt {
            continue;
        }
        let ref_id = ev.data.get("ref").and_then(Value::as_i64);
        let ref_is_null = ev.data.get("ref").is_none_or(Value::is_null);
        if ev.kind == "submit" && (ref_id == Some(receipt) || ref_is_null) {
            return ReceiptDbStatus::Submitted;
        }
        if ev.kind == "checkpoint" && ref_id == Some(receipt) {
            latest_checkpoint_seq = Some(seq);
        }
    }

    if let Some(chk_seq) = latest_checkpoint_seq
        && chk_seq > entry.seen_checkpoint_seq
    {
        entry.seen_checkpoint_seq = chk_seq;
        return ReceiptDbStatus::Checkpointed;
    }
    ReceiptDbStatus::Open
}

fn resolve_guard_db(entry: &ActiveSessionEntry, db_override: Option<&Path>) -> PathBuf {
    if let Some(ov) = db_override {
        return ov.to_path_buf();
    }
    if let Some(env_db) = env_non_empty("LONGHORIZEN_DB") {
        return PathBuf::from(env_db);
    }
    if !entry.db.is_empty() {
        return PathBuf::from(&entry.db);
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".longhorizen")
        .join("research.sqlite3")
}

fn match_guard_entry_index(
    entries: &[ActiveSessionEntry],
    session_id: &str,
    card_id: &str,
    dirs: &[String],
    provider: &str,
    now_secs: i64,
) -> Option<usize> {
    if !session_id.is_empty()
        && let Some(idx) = entries.iter().rposition(|e| e.session_id == session_id)
    {
        return Some(idx);
    }
    if !card_id.is_empty()
        && let Some(idx) = entries.iter().rposition(|e| e.card_id == card_id)
    {
        return Some(idx);
    }
    let norm_dirs: Vec<String> = dirs
        .iter()
        .map(|d| norm_path(d))
        .filter(|s| !s.is_empty())
        .collect();
    if norm_dirs.is_empty() {
        return None;
    }
    entries.iter().rposition(|e| {
        // Fallback only for unbound entries to guarantee zero cross-session bleed.
        if !e.session_id.is_empty() || !e.card_id.is_empty() {
            return false;
        }
        if now_secs.saturating_sub(e.started_at) > FALLBACK_MAX_AGE_SECONDS {
            return false;
        }
        let e_prov = e.provider.to_ascii_lowercase();
        if e_prov != "unknown" && provider != "unknown" && e_prov != provider {
            return false;
        }
        norm_dirs.iter().any(|d| d == &e.cwd)
    })
}

fn detect_hook_provider(provider_arg: Option<&str>, event: &Value) -> String {
    if let Some(p) = provider_arg.map(str::trim).filter(|s| !s.is_empty()) {
        return p.to_ascii_lowercase();
    }
    if event.get("conversationId").is_some()
        || event.get("terminationReason").is_some()
        || event.get("continuationActive").is_some()
    {
        return "antigravity".to_string();
    }
    if env_non_empty("GROK_HOOK_EVENT").is_some()
        || env_non_empty("GROK_SESSION_ID").is_some()
        || event.get("hookEventName").and_then(Value::as_str) == Some("stop")
    {
        return "grok".to_string();
    }
    if env_non_empty("CODEX_THREAD_ID").is_some() {
        return "codex".to_string();
    }
    "claude".to_string()
}

fn should_skip_event(provider: &str, event: &Value) -> bool {
    if is_truthy_field(event, "subagentType") || is_truthy_field(event, "agent_type") {
        return true;
    }
    if provider == "antigravity" {
        if is_truthy_field(event, "continuationActive") {
            return true;
        }
        if let Some(term) = event.get("terminationReason").and_then(Value::as_str)
            && !term.is_empty()
            && term != "NO_TOOL_CALL"
        {
            return true;
        }
        if event.get("fullyIdle").and_then(Value::as_bool) == Some(false) {
            return true;
        }
        return false;
    }
    if is_truthy_field(event, "stop_hook_active") || is_truthy_field(event, "stopHookActive") {
        return true;
    }
    if provider == "grok"
        && let Some(reason) = event.get("reason").and_then(Value::as_str)
        && !reason.is_empty()
        && reason != "end_turn"
    {
        return true;
    }
    is_truthy_field(event, "backgroundTasks") || is_truthy_field(event, "background_tasks")
}

fn allow_output(provider: &str) -> String {
    if provider == "antigravity" {
        json!({ "decision": "stop" }).to_string()
    } else {
        "{}".to_string()
    }
}

fn nudge_output(provider: &str, reason: &str) -> String {
    if provider == "antigravity" {
        json!({ "decision": "continue", "reason": reason }).to_string()
    } else {
        json!({ "decision": "block", "reason": reason }).to_string()
    }
}

fn parse_entry_value(val: &Value, now_secs: i64) -> Option<ActiveSessionEntry> {
    let obj = val.as_object()?;
    let receipt = obj.get("receipt").and_then(Value::as_i64)?;
    let started_at = obj
        .get("started_at")
        .and_then(json_epoch_secs)
        .unwrap_or(now_secs);
    Some(ActiveSessionEntry {
        receipt,
        project: obj
            .get("project")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        task: obj
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        actor: obj
            .get("actor")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        session_id: obj
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        card_id: obj
            .get("card_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        cwd: obj
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        provider: obj
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_string(),
        db: obj
            .get("db")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        started_at,
        checkpoint_at: obj.get("checkpoint_at").and_then(json_epoch_secs),
        nudged_at: obj.get("nudged_at").and_then(json_epoch_secs),
        nudge_count: obj
            .get("nudge_count")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        seen_checkpoint_seq: obj
            .get("seen_checkpoint_seq")
            .and_then(Value::as_i64)
            .unwrap_or(0),
    })
}

fn json_epoch_secs(val: &Value) -> Option<i64> {
    if let Some(i) = val.as_i64() {
        return Some(i);
    }
    let num = val.as_number()?;
    let text = num.to_string();
    let int_part = text.split_once('.').map_or(text.as_str(), |(a, _)| a);
    int_part.parse::<i64>().ok()
}

fn detect_card_id_from_dirs(dirs: &[String]) -> Option<String> {
    if let Ok(env_card) = std::env::var("ENTOMATICAL_TASK") {
        let trimmed = env_card.trim();
        if is_valid_card_id(trimmed) {
            return Some(trimmed.to_string());
        }
    }
    for raw in dirs {
        let cleaned = from_uri(raw);
        if let Some(card) = detect_card_id_from_path(&cleaned) {
            return Some(card);
        }
    }
    None
}

fn detect_card_id_from_path(raw: &str) -> Option<String> {
    let (_, card) = split_worktree_path(raw)?;
    is_valid_card_id(card).then(|| card.to_string())
}

fn split_worktree_path(raw: &str) -> Option<(&str, &str)> {
    const MARKER: &str = "/.entomatical/wt/";
    let normalized = raw.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let pos = lower.find(MARKER)?;
    if pos == 0 {
        return None;
    }
    let after_idx = pos.saturating_add(MARKER.len());
    let rest = &normalized[after_idx..];
    let card_len = rest.find('/').unwrap_or(rest.len());
    if card_len == 0 {
        return None;
    }
    let root_slice = &raw[..pos];
    let card_slice = &raw[after_idx..after_idx.saturating_add(card_len)];
    Some((root_slice, card_slice))
}

fn is_valid_card_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn from_uri(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let mut s = &trimmed[7..];
        if s.len() >= 10 && s[..10].eq_ignore_ascii_case("localhost/") {
            s = &s[10..];
        }
        let bytes = s.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[2] == b':' {
            s = &s[1..];
        }
        return s.to_string();
    }
    trimmed.to_string()
}

fn has_windows_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn is_truthy_field(event: &Value, key: &str) -> bool {
    match event.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
        Some(Value::Number(n)) => n.as_i64() != Some(0),
    }
}

fn first_non_empty(candidates: &[Option<&str>]) -> Option<String> {
    candidates
        .iter()
        .flatten()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_detection_and_uri_strip() {
        assert_eq!(
            split_worktree_path("C:\\repo\\.entomatical\\wt\\ab12cd\\sub"),
            Some(("C:\\repo", "ab12cd"))
        );
        assert_eq!(
            detect_card_id_from_path("/tmp/proj/.entomatical/wt/task-42"),
            Some("task-42".to_string())
        );
        assert_eq!(from_uri("file:///C:/work/repo"), "C:/work/repo");
    }

    #[test]
    fn guard_protocols_and_bound_isolation() {
        let entry = ActiveSessionEntry {
            receipt: 7,
            project: "proj".to_string(),
            task: "t".to_string(),
            actor: "lh/abc".to_string(),
            session_id: "sess-1".to_string(),
            card_id: String::new(),
            cwd: norm_path("/work/repo"),
            provider: "claude".to_string(),
            db: String::new(),
            started_at: 1000,
            checkpoint_at: None,
            nudged_at: None,
            nudge_count: 0,
            seen_checkpoint_seq: 0,
        };
        assert_eq!(
            match_guard_entry_index(
                &[entry],
                "sess-2",
                "",
                &["/work/repo".to_string()],
                "claude",
                1100
            ),
            None
        );
        assert_eq!(allow_output("antigravity"), "{\"decision\":\"stop\"}");
        assert_eq!(allow_output("claude"), "{}");
    }
}
