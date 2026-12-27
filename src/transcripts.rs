//! Incremental byte-offset JSONL transcript reader and instruction-file size check.
//!
//! Covers F13 (Claude subagents), F211 (Codex/Grok/Antigravity native subagents),
//! F204 (context usage & soft budget cues), F183 (MCP health & CLAUDE.md/AGENTS.md size check),
//! and F42 (Esc / turn interruption markers).
//!
//! Attribution: adapted from `r-spring/entomatical` (`development/entomatica` at revision
//! `1a7e7f0`, GNU GPL version 3 per `LICENSE`): `src/sessions.ts`, `src/codex.ts`,
//! `src/acpSessions.ts`, `src/agyStore.ts`, `src/activity-summary.ts`, `media/board/card.js`,
//! `src/strict-attest.ts`, `src/mcp-health.ts`.
//!
//! Changes in Rust: standalone persisted byte-offset cursor (`TranscriptCursor`), stat-based idle
//! short-circuit, fast line pre-filtering, O(1) FIFO tool-ID deduplication, strictly read-only.

use crate::util::hash::fnv1a_64;
use crate::util::text::{clip_chars, first_line, json_bool, json_str, json_str_any, json_u64};
use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const DEFAULT_INSTRUCTION_WARN_BYTES: u64 = 24 * 1024;
pub const INSTRUCTION_FILES: [&str; 2] = ["CLAUDE.md", "AGENTS.md"];
pub const CONTEXT_WARM_PERCENT: u8 = 65;
pub const CONTEXT_HOT_PERCENT: u8 = 85;
pub const CONTEXT_WARM_TOKENS: u64 = 100_000;
pub const CONTEXT_HOT_TOKENS: u64 = 160_000;
pub const CARD_SUBAGENTS: usize = 64;

