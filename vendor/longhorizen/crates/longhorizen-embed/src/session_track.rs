//! Native Rust replacement for `lh_track.py` and `longhorizon_stop_guard.py`.
//!
//! Manages `~/.longhorizen/active-sessions.json` and evaluates the cross-provider Stop hook.

use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use crate::longhorizen_core::types::Sha256Hex;
use crate::longhorizen_core::util::JsonExt;
use crate::longhorizen_store::HubDb;
use crate::longhorizen_store::outcomes_io::atomic_write;
use crate::longhorizen_store::util::{home_dir, now_unix_secs};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Number, Value, json};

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
    #[serde(default)] pub project: String,
    /// Hub task key/name.
    #[serde(default)] pub task: String,
    /// Actor/session label recorded for the receipt.
    #[serde(default)] pub actor: String,
    /// Provider session or conversation ID (`""` when unbound).
    #[serde(default)] pub session_id: String,
    /// Worktree card identifier (`""` when unbound).
    #[serde(default)] pub card_id: String,
    /// SHA-256 hex digest of the normalized working directory path (raw paths are never persisted).
    #[serde(default, alias = "cwd")] pub cwd_hash: String,
    /// Provider identifier (`"claude"`, `"codex"`, `"grok"`, `"antigravity"`, or `"unknown"`).
    #[serde(default = "default_unknown")] pub provider: String,
    /// Optional in-memory SQLite DB path override (never persisted to `active-sessions.json`).
    #[serde(default, skip_serializing)] pub db: String,
    /// Unix epoch seconds when the receipt was started.
    #[serde(default = "now_unix_secs", deserialize_with = "de_epoch")] pub started_at: i64,
    /// Unix epoch seconds of the latest checkpoint, if any.
    #[serde(default, deserialize_with = "de_opt_epoch")] pub checkpoint_at: Option<i64>,
    /// Unix epoch seconds of the latest Stop-guard nudge, if any.
    #[serde(default, deserialize_with = "de_opt_epoch")] pub nudged_at: Option<i64>,
    /// Total number of Stop-guard nudges sent for this receipt.
    #[serde(default)] pub nudge_count: u32,
    /// Latest checkpoint event sequence already acknowledged by the Stop guard.
    #[serde(default)] pub seen_checkpoint_seq: i64,
}

fn default_unknown() -> String { "unknown".into() }
fn number_to_epoch(n: &Number) -> Option<i64> {
    n.as_i64().or_else(|| { let s = n.to_string(); s.split_once('.').map_or(s.as_str(), |(a, _)| a).parse().ok() })
}
fn de_epoch<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<i64, D::Error> {
    Ok(Option::<Number>::deserialize(d)?.as_ref().and_then(number_to_epoch).unwrap_or_else(now_unix_secs))
}
fn de_opt_epoch<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<i64>, D::Error> {
    Ok(Option::<Number>::deserialize(d)?.as_ref().and_then(number_to_epoch))
}

/// Loads non-stale entries from `active-sessions.json`, tolerating float epoch timestamps from Python.
pub fn load_active_sessions(path: &Path) -> Vec<ActiveSessionEntry> { load_active_sessions_at(path, now_unix_secs()) }

fn hash_cwd(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() { return String::new(); }
    if t.len() == 64 && t.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return t.to_owned();
    }
    let norm = norm_path(t);
    if norm.is_empty() { return String::new(); }
    Sha256Hex::hash_bytes(norm.as_bytes()).to_hex()
}

fn load_active_sessions_at(path: &Path, now_secs: i64) -> Vec<ActiveSessionEntry> {
    let Some(root) = fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return Vec::new(); };
    let Some(entries) = root.get("entries").and_then(Value::as_array) else { return Vec::new(); };
    entries.iter().filter_map(|item| {
        let mut e: ActiveSessionEntry = serde_json::from_value(item.clone()).ok()?;
        if item.get("started_at").is_none_or(Value::is_null) { e.started_at = now_secs; }
        if e.provider.is_empty() { e.provider = default_unknown(); }
        e.cwd_hash = hash_cwd(&e.cwd_hash);
        (now_secs.saturating_sub(e.started_at) <= STALE_SECONDS).then_some(e)
    }).collect()
}

