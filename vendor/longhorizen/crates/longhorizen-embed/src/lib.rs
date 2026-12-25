//! In-process LongHoriZen embedding facade for Entomatica and native CLI tracking.
//!
//! Exposes advisory planning, attachment verification, 4-provider outcome emission and
//! ingestion, inbox queuing, local numeric check persistence, and status queries without
//! spawning Python subprocesses or pulling CLI/image/network dependencies.

pub mod providers;
pub mod session_track;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use longhorizen_core::classify::classify_prompt;
use longhorizen_core::ledger::parse_rfc3339_epoch_secs;
use longhorizen_core::normalize::{normalize_effort, normalize_model, valid_model};
use longhorizen_core::types::{
    Effort, Family, MAX_LOCAL_MAGNITUDE, MAX_QUESTION_CHARS, MIN_STARTS, Operation, Rational128,
    Resolution, Role, Score, Sha256Hex, Sources, TaskBucket,
};
use longhorizen_store::HubDb;
use longhorizen_store::catalog_io::{read_fresh_catalog, refresh_catalog};
use longhorizen_store::outcomes_io::{atomic_write, collect_card_outcomes, write_once};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Opening marker of an attached Long Horizon plan block.
pub const HORIZON_PREFIX: &str = longhorizen_core::classify::HORIZON_PREFIX;
/// Closing marker of an attached Long Horizon plan block.
pub const HORIZON_SUFFIX: &str = longhorizen_core::classify::HORIZON_SUFFIX;
/// Canonical outcome receipt source identifier emitted by Entomatica.
pub const SOURCE: &str = "entomatica";

const MAX_LOCAL_VALUES: usize = 35;
const MAX_LOCAL_PREVIEW: usize = 32;
const MAX_TICK_TIME: i64 = 10_000;

/// User-supplied classification override for advisory planning, queuing, or attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionOverride {
    /// Selected family label.
    pub family: Family,
    /// Selected operation label.
    pub operation: Operation,
    /// Complexity score (`1..=5`).
    pub complexity: u8,
    /// Difficulty score (`1..=5`).
    pub difficulty: u8,
    /// Worker role label.
    pub role: Role,
    /// Source multiplicity label.
    pub sources: Sources,
    /// Optional detail flag for queued research cases.
    #[serde(default)]
    pub detail: bool,
    /// Optional procedure reuse count (`> 0`).
    #[serde(default)]
    pub reuse: Option<u64>,
    /// Optional short-count validation workload flag.
    #[serde(default)]
    pub count: bool,
}

/// Snapshot of routing advisory state attached to a task or returned by [`plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisorySnapshot {
    /// Active routing policy name (e.g., `"shadow-3"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    /// Event sequence cutoff reflected in the catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through: Option<i64>,
    /// Recommended model identifier, when eligible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Recommended effort tier, when eligible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Hold reason when no model recommendation is made.
    #[serde(
        default,
        rename = "holdReason",
        alias = "hold_reason",
        skip_serializing_if = "Option::is_none"
    )]
    pub hold_reason: Option<String>,
}

/// Result of advisory planning produced by [`plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisoryPlan {
    /// Multi-line plan text suitable for optional prompt attachment.
    pub plan: String,
    /// Suggested controlled comparison question.
    pub question: String,
    /// Concise advisory sentence explaining matched evidence or hold reason.
    pub advisory: String,
    /// Structured advisory snapshot persisted on task attachments.
    pub advisory_snapshot: Option<AdvisorySnapshot>,
    /// Number of queued research answers awaiting review.
    pub pending: u64,
    /// Number of live submissions awaiting review.
    pub live_pending: u64,
    /// Effective classification bucket (after applying any override).
    pub bucket: TaskBucket,
    /// Prompt-inferred classification bucket (before any override).
    pub inferred: TaskBucket,
}

/// Validated metadata record attached to a task prompt via `[Long Horizon v1]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HorizonAttachment {
    /// Attachment format version (`1`).
    pub version: u32,
    /// Classification inferred deterministically from the stripped prompt.
    pub inferred: TaskBucket,
    /// Final selected classification (equals `inferred` unless overridden).
    pub selected: TaskBucket,
    /// True when `selected` differs from `inferred`.
    #[serde(rename = "override")]
    pub is_override: bool,
    /// SHA-256 hex digest of the stripped original prompt.
    #[serde(rename = "inputDigest")]
    pub input_digest: String,
    /// RFC 3339 timestamp when the attachment was created.
    #[serde(rename = "attachedAt")]
    pub attached_at: String,
    /// Optional procedure reuse identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse: Option<u64>,
    /// Optional advisory snapshot captured at attachment time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisory: Option<AdvisorySnapshot>,
}

/// Explicit human verdict recorded at task completion or discard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanReviewInput {
    /// Verdict (`"pass"` or `"fail"`).
    pub verdict: String,
    /// Optional reviewer identifier (defaults to `"human/operator"`).
    pub reviewer: Option<String>,
    /// Concise review evidence (`1..=400` chars).
    pub evidence: String,
}

/// Typed input passed from Entomatica to [`emit_and_ingest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOutcomeInput {
    /// Unique task identifier within the repository (e.g., card number or slug).
    pub task_id: String,
    /// Optional parent task identifier for objective grouping.
    pub parent_id: Option<String>,
    /// Repository root path (hashed via SHA-256 prefix; never written verbatim).
    pub repo_path: PathBuf,
    /// Agent provider (`"claude"`, `"codex"`, `"grok"`, `"antigravity"`, or `"unknown"`).
    pub provider: String,
    /// Requested model identifier.
    pub requested_model: Option<String>,
    /// Served model identifier (preferred over `requested_model` and transcript reading).
    pub served_model: Option<String>,
    /// Requested effort tier.
    pub requested_effort: Option<String>,
    /// Worktree directory used before cleanup.
    pub worktree_path: Option<PathBuf>,
    /// Provider session or conversation ID used for transcript lookup.
    pub session_id: Option<String>,
    /// Optional provider config directory override.
    pub config_dir: Option<PathBuf>,
    /// Optional explicit transcript/usage file path.
    pub usage_source_path: Option<PathBuf>,
    /// Raw task prompt text (used strictly to compute digest and classification; never stored).
    pub prompt: String,
    /// Previously validated attachment metadata, when attached via composer.
    pub attachment: Option<HorizonAttachment>,
    /// Active run duration in whole seconds, when tracked.
    pub active_seconds: Option<u64>,
    /// Elapsed wall duration in whole seconds, when tracked.
    pub elapsed_seconds: Option<u64>,
    /// Quota percentage delta in basis points (`120` = `1.2%`).
    pub quota_delta_bps: Option<i32>,
    /// Number of assistant turns executed, when tracked.
    pub turns_count: Option<u64>,
    /// Check outcome (`"passed"`, `"failed"`, or `None`).
    pub checks_status: Option<String>,
    /// True if execution was interrupted before finishing.
    pub interrupted: bool,
    /// Terminal card resolution.
    pub resolution: Resolution,
    /// Optional human review verdict (enables `Discard · Miss` ingestion).
    pub human_review: Option<HumanReviewInput>,
    /// Optional RFC 3339 task creation timestamp.
    pub created_at: Option<String>,
    /// Optional RFC 3339 task resolution timestamp.
    pub resolved_at: Option<String>,
    /// Optional execution profile (defaults to `"provider-defaults"`).
    pub profile: Option<String>,
    /// Optional receipt source override (defaults to [`SOURCE`]).
    pub source: Option<String>,
    /// Optional SQLite database override (defaults to `<horizon_dir>/research.sqlite3`).
    pub db_path: Option<PathBuf>,
}

