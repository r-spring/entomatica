//! Pure validation, anonymization, and late-update diffing for card outcome receipts.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::ledger::{Attempt, parse_rfc3339_epoch_secs};
use crate::normalize::{normalize_setting, valid_model};
use crate::types::{
    Family, MAX_EVIDENCE_CHARS, MilliSeconds, Operation, OutcomeSource, ProjectHash, Provider,
    Resolution, Role, Score, Sha256Hex, Sources, TokenUsage, Tokens,
};

/// Raw human review attached to a card outcome receipt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RawHumanReview {
    /// Verdict (`"pass"` or `"fail"`).
    pub verdict: String,
    /// Optional reviewer label (defaults to `"human/operator"`).
    pub reviewer: Option<String>,
    /// Concise evidence text (`1..=400` chars).
    pub evidence: String,
}

/// Raw label classification object inside a card outcome receipt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RawLabels {
    /// Canonical family label.
    pub family: Family,
    /// Canonical operation label.
    pub operation: Operation,
    /// Complexity score (`1..=5`).
    pub complexity: u8,
    /// Difficulty score (`1..=5`).
    pub difficulty: u8,
    /// Worker role label.
    pub role: Role,
    /// Source multiplicity label.
    pub sources: Sources,
}

/// Optional advisory snapshot captured when a card was created.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct RawAdvisory {
    /// Suggested model name.
    pub model: Option<String>,
    /// Suggested effort tier.
    pub effort: Option<String>,
    /// Hold reason when no model was recommended.
    pub hold_reason: Option<String>,
}

/// Raw JSON schema read from `~/.longhorizen/outcomes/<card_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RawOutcomeReceipt {
    /// Receipt format version (must be `1`).
    pub version: u32,
    /// Producing tool (`"entomatical"` or `"entomatica"`).
    pub source: OutcomeSource,
    /// Unique card identifier matching the filename stem.
    pub card_id: String,
    /// Parent objective identifier.
    pub objective: String,
    /// SHA-256 hex digest of original prompt text.
    pub input_digest: String,
    /// 16-hex-char SHA-256 prefix of resolved repository path.
    pub project_hash: String,
    /// Inferred classification labels.
    pub inferred: RawLabels,
    /// User/card selected classification labels.
    pub selected: RawLabels,
    /// Optional advisory snapshot.
    #[serde(default)]
    pub advisory: Option<RawAdvisory>,
    /// Agent provider name.
    #[serde(default)]
    pub provider: Option<String>,
    /// Requested model identifier.
    #[serde(default)]
    pub requested_model: Option<String>,
    /// Served model identifier (preferred over `requested_model`).
    #[serde(default)]
    pub served_model: Option<String>,
    /// Requested effort tier.
    #[serde(default)]
    pub requested_effort: Option<String>,
    /// Execution profile (`"provider-defaults"` or `"strict:..."`).
    pub profile: String,
    /// Terminal card disposition.
    pub resolution: Resolution,
    /// Must always be `true` (completion alone is never a pass).
    pub independent_review_required: bool,
    /// Optional human verdict from Finish / Merge / Discard.
    #[serde(default)]
    pub human_review: Option<RawHumanReview>,
    /// True if interrupted before completion.
    pub interrupted: bool,
    /// Total tokens measured, when available.
    #[serde(default)]
    pub tokens_measured: Option<u64>,
    /// Fresh uncached tokens measured, when available (`<= tokens_measured`).
    #[serde(default)]
    pub fresh_tokens_measured: Option<u64>,
    /// Optional quota delta in basis points.
    #[serde(default)]
    pub quota_delta_bps: Option<i32>,
    /// RFC 3339 timestamp when card reached its terminal resolution.
    pub resolved_at: String,
    /// Active duration in milliseconds (preferred).
    #[serde(default)]
    pub active_ms: Option<u64>,
    /// Elapsed wall/active duration in milliseconds.
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
}

/// Validated human review ready to append as a `review` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedReview {
    /// Verdict (`"pass"` or `"fail"`).
    pub verdict: String,
    /// Reviewer identity (guaranteed `!= "card/" + card_id`).
    pub reviewer: String,
    /// Trimmed evidence (`1..=400` chars).
    pub evidence: String,
}

