//! Incremental byte-offset JSONL transcript reader and instruction-file size check.
//!
//! Covers:
//! - F13 (Claude subagents) & F211 (Codex, Grok, and Antigravity native subagents)
//! - F204 (Context usage percentage and soft context-budget cue: normal / warm / hot)
//! - F183 (MCP server failure / needs-auth / pending surfacing + CLAUDE.md/AGENTS.md size check)
//! - F42 (Claude Esc / interrupt marker extraction, plus Codex/Grok turn interruption markers)
//!
//! Attribution: heuristics and record shapes are adapted from `r-spring/entomatical`
//! (`r-spring/entomatical`, branch `development/entomatica` at revision `1a7e7f0`,
//! licensed under GNU GPL version 3 per `LICENSE`):
//! - `src/sessions.ts` (`readSubagent`, `transcriptInterrupted`, `subagents`)
//! - `src/codex.ts` (`apply`, `codexSubagents`)
//! - `src/acpSessions.ts` (`parseGrokSubagentsFromFile`, `grokEventStatus`)
//! - `src/agyStore.ts` (`agyParentSubagentRoles`, `agyChildTranscriptState`)
//! - `src/activity-summary.ts` (`readTranscriptInsights`, `makeObservedContext`)
//! - `media/board/card.js` (F204 warm/hot context threshold cues: 65%/85% and 100k/160k)
//! - `src/strict-attest.ts` & `src/mcp-health.ts` (MCP failure extraction & 24 KiB instruction limit)
//!
//! Summary of changes: clean standalone Rust implementation with a persisted, serializable
//! byte-offset cursor (`TranscriptCursor`) that seeks directly to `cursor.offset`, never re-reads
//! unchanged/appended files from byte 0, resets cleanly only when a file shrinks (truncation or
//! rotation), and advances past complete `\n`-terminated lines only. Strictly read-only on all
//! provider files.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Default warning threshold for `CLAUDE.md` and `AGENTS.md` (24 KiB, matching F183).
pub const DEFAULT_INSTRUCTION_WARN_BYTES: u64 = 24 * 1024;
/// Instruction files checked by `check_instruction_file_sizes`.
pub const INSTRUCTION_FILES: [&str; 2] = ["CLAUDE.md", "AGENTS.md"];

/// Context fullness cue thresholds (F204, matching `media/board/card.js`).
pub const CONTEXT_WARM_PERCENT: u8 = 65;
pub const CONTEXT_HOT_PERCENT: u8 = 85;
pub const CONTEXT_WARM_TOKENS: u64 = 100_000;
pub const CONTEXT_HOT_TOKENS: u64 = 160_000;

/// Maximum bytes held for a single JSONL line before skipping past its newline.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Read buffer chunk size when streaming appended bytes.
const READ_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum number of deduplicated tool-use IDs remembered per cursor to bound memory.
const MAX_SEEN_TOOL_IDS: usize = 4096;
/// Number of leading bytes fingerprinted to detect rotation/overwrite at equal or greater length.
const HEAD_FINGERPRINT_BYTES: usize = 256;
/// Maximum queued Antigravity `invoke_subagent` calls waiting for their conversation ID.
const MAX_PENDING_AGY_SUBAGENTS: usize = 64;
/// The most sub-agent chips a card is sent (`TranscriptCursor::card_subagents`).
pub const CARD_SUBAGENTS: usize = 64;

/// Which provider wrote a transcript JSONL file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    #[default]
    Claude,
    Codex,
    Grok,
    Antigravity,
}

impl ProviderKind {
    /// The transcript kind a board provider writes, or None for a provider this reader does not
    /// know.
    pub fn of(provider: &str) -> Option<Self> {
        match provider {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "grok" => Some(Self::Grok),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }
}

/// Lifecycle state of an extracted native subagent (F13 / F211).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentState {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl SubagentState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Summary of one native subagent extracted incrementally from a transcript (F13 / F211).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    pub role: String,
    pub state: SubagentState,
    pub steps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doing: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// Soft context-budget cue derived from transcript token/context fields (F204).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ContextBudgetCue {
    #[default]
    Normal,
    Warm,
    Hot,
}

impl ContextBudgetCue {
    /// Compute percentage (when `limit` is known) and soft cue from observed context tokens.
    pub fn evaluate(tokens: u64, limit: Option<u64>) -> (Option<u8>, Self) {
        if let Some(lim) = limit.filter(|&l| l > 0) {
            let pct = (((tokens as f64 / lim as f64) * 100.0).round() as u64).min(100) as u8;
            let cue = if pct >= CONTEXT_HOT_PERCENT {
                Self::Hot
            } else if pct >= CONTEXT_WARM_PERCENT {
                Self::Warm
            } else {
                Self::Normal
            };
            (Some(pct), cue)
        } else {
            let cue = if tokens >= CONTEXT_HOT_TOKENS {
                Self::Hot
            } else if tokens >= CONTEXT_WARM_TOKENS {
                Self::Warm
            } else {
                Self::Normal
            };
            (None, cue)
        }
    }

    pub fn handoff_suggested(self) -> bool {
        matches!(self, Self::Warm | Self::Hot)
    }

    pub fn message(self) -> Option<&'static str> {
        self.handoff_suggested()
            .then_some("Context is getting full. Write a handoff doc and continue in a fresh session.")
    }
}

/// Observed context window fullness and soft handoff cue (F204).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    pub cue: ContextBudgetCue,
    pub handoff_suggested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

/// MCP server health extracted from Claude transcripts (F183).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpHealth {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub failed: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub needs_auth: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending: BTreeSet<String>,
}

impl McpHealth {
    pub fn has_problems(&self) -> bool {
        !self.failed.is_empty() || !self.needs_auth.is_empty()
    }

    fn mark_connected(&mut self, server: &str) {
        self.failed.remove(server);
        self.needs_auth.remove(server);
        self.pending.remove(server);
    }

    fn mark_pending(&mut self, server: &str) {
        if !server.is_empty() {
            self.failed.remove(server);
            self.needs_auth.remove(server);
            self.pending.insert(server.to_owned());
        }
    }

    fn mark_needs_auth(&mut self, server: &str) {
        if !server.is_empty() {
            self.pending.remove(server);
            self.needs_auth.insert(server.to_owned());
        }
    }

    fn mark_failed(&mut self, server: &str) {
        if !server.is_empty() {
            self.pending.remove(server);
            self.failed.insert(server.to_owned());
        }
    }
}

/// Pending Antigravity `invoke_subagent` call metadata waiting for its `conversationId`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PendingAgySubagent {
    role: String,
    description: String,
    started_at: Option<u64>,
}

/// Fingerprint of a transcript's identity and leading bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HeadFingerprint {
    len: usize,
    hash: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inode: Option<u64>,
}

/// Accumulated incremental state carried inside `TranscriptCursor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptState {
    /// Subagents observed in this transcript, keyed by subagent ID.
    #[serde(default)]
    pub subagents: BTreeMap<String, SubagentInfo>,
    /// Latest observed context usage and soft cue (F204).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
    /// Observed MCP server connection health (F183).
    #[serde(default)]
    pub mcp: McpHealth,
    /// Whether the latest user/assistant turn carries an Esc / interrupt marker (F42).
    #[serde(default)]
    pub interrupted: bool,
    /// Total interrupt markers observed since cursor start or last reset (F42).
    #[serde(default)]
    pub interrupt_count: u32,
    /// Timestamp of the most recent interrupt marker (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_interrupt_at: Option<u64>,
    /// First line of the most recent interrupt marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_interrupt_text: Option<String>,
    /// Tool-use IDs already counted in FIFO order (prevents duplicate step counts on streamed chunks).
    #[serde(default)]
    seen_tool_ids: VecDeque<String>,
    /// Maps async Claude launched task/agent IDs back to their original `tool_use_id` entry.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    claude_task_aliases: BTreeMap<String, String>,
    /// FIFO queue of pending Antigravity `invoke_subagent` calls awaiting conversation IDs.
    #[serde(default)]
    pending_agy_subagents: VecDeque<PendingAgySubagent>,
    /// Synthetic sequence counter when a Grok subagent event omits an explicit ID.
    #[serde(default)]
    next_seq: u64,
    /// When this cursor tracks a single standalone subagent transcript (e.g. Claude `agent-<id>.jsonl`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    standalone_subagent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    standalone_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    standalone_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    standalone_parent_id: Option<String>,
}