/// Summary returned by [`emit_and_ingest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmitSummary {
    /// Path to the written or patched outcome receipt JSON file.
    pub receipt_path: PathBuf,
    /// Receipt card code (`<source>-<project_hash>-<task_id>`).
    pub card_id: String,
    /// Resolved total tokens measured from input/provider logs.
    pub tokens_measured: Option<u64>,
    /// Resolved uncached fresh tokens measured from provider logs.
    pub fresh_tokens_measured: Option<u64>,
    /// Resolved served model identifier.
    pub served_model: Option<String>,
    /// Transcript or usage file path from which usage was read.
    pub usage_source: Option<PathBuf>,
    /// True when `collect_card_outcomes` succeeded against the database.
    pub ingested: bool,
    /// Catalog sequence cutoff after refreshing `catalog-v1.json`.
    pub catalog_through: Option<i64>,
    /// True when `catalog-v1.json` was refreshed.
    pub catalog_refreshed: bool,
}

/// Deterministic local numeric check variants accepted by [`save_local_check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalCheckKind {
    /// Remaining-count check (`[total, excluded]` -> `[remaining]`).
    Remaining,
    /// Discrete tick kinematics check (`[initial, velocity, acceleration, t1, ...]`).
    Tick,
}

/// High-level LongHoriZen status frame for Entomatica CLI/TUI/follow streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HorizonStatus {
    /// True when a local catalog or database exists in `horizon_dir`.
    pub enabled: bool,
    /// True when automatic outcome capture is enabled in `<horizon_dir>/auto.json`.
    pub auto: bool,
    /// Latest catalog sequence cutoff, if a fresh catalog exists.
    pub through: Option<i64>,
    /// Count of catalog buckets carrying an eligible bucket- or scope-level suggestion.
    pub buckets_with_advice: usize,
    /// Count of pending live submissions awaiting review.
    pub pending_live: u64,
    /// Count of metered pending live submissions awaiting review.
    pub pending_live_metered: u64,
}

/// Returns the first 16 lowercase hex characters of the SHA-256 of the resolved repository path.
pub fn project_hash(repo_path: &Path) -> String {
    let resolved = repo_path
        .canonicalize()
        .unwrap_or_else(|_| make_absolute_best_effort(repo_path));
    let full = Sha256Hex::hash_bytes(resolved.to_string_lossy().as_bytes()).to_hex();
    full.chars().take(16).collect()
}

/// Formats the anonymized unique card code (`<source>-<project_hash>-<id>`).
pub fn card_code(source: &str, repo_path: &Path, id: &str) -> String {
    let src = sanitize_card_segment(source, SOURCE);
    let clean_id = sanitize_card_segment(id, "task");
    format!("{src}-{}-{clean_id}", project_hash(repo_path))
}