/// Atomically saves anonymized active session entries to `active-sessions.json` (no raw paths).
pub fn save_active_sessions(path: &Path, entries: &[ActiveSessionEntry]) -> Result<()> {
    let sanitized: Vec<ActiveSessionEntry> = entries.iter().cloned().map(|mut e| {
        e.cwd_hash = hash_cwd(&e.cwd_hash);
        e.db.clear();
        e
    }).collect();
    let mut text = serde_json::to_string_pretty(&json!({ "version": 1, "entries": sanitized }))?;
    text.push('\n');
    atomic_write(path, text.as_bytes())
}

fn resolve_task_env(entomatica: Option<String>, entomatical: Option<String>) -> Option<String> {
    entomatica.or(entomatical)
}

fn active_task_env() -> Option<String> {
    resolve_task_env(env_non_empty("ENTOMATICA_TASK"), env_non_empty("ENTOMATICAL_TASK"))
}

/// Detects an Entomatica/Entomatical card ID from `ENTOMATICA_TASK`, legacy `ENTOMATICAL_TASK`, or a worktree path.
pub fn detect_card_id(cwd: &str) -> Option<String> {
    active_task_env().filter(|s| is_valid_card_id(s)).or_else(|| detect_card_id_from_path(cwd))
}

/// Detects the hub project name from a worktree path or nearest enclosing `.git` directory.
pub fn detect_project(cwd: &str) -> String {
    let root = match split_worktree_path(cwd) {
        Some((repo_root, _)) => PathBuf::from(repo_root),
        None => Path::new(cwd).canonicalize().unwrap_or_else(|_| PathBuf::from(cwd)),
    };
    let (mut cur, mut resolved) = (root.as_path(), root.clone());
    for _ in 0..12 {
        if cur.join(".git").exists() { resolved = cur.to_path_buf(); break; }
        let Some(p) = cur.parent().filter(|&p| p != cur) else { break; };
        cur = p;
    }
    resolved.file_name().and_then(|n| n.to_str()).filter(|s| !s.is_empty()).unwrap_or("workspace").into()
}

/// Builds the hub actor/session identifier matching `lh_track.py:build_actor`.
pub fn build_actor(explicit_session: Option<&str>, card_id: &str, session_id: &str, project: &str, cwd_norm: &str) -> Option<String> {
    if active_task_env().is_some() { return None; }
    if !card_id.is_empty() { return Some(format!("card/{card_id}")); }
    if let Some(ex) = explicit_session.map(str::trim).filter(|s| !s.is_empty()) { return Some(ex.into()); }
    if !session_id.is_empty() { return Some(format!("lh/{}", session_id.chars().take(16).collect::<String>())); }
    Some(format!("lh/{project}-{}", &Sha256Hex::hash_bytes(cwd_norm.as_bytes()).to_hex()[..8]))
}

/// Finds the matching active session entry using `lh_track.py` precedence rules.
pub fn find_matching_entry<'a>(entries: &'a [ActiveSessionEntry], receipt: Option<i64>, session_id: &str, card_id: &str, cwd_norm: &str) -> Option<&'a ActiveSessionEntry> {
    if let Some(t) = receipt { return entries.iter().rev().find(|e| e.receipt == t); }
    if !session_id.is_empty() {
        if let Some(f) = entries.iter().rev().find(|e| e.session_id == session_id) { return Some(f); }
    }
    if !card_id.is_empty() {
        if let Some(f) = entries.iter().rev().find(|e| e.card_id == card_id) { return Some(f); }
    }
    let cwd_h = hash_cwd(cwd_norm);
    entries.iter().rev().find(|e| e.session_id.is_empty() && e.card_id.is_empty() && !cwd_h.is_empty() && hash_cwd(&e.cwd_hash) == cwd_h)
        .or_else(|| entries.iter().rev().find(|e| !cwd_h.is_empty() && hash_cwd(&e.cwd_hash) == cwd_h))
}

/// Removes the matching active session entry from `path` and returns it if one matched.
pub fn clear_active_session(path: &Path, receipt: Option<i64>, session_id: &str, card_id: &str, cwd_norm: &str) -> Result<Option<ActiveSessionEntry>> {
    let entries = load_active_sessions(path);
    let Some(matched) = find_matching_entry(&entries, receipt, session_id, card_id, cwd_norm).cloned() else { return Ok(None); };
    save_active_sessions(path, &entries.into_iter().filter(|e| e.receipt != matched.receipt).collect::<Vec<_>>())?;
    Ok(Some(matched))
}