const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const READ_CHUNK_BYTES: usize = 64 * 1024;
const MAX_SEEN_TOOL_IDS: usize = 4096;
const MAX_TRACKED_SUBAGENTS: usize = 256;
const HEAD_FINGERPRINT_BYTES: usize = 256;
const MAX_PENDING_AGY_SUBAGENTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind { #[default] Claude, Codex, Grok, Antigravity }

impl ProviderKind {
    pub fn of(provider: &str) -> Option<Self> {
        match provider {
            "claude" => Some(Self::Claude), "codex" => Some(Self::Codex),
            "grok" => Some(Self::Grok), "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentState { Running, Completed, Failed, Cancelled, Interrupted }

impl SubagentState {
    pub fn is_terminal(self) -> bool { !matches!(self, Self::Running) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    pub role: String,
    pub state: SubagentState,
    pub steps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub updated_at: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub doing: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub parent_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ContextBudgetCue { #[default] Normal, Warm, Hot }

impl ContextBudgetCue {
    pub fn evaluate(tokens: u64, limit: Option<u64>) -> (Option<u8>, Self) {
        if let Some(lim) = limit.filter(|&l| l > 0) {
            let pct = (((tokens as f64 / lim as f64) * 100.0).round() as u64).min(100) as u8;
            let cue = if pct >= CONTEXT_HOT_PERCENT { Self::Hot } else if pct >= CONTEXT_WARM_PERCENT { Self::Warm } else { Self::Normal };
            (Some(pct), cue)
        } else {
            let cue = if tokens >= CONTEXT_HOT_TOKENS { Self::Hot } else if tokens >= CONTEXT_WARM_TOKENS { Self::Warm } else { Self::Normal };
            (None, cue)
        }
    }
    pub fn handoff_suggested(self) -> bool { matches!(self, Self::Warm | Self::Hot) }
    pub fn message(self) -> Option<&'static str> {
        self.handoff_suggested().then_some("Context is getting full. Write a handoff doc and continue in a fresh session.")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub percent: Option<u8>,
    pub cue: ContextBudgetCue,
    pub handoff_suggested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpHealth {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] pub failed: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] pub needs_auth: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] pub pending: BTreeSet<String>,
}

impl McpHealth {
    pub fn has_problems(&self) -> bool { !self.failed.is_empty() || !self.needs_auth.is_empty() }

    fn set(&mut self, server: &str, status: &str) {
        if server.is_empty() { return; }
        match status {
            "connected" => { self.failed.remove(server); self.needs_auth.remove(server); self.pending.remove(server); }
            "pending" => { self.failed.remove(server); self.needs_auth.remove(server); self.pending.insert(server.to_owned()); }
            "needs-auth" | "needs_auth" => { self.pending.remove(server); self.needs_auth.insert(server.to_owned()); }
            _ => { self.pending.remove(server); self.failed.insert(server.to_owned()); }
        }
    }
}

/// Bounded FIFO tool-use ID set with O(1) lookup and wire-compatible VecDeque JSON.
#[derive(Debug, Clone, Default)]
struct SeenToolIds { queue: VecDeque<String>, set: HashSet<String> }

impl PartialEq for SeenToolIds { fn eq(&self, other: &Self) -> bool { self.queue == other.queue } }
impl Eq for SeenToolIds {}
impl Serialize for SeenToolIds {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> { self.queue.serialize(s) }
}
impl<'de> Deserialize<'de> for SeenToolIds {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let queue = VecDeque::<String>::deserialize(d)?;
        let set = queue.iter().cloned().collect();
        Ok(Self { queue, set })
    }
}
impl SeenToolIds {
    fn contains(&self, id: &str) -> bool { self.set.contains(id) }
    fn insert(&mut self, id: String) {
        if !self.set.insert(id.clone()) { return; }
        while self.queue.len() >= MAX_SEEN_TOOL_IDS {
            if let Some(old) = self.queue.pop_front() { self.set.remove(&old); }
        }
        self.queue.push_back(id);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PendingAgySubagent { role: String, description: String, started_at: Option<u64> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HeadFingerprint {
    len: usize,
    hash: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] inode: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] mtime_ns: Option<u128>,
    #[serde(default, skip_serializing_if = "Option::is_none")] file_len: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptState {
    #[serde(default)] pub subagents: BTreeMap<String, SubagentInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context: Option<ContextUsage>,
    #[serde(default)] pub mcp: McpHealth,
    #[serde(default)] pub interrupted: bool,
    #[serde(default)] pub interrupt_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_interrupt_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_interrupt_text: Option<String>,
    #[serde(default)] seen_tool_ids: SeenToolIds,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] claude_task_aliases: BTreeMap<String, String>,
    #[serde(default)] pending_agy_subagents: VecDeque<PendingAgySubagent>,
    #[serde(default)] next_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] standalone_subagent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] standalone_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] standalone_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] standalone_parent_id: Option<String>,
}

fn upsert_subagent<'a>(
    map: &'a mut BTreeMap<String, SubagentInfo>, id: &str, role: &str, state: SubagentState, ts: Option<u64>, doing: &str,
) -> &'a mut SubagentInfo {
    if !map.contains_key(id) && map.len() >= MAX_TRACKED_SUBAGENTS {
        let victim = map.iter()
            .min_by_key(|(_, a)| (!a.state.is_terminal(), a.updated_at.or(a.ended_at).or(a.started_at).unwrap_or(0)))
            .map(|(k, _)| k.clone());
        if let Some(k) = victim { map.remove(&k); }
    }
    let entry = map.entry(id.to_owned()).or_insert_with(|| SubagentInfo {
        id: id.to_owned(), role: role.to_owned(), state, steps: 0,
        started_at: ts, ended_at: state.is_terminal().then_some(ts).flatten(), updated_at: ts,
        description: String::new(), doing: doing.to_owned(), model: None, effort: None, parent_id: None,
    });
    if entry.started_at.is_none() { entry.started_at = ts; }
    if let Some(t) = ts { entry.updated_at = Some(entry.updated_at.map_or(t, |p| p.max(t))); }
    entry
}

impl TranscriptState {
    fn set_context(&mut self, tokens: u64, limit: Option<u64>, ts: Option<u64>) {
        let (percent, cue) = ContextBudgetCue::evaluate(tokens, limit);
        self.context = Some(ContextUsage { tokens, limit, percent, cue, handoff_suggested: cue.handoff_suggested(), updated_at: ts });
    }
    fn record_interrupt(&mut self, ts: Option<u64>, text: String) {
        self.interrupted = true;
        self.interrupt_count = self.interrupt_count.saturating_add(1);
        self.last_interrupt_at = ts;
        self.last_interrupt_text = Some(text);
    }
    fn only_child_mut(&mut self) -> Option<&mut SubagentInfo> {
        (self.subagents.len() == 1).then(|| self.subagents.values_mut().next().filter(|a| a.parent_id.is_some())).flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptCursor {
    pub path: PathBuf,
    #[serde(default)] pub provider: ProviderKind,
    #[serde(default)] pub offset: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] skipping_oversized_line: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] head_fingerprint: Option<HeadFingerprint>,
    #[serde(default)] pub state: TranscriptState,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdvanceReport { pub bytes_read: u64, pub lines_parsed: usize, pub reset: bool, pub offset: u64 }

impl TranscriptCursor {
    pub fn new(path: impl Into<PathBuf>, provider: ProviderKind) -> Self {
        Self { path: path.into(), provider, offset: 0, skipping_oversized_line: false, head_fingerprint: None, state: TranscriptState::default() }
    }

    pub fn for_claude_subagent(path: impl Into<PathBuf>) -> Self {
        let mut c = Self::new(path, ProviderKind::Claude);
        c.init_claude_subagent_meta();
        c
    }

    fn init_claude_subagent_meta(&mut self) {
        let stem = self.path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let id = stem.strip_prefix("agent-").and_then(|s| s.strip_suffix(".jsonl")).unwrap_or(stem);
        if id.is_empty() { return; }
        let (mut role, mut desc, mut parent_id) = ("agent".to_owned(), String::new(), None);
        if let Some(meta) = fs::read_to_string(self.path.with_extension("meta.json")).ok().and_then(|r| serde_json::from_str::<Value>(&r).ok()) {
            if let Some(t) = json_str(&meta, "agentType") { role = t.to_owned(); }
            if let Some(d) = meta.get("description").and_then(Value::as_str) { desc = clip_chars(d.trim(), 120); }
            if let Some(p) = json_str(&meta, "parentAgentId") { parent_id = Some(p.to_owned()); }
        }
        self.state.standalone_subagent_id = Some(id.to_owned());
        self.state.standalone_role = Some(role);
        self.state.standalone_description = Some(desc);
        self.state.standalone_parent_id = parent_id;
    }

    pub fn advance(&mut self) -> Result<AdvanceReport> {
        let idle = |offset, reset| Ok(AdvanceReport { bytes_read: 0, lines_parsed: 0, reset, offset });
        let stat = match fs::metadata(&self.path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return idle(self.offset, false),
            Err(e) => return Err(e).with_context(|| format!("stat transcript {}", self.path.display())),
        };
        if !stat.is_file() { return idle(self.offset, false); }
        let (slen, sino, smtime) = (stat.len(), file_inode(&stat), file_mtime_ns(&stat));
        if slen == self.offset && self.offset > 0
            && self.head_fingerprint.as_ref().is_some_and(|fp| fp.inode == sino && fp.mtime_ns.is_some() && fp.mtime_ns == smtime && fp.file_len == Some(slen))
        {
            return idle(self.offset, false);
        }

        let mut file = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return idle(self.offset, false),
            Err(e) => return Err(e).with_context(|| format!("open transcript {}", self.path.display())),
        };
        let meta = file.metadata().with_context(|| format!("stat transcript {}", self.path.display()))?;
        if !meta.is_file() { return idle(self.offset, false); }
        let len = meta.len();
        let mut reset = false;
        let mismatch = len >= self.offset && self.offset > 0
            && self.head_fingerprint.as_ref().is_some_and(|fp| !fingerprint_matches(&mut file, len, &meta, fp).unwrap_or(false));
        if len < self.offset || mismatch {
            let standalone = self.state.standalone_subagent_id.is_some();
            self.offset = 0;
            self.skipping_oversized_line = false;
            self.head_fingerprint = None;
            self.state = TranscriptState::default();
            if standalone { self.init_claude_subagent_meta(); }
            reset = true;
        }
        if len == self.offset {
            if self.offset > 0 { self.refresh_fingerprint(&mut file, &meta, self.offset, Some(len)); }
            return idle(self.offset, reset);
        }

        file.seek(SeekFrom::Start(self.offset)).with_context(|| format!("seek transcript {}", self.path.display()))?;
        let (mut buf, mut bytes_read, mut lines_parsed) = ([0u8; READ_CHUNK_BYTES], 0u64, 0usize);
        let (mut committed, mut pending, mut skipping, mut pos) = (self.offset, Vec::new(), self.skipping_oversized_line, self.offset);

        while pos < len {
            let to_read = ((len - pos) as usize).min(buf.len());
            let n = file.read(&mut buf[..to_read]).with_context(|| format!("read transcript {}", self.path.display()))?;
            if n == 0 { break; }
            bytes_read += n as u64;
            let (chunk_start, slice, mut idx) = (pos, &buf[..n], 0usize);
            pos += n as u64;
            while let Some(rel) = slice[idx..].iter().position(|&b| b == b'\n') {
                let piece = &slice[idx..idx + rel];
                idx += rel + 1;
                let line_end = chunk_start + idx as u64;
                if skipping { skipping = false; pending.clear(); committed = line_end; continue; }
                let raw = if pending.is_empty() { Some(piece.strip_suffix(b"\r").unwrap_or(piece)) }
                    else if pending.len() + piece.len() <= MAX_LINE_BYTES { pending.extend_from_slice(piece); Some(pending.strip_suffix(b"\r").unwrap_or(&pending)) }
                    else { None };
                if let Some(trimmed) = raw.filter(|t| !t.is_empty()) {
                    self.apply_line(trimmed);
                    lines_parsed += 1;
                }
                pending.clear();
                committed = line_end;
            }
            if idx < n {
                if skipping {
                    committed = pos;
                } else {
                    let rem = &slice[idx..];
                    if pending.len() + rem.len() > MAX_LINE_BYTES { pending.clear(); skipping = true; committed = pos; }
                    else { pending.extend_from_slice(rem); }
                }
            }
        }

        self.offset = committed;
        self.skipping_oversized_line = skipping;
        if committed > 0 { self.refresh_fingerprint(&mut file, &meta, committed, (committed == len).then_some(len)); }
        Ok(AdvanceReport { bytes_read, lines_parsed, reset, offset: self.offset })
    }

    fn refresh_fingerprint(&mut self, file: &mut File, meta: &fs::Metadata, committed: u64, cached_len: Option<u64>) {
        let want = (committed as usize).min(HEAD_FINGERPRINT_BYTES);
        if self.head_fingerprint.as_ref().is_none_or(|fp| fp.len < want) {
            if let Ok(fp) = compute_head_fingerprint(file, want, meta, cached_len) { self.head_fingerprint = Some(fp); }
        } else if let Some(ref mut fp) = self.head_fingerprint {
            fp.mtime_ns = file_mtime_ns(meta);
            fp.file_len = cached_len;
        }
    }

    pub fn subagents(&self) -> Vec<SubagentInfo> { self.state.subagents.values().cloned().collect() }

    pub fn resume(saved: Option<&str>, path: &Path, provider: ProviderKind) -> Result<(Self, bool)> {
        let mut cursor = saved.and_then(|t| serde_json::from_str::<Self>(t).ok())
            .filter(|c| c.path == path && c.provider == provider)
            .unwrap_or_else(|| Self::new(path, provider));
        let r = cursor.advance()?;
        Ok((cursor, r.lines_parsed > 0 || r.reset))
    }

    pub fn card_subagents(&self) -> Value {
        let mut all: Vec<&SubagentInfo> = self.state.subagents.values().collect();
        if all.len() > CARD_SUBAGENTS {
            all.sort_by_key(|a| (a.state.is_terminal(), std::cmp::Reverse(a.updated_at.or(a.ended_at).or(a.started_at).unwrap_or(0))));
            all.truncate(CARD_SUBAGENTS);
            all.sort_by(|a, b| a.id.cmp(&b.id));
        }
        Value::Array(all.into_iter().map(|a| json!({ "id": a.id, "role": a.role, "state": a.state, "steps": a.steps })).collect())
    }

    pub fn card_context_budget(&self) -> Option<Value> {
        let u = self.state.context.as_ref()?;
        Some(json!({ "percent": u.percent, "tier": u.cue, "tokens": u.tokens, "limit": u.limit, "source": "transcript" }))
    }

    pub fn fill_card(&self, detail: &mut Value) {
        detail["subagents"] = self.card_subagents();
        detail["context_budget"] = self.card_context_budget().unwrap_or(Value::Null);
        if let Some(m) = self.card_interrupt() { detail["interrupt_marker"] = m; }
    }

    pub fn card_interrupt(&self) -> Option<Value> {
        let s = &self.state;
        s.interrupted.then(|| json!({ "at": s.last_interrupt_at, "text": s.last_interrupt_text, "count": s.interrupt_count }))
    }

    fn apply_line(&mut self, line: &[u8]) {
        if self.state.standalone_subagent_id.is_none() {
            let needles: &[&[u8]] = match self.provider {
                ProviderKind::Claude => &[b"assistant", b"user", b"system", b"attachment", b"usage"],
                ProviderKind::Codex => &[b"thread_spawn", b"task_started", b"task_complete", b"turn_aborted", b"token_count", b"SubAgentActivity", b"CollabAgentToolCall", b"function_call", b"custom_tool_call"],
                ProviderKind::Grok => &[b"turn_started", b"turn_ended", b"subagent", b"agent_", b"tool_started", b"tool_completed", b"tool_failed"],
                ProviderKind::Antigravity => &[b"invoke_subagent", b"Created the following subagent", b"SUBAGENT_"],
            };
            if !needles.iter().any(|n| contains_bytes(line, n)) { return; }
        }
        let Ok(value) = serde_json::from_slice::<Value>(line) else { return };
        if !value.is_object() { return; }
        if self.state.standalone_subagent_id.is_some() { self.apply_claude_subagent_line(&value); return; }
        match self.provider {
            ProviderKind::Claude => self.apply_claude_line(&value),
            ProviderKind::Codex => self.apply_codex_line(&value),
            ProviderKind::Grok => self.apply_grok_line(&value),
            ProviderKind::Antigravity => self.apply_antigravity_line(&value),
        }
    }

    fn apply_claude_line(&mut self, obj: &Value) {
        let ts = extract_timestamp(obj);
        let rtype = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        let sidechain = json_bool(obj, "isSidechain").unwrap_or(false);
        if !sidechain { self.extract_claude_context(obj, ts); }
        self.extract_claude_mcp(obj, rtype);
        if sidechain { return; }

        let content = obj.get("message").and_then(|m| m.get("content"));
        let text = if matches!(rtype, "user" | "assistant") { extract_claude_text(content) } else { String::new() };
        if rtype == "user" {
            let has_tool_result = content.and_then(Value::as_array).is_some_and(|p| p.iter().any(|x| x.get("type").and_then(Value::as_str) == Some("tool_result")));
            if is_claude_interrupt_text(&text) { self.state.record_interrupt(ts, first_line_clipped(&text, 160)); }
            else if !has_tool_result && !text.trim().is_empty() && !text.contains("<task-notification>") { self.state.interrupted = false; }
        } else if rtype == "assistant" {
            let has_tool_use = content.and_then(Value::as_array).is_some_and(|p| p.iter().any(|x| x.get("type").and_then(Value::as_str) == Some("tool_use")));
            if !text.trim().is_empty() || has_tool_use { self.state.interrupted = false; }
        }

        if rtype == "assistant" {
            for part in content.and_then(Value::as_array).into_iter().flatten() {
                if part.get("type").and_then(Value::as_str) != Some("tool_use")
                    || !matches!(part.get("name").and_then(Value::as_str), Some("Agent" | "Task"))
                { continue; }
                let Some(id) = json_str(part, "id") else { continue };
                let inp = part.get("input");
                let role = inp.and_then(|i| json_str(i, "subagent_type")).unwrap_or("agent");
                let desc = inp.and_then(|i| json_str_any(i, &["description", "prompt"])).map(|s| first_line_clipped(s, 120)).unwrap_or_default();
                let entry = upsert_subagent(&mut self.state.subagents, id, role, SubagentState::Running, ts, if desc.is_empty() { "starting" } else { &desc });
                if entry.description.is_empty() { entry.description = desc; }
                if entry.model.is_none() { entry.model = inp.and_then(|i| json_str(i, "model")).map(str::to_owned); }
                if entry.effort.is_none() { entry.effort = inp.and_then(|i| json_str(i, "effort")).map(str::to_owned); }
            }
        } else if rtype == "user" {
            for part in content.and_then(Value::as_array).into_iter().flatten() {
                if part.get("type").and_then(Value::as_str) != Some("tool_result") { continue; }
                let Some(tid) = part.get("tool_use_id").and_then(Value::as_str) else { continue };
                let Some(agent) = self.state.subagents.get_mut(tid) else { continue };
                let res_text = extract_claude_text(part.get("content"));
                let mut alias = None;
                let st = if json_bool(part, "is_error").unwrap_or(false) { SubagentState::Failed }
                    else if is_claude_interrupt_text(&res_text) { SubagentState::Interrupted }
                    else if is_async_claude_agent_launch(&res_text, obj) {
                        alias = extract_launched_agent_id(&res_text, obj).filter(|id| id != tid);
                        SubagentState::Running
                    } else { SubagentState::Completed };
                set_state(agent, st, ts);
                if !res_text.trim().is_empty() { agent.doing = first_line_clipped(&res_text, 120); }
                if let Some(lid) = alias {
                    if self.state.claude_task_aliases.len() >= MAX_SEEN_TOOL_IDS { self.state.claude_task_aliases.pop_first(); }
                    self.state.claude_task_aliases.insert(lid, tid.to_owned());
                }
            }
            if text.contains("<task-notification>") {
                if let Some(task_id) = extract_xml_tag(&text, "task-id") {
                    let target = self.state.claude_task_aliases.get(&task_id).cloned().unwrap_or(task_id);
                    let st = parse_subagent_state(&extract_xml_tag(&text, "status").unwrap_or_default(), SubagentState::Completed);
                    let entry = upsert_subagent(&mut self.state.subagents, &target, "agent", st, ts, "");
                    set_state(entry, st, ts);
                    if let Some(sum) = extract_xml_tag(&text, "summary") { entry.doing = first_line_clipped(&sum, 120); }
                }
            }
        }
    }

    fn apply_claude_subagent_line(&mut self, obj: &Value) {
        let Some(id) = self.state.standalone_subagent_id.clone() else { return };
        let ts = extract_timestamp(obj);
        let role = self.state.standalone_role.clone().unwrap_or_else(|| "agent".to_owned());
        let entry = upsert_subagent(&mut self.state.subagents, &id, &role, SubagentState::Running, ts, "starting");
        if entry.description.is_empty() { if let Some(d) = &self.state.standalone_description { entry.description = d.clone(); } }
        if entry.parent_id.is_none() { entry.parent_id = self.state.standalone_parent_id.clone(); }

        let rtype = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        let err_str = json_str(obj, "error");
        if rtype == "error" || json_bool(obj, "isApiErrorMessage").unwrap_or(false)
            || obj.get("subtype").and_then(Value::as_str) == Some("error") || err_str.is_some()
        {
            entry.doing = first_line_clipped(err_str.or_else(|| obj.get("message").and_then(Value::as_str)).unwrap_or("error"), 120);
            set_state(entry, SubagentState::Failed, ts);
            return;
        }
        if rtype == "user" {
            let text = extract_claude_text(obj.get("message").and_then(|m| m.get("content")));
            if is_claude_interrupt_text(&text) {
                entry.doing = first_line_clipped(&text, 120);
                set_state(entry, SubagentState::Interrupted, ts);
                self.state.record_interrupt(ts, first_line_clipped(&text, 160));
            }
            return;
        }
        if rtype != "assistant" { return; }
        let Some(msg) = obj.get("message") else { return };
        if let Some(m) = json_str(msg, "model") { entry.model = Some(m.to_owned()); }
        let Some(parts) = msg.get("content").and_then(Value::as_array) else { return };

        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    let tid = json_str(part, "id");
                    if !tid.is_some_and(|t| self.state.seen_tool_ids.contains(t)) {
                        entry.steps = entry.steps.saturating_add(1);
                        if let Some(t) = tid { self.state.seen_tool_ids.insert(t.to_owned()); }
                    }
                    entry.doing = format_tool_line(part.get("name").and_then(Value::as_str).unwrap_or("tool"), part.get("input"));
                }
                Some("text") => if let Some(txt) = json_str(part, "text") { entry.doing = first_line_clipped(txt, 120); },
                _ => {}
            }
        }
        let stop = msg.get("stop_reason").and_then(Value::as_str).unwrap_or_default();
        let low = entry.doing.trim_start().to_ascii_lowercase();
        let next = if is_claude_interrupt_text(&entry.doing) { SubagentState::Interrupted }
            else if ["api error:", "you've hit your limit", "rate limit", "usage limit"].iter().any(|p| low.starts_with(p)) { SubagentState::Failed }
            else if !stop.is_empty() && !matches!(stop, "tool_use" | "pause_turn") { SubagentState::Completed }
            else { SubagentState::Running };
        set_state(entry, next, ts);
    }

    fn extract_claude_context(&mut self, obj: &Value, ts: Option<u64>) {
        let Some(u) = obj.get("message").and_then(|m| m.get("usage")).or_else(|| obj.get("usage")) else { return };
        let Some(input) = json_u64(u, "input_tokens") else { return };
        let tokens = input.saturating_add(json_u64(u, "cache_read_input_tokens").unwrap_or(0))
            .saturating_add(json_u64(u, "cache_creation_input_tokens").unwrap_or(0));
        let limit = json_u64(u, "context_window").or_else(|| json_u64(obj, "context_window"))
            .or_else(|| obj.get("message").and_then(|m| json_u64(m, "context_window"))).filter(|&l| l > 0);
        self.state.set_context(tokens, limit, ts);
    }

    fn extract_claude_mcp(&mut self, obj: &Value, rtype: &str) {
        if rtype == "system" {
            for e in obj.get("mcp_servers").and_then(Value::as_array).into_iter().flatten() {
                if let Some(n) = e.as_str().map(str::trim).filter(|s| !s.is_empty()) { self.state.mcp.set(n, "connected"); }
                else if let Some(n) = json_str(e, "name") { self.state.mcp.set(n, e.get("status").and_then(Value::as_str).unwrap_or("connected")); }
            }
            for t in obj.get("tools").and_then(Value::as_array).into_iter().flatten() {
                if let Some(s) = t.as_str().and_then(mcp_server_from_tool) { self.state.mcp.set(s, "connected"); }
            }
        } else if rtype == "attachment" {
            let Some(att) = obj.get("attachment") else { return };
            match att.get("type").and_then(Value::as_str) {
                Some("deferred_tools_delta") => {
                    for k in ["addedNames", "readdedNames"] {
                        for n in string_or_named_list(att.get(k)) { if let Some(s) = mcp_server_from_tool(&n) { self.state.mcp.set(s, "connected"); } }
                    }
                    for (k, st) in [("failedMcpServers", "failed"), ("needsAuthMcpServers", "needs-auth"), ("pendingMcpServers", "pending")] {
                        for n in string_or_named_list(att.get(k)) { self.state.mcp.set(&n, st); }
                    }
                }
                Some("mcp_instructions_delta") => for n in string_or_named_list(att.get("addedNames")) { self.state.mcp.set(&n, "connected"); },
                _ => {}
            }
        }
    }

    fn apply_codex_line(&mut self, obj: &Value) {
        let ts = extract_timestamp(obj);
        let Some(p) = obj.get("payload") else { return };
        match obj.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                let (Some(sp), Some(id)) = (p.pointer("/source/subagent/thread_spawn"), json_str(p, "id")) else { return };
                let role = json_str_any(sp, &["agent_nickname", "agent_role"]).unwrap_or("agent");
                let started = p.get("timestamp").and_then(parse_ts).or(ts);
                let e = upsert_subagent(&mut self.state.subagents, id, role, SubagentState::Running, started, "starting");
                if e.description.is_empty() { if let Some(ap) = json_str(sp, "agent_path") { e.description = first_line_clipped(ap, 120); } }
                if e.parent_id.is_none() { e.parent_id = json_str(sp, "parent_thread_id").map(str::to_owned); }
            }
            Some("event_msg") => match p.get("type").and_then(Value::as_str) {
                Some("task_started") => self.state.interrupted = false,
                Some("task_complete") => {
                    self.state.interrupted = false;
                    if let Some(only) = self.state.only_child_mut() { set_state(only, SubagentState::Completed, ts); }
                }
                Some("turn_aborted") => {
                    self.state.record_interrupt(ts, "Codex turn aborted".to_owned());
                    if let Some(only) = self.state.only_child_mut() { set_state(only, SubagentState::Interrupted, ts); }
                }
                Some("token_count") => if let Some(info) = p.get("info") {
                    // Right after it compacts there is no input yet, only the total.
                    let of = |k: &str| info.pointer(k).and_then(Value::as_u64).filter(|&n| n > 0);
                    if let Some(toks) = of("/last_token_usage/input_tokens").or_else(|| of("/last_token_usage/total_tokens")) {
                        self.state.set_context(toks, json_u64(info, "model_context_window").filter(|&l| l > 0), ts);
                    }
                },
                Some("item_completed") => if let Some(item) = p.get("item") {
                    match item.get("type").and_then(Value::as_str) {
                        Some("SubAgentActivity") => if let Some(id) = json_str(item, "agent_thread_id") {
                            let kind = item.get("kind").and_then(Value::as_str).unwrap_or_default();
                            let st = parse_subagent_state(kind, SubagentState::Running);
                            let doing = if kind == "started" { "starting" } else { kind };
                            let e = upsert_subagent(&mut self.state.subagents, id, json_str_any(item, &["agent_role", "agent_nickname"]).unwrap_or("agent"), st, ts, doing);
                            if let Some(ap) = json_str(item, "agent_path") { e.description = first_line_clipped(ap, 120); }
                            if let Some(m) = json_str(item, "model") { e.model = Some(m.to_owned()); }
                            if let Some(ef) = json_str(item, "reasoning_effort") { e.effort = Some(ef.to_owned()); }
                            if matches!(kind, "interacted" | "progress" | "tool_call") { e.steps = e.steps.saturating_add(1); }
                            set_state(e, st, ts);
                            if !kind.is_empty() { e.doing = doing.to_owned(); }
                        },
                        Some("CollabAgentToolCall") => {
                            let desc = json_str(item, "prompt").map(|s| first_line_clipped(s, 120)).unwrap_or_default();
                            let states = item.get("agents_states");
                            for r in item.get("receiver_agents").and_then(Value::as_array).into_iter().flatten() {
                                let Some(id) = json_str(r, "thread_id") else { continue };
                                let raw = states.and_then(|m| m.get(id)).and_then(Value::as_str).unwrap_or("running");
                                let st = parse_subagent_state(raw, SubagentState::Completed);
                                let role = json_str_any(r, &["agent_nickname", "agent_role"]).unwrap_or("agent");
                                let e = upsert_subagent(&mut self.state.subagents, id, role, st, ts, raw);
                                if e.role == "agent" && role != "agent" { e.role = role.to_owned(); }
                                if e.description.is_empty() && !desc.is_empty() { e.description = desc.clone(); }
                                if matches!(raw, "running" | "interacted") { e.steps = e.steps.saturating_add(1); }
                                set_state(e, st, ts);
                                e.doing = raw.to_owned();
                            }
                        }
                        _ => {}
                    }
                },
                _ => {}
            },
            Some("response_item") if matches!(p.get("type").and_then(Value::as_str), Some("function_call" | "custom_tool_call")) => {
                if let Some(only) = self.state.only_child_mut() {
                    only.steps = only.steps.saturating_add(1);
                    let name = p.get("name").and_then(Value::as_str).unwrap_or("tool");
                    only.doing = first_line_clipped(&format!("{name} {}", json_str_any(p, &["input", "arguments"]).unwrap_or_default()), 120);
                    only.updated_at = ts.or(only.updated_at);
                }
            }
            _ => {}
        }
    }

    fn apply_grok_line(&mut self, obj: &Value) {
        let ts = extract_timestamp(obj);
        let ev = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        if ev == "turn_started" { self.state.interrupted = false; return; }
        if ev == "turn_ended" {
            let (st, label) = match obj.get("outcome").and_then(Value::as_str).unwrap_or_default() {
                "interrupted" => { self.state.record_interrupt(ts, "Grok turn interrupted".to_owned()); (SubagentState::Interrupted, "interrupted") }
                "error" => (SubagentState::Failed, "error"),
                _ => { self.state.interrupted = false; (SubagentState::Completed, "finished") }
            };
            for a in self.state.subagents.values_mut().filter(|a| !a.state.is_terminal()) {
                set_state(a, st, ts);
                if matches!(a.doing.as_str(), "starting" | "working") { a.doing = label.to_owned(); }
            }
            return;
        }
        let is_start = matches!(ev, "subagent_started" | "subagent_spawned" | "agent_started");
        let is_prog = matches!(ev, "subagent_progress" | "subagent_update");
        let is_end = matches!(ev, "subagent_completed" | "subagent_ended" | "subagent_failed" | "subagent_error" | "subagent_cancelled" | "agent_completed" | "agent_failed");
        let tool = json_str_any(obj, &["tool_name", "tool", "name"]).unwrap_or_default();
        let is_tool = matches!(ev, "tool_started" | "tool_completed" | "tool_failed")
            && matches!(tool.to_ascii_lowercase().as_str(), "agent" | "task" | "subagent" | "spawn_agent" | "invoke_subagent");
        if !is_start && !is_prog && !is_end && !is_tool { return; }

        let id = json_str_any(obj, &["subagent_id", "agent_id", "id", "tool_call_id"]).map(str::to_owned).unwrap_or_else(|| {
            let seq = self.state.next_seq; self.state.next_seq += 1; format!("grok-sub-{seq}")
        });
        let desc = json_str_any(obj, &["description", "title", "prompt"]).map(|s| first_line_clipped(s, 120)).unwrap_or_default();
        let entry = upsert_subagent(&mut self.state.subagents, &id, json_str_any(obj, &["subagent_type", "agent_type"]).unwrap_or("subagent"), SubagentState::Running, ts, "starting");
        if entry.description.is_empty() && !desc.is_empty() { entry.description = desc.clone(); }
        if entry.model.is_none() { entry.model = json_str(obj, "model").map(str::to_owned); }
        if is_prog || ev == "tool_started" {
            entry.steps = entry.steps.saturating_add(1);
            entry.doing = json_str_any(obj, &["doing", "status"]).map(|s| first_line_clipped(s, 120)).filter(|s| !s.is_empty())
                .unwrap_or_else(|| if desc.is_empty() { "working".to_owned() } else { desc.clone() });
        }
        if is_end || matches!(ev, "tool_completed" | "tool_failed") {
            let st = if ev.contains("fail") || ev.contains("error") { SubagentState::Failed }
                else if ev.contains("cancel") { SubagentState::Cancelled } else { SubagentState::Completed };
            set_state(entry, st, ts);
            entry.doing = json_str_any(obj, &["error", "summary"]).map(|s| first_line_clipped(s, 120)).filter(|s| !s.is_empty())
                .unwrap_or_else(|| match st { SubagentState::Failed => "failed", SubagentState::Cancelled => "cancelled", _ => "finished" }.to_owned());
        }
    }

    fn apply_antigravity_line(&mut self, obj: &Value) {
        let ts = extract_timestamp(obj);
        for tc in obj.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let name = json_str_any(tc, &["name", "tool_name"]).or_else(|| tc.get("function").and_then(|f| json_str(f, "name")));
            if name != Some("invoke_subagent") { continue; }
            let raw = tc.get("args").or_else(|| tc.get("input")).or_else(|| tc.get("arguments")).or_else(|| tc.pointer("/function/arguments"));
            let owned = raw.and_then(Value::as_str).and_then(|s| serde_json::from_str::<Value>(s).ok());
            let args = owned.as_ref().or(raw);
            let pick = |keys: &[&str]| args.and_then(|v| json_str_any(v, keys)).map(unquote_arg).filter(|s| !s.is_empty());
            while self.state.pending_agy_subagents.len() >= MAX_PENDING_AGY_SUBAGENTS { self.state.pending_agy_subagents.pop_front(); }
            self.state.pending_agy_subagents.push_back(PendingAgySubagent {
                role: pick(&["TypeName", "Role", "role"]).unwrap_or_else(|| "subagent".to_owned()),
                description: pick(&["Role", "Prompt", "prompt"]).map(|s| first_line_clipped(&s, 120)).unwrap_or_default(),
                started_at: ts,
            });
        }
        let text = extract_agy_text(obj.get("content"));
        if text.contains("Created the following subagent") {
            if let Some(cid) = extract_json_string_field(&text, "conversationId") {
                let (role, desc, started) = self.state.pending_agy_subagents.pop_front()
                    .map_or_else(|| ("subagent".to_owned(), String::new(), ts), |p| (p.role, p.description, p.started_at.or(ts)));
                let e = upsert_subagent(&mut self.state.subagents, &cid, &role, SubagentState::Running, started, "working");
                e.updated_at = ts.or(started).or(e.updated_at);
                if e.description.is_empty() { e.description = desc; }
                if e.model.is_none() { e.model = json_str(obj, "model").map(str::to_owned); }
            }
        }
        if let Some(step) = obj.get("type").and_then(Value::as_str)
            .filter(|s| matches!(*s, "SUBAGENT_PROGRESS" | "SUBAGENT_COMPLETED" | "SUBAGENT_FAILED" | "SUBAGENT_CANCELLED"))
        {
            if let Some(cid) = json_str_any(obj, &["conversation_id", "conversationId", "subagent_id"]) {
                let e = upsert_subagent(&mut self.state.subagents, cid, json_str(obj, "role").unwrap_or("subagent"), SubagentState::Running, ts, "working");
                if let Some(steps) = json_u64(obj, "steps") { e.steps = u32::try_from(steps).unwrap_or(u32::MAX); }
                else if step == "SUBAGENT_PROGRESS" { e.steps = e.steps.saturating_add(1); }
                if !text.is_empty() { e.doing = first_line_clipped(&text, 120); }
                match step {
                    "SUBAGENT_COMPLETED" => set_state(e, SubagentState::Completed, ts),
                    "SUBAGENT_FAILED" => set_state(e, SubagentState::Failed, ts),
                    "SUBAGENT_CANCELLED" => set_state(e, SubagentState::Cancelled, ts),
                    _ => {}
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionSizeWarning { pub file: String, pub bytes: u64, pub limit_bytes: u64, pub message: String }

pub fn check_instruction_file_sizes(repo: &Path, warn_bytes: u64) -> Vec<InstructionSizeWarning> {
    let fmt_sz = |b: u64| if b < 1024 { format!("{b} B") } else if b % 1024 == 0 { format!("{} KB", b / 1024) } else { format!("{:.1} KB", b as f64 / 1024.0) };
    INSTRUCTION_FILES.iter().filter_map(|&file| {
        let meta = fs::metadata(repo.join(file)).ok()?;
        (meta.is_file() && meta.len() > warn_bytes).then(|| InstructionSizeWarning {
            file: file.to_owned(), bytes: meta.len(), limit_bytes: warn_bytes,
            message: format!("{file} is {} (exceeds {} warning limit); large instruction files risk silent truncation.", fmt_sz(meta.len()), fmt_sz(warn_bytes)),
        })
    }).collect()
}

pub fn doctor_instruction_checks(repo: &Path) -> Vec<Value> {
    check_instruction_file_sizes(repo, DEFAULT_INSTRUCTION_WARN_BYTES).into_iter()
        .map(|w| json!({ "id": "instruction-size", "label": format!("Large {}", w.file), "status": "warn", "text": w.message })).collect()
}

pub fn scan_claude_subagent_files(main_transcript: &Path, cursors: &mut BTreeMap<PathBuf, TranscriptCursor>) -> Vec<SubagentInfo> {
    let (Some(stem), Some(parent)) = (main_transcript.file_stem(), main_transcript.parent()) else { return Vec::new() };
    let mut files = Vec::new();
    collect_claude_subagent_files(&parent.join(stem).join("subagents"), 0, &mut files);
    files.sort();
    let mut out = Vec::new();
    for file in files {
        let cur = cursors.entry(file.clone()).or_insert_with(|| TranscriptCursor::for_claude_subagent(&file));
        if cur.advance().is_ok() { out.extend(cur.subagents()); }
    }
    out
}

pub(crate) fn collect_claude_subagent_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || out.len() >= 512 { return; }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() { continue; }
        let path = entry.path();
        if ft.is_dir() { collect_claude_subagent_files(&path, depth + 1, out); }
        else if ft.is_file() && entry.file_name().to_str().is_some_and(|s| s.starts_with("agent-") && s.ends_with(".jsonl")) { out.push(path); }
    }
}

fn set_state(agent: &mut SubagentInfo, state: SubagentState, ts: Option<u64>) {
    agent.state = state;
    agent.ended_at = if state.is_terminal() { ts.or(agent.ended_at) } else { None };
    agent.updated_at = ts.or(agent.updated_at);
}

fn parse_subagent_state(raw: &str, default: SubagentState) -> SubagentState {
    match raw.to_ascii_lowercase().as_str() {
        "pending_init" | "running" | "interacted" | "started" | "progress" | "tool_call" => SubagentState::Running,
        "completed" | "finished" => SubagentState::Completed,
        "failed" | "errored" | "error" => SubagentState::Failed,
        "killed" | "cancelled" | "canceled" => SubagentState::Cancelled,
        "interrupted" => SubagentState::Interrupted,
        _ => default,
    }
}

fn first_line_clipped(s: &str, max: usize) -> String { clip_chars(first_line(s), max) }
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else { return true };
    let mut pos = 0;
    while pos + needle.len() <= haystack.len() {
        let Some(rel) = haystack[pos..haystack.len() - rest.len()].iter().position(|&b| b == first) else { return false };
        let start = pos + rel;
        if haystack[start + 1..start + needle.len()] == *rest { return true; }
        pos = start + 1;
    }
    false
}
fn file_inode(meta: &fs::Metadata) -> Option<u64> {
    #[cfg(unix)] { use std::os::unix::fs::MetadataExt; Some(meta.ino()) }
    #[cfg(not(unix))] { let _ = meta; None }
}
fn file_mtime_ns(meta: &fs::Metadata) -> Option<u128> { meta.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_nanos()) }