/// Persisted incremental byte-offset cursor `(path, offset, state)` over a JSONL transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptCursor {
    pub path: PathBuf,
    #[serde(default)]
    pub provider: ProviderKind,
    #[serde(default)]
    pub offset: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    head_fingerprint: Option<HeadFingerprint>,
    #[serde(default)]
    pub state: TranscriptState,
}

/// Metrics returned by one `TranscriptCursor::advance` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdvanceReport {
    /// Bytes newly read from disk during this call (0 when unchanged).
    pub bytes_read: u64,
    /// Complete `\n`-terminated lines parsed during this call.
    pub lines_parsed: usize,
    /// True if the file shrank below `offset` or its head fingerprint changed (rotation/overwrite) and the cursor reset to 0.
    pub reset: bool,
    /// Resulting committed byte offset (always aligned to a complete line boundary or 0).
    pub offset: u64,
}

impl TranscriptCursor {
    /// Create a fresh cursor positioned at byte 0 for a session transcript.
    pub fn new(path: impl Into<PathBuf>, provider: ProviderKind) -> Self {
        Self {
            path: path.into(),
            provider,
            offset: 0,
            head_fingerprint: None,
            state: TranscriptState::default(),
        }
    }

    /// Create a cursor targeting a standalone Claude subagent transcript (`agent-<id>.jsonl`).
    /// Reads an adjacent `.meta.json` if present (strictly read-only).
    pub fn for_claude_subagent(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut cursor = Self::new(path.clone(), ProviderKind::Claude);
        cursor.init_claude_subagent_meta();
        cursor
    }

