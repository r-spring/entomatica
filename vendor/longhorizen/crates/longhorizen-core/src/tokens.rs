//! Pure, zero-I/O token usage parsers for Claude, Codex, Antigravity, and Grok logs.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::types::{TokenUsage, Tokens};

/// Extracted token usage and optional served model name from a provider transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedUsage {
    /// Measured token totals (`fresh <= total`), when available.
    pub usage: Option<TokenUsage>,
    /// Reported model identifier from the transcript, when available.
    pub model: Option<String>,
}

/// Parses a Claude Code JSONL transcript (`message.usage`), deduplicating by `message.id` (last wins).
pub fn parse_claude_jsonl(content: &str) -> ParsedUsage {
    let mut by_id: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut anon_total: u64 = 0;
    let mut anon_fresh: u64 = 0;
    let mut count: u64 = 0;
    let mut model: Option<String> = None;

    for line in content.lines() {
        if !line.contains("\"usage\"") {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            continue;
        };
        let Some(u) = msg.get("usage").and_then(Value::as_object) else {
            continue;
        };
        let inp = json_u64(u, "input_tokens");
        let cc = json_u64(u, "cache_creation_input_tokens");
        let cr = json_u64(u, "cache_read_input_tokens");
        let out = json_u64(u, "output_tokens");
        let total = inp
            .saturating_add(cc)
            .saturating_add(cr)
            .saturating_add(out);
        if total > 0 {
            let fresh = inp.saturating_add(cc).saturating_add(out).min(total);
            if let Some(id) = msg
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                by_id.insert(id.to_string(), (total, fresh));
            } else {
                anon_total = anon_total.saturating_add(total);
                anon_fresh = anon_fresh.saturating_add(fresh);
            }
            count = count.saturating_add(1);
        }
        if let Some(m) = msg
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.starts_with('<'))
        {
            model = Some(m.to_string());
        }
    }

    if count == 0 {
        return ParsedUsage { usage: None, model };
    }
    let mut total = anon_total;
    let mut fresh = anon_fresh;
    for &(t, f) in by_id.values() {
        total = total.saturating_add(t);
        fresh = fresh.saturating_add(f);
    }
    build_parsed(total, fresh, model)
}

/// Parses a Codex rollout JSONL file (`event_msg` / `token_count` / `total_token_usage`, last wins).
pub fn parse_codex_jsonl(content: &str) -> ParsedUsage {
    let mut last: Option<(u64, u64)> = None;
    for line in content.lines().rev() {
        if !line.contains("token_count") {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        let Some(payload) = obj.get("payload").and_then(Value::as_object) else {
            continue;
        };
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(u) = payload
            .get("info")
            .and_then(Value::as_object)
            .and_then(|i| i.get("total_token_usage"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let inp = json_u64(u, "input_tokens");
        let cached = json_u64(u, "cached_input_tokens");
        let out = json_u64(u, "output_tokens");
        let tot_raw = json_u64(u, "total_tokens");
        let total = if tot_raw > 0 {
            tot_raw
        } else {
            inp.saturating_add(out)
        };
        if total > 0 {
            let fresh = inp.saturating_sub(cached).saturating_add(out).min(total);
            last = Some((total, fresh));
            break;
        }
    }
    match last {
        Some((t, f)) => build_parsed(t, f, None),
        None => ParsedUsage::default(),
    }
}

/// Parses an Antigravity `transcript.jsonl` (`PLANNER_RESPONSE` / top-level token fields).
///
/// Antigravity reports `input_tokens` as uncached fresh input and `cache_read_tokens` as cached input.
/// Deduplicates by `step_index` (last wins).
pub fn parse_antigravity_jsonl(content: &str) -> ParsedUsage {
    let mut by_step: BTreeMap<i64, (u64, u64)> = BTreeMap::new();
    let mut anon_total: u64 = 0;
    let mut anon_fresh: u64 = 0;
    let mut count: u64 = 0;
    let mut model: Option<String> = None;

    for line in content.lines() {
        if !line.contains("\"input_tokens\"") && !line.contains("\"output_tokens\"") {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(map) = obj.as_object() else {
            continue;
        };
        if !map.contains_key("input_tokens") && !map.contains_key("output_tokens") {
            continue;
        }
        let inp = json_u64(map, "input_tokens");
        let cr = json_u64(map, "cache_read_tokens");
        let out = json_u64(map, "output_tokens");
        let total = inp.saturating_add(cr).saturating_add(out);
        if total > 0 {
            let fresh = inp.saturating_add(out).min(total);
            if let Some(step) = map.get("step_index").and_then(Value::as_i64) {
                by_step.insert(step, (total, fresh));
            } else {
                anon_total = anon_total.saturating_add(total);
                anon_fresh = anon_fresh.saturating_add(fresh);
            }
            count = count.saturating_add(1);
        }
        if let Some(m) = map
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.starts_with('<'))
        {
            model = Some(m.to_string());
        }
    }

    if count == 0 {
        return ParsedUsage { usage: None, model };
    }
    let mut total = anon_total;
    let mut fresh = anon_fresh;
    for &(t, f) in by_step.values() {
        total = total.saturating_add(t);
        fresh = fresh.saturating_add(f);
    }
    build_parsed(total, fresh, model)
}

/// Parses a Grok `usage.json` file (`session` summary object).
pub fn parse_grok_usage_json(content: &str) -> ParsedUsage {
    let Ok(obj) = serde_json::from_str::<Value>(content) else {
        return ParsedUsage::default();
    };
    let Some(sess) = obj.get("session").and_then(Value::as_object) else {
        return ParsedUsage::default();
    };
    let inp = json_u64(sess, "inputTokens");
    let cr = json_u64(sess, "cachedReadTokens");
    let out = json_u64(sess, "outputTokens");
    let tot_raw = json_u64(sess, "totalTokens");
    let model = sess
        .get("primaryModelId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let total = if tot_raw > 0 {
        tot_raw
    } else {
        inp.saturating_add(out)
    };
    if total == 0 {
        return ParsedUsage { usage: None, model };
    }
    let fresh = inp.saturating_sub(cr).saturating_add(out).min(total);
    build_parsed(total, fresh, model)
}

fn json_u64(map: &serde_json::Map<String, Value>, key: &str) -> u64 {
    map.get(key)
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        })
        .unwrap_or(0)
}

fn build_parsed(total: u64, fresh: u64, model: Option<String>) -> ParsedUsage {
    if total == 0 {
        return ParsedUsage { usage: None, model };
    }
    let clamped = fresh.min(total);
    ParsedUsage {
        usage: TokenUsage::new(Tokens::new(total), Some(Tokens::new(clamped))).ok(),
        model,
    }
}