/// Validated and anonymized card outcome ready for ledger ingestion.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedOutcome {
    /// Producing tool.
    pub source: OutcomeSource,
    /// Safe card identifier.
    pub card_id: String,
    /// Hub task key (`"<source>/<project_hash>/<card_id>"`).
    pub task_key: String,
    /// Objective link key (`"<source>/<project_hash>/<objective>"`).
    pub objective_key: String,
    /// Prompt SHA-256 digest.
    pub input_digest: Sha256Hex,
    /// Project hash prefix.
    pub project_hash: ProjectHash,
    /// Normalized family.
    pub family: Family,
    /// Operation label.
    pub operation: Operation,
    /// Complexity score (`1..=5`).
    pub complexity: Score,
    /// Difficulty score (`1..=5`).
    pub difficulty: Score,
    /// Normalized non-`unknown` role.
    pub role: Role,
    /// Normalized non-`unknown` sources.
    pub sources: Sources,
    /// Normalized execution profile.
    pub profile: String,
    /// Provider enum.
    pub provider: Provider,
    /// Normalized model identifier.
    pub model: String,
    /// Normalized effort identifier.
    pub effort: String,
    /// Terminal disposition.
    pub resolution: Resolution,
    /// Measured token usage (`fresh <= total`).
    pub usage: Option<TokenUsage>,
    /// Effective duration in milliseconds (`active_ms` preferred).
    pub duration: Option<MilliSeconds>,
    /// Optional quota delta in basis points.
    pub quota_delta_bps: Option<i32>,
    /// Validated RFC 3339 resolution timestamp.
    pub resolved_at: String,
    /// Optional human review verdict.
    pub human_review: Option<ValidatedReview>,
}

/// Disposition returned by [`prepare_card_outcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutcomeDisposition {
    /// Valid completed (or explicitly Discard-Miss-graded) outcome ready to ingest.
    Ingest(Box<PreparedOutcome>),
    /// Unfinished card (plain discard, cancel, or interruption) skipped by ingestion.
    Unfinished,
}

/// Append-only measurement backfill patch computed when a later receipt enriches an existing task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeasurementPatch {
    /// Newly measured total tokens.
    pub tokens: Option<Tokens>,
    /// Newly measured fresh tokens (`<= tokens`).
    pub fresh: Option<Tokens>,
    /// Newly measured duration.
    pub duration: Option<MilliSeconds>,
    /// Newly resolved model identifier.
    pub model: Option<String>,
    /// Newly resolved effort identifier.
    pub effort: Option<String>,
}

