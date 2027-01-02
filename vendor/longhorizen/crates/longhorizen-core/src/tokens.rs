//! Pure, zero-I/O token usage parsers for Claude, Codex, Antigravity, and Grok logs.

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::Deserialize;

use crate::longhorizen_core::types::{TokenUsage, Tokens};

/// Extracted token usage and optional served model name from a provider transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedUsage {
    /// Measured token totals (`fresh <= total`), when available.
    pub usage: Option<TokenUsage>,
    /// Reported model identifier from the transcript, when available.
    pub model: Option<String>,
}

struct DedupAcc<K: Ord> {
    by_key: BTreeMap<K, (u64, u64)>,
    anon: (u64, u64),
    count: u64,
    model: Option<String>,
}

impl<K: Ord> DedupAcc<K> {
    fn new() -> Self { Self { by_key: BTreeMap::new(), anon: (0, 0), count: 0, model: None } }

    fn record(&mut self, key: Option<K>, total: u64, fresh: u64, model: Option<&str>) {
        if total > 0 {
            let pair = (total, fresh.min(total));
            if let Some(k) = key {
                self.by_key.insert(k, pair);
            } else {
                self.anon = (self.anon.0.saturating_add(pair.0), self.anon.1.saturating_add(pair.1));
            }
            self.count = self.count.saturating_add(1);
        }
        if let Some(m) = model.filter(|s| !s.is_empty() && !s.starts_with('<')) {
            self.model = Some(m.to_owned());
        }
    }

    fn finish(self) -> ParsedUsage {
        if self.count == 0 { return ParsedUsage { usage: None, model: self.model }; }
        let (total, fresh) = self.by_key.values().fold(self.anon, |(at, af), &(t, f)| {
            (at.saturating_add(t), af.saturating_add(f))
        });
        build_parsed(total, fresh, self.model)
    }
}

#[derive(Deserialize, Default)] #[serde(default)]
struct ClaudeLine<'a> { #[serde(borrow)] message: Option<ClaudeMsg<'a>> }
#[derive(Deserialize, Default)] #[serde(default)]
struct ClaudeMsg<'a> {
    #[serde(borrow)] id: Option<Cow<'a, str>>,
    #[serde(borrow)] model: Option<Cow<'a, str>>,
    usage: Option<ClaudeUsage>,
}
#[derive(Deserialize, Default)] #[serde(default)]
struct ClaudeUsage {
    input_tokens: Option<u64>, cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>, output_tokens: Option<u64>,
}

/// Parses a Claude Code JSONL transcript (`message.usage`), deduplicating by `message.id` (last wins).
pub fn parse_claude_jsonl(content: &str) -> ParsedUsage {
    let mut acc = DedupAcc::<String>::new();
    for line in content.lines().filter(|l| l.contains("\"usage\"")) {
        let Ok(ClaudeLine { message: Some(msg) }) = serde_json::from_str(line) else { continue };
        let Some(u) = msg.usage else { continue };
        let fresh = u.input_tokens.unwrap_or(0)
            .saturating_add(u.cache_creation_input_tokens.unwrap_or(0))
            .saturating_add(u.output_tokens.unwrap_or(0));
        let total = fresh.saturating_add(u.cache_read_input_tokens.unwrap_or(0));
        acc.record(msg.id.filter(|s| !s.is_empty()).map(Cow::into_owned), total, fresh, msg.model.as_deref());
    }
    acc.finish()
}

#[derive(Deserialize, Default)] #[serde(default)]
struct CodexLine<'a> {
    #[serde(rename = "type", borrow)] kind: Option<Cow<'a, str>>,
    #[serde(borrow)] payload: Option<CodexPayload<'a>>,
}
#[derive(Deserialize, Default)] #[serde(default)]
struct CodexPayload<'a> {
    #[serde(rename = "type", borrow)] kind: Option<Cow<'a, str>>,
    #[serde(borrow)] model: Option<Cow<'a, str>>,
    info: Option<CodexInfo>,
}
#[derive(Deserialize, Default)] #[serde(default)]
struct CodexInfo { total_token_usage: Option<CodexUsage> }
#[derive(Deserialize, Default)] #[serde(default)]
struct CodexUsage {
    input_tokens: Option<u64>, cached_input_tokens: Option<u64>,
    output_tokens: Option<u64>, total_tokens: Option<u64>,
}