fn read_prefix(file: &mut File, want: usize, buf: &mut [u8; HEAD_FINGERPRINT_BYTES]) -> Result<usize> {
    let want = want.min(HEAD_FINGERPRINT_BYTES);
    file.seek(SeekFrom::Start(0))?;
    let mut got = 0;
    while got < want {
        let n = file.read(&mut buf[got..want])?;
        if n == 0 { break; }
        got += n;
    }
    Ok(got)
}

fn compute_head_fingerprint(file: &mut File, len: usize, meta: &fs::Metadata, file_len: Option<u64>) -> Result<HeadFingerprint> {
    let mut buf = [0u8; HEAD_FINGERPRINT_BYTES];
    let got = read_prefix(file, len, &mut buf)?;
    Ok(HeadFingerprint { len: got, hash: fnv1a_64(&buf[..got]), inode: file_inode(meta), mtime_ns: file_mtime_ns(meta), file_len })
}

fn fingerprint_matches(file: &mut File, file_len: u64, meta: &fs::Metadata, fp: &HeadFingerprint) -> Result<bool> {
    if let (Some(a), Some(b)) = (fp.inode, file_inode(meta)) { if a != b { return Ok(false); } }
    if fp.len == 0 { return Ok(true); }
    if file_len < fp.len as u64 { return Ok(false); }
    let want = fp.len.min(HEAD_FINGERPRINT_BYTES);
    let mut buf = [0u8; HEAD_FINGERPRINT_BYTES];
    let got = read_prefix(file, want, &mut buf)?;
    Ok(got == want && fnv1a_64(&buf[..got]) == fp.hash)
}