/// Computes an advisory plan from `prompt`, optional `selection`, and the local catalog in `horizon_dir`.
///
/// Implements exact 6-tuple scope matching with family-level bucket fallback when the exact scope
/// is sparse, accepts any valid model from `longhorizen_core::normalize::valid_model`, and enforces
/// the consequential-work `manual decision` guard.
pub fn plan(
    prompt: &str,
    selection: Option<SelectionOverride>,
    horizon_dir: &Path,
) -> Result<AdvisoryPlan> {
    let classified = classify_prompt(prompt);
    let bucket = resolve_bucket(classified.bucket, selection.as_ref())?;
    let family = bucket.family.as_str();
    let operation = bucket.operation.as_str();
    let c = bucket.complexity.get();
    let d = bucket.difficulty.get();

    let mut advisory = "No recent routing evidence for this draft.".to_string();
    let mut evidence = "No usable local catalog".to_string();
    let mut pending = 0u64;
    let mut live_pending = 0u64;
    let mut comparison =
        "Compare Luna Low and Terra Low on one fresh, identical example.".to_string();
    let mut advisory_snapshot: Option<AdvisorySnapshot> = None;

    if let Some(snapshot) = read_fresh_catalog(horizon_dir, now_unix_secs()) {
        let mut snap = AdvisorySnapshot {
            policy: snapshot
                .get("policy")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            through: snapshot.get("through").and_then(Value::as_i64),
            ..Default::default()
        };
        pending = snapshot.get("pending").and_then(Value::as_u64).unwrap_or(0);
        live_pending = snapshot
            .get("pending_live")
            .and_then(Value::as_u64)
            .unwrap_or(0);

        let stamp = snapshot
            .get("generated")
            .and_then(Value::as_str)
            .and_then(|s| s.get(..10))
            .unwrap_or("recent");
        let bucket_key = format!("{family}/{c}/{d}");
        let row = snapshot
            .get("buckets")
            .and_then(Value::as_object)
            .and_then(|m| m.get(&bucket_key));

        match row {
            None => {
                evidence = format!("No matching family and scores on {stamp}");
            }
            Some(row_val) => {
                let starts = row_val.get("starts").and_then(Value::as_u64).unwrap_or(0);
                let passes = row_val.get("passes").and_then(Value::as_u64).unwrap_or(0);
                let measured = row_val.get("measured").and_then(Value::as_u64).unwrap_or(0);
                let comparisons = row_val
                    .get("comparisons")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if passes <= starts && measured <= starts {
                    evidence = format!(
                        "{stamp} family totals across operations · {passes}/{starts} first passes, {measured} with time and tokens, {comparisons} comparison answers"
                    );
                    if snap.policy.as_deref() == Some("shadow-3") {
                        let scope_key = format!(
                            "{operation}/{}/{}",
                            bucket.role.as_str(),
                            bucket.sources.as_str()
                        );
                        let scoped = row_val
                            .get("scopes")
                            .and_then(Value::as_object)
                            .and_then(|m| m.get(&scope_key));
                        let scoped_pick = scoped
                            .and_then(|s| s.get("suggestion"))
                            .and_then(|p| validate_pick(p, starts));
                        let family_pick = row_val
                            .get("suggestion")
                            .and_then(|p| validate_pick(p, starts));

                        if bucket.role == Role::Unknown || bucket.sources == Sources::Unknown {
                            advisory =
                                "Select a role and source type for a matched estimate.".to_string();
                            snap.hold_reason = Some("incomplete class labels".to_string());
                        } else if let Some(pick) = scoped_pick {
                            advisory = format_pick_advisory("Matched estimate", &pick);
                            snap.model = Some(pick.model);
                            snap.effort = Some(pick.effort);
                        } else if let Some(pick) = family_pick {
                            advisory = format_pick_advisory("Matched family estimate", &pick);
                            snap.model = Some(pick.model);
                            snap.effort = Some(pick.effort);
                        } else {
                            let reason =
                                scoped.and_then(|s| s.get("reason")).and_then(Value::as_str);
                            if let Some(r) = reason
                                && let Some(msg) = hold_message(r)
                            {
                                snap.hold_reason = Some(r.to_string());
                                advisory = msg.to_string();
                            } else {
                                snap.hold_reason = Some("no matching scope".to_string());
                                advisory = "No recent matching operation, role and source type."
                                    .to_string();
                            }
                        }
                    }

                    if starts > 0 && passes < starts {
                        comparison = "Hold the worker fixed and compare the original instructions with one typed example or explicit acceptance criterion.".to_string();
                    } else if comparisons > 0 {
                        comparison = "Repeat the leading comparison on a new task of this operation. Separate generation from inspection.".to_string();
                    } else if starts >= 3 {
                        comparison = "Compare Luna Low and Medium on the same input and check whether added effort changes acceptance.".to_string();
                    }
                    if measured < starts {
                        comparison.push_str(
                            " Fill missing timing and token evidence on the next measured attempt.",
                        );
                    }
                }
            }
        }
        advisory_snapshot = Some(snap);
    }

    let check = operation_check_line(bucket.operation);
    if bucket.family == Family::Motion {
        comparison =
            "Compare the brief with typed helper semantics on a new trajectory.".to_string();
    } else if bucket.family == Family::Validation {
        comparison =
            "Compare a single-source check with a matching join at the same settings.".to_string();
    }

    if is_consequential_prompt(prompt) {
        advisory = "Manual decision required for consequential work.".to_string();
        let prev_policy = advisory_snapshot.as_ref().and_then(|s| s.policy.clone());
        let prev_through = advisory_snapshot.as_ref().and_then(|s| s.through);
        advisory_snapshot = Some(AdvisorySnapshot {
            policy: prev_policy,
            through: prev_through,
            model: None,
            effort: None,
            hold_reason: Some("manual decision".to_string()),
        });
    }

    let label = format!(
        "{family} / {operation} / complexity {c} / difficulty {d} / {} / {}",
        bucket.role.as_str(),
        bucket.sources.as_str()
    );
    let plan_text = [
        format!("Provisional class · {label}."),
        format!("Evidence · {evidence}."),
        classified.boundary.to_string(),
        check.to_string(),
        "Work once within existing limits. Record the method and acceptance evidence where allowed. Leave unknowns blank. No additional runs.".to_string(),
    ]
    .join("\n");

    if pending > 0 {
        advisory.push_str(&format!(" Research answers awaiting review · {pending}."));
    }
    if live_pending > 0 {
        advisory.push_str(&format!(
            " Live submissions awaiting review · {live_pending}."
        ));
    }

    Ok(AdvisoryPlan {
        plan: plan_text,
        question: format!("Design one controlled {family} test. {comparison} {check}"),
        advisory,
        advisory_snapshot,
        pending,
        live_pending,
        bucket,
        inferred: classified.bucket,
    })
}

/// Validates opt-in Long Horizon metadata attached to a prompt via `[Long Horizon v1]`.
///
/// Recomputes `inferred` and SHA-256 `inputDigest` from the stripped prompt so raw prompt text
/// never leaves the task and forged inferred labels are rejected.
pub fn parse_attachment(
    selected: Option<SelectionOverride>,
    reuse: Option<u64>,
    advisory: Option<AdvisorySnapshot>,
    prompt: &str,
) -> Option<HorizonAttachment> {
    let marker = prompt.rfind(HORIZON_PREFIX)?;
    if !prompt.ends_with(HORIZON_SUFFIX) {
        return None;
    }
    let original = prompt[..marker].trim();
    if original.is_empty() {
        return None;
    }
    let classified = classify_prompt(original);
    let effective = resolve_bucket(classified.bucket, selected.as_ref()).ok()?;
    let clean_reuse = reuse.filter(|&r| r > 0);
    let clean_advisory = advisory.and_then(sanitize_advisory);
    Some(HorizonAttachment {
        version: 1,
        inferred: classified.bucket,
        selected: effective,
        is_override: classified.bucket != effective,
        input_digest: classified.input_digest.to_hex(),
        attached_at: now_rfc3339(),
        reuse: clean_reuse,
        advisory: clean_advisory,
    })
}

