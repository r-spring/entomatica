//! Read-only, editor-independent Antigravity swarm parser and reverse worker index.
//!
//! Reads `<store>/brain/<coord>/.system_generated/swarm/{swarm.json,members.json,plan.json,board.jsonl}`
//! plus bounded EOF tails of member transcripts and `.system_generated/messages/undelivered/` to
//! derive live member phases, attention signals, and swarm-level state across Linux and Windows.
//! Never writes files, starts provider sessions, or probes language-server HTTP endpoints.
use crate::util::text::{clip_chars, one_line};
use crate::util::time::{now_i64, parse_iso8601_secs, parse_local_secs};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const PLAN_MAX_BYTES: u64 = 64 * 1024;
const UNDELIVERED_MSG_MAX_BYTES: u64 = 512 * 1024;
const TRANSCRIPT_TAIL_INITIAL: u64 = 256 * 1024;
const TRANSCRIPT_TAIL_MAX: u64 = 2 * 1024 * 1024;
const STEP_ERROR_SETTLE_SECS: i64 = 60;
const STUCK_SECS: i64 = 10 * 60;
const LATEST_TEXT_MAX: usize = 160;
const POST_TEXT_MAX: usize = 400;
const DETAIL_MAX: usize = 200;
const FILE_CACHE_CAP: usize = 512;
const BOARD_CACHE_CAP: usize = 256;
const TRANSCRIPT_CACHE_CAP: usize = 1024;
const BACKGROUND_TASK_MARKER: &str = "background task with task id: ";
const TASKS_STOPPED_PREFIX: &str = "[Notice] All your ";
const SYSTEM_MSG_TAG: &str = "\n<SYSTEM_MESSAGE>\n";