/// Validates and normalizes a [`RawOutcomeReceipt`] against strict privacy and integrity rules.
pub fn prepare_card_outcome(
    raw: &RawOutcomeReceipt,
    file_stem: &str,
) -> Result<OutcomeDisposition, CoreError> {
    if raw.version != 1 || !raw.independent_review_required {
        return Err(CoreError::UnsupportedReceipt(
            "expected version 1 with independent_review_required = true".to_string(),
        ));
    }
    if !valid_card_code(&raw.card_id) || raw.card_id != file_stem {
        return Err(CoreError::UnsupportedReceipt(
            "invalid card_id or mismatch with filename stem".to_string(),
        ));
    }
    if !valid_card_code(&raw.objective) {
        return Err(CoreError::UnsupportedReceipt(
            "invalid objective identifier".to_string(),
        ));
    }
    let project_hash = ProjectHash::parse_hex(&raw.project_hash)?;
    let input_digest = Sha256Hex::parse_hex(&raw.input_digest)?;
    let complexity = Score::new(raw.selected.complexity)?;
    let difficulty = Score::new(raw.selected.difficulty)?;
    let _inf_c = Score::new(raw.inferred.complexity)?;
    let _inf_d = Score::new(raw.inferred.difficulty)?;

    let human_review = match &raw.human_review {
        Some(hr) => {
            if hr.verdict != "pass" && hr.verdict != "fail" {
                return Err(CoreError::UnauthorizedReview(
                    "human review verdict must be 'pass' or 'fail'".to_string(),
                ));
            }
            let reviewer = hr
                .reviewer
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("human/operator");
            if !valid_reviewer_id(reviewer) || reviewer == format!("card/{}", raw.card_id) {
                return Err(CoreError::UnauthorizedReview(
                    "invalid or self-authored reviewer".to_string(),
                ));
            }
            let evidence = hr.evidence.trim();
            if evidence.is_empty() || evidence.chars().count() > MAX_EVIDENCE_CHARS {
                return Err(CoreError::invalid_field(
                    "evidence",
                    "must be 1..=400 characters",
                ));
            }
            Some(ValidatedReview {
                verdict: hr.verdict.clone(),
                reviewer: reviewer.to_string(),
                evidence: evidence.to_string(),
            })
        }
        None => None,
    };

    if raw.interrupted
        || raw.resolution == Resolution::Cancelled
        || (raw.resolution == Resolution::Discarded && human_review.is_none())
    {
        return Ok(OutcomeDisposition::Unfinished);
    }

    let role = match raw.selected.role {
        Role::Unknown => {
            if raw.objective != raw.card_id {
                Role::Delegated
            } else {
                Role::Standalone
            }
        }
        other => other,
    };
    let sources = match raw.selected.sources {
        Sources::Unknown => Sources::Single,
        other => other,
    };

    let profile = if raw.profile == "provider-defaults" {
        "provider-defaults".to_string()
    } else if let Some(rest) = raw.profile.strip_prefix("strict:") {
        if rest.is_empty() || rest.len() > 256 {
            return Err(CoreError::invalid_field(
                "profile",
                "invalid strict profile",
            ));
        }
        let h = ProjectHash::from_str_hash(&raw.profile);
        format!("strict-{h}")
    } else {
        return Err(CoreError::invalid_field(
            "profile",
            "unsupported profile format",
        ));
    };

    let usage = match (raw.tokens_measured, raw.fresh_tokens_measured) {
        (Some(t), Some(f)) => Some(TokenUsage::new(Tokens::new(t), Some(Tokens::new(f)))?),
        (Some(t), None) => Some(TokenUsage::new(Tokens::new(t), None)?),
        (None, Some(_)) => {
            return Err(CoreError::InvalidTokenUsage(
                "fresh_tokens_measured requires tokens_measured".to_string(),
            ));
        }
        (None, None) => None,
    };

    if parse_rfc3339_epoch_secs(&raw.resolved_at).is_none() {
        return Err(CoreError::InvalidTimestamp(raw.resolved_at.clone()));
    }

    let served_raw = raw
        .served_model
        .as_deref()
        .filter(|s| !s.is_empty())
        .or(raw.requested_model.as_deref().filter(|s| !s.is_empty()))
        .unwrap_or("unknown");
    let effort_raw = raw
        .requested_effort
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    let (model, effort) = normalize_setting(served_raw, effort_raw);
    if model != "unknown" && !valid_model(&model) {
        return Err(CoreError::InvalidModel(model));
    }

    let provider = match raw.provider.as_deref().unwrap_or("unknown") {
        "claude" => Provider::Claude,
        "codex" => Provider::Codex,
        "grok" => Provider::Grok,
        "antigravity" => Provider::Antigravity,
        "unknown" => Provider::Unknown,
        other => {
            return Err(CoreError::invalid_field(
                "provider",
                format!("unknown provider '{other}'"),
            ));
        }
    };

    let src = raw.source.as_str();
    let duration = raw.active_ms.or(raw.elapsed_ms).map(MilliSeconds::new);

    Ok(OutcomeDisposition::Ingest(Box::new(PreparedOutcome {
        source: raw.source,
        card_id: raw.card_id.clone(),
        task_key: format!("{src}/{project_hash}/{}", raw.card_id),
        objective_key: format!("{src}/{project_hash}/{}", raw.objective),
        input_digest,
        project_hash,
        family: raw.selected.family,
        operation: raw.selected.operation,
        complexity,
        difficulty,
        role,
        sources,
        profile,
        provider,
        model,
        effort,
        resolution: raw.resolution,
        usage,
        duration,
        quota_delta_bps: raw.quota_delta_bps,
        resolved_at: raw.resolved_at.clone(),
        human_review,
    })))
}

/// Computes an append-only measurement backfill patch when `existing` shares `incoming.input_digest`.
pub fn compute_late_patch(
    existing: &Attempt,
    incoming: &PreparedOutcome,
) -> Option<MeasurementPatch> {
    if existing.input_digest.as_deref() != Some(incoming.input_digest.to_hex().as_str()) {
        return None;
    }
    let mut patch = MeasurementPatch::default();
    if let Some(u) = incoming.usage {
        if existing.tokens.is_none() {
            patch.tokens = Some(u.total);
        }
        if existing.fresh.is_none()
            && let Some(f) = u.fresh
        {
            patch.fresh = Some(f);
        }
    }
    if existing.duration.is_none() && incoming.duration.is_some() {
        patch.duration = incoming.duration;
    }
    if (existing.model.is_empty() || existing.model == "unknown") && incoming.model != "unknown" {
        patch.model = Some(incoming.model.clone());
    }
    if (existing.effort.is_empty() || existing.effort == "unknown") && incoming.effort != "unknown"
    {
        patch.effort = Some(incoming.effort.clone());
    }
    if patch.tokens.is_none()
        && patch.fresh.is_none()
        && patch.duration.is_none()
        && patch.model.is_none()
        && patch.effort.is_none()
    {
        None
    } else {
        Some(patch)
    }
}

fn valid_card_code(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_reviewer_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
}
