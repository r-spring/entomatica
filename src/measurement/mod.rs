//! Automatic measurement of a board's own sessions, after the user's consent. It starts disabled,
//! runs only in a terminal that the user can see, reads only what the consent names, calls no
//! model and sends nothing. `docs/measurement.md` describes it for its user.

mod antigravity;
mod claude;
mod codex;
mod collect;
mod consent;
mod control;
mod fact;
mod grok;
mod labels;
mod ledger;
mod metric;
mod record;
mod source;
mod store;
mod summary;
#[cfg(test)]
#[path = "../../tests/measurement/unit.rs"]
mod tests;
mod time;

pub(crate) use collect::start;
pub(crate) use consent::Grant;
pub(crate) use control::{export, export_events, manage, note};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Changes with any change to what an adapter reads or how it counts.
const ADAPTER_VERSION: u32 = 1;
/// Changes with the closed lists in `labels.rs`.
const REGISTRY_VERSION: u32 = 1;
const SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Provider {
    Codex,
    Claude,
    Antigravity,
    Grok,
}

/// Which times a provider writes down at all. A mark that it never writes is unsupported, which
/// is not the same as one that is absent.
struct Marks {
    tools: bool,
    approvals: bool,
    first_output: bool,
    reasoning: bool,
}

impl Provider {
    pub(crate) const ALL: [Self; 4] = [Self::Codex, Self::Claude, Self::Antigravity, Self::Grok];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Grok => "grok",
        }
    }

    pub(crate) fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| provider.name() == name)
    }

    const fn marks(self) -> Marks {
        let (tools, approvals, first_output, reasoning) = match self {
            Self::Codex => (true, false, true, false),
            Self::Claude => (true, false, false, false),
            Self::Antigravity => (false, false, false, false),
            Self::Grok => (true, true, true, true),
        };
        Marks { tools, approvals, first_output, reasoning }
    }

    /// Whether its usage figures are lines of the session's transcript.
    pub(crate) const fn needs_transcript(self) -> bool {
        !matches!(self, Self::Grok)
    }

    const fn access(self) -> &'static str {
        match self {
            Self::Codex => "the measured session's own rollout file",
            Self::Claude => "the measured session's own transcript, and the files of its subagents",
            Self::Antigravity => "the measured session's own transcript",
            Self::Grok => "usage.json and events.jsonl in the measured session's own folder",
        }
    }
}

const NOT_COLLECTED: [&str; 9] = [
    "prompts, answers, reasoning text, tool arguments and tool output",
    "task titles, file paths, account names and hashes of any of these",
    "the effort that the provider really used, which no provider states",
    "reasoning time, except where the provider marks it",
    "a task's type and difficulty, until a classifier exists",
    "billed units, subscription quota and prices",
    "text left over after a tokenizer count, since no tokenizer is validated here",
    "repeated tool operations",
    "sessions from before the start, and sessions that the board did not run",
];

/// What each adapter can and cannot say, before anything is started.
pub(crate) fn describe() -> Value {
    let row = |provider: Provider, unit: &str, metrics: Value, versions: Value, notes: &str| {
        json!({
            "provider": provider, "reads": provider.access(), "needs_transcript_permission": provider.needs_transcript(),
            "unit": unit, "metrics": metrics, "reviewed_versions": versions, "notes": notes,
        })
    };
    json!({
        "schema": SCHEMA, "adapter_version": ADAPTER_VERSION, "registry_version": REGISTRY_VERSION,
        "starts": "off", "keeps": "nothing, or 7, 30 or 90 days by choice", "sends": "nothing", "calls_models": false,
        "delivers_to_addons": "grant-gated",
        "adapters": [
            row(Provider::Codex, "call", json!({
                "input": "reported, includes cache", "cache_read": "reported", "cache_write": "reported by newer versions",
                "output": "reported, includes reasoning", "reasoning": "reported", "first_output_ms": "reported per turn",
                "tool_wait_ms": "derived per turn", "user_wait_ms": "unsupported", "reasoning_ms": "unsupported",
            }), json!(["0.100 to 0.181"]),
                "Older versions only have a running total, which gives an interval when several calls share one update. Subagents have sessions of their own, which are counted as not measured."),
            row(Provider::Claude, "call", json!({
                "input": "derived from three separate counts", "cache_read": "reported", "cache_write": "reported from 2.1.152",
                "output": "reported from 2.1.98, for a subagent from 2.1.307", "reasoning": "reported when present",
                "first_output_ms": "unsupported", "tool_wait_ms": "derived per turn, approvals included",
                "user_wait_ms": "unsupported", "reasoning_ms": "unsupported",
            }), json!(["2.1"]), "The last line written for a message replaces the earlier ones."),
            row(Provider::Antigravity, "step", json!({
                "input": "unknown for a step with a cache read, until the session shows what its input means",
                "cache_read": "reported", "cache_write": "unsupported", "output": "reported", "reasoning": "unsupported",
                "first_output_ms": "unsupported", "tool_wait_ms": "unsupported", "user_wait_ms": "unsupported",
                "reasoning_ms": "unsupported",
            }), json!([]), "Never states a version, so its readings are set aside unless you include unreviewed versions."),
            row(Provider::Grok, "interval, one per turn", json!({
                "input": "reported, includes cache", "cache_read": "reported", "cache_write": "reported",
                "output": "reported, includes reasoning", "reasoning": "reported", "first_output_ms": "derived per turn",
                "tool_wait_ms": "reported per tool", "user_wait_ms": "reported per approval", "reasoning_ms": "derived from phase marks",
            }), json!([]), "Never states a version, so its readings are set aside unless you include unreviewed versions. A turn that used several models names none."),
        ],
        "not_collected": NOT_COLLECTED,
    })
}

/// Every kind of kept record, with an invented example of each.
pub(crate) fn fields() -> anyhow::Result<Value> {
    let mut examples = Vec::new();
    for (what, record) in record::examples() {
        examples.push(json!({ "what": what, "example": serde_json::to_value(record)? }));
    }
    Ok(json!({
        "schema": SCHEMA,
        "note": "The numbers and identities below are invented. Every identity is random and made for one measurement.",
        "metric": "Each number has a unit, a method (reported, derived, estimated or unknown), and a reason when it is missing.",
        "records": examples,
        "not_collected": NOT_COLLECTED,
    }))
}

/// Export sound kept measurement records for a trusted board as JSON values.
pub(crate) fn export_board_records(board: &crate::board::Board) -> anyhow::Result<Vec<Value>> {
    crate::home::require(board)?;
    let (records, _) = control::Control::of(board)?.store().read()?;
    records.into_iter().map(|record| serde_json::to_value(record).map_err(Into::into)).collect()
}
