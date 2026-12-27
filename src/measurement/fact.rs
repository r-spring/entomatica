//! What an adapter may say about one source. Only names from a provider's own fields and numbers
//! get here. The native identities stay in this process: the ledger replaces them.

use super::metric::{Counts, Reason};
use super::time::Span;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How much one usage reading covers.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Scope {
    /// One call of the model, with the provider's own identity for it.
    Call,
    /// One step of the program. The provider does not say that it is exactly one call.
    Step,
    /// Several calls that the provider only counts together.
    Interval,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum End {
    Completed,
    Aborted,
    Failed,
    /// The next turn began, and nothing said how this one ended.
    Unstated,
}

/// Why a line that looked like a reading was not counted.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Dropped {
    Malformed,
    Oversized,
    /// Its parts do not add up to its whole.
    Inconsistent,
    NoIdentity,
    /// Copied from another session.
    Foreign,
    /// Another measured run already has this call.
    SharedCall,
    /// Written by a provider version that nobody has reviewed.
    Quarantined,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Wait {
    /// From a tool's start to its result. An approval inside it cannot be told apart.
    Tool,
    /// For the user's approval.
    User,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Usage {
    pub(super) key: String,
    pub(super) scope: Scope,
    pub(super) turn: Option<String>,
    /// The model named by the reading itself.
    pub(super) model: Option<String>,
    pub(super) counts: Counts,
    /// How many calls the provider says that this covers.
    pub(super) calls: Option<u64>,
    /// A call beside the conversation, such as an automatic approval review.
    pub(super) is_side: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Fact {
    Version(String),
    Config { model: Option<String>, effort: Option<String> },
    TurnStart { key: String, at: Option<u64> },
    TurnEnd { key: Option<String>, end: End, at: Option<u64>, wall_ms: Option<u64>, first_output_ms: Option<u64> },
    /// Explicitly marked reasoning time in the open turn.
    Reasoning(Span),
    Usage(Usage),
    Wait(Wait, Span),
    /// A child session. `is_included` says that this source's own counts contain it.
    Child { key: String, is_included: bool },
    /// The provider's running total since the baseline, beside the sum of the readings.
    Reconcile { reported: u64, summed: u64 },
    Dropped(Dropped),
    Gap(Reason),
}

// ---- Reading named fields

pub(super) fn text<'a>(object: &'a Value, name: &str) -> Option<&'a str> {
    object.get(name)?.as_str().filter(|text| !text.is_empty())
}

pub(super) fn owned(object: &Value, name: &str) -> Option<String> {
    text(object, name).map(str::to_owned)
}

pub(super) fn count(object: &Value, name: &str) -> Option<u64> {
    object.get(name)?.as_u64()
}

/// Whether a line has one of these words, so that other lines are never parsed.
pub(super) fn mentions(line: &[u8], words: &[&str]) -> bool {
    if words.is_empty() { return false; }
    let mut first = [false; 256];
    for word in words {
        let Some(&b) = word.as_bytes().first() else { return true };
        first[usize::from(b)] = true;
    }
    for (i, &b) in line.iter().enumerate() {
        if first[usize::from(b)] {
            let rest = &line[i..];
            if words.iter().any(|word| rest.starts_with(word.as_bytes())) {
                return true;
            }
        }
    }
    false
}