/// Resolves 4-provider usage BEFORE cleanup, writes/patches the outcome receipt JSON in
/// `<horizon_dir>/outcomes/`, ingests into SQLite, and refreshes `catalog-v1.json` in-process.
pub fn emit_and_ingest(input: TaskOutcomeInput, horizon_dir: &Path) -> Result<EmitSummary> {
    let source = input
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(SOURCE);
    let p_hash = project_hash(&input.repo_path);
    let code = card_code(source, &input.repo_path, &input.task_id);
    let objective = match input
        .parent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(parent) => card_code(source, &input.repo_path, parent),
        None => code.clone(),
    };

    // Resolve 4-provider transcript usage BEFORE any caller deletes the worktree.
    let measured = if input
        .session_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || input.usage_source_path.is_some()
    {
        providers::locate_and_read_usage(
            &input.provider,
            input.session_id.as_deref().unwrap_or(""),
            input.worktree_path.as_deref(),
            input.config_dir.as_deref(),
            input.usage_source_path.as_deref(),
        )
    } else {
        None
    };

    let (inferred, selected, is_override, input_digest, reuse, adv_snap, attached_at) =
        match &input.attachment {
            Some(att) => (
                att.inferred,
                att.selected,
                att.is_override,
                att.input_digest.clone(),
                att.reuse,
                att.advisory.clone(),
                Some(att.attached_at.clone()),
            ),
            None => {
                let c = classify_prompt(&input.prompt);
                (
                    c.bucket,
                    c.bucket,
                    false,
                    c.input_digest.to_hex(),
                    None,
                    None,
                    None,
                )
            }
        };

    let resolved_at = input
        .resolved_at
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(now_rfc3339);
    let created_at = input
        .created_at
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or(attached_at)
        .unwrap_or_else(|| resolved_at.clone());

    let elapsed_seconds = input.elapsed_seconds.or_else(|| {
        let start = parse_rfc3339_epoch_secs(&created_at)?;
        let end = parse_rfc3339_epoch_secs(&resolved_at)?;
        (end >= start).then_some(u64::try_from(end.saturating_sub(start)).ok()?)
    });

    let requested_model = clean_model(input.requested_model.as_deref());
    let served_model = clean_model(input.served_model.as_deref())
        .or_else(|| measured.as_ref().and_then(|m| m.served_model.clone()));
    let requested_effort = clean_word(input.requested_effort.as_deref());
    let tokens_measured = measured.as_ref().map(|m| m.tokens);
    let fresh_tokens_measured = measured
        .as_ref()
        .and_then(|m| m.fresh.filter(|&f| f <= m.tokens));
    let usage_runs: u64 = if measured.is_some() { 1 } else { 0 };
    let provider_norm = normalize_provider_label(&input.provider);
    let profile =
        clean_word(input.profile.as_deref()).unwrap_or_else(|| "provider-defaults".to_string());
    let checks_status = match input.checks_status.as_deref() {
        Some("passed") => Some("passed"),
        Some("failed") => Some("failed"),
        _ => None,
    };

    let human_review_val = input.human_review.as_ref().map(|hr| {
        json!({
            "verdict": hr.verdict.trim().to_ascii_lowercase(),
            "reviewer": hr.reviewer.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("human/operator"),
            "evidence": hr.evidence.trim(),
        })
    });

    let quota_delta_val = input.quota_delta_bps.and_then(bps_to_json_number);
    let adv_ref = adv_snap.unwrap_or_default();

    let mut payload = Map::new();
    payload.insert("version".to_string(), json!(1));
    payload.insert("source".to_string(), json!(source));
    payload.insert("card_id".to_string(), json!(code));
    payload.insert("objective".to_string(), json!(objective));
    payload.insert("input_digest".to_string(), json!(input_digest));
    payload.insert("project_hash".to_string(), json!(p_hash));
    payload.insert("inferred".to_string(), bucket_to_json(&inferred));
    payload.insert("selected".to_string(), bucket_to_json(&selected));
    payload.insert("override".to_string(), json!(is_override));
    payload.insert("reuse".to_string(), json!(reuse));
    payload.insert(
        "advisory".to_string(),
        json!({
            "policy": adv_ref.policy,
            "through": adv_ref.through,
            "model": adv_ref.model,
            "effort": adv_ref.effort,
            "hold_reason": adv_ref.hold_reason,
        }),
    );
    payload.insert("provider".to_string(), json!(provider_norm));
    payload.insert("requested_model".to_string(), json!(requested_model));
    payload.insert("served_model".to_string(), json!(served_model));
    payload.insert("requested_effort".to_string(), json!(requested_effort));
    payload.insert("profile".to_string(), json!(profile));
    payload.insert("resolution".to_string(), json!(input.resolution.as_str()));
    payload.insert("independent_review_required".to_string(), json!(true));
    payload.insert("checks_status".to_string(), json!(checks_status));
    payload.insert("judged".to_string(), Value::Null);
    payload.insert("interrupted".to_string(), json!(input.interrupted));
    payload.insert("turns".to_string(), json!(input.turns_count));
    payload.insert("usage_runs".to_string(), json!(usage_runs));
    payload.insert("tokens_measured".to_string(), json!(tokens_measured));
    if let Some(fresh) = fresh_tokens_measured {
        payload.insert("fresh_tokens_measured".to_string(), json!(fresh));
    }
    if let Some(active) = input.active_seconds {
        payload.insert("active_seconds".to_string(), json!(active));
    }
    if let Some(qd) = quota_delta_val {
        payload.insert("quota_delta_pct".to_string(), qd);
    }
    payload.insert("created_at".to_string(), json!(created_at));
    payload.insert("resolved_at".to_string(), json!(resolved_at));
    payload.insert("elapsed_seconds".to_string(), json!(elapsed_seconds));
    if let Some(hr) = human_review_val {
        payload.insert("human_review".to_string(), hr);
    }

    let outcomes_dir = horizon_dir.join("outcomes");
    let receipt_path = outcomes_dir.join(format!("{code}.json"));
    let fresh_bytes = serde_json::to_vec(&Value::Object(payload.clone()))?;

    if receipt_path.is_file() {
        let merged = merge_existing_receipt(&receipt_path, &payload)?;
        let merged_bytes = serde_json::to_vec(&Value::Object(merged))?;
        atomic_write(&receipt_path, &merged_bytes)?;
    } else if !write_once(&receipt_path, &fresh_bytes)? {
        // Concurrent writer won the race; patch late measurements without clobbering immutable fields.
        let merged = merge_existing_receipt(&receipt_path, &payload)?;
        let merged_bytes = serde_json::to_vec(&Value::Object(merged))?;
        atomic_write(&receipt_path, &merged_bytes)?;
    }

    let db_path = input
        .db_path
        .unwrap_or_else(|| horizon_dir.join("research.sqlite3"));
    let mut db = HubDb::open(&db_path)?;
    let _collect = collect_card_outcomes(&mut db, &outcomes_dir)?;
    // Already collected outcomes above, so pass false to avoid a duplicate outcomes scan while
    // still rebuilding catalog-v1.json for custom or default horizon_dir alike.
    // A ledger that has taken in no outcome yet (the first task was discarded) has no catalog.
    let catalog_refreshed = !db.all_live_history()?.is_empty();
    if catalog_refreshed {
        let _cat = refresh_catalog(&mut db, horizon_dir, false)?;
    }
    let catalog_through = read_fresh_catalog(horizon_dir, now_unix_secs())
        .and_then(|c| c.get("through").and_then(Value::as_i64));

    Ok(EmitSummary {
        receipt_path,
        card_id: code,
        tokens_measured,
        fresh_tokens_measured,
        served_model,
        usage_source: measured.and_then(|m| m.source_path),
        ingested: true,
        catalog_through,
        catalog_refreshed,
    })
}

/// Queues a sanitized research question into `<horizon_dir>/inbox/` without storing raw prompt text.
pub fn queue_question(
    prompt: &str,
    question: &str,
    selection: Option<SelectionOverride>,
    request_id: Option<&str>,
    horizon_dir: &Path,
) -> Result<PathBuf> {
    if question.chars().count() > MAX_QUESTION_CHARS {
        bail!("question exceeds {MAX_QUESTION_CHARS} characters");
    }
    let classified = classify_prompt(prompt);
    let selected = resolve_bucket(classified.bucket, selection.as_ref())?;
    let mut obj = Map::new();
    insert_bucket_fields(&mut obj, &selected);
    obj.insert(
        "inferred_family".to_string(),
        json!(classified.bucket.family.as_str()),
    );
    obj.insert(
        "inferred_operation".to_string(),
        json!(classified.bucket.operation.as_str()),
    );
    obj.insert(
        "inferred_complexity".to_string(),
        json!(classified.bucket.complexity.get()),
    );
    obj.insert(
        "inferred_difficulty".to_string(),
        json!(classified.bucket.difficulty.get()),
    );
    obj.insert(
        "inferred_sources".to_string(),
        json!(classified.bucket.sources.as_str()),
    );

    if let Some(sel) = selection.as_ref() {
        if sel.detail {
            obj.insert("detail".to_string(), json!(true));
        }
        if let Some(r) = sel.reuse {
            if r == 0 {
                bail!("invalid reuse procedure id");
            }
            obj.insert("reuse".to_string(), json!(r));
        }
        if sel.count {
            let valid_short = selected.family == Family::Validation
                && selected.operation == Operation::Validate
                && selected.sources == Sources::Single
                && selected.complexity.get() == 2
                && selected.difficulty.get() == 2
                && sel.reuse.is_none()
                && !sel.detail
                && question.chars().count() <= 100;
            if !valid_short {
                bail!("invalid short count workload");
            }
            obj.insert("workload".to_string(), json!("count"));
            obj.insert(
                "acceptance".to_string(),
                json!("Return only the integer count."),
            );
        }
    }

    write_inbox_case(selected.family, obj, question, request_id, horizon_dir)
}