    fn init_claude_subagent_meta(&mut self) {
        let stem = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let id = stem
            .strip_prefix("agent-")
            .and_then(|s| s.strip_suffix(".jsonl"))
            .unwrap_or(stem)
            .to_owned();
        if id.is_empty() {
            return;
        }
        let meta_path = self.path.with_extension("meta.json");
        let (mut role, mut description, mut parent_id) = ("agent".to_owned(), String::new(), None);
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(meta) = serde_json::from_str::<Value>(&raw) {
                if let Some(t) = meta.get("agentType").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    role = t.to_owned();
                }
                if let Some(d) = meta.get("description").and_then(Value::as_str).map(str::trim) {
                    description = clip_chars(d, 120);
                }
                if let Some(p) = meta.get("parentAgentId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    parent_id = Some(p.to_owned());
                }
            }
        }
        self.state.standalone_subagent_id = Some(id);
        self.state.standalone_role = Some(role);
        self.state.standalone_description = Some(description);
        self.state.standalone_parent_id = parent_id;
    }

    /// Incrementally read newly appended complete lines from `self.offset`.
    ///
    /// - Seeks directly to `self.offset`; unchanged files report zero `bytes_read`.
    /// - Resets cleanly to byte 0 and clears accumulated state if `file_len < self.offset` or if
    ///   the leading-byte fingerprint / Unix inode changed.
    /// - Leaves an unterminated trailing partial line unconsumed so the next call parses it whole.
    pub fn advance(&mut self) -> Result<AdvanceReport> {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(AdvanceReport {
                    bytes_read: 0,
                    lines_parsed: 0,
                    reset: false,
                    offset: self.offset,
                });
            }
            Err(err) => {
                return Err(err).with_context(|| format!("open transcript {}", self.path.display()));
            }
        };
        let meta = file
            .metadata()
            .with_context(|| format!("stat transcript {}", self.path.display()))?;
        if !meta.is_file() {
            return Ok(AdvanceReport {
                bytes_read: 0,
                lines_parsed: 0,
                reset: false,
                offset: self.offset,
            });
        }
        let len = meta.len();
        let mut reset = false;
        let fingerprint_mismatch = if len >= self.offset && self.offset > 0 {
            if let Some(ref fp) = self.head_fingerprint {
                !fingerprint_matches(&mut file, len, &meta, fp)
                    .with_context(|| format!("fingerprint transcript {}", self.path.display()))?
            } else {
                false
            }
        } else {
            false
        };
        if len < self.offset || fingerprint_mismatch {
            let standalone = self.state.standalone_subagent_id.is_some();
            self.offset = 0;
            self.head_fingerprint = None;
            self.state = TranscriptState::default();
            if standalone {
                self.init_claude_subagent_meta();
            }
            reset = true;
        }
        if len == self.offset {
            if self.offset > 0 && self.head_fingerprint.is_none() {
                let want = (self.offset as usize).min(HEAD_FINGERPRINT_BYTES);
                if let Ok(fp) = compute_head_fingerprint(&mut file, want, &meta) {
                    self.head_fingerprint = Some(fp);
                }
            }
            return Ok(AdvanceReport {
                bytes_read: 0,
                lines_parsed: 0,
                reset,
                offset: self.offset,
            });
        }

        let start_offset = self.offset;
        file.seek(SeekFrom::Start(start_offset))
            .with_context(|| format!("seek transcript {}", self.path.display()))?;

        let mut buf = [0u8; READ_CHUNK_BYTES];
        let mut bytes_read: u64 = 0;
        let mut lines_parsed: usize = 0;
        let mut committed_offset = start_offset;
        let mut pending: Vec<u8> = Vec::new();
        let mut skipping_oversized = false;
        let mut pos = start_offset;

        while pos < len {
            let to_read = ((len - pos) as usize).min(buf.len());
            let n = file
                .read(&mut buf[..to_read])
                .with_context(|| format!("read transcript {}", self.path.display()))?;
            if n == 0 {
                break;
            }
            bytes_read += n as u64;
            let chunk_start = pos;
            pos += n as u64;
            let slice = &buf[..n];

            let mut idx = 0usize;
            while let Some(rel_nl) = slice[idx..].iter().position(|&b| b == b'\n') {
                let nl = idx + rel_nl;
                let piece = &slice[idx..nl];
                idx = nl + 1;
                let line_end_offset = chunk_start + idx as u64;

                if skipping_oversized {
                    skipping_oversized = false;
                    pending.clear();
                    committed_offset = line_end_offset;
                    continue;
                }

                if pending.is_empty() {
                    let trimmed = strip_cr(piece);
                    if !trimmed.is_empty() {
                        self.apply_line(trimmed);
                    }
                } else {
                    if pending.len() + piece.len() <= MAX_LINE_BYTES {
                        pending.extend_from_slice(piece);
                        let trimmed = strip_cr(&pending);
                        if !trimmed.is_empty() {
                            self.apply_line(trimmed);
                        }
                    }
                    pending.clear();
                }
                lines_parsed += 1;
                committed_offset = line_end_offset;
            }

            if idx < n && !skipping_oversized {
                let rem = &slice[idx..];
                if pending.len() + rem.len() > MAX_LINE_BYTES {
                    pending.clear();
                    skipping_oversized = true;
                } else {
                    pending.extend_from_slice(rem);
                }
            }
        }

        // Only commit past complete '\n'-terminated lines; any partial trailing bytes remain unread.
        self.offset = committed_offset;
        if committed_offset > 0 {
            let want = (committed_offset as usize).min(HEAD_FINGERPRINT_BYTES);
            let need_fp = self
                .head_fingerprint
                .as_ref()
                .is_none_or(|fp| fp.len < want);
            if need_fp {
                if let Ok(fp) = compute_head_fingerprint(&mut file, want, &meta) {
                    self.head_fingerprint = Some(fp);
                }
            }
        }
        Ok(AdvanceReport {
            bytes_read,
            lines_parsed,
            reset,
            offset: self.offset,
        })
    }

    /// Return all extracted subagents in deterministic ID order.
    pub fn subagents(&self) -> Vec<SubagentInfo> {
        self.state.subagents.values().cloned().collect()
    }

    /// Bring a saved cursor up to date, or start one when none was saved for this file and
    /// provider. Only what was appended since the saved offset is read. Returns the cursor and
    /// whether reading it moved it, so that a caller keeps it again only then.
    pub fn resume(saved: Option<&str>, path: &Path, provider: ProviderKind) -> Result<(Self, bool)> {
        let kept = saved
            .and_then(|text| serde_json::from_str::<Self>(text).ok())
            .filter(|c| c.path == path && c.provider == provider);
        let mut cursor = kept.unwrap_or_else(|| Self::new(path, provider));
        let report = cursor.advance()?;
        Ok((cursor, report.lines_parsed > 0 || report.reset))
    }

    /// The sub-agent chips a card shows (`card-badges.js` `renderSubagents`): `{ id, role, state,
    /// steps }` in id order. At most `CARD_SUBAGENTS`, the running ones first, then the newest.
    pub fn card_subagents(&self) -> Value {
        let mut all: Vec<&SubagentInfo> = self.state.subagents.values().collect();
        if all.len() > CARD_SUBAGENTS {
            all.sort_by_key(|a| {
                (
                    a.state.is_terminal(),
                    std::cmp::Reverse(a.updated_at.or(a.ended_at).or(a.started_at).unwrap_or(0)),
                )
            });
            all.truncate(CARD_SUBAGENTS);
            all.sort_by(|a, b| a.id.cmp(&b.id));
        }
        Value::Array(
            all.into_iter()
                .map(|a| json!({ "id": a.id, "role": a.role, "state": a.state, "steps": a.steps }))
                .collect(),
        )
    }

    /// The context meter a card shows (`card-badges.js` `renderContextWarmth`): `{ percent, tier,
    /// tokens, limit, source }`, or None before the transcript has said how full it is. `percent`
    /// and `limit` are null when the transcript names no context window.
    pub fn card_context_budget(&self) -> Option<Value> {
        let used = self.state.context.as_ref()?;
        Some(json!({
            "percent": used.percent,
            "tier": used.cue,
            "tokens": used.tokens,
            "limit": used.limit,
            "source": "transcript",
        }))
    }

    /// Put what a card shows of this transcript into a task's detail: `subagents` and
    /// `context_budget` always, and `interrupt_marker` while the latest turn is interrupted.
    /// Nothing else in the detail is touched; `context` there is the task's linked context.
    pub fn fill_card(&self, detail: &mut Value) {
        detail["subagents"] = self.card_subagents();
        detail["context_budget"] = self.card_context_budget().unwrap_or(Value::Null);
        if let Some(marker) = self.card_interrupt() {
            detail["interrupt_marker"] = marker;
        }
    }

    /// The Esc / interrupt marker of the latest turn (F42), only while that turn is the one
    /// interrupted: `{ at, text, count }`.
    pub fn card_interrupt(&self) -> Option<Value> {
        let s = &self.state;
        s.interrupted.then(|| {
            json!({ "at": s.last_interrupt_at, "text": s.last_interrupt_text, "count": s.interrupt_count })
        })
    }

    fn apply_line(&mut self, line: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if !value.is_object() {
            return;
        }
        if self.state.standalone_subagent_id.is_some() {
            self.apply_claude_subagent_line(&value);
            return;
        }
        match self.provider {
            ProviderKind::Claude => self.apply_claude_line(&value),
            ProviderKind::Codex => self.apply_codex_line(&value),
            ProviderKind::Grok => self.apply_grok_line(&value),
            ProviderKind::Antigravity => self.apply_antigravity_line(&value),
        }
    }

    fn apply_claude_line(&mut self, obj: &Value) {
        let ts = extract_timestamp(obj);
        let record_type = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        let is_sidechain = obj.get("isSidechain").and_then(Value::as_bool).unwrap_or(false);

        // 1. Context usage extraction (F204)
        if !is_sidechain {
            self.extract_claude_context(obj, ts);
        }

        // 2. MCP health extraction (F183)
        self.extract_claude_mcp(obj, record_type);

        // 3. Esc / Interrupt marker extraction (F42)
        if !is_sidechain && (record_type == "user" || record_type == "assistant") {
            let content = obj.get("message").and_then(|m| m.get("content"));
            let text = extract_claude_text(content);
            if record_type == "user" && is_claude_interrupt_text(&text) {
                self.state.interrupted = true;
                self.state.interrupt_count = self.state.interrupt_count.saturating_add(1);
                self.state.last_interrupt_at = ts;
                self.state.last_interrupt_text = Some(first_line_clipped(&text, 160));
            } else if !text.trim().is_empty() || has_claude_tool_blocks(content) {
                self.state.interrupted = false;
            }
        }

        // 4. Native Claude subagent tracking from main transcript (F13)
        if record_type == "assistant" && !is_sidechain {
            if let Some(parts) = obj
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            {
                for part in parts {
                    if part.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    let tool_name = part.get("name").and_then(Value::as_str).unwrap_or_default();
                    if !matches!(tool_name, "Agent" | "Task") {
                        continue;
                    }
                    let Some(id) = part.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let input = part.get("input").and_then(Value::as_object);
                    let role = input
                        .and_then(|m| m.get("subagent_type").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("agent")
                        .to_owned();
                    let description = input
                        .and_then(|m| m.get("description").or_else(|| m.get("prompt")).and_then(Value::as_str))
                        .map(|s| first_line_clipped(s, 120))
                        .unwrap_or_default();
                    let model = input
                        .and_then(|m| m.get("model").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let effort = input
                        .and_then(|m| m.get("effort").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let entry = self
                        .state
                        .subagents
                        .entry(id.to_owned())
                        .or_insert_with(|| SubagentInfo {
                            id: id.to_owned(),
                            role: role.clone(),
                            state: SubagentState::Running,
                            steps: 0,
                            started_at: ts,
                            ended_at: None,
                            updated_at: ts,
                            description: description.clone(),
                            doing: if description.is_empty() {
                                "starting".to_owned()
                            } else {
                                description.clone()
                            },
                            model: model.clone(),
                            effort: effort.clone(),
                            parent_id: None,
                        });
                    if entry.started_at.is_none() {
                        entry.started_at = ts;
                    }
                    if let Some(t) = ts {
                        entry.updated_at = Some(entry.updated_at.map_or(t, |prev| prev.max(t)));
                    }
                }
            }
        } else if record_type == "user" && !is_sidechain {
            // Check tool_result blocks completing a foreground Agent/Task tool call (or launching an async one).
            if let Some(parts) = obj
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            {
                for part in parts {
                    if part.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let Some(tool_id) = part.get("tool_use_id").and_then(Value::as_str) else {
                        continue;
                    };
                    if let Some(agent) = self.state.subagents.get_mut(tool_id) {
                        let is_error = part.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        let res_text = extract_claude_text(part.get("content"));
                        if is_error {
                            agent.state = SubagentState::Failed;
                            agent.ended_at = ts.or(agent.ended_at);
                        } else if is_claude_interrupt_text(&res_text) {
                            agent.state = SubagentState::Interrupted;
                            agent.ended_at = ts.or(agent.ended_at);
                        } else if is_async_claude_agent_launch(&res_text, obj) {
                            agent.state = SubagentState::Running;
                            agent.ended_at = None;
                            if let Some(launched_id) = extract_launched_agent_id(&res_text, obj) {
                                if launched_id != tool_id {
                                    if self.state.claude_task_aliases.len() >= MAX_SEEN_TOOL_IDS {
                                        self.state.claude_task_aliases.pop_first();
                                    }
                                    self.state
                                        .claude_task_aliases
                                        .insert(launched_id, tool_id.to_owned());
                                }
                            }
                        } else {
                            agent.state = SubagentState::Completed;
                            agent.ended_at = ts.or(agent.ended_at);
                        }
                        agent.updated_at = ts.or(agent.updated_at);
                        if !res_text.trim().is_empty() {
                            agent.doing = first_line_clipped(&res_text, 120);
                        }
                    }
                }
            }
            // Check background <task-notification> completions carrying <task-id> and <status>.
            let text = extract_claude_text(obj.get("message").and_then(|m| m.get("content")));
            if text.contains("<task-notification>") {
                if let Some(task_id) = extract_xml_tag(&text, "task-id") {
                    let target_id = self
                        .state
                        .claude_task_aliases
                        .get(&task_id)
                        .cloned()
                        .unwrap_or(task_id);
                    let status = extract_xml_tag(&text, "status").unwrap_or_default();
                    let summary = extract_xml_tag(&text, "summary").unwrap_or_default();
                    let new_state = match status.to_ascii_lowercase().as_str() {
                        "failed" | "error" => SubagentState::Failed,
                        "killed" | "cancelled" | "canceled" => SubagentState::Cancelled,
                        "interrupted" => SubagentState::Interrupted,
                        _ => SubagentState::Completed,
                    };
                    let entry = self
                        .state
                        .subagents
                        .entry(target_id.clone())
                        .or_insert_with(|| SubagentInfo {
                            id: target_id,
                            role: "agent".to_owned(),
                            state: new_state,
                            steps: 0,
                            started_at: ts,
                            ended_at: ts,
                            updated_at: ts,
                            description: String::new(),
                            doing: String::new(),
                            model: None,
                            effort: None,
                            parent_id: None,
                        });
                    entry.state = new_state;
                    entry.ended_at = ts.or(entry.ended_at);
                    entry.updated_at = ts.or(entry.updated_at);
                    if !summary.is_empty() {
                        entry.doing = first_line_clipped(&summary, 120);
                    }
                }
            }
        }
    }

    fn apply_claude_subagent_line(&mut self, obj: &Value) {
        let Some(id) = self.state.standalone_subagent_id.clone() else {
            return;
        };
        let ts = extract_timestamp(obj);
        let role = self
            .state
            .standalone_role
            .clone()
            .unwrap_or_else(|| "agent".to_owned());
        let description = self
            .state
            .standalone_description
            .clone()
            .unwrap_or_default();
        let parent_id = self.state.standalone_parent_id.clone();

        let entry = self
            .state
            .subagents
            .entry(id.clone())
            .or_insert_with(|| SubagentInfo {
                id,
                role,
                state: SubagentState::Running,
                steps: 0,
                started_at: ts,
                ended_at: None,
                updated_at: ts,
                description,
                doing: "starting".to_owned(),
                model: None,
                effort: None,
                parent_id,
            });
        if entry.started_at.is_none() {
            entry.started_at = ts;
        }
        if let Some(t) = ts {
            entry.updated_at = Some(entry.updated_at.map_or(t, |prev| prev.max(t)));
        }

        let record_type = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        let is_api_err = obj.get("isApiErrorMessage").and_then(Value::as_bool).unwrap_or(false);
        let subtype = obj.get("subtype").and_then(Value::as_str).unwrap_or_default();
        let err_str = obj
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if record_type == "error" || is_api_err || subtype == "error" || err_str.is_some() {
            let msg = err_str
                .or_else(|| obj.get("message").and_then(Value::as_str))
                .unwrap_or("error");
            entry.doing = first_line_clipped(msg, 120);
            entry.state = SubagentState::Failed;
            entry.ended_at = ts.or(entry.ended_at);
            return;
        }

        if record_type == "user" {
            let text = extract_claude_text(obj.get("message").and_then(|m| m.get("content")));
            if is_claude_interrupt_text(&text) {
                entry.state = SubagentState::Interrupted;
                entry.doing = first_line_clipped(&text, 120);
                entry.ended_at = ts.or(entry.ended_at);
                self.state.interrupted = true;
                self.state.interrupt_count = self.state.interrupt_count.saturating_add(1);
                self.state.last_interrupt_at = ts;
                self.state.last_interrupt_text = Some(first_line_clipped(&text, 160));
            }
            return;
        }

        if record_type != "assistant" {
            return;
        }
        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            return;
        };
        if let Some(model) = msg.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            entry.model = Some(model.to_owned());
        }
        let Some(parts) = msg.get("content").and_then(Value::as_array) else {
            return;
        };
        let mut new_tool_ids: Vec<String> = Vec::new();
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    let tool_id = part.get("id").and_then(Value::as_str).filter(|s| !s.is_empty());
                    let already = tool_id.is_some_and(|tid| {
                        self.state.seen_tool_ids.iter().any(|existing| existing == tid)
                    });
                    if !already {
                        entry.steps = entry.steps.saturating_add(1);
                        if let Some(tid) = tool_id {
                            new_tool_ids.push(tid.to_owned());
                        }
                    }
                    let name = part.get("name").and_then(Value::as_str).unwrap_or("tool");
                    entry.doing = format_tool_line(name, part.get("input"));
                }
                Some("text") => {
                    if let Some(txt) = part.get("text").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                        entry.doing = first_line_clipped(txt, 120);
                    }
                }
                _ => {}
            }
        }
        let stop_reason = msg.get("stop_reason").and_then(Value::as_str).unwrap_or_default();
        if is_claude_interrupt_text(&entry.doing) {
            entry.state = SubagentState::Interrupted;
            entry.ended_at = ts.or(entry.ended_at);
        } else if is_claude_error_prefix(&entry.doing) {
            entry.state = SubagentState::Failed;
            entry.ended_at = ts.or(entry.ended_at);
        } else if !stop_reason.is_empty() && stop_reason != "tool_use" && stop_reason != "pause_turn" {
            entry.state = SubagentState::Completed;
            entry.ended_at = ts.or(entry.ended_at);
        } else {
            entry.state = SubagentState::Running;
            entry.ended_at = None;
        }
        for tid in new_tool_ids {
            if self.state.seen_tool_ids.iter().any(|existing| existing == &tid) {
                continue;
            }
            while self.state.seen_tool_ids.len() >= MAX_SEEN_TOOL_IDS {
                self.state.seen_tool_ids.pop_front();
            }
            self.state.seen_tool_ids.push_back(tid);
        }
    }

    fn extract_claude_context(&mut self, obj: &Value, ts: Option<u64>) {
        let usage = obj
            .get("message")
            .and_then(|m| m.get("usage"))
            .or_else(|| obj.get("usage"));
        let Some(u) = usage.and_then(Value::as_object) else {
            return;
        };
        let Some(input) = u.get("input_tokens").and_then(Value::as_u64) else {
            return;
        };
        let cache_read = u.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_create = u
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tokens = input.saturating_add(cache_read).saturating_add(cache_create);
        let limit = u
            .get("context_window")
            .or_else(|| obj.get("context_window"))
            .or_else(|| obj.get("message").and_then(|m| m.get("context_window")))
            .and_then(Value::as_u64)
            .filter(|&l| l > 0);
        let (percent, cue) = ContextBudgetCue::evaluate(tokens, limit);
        self.state.context = Some(ContextUsage {
            tokens,
            limit,
            percent,
            cue,
            handoff_suggested: cue.handoff_suggested(),
            updated_at: ts,
        });
    }

    fn extract_claude_mcp(&mut self, obj: &Value, record_type: &str) {
        // Headless stream-json `system` events carrying `mcp_servers` or `tools`.
        if record_type == "system" {
            if let Some(servers) = obj.get("mcp_servers").and_then(Value::as_array) {
                for entry in servers {
                    if let Some(name) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        self.state.mcp.mark_connected(name);
                    } else if let Some(map) = entry.as_object() {
                        let Some(name) = map.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                            continue;
                        };
                        let status = map.get("status").and_then(Value::as_str).unwrap_or("connected");
                        match status {
                            "connected" => self.state.mcp.mark_connected(name),
                            "pending" => self.state.mcp.mark_pending(name),
                            "needs-auth" | "needs_auth" => self.state.mcp.mark_needs_auth(name),
                            _ => self.state.mcp.mark_failed(name),
                        }
                    }
                }
            }
            if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
                for tool in tools {
                    if let Some(server) = tool.as_str().and_then(mcp_server_from_tool) {
                        self.state.mcp.mark_connected(server);
                    }
                }
            }
        }

        // Interactive Claude transcript attachments (`deferred_tools_delta`, `mcp_instructions_delta`).
        if record_type == "attachment" {
            let Some(att) = obj.get("attachment").and_then(Value::as_object) else {
                return;
            };
            match att.get("type").and_then(Value::as_str) {
                Some("deferred_tools_delta") => {
                    for key in ["addedNames", "readdedNames"] {
                        for name in string_or_named_list(att.get(key)) {
                            if let Some(server) = mcp_server_from_tool(&name) {
                                self.state.mcp.mark_connected(server);
                            }
                        }
                    }
                    for name in string_or_named_list(att.get("failedMcpServers")) {
                        self.state.mcp.mark_failed(&name);
                    }
                    for name in string_or_named_list(att.get("needsAuthMcpServers")) {
                        self.state.mcp.mark_needs_auth(&name);
                    }
                    for name in string_or_named_list(att.get("pendingMcpServers")) {
                        self.state.mcp.mark_pending(&name);
                    }
                }
                Some("mcp_instructions_delta") => {
                    for name in string_or_named_list(att.get("addedNames")) {
                        self.state.mcp.mark_connected(&name);
                    }
                }
                _ => {}
            }
        }
    }

    fn apply_codex_line(&mut self, obj: &Value) {
        let ts = extract_timestamp(obj);
        let Some(payload) = obj.get("payload").and_then(Value::as_object) else {
            return;
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                // Child rollout self-identification via `source.subagent.thread_spawn`.
                if let Some(spawn) = payload
                    .get("source")
                    .and_then(|s| s.get("subagent"))
                    .and_then(|s| s.get("thread_spawn"))
                    .and_then(Value::as_object)
                {
                    let Some(id) = payload.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                        return;
                    };
                    let role = spawn
                        .get("agent_nickname")
                        .or_else(|| spawn.get("agent_role"))
                        .and_then(Value::as_str)
                        .unwrap_or("agent")
                        .to_owned();
                    let parent_id = spawn
                        .get("parent_thread_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let description = spawn
                        .get("agent_path")
                        .and_then(Value::as_str)
                        .map(|s| first_line_clipped(s, 120))
                        .unwrap_or_default();
                    let started = payload
                        .get("timestamp")
                        .and_then(parse_timestamp_value)
                        .or(ts);
                    self.state.subagents.entry(id.to_owned()).or_insert_with(|| SubagentInfo {
                        id: id.to_owned(),
                        role,
                        state: SubagentState::Running,
                        steps: 0,
                        started_at: started,
                        ended_at: None,
                        updated_at: started,
                        description,
                        doing: "starting".to_owned(),
                        model: None,
                        effort: None,
                        parent_id,
                    });
                }
            }
            Some("event_msg") => {
                match payload.get("type").and_then(Value::as_str) {
                    Some("task_started") => {
                        self.state.interrupted = false;
                    }
                    Some("task_complete") => {
                        self.state.interrupted = false;
                        // If tracking a child rollout directly, mark it completed.
                        if self.state.subagents.len() == 1 {
                            if let Some(only) = self.state.subagents.values_mut().next() {
                                if only.parent_id.is_some() {
                                    only.state = SubagentState::Completed;
                                    only.ended_at = ts.or(only.ended_at);
                                    only.updated_at = ts.or(only.updated_at);
                                }
                            }
                        }
                    }
                    Some("turn_aborted") => {
                        self.state.interrupted = true;
                        self.state.interrupt_count = self.state.interrupt_count.saturating_add(1);
                        self.state.last_interrupt_at = ts;
                        self.state.last_interrupt_text = Some("Codex turn aborted".to_owned());
                        if self.state.subagents.len() == 1 {
                            if let Some(only) = self.state.subagents.values_mut().next() {
                                if only.parent_id.is_some() {
                                    only.state = SubagentState::Interrupted;
                                    only.ended_at = ts.or(only.ended_at);
                                    only.updated_at = ts.or(only.updated_at);
                                }
                            }
                        }
                    }
                    Some("token_count") => {
                        if let Some(info) = payload.get("info").and_then(Value::as_object) {
                            if let Some(tokens) = info
                                .get("last_token_usage")
                                .and_then(|u| u.get("input_tokens"))
                                .and_then(Value::as_u64)
                            {
                                let limit = info
                                    .get("model_context_window")
                                    .and_then(Value::as_u64)
                                    .filter(|&l| l > 0);
                                let (percent, cue) = ContextBudgetCue::evaluate(tokens, limit);
                                self.state.context = Some(ContextUsage {
                                    tokens,
                                    limit,
                                    percent,
                                    cue,
                                    handoff_suggested: cue.handoff_suggested(),
                                    updated_at: ts,
                                });
                            }
                        }
                    }
                    Some("item_completed") => {
                        let Some(item) = payload.get("item").and_then(Value::as_object) else {
                            return;
                        };
                        match item.get("type").and_then(Value::as_str) {
                            Some("SubAgentActivity") => {
                                let Some(id) = item
                                    .get("agent_thread_id")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                else {
                                    return;
                                };
                                let kind = item.get("kind").and_then(Value::as_str).unwrap_or_default();
                                let new_state = codex_kind_to_state(kind);
                                let entry = self
                                    .state
                                    .subagents
                                    .entry(id.to_owned())
                                    .or_insert_with(|| SubagentInfo {
                                        id: id.to_owned(),
                                        role: item
                                            .get("agent_role")
                                            .or_else(|| item.get("agent_nickname"))
                                            .and_then(Value::as_str)
                                            .unwrap_or("agent")
                                            .to_owned(),
                                        state: new_state,
                                        steps: 0,
                                        started_at: ts,
                                        ended_at: None,
                                        updated_at: ts,
                                        description: String::new(),
                                        doing: if kind == "started" {
                                            "starting".to_owned()
                                        } else {
                                            kind.to_owned()
                                        },
                                        model: None,
                                        effort: None,
                                        parent_id: None,
                                    });
                                if entry.started_at.is_none() {
                                    entry.started_at = ts;
                                }
                                if let Some(path) = item.get("agent_path").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                    entry.description = first_line_clipped(path, 120);
                                }
                                if let Some(model) = item.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                    entry.model = Some(model.to_owned());
                                }
                                if let Some(effort) = item.get("reasoning_effort").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                    entry.effort = Some(effort.to_owned());
                                }
                                if matches!(kind, "interacted" | "progress" | "tool_call") {
                                    entry.steps = entry.steps.saturating_add(1);
                                }
                                entry.state = new_state;
                                if new_state.is_terminal() {
                                    entry.ended_at = ts.or(entry.ended_at);
                                } else {
                                    entry.ended_at = None;
                                }
                                if !kind.is_empty() {
                                    entry.doing = if kind == "started" {
                                        "starting".to_owned()
                                    } else {
                                        kind.to_owned()
                                    };
                                }
                                entry.updated_at = ts.or(entry.updated_at);
                            }
                            Some("CollabAgentToolCall") => {
                                let prompt_desc = item
                                    .get("prompt")
                                    .and_then(Value::as_str)
                                    .map(|s| first_line_clipped(s, 120))
                                    .unwrap_or_default();
                                let states = item.get("agents_states").and_then(Value::as_object);
                                for receiver in item
                                    .get("receiver_agents")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                {
                                    let Some(id) = receiver
                                        .get("thread_id")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                    else {
                                        continue;
                                    };
                                    let raw_state = states
                                        .and_then(|m| m.get(id))
                                        .and_then(Value::as_str)
                                        .unwrap_or("running");
                                    let new_state = codex_collab_state(raw_state);
                                    let role = receiver
                                        .get("agent_nickname")
                                        .or_else(|| receiver.get("agent_role"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("agent")
                                        .to_owned();
                                    let entry = self
                                        .state
                                        .subagents
                                        .entry(id.to_owned())
                                        .or_insert_with(|| SubagentInfo {
                                            id: id.to_owned(),
                                            role: role.clone(),
                                            state: new_state,
                                            steps: 0,
                                            started_at: ts,
                                            ended_at: None,
                                            updated_at: ts,
                                            description: prompt_desc.clone(),
                                            doing: raw_state.to_owned(),
                                            model: None,
                                            effort: None,
                                            parent_id: None,
                                        });
                                    if entry.role == "agent" && role != "agent" {
                                        entry.role = role;
                                    }
                                    if entry.description.is_empty() && !prompt_desc.is_empty() {
                                        entry.description = prompt_desc.clone();
                                    }
                                    if matches!(raw_state, "running" | "interacted") {
                                        entry.steps = entry.steps.saturating_add(1);
                                    }
                                    entry.state = new_state;
                                    entry.doing = raw_state.to_owned();
                                    entry.updated_at = ts.or(entry.updated_at);
                                    if new_state.is_terminal() {
                                        entry.ended_at = ts.or(entry.ended_at);
                                    } else {
                                        entry.ended_at = None;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            Some("response_item") => {
                // When reading a child Codex rollout, count its tool calls as steps.
                let ptype = payload.get("type").and_then(Value::as_str).unwrap_or_default();
                if matches!(ptype, "function_call" | "custom_tool_call") && self.state.subagents.len() == 1 {
                    if let Some(only) = self.state.subagents.values_mut().next() {
                        if only.parent_id.is_some() {
                            only.steps = only.steps.saturating_add(1);
                            let name = payload.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let arg = payload
                                .get("input")
                                .or_else(|| payload.get("arguments"))
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            only.doing = first_line_clipped(&format!("{name} {arg}"), 120);
                            only.updated_at = ts.or(only.updated_at);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn apply_grok_line(&mut self, obj: &Value) {
        let ts = extract_timestamp(obj);
        let ev_type = obj.get("type").and_then(Value::as_str).unwrap_or_default();

        if ev_type == "turn_started" {
            self.state.interrupted = false;
            return;
        }
        if ev_type == "turn_ended" {
            let outcome = obj.get("outcome").and_then(Value::as_str).unwrap_or_default();
            let (state, label) = match outcome {
                "interrupted" => {
                    self.state.interrupted = true;
                    self.state.interrupt_count = self.state.interrupt_count.saturating_add(1);
                    self.state.last_interrupt_at = ts;
                    self.state.last_interrupt_text = Some("Grok turn interrupted".to_owned());
                    (SubagentState::Interrupted, "interrupted")
                }
                "error" => (SubagentState::Failed, "error"),
                _ => {
                    self.state.interrupted = false;
                    (SubagentState::Completed, "finished")
                }
            };
            for agent in self.state.subagents.values_mut() {
                if !agent.state.is_terminal() {
                    agent.state = state;
                    if agent.doing == "starting" || agent.doing == "working" {
                        agent.doing = label.to_owned();
                    }
                    agent.ended_at = ts.or(agent.ended_at);
                    agent.updated_at = ts.or(agent.updated_at);
                }
            }
            return;
        }

        let is_start = matches!(ev_type, "subagent_started" | "subagent_spawned" | "agent_started");
        let is_progress = matches!(ev_type, "subagent_progress" | "subagent_update");
        let is_end = matches!(
            ev_type,
            "subagent_completed"
                | "subagent_ended"
                | "subagent_failed"
                | "subagent_error"
                | "subagent_cancelled"
                | "agent_completed"
                | "agent_failed"
        );
        let tool_name = obj
            .get("tool_name")
            .or_else(|| obj.get("tool"))
            .or_else(|| obj.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let is_subagent_tool = matches!(ev_type, "tool_started" | "tool_completed" | "tool_failed")
            && matches!(
                tool_name.to_ascii_lowercase().as_str(),
                "agent" | "task" | "subagent" | "spawn_agent" | "invoke_subagent"
            );

        if !is_start && !is_progress && !is_end && !is_subagent_tool {
            return;
        }

        let id = obj
            .get("subagent_id")
            .or_else(|| obj.get("agent_id"))
            .or_else(|| obj.get("id"))
            .or_else(|| obj.get("tool_call_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let seq = self.state.next_seq;
                self.state.next_seq += 1;
                format!("grok-sub-{seq}")
            });

        let desc = obj
            .get("description")
            .or_else(|| obj.get("title"))
            .or_else(|| obj.get("prompt"))
            .and_then(Value::as_str)
            .map(|s| first_line_clipped(s, 120))
            .unwrap_or_default();
        let role = obj
            .get("subagent_type")
            .or_else(|| obj.get("agent_type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("subagent")
            .to_owned();
        let model = obj
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let entry = self
            .state
            .subagents
            .entry(id.clone())
            .or_insert_with(|| SubagentInfo {
                id,
                role,
                state: SubagentState::Running,
                steps: 0,
                started_at: ts,
                ended_at: None,
                updated_at: ts,
                description: desc.clone(),
                doing: "starting".to_owned(),
                model: model.clone(),
                effort: None,
                parent_id: None,
            });
        if entry.started_at.is_none() {
            entry.started_at = ts;
        }
        if entry.description.is_empty() && !desc.is_empty() {
            entry.description = desc.clone();
        }
        if entry.model.is_none() && model.is_some() {
            entry.model = model;
        }
        entry.updated_at = ts.or(entry.updated_at);

        if is_progress || ev_type == "tool_started" {
            entry.steps = entry.steps.saturating_add(1);
            let doing = obj
                .get("doing")
                .or_else(|| obj.get("status"))
                .and_then(Value::as_str)
                .map(|s| first_line_clipped(s, 120))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if desc.is_empty() {
                        "working".to_owned()
                    } else {
                        desc.clone()
                    }
                });
            entry.doing = doing;
        }
        if is_end || matches!(ev_type, "tool_completed" | "tool_failed") {
            let new_state = if ev_type.contains("fail") || ev_type.contains("error") {
                SubagentState::Failed
            } else if ev_type.contains("cancel") {
                SubagentState::Cancelled
            } else {
                SubagentState::Completed
            };
            entry.state = new_state;
            entry.ended_at = ts.or(entry.ended_at);
            let msg = obj
                .get("error")
                .or_else(|| obj.get("summary"))
                .and_then(Value::as_str)
                .map(|s| first_line_clipped(s, 120))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| match new_state {
                    SubagentState::Failed => "failed".to_owned(),
                    SubagentState::Cancelled => "cancelled".to_owned(),
                    _ => "finished".to_owned(),
                });
            entry.doing = msg;
        }
    }

    fn apply_antigravity_line(&mut self, obj: &Value) {
        let ts = extract_timestamp(obj);

        // 1. Detect `invoke_subagent` tool calls.
        if let Some(calls) = obj.get("tool_calls").and_then(Value::as_array) {
            for tc in calls {
                let name = tc
                    .get("name")
                    .or_else(|| tc.get("tool_name"))
                    .or_else(|| tc.get("function").and_then(|f| f.get("name")))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default();
                if name != "invoke_subagent" {
                    continue;
                }
                let raw_args = tc
                    .get("args")
                    .or_else(|| tc.get("input"))
                    .or_else(|| tc.get("arguments"))
                    .or_else(|| tc.get("function").and_then(|f| f.get("arguments")));
                let parsed_args = match raw_args {
                    Some(Value::Object(map)) => Some(Value::Object(map.clone())),
                    Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
                    _ => None,
                };
                let args_map = parsed_args.as_ref().and_then(Value::as_object);
                let role = args_map
                    .and_then(|m| {
                        m.get("TypeName")
                            .or_else(|| m.get("Role"))
                            .or_else(|| m.get("role"))
                    })
                    .and_then(Value::as_str)
                    .map(unquote_arg)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "subagent".to_owned());
                let description = args_map
                    .and_then(|m| {
                        m.get("Role")
                            .or_else(|| m.get("Prompt"))
                            .or_else(|| m.get("prompt"))
                    })
                    .and_then(Value::as_str)
                    .map(unquote_arg)
                    .map(|s| first_line_clipped(&s, 120))
                    .unwrap_or_default();
                while self.state.pending_agy_subagents.len() >= MAX_PENDING_AGY_SUBAGENTS {
                    self.state.pending_agy_subagents.pop_front();
                }
                self.state.pending_agy_subagents.push_back(PendingAgySubagent {
                    role,
                    description,
                    started_at: ts,
                });
            }
        }

        // 2. Bind pending subagent metadata when `"Created the following subagent"` reports its conversationId.
        let content_text = extract_agy_text(obj.get("content"));
        if content_text.contains("Created the following subagent") {
            if let Some(cid) = extract_json_string_field(&content_text, "conversationId") {
                let pending = self.state.pending_agy_subagents.pop_front();
                let (role, description, started) = match pending {
                    Some(p) => (p.role, p.description, p.started_at.or(ts)),
                    None => ("subagent".to_owned(), String::new(), ts),
                };
                self.state
                    .subagents
                    .entry(cid.clone())
                    .or_insert_with(|| SubagentInfo {
                        id: cid,
                        role,
                        state: SubagentState::Running,
                        steps: 0,
                        started_at: started,
                        ended_at: None,
                        updated_at: ts.or(started),
                        description,
                        doing: "working".to_owned(),
                        model: obj
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        effort: None,
                        parent_id: None,
                    });
            }
        }

        // 3. Handle explicit subagent status/completion updates in Antigravity transcripts.
        if let Some(step_type) = obj.get("type").and_then(Value::as_str) {
            if matches!(
                step_type,
                "SUBAGENT_PROGRESS" | "SUBAGENT_COMPLETED" | "SUBAGENT_FAILED" | "SUBAGENT_CANCELLED"
            ) {
                if let Some(cid) = obj
                    .get("conversation_id")
                    .or_else(|| obj.get("conversationId"))
                    .or_else(|| obj.get("subagent_id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let entry = self
                        .state
                        .subagents
                        .entry(cid.to_owned())
                        .or_insert_with(|| SubagentInfo {
                            id: cid.to_owned(),
                            role: obj
                                .get("role")
                                .and_then(Value::as_str)
                                .unwrap_or("subagent")
                                .to_owned(),
                            state: SubagentState::Running,
                            steps: 0,
                            started_at: ts,
                            ended_at: None,
                            updated_at: ts,
                            description: String::new(),
                            doing: "working".to_owned(),
                            model: None,
                            effort: None,
                            parent_id: None,
                        });
                    entry.updated_at = ts.or(entry.updated_at);
                    if let Some(steps) = obj.get("steps").and_then(Value::as_u64) {
                        entry.steps = u32::try_from(steps).unwrap_or(u32::MAX);
                    } else if step_type == "SUBAGENT_PROGRESS" {
                        entry.steps = entry.steps.saturating_add(1);
                    }
                    if !content_text.is_empty() {
                        entry.doing = first_line_clipped(&content_text, 120);
                    }
                    match step_type {
                        "SUBAGENT_COMPLETED" => {
                            entry.state = SubagentState::Completed;
                            entry.ended_at = ts.or(entry.ended_at);
                        }
                        "SUBAGENT_FAILED" => {
                            entry.state = SubagentState::Failed;
                            entry.ended_at = ts.or(entry.ended_at);
                        }
                        "SUBAGENT_CANCELLED" => {
                            entry.state = SubagentState::Cancelled;
                            entry.ended_at = ts.or(entry.ended_at);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

/// Oversized `CLAUDE.md` / `AGENTS.md` warning returned for `src/doctor.rs` (F183).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionSizeWarning {
    pub file: String,
    pub bytes: u64,
    pub limit_bytes: u64,
    pub message: String,
}

/// Check `CLAUDE.md` and `AGENTS.md` in `repo` against `warn_bytes` (default 24 KiB).
/// Strictly read-only.
pub fn check_instruction_file_sizes(repo: &Path, warn_bytes: u64) -> Vec<InstructionSizeWarning> {
    let mut warnings = Vec::new();
    for file in INSTRUCTION_FILES {
        let path = repo.join(file);
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_file() && meta.len() > warn_bytes {
            let bytes = meta.len();
            warnings.push(InstructionSizeWarning {
                file: file.to_owned(),
                bytes,
                limit_bytes: warn_bytes,
                message: format!(
                    "{file} is {} (exceeds {} warning limit); large instruction files risk silent truncation.",
                    format_size(bytes),
                    format_size(warn_bytes)
                ),
            });
        }
    }
    warnings
}

/// Format instruction-size warnings as `src/doctor.rs` check items (`{ id, label, status, text }`).
pub fn doctor_instruction_checks(repo: &Path) -> Vec<Value> {
    check_instruction_file_sizes(repo, DEFAULT_INSTRUCTION_WARN_BYTES)
        .into_iter()
        .map(|w| {
            json!({
                "id": "instruction-size",
                "label": format!("Large {}", w.file),
                "status": "warn",
                "text": w.message,
            })
        })
        .collect()
}

/// Scan a Claude session's `<stem>/subagents/agent-*.jsonl` directory incrementally (strictly read-only).
pub fn scan_claude_subagent_files(
    main_transcript: &Path,
    cursors: &mut BTreeMap<PathBuf, TranscriptCursor>,
) -> Vec<SubagentInfo> {
    let Some(stem) = main_transcript.file_stem() else {
        return Vec::new();
    };
    let Some(parent) = main_transcript.parent() else {
        return Vec::new();
    };
    let subagents_dir = parent.join(stem).join("subagents");
    let mut files = Vec::new();
    collect_claude_subagent_files(&subagents_dir, 0, &mut files);
    files.sort();

    let mut out = Vec::new();
    for file in files {
        let cursor = cursors
            .entry(file.clone())
            .or_insert_with(|| TranscriptCursor::for_claude_subagent(&file));
        if cursor.advance().is_ok() {
            out.extend(cursor.subagents());
        }
    }
    out
}

fn collect_claude_subagent_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || out.len() >= 512 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_claude_subagent_files(&path, depth + 1, out);
        } else if ft.is_file() {
            let name = entry.file_name();
            if let Some(s) = name.to_str() {
                if s.starts_with("agent-") && s.ends_with(".jsonl") {
                    out.push(path);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers

fn strip_cr(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\r").unwrap_or(bytes)
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn first_line_clipped(text: &str, max_chars: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    clip_chars(line, max_chars)
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes % 1024 == 0 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn file_inode(meta: &fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn read_prefix(file: &mut File, want: usize, buf: &mut [u8; HEAD_FINGERPRINT_BYTES]) -> Result<usize> {
    let want = want.min(HEAD_FINGERPRINT_BYTES);
    file.seek(SeekFrom::Start(0))?;
    let mut got = 0usize;
    while got < want {
        let n = file.read(&mut buf[got..want])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(got)
}

fn compute_head_fingerprint(file: &mut File, len: usize, meta: &fs::Metadata) -> Result<HeadFingerprint> {
    let mut buf = [0u8; HEAD_FINGERPRINT_BYTES];
    let got = read_prefix(file, len, &mut buf)?;
    Ok(HeadFingerprint {
        len: got,
        hash: fnv1a_64(&buf[..got]),
        inode: file_inode(meta),
    })
}

fn fingerprint_matches(
    file: &mut File,
    file_len: u64,
    meta: &fs::Metadata,
    fp: &HeadFingerprint,
) -> Result<bool> {
    if let (Some(old_ino), Some(cur_ino)) = (fp.inode, file_inode(meta)) {
        if old_ino != cur_ino {
            return Ok(false);
        }
    }
    if fp.len == 0 {
        return Ok(true);
    }
    if file_len < fp.len as u64 {
        return Ok(false);
    }
    let want = fp.len.min(HEAD_FINGERPRINT_BYTES);
    let mut buf = [0u8; HEAD_FINGERPRINT_BYTES];
    let got = read_prefix(file, want, &mut buf)?;
    Ok(got == want && fnv1a_64(&buf[..got]) == fp.hash)
}

fn is_async_claude_agent_launch(res_text: &str, obj: &Value) -> bool {
    if let Some(tr) = obj.get("toolUseResult").and_then(Value::as_object) {
        if tr.get("isAsync").and_then(Value::as_bool) == Some(true)
            || tr.get("status").and_then(Value::as_str) == Some("async_launched")
        {
            return true;
        }
    }
    let low = res_text.to_ascii_lowercase();
    low.contains("async_launched")
        || low.contains("async agent launched")
        || low.contains("launched in the background")
        || low.contains("launched in background")
        || low.contains("running in the background")
        || low.contains("running in background")
}

fn extract_launched_agent_id(res_text: &str, obj: &Value) -> Option<String> {
    if let Some(tr) = obj.get("toolUseResult").and_then(Value::as_object) {
        for key in ["agentId", "agent_id", "taskId", "task_id"] {
            if let Some(val) = tr.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                return Some(val.to_owned());
            }
        }
    }
    for tag in ["task-id", "agent-id"] {
        if let Some(val) = extract_xml_tag(res_text, tag) {
            return Some(val);
        }
    }
    for key in ["agentId", "agent_id", "taskId", "task_id"] {
        if let Some(val) = extract_json_string_field(res_text, key) {
            return Some(val);
        }
    }
    for line in res_text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let norm_key = k.trim().to_ascii_lowercase();
        if matches!(
            norm_key.as_str(),
            "agentid" | "agent_id" | "agent-id" | "agent id" | "taskid" | "task_id" | "task-id" | "task id"
        ) {
            let token = v
                .trim()
                .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '"'))
                .next()
                .unwrap_or_default();
            if !token.is_empty() {
                return Some(token.to_owned());
            }
        }
    }
    None
}

fn is_claude_interrupt_text(text: &str) -> bool {
    text.trim_start().starts_with("[Request interrupted")
}

fn is_claude_error_prefix(text: &str) -> bool {
    let low = text.trim_start().to_ascii_lowercase();
    low.starts_with("api error:")
        || low.starts_with("you've hit your limit")
        || low.starts_with("rate limit")
        || low.starts_with("usage limit")
}

fn extract_claude_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| {
                if p.get("type").and_then(Value::as_str) == Some("text") {
                    p.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn has_claude_tool_blocks(content: Option<&Value>) -> bool {
    content
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts.iter().any(|p| {
                matches!(
                    p.get("type").and_then(Value::as_str),
                    Some("tool_use" | "tool_result")
                )
            })
        })
}

fn format_tool_line(name: &str, input: Option<&Value>) -> String {
    let arg = input
        .and_then(Value::as_object)
        .and_then(|map| {
            ["file_path", "pattern", "command", "description", "prompt", "query", "url"]
                .iter()
                .find_map(|k| map.get(*k).and_then(Value::as_str))
        })
        .unwrap_or_default();
    let first = arg.lines().next().unwrap_or_default().trim();
    if first.is_empty() {
        clip_chars(name.trim(), 120)
    } else {
        clip_chars(&format!("{} {first}", name.trim()), 120)
    }
}

fn mcp_server_from_tool(tool_name: &str) -> Option<&str> {
    let rest = tool_name.strip_prefix("mcp__")?;
    let (server, tool) = rest.split_once("__")?;
    let server = server.trim();
    if server.is_empty() || tool.trim().is_empty() {
        None
    } else {
        Some(server)
    }
}

fn string_or_named_list(value: Option<&Value>) -> Vec<String> {
    let Some(arr) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|entry| match entry {
            Value::String(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }
            Value::Object(map) => map
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            _ => None,
        })
        .collect()
}

fn extract_xml_tag(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)?;
    let val = text[start..start + end].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

fn extract_agy_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| match p {
                Value::String(s) => Some(s.as_str()),
                Value::Object(map) => map
                    .get("text")
                    .or_else(|| map.get("content"))
                    .and_then(Value::as_str),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

fn unquote_arg(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        if let Ok(parsed) = serde_json::from_str::<String>(trimmed) {
            return parsed.trim().to_owned();
        }
        return trimmed.trim_matches('"').trim().to_owned();
    }
    trimmed.to_owned()
}

fn extract_json_string_field(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)?;
    let after_key = text[idx + needle.len()..].trim_start();
    let after_colon = after_key.strip_prefix(':')?.trim_start();
    let after_quote = after_colon.strip_prefix('"')?;
    let end = after_quote.find('"')?;
    let val = after_quote[..end].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

fn codex_kind_to_state(kind: &str) -> SubagentState {
    match kind {
        "completed" | "finished" => SubagentState::Completed,
        "failed" | "errored" | "error" => SubagentState::Failed,
        "cancelled" | "canceled" => SubagentState::Cancelled,
        "interrupted" => SubagentState::Interrupted,
        _ => SubagentState::Running,
    }
}

fn codex_collab_state(raw: &str) -> SubagentState {
    match raw {
        "pending_init" | "running" | "interacted" => SubagentState::Running,
        "failed" | "errored" | "error" => SubagentState::Failed,
        "cancelled" | "canceled" => SubagentState::Cancelled,
        "interrupted" => SubagentState::Interrupted,
        _ => SubagentState::Completed,
    }
}

fn extract_timestamp(obj: &Value) -> Option<u64> {
    for key in ["timestamp", "ts", "created_at", "t"] {
        if let Some(secs) = obj.get(key).and_then(parse_timestamp_value) {
            return Some(secs);
        }
    }
    None
}

fn parse_timestamp_value(value: &Value) -> Option<u64> {
    match value {
        Value::String(s) => parse_iso8601_secs(s),
        Value::Number(n) => {
            let raw = n.as_u64().or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .map(|f| f as u64)
            })?;
            // Normalize millisecond epoch timestamps to Unix seconds.
            if raw >= 10_000_000_000 {
                Some(raw / 1000)
            } else if raw > 0 {
                Some(raw)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Parse ISO-8601 timestamps (e.g. `2026-12-20T07:30:00Z` or with fractional seconds / offset)
/// into Unix seconds without external date crates.
pub fn parse_iso8601_secs(written: &str) -> Option<u64> {
    let t = written.trim();
    let b = t.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = t.get(from..to)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &t[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset_secs = match rest {
        "" | "Z" | "z" => 0i64,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1i64,
                b'-' => -1i64,
                _ => return None,
            };
            let digits: String = rest[1..].chars().filter(|&c| c != ':').collect();
            if !(digits.len() == 2 || digits.len() == 4)
                || !digits.bytes().all(|c| c.is_ascii_digit())
            {
                return None;
            }
            let oh: i64 = digits[..2].parse().ok()?;
            let om: i64 = if digits.len() == 4 {
                digits[2..].parse().ok()?
            } else {
                0
            };
            sign * (oh * 3600 + om * 60)
        }
    };
    let from_march = if month <= 2 { year - 1 } else { year };
    let turn = from_march.div_euclid(400);
    let in_turn = from_march - turn * 400;
    let in_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let days = turn * 146_097 + in_turn * 365 + in_turn / 4 - in_turn / 100 + in_year - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs)
        .ok()
        .filter(|&at| at > 0)
}