/// Normalizes a filesystem path for cross-session matching (forward slashes, collapsed `.`/`..`, lowercase on Windows).
pub fn norm_path(value: &str) -> String {
    let cleaned = from_uri(value);
    if cleaned.is_empty() { return String::new(); }
    let norm = if cfg!(windows) || has_windows_drive(&cleaned) { cleaned.replace('\\', "/") } else { cleaned };
    let joined = if Path::new(&norm).is_absolute() || has_windows_drive(&norm) {
        PathBuf::from(&norm)
    } else {
        std::env::current_dir().map_or_else(|_| PathBuf::from(&norm), |c| c.join(&norm))
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => parts.push(p.as_os_str().to_string_lossy().into_owned()),
            Component::RootDir if parts.is_empty() => parts.push(String::new()),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => { if parts.len() > 1 { parts.pop(); } }
            Component::Normal(seg) => parts.push(seg.to_string_lossy().into_owned()),
        }
    }
    let s = if parts.len() == 1 && parts[0].is_empty() {
        "/".to_owned()
    } else if cfg!(windows) || has_windows_drive(&norm) {
        parts.join("/").replace('\\', "/")
    } else {
        parts.join("/")
    };
    let t = if s.len() > 1 { s.trim_end_matches('/').to_string() } else { s };
    if cfg!(windows) { t.to_ascii_lowercase() } else { t }
}