fn is_async_claude_agent_launch(res_text: &str, obj: &Value) -> bool {
    if obj.get("toolUseResult").is_some_and(|tr| json_bool(tr, "isAsync") == Some(true) || tr.get("status").and_then(Value::as_str) == Some("async_launched")) {
        return true;
    }
    let low = res_text.to_ascii_lowercase();
    ["async_launched", "async agent launched", "launched in the background", "launched in background", "running in the background", "running in background"].iter().any(|p| low.contains(p))
}

fn extract_launched_agent_id(res_text: &str, obj: &Value) -> Option<String> {
    const KEYS: [&str; 4] = ["agentId", "agent_id", "taskId", "task_id"];
    if let Some(id) = obj.get("toolUseResult").and_then(|tr| json_str_any(tr, &KEYS)) { return Some(id.to_owned()); }
    for tag in ["task-id", "agent-id"] { if let Some(v) = extract_xml_tag(res_text, tag) { return Some(v); } }
    for key in KEYS { if let Some(v) = extract_json_string_field(res_text, key) { return Some(v); } }
    for line in res_text.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        if matches!(k.trim().to_ascii_lowercase().as_str(), "agentid" | "agent_id" | "agent-id" | "agent id" | "taskid" | "task_id" | "task-id" | "task id") {
            let tok = v.trim().split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '"')).next().unwrap_or_default();
            if !tok.is_empty() { return Some(tok.to_owned()); }
        }
    }
    None
}