fn is_false(v: &bool) -> bool { !*v }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub remote: bool,
    pub workers: usize,
    pub working: usize,
    pub waiting: usize,
    pub done: usize,
    pub killed: usize,
    pub attention: usize,
    pub posts: usize,
    pub head_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<SwarmLatestPost>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmLatestPost {
    pub seq: u64,
    pub agent: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmDetail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_line: Option<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub remote: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    pub counts: SwarmCounts,
    #[serde(default)]
    pub threads: Vec<SwarmThreadInfo>,
    #[serde(default)]
    pub members: Vec<SwarmMemberInfo>,
    #[serde(default)]
    pub posts: Vec<SwarmPostInfo>,
    pub head_seq: u64,
    pub posts_total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmCounts {
    pub workers: usize,
    pub working: usize,
    pub waiting: usize,
    pub done: usize,
    pub killed: usize,
    pub attention: usize,
    pub total_members: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmThreadInfo {
    pub id: String,
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub tasks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmMemberInfo {
    pub name: String,
    pub conversation_id: String,
    pub role: String,
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_post_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_read_seq: Option<u64>,
    pub done: bool,
    pub killed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmPostInfo {
    pub seq: u64,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmWorkerLink {
    pub store: PathBuf,
    pub coordinator_id: String,
    pub member_name: String,
    pub role: String,
    pub killed: bool,
}

// ---------------------------------------------------------------------------
// Store roots, ID validation, and brain/ containment
// ---------------------------------------------------------------------------

pub fn stores() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in [crate::agy::store(), crate::agy::panel_store()].into_iter().flatten() {
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

fn is_realm(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_hint(s: &str) -> bool {
    !s.is_empty() && s.len() <= 255 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_actor_part(s: &str) -> bool {
    let Some(first) = s.bytes().next() else { return false };
    first.is_ascii_alphanumeric()
        && s.len() <= 64
        && !s.contains("..")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn is_actor(s: &str) -> bool {
    match s.split_once('@') {
        Some((a, b)) => !b.contains('@') && is_actor_part(a) && is_actor_part(b),
        None => is_actor_part(s),
    }
}

fn is_leaf(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && s.len() <= 128
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_flat_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Resolves `<store>/brain/<id>` for flat IDs and qualified `v1/...` or `v2/...` IDs,
/// rejecting traversal, NUL, backslashes, empty segments, and malformed paths.
pub fn brain_dir(store: &Path, id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('\0') || id.contains('\\') || id.contains("..") {
        return None;
    }
    let brain = store.join("brain");
    if !id.contains('/') {
        return is_flat_id(id).then(|| brain.join(id));
    }
    if id.starts_with('/') || id.ends_with('/') {
        return None;
    }
    let parts: Vec<&str> = id.split('/').collect();
    let ok = match parts.as_slice() {
        ["v1", realm, actor, leaf] => is_realm(realm) && is_actor(actor) && is_leaf(leaf),
        ["v2", realm, actor, hint, leaf] => is_realm(realm) && is_actor(actor) && is_hint(hint) && is_leaf(leaf),
        _ => false,
    };
    if !ok {
        return None;
    }
    let mut path = brain;
    for part in parts {
        path.push(part);
    }
    Some(path)
}

pub fn swarm_dir(store: &Path, id: &str) -> Option<PathBuf> {
    brain_dir(store, id).map(|d| d.join(".system_generated").join("swarm"))
}

fn within_brain(store: &Path, target: &Path, file_only: bool) -> bool {
    let Ok(root) = fs::canonicalize(store.join("brain")) else { return false };
    let Ok(real) = fs::canonicalize(target) else { return false };
    if !real.starts_with(&root) {
        return false;
    }
    if file_only {
        fs::metadata(&real).is_ok_and(|m| m.is_file())
    } else {
        fs::metadata(&real).is_ok_and(|m| m.is_dir())
    }
}

fn read_dir_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect()
}

fn list_qualified_ids(store: &Path) -> Vec<String> {
    let brain = store.join("brain");
    let mut out = Vec::new();
    for version in ["v1", "v2"] {
        let vdir = brain.join(version);
        if !vdir.is_dir() || !within_brain(store, &vdir, false) {
            continue;
        }
        for realm in read_dir_names(&vdir) {
            if !is_realm(&realm) {
                continue;
            }
            let rdir = vdir.join(&realm);
            if !within_brain(store, &rdir, false) {
                continue;
            }
            for actor in read_dir_names(&rdir) {
                if !is_actor(&actor) {
                    continue;
                }
                let adir = rdir.join(&actor);
                if !within_brain(store, &adir, false) {
                    continue;
                }
                if version == "v1" {
                    for leaf in read_dir_names(&adir) {
                        if is_leaf(&leaf) {
                            out.push(format!("v1/{realm}/{actor}/{leaf}"));
                        }
                    }
                } else {
                    for hint in read_dir_names(&adir) {
                        if !is_hint(&hint) {
                            continue;
                        }
                        let hdir = adir.join(&hint);
                        if !within_brain(store, &hdir, false) {
                            continue;
                        }
                        for leaf in read_dir_names(&hdir) {
                            if is_leaf(&leaf) {
                                out.push(format!("v2/{realm}/{actor}/{hint}/{leaf}"));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn list_candidate_ids(store: &Path) -> Vec<String> {
    let mut ids: Vec<String> = read_dir_names(&store.join("brain"))
        .into_iter()
        .filter(|name| is_flat_id(name) && name != "v1" && name != "v2")
        .collect();
    ids.extend(list_qualified_ids(store));
    ids.sort();
    ids
}

// ---------------------------------------------------------------------------
// File stamps & bounded caches (preserving last-good JSON on partial writes)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    ino: u64,
}

fn stamp_of(meta: &fs::Metadata) -> Stamp {
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt as _;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    Stamp { len: meta.len(), modified: meta.modified().ok(), ino }
}

fn sys_time_secs(t: Option<SystemTime>) -> i64 {
    t.and_then(|x| x.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

fn trim_cache<V>(map: &mut HashMap<PathBuf, V>, cap: usize) {
    if map.len() > cap {
        let drop_n = map.len() - cap / 2;
        let keys: Vec<PathBuf> = map.keys().take(drop_n).cloned().collect();
        for k in keys {
            map.remove(&k);
        }
    }
}

#[derive(Clone)]
struct CachedJson<T> {
    stamp: Stamp,
    good: Option<T>,
}

#[derive(Clone)]
struct CachedBoard {
    stamp: Stamp,
    data: ParsedBoard,
}

#[derive(Clone)]
struct CachedTranscript {
    stamp: Stamp,
    data: RawTranscript,
}

#[derive(Default)]
struct Cache {
    anchors: HashMap<PathBuf, CachedJson<SwarmAnchor>>,
    rosters: HashMap<PathBuf, CachedJson<ParsedRoster>>,
    plans: HashMap<PathBuf, CachedJson<ParsedPlan>>,
    boards: HashMap<PathBuf, CachedBoard>,
    transcripts: HashMap<PathBuf, CachedTranscript>,
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Cache::default()))
}

fn read_json_cached<T: Clone>(
    store: &Path,
    path: &Path,
    max_bytes: u64,
    pick: fn(&mut Cache) -> &mut HashMap<PathBuf, CachedJson<T>>,
    parse: fn(&str) -> Option<T>,
) -> Option<T> {
    if !within_brain(store, path, true) {
        if let Ok(mut c) = cache().lock() {
            pick(&mut c).remove(path);
        }
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let stamp = stamp_of(&meta);
    if let Ok(mut c) = cache().lock() {
        let map = pick(&mut c);
        if let Some(hit) = map.get(path) {
            if hit.stamp == stamp {
                return hit.good.clone();
            }
        }
    }
    let good = if stamp.len > max_bytes {
        None
    } else {
        fs::read_to_string(path).ok().and_then(|text| parse(&text))
    };
    let mut guard = cache().lock().ok()?;
    let map = pick(&mut guard);
    let kept = if good.is_some() {
        good
    } else if stamp.len <= max_bytes {
        // Keep the last good parse across transient partial/torn writes.
        map.get(path).and_then(|prev| prev.good.clone())
    } else {
        None
    };
    trim_cache(map, FILE_CACHE_CAP);
    map.insert(path.to_path_buf(), CachedJson { stamp, good: kept.clone() });
    kept
}

// ---------------------------------------------------------------------------
// On-disk structures: swarm.json, members.json, plan.json, board.jsonl
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SwarmAnchor {
    backend: String,
    created_at: Option<String>,
    remote: bool,
}

#[derive(Debug, Clone)]
struct RawMember {
    name: String,
    conversation_id: String,
    role: String,
    model: Option<String>,
    wake_mode: Option<String>,
    last_read_seq: Option<u64>,
    killed: bool,
    stopped: bool,
}

#[derive(Debug, Clone)]
struct ParsedRoster {
    title: Option<String>,
    members: Vec<RawMember>,
}

#[derive(Debug, Clone)]
struct ParsedPlan {
    goal_title: Option<String>,
    goal_line: Option<String>,
    tasks: HashMap<String, String>,
    threads: Vec<SwarmThreadInfo>,
}

#[derive(Debug, Clone)]
struct RawPost {
    seq: u64,
    agent: String,
    channel: Option<String>,
    kind: Option<String>,
    tag: Option<String>,
    mentions: Vec<String>,
    bare_done: bool,
    text: String,
    time: Option<String>,
    at: Option<i64>,
}

#[derive(Debug, Clone, Default)]
struct ParsedBoard {
    head_seq: u64,
    posts: Vec<RawPost>,
}

fn opt_nonempty(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn is_named_role(name: &str, prefix: &str) -> bool {
    if name == prefix {
        return true;
    }
    name.strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn classify_role(name: &str, raw_role: &str) -> String {
    let r = raw_role.trim();
    if !r.is_empty() && r != "worker" {
        return r.to_owned();
    }
    if is_named_role(name, "narrator") {
        return "narrator".to_owned();
    }
    if is_named_role(name, "monitor") {
        return "monitor".to_owned();
    }
    "worker".to_owned()
}

fn is_role_worker(role: &str) -> bool {
    role != "coordinator" && role != "worker"
}

fn parse_anchor(text: &str) -> Option<SwarmAnchor> {
    let v: Value = serde_json::from_str(text).ok()?;
    let obj = v.as_object()?;
    let backend = opt_nonempty(obj.get("backend").and_then(Value::as_str)).unwrap_or_else(|| "local".to_owned());
    let created_at = opt_nonempty(obj.get("created_at").and_then(Value::as_str));
    let remote = backend != "local";
    Some(SwarmAnchor { backend, created_at, remote })
}

fn parse_roster(text: &str) -> Option<ParsedRoster> {
    let v: Value = serde_json::from_str(text).ok()?;
    let obj = v.as_object()?;
    let title = opt_nonempty(obj.get("title").and_then(Value::as_str));
    let mut members = Vec::new();
    if let Some(map) = obj.get("members").and_then(Value::as_object) {
        for (name, mv) in map {
            let Some(m) = mv.as_object() else { continue };
            let conversation_id = opt_nonempty(m.get("conversation_id").and_then(Value::as_str)).unwrap_or_default();
            let raw_role = m.get("role").and_then(Value::as_str).unwrap_or("");
            let role = classify_role(name, raw_role);
            let phase_raw = m.get("phase").and_then(Value::as_str).unwrap_or("");
            let desired = m.get("desired_state").and_then(Value::as_str).unwrap_or("");
            let killed = m.get("killed").and_then(Value::as_bool).unwrap_or(false)
                || phase_raw.eq_ignore_ascii_case("KILLED")
                || desired.eq_ignore_ascii_case("KILLED");
            let stopped = !killed
                && (phase_raw.eq_ignore_ascii_case("STOPPED") || desired.eq_ignore_ascii_case("STOPPED"));
            let model = opt_nonempty(m.get("model").and_then(Value::as_str))
                .or_else(|| opt_nonempty(m.get("applied_model").and_then(Value::as_str)))
                .or_else(|| opt_nonempty(m.get("desired_model").and_then(Value::as_str)));
            let wake_mode = opt_nonempty(m.get("wake_mode").and_then(Value::as_str));
            let last_read_seq = m.get("last_read_seq").and_then(Value::as_u64);
            members.push(RawMember { name: name.clone(), conversation_id, role, model, wake_mode, last_read_seq, killed, stopped });
        }
    }
    members.sort_by(|a, b| {
        (a.role != "coordinator").cmp(&(b.role != "coordinator")).then_with(|| a.name.cmp(&b.name))
    });
    Some(ParsedRoster { title, members })
}

fn parse_plan(text: &str) -> Option<ParsedPlan> {
    let v: Value = serde_json::from_str(text).ok()?;
    let obj = v.as_object()?;
    let goal = obj.get("goal").and_then(Value::as_object);
    let goal_title = goal.and_then(|g| opt_nonempty(g.get("title").and_then(Value::as_str)));
    let goal_line = goal.and_then(|g| opt_nonempty(g.get("line").and_then(Value::as_str)));
    let mut tasks = HashMap::new();
    if let Some(map) = obj.get("tasks").and_then(Value::as_object) {
        for (k, val) in map {
            if let Some(s) = opt_nonempty(val.as_str()) {
                tasks.insert(k.clone(), s);
            }
        }
    }
    let mut threads = Vec::new();
    if let Some(arr) = obj.get("threads").and_then(Value::as_array) {
        for item in arr {
            let Some(t) = item.as_object() else { continue };
            let id = opt_nonempty(t.get("id").and_then(Value::as_str)).unwrap_or_default();
            let title = opt_nonempty(t.get("title").and_then(Value::as_str)).unwrap_or_default();
            let goal = opt_nonempty(t.get("goal").and_then(Value::as_str)).unwrap_or_default();
            let ttasks = t
                .get("tasks")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|x| opt_nonempty(x.as_str())).collect())
                .unwrap_or_default();
            if !id.is_empty() || !title.is_empty() {
                threads.push(SwarmThreadInfo { id, title, goal, tasks: ttasks });
            }
        }
    }
    Some(ParsedPlan { goal_title, goal_line, tasks, threads })
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

fn extract_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (idx, &(pos, ch)) in chars.iter().enumerate() {
        if ch != '@' {
            continue;
        }
        if idx > 0 && is_name_char(chars[idx - 1].1) {
            continue;
        }
        let rest = &text[pos + ch.len_utf8()..];
        let name: String = rest.chars().take_while(|&c| is_name_char(c)).collect();
        if !name.is_empty() {
            let lower = name.to_ascii_lowercase();
            if !out.contains(&lower) {
                out.push(lower);
            }
        }
    }
    out
}

fn member_mentioned(mentions: &[String], name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if mentions.iter().any(|m| m == &lower) {
        return true;
    }
    if let Some((prefix, digits)) = lower.rsplit_once('-') {
        if !prefix.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return mentions.iter().any(|m| m == prefix);
        }
    }
    false
}

fn leading_tag(text: &str) -> Option<&'static str> {
    let mut rest = text.trim_start();
    // Skip leading `@recipient` tokens (e.g. `@coordinator [done] ...`).
    while let Some(after_at) = rest.strip_prefix('@') {
        let len: usize = after_at.chars().take_while(|&c| is_name_char(c) || c == '#').map(char::len_utf8).sum();
        if len == 0 {
            break;
        }
        rest = after_at[len..].trim_start();
    }
    for (marker, tag) in [("[done]", "done"), ("[stall]", "stall")] {
        if let Some(after) = rest.strip_prefix(marker) {
            if after.is_empty() || after.starts_with(char::is_whitespace) || after.starts_with(':') {
                return Some(tag);
            }
        }
    }
    None
}

fn parse_board_time(raw: &str) -> Option<i64> {
    parse_local_secs(raw).or_else(|| parse_iso8601_secs(raw))
}

fn parse_board(bytes: &[u8]) -> ParsedBoard {
    let mut head_seq = 0u64;
    let mut posts = Vec::new();
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = std::str::from_utf8(raw_line).ok().map(str::trim).unwrap_or("");
        if line.is_empty() {
            continue;
        }
        // Tolerate torn final lines (or corrupted lines) cleanly.
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(obj) = v.as_object() else { continue };
        let seq = obj.get("seq").and_then(Value::as_u64).unwrap_or(0);
        if seq > head_seq {
            head_seq = seq;
        }
        // Exclude channel control messages from posts and counts.
        if obj.get("control").is_some_and(Value::is_object) {
            continue;
        }
        let agent = opt_nonempty(obj.get("agent").and_then(Value::as_str)).unwrap_or_default();
        let text_raw = obj.get("text").and_then(Value::as_str).unwrap_or("");
        let channel = opt_nonempty(obj.get("channel").and_then(Value::as_str)).filter(|c| c != "main");
        let kind = opt_nonempty(obj.get("kind").and_then(Value::as_str));
        let mentions = extract_mentions(text_raw);
        let lead = leading_tag(text_raw);
        let tag = if kind.as_deref() == Some("brief") {
            Some("brief".to_owned())
        } else {
            lead.map(str::to_owned)
        };
        let bare_done = text_raw.trim_start().starts_with("[done]")
            && (text_raw.trim_start().len() == 6 || text_raw.trim_start()[6..].starts_with(char::is_whitespace))
            && mentions.is_empty();
        let time = opt_nonempty(obj.get("time").and_then(Value::as_str));
        let at = time.as_deref().and_then(parse_board_time);
        let text = one_line(text_raw, POST_TEXT_MAX);
        posts.push(RawPost { seq, agent, channel, kind, tag, mentions, bare_done, text, time, at });
    }
    ParsedBoard { head_seq, posts }
}

fn read_board_cached(store: &Path, path: &Path) -> ParsedBoard {
    if !within_brain(store, path, true) {
        if let Ok(mut c) = cache().lock() {
            c.boards.remove(path);
        }
        return ParsedBoard::default();
    }
    let Ok(meta) = fs::metadata(path) else { return ParsedBoard::default() };
    if !meta.is_file() {
        return ParsedBoard::default();
    }
    let stamp = stamp_of(&meta);
    if let Ok(c) = cache().lock() {
        if let Some(hit) = c.boards.get(path) {
            if hit.stamp == stamp {
                return hit.data.clone();
            }
        }
    }
    let Ok(bytes) = fs::read(path) else {
        return cache().lock().ok().and_then(|c| c.boards.get(path).map(|h| h.data.clone())).unwrap_or_default();
    };
    let data = parse_board(&bytes);
    if let Ok(mut c) = cache().lock() {
        trim_cache(&mut c.boards, BOARD_CACHE_CAP);
        c.boards.insert(path.to_path_buf(), CachedBoard { stamp, data: data.clone() });
    }
    data
}

// ---------------------------------------------------------------------------
// Member transcript EOF tail-reading & background command tracking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct LastStep {
    kind: String,
    status: String,
    error: String,
}

#[derive(Debug, Clone)]
struct RawTranscript {
    mtime_secs: i64,
    torn_tail: bool,
    ended: bool,
    parked_in_wait: bool,
    asked_question: bool,
    reply_asks_question: bool,
    activity: Option<String>,
    last: Option<LastStep>,
    bg_commands: Vec<(String, String)>,
}

fn unquote_arg(v: Option<&Value>) -> String {
    let Some(val) = v else { return String::new() };
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
                serde_json::from_str::<String>(t).unwrap_or_else(|_| t[1..t.len() - 1].to_owned())
            } else {
                t.to_owned()
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn clean_label(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '`' || (c == '*' && chars.peek() == Some(&'*')) {
            if c == '*' {
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    one_line(&out, max)
}

fn basename_any(path: &str) -> &str {
    path.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or(path)
}

fn describe_tool_call(tc: &Value) -> Option<String> {
    let name = tc.get("name").and_then(Value::as_str)?.trim();
    if name.is_empty() {
        return None;
    }
    match name {
        "swarm_wait" => return Some("Waiting for posts".to_owned()),
        "read_board" => return Some("Reading the board".to_owned()),
        "post_message" => return Some("Posting to the board".to_owned()),
        _ => {}
    }
    let args = tc.get("args").or_else(|| tc.get("input")).and_then(Value::as_object);
    if let Some(a) = args {
        for key in ["toolSummary", "toolAction"] {
            let s = unquote_arg(a.get(key));
            if !s.is_empty() {
                return Some(clean_label(&s, 96));
            }
        }
        if name == "update_focus" {
            let s = unquote_arg(a.get("focus"));
            if !s.is_empty() {
                return Some(clean_label(&s, 96));
            }
        }
        for key in ["Path", "AbsolutePath", "TargetFile", "file_path", "path"] {
            let p = unquote_arg(a.get(key));
            if !p.is_empty() {
                let verb = match name {
                    "read_file" | "view" => Some("Read"),
                    "write_file" => Some("Write"),
                    "edit_file" => Some("Edit"),
                    _ => None,
                };
                if let Some(v) = verb {
                    return Some(format!("{v} {}", basename_any(&p)));
                }
            }
        }
        if (name == "code_search" || name == "search_web") && a.get("Query").or_else(|| a.get("query")).is_some() {
            let q = unquote_arg(a.get("Query").or_else(|| a.get("query")));
            if !q.is_empty() {
                return Some(clean_label(&format!("Search {q}"), 96));
            }
        }
        if name == "swarm" {
            let action = unquote_arg(a.get("action"));
            let target = unquote_arg(a.get("name"));
            if !action.is_empty() {
                return Some(clean_label(&format!("swarm {action} {target}"), 96));
            }
        }
    }
    Some(name.to_owned())
}

fn thinking_heading(thinking: &str) -> Option<String> {
    let mut last = None;
    for line in thinking.lines() {
        let t = line.trim();
        if let Some(inner) = t.strip_prefix("**").and_then(|s| s.strip_suffix("**")) {
            let h = inner.trim();
            if h.len() >= 3 && h.len() <= 96 && !h.contains('*') {
                last = Some(clean_label(h, 96));
            }
        }
    }
    last
}

fn is_ui_only_system_message(step: &Value) -> bool {
    let empty_content = match step.get("content") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    };
    let empty_media = step.get("media").and_then(Value::as_array).is_none_or(Vec::is_empty);
    let no_err = step.get("error").and_then(Value::as_str).is_none_or(str::is_empty);
    step.get("type").and_then(Value::as_str) == Some("SYSTEM_MESSAGE")
        && step.get("source").and_then(Value::as_str) == Some("SYSTEM_SDK")
        && step.get("status").and_then(Value::as_str) == Some("DONE")
        && no_err
        && empty_content
        && empty_media
}

fn parse_bg_task_id(content: &str) -> Option<String> {
    let after = content.split_once(BACKGROUND_TASK_MARKER)?.1;
    let id: String = after.chars().take_while(|c| !c.is_whitespace()).collect();
    (!id.is_empty()).then_some(id)
}

fn parse_stop_from_message(sender: &str, content: &str) -> (bool, Option<String>) {
    let all = sender == "system"
        && (content.starts_with("[Notice] All your background tasks have been stopped")
            || content.starts_with("[Notice] All your subagents and background tasks have been stopped"));
    let task_id = if !sender.is_empty() && content.starts_with(&format!("Task id \"{sender}\" ")) {
        Some(sender.to_owned())
    } else {
        None
    };
    (all, task_id)
}

fn parse_stop_from_system_step(content: &str) -> (bool, Option<String>) {
    let body = if content.starts_with("The following is a <SYSTEM_MESSAGE>") {
        content.find(SYSTEM_MSG_TAG).map_or(content, |i| &content[i + SYSTEM_MSG_TAG.len()..])
    } else {
        content
    };
    let Some(rest) = body.strip_prefix("[Message] ") else { return (false, None) };
    let rest = if let Some(after) = rest.strip_prefix("timestamp=") {
        after.split_once(' ').map_or(rest, |(_, r)| r)
    } else {
        rest
    };
    let Some(after_sender) = rest.strip_prefix("sender=") else { return (false, None) };
    let Some((sender, after_sp)) = after_sender.split_once(' ') else { return (false, None) };
    let rest = if let Some(after_prio) = after_sp.strip_prefix("priority=") {
        after_prio.split_once(' ').map_or(after_sp, |(_, r)| r)
    } else {
        after_sp
    };
    let Some(msg_content) = rest.strip_prefix("content=") else { return (false, None) };
    parse_stop_from_message(sender, msg_content)
}

fn extract_background_commands(steps: &[Value]) -> Vec<(String, String)> {
    let mut running: Vec<(String, String)> = Vec::new();
    let mut calls: &[Value] = &[];
    let mut planner_idx: Option<i64> = None;
    let mut result_pos = 0usize;
    for step in steps {
        match step.get("type").and_then(Value::as_str) {
            Some("PLANNER_RESPONSE") => {
                calls = step.get("tool_calls").and_then(Value::as_array).map_or(&[], Vec::as_slice);
                planner_idx = step.get("step_index").and_then(Value::as_i64);
                result_pos = 0;
            }
            Some("GENERIC") => {
                let idx = match (planner_idx, step.get("step_index").and_then(Value::as_i64)) {
                    (Some(pi), Some(si)) if si > pi => (si - pi - 1) as usize,
                    _ => result_pos,
                };
                result_pos += 1;
                let call = calls.get(idx);
                let call_name = call.and_then(|c| c.get("name")).and_then(Value::as_str).unwrap_or("");
                let call_args = call.and_then(|c| c.get("args").or_else(|| c.get("input"))).and_then(Value::as_object);
                let status = step.get("status").and_then(Value::as_str).unwrap_or("");
                if call_name == "manage_task"
                    && status == "DONE"
                    && call_args.is_some_and(|a| unquote_arg(a.get("Action")) == "kill")
                {
                    let killed = call_args.map(|a| unquote_arg(a.get("TaskId"))).unwrap_or_default();
                    if !killed.is_empty() {
                        running.retain(|(id, _)| id != &killed && !id.ends_with(&format!("/{killed}")));
                    }
                }
                if status == "RUNNING" && call_name == "run_command" {
                    let is_daemon = call_args.is_some_and(|a| unquote_arg(a.get("IsDaemon")) == "true");
                    if !is_daemon {
                        let content = step.get("content").and_then(Value::as_str).unwrap_or("");
                        if let Some(tid) = parse_bg_task_id(content) {
                            let label = call.and_then(describe_tool_call).unwrap_or_else(|| "run_command".to_owned());
                            running.retain(|(id, _)| id != &tid);
                            running.push((tid, label));
                        }
                    }
                }
            }
            Some("SYSTEM_MESSAGE") => {
                let content = step.get("content").and_then(Value::as_str).unwrap_or("");
                if content.contains(TASKS_STOPPED_PREFIX) || content.contains("Task id \"") {
                    let (all, tid) = parse_stop_from_system_step(content);
                    if all {
                        running.clear();
                    }
                    if let Some(t) = tid {
                        running.retain(|(id, _)| id != &t);
                    }
                }
            }
            _ => {}
        }
    }
    running
}

fn filter_undelivered_stops(store: &Path, conv_id: &str, commands: &[(String, String)]) -> Vec<(String, String)> {
    if commands.is_empty() {
        return Vec::new();
    }
    let Some(msg_dir) = brain_dir(store, conv_id).map(|d| d.join(".system_generated").join("messages")) else {
        return commands.to_vec();
    };
    let undelivered = msg_dir.join("undelivered");
    if !within_brain(store, &undelivered, false) {
        return commands.to_vec();
    }
    let mut active: Vec<(String, String)> = commands.to_vec();
    for id in read_dir_names(&undelivered) {
        if id.is_empty() || id.starts_with('.') || id.contains('/') || id.contains('\\') {
            continue;
        }
        let path = msg_dir.join(format!("{id}.json"));
        if !within_brain(store, &path, true) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else { continue };
        if meta.len() > UNDELIVERED_MSG_MAX_BYTES {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        let sender = v.get("sender").and_then(Value::as_str).unwrap_or("");
        let content = v.get("content").and_then(Value::as_str).unwrap_or("");
        let (all, tid) = parse_stop_from_message(sender, content);
        if all {
            return Vec::new();
        }
        if let Some(t) = tid {
            active.retain(|(cid, _)| cid != &t);
            if active.is_empty() {
                return Vec::new();
            }
        }
    }
    active
}

fn reply_asks_question(text: &str) -> bool {
    let mut in_fence = false;
    let mut in_details = false;
    let mut kept = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let low = t.to_ascii_lowercase();
        if low.starts_with("<details") {
            in_details = !low.contains("</details>");
            continue;
        }
        if in_details {
            if low.contains("</details>") {
                in_details = false;
            }
            continue;
        }
        if t.starts_with('>') || t.starts_with('|') || t.starts_with('#') || t.is_empty() {
            continue;
        }
        // Strip inline code and double-quoted segments so literal `?` inside them does not trigger.
        let mut plain = String::with_capacity(t.len());
        let (mut in_tick, mut in_dquote) = (false, false);
        for c in t.chars() {
            if c == '`' && !in_dquote {
                in_tick = !in_tick;
                continue;
            }
            if (c == '"' || c == '“' || c == '”') && !in_tick {
                in_dquote = !in_dquote;
                continue;
            }
            if !in_tick && !in_dquote {
                plain.push(c);
            }
        }
        let cleaned = plain.trim_start_matches(|c: char| c.is_whitespace() || c == '*' || c == '-').trim();
        if !cleaned.is_empty() && !cleaned.contains("http://") && !cleaned.contains("https://") {
            kept.push(cleaned.to_owned());
        }
    }
    kept.iter().rev().find(|s| !s.is_empty()).is_some_and(|last| last.len() > 3 && last.ends_with('?'))
}

fn summarize_transcript_bytes(bytes: &[u8], mtime_secs: i64, is_partial: bool) -> Option<RawTranscript> {
    let mut parsed = Vec::new();
    let mut torn_tail = false;
    let ends_with_nl = bytes.ends_with(b"\n");
    let parts: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
    for (idx, raw) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        let line = std::str::from_utf8(raw).ok().map(str::trim).unwrap_or("");
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(v) if v.is_object() => parsed.push(v),
            _ if is_last && !ends_with_nl => torn_tail = true,
            _ => {}
        }
    }
    let mut last: Option<LastStep> = None;
    let mut activity: Option<String> = None;
    let mut bounded = !is_partial;
    for step in parsed.iter().rev() {
        if is_ui_only_system_message(step) {
            continue;
        }
        if last.is_none() {
            last = Some(LastStep {
                kind: step.get("type").and_then(Value::as_str).unwrap_or("").to_owned(),
                status: step.get("status").and_then(Value::as_str).unwrap_or("").to_owned(),
                error: step.get("error").and_then(Value::as_str).map(|s| clean_label(s, DETAIL_MAX)).unwrap_or_default(),
            });
        }
        match step.get("type").and_then(Value::as_str) {
            Some("USER_INPUT") => {
                bounded = true;
                break;
            }
            Some("PLANNER_RESPONSE") => {
                let calls = step.get("tool_calls").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
                if calls.iter().any(|tc| tc.get("name").and_then(Value::as_str) == Some("swarm_wait")) {
                    bounded = true;
                    break;
                }
                if activity.is_none() {
                    let tool_label = calls.iter().filter_map(describe_tool_call).next_back();
                    activity = tool_label.or_else(|| step.get("thinking").and_then(Value::as_str).and_then(thinking_heading));
                    if activity.is_some() {
                        bounded = true;
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    if !bounded {
        return None;
    }

    // Determine whether the current turn has ended.
    let mut ended = false;
    let mut parked_in_wait = false;
    let mut asked_question = false;
    let mut reply_ask = false;
    if !torn_tail {
        let mut results: Vec<&Value> = Vec::new();
        for step in parsed.iter().rev() {
            if is_ui_only_system_message(step) {
                continue;
            }
            match step.get("type").and_then(Value::as_str) {
                Some("GENERIC") => results.push(step),
                Some("PLANNER_RESPONSE") => {
                    let calls = step.get("tool_calls").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
                    if calls.is_empty() {
                        if results.is_empty() {
                            ended = true;
                            let content = step.get("content").and_then(Value::as_str).unwrap_or("");
                            reply_ask = reply_asks_question(content);
                        }
                    } else if calls.iter().any(|c| c.get("name").and_then(Value::as_str) == Some("ask_question"))
                        && results.is_empty()
                    {
                        ended = true;
                        asked_question = true;
                    } else if let Some(wait_idx) =
                        calls.iter().position(|c| c.get("name").and_then(Value::as_str) == Some("swarm_wait"))
                    {
                        // `results` was pushed in reverse order (newest first).
                        results.reverse();
                        if results.len() >= calls.len()
                            && results.get(wait_idx).and_then(|r| r.get("status")).and_then(Value::as_str)
                                == Some("DONE")
                        {
                            ended = true;
                            parked_in_wait = true;
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
    }

    let bg_commands = if ended && !asked_question && !reply_ask {
        extract_background_commands(&parsed)
    } else {
        Vec::new()
    };

    Some(RawTranscript {
        mtime_secs,
        torn_tail,
        ended,
        parked_in_wait,
        asked_question,
        reply_asks_question: reply_ask,
        activity,
        last,
        bg_commands,
    })
}

fn read_transcript_tail(store: &Path, conv_id: &str) -> Option<RawTranscript> {
    let path = brain_dir(store, conv_id)?.join(".system_generated").join("logs").join("transcript.jsonl");
    if !within_brain(store, &path, true) {
        if let Ok(mut c) = cache().lock() {
            c.transcripts.remove(&path);
        }
        return None;
    }
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let stamp = stamp_of(&meta);
    if let Ok(c) = cache().lock() {
        if let Some(hit) = c.transcripts.get(&path) {
            if hit.stamp == stamp {
                return Some(hit.data.clone());
            }
        }
    }
    let mtime_secs = sys_time_secs(stamp.modified);
    let mut file = File::open(&path).ok()?;
    let mut data = None;
    let mut window = TRANSCRIPT_TAIL_INITIAL;
    loop {
        let len = stamp.len;
        let read_full = len <= window;
        let start = if read_full { 0 } else { len - window };
        if file.seek(SeekFrom::Start(start)).is_err() {
            break;
        }
        let mut buf = Vec::new();
        if (&mut file).take(len - start).read_to_end(&mut buf).is_err() {
            break;
        }
        let slice = if read_full {
            &buf[..]
        } else if let Some(nl) = buf.iter().position(|&b| b == b'\n') {
            &buf[nl + 1..]
        } else {
            &[][..]
        };
        if !slice.is_empty() {
            if let Some(parsed) = summarize_transcript_bytes(slice, mtime_secs, !read_full) {
                data = Some(parsed);
                break;
            }
        }
        if read_full || window >= TRANSCRIPT_TAIL_MAX {
            // Best-effort parse without requiring a turn boundary inside the 2 MB cap.
            if !slice.is_empty() {
                data = summarize_transcript_bytes(slice, mtime_secs, false);
            }
            break;
        }
        window = (window * 2).min(TRANSCRIPT_TAIL_MAX);
    }
    if let Some(ref parsed) = data {
        if let Ok(mut c) = cache().lock() {
            trim_cache(&mut c.transcripts, TRANSCRIPT_CACHE_CAP);
            c.transcripts.insert(path, CachedTranscript { stamp, data: parsed.clone() });
        }
    }
    data
}

fn is_quota_text(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    if low.contains("resource_exhausted")
        || low.contains("quota")
        || low.contains("exhausted your capacity")
        || low.contains("rate limit")
        || low.contains("rate-limit")
        || low.contains("rate_limit")
    {
        return true;
    }
    low.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| tok == "429")
}

// ---------------------------------------------------------------------------
// Public API: reverse worker index & swarm summary/detail loaders
// ---------------------------------------------------------------------------

pub fn worker_index(stores: &[PathBuf]) -> HashMap<String, SwarmWorkerLink> {
    let mut out: HashMap<String, (Stamp, SwarmWorkerLink)> = HashMap::new();
    for store in stores {
        for coord_id in list_candidate_ids(store) {
            let Some(sdir) = swarm_dir(store, &coord_id) else { continue };
            let mpath = sdir.join("members.json");
            if !within_brain(store, &mpath, true) {
                continue;
            }
            let Ok(meta) = fs::metadata(&mpath) else { continue };
            let stamp = stamp_of(&meta);
            let Some(roster) = read_json_cached(store, &mpath, u64::MAX, |c| &mut c.rosters, parse_roster) else {
                continue;
            };
            for m in roster.members {
                if m.conversation_id.is_empty() || m.conversation_id == coord_id || m.role == "coordinator" {
                    continue;
                }
                let link = SwarmWorkerLink {
                    store: store.clone(),
                    coordinator_id: coord_id.clone(),
                    member_name: m.name,
                    role: m.role,
                    killed: m.killed,
                };
                let replace = match out.get(&m.conversation_id) {
                    None => true,
                    Some((prev_stamp, prev_link)) => {
                        stamp.modified > prev_stamp.modified
                            || (stamp.modified == prev_stamp.modified && coord_id < prev_link.coordinator_id)
                    }
                };
                if replace {
                    out.insert(m.conversation_id, (stamp, link));
                }
            }
        }
    }
    out.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

pub fn coordinator_of(stores: &[PathBuf], conversation_id: &str) -> Option<SwarmWorkerLink> {
    if conversation_id.is_empty() {
        return None;
    }
    worker_index(stores).remove(conversation_id)
}

pub fn is_active(summary: &SwarmSummary) -> bool {
    summary.state == "active"
}

struct BuiltSwarm {
    summary: SwarmSummary,
    detail: SwarmDetail,
}

fn build_swarm(store: &Path, coord_id: &str, post_limit: usize, now_secs: i64) -> Option<BuiltSwarm> {
    let sdir = swarm_dir(store, coord_id)?;
    let anchor = read_json_cached(store, &sdir.join("swarm.json"), 16 * 1024, |c| &mut c.anchors, parse_anchor);
    let roster = read_json_cached(store, &sdir.join("members.json"), u64::MAX, |c| &mut c.rosters, parse_roster);

    // Handle remote anchor (swarm.json with backend != "local" and no local members.json).
    if roster.is_none() {
        let anc = anchor.filter(|a| a.remote)?;
        let summary = SwarmSummary {
            title: None,
            goal: None,
            state: "waiting".to_owned(),
            remote: true,
            workers: 0,
            working: 0,
            waiting: 0,
            done: 0,
            killed: 0,
            attention: 0,
            posts: 0,
            head_seq: 0,
            latest: None,
        };
        let detail = SwarmDetail {
            title: None,
            goal_title: None,
            goal_line: None,
            state: "waiting".to_owned(),
            remote: true,
            backend: Some(anc.backend),
            created_at: anc.created_at,
            counts: SwarmCounts { workers: 0, working: 0, waiting: 0, done: 0, killed: 0, attention: 0, total_members: 0 },
            threads: Vec::new(),
            members: Vec::new(),
            posts: Vec::new(),
            head_seq: 0,
            posts_total: 0,
        };
        return Some(BuiltSwarm { summary, detail });
    }

    let roster = roster?;
    let remote = anchor.as_ref().is_some_and(|a| a.remote);
    let backend = anchor.as_ref().map(|a| a.backend.clone());
    let created_at = anchor.as_ref().and_then(|a| a.created_at.clone());
    let plan = read_json_cached(store, &sdir.join("plan.json"), PLAN_MAX_BYTES, |c| &mut c.plans, parse_plan);
    let board = read_board_cached(store, &sdir.join("board.jsonl"));

    let coord_name = roster.members.iter().find(|m| m.role == "coordinator").map(|m| m.name.as_str()).unwrap_or("coordinator");
    let mut last_post_seq: HashMap<&str, u64> = HashMap::new();
    let mut worker_done: HashSet<&str> = HashSet::new();
    let mut has_bare_coord_done = false;
    let member_names: Vec<&str> = roster.members.iter().map(|m| m.name.as_str()).collect();

    for p in &board.posts {
        let entry = last_post_seq.entry(p.agent.as_str()).or_insert(0);
        if p.seq > *entry {
            *entry = p.seq;
        }
        if p.agent == coord_name && p.bare_done {
            has_bare_coord_done = true;
        }
        if p.kind.as_deref() == Some("brief") {
            has_bare_coord_done = false;
            for &mn in &member_names {
                if member_mentioned(&p.mentions, mn) {
                    worker_done.remove(mn);
                }
            }
        }
        if p.tag.as_deref() == Some("done") && p.agent != coord_name {
            worker_done.insert(p.agent.as_str());
        }
    }

    let mut members = Vec::with_capacity(roster.members.len());
    let mut coord_working = false;
    let mut coord_needs_user = false;
    let mut coord_parked_in_wait = false;
    let mut coord_last_read = 0u64;
    let mut coord_alive = false;
    let mut any_task_working = false;
    let mut any_stuck = false;
    let mut task_workers = 0usize;
    let mut working_cnt = 0usize;
    let mut waiting_cnt = 0usize;
    let mut done_cnt = 0usize;
    let mut killed_cnt = 0usize;
    let mut attention_cnt = 0usize;
    let mut all_task_workers_finished_or_done = true;

    for m in &roster.members {
        let is_coord = m.role == "coordinator";
        let is_role = is_role_worker(&m.role);
        let is_task_worker = !is_coord && !is_role;
        let last_seq = last_post_seq.get(m.name.as_str()).copied().filter(|&s| s > 0);
        let task = plan.as_ref().and_then(|p| p.tasks.get(&m.name).cloned());
        let done_flag = !is_coord && worker_done.contains(m.name.as_str());

        let (phase, attention, doing, is_parked_wait, is_needs_user) = if m.killed {
            ("killed".to_owned(), None, None, false, false)
        } else if m.stopped {
            ("stopped".to_owned(), None, None, false, false)
        } else {
            let tr = (!m.conversation_id.is_empty()).then(|| read_transcript_tail(store, &m.conversation_id)).flatten();
            let active_bg = tr
                .as_ref()
                .map(|t| filter_undelivered_stops(store, &m.conversation_id, &t.bg_commands))
                .unwrap_or_default();
            let has_bg = !active_bg.is_empty();
            let bg_label = active_bg.last().map(|(_, l)| l.clone());

            let failure = tr.as_ref().and_then(|t| {
                let last = t.last.as_ref()?;
                let model_err = last.kind == "ERROR_MESSAGE";
                let settled_err = last.status == "ERROR" && now_secs.saturating_sub(t.mtime_secs) >= STEP_ERROR_SETTLE_SECS;
                if !model_err && !settled_err {
                    return None;
                }
                let detail = if last.error.is_empty() {
                    if model_err { "model error".to_owned() } else { "step failed".to_owned() }
                } else {
                    last.error.clone()
                };
                let ph = if is_quota_text(&detail) { "quota" } else { "error" };
                Some((ph.to_owned(), detail))
            });

            if let Some((ph, detail)) = failure {
                (ph, Some(detail), tr.and_then(|t| t.activity), false, false)
            } else {
                let (is_working, parked, needs_u, act, mtime_secs) = match &tr {
                    Some(t) => {
                        let w = has_bg || !t.ended || t.torn_tail;
                        let act = bg_label.or_else(|| if w { t.activity.clone() } else { None });
                        (w, !w && t.parked_in_wait, !w && (t.asked_question || t.reply_asks_question), act, t.mtime_secs)
                    }
                    None => {
                        let w = !matches!(m.wake_mode.as_deref(), Some("mentions" | "anything"));
                        (w, matches!(m.wake_mode.as_deref(), Some("mentions" | "anything")), false, None, 0)
                    }
                };
                if is_working {
                    if !has_bg && mtime_secs > 0 && now_secs.saturating_sub(mtime_secs) > STUCK_SECS {
                        ("stuck".to_owned(), Some("no progress for >10m".to_owned()), act, false, false)
                    } else {
                        ("working".to_owned(), None, act, false, false)
                    }
                } else if is_task_worker && done_flag {
                    ("done".to_owned(), None, None, parked, needs_u)
                } else {
                    ("waiting".to_owned(), None, None, parked, needs_u)
                }
            }
        };

        if matches!(phase.as_str(), "error" | "quota" | "stuck") {
            attention_cnt += 1;
        }
        if is_coord {
            coord_alive = !m.killed && !m.stopped;
            coord_last_read = m.last_read_seq.unwrap_or(0);
            coord_working = phase == "working";
            coord_needs_user = is_needs_user || phase == "stuck";
            if phase == "stuck" {
                any_stuck = true;
            }
            coord_parked_in_wait = is_parked_wait;
        } else if is_task_worker {
            task_workers += 1;
            match phase.as_str() {
                "working" => {
                    working_cnt += 1;
                    any_task_working = true;
                    all_task_workers_finished_or_done = false;
                }
                "stuck" => {
                    any_stuck = true;
                    all_task_workers_finished_or_done = false;
                }
                "waiting" => {
                    waiting_cnt += 1;
                    all_task_workers_finished_or_done = false;
                }
                "done" => {
                    done_cnt += 1;
                }
                "killed" | "stopped" => {
                    killed_cnt += 1;
                }
                _ => {
                    // error / quota
                    all_task_workers_finished_or_done = false;
                }
            }
        }

        members.push(SwarmMemberInfo {
            name: m.name.clone(),
            conversation_id: m.conversation_id.clone(),
            role: m.role.clone(),
            phase,
            attention,
            model: m.model.clone(),
            wake_mode: m.wake_mode.clone(),
            task,
            doing,
            last_post_seq: last_seq,
            last_read_seq: m.last_read_seq,
            done: done_flag,
            killed: m.killed,
        });
    }

    let coord_has_foreign_unread = coord_alive
        && board.posts.iter().any(|p| p.seq > coord_last_read && p.agent != coord_name);
    let state = if coord_working || any_task_working || coord_has_foreign_unread {
        "active"
    } else if coord_needs_user || any_stuck {
        "needs_user"
    } else if !coord_parked_in_wait && (has_bare_coord_done || (task_workers > 0 && all_task_workers_finished_or_done)) {
        "done"
    } else {
        "waiting"
    };

    if state == "done" {
        if let Some(cm) = members.iter_mut().find(|m| m.role == "coordinator" && m.phase == "waiting") {
            cm.phase = "done".to_owned();
            cm.done = true;
        }
    }

    let latest = board.posts.last().map(|p| SwarmLatestPost {
        seq: p.seq,
        agent: p.agent.clone(),
        text: clip_chars(&p.text, LATEST_TEXT_MAX),
        tag: p.tag.clone(),
        time: p.time.clone(),
        at: p.at,
    });
    let goal_title = plan.as_ref().and_then(|p| p.goal_title.clone());
    let goal_line = plan.as_ref().and_then(|p| p.goal_line.clone());
    let goal = goal_line.clone().or_else(|| goal_title.clone());
    let counts = SwarmCounts {
        workers: task_workers,
        working: working_cnt,
        waiting: waiting_cnt,
        done: done_cnt,
        killed: killed_cnt,
        attention: attention_cnt,
        total_members: members.len(),
    };
    let posts_total = board.posts.len();
    let posts_start = posts_total.saturating_sub(post_limit);
    let posts = board.posts[posts_start..]
        .iter()
        .map(|p| SwarmPostInfo {
            seq: p.seq,
            agent: p.agent.clone(),
            channel: p.channel.clone(),
            kind: p.kind.clone(),
            tag: p.tag.clone(),
            mentions: p.mentions.clone(),
            text: p.text.clone(),
            time: p.time.clone(),
            at: p.at,
        })
        .collect();

    let summary = SwarmSummary {
        title: roster.title.clone(),
        goal,
        state: state.to_owned(),
        remote,
        workers: counts.workers,
        working: counts.working,
        waiting: counts.waiting,
        done: counts.done,
        killed: counts.killed,
        attention: counts.attention,
        posts: posts_total,
        head_seq: board.head_seq,
        latest,
    };
    let detail = SwarmDetail {
        title: roster.title,
        goal_title,
        goal_line,
        state: state.to_owned(),
        remote,
        backend,
        created_at,
        counts,
        threads: plan.map(|p| p.threads).unwrap_or_default(),
        members,
        posts,
        head_seq: board.head_seq,
        posts_total,
    };
    Some(BuiltSwarm { summary, detail })
}

pub fn load_summary(store: &Path, id: &str) -> Option<SwarmSummary> {
    build_swarm(store, id, 0, now_i64()).map(|b| b.summary)
}

pub fn load_summary_in(stores: &[PathBuf], id: &str) -> Option<SwarmSummary> {
    stores.iter().find_map(|s| load_summary(s, id))
}

pub fn load_detail(store: &Path, id: &str, post_limit: usize) -> Option<SwarmDetail> {
    build_swarm(store, id, post_limit, now_i64()).map(|b| b.detail)
}

pub fn load_detail_in(stores: &[PathBuf], id: &str, post_limit: usize) -> Option<SwarmDetail> {
    stores.iter().find_map(|s| load_detail(s, id, post_limit))
}

// ---------------------------------------------------------------------------
// Unit tests (synthetic UUIDs & disposable tempdirs only)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const COORD: &str = "11111111-1111-4111-8111-111111111111";
    const W_WORK: &str = "22222222-2222-4222-8222-222222222222";
    const W_WAIT: &str = "33333333-3333-4333-8333-333333333333";
    const W_DONE: &str = "44444444-4444-4444-8444-444444444444";
    const W_KILL: &str = "55555555-5555-4555-8555-555555555555";
    const W_MON: &str = "66666666-6666-4666-8666-666666666666";
    const W_NAR: &str = "77777777-7777-4777-8777-777777777777";
    const W_ERR: &str = "88888888-8888-4888-8888-888888888888";
    const W_BG: &str = "99999999-9999-4999-8999-999999999999";

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn write_transcript(store: &Path, conv: &str, steps: &[Value], trailing_nl: bool) {
        let p = brain_dir(store, conv).unwrap().join(".system_generated/logs/transcript.jsonl");
        let mut s = steps.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        if trailing_nl {
            s.push('\n');
        }
        write_file(&p, &s);
    }

    #[test]
    fn validates_flat_and_qualified_ids_and_rejects_traversal() {
        let store = Path::new("/tmp/agy-test-store");
        assert!(brain_dir(store, COORD).is_some());
        assert!(brain_dir(store, "coord_1").is_some());
        assert!(brain_dir(store, "v1/prod-1/user@example.com/conv-42").is_some());
        assert!(brain_dir(store, "v2/prod/agent/hint_9/leaf-1").is_some());

        for bad in [
            "", ".", "..", "../escape", "a/../b", "v1/realm/actor/../leaf",
            "v1/realm/a..b/leaf", "v1/realm/actor", "v3/a/b/c",
            "v1/realm/actor/leaf/", "/v1/realm/actor/leaf",
            "a\\b", "bad\0id", "v2/realm/actor/hint", "v2/r/a/h/l/extra",
        ] {
            assert!(brain_dir(store, bad).is_none(), "expected rejection for {bad:?}");
        }
    }

    #[test]
    fn detects_remote_anchor_without_members_json() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        write_file(
            &sdir.join("swarm.json"),
            &json!({"backend": "remote-db", "swarm_id": COORD, "db": "team", "created_at": "2026-12-20T10:00:00Z"}).to_string(),
        );
        let summary = load_summary(store, COORD).unwrap();
        assert!(summary.remote);
        assert_eq!(summary.state, "waiting");
        assert_eq!(summary.workers, 0);
        assert!(!is_active(&summary));

        let detail = load_detail(store, COORD, 20).unwrap();
        assert!(detail.remote);
        assert_eq!(detail.backend.as_deref(), Some("remote-db"));
        assert_eq!(detail.created_at.as_deref(), Some("2026-12-20T10:00:00Z"));
    }

    #[test]
    fn classifies_roles_phases_control_events_torn_lines_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        write_file(
            &sdir.join("swarm.json"),
            &json!({"version": 1, "backend": "local", "swarm_id": COORD, "created_at": "2026-12-20T10:00:00Z"}).to_string(),
        );
        write_file(
            &sdir.join("members.json"),
            &json!({
                "title": "Synthetic Swarm",
                "members": {
                    "coordinator": {"conversation_id": COORD, "role": "coordinator", "model": "m-coord", "wake_mode": "mentions", "last_read_seq": 4, "killed": false, "phase": "RUNNING", "desired_state": "RUNNING"},
                    "parser": {"conversation_id": W_WORK, "role": "worker", "model": "m-w", "wake_mode": "working", "last_read_seq": 1, "killed": false, "phase": "RUNNING", "desired_state": "RUNNING"},
                    "auditor": {"conversation_id": W_WAIT, "role": "worker", "model": "m-w", "wake_mode": "mentions", "last_read_seq": 3, "killed": false, "phase": "RUNNING", "desired_state": "RUNNING"},
                    "docs": {"conversation_id": W_DONE, "role": "worker", "model": "m-w", "wake_mode": "mentions", "last_read_seq": 3, "killed": false, "phase": "RUNNING", "desired_state": "RUNNING"},
                    "old-helper": {"conversation_id": W_KILL, "role": "worker", "model": "m-w", "wake_mode": "working", "last_read_seq": 0, "killed": true, "phase": "KILLED", "desired_state": "KILLED"},
                    "monitor": {"conversation_id": W_MON, "role": "worker", "model": "m-m", "wake_mode": "anything", "last_read_seq": 4, "killed": false, "phase": "RUNNING", "desired_state": "RUNNING"},
                    "narrator-2": {"conversation_id": W_NAR, "role": "worker", "model": "m-n", "wake_mode": "anything", "last_read_seq": 4, "killed": false, "phase": "RUNNING", "desired_state": "RUNNING"},
                    "flaky": {"conversation_id": W_ERR, "role": "worker", "model": "m-e", "wake_mode": "working", "last_read_seq": 2, "killed": false, "phase": "RUNNING", "desired_state": "RUNNING"}
                }
            }).to_string(),
        );
        write_file(
            &sdir.join("plan.json"),
            &json!({
                "goal": {"title": "Build swarm parser", "line": "Parse, test, verify"},
                "tasks": {"parser": "Implement parser", "docs": "Write guide"},
                "threads": [{"id": "t-core", "title": "Core", "goal": "Read disk state", "tasks": ["parser"]}]
            }).to_string(),
        );
        let board = [
            json!({"seq": 1, "agent": "coordinator", "kind": "brief", "text": "@parser Implement the parser", "time": "2026-12-20 10:00:05"}).to_string(),
            json!({"seq": 2, "agent": "coordinator", "channel": "ops", "control": {"op": "create", "channel": "ops", "topic": "Ops"}, "text": "created #ops", "time": "2026-12-20 10:00:10"}).to_string(),
            json!({"seq": 3, "agent": "docs", "channel": "ops", "text": "@coordinator [done] Guide ready", "time": "2026-12-20 10:01:00"}).to_string(),
            json!({"seq": 4, "agent": "monitor", "text": "@coordinator [stall] checking status", "time": "2026-12-20 10:02:00"}).to_string(),
            "{\"seq\":5,\"agent\":\"parser\",\"text\":\"partial".to_owned(), // torn line
        ].join("\n");
        write_file(&sdir.join("board.jsonl"), &board);

        write_transcript(store, COORD, &[
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "content": "Start"}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "swarm_wait", "args": {"since": "4"}}]}),
            json!({"step_index": 2, "type": "GENERIC", "status": "DONE", "content": "Waiting"}),
            json!({"step_index": 3, "type": "SYSTEM_MESSAGE", "source": "SYSTEM_SDK", "status": "DONE"}),
        ], true);
        write_transcript(store, W_WORK, &[
            json!({"step_index": 0, "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "status": "DONE", "content": "brief"}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "edit_file", "args": {"Path": "\"C:\\\\repo\\\\src\\\\parser.rs\"", "toolSummary": "\"Edit parser module\""}}]}),
            json!({"step_index": 2, "type": "GENERIC", "status": "DONE", "content": "ok"}),
        ], true);
        write_transcript(store, W_WAIT, &[
            json!({"step_index": 0, "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "status": "DONE", "content": "brief"}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Parked for now."}),
        ], true);
        write_transcript(store, W_DONE, &[
            json!({"step_index": 0, "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "status": "DONE", "content": "brief"}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "swarm_wait", "args": {"since": "3"}}]}),
            json!({"step_index": 2, "type": "GENERIC", "status": "DONE", "content": "waiting"}),
        ], true);
        write_transcript(store, W_ERR, &[
            json!({"step_index": 0, "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "status": "DONE", "content": "brief"}),
            json!({"step_index": 1, "type": "ERROR_MESSAGE", "status": "ERROR", "error": "RESOURCE_EXHAUSTED: quota exceeded (429)"}),
        ], true);

        let now = now_i64();
        let built = build_swarm(store, COORD, 10, now).unwrap();
        let s = &built.summary;
        assert_eq!(s.title.as_deref(), Some("Synthetic Swarm"));
        assert_eq!(s.goal.as_deref(), Some("Parse, test, verify"));
        assert_eq!(s.state, "active");
        assert!(is_active(s));
        // Task workers: parser (working), auditor (waiting), docs (done), old-helper (killed), flaky (quota)
        // monitor & narrator-2 & coordinator are excluded from `workers`.
        assert_eq!(s.workers, 5);
        assert_eq!(s.working, 1);
        assert_eq!(s.waiting, 1);
        assert_eq!(s.done, 1);
        assert_eq!(s.killed, 1);
        assert_eq!(s.attention, 1);
        // Control seq 2 excluded; torn seq 5 skipped.
        assert_eq!(s.posts, 3);
        assert_eq!(s.head_seq, 4);
        assert_eq!(s.latest.as_ref().unwrap().seq, 4);
        assert_eq!(s.latest.as_ref().unwrap().tag.as_deref(), Some("stall"));

        let by_name: HashMap<&str, &SwarmMemberInfo> = built.detail.members.iter().map(|m| (m.name.as_str(), m)).collect();
        assert_eq!(by_name["monitor"].role, "monitor");
        assert_eq!(by_name["narrator-2"].role, "narrator");
        assert_eq!(by_name["parser"].phase, "working");
        assert_eq!(by_name["parser"].doing.as_deref(), Some("Edit parser module"));
        assert_eq!(by_name["parser"].task.as_deref(), Some("Implement parser"));
        assert_eq!(by_name["auditor"].phase, "waiting");
        assert_eq!(by_name["docs"].phase, "done");
        assert!(by_name["docs"].done);
        assert_eq!(by_name["old-helper"].phase, "killed");
        assert_eq!(by_name["flaky"].phase, "quota");
        assert!(by_name["flaky"].attention.as_deref().unwrap().contains("quota"));

        assert_eq!(built.detail.posts.len(), 3);
        assert_eq!(built.detail.posts[0].tag.as_deref(), Some("brief"));
        assert_eq!(built.detail.posts[0].mentions, vec!["parser"]);
        assert_eq!(built.detail.posts[1].channel.as_deref(), Some("ops"));
        assert_eq!(built.detail.posts[1].tag.as_deref(), Some("done"));
        assert!(built.detail.posts[1].at.is_some());

        // Reverse worker index skips coordinator and includes monitor/narrator/workers.
        let idx = worker_index(&[store.to_path_buf()]);
        assert!(!idx.contains_key(COORD));
        assert_eq!(idx[W_WORK].coordinator_id, COORD);
        assert_eq!(idx[W_WORK].member_name, "parser");
        assert_eq!(idx[W_MON].role, "monitor");
        assert!(idx[W_KILL].killed);
        assert_eq!(coordinator_of(&[store.to_path_buf()], W_NAR).unwrap().role, "narrator");
    }

    #[test]
    fn background_command_keeps_worker_working_until_undelivered_stop_lands() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        write_file(
            &sdir.join("members.json"),
            &json!({
                "title": "BG Test",
                "members": {
                    "coordinator": {"conversation_id": COORD, "role": "coordinator", "wake_mode": "mentions", "last_read_seq": 0, "killed": false},
                    "runner": {"conversation_id": W_BG, "role": "worker", "wake_mode": "mentions", "last_read_seq": 0, "killed": false}
                }
            }).to_string(),
        );
        write_transcript(store, COORD, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "swarm_wait", "args": {"since": "0"}}]}),
            json!({"step_index": 1, "type": "GENERIC", "status": "DONE", "content": "ok"}),
        ], true);
        write_transcript(store, W_BG, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"cargo test\"", "toolSummary": "\"Run tests\""}}]}),
            json!({"step_index": 1, "type": "GENERIC", "status": "RUNNING", "content": "Running background task with task id: task-42"}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Tests running in background."}),
        ], true);

        let b1 = build_swarm(store, COORD, 5, now_i64()).unwrap();
        assert_eq!(b1.summary.state, "active");
        let r1 = b1.detail.members.iter().find(|m| m.name == "runner").unwrap();
        assert_eq!(r1.phase, "working");
        assert_eq!(r1.doing.as_deref(), Some("Run tests"));

        // Drop an undelivered completion/cancel notice -> worker returns to waiting immediately.
        let mdir = brain_dir(store, W_BG).unwrap().join(".system_generated/messages");
        write_file(&mdir.join("undelivered/m1"), "");
        write_file(&mdir.join("m1.json"), &json!({"sender": "task-42", "content": "Task id \"task-42\" was cancelled."}).to_string());

        let b2 = build_swarm(store, COORD, 5, now_i64()).unwrap();
        assert_eq!(b2.summary.state, "waiting");
        let r2 = b2.detail.members.iter().find(|m| m.name == "runner").unwrap();
        assert_eq!(r2.phase, "waiting");
    }

    #[test]
    fn detects_completed_needs_user_stuck_torn_transcript_and_qualified_ids() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let qcoord = "v1/team-a/agent@host/coord-7";
        let qwork = "v1/team-a/agent@host/worker-9";
        let sdir = swarm_dir(store, qcoord).unwrap();
        write_file(
            &sdir.join("members.json"),
            &json!({
                "title": "Done Swarm",
                "members": {
                    "coordinator": {"conversation_id": qcoord, "role": "coordinator", "wake_mode": "mentions", "last_read_seq": 2, "killed": false},
                    "builder": {"conversation_id": qwork, "role": "worker", "wake_mode": "mentions", "last_read_seq": 2, "killed": false}
                }
            }).to_string(),
        );
        // Oversized/invalid plan.json is ignored gracefully.
        write_file(&sdir.join("plan.json"), "{not json");
        write_file(&sdir.join("board.jsonl"), &[
            json!({"seq": 1, "agent": "coordinator", "kind": "brief", "text": "@builder ship it", "time": "2026-12-20 12:00:00"}).to_string(),
            json!({"seq": 2, "agent": "builder", "text": "@coordinator [done] shipped", "time": "2026-12-20 12:05:00"}).to_string(),
            json!({"seq": 3, "agent": "coordinator", "text": "[done] All finished.", "time": "2026-12-20 12:06:00"}).to_string(),
        ].join("\n"));
        write_transcript(store, qcoord, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "All done."}),
        ], true);
        write_transcript(store, qwork, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Finished."}),
        ], true);

        let done = build_swarm(store, qcoord, 10, now_i64()).unwrap();
        assert_eq!(done.summary.state, "done");
        assert!(!is_active(&done.summary));
        assert!(done.detail.threads.is_empty());
        assert_eq!(coordinator_of(&[store.to_path_buf()], qwork).unwrap().coordinator_id, qcoord);

        // Coordinator asking a question with idle workers => needs_user.
        write_file(&sdir.join("board.jsonl"), &json!({"seq": 1, "agent": "coordinator", "kind": "brief", "text": "@builder start", "time": "2026-12-20 12:00:00"}).to_string());
        write_transcript(store, qcoord, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Should we proceed with rollout?"}),
        ], true);
        let nu = build_swarm(store, qcoord, 10, now_i64()).unwrap();
        assert_eq!(nu.summary.state, "needs_user");

        // Torn final line in worker transcript => working; >10m old without bg => stuck.
        write_transcript(store, qwork, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "read_file", "args": {"Path": "\"a.rs\""}}]}),
        ], true);
        let wpath = brain_dir(store, qwork).unwrap().join(".system_generated/logs/transcript.jsonl");
        let mut raw = fs::read_to_string(&wpath).unwrap();
        raw.push_str("{\"step_index\":1,\"type\":\"PLANNER");
        fs::write(&wpath, raw).unwrap();
        let active = build_swarm(store, qcoord, 10, now_i64()).unwrap();
        assert_eq!(active.summary.state, "active");
        let bm = active.detail.members.iter().find(|m| m.name == "builder").unwrap();
        assert_eq!(bm.phase, "working");

        let future = now_i64() + STUCK_SECS + 10;
        let stuck = build_swarm(store, qcoord, 10, future).unwrap();
        let sm = stuck.detail.members.iter().find(|m| m.name == "builder").unwrap();
        assert_eq!(sm.phase, "stuck");
        assert_eq!((stuck.summary.workers, stuck.summary.working, stuck.summary.attention), (1, 0, 1));
    }

    #[test]
    fn json_serialization_omits_absent_optionals_and_false_remote() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        write_file(
            &sdir.join("members.json"),
            &json!({"members": {"coordinator": {"conversation_id": COORD, "role": "coordinator", "wake_mode": "mentions"}}}).to_string(),
        );
        let s = load_summary(store, COORD).unwrap();
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("remote").is_none());
        assert!(v.get("title").is_none());
        assert!(v.get("goal").is_none());
        assert!(v.get("latest").is_none());
        assert_eq!(v["state"], "waiting");
    }

    #[test]
    fn stale_members_json_retains_last_good_parse_on_partial_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        let mp = sdir.join("members.json");
        write_file(&mp, &json!({"title": "Good", "members": {"coordinator": {"conversation_id": COORD, "role": "coordinator"}}}).to_string());
        assert_eq!(load_summary(store, COORD).unwrap().title.as_deref(), Some("Good"));
        // Overwrite with truncated JSON (different length so cache re-reads).
        write_file(&mp, "{\"title\": \"Good\", \"members\": {");
        assert_eq!(load_summary(store, COORD).unwrap().title.as_deref(), Some("Good"));
    }

    #[test]
    fn handles_stopped_phase_and_settled_tool_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        write_file(
            &sdir.join("members.json"),
            &json!({
                "members": {
                    "coordinator": {"conversation_id": COORD, "role": "coordinator", "wake_mode": "mentions"},
                    "paused": {"conversation_id": W_WAIT, "role": "worker", "phase": "STOPPED", "desired_state": "STOPPED"},
                    "broken": {"conversation_id": W_ERR, "role": "worker", "wake_mode": "working"}
                }
            }).to_string(),
        );
        write_transcript(store, W_ERR, &[
            json!({"step_index": 0, "type": "GENERIC", "status": "ERROR", "error": "boom"}),
        ], true);
        let now = now_i64();
        let b1 = build_swarm(store, COORD, 5, now).unwrap();
        let m1: HashMap<&str, &SwarmMemberInfo> = b1.detail.members.iter().map(|m| (m.name.as_str(), m)).collect();
        assert_eq!(m1["paused"].phase, "stopped");
        // Failed tool step not yet settled (<60s) -> still working.
        assert_eq!(m1["broken"].phase, "working");

        let b2 = build_swarm(store, COORD, 5, now + STEP_ERROR_SETTLE_SECS + 1).unwrap();
        let m2: HashMap<&str, &SwarmMemberInfo> = b2.detail.members.iter().map(|m| (m.name.as_str(), m)).collect();
        assert_eq!(m2["broken"].phase, "error");
        assert_eq!(m2["broken"].attention.as_deref(), Some("boom"));
        assert_eq!(b2.summary.attention, 1);
    }

    #[test]
    fn load_summary_in_and_detail_in_search_multiple_stores() {
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        let sdir = swarm_dir(d2.path(), COORD).unwrap();
        write_file(&sdir.join("members.json"), &json!({"title": "Second", "members": {"coordinator": {"conversation_id": COORD, "role": "coordinator"}}}).to_string());
        let list = vec![d1.path().to_path_buf(), d2.path().to_path_buf()];
        assert_eq!(load_summary_in(&list, COORD).unwrap().title.as_deref(), Some("Second"));
        assert_eq!(load_detail_in(&list, COORD, 5).unwrap().title.as_deref(), Some("Second"));
        assert!(load_summary_in(&list, "missing-conv").is_none());
    }

    #[test]
    fn reads_bounded_eof_tail_of_large_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        write_file(
            &sdir.join("members.json"),
            &json!({
                "members": {
                    "coordinator": {"conversation_id": COORD, "role": "coordinator", "wake_mode": "mentions"},
                    "big": {"conversation_id": W_WORK, "role": "worker", "wake_mode": "working"}
                }
            }).to_string(),
        );
        let pad = "x".repeat(4000);
        let mut lines: Vec<String> = (0..80)
            .map(|i| json!({"step_index": i, "type": "GENERIC", "status": "DONE", "content": pad}).to_string())
            .collect();
        lines.push(json!({"step_index": 80, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "read_file", "args": {"Path": "\"big.rs\""}}]}).to_string());
        let tp = brain_dir(store, W_WORK).unwrap().join(".system_generated/logs/transcript.jsonl");
        let content = format!("{}\n", lines.join("\n"));
        assert!(content.len() as u64 > TRANSCRIPT_TAIL_INITIAL);
        write_file(&tp, &content);

        let b = build_swarm(store, COORD, 5, now_i64()).unwrap();
        let m = b.detail.members.iter().find(|m| m.name == "big").unwrap();
        assert_eq!(m.phase, "working");
        assert_eq!(m.doing.as_deref(), Some("Read big.rs"));
    }

    #[test]
    fn worker_index_picks_up_nested_helpers_and_survives_torn_plan() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        let w_help = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        write_file(
            &sdir.join("members.json"),
            &json!({
                "title": "Helpers",
                "members": {
                    "coordinator": {"conversation_id": COORD, "role": "coordinator", "wake_mode": "mentions"},
                    "lead": {"conversation_id": W_WORK, "role": "worker", "wake_mode": "working"},
                    "lead-helper": {"conversation_id": w_help, "role": "worker", "wake_mode": "mentions"}
                }
            }).to_string(),
        );
        write_file(&sdir.join("plan.json"), "{\"goal\":{\"title\":\"G\",\"line\":\"L\"},\"tasks\":{");
        let idx = worker_index(&[store.to_path_buf()]);
        assert_eq!(idx[w_help].coordinator_id, COORD);
        assert_eq!(idx[w_help].member_name, "lead-helper");
        assert_eq!(load_summary(store, COORD).unwrap().goal, None);
    }

    #[test]
    fn stuck_members_trigger_needs_user_not_active() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        let sdir = swarm_dir(store, COORD).unwrap();
        let future = now_i64() + STUCK_SECS + 30;

        // Case 1: coordinator waiting peacefully, sole worker stuck >10m -> needs_user (NOT active).
        write_file(
            &sdir.join("members.json"),
            &json!({
                "title": "Stuck Worker",
                "members": {
                    "coordinator": {"conversation_id": COORD, "role": "coordinator", "wake_mode": "mentions", "last_read_seq": 0, "killed": false},
                    "worker": {"conversation_id": W_WORK, "role": "worker", "wake_mode": "working", "last_read_seq": 0, "killed": false}
                }
            }).to_string(),
        );
        write_transcript(store, COORD, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "swarm_wait", "args": {"since": "0"}}]}),
            json!({"step_index": 1, "type": "GENERIC", "status": "DONE", "content": "ok"}),
        ], true);
        write_transcript(store, W_WORK, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "read_file", "args": {"Path": "\"a.rs\""}}]}),
        ], false);

        let stuck_worker = build_swarm(store, COORD, 5, future).unwrap();
        assert_eq!(stuck_worker.summary.state, "needs_user");
        assert!(!is_active(&stuck_worker.summary));
        assert_eq!(stuck_worker.summary.attention, 1);

        // Case 2: coordinator itself stuck >10m, worker waiting -> needs_user (NOT active).
        write_transcript(store, COORD, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "read_file", "args": {"Path": "\"b.rs\""}}]}),
        ], false);
        write_transcript(store, W_WORK, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "waiting"}),
        ], true);
        let stuck_coord = build_swarm(store, COORD, 5, future).unwrap();
        assert_eq!(stuck_coord.summary.state, "needs_user");
        assert!(!is_active(&stuck_coord.summary));
        assert_eq!(stuck_coord.summary.attention, 1);

        // Case 3: one worker stuck, another worker actively working -> still active with attention == 1.
        write_file(
            &sdir.join("members.json"),
            &json!({
                "title": "Mixed Swarm",
                "members": {
                    "coordinator": {"conversation_id": COORD, "role": "coordinator", "wake_mode": "mentions", "last_read_seq": 0, "killed": false},
                    "stuck_w": {"conversation_id": W_WORK, "role": "worker", "wake_mode": "working", "last_read_seq": 0, "killed": false},
                    "live_w": {"conversation_id": W_WAIT, "role": "worker", "wake_mode": "working", "last_read_seq": 0, "killed": false}
                }
            }).to_string(),
        );
        write_transcript(store, COORD, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "waiting"}),
        ], true);
        write_transcript(store, W_WORK, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "read_file", "args": {"Path": "\"old.rs\""}}]}),
        ], false);
        // Set live_w with an active background command so it remains actively working at `future`.
        write_transcript(store, W_WAIT, &[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"cargo check\"", "toolSummary": "\"Check\""}}]}),
            json!({"step_index": 1, "type": "GENERIC", "status": "RUNNING", "content": "Running background task with task id: task-live"}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Running."}),
        ], true);
        let mixed = build_swarm(store, COORD, 5, future).unwrap();
        assert_eq!(mixed.summary.state, "active");
        assert!(is_active(&mixed.summary));
        assert_eq!(mixed.summary.working, 1);
        assert_eq!(mixed.summary.attention, 1);
    }
}