/// Persists a deterministic local numeric check (`remaining` or `tick`) into `<horizon_dir>/inbox/`.
pub fn save_local_check(
    kind: LocalCheckKind,
    values: &[i64],
    preview: &[i64],
    request_id: Option<&str>,
    horizon_dir: &Path,
) -> Result<PathBuf> {
    if values.len() > MAX_LOCAL_VALUES
        || preview.len() > MAX_LOCAL_PREVIEW
        || values
            .iter()
            .any(|&v| v.unsigned_abs() > u64::try_from(MAX_LOCAL_MAGNITUDE).unwrap_or(1_000_000))
    {
        bail!("invalid local numbers");
    }

    let (family, facts) = match kind {
        LocalCheckKind::Remaining => {
            if values.len() != 2 || preview.len() != 1 {
                bail!("invalid local check");
            }
            let total = values[0];
            let excluded = values[1];
            if excluded < 0 || excluded > total {
                bail!("invalid local check");
            }
            (
                Family::Validation,
                json!({
                    "check": "remaining",
                    "rows": [{ "total": total, "excluded": excluded }],
                    "preview": preview,
                }),
            )
        }
        LocalCheckKind::Tick => {
            if values.len() < 4 || preview.len() != values.len().saturating_sub(3) {
                bail!("invalid local check");
            }
            let initial = values[0];
            let velocity = values[1];
            let acceleration = values[2];
            let times = &values[3..];
            if times.iter().any(|&t| !(0..=MAX_TICK_TIME).contains(&t)) {
                bail!("invalid local check");
            }
            let rows: Vec<Value> = times
                .iter()
                .map(|&t| {
                    json!({
                        "rule": "tick",
                        "initial": initial,
                        "velocity": velocity,
                        "acceleration": acceleration,
                        "time": t,
                    })
                })
                .collect();
            (
                Family::Motion,
                json!({
                    "check": "position",
                    "rows": rows,
                    "preview": preview,
                }),
            )
        }
    };

    let bucket = TaskBucket {
        family,
        operation: Operation::Validate,
        complexity: Score::clamped(2),
        difficulty: Score::clamped(2),
        role: Role::Standalone,
        sources: Sources::Single,
    };
    let mut obj = Map::new();
    insert_bucket_fields(&mut obj, &bucket);
    obj.insert("facts".to_string(), facts);
    write_inbox_case(family, obj, "", request_id, horizon_dir)
}