fn is_claude_interrupt_text(text: &str) -> bool { text.trim_start().starts_with("[Request interrupted") }

fn extract_claude_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts.iter().filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn format_tool_line(name: &str, input: Option<&Value>) -> String {
    let arg = input.and_then(|v| json_str_any(v, &["file_path", "pattern", "command", "description", "prompt", "query", "url"])).unwrap_or_default();
    let first = arg.lines().next().unwrap_or_default().trim();
    if first.is_empty() { clip_chars(name.trim(), 120) } else { clip_chars(&format!("{} {first}", name.trim()), 120) }
}

fn mcp_server_from_tool(tool_name: &str) -> Option<&str> {
    let (s, t) = tool_name.strip_prefix("mcp__")?.split_once("__")?;
    (!s.trim().is_empty() && !t.trim().is_empty()).then_some(s.trim())
}

fn string_or_named_list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(|e| match e {
        Value::String(s) => (!s.trim().is_empty()).then(|| s.trim().to_owned()),
        Value::Object(_) => json_str(e, "name").map(str::to_owned),
        _ => None,
    }).collect()
}

fn extract_xml_tag(text: &str, tag: &str) -> Option<String> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let start = text.find(&open)? + open.len();
    let val = text[start..start + text[start..].find(&close)?].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