/// Parses a Codex rollout JSONL file (`event_msg`/`token_count`/`total_token_usage` and latest `turn_context`/`model`).
pub fn parse_codex_jsonl(content: &str) -> ParsedUsage {
    let (mut usage, mut model) = (None, None);
    for line in content.lines().rev() {
        let is_tok = usage.is_none() && line.contains("token_count");
        let is_ctx = model.is_none() && line.contains("\"turn_context\"");
        if !is_tok && !is_ctx { continue; }
        let Ok(row) = serde_json::from_str::<CodexLine<'_>>(line) else { continue };
        let kind = row.kind.as_deref();
        if is_tok && kind == Some("event_msg") {
            if let Some(u) = row.payload.filter(|p| p.kind.as_deref() == Some("token_count"))
                .and_then(|p| p.info).and_then(|i| i.total_token_usage)
            {
                let (inp, cached, out, tot_raw) = (
                    u.input_tokens.unwrap_or(0), u.cached_input_tokens.unwrap_or(0),
                    u.output_tokens.unwrap_or(0), u.total_tokens.unwrap_or(0),
                );
                let total = if tot_raw > 0 { tot_raw } else { inp.saturating_add(out) };
                if total > 0 {
                    usage = TokenUsage::new(
                        Tokens::new(total),
                        Some(Tokens::new(inp.saturating_sub(cached).saturating_add(out).min(total))),
                    ).ok();
                }
            }
        } else if is_ctx && kind == Some("turn_context") {
            if let Some(m) = row.payload.and_then(|p| p.model).filter(|s| !s.is_empty() && !s.starts_with('<')) {
                model = Some(m.into_owned());
            }
        }
        if usage.is_some() && model.is_some() { break; }
    }
    ParsedUsage { usage, model }
}

#[derive(Deserialize, Default)] #[serde(default)]
struct AgyLine<'a> {
    input_tokens: Option<u64>, cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>, step_index: Option<i64>,
    #[serde(borrow)] model: Option<Cow<'a, str>>,
}

/// Parses an Antigravity `transcript.jsonl` (`PLANNER_RESPONSE` / top-level token fields).
///
/// Antigravity reports `input_tokens` as uncached fresh input and `cache_read_tokens` as cached input.
/// Deduplicates by `step_index` (last wins).
pub fn parse_antigravity_jsonl(content: &str) -> ParsedUsage {
    let mut acc = DedupAcc::<i64>::new();
    for line in content.lines().filter(|l| l.contains("\"input_tokens\"") || l.contains("\"output_tokens\"")) {
        let Ok(row) = serde_json::from_str::<AgyLine<'_>>(line) else { continue };
        if row.input_tokens.is_none() && row.output_tokens.is_none() { continue; }
        let fresh = row.input_tokens.unwrap_or(0).saturating_add(row.output_tokens.unwrap_or(0));
        acc.record(row.step_index, fresh.saturating_add(row.cache_read_tokens.unwrap_or(0)), fresh, row.model.as_deref());
    }
    acc.finish()
}

#[derive(Deserialize, Default)] #[serde(default)]
struct GrokFile<'a> { #[serde(borrow)] session: Option<GrokSession<'a>> }
#[derive(Deserialize, Default)] #[serde(default, rename_all = "camelCase")]
struct GrokSession<'a> {
    input_tokens: Option<u64>, cached_read_tokens: Option<u64>,
    output_tokens: Option<u64>, total_tokens: Option<u64>,
    #[serde(borrow)] primary_model_id: Option<Cow<'a, str>>,
}

/// Parses a Grok `usage.json` file (`session` summary object).
pub fn parse_grok_usage_json(content: &str) -> ParsedUsage {
    let Ok(GrokFile { session: Some(s) }) = serde_json::from_str(content) else { return ParsedUsage::default(); };
    let (inp, cr, out, tot_raw) = (
        s.input_tokens.unwrap_or(0), s.cached_read_tokens.unwrap_or(0),
        s.output_tokens.unwrap_or(0), s.total_tokens.unwrap_or(0),
    );
    let model = s.primary_model_id.filter(|m| !m.is_empty()).map(Cow::into_owned);
    let total = if tot_raw > 0 { tot_raw } else { inp.saturating_add(out) };
    build_parsed(total, inp.saturating_sub(cr).saturating_add(out), model)
}

fn build_parsed(total: u64, fresh: u64, model: Option<String>) -> ParsedUsage {
    if total == 0 { return ParsedUsage { usage: None, model }; }
    ParsedUsage { usage: TokenUsage::new(Tokens::new(total), Some(Tokens::new(fresh.min(total)))).ok(), model }
}