/// Reads current LongHoriZen status from `horizon_dir` for CLI, TUI, and follow frames.
pub fn status(horizon_dir: &Path) -> Result<HorizonStatus> {
    let db_exists = horizon_dir.join("research.sqlite3").is_file();
    let cat_opt = read_fresh_catalog(horizon_dir, now_unix_secs());
    let enabled = db_exists || cat_opt.is_some();
    let auto = fs::read_to_string(horizon_dir.join("auto.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("auto").and_then(Value::as_bool))
        .unwrap_or(false);

    let (through, pending_live, pending_live_metered, buckets_with_advice) = match cat_opt {
        None => (None, 0, 0, 0),
        Some(cat) => {
            let through = cat.get("through").and_then(Value::as_i64);
            let pending_live = cat.get("pending_live").and_then(Value::as_u64).unwrap_or(0);
            let pending_live_metered = cat
                .get("pending_live_metered")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let count = cat
                .get("buckets")
                .and_then(Value::as_object)
                .map_or(0, |buckets| {
                    buckets
                        .values()
                        .filter(|b| {
                            b.get("suggestion").is_some_and(Value::is_object)
                                || b.get("scopes").and_then(Value::as_object).is_some_and(
                                    |scopes| {
                                        scopes.values().any(|s| {
                                            s.get("suggestion").is_some_and(Value::is_object)
                                        })
                                    },
                                )
                        })
                        .count()
                });
            (through, pending_live, pending_live_metered, count)
        }
    };

    Ok(HorizonStatus {
        enabled,
        auto,
        through,
        buckets_with_advice,
        pending_live,
        pending_live_metered,
    })
}

struct ValidatedPick {
    model: String,
    effort: String,
    starts: u64,
    task_starts: u64,
    linked_tasks: u64,
    unlinked_tasks: u64,
    passed: u64,
    excluded_tasks: u64,
    tokens_per_accept: u64,
    retried: u64,
    mean_when_retried: Option<u64>,
    before_first_tokens: u64,
}

fn validate_pick(val: &Value, bucket_starts: u64) -> Option<ValidatedPick> {
    let obj = val.as_object()?;
    if obj.get("hold").is_some_and(|h| !h.is_null()) {
        return None;
    }
    let model_raw = obj.get("model").and_then(Value::as_str)?;
    let model = normalize_model(model_raw);
    if !valid_model(&model) {
        return None;
    }
    let effort_raw = obj.get("effort").and_then(Value::as_str)?;
    let effort = normalize_effort(effort_raw);
    Effort::parse_str(&effort)?;
    let tokens_per_accept = obj.get("tokens_per_accept").and_then(Value::as_u64)?;
    if tokens_per_accept == 0 {
        return None;
    }
    let starts = obj.get("starts").and_then(Value::as_u64)?;
    let task_starts = obj
        .get("task_starts")
        .and_then(Value::as_u64)
        .unwrap_or(starts);
    if starts < MIN_STARTS || starts > task_starts || task_starts > bucket_starts {
        return None;
    }
    let passed = obj.get("passed").and_then(Value::as_u64)?;
    if passed > starts {
        return None;
    }
    let est_val = obj.get("estimated_pass")?;
    if !meets_estimated_pass_floor(est_val) {
        return None;
    }
    let linked_tasks = obj
        .get("linked_tasks")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| task_starts.saturating_sub(starts));
    let unlinked_tasks = obj
        .get("unlinked_tasks")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let excluded_tasks = obj
        .get("excluded_tasks")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let (retried, mean_when_retried, before_first_tokens) =
        match obj.get("recovery").and_then(Value::as_object) {
            None => (0, None, 0),
            Some(rec) => {
                let units = rec.get("units").and_then(Value::as_u64).unwrap_or(starts);
                let reviewed = rec
                    .get("reviewed")
                    .and_then(Value::as_u64)
                    .unwrap_or(starts);
                let metered = rec.get("metered").and_then(Value::as_u64).unwrap_or(starts);
                let retried = rec.get("retried").and_then(Value::as_u64).unwrap_or(0);
                let metered_retries = rec
                    .get("metered_retries")
                    .and_then(Value::as_u64)
                    .unwrap_or(retried);
                if units != starts
                    || reviewed != starts
                    || metered != starts
                    || metered_retries != retried
                    || retried > starts
                {
                    return None;
                }
                let mean = rec.get("mean_when_retried").and_then(parse_rounded_u64);
                let before = rec
                    .get("before_first_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (retried, mean, before)
            }
        };

    Some(ValidatedPick {
        model,
        effort,
        starts,
        task_starts,
        linked_tasks,
        unlinked_tasks,
        passed,
        excluded_tasks,
        tokens_per_accept,
        retried,
        mean_when_retried,
        before_first_tokens,
    })
}

fn format_pick_advisory(heading: &str, pick: &ValidatedPick) -> String {
    let mut s = format!(
        "{heading} · {} {} · {}/{} first passes after grouping · {}",
        pick.model,
        pick.effort,
        pick.passed,
        pick.starts,
        if pick.starts >= 30 {
            "larger sample"
        } else {
            "small sample"
        }
    );
    if pick.linked_tasks > 0 && pick.linked_tasks <= pick.task_starts {
        s.push_str(&format!(" · {} related tasks grouped", pick.linked_tasks));
    }
    if pick.unlinked_tasks > 0 {
        s.push_str(&format!(
            " · {} without a parent or input key",
            pick.unlinked_tasks
        ));
    }
    s.push_str(&format!(
        " · {} tokens per acceptance",
        pick.tokens_per_accept
    ));
    s.push_str(&format!(
        " · {}/{} needed another attempt",
        pick.retried, pick.starts
    ));
    if pick.retried > 0
        && let Some(mean) = pick.mean_when_retried
    {
        s.push_str(&format!(" averaging {mean} extra tokens"));
    }
    if pick.before_first_tokens > 0 {
        s.push_str(&format!(
            " · {} tokens on earlier interruptions",
            pick.before_first_tokens
        ));
    }
    if pick.excluded_tasks > 0 {
        s.push_str(&format!(
            " · {} tasks excluded to keep objectives whole",
            pick.excluded_tasks
        ));
    }
    s.push_str(". Your settings stay unchanged.");
    s
}

fn meets_estimated_pass_floor(val: &Value) -> bool {
    let text = match val {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return false,
    };
    let Ok(rat) = Rational128::parse_decimal_str(&text) else {
        return false;
    };
    let Ok(floor) = Rational128::new(7, 10) else {
        return false;
    };
    let one = Rational128::from_int(1);
    rat >= floor && rat <= one
}

fn parse_rounded_u64(val: &Value) -> Option<u64> {
    if let Some(u) = val.as_u64() {
        return Some(u);
    }
    let text = match val {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    let (int_part, frac_part) = text.split_once('.').unwrap_or((text.as_str(), ""));
    let base = int_part.parse::<u64>().ok()?;
    let round_up = frac_part.as_bytes().first().is_some_and(|&b| b >= b'5');
    Some(if round_up {
        base.saturating_add(1)
    } else {
        base
    })
}

fn merge_existing_receipt(
    path: &Path,
    incoming: &Map<String, Value>,
) -> Result<Map<String, Value>> {
    let existing_text = String::from_utf8_lossy(&fs::read(path)?).into_owned();
    let existing_text = existing_text
        .strip_prefix('\u{feff}')
        .unwrap_or(&existing_text);
    // A damaged receipt (cut short, empty) holds nothing to keep: the new one replaces it.
    let Ok(Value::Object(mut existing)) = serde_json::from_str::<Value>(existing_text) else {
        return Ok(incoming.clone());
    };

    // The ledger never took in an unfinished ending, so the finished one replaces it. Only what
    // was measured before is kept, where the new receipt has nothing.
    if is_unfinished(&existing) && !is_unfinished(incoming) {
        existing.remove("human_review");
        return Ok(merge_receipts(incoming.clone(), &existing));
    }
    Ok(merge_receipts(existing, incoming))
}

/// True for a receipt that the ledger leaves out: interrupted, cancelled, or discarded without
/// a review.
fn is_unfinished(receipt: &Map<String, Value>) -> bool {
    let resolution = receipt.get("resolution").and_then(Value::as_str);
    receipt.get("interrupted").and_then(Value::as_bool) == Some(true)
        || resolution == Some("cancelled")
        || (resolution == Some("discarded") && is_missing_or_null(receipt.get("human_review")))
}

/// Patches `existing` with the late measurements of `incoming`.
fn merge_receipts(
    mut existing: Map<String, Value>,
    incoming: &Map<String, Value>,
) -> Map<String, Value> {
    // Immutable fields from the existing receipt are preserved verbatim.
    for key in [
        "version",
        "source",
        "card_id",
        "objective",
        "input_digest",
        "project_hash",
        "inferred",
        "selected",
        "override",
        "reuse",
        "advisory",
        "provider",
        "requested_model",
        "requested_effort",
        "profile",
        "resolution",
        "independent_review_required",
        "created_at",
        "resolved_at",
        "interrupted",
        "judged",
    ] {
        if !existing.contains_key(key)
            && let Some(val) = incoming.get(key)
        {
            existing.insert(key.to_string(), val.clone());
        }
    }

    // Late-arriving measurement and review fields patch only when missing/null (or unknown model).
    let prev_tokens = existing.get("tokens_measured").and_then(Value::as_u64);
    let new_tokens = incoming.get("tokens_measured").and_then(Value::as_u64);
    let effective_tokens = match (prev_tokens, new_tokens) {
        (None, Some(t)) => {
            existing.insert("tokens_measured".to_string(), json!(t));
            Some(t)
        }
        (Some(t), _) => Some(t),
        (None, None) => None,
    };

    if is_missing_or_null(existing.get("fresh_tokens_measured"))
        && let Some(fresh) = incoming
            .get("fresh_tokens_measured")
            .and_then(Value::as_u64)
        && let Some(total) = effective_tokens
        && fresh <= total
    {
        existing.insert("fresh_tokens_measured".to_string(), json!(fresh));
    }

    let prev_model_missing = existing
        .get("served_model")
        .and_then(Value::as_str)
        .is_none_or(|s| s.is_empty() || s == "unknown");
    if prev_model_missing
        && let Some(m) = incoming
            .get("served_model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && *s != "unknown")
    {
        existing.insert("served_model".to_string(), json!(m));
    }

    for late_key in [
        "active_seconds",
        "elapsed_seconds",
        "quota_delta_pct",
        "turns",
        "checks_status",
        "human_review",
    ] {
        if is_missing_or_null(existing.get(late_key))
            && let Some(val) = incoming.get(late_key)
            && !val.is_null()
        {
            existing.insert(late_key.to_string(), val.clone());
        }
    }

    let prev_runs = existing
        .get("usage_runs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let new_runs = incoming
        .get("usage_runs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if prev_runs == 0 && new_runs > 0 {
        existing.insert("usage_runs".to_string(), json!(new_runs));
    }

    existing
}

fn is_missing_or_null(opt: Option<&Value>) -> bool {
    opt.is_none_or(Value::is_null)
}

fn write_inbox_case(
    family: Family,
    mut fields: Map<String, Value>,
    question: &str,
    request_id: Option<&str>,
    horizon_dir: &Path,
) -> Result<PathBuf> {
    let suffix = match request_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(req) => {
            let full = Sha256Hex::hash_bytes(req.as_bytes()).to_hex();
            full.chars().take(16).collect::<String>()
        }
        None => random_hex_16()?,
    };
    let task = format!("{}-{suffix}", family.as_str());
    fields.insert("task".to_string(), json!(task));
    fields.insert("question".to_string(), json!(question));
    let file = horizon_dir.join("inbox").join(format!("{task}.json"));
    let bytes = serde_json::to_vec(&Value::Object(fields))?;
    let _ = write_once(&file, &bytes)?;
    Ok(file)
}

fn random_hex_16() -> Result<String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random source failed: {e}"))?;
    let mut out = String::with_capacity(16);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

fn resolve_bucket(
    inferred: TaskBucket,
    selection: Option<&SelectionOverride>,
) -> Result<TaskBucket> {
    match selection {
        None => Ok(inferred),
        Some(sel) => Ok(TaskBucket {
            family: sel.family,
            operation: sel.operation,
            complexity: Score::new(sel.complexity)?,
            difficulty: Score::new(sel.difficulty)?,
            role: sel.role,
            sources: sel.sources,
        }),
    }
}

fn sanitize_advisory(raw: AdvisorySnapshot) -> Option<AdvisorySnapshot> {
    let policy = raw.policy.filter(|s| s.len() <= 64);
    let through = raw.through.filter(|&t| t >= 0);
    let model = raw.model.filter(|s| s.len() <= 64);
    let effort = raw.effort.filter(|s| s.len() <= 32);
    let hold_reason = raw.hold_reason.filter(|s| s.len() <= 80);
    if policy.is_none()
        && through.is_none()
        && model.is_none()
        && effort.is_none()
        && hold_reason.is_none()
    {
        None
    } else {
        Some(AdvisorySnapshot {
            policy,
            through,
            model,
            effort,
            hold_reason,
        })
    }
}

fn bucket_to_json(b: &TaskBucket) -> Value {
    json!({
        "family": b.family.as_str(),
        "operation": b.operation.as_str(),
        "complexity": b.complexity.get(),
        "difficulty": b.difficulty.get(),
        "role": b.role.as_str(),
        "sources": b.sources.as_str(),
    })
}

fn insert_bucket_fields(map: &mut Map<String, Value>, b: &TaskBucket) {
    map.insert("family".to_string(), json!(b.family.as_str()));
    map.insert("operation".to_string(), json!(b.operation.as_str()));
    map.insert("complexity".to_string(), json!(b.complexity.get()));
    map.insert("difficulty".to_string(), json!(b.difficulty.get()));
    map.insert("role".to_string(), json!(b.role.as_str()));
    map.insert("sources".to_string(), json!(b.sources.as_str()));
}

fn operation_check_line(op: Operation) -> &'static str {
    match op {
        Operation::Diagnose => {
            "Reproduce the failure and distinguish the cause from a similar symptom."
        }
        Operation::Validate => {
            "Count false approvals and false rejections against a known reference."
        }
        Operation::Critique => "Check each finding against the evidence and record missed defects.",
        Operation::Test => {
            "Use one passing example and one known boundary with explicit expected results."
        }
        Operation::Synthesize => {
            "Trace each conclusion to its inputs and flag unresolved disagreement."
        }
        Operation::Transform => {
            "Compare before and after, including the parts that must stay unchanged."
        }
        Operation::Generate => {
            "Score the result against the brief and record any unmet requirement."
        }
    }
}

fn hold_message(reason: &str) -> Option<&'static str> {
    match reason {
        "incomplete cost or review" => Some("Cost or review data is incomplete."),
        "below quality floor" => Some("The first-pass estimate is below the quality threshold."),
        "sparse evidence" => Some("Too few comparable starts after grouping related tasks."),
        "unknown setting" => Some("The worker setting is missing."),
        "incomplete linked work" => Some("Related work is awaiting a scored result."),
        "partial objective" => {
            Some("Related tasks span different settings or classes. No complete match.")
        }
        "critical error requires review" => Some("A critical error needs review."),
        "reopened task requires review" => Some("Reopened work needs review."),
        "mixed profiles" => Some("The recorded worker profiles differ."),
        "unsupported setting" => Some("The recorded worker setting is unavailable."),
        "incomplete class labels" => Some("Class or profile labels are incomplete."),
        "manual decision" => Some("This class requires a manual decision."),
        _ => None,
    }
}

fn is_consequential_prompt(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let hb = lower.as_bytes();
    for needle in ["publish", "deploy", "delete", "payment", "irreversible"] {
        let nb = needle.as_bytes();
        let mut pos = 0;
        while let Some(rel) = lower[pos..].find(needle) {
            let start = pos + rel;
            let end = start + nb.len();
            let left_ok = start == 0 || !is_word_byte(hb[start - 1]);
            let right_ok = end == hb.len() || !is_word_byte(hb[end]);
            if left_ok && right_ok {
                return true;
            }
            pos = start + 1;
        }
    }
    false
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn normalize_provider_label(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" => "claude",
        "codex" => "codex",
        "grok" => "grok",
        "antigravity" => "antigravity",
        _ => "unknown",
    }
}

fn clean_word(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if !s.is_empty() && s.len() <= 200 {
        Some(s.to_string())
    } else {
        None
    }
}

/// Drops a model name that the ledger cannot hold, such as `claude-opus-5-6[1m]`: with it the
/// whole receipt would be turned away.
fn clean_model(raw: Option<&str>) -> Option<String> {
    clean_word(raw).filter(|name| {
        let model = normalize_model(name);
        model == "unknown" || valid_model(&model)
    })
}

fn sanitize_card_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn make_absolute_best_effort(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn bps_to_json_number(bps: i32) -> Option<Value> {
    let neg = bps < 0;
    let mag = bps.unsigned_abs();
    let whole = mag / 100;
    let rem = mag % 100;
    let formatted = if rem == 0 {
        if neg && whole > 0 {
            format!("-{whole}")
        } else {
            format!("{whole}")
        }
    } else {
        let mut frac = format!("{rem:02}");
        while frac.ends_with('0') {
            frac.pop();
        }
        if neg {
            format!("-{whole}.{frac}")
        } else {
            format!("{whole}.{frac}")
        }
    };
    serde_json::from_str::<Value>(&formatted).ok()
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consequential_guard_and_bps_format() {
        assert!(is_consequential_prompt("Please deploy this service now"));
        assert!(!is_consequential_prompt("Update deployment documentation"));
        assert_eq!(
            bps_to_json_number(120).map(|v| v.to_string()),
            Some("1.2".to_string())
        );
        assert_eq!(
            bps_to_json_number(-5).map(|v| v.to_string()),
            Some("-0.05".to_string())
        );
        assert_eq!(
            bps_to_json_number(0).map(|v| v.to_string()),
            Some("0".to_string())
        );
    }

    type TestRes = std::result::Result<(), Box<dyn std::error::Error>>;

    /// A new, empty folder that is removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Result<Self> {
            let dir = std::env::temp_dir().join(format!("longhorizen-embed-{}", random_hex_16()?));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A settled task with nothing measured.
    fn outcome(task: &str, resolution: Resolution) -> TaskOutcomeInput {
        TaskOutcomeInput {
            task_id: task.to_string(),
            parent_id: None,
            repo_path: PathBuf::from("/work/site"),
            provider: "claude".to_string(),
            requested_model: Some("claude-opus-5-6".to_string()),
            served_model: None,
            requested_effort: Some("high".to_string()),
            worktree_path: None,
            session_id: None,
            config_dir: None,
            usage_source_path: None,
            prompt: format!("Fix the sign-in form, part {task}"),
            attachment: None,
            active_seconds: Some(60),
            elapsed_seconds: Some(90),
            quota_delta_bps: None,
            turns_count: Some(2),
            checks_status: None,
            interrupted: false,
            resolution,
            human_review: None,
            created_at: Some("2026-12-24T10:00:00Z".to_string()),
            resolved_at: Some("2026-12-24T11:00:00Z".to_string()),
            profile: None,
            source: None,
            db_path: None,
        }
    }

    /// How many events the ledger in `dir` holds.
    fn recorded(dir: &Path) -> Result<usize> {
        let db = HubDb::open(&dir.join("research.sqlite3"))?;
        Ok(db.all_live_history()?.len())
    }

    #[test]
    fn a_first_task_that_was_not_finished_is_captured_without_an_error() -> TestRes {
        for (resolution, interrupted) in [
            (Resolution::Discarded, false),
            (Resolution::Cancelled, false),
            (Resolution::Finished, true),
        ] {
            let dir = TempDir::new()?;
            let mut input = outcome("1", resolution);
            input.interrupted = interrupted;
            let summary = emit_and_ingest(input, &dir.0)?;
            assert!(summary.receipt_path.is_file());
            assert!(!summary.catalog_refreshed, "{resolution:?}");
            assert_eq!(summary.catalog_through, None);
        }
        Ok(())
    }

    #[test]
    fn a_model_name_the_ledger_cannot_hold_does_not_lose_the_outcome() -> TestRes {
        for name in ["claude-opus-5-6[1m]", "Gemini 3 Pro (High)"] {
            let dir = TempDir::new()?;
            emit_and_ingest(outcome("1", Resolution::Finished), &dir.0)?;
            let before = recorded(&dir.0)?;
            let mut input = outcome("2", Resolution::Finished);
            input.requested_model = Some(name.to_string());
            emit_and_ingest(input, &dir.0)?;
            assert!(recorded(&dir.0)? > before, "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_stopped_task_that_is_finished_later_is_counted() -> TestRes {
        let dir = TempDir::new()?;
        emit_and_ingest(outcome("1", Resolution::Finished), &dir.0)?;
        let before = recorded(&dir.0)?;
        let mut stopped = outcome("2", Resolution::Discarded);
        stopped.interrupted = true;
        emit_and_ingest(stopped, &dir.0)?;
        assert_eq!(recorded(&dir.0)?, before);

        let mut merged = outcome("2", Resolution::Merged);
        merged.resolved_at = Some("2026-12-24T12:00:00Z".to_string());
        merged.elapsed_seconds = None;
        let summary = emit_and_ingest(merged, &dir.0)?;
        assert!(recorded(&dir.0)? > before);
        let receipt: Value = serde_json::from_slice(&fs::read(&summary.receipt_path)?)?;
        assert_eq!(receipt["resolution"], "merged");
        assert_eq!(receipt["interrupted"], false);
        assert_eq!(receipt["resolved_at"], "2026-12-24T12:00:00Z");

        // An ending the ledger has taken in stays as it is.
        emit_and_ingest(outcome("2", Resolution::Cancelled), &dir.0)?;
        let receipt: Value = serde_json::from_slice(&fs::read(&summary.receipt_path)?)?;
        assert_eq!(receipt["resolution"], "merged");
        Ok(())
    }

    #[test]
    fn a_damaged_receipt_file_does_not_stop_the_capture() -> TestRes {
        let whole = {
            let dir = TempDir::new()?;
            let summary = emit_and_ingest(outcome("1", Resolution::Finished), &dir.0)?;
            fs::read(&summary.receipt_path)?
        };
        let with_mark = [&b"\xEF\xBB\xBF"[..], &whole].concat();
        for (what, bytes) in [
            ("cut short", &whole[..whole.len() / 2]),
            ("empty", &b""[..]),
            ("not text", &b"\xFF\xFE\x00"[..]),
            ("a list", &b"[]"[..]),
            ("byte order mark", &with_mark),
        ] {
            let dir = TempDir::new()?;
            let name = card_code(SOURCE, Path::new("/work/site"), "1");
            let path = dir.0.join("outcomes").join(format!("{name}.json"));
            fs::create_dir_all(dir.0.join("outcomes"))?;
            fs::write(&path, bytes)?;
            let summary = emit_and_ingest(outcome("1", Resolution::Finished), &dir.0)
                .map_err(|e| format!("{what}: {e:#}"))?;
            assert_eq!(summary.receipt_path, path);
            assert!(recorded(&dir.0)? > 0, "{what}");
        }
        Ok(())
    }

    #[test]
    fn attachment_recomputes_digest_and_override() {
        let prompt =
            format!("Check schema validation{HORIZON_PREFIX}Provisional plan{HORIZON_SUFFIX}");
        let att = parse_attachment(None, Some(3), None, &prompt);
        assert!(att.is_some());
        if let Some(a) = att {
            assert_eq!(a.version, 1);
            assert!(!a.is_override);
            assert_eq!(a.reuse, Some(3));
            assert_eq!(a.input_digest.len(), 64);
        }
    }
}