fn extract_agy_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Array(parts)) => parts.iter().filter_map(|p| match p {
            Value::String(s) => Some(s.as_str()),
            Value::Object(_) => json_str_any(p, &["text", "content"]),
            _ => None,
        }).collect::<Vec<_>>().join("\n").trim().to_owned(),
        _ => String::new(),
    }
}

fn unquote_arg(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        serde_json::from_str::<String>(t).map(|p| p.trim().to_owned()).unwrap_or_else(|_| t.trim_matches('"').trim().to_owned())
    } else { t.to_owned() }
}

fn extract_json_string_field(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let after = text[text.find(&needle)? + needle.len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let val = after[..after.find('"')?].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

fn extract_timestamp(obj: &Value) -> Option<u64> {
    ["timestamp", "ts", "created_at", "t"].iter().find_map(|k| obj.get(*k).and_then(parse_ts))
}

fn parse_ts(v: &Value) -> Option<u64> {
    match v {
        Value::String(s) => parse_iso8601_secs(s),
        Value::Number(n) => {
            let raw = n.as_u64().or_else(|| n.as_f64().filter(|f| f.is_finite() && *f > 0.0).map(|f| f as u64))?;
            if raw >= 10_000_000_000 { Some(raw / 1000) } else if raw > 0 { Some(raw) } else { None }
        }
        _ => None,
    }
}

pub fn parse_iso8601_secs(written: &str) -> Option<u64> {
    crate::util::time::parse_iso8601_secs(written).and_then(|s| u64::try_from(s).ok()).filter(|&at| at > 0)
}