/// Evaluates the cross-provider Stop hook and returns the exact JSON response line.
pub fn evaluate_stop_guard(provider_arg: Option<&str>, stdin_json: &str, state_path: &Path, db_override: Option<&Path>) -> String {
    let event: Value = serde_json::from_str(stdin_json.trim()).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
    let provider = detect_hook_provider(provider_arg, &event);
    if env_non_empty("LONGHORIZEN_STOP_GUARD").is_some_and(|v| v.eq_ignore_ascii_case("off")) || should_skip_event(&provider, &event) {
        return allow_output(&provider);
    }
    let now = now_unix_secs();
    let mut entries = load_active_sessions_at(state_path, now);
    if entries.is_empty() { return allow_output(&provider); }

    let mut dirs: Vec<String> = event.opt_str("cwd").into_iter()
        .chain(event.get("workspacePaths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str))
        .filter(|s| !s.trim().is_empty()).map(str::to_owned).collect();
    if dirs.is_empty() {
        if let Ok(cwd) = std::env::current_dir() { dirs.push(cwd.to_string_lossy().into_owned()); }
    }

    let session_id = [event.opt_str("conversationId"), event.opt_str("session_id"), event.opt_str("sessionId")]
        .into_iter().flatten().map(str::trim).find(|s| !s.is_empty()).map(str::to_owned)
        .or_else(|| env_non_empty("GROK_SESSION_ID"))
        .or_else(|| env_non_empty("CLAUDE_SESSION_ID"))
        .or_else(|| env_non_empty("CODEX_THREAD_ID"))
        .unwrap_or_default();
    let card_id = detect_card_id_from_dirs(&dirs).unwrap_or_default();
    let Some(idx) = match_guard_entry_index(&entries, &session_id, &card_id, &dirs, &provider, now) else { return allow_output(&provider); };

    let (receipt, project, task) = (entries[idx].receipt, entries[idx].project.clone(), entries[idx].task.clone());
    let db_file = resolve_guard_db(&entries[idx], db_override);
    match db_receipt_status(&db_file, &mut entries[idx]) {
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
    if entries[idx].checkpoint_at.is_some_and(|c| now.saturating_sub(c) <= NUDGE_COOLDOWN_SECONDS)
        || entries[idx].nudge_count >= MAX_NUDGES
        || entries[idx].nudged_at.is_some_and(|n| now.saturating_sub(n) < NUDGE_COOLDOWN_SECONDS)
    { return allow_output(&provider); }

    entries[idx].nudge_count = entries[idx].nudge_count.saturating_add(1);
    entries[idx].nudged_at = Some(now);
    let _ = save_active_sessions(state_path, &entries);
    nudge_output(&provider, &format!(
        "LongHoriZen receipt #{receipt} ({project} / {task}) is still open. \
         If the task is finished, run `longhorizen track submit {receipt} --result \"<summary>\"` \
         and report receipt #{receipt}. If pausing for user input, run \
         `longhorizen track checkpoint {receipt} --progress \"...\" --constraints \"...\" --next-step \"...\"` \
         (or `clear {receipt}` if tracking was cancelled)."
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReceiptDbStatus { Submitted, Checkpointed, Open, Unknown }

fn db_receipt_status(db_file: &Path, entry: &mut ActiveSessionEntry) -> ReceiptDbStatus {
    if !db_file.is_file() || entry.project.is_empty() || entry.task.is_empty() { return ReceiptDbStatus::Unknown; }
    let Ok(db) = HubDb::open_read_only(db_file) else { return ReceiptDbStatus::Unknown; };
    let Ok(events) = db.history(&entry.project, Some(&entry.task), None) else { return ReceiptDbStatus::Unknown; };
    let (receipt, mut latest_chk) = (entry.receipt, None);
    for ev in events.into_iter().filter(|e| e.seq.get() > receipt) {
        let ref_id = ev.data.i64("ref");
        if ev.kind == "submit" && (ref_id == Some(receipt) || ev.data.get("ref").is_none_or(Value::is_null)) { return ReceiptDbStatus::Submitted; }
        if ev.kind == "checkpoint" && ref_id == Some(receipt) { latest_chk = Some(ev.seq.get()); }
    }
    if let Some(chk) = latest_chk.filter(|&chk| chk > entry.seen_checkpoint_seq) {
        entry.seen_checkpoint_seq = chk;
        return ReceiptDbStatus::Checkpointed;
    }
    ReceiptDbStatus::Open
}

fn resolve_guard_db(entry: &ActiveSessionEntry, db_override: Option<&Path>) -> PathBuf {
    db_override.map(Path::to_path_buf)
        .or_else(|| env_non_empty("LONGHORIZEN_DB").map(PathBuf::from))
        .or_else(|| (!entry.db.is_empty()).then(|| PathBuf::from(&entry.db)))
        .unwrap_or_else(|| home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".longhorizen").join("research.sqlite3"))
}

fn match_guard_entry_index(entries: &[ActiveSessionEntry], session_id: &str, card_id: &str, dirs: &[String], provider: &str, now_secs: i64) -> Option<usize> {
    if !session_id.is_empty() {
        if let Some(i) = entries.iter().rposition(|e| e.session_id == session_id) { return Some(i); }
    }
    if !card_id.is_empty() {
        if let Some(i) = entries.iter().rposition(|e| e.card_id == card_id) { return Some(i); }
    }
    let norm_hashes: Vec<String> = dirs.iter().map(|d| hash_cwd(d)).filter(|s| !s.is_empty()).collect();
    if norm_hashes.is_empty() { return None; }
    entries.iter().rposition(|e| {
        e.session_id.is_empty() && e.card_id.is_empty()
            && now_secs.saturating_sub(e.started_at) <= FALLBACK_MAX_AGE_SECONDS
            && { let p = e.provider.to_ascii_lowercase(); p == "unknown" || provider == "unknown" || p == provider }
            && norm_hashes.iter().any(|h| h == &e.cwd_hash)
    })
}

fn detect_hook_provider(provider_arg: Option<&str>, event: &Value) -> String {
    if let Some(p) = provider_arg.map(str::trim).filter(|s| !s.is_empty()) { return p.to_ascii_lowercase(); }
    if event.get("conversationId").is_some() || event.get("terminationReason").is_some() || event.get("continuationActive").is_some() { "antigravity".into() }
    else if env_non_empty("GROK_HOOK_EVENT").is_some() || env_non_empty("GROK_SESSION_ID").is_some() || event.opt_str("hookEventName") == Some("stop") { "grok".into() }
    else if env_non_empty("CODEX_THREAD_ID").is_some() { "codex".into() }
    else { "claude".into() }
}

fn should_skip_event(provider: &str, event: &Value) -> bool {
    if is_truthy_field(event, "subagentType") || is_truthy_field(event, "agent_type") { return true; }
    if provider == "antigravity" {
        return is_truthy_field(event, "continuationActive")
            || event.opt_str("terminationReason").is_some_and(|t| !t.is_empty() && t != "NO_TOOL_CALL")
            || event.get("fullyIdle").and_then(Value::as_bool) == Some(false);
    }
    is_truthy_field(event, "stop_hook_active") || is_truthy_field(event, "stopHookActive")
        || (provider == "grok" && event.opt_str("reason").is_some_and(|r| !r.is_empty() && r != "end_turn"))
        || is_truthy_field(event, "backgroundTasks") || is_truthy_field(event, "background_tasks")
}

fn allow_output(provider: &str) -> String { if provider == "antigravity" { json!({ "decision": "stop" }).to_string() } else { "{}".into() } }
fn nudge_output(provider: &str, reason: &str) -> String {
    json!({ "decision": if provider == "antigravity" { "continue" } else { "block" }, "reason": reason }).to_string()
}
fn detect_card_id_from_dirs(dirs: &[String]) -> Option<String> {
    active_task_env().filter(|s| is_valid_card_id(s))
        .or_else(|| dirs.iter().find_map(|raw| detect_card_id_from_path(&from_uri(raw))))
}
fn detect_card_id_from_path(raw: &str) -> Option<String> {
    let (_, card) = split_worktree_path(raw)?;
    is_valid_card_id(card).then(|| card.to_owned())
}

fn split_worktree_path(raw: &str) -> Option<(&str, &str)> {
    let normalized = raw.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    for marker in ["/.entomatica/worktrees/", "/.entomatical/wt/"] {
        if let Some(pos) = lower.find(marker).filter(|&pos| pos > 0) {
            let after = pos.saturating_add(marker.len());
            let rest = &normalized[after..];
            let card_len = rest.find('/').unwrap_or(rest.len());
            if card_len > 0 { return Some((&raw[..pos], &raw[after..after.saturating_add(card_len)])); }
        }
    }
    None
}

fn is_valid_card_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s != "." && s != ".." && !s.contains("..")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn percent_decode_utf8(input: &str) -> String {
    let b = input.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            ) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_uri(raw: &str) -> String {
    let t = raw.trim();
    if t.as_bytes().get(..7).is_some_and(|b| b.eq_ignore_ascii_case(b"file://")) {
        let mut s = &t[7..];
        if s.as_bytes().get(..10).is_some_and(|b| b.eq_ignore_ascii_case(b"localhost/")) { s = &s[9..]; }
        if s.len() >= 3 && s.as_bytes()[0] == b'/' && s.as_bytes()[2] == b':' { s = &s[1..]; }
        return percent_decode_utf8(s);
    }
    t.into()
}

fn has_windows_drive(s: &str) -> bool { let b = s.as_bytes(); b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' }
fn is_truthy_field(event: &Value, key: &str) -> bool {
    match event.get(key) {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
        Some(Value::Number(n)) => n.as_i64() != Some(0),
    }
}
fn env_non_empty(name: &str) -> Option<String> { std::env::var(name).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_detection_and_uri_strip() {
        assert_eq!(split_worktree_path("C:\\repo\\.entomatical\\wt\\ab12cd\\sub"), Some(("C:\\repo", "ab12cd")));
        assert_eq!(split_worktree_path("C:\\repo\\.entomatica\\worktrees\\55\\sub"), Some(("C:\\repo", "55")));
        assert_eq!(detect_card_id_from_path("/tmp/proj/.entomatical/wt/task-42"), Some("task-42".to_string()));
        assert_eq!(detect_card_id_from_path("/tmp/proj/.entomatica/worktrees/task-99"), Some("task-99".to_string()));
        assert_eq!(from_uri("file:///C:/work/repo"), "C:/work/repo");
        assert_eq!(from_uri("file://localhost/home/dev/my%20repo"), "/home/dev/my repo");
        #[cfg(unix)]
        assert_eq!(norm_path("/"), "/");
        #[cfg(windows)]
        {
            assert_eq!(norm_path("C:/"), "c:");
            assert_eq!(norm_path("C:/work/../repo/"), "c:/repo");
        }
    }

    #[test]
    fn guard_protocols_and_bound_isolation() {
        let entry = ActiveSessionEntry {
            receipt: 7, project: "proj".to_string(), task: "t".to_string(), actor: "lh/abc".to_string(),
            session_id: "sess-1".to_string(), card_id: String::new(), cwd_hash: hash_cwd("/work/repo"),
            provider: "claude".to_string(), db: String::new(), started_at: 1000,
            checkpoint_at: None, nudged_at: None, nudge_count: 0, seen_checkpoint_seq: 0,
        };
        assert_eq!(match_guard_entry_index(&[entry], "sess-2", "", &["/work/repo".to_string()], "claude", 1100), None);
        assert_eq!(allow_output("antigravity"), "{\"decision\":\"stop\"}");
        assert_eq!(allow_output("claude"), "{}");
        assert!(!is_valid_card_id("."));
        assert!(!is_valid_card_id(".."));
        assert!(!is_valid_card_id("a..b"));
        assert_eq!(from_uri("file://日本語"), "日本語");
    }

    #[test]
    fn task_env_prefers_entomatica_over_legacy() {
        assert_eq!(
            resolve_task_env(Some("42".to_string()), Some("99".to_string())),
            Some("42".to_string())
        );
        assert_eq!(
            resolve_task_env(None, Some("99".to_string())),
            Some("99".to_string())
        );
        assert_eq!(resolve_task_env(None, None), None);
    }
}
