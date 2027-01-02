//! In-process LongHoriZen embedding facade for Entomatica and native CLI tracking.

pub mod providers;
#[cfg(feature = "standalone-hub")]
pub mod session_track;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use crate::longhorizen_core::classify::{classify_prompt, has_any_word};
use crate::longhorizen_core::ledger::parse_rfc3339_epoch_secs;
use crate::longhorizen_core::normalize::{normalize_effort, normalize_model, valid_model};
use crate::longhorizen_core::outcome::normalize_profile;
use crate::longhorizen_core::types::{
    AttemptState, Cohort, Effort, Family, MAX_LOCAL_MAGNITUDE, MAX_QUESTION_CHARS, MIN_STARTS,
    Operation, Rational128, Resolution, Role, Score, Sha256Hex, Sources, TaskBucket,
};
use crate::longhorizen_core::util::{JsonExt, format_scaled_decimal};
pub use crate::longhorizen_store::HubDb;
use crate::longhorizen_store::catalog_io::{read_fresh_catalog, refresh_catalog};
use crate::longhorizen_store::outcomes_io::{atomic_write, ingest_single_outcome, write_once};
use crate::longhorizen_store::util::{now_unix_secs, random_hex, read_json_bom};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Opening marker of an attached Long Horizon plan block.
pub const HORIZON_PREFIX: &str = crate::longhorizen_core::classify::HORIZON_PREFIX;
/// Closing marker of an attached Long Horizon plan block.
pub const HORIZON_SUFFIX: &str = crate::longhorizen_core::classify::HORIZON_SUFFIX;
/// Canonical outcome receipt source identifier emitted by Entomatica.
pub const SOURCE: &str = "entomatica";

const MAX_LOCAL_VALUES: usize = 35;
const MAX_LOCAL_PREVIEW: usize = 32;
const MAX_TICK_TIME: i64 = 10_000;
const CONSEQUENTIAL_WORDS: &[&str] = &["publish", "deploy", "delete", "payment", "irreversible"];
const IMMUTABLE_KEYS: &[&str] = &[
    "version", "source", "card_id", "objective", "input_digest", "project_hash", "inferred",
    "selected", "override", "reuse", "advisory", "provider", "requested_model", "requested_effort",
    "profile", "resolution", "independent_review_required", "created_at", "resolved_at", "interrupted", "judged",
];
const LATE_KEYS: &[&str] = &["active_seconds", "elapsed_seconds", "quota_delta_pct", "turns", "checks_status", "human_review"];

/// User-supplied classification override for advisory planning, queuing, or attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionOverride {
    #[doc = "Selected family label."] pub family: Family,
    #[doc = "Selected operation label."] pub operation: Operation,
    #[doc = "Complexity score (`1..=5`)."] pub complexity: u8,
    #[doc = "Difficulty score (`1..=5`)."] pub difficulty: u8,
    #[doc = "Worker role label."] pub role: Role,
    #[doc = "Source multiplicity label."] pub sources: Sources,
    #[doc = "Optional detail flag for queued research cases."] #[serde(default)] pub detail: bool,
    #[doc = "Optional procedure reuse count (`> 0`)."] #[serde(default)] pub reuse: Option<u64>,
    #[doc = "Optional short-count validation workload flag."] #[serde(default)] pub count: bool,
}

/// Snapshot of routing advisory state attached to a task or returned by [`plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisorySnapshot {
    #[doc = "Active routing policy name (e.g., `\"shadow-3\"`)."]
    #[serde(default, skip_serializing_if = "Option::is_none")] pub policy: Option<String>,
    #[doc = "Event sequence cutoff reflected in the catalog."]
    #[serde(default, skip_serializing_if = "Option::is_none")] pub through: Option<i64>,
    #[doc = "Recommended model identifier, when eligible."]
    #[serde(default, skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[doc = "Recommended effort tier, when eligible."]
    #[serde(default, skip_serializing_if = "Option::is_none")] pub effort: Option<String>,
    #[doc = "Hold reason when no model recommendation is made."]
    #[serde(default, rename = "holdReason", alias = "hold_reason", skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
}

/// Result of advisory planning produced by [`plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisoryPlan {
    #[doc = "Multi-line plan text suitable for optional prompt attachment."] pub plan: String,
    #[doc = "Suggested controlled comparison question."] pub question: String,
    #[doc = "Concise advisory sentence explaining matched evidence or hold reason."] pub advisory: String,
    #[doc = "Structured advisory snapshot persisted on task attachments."] pub advisory_snapshot: Option<AdvisorySnapshot>,
    #[doc = "Number of queued research answers awaiting review."] pub pending: u64,
    #[doc = "Number of live submissions awaiting review."] pub live_pending: u64,
    #[doc = "Effective classification bucket (after applying any override)."] pub bucket: TaskBucket,
    #[doc = "Prompt-inferred classification bucket (before any override)."] pub inferred: TaskBucket,
}

/// Validated metadata record attached to a task prompt via `[Long Horizon v1]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HorizonAttachment {
    #[doc = "Attachment format version (`1`)."] pub version: u32,
    #[doc = "Classification inferred deterministically from the stripped prompt."] pub inferred: TaskBucket,
    #[doc = "Final selected classification (equals `inferred` unless overridden)."] pub selected: TaskBucket,
    #[doc = "True when `selected` differs from `inferred`."] #[serde(rename = "override")] pub is_override: bool,
    #[doc = "SHA-256 hex digest of the stripped original prompt."] #[serde(rename = "inputDigest")] pub input_digest: String,
    #[doc = "RFC 3339 timestamp when the attachment was created."] #[serde(rename = "attachedAt")] pub attached_at: String,
    #[doc = "Optional procedure reuse identifier."] #[serde(default, skip_serializing_if = "Option::is_none")] pub reuse: Option<u64>,
    #[doc = "Optional advisory snapshot captured at attachment time."] #[serde(default, skip_serializing_if = "Option::is_none")] pub advisory: Option<AdvisorySnapshot>,
}

/// Explicit human verdict recorded at task completion or discard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanReviewInput {
    #[doc = "Verdict (`\"pass\"` or `\"fail\"`)."] pub verdict: String,
    #[doc = "Optional reviewer identifier (defaults to `\"human/operator\"`)."] pub reviewer: Option<String>,
    #[doc = "Concise review evidence (`1..=400` chars)."] pub evidence: String,
}

/// Typed input passed from Entomatica to [`emit_and_ingest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOutcomeInput {
    #[doc = "Unique task identifier within the repository (e.g., card number or slug)."] pub task_id: String,
    #[doc = "Optional parent task identifier for objective grouping."] pub parent_id: Option<String>,
    #[doc = "Repository root path (hashed via SHA-256 prefix; never written verbatim)."] pub repo_path: PathBuf,
    #[doc = "Agent provider (`\"claude\"`, `\"codex\"`, `\"grok\"`, `\"antigravity\"`, or `\"unknown\"`)."] pub provider: String,
    #[doc = "Requested model identifier."] pub requested_model: Option<String>,
    #[doc = "Served model identifier (preferred over `requested_model` and transcript reading)."] pub served_model: Option<String>,
    #[doc = "Requested effort tier."] pub requested_effort: Option<String>,
    #[doc = "Worktree directory used before cleanup."] pub worktree_path: Option<PathBuf>,
    #[doc = "Provider session or conversation ID used for transcript lookup."] pub session_id: Option<String>,
    #[doc = "Optional provider config directory override."] pub config_dir: Option<PathBuf>,
    #[doc = "Optional explicit transcript/usage file path."] pub usage_source_path: Option<PathBuf>,
    #[doc = "Raw task prompt text (used strictly to compute digest and classification; never stored)."] pub prompt: String,
    #[doc = "Previously validated attachment metadata, when attached via composer."] pub attachment: Option<HorizonAttachment>,
    #[doc = "Active run duration in whole seconds, when tracked."] pub active_seconds: Option<u64>,
    #[doc = "Elapsed wall duration in whole seconds, when tracked."] pub elapsed_seconds: Option<u64>,
    #[doc = "Quota percentage delta in basis points (`120` = `1.2%`)."] pub quota_delta_bps: Option<i32>,
    #[doc = "Number of assistant turns executed, when tracked."] pub turns_count: Option<u64>,
    #[doc = "Check outcome (`\"passed\"`, `\"failed\"`, or `None`)."] pub checks_status: Option<String>,
    #[doc = "True if execution was interrupted before finishing."] pub interrupted: bool,
    #[doc = "Terminal card resolution."] pub resolution: Resolution,
    #[doc = "Optional human review verdict (enables `Discard · Miss` ingestion)."] pub human_review: Option<HumanReviewInput>,
    #[doc = "Optional RFC 3339 task creation timestamp."] pub created_at: Option<String>,
    #[doc = "Optional RFC 3339 task resolution timestamp."] pub resolved_at: Option<String>,
    #[doc = "Optional execution profile (defaults to `\"provider-defaults\"`)."] pub profile: Option<String>,
    #[doc = "Optional receipt source override (defaults to [`SOURCE`])."] pub source: Option<String>,
    #[doc = "Optional SQLite database override (defaults to `<horizon_dir>/research.sqlite3`)."] pub db_path: Option<PathBuf>,
}

/// Summary returned by [`emit_and_ingest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmitSummary {
    #[doc = "Path to the written or patched outcome receipt JSON file."] pub receipt_path: PathBuf,
    #[doc = "Receipt card code (`<source>-<project_hash>-<task_id>`)."] pub card_id: String,
    #[doc = "Resolved total tokens measured from input/provider logs."] pub tokens_measured: Option<u64>,
    #[doc = "Resolved uncached fresh tokens measured from provider logs."] pub fresh_tokens_measured: Option<u64>,
    #[doc = "Resolved served model identifier."] pub served_model: Option<String>,
    #[doc = "Transcript or usage file path from which usage was read."] pub usage_source: Option<PathBuf>,
    #[doc = "True when `ingest_single_outcome` succeeded against the database."] pub ingested: bool,
    #[doc = "Catalog sequence cutoff after refreshing `catalog-v1.json`."] pub catalog_through: Option<i64>,
    #[doc = "True when `catalog-v1.json` was refreshed."] pub catalog_refreshed: bool,
}

/// Deterministic local numeric check variants accepted by [`save_local_check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalCheckKind {
    #[doc = "Remaining-count check (`[total, excluded]` -> `[remaining]`)."] Remaining,
    #[doc = "Discrete tick kinematics check (`[initial, velocity, acceleration, t1, ...]`)."] Tick,
}

/// High-level LongHoriZen status frame for Entomatica CLI/TUI/follow streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HorizonStatus {
    #[doc = "True when a local catalog or database exists in `horizon_dir`."] pub enabled: bool,
    #[doc = "True when automatic outcome capture is enabled in `<horizon_dir>/auto.json`."] pub auto: bool,
    #[doc = "Latest catalog sequence cutoff, if a fresh catalog exists."] pub through: Option<i64>,
    #[doc = "Count of catalog buckets carrying an eligible bucket- or scope-level suggestion."] pub buckets_with_advice: usize,
    #[doc = "Count of pending live submissions awaiting review."] pub pending_live: u64,
    #[doc = "Count of metered pending live submissions awaiting review."] pub pending_live_metered: u64,
}

/// Returns the first 16 lowercase hex characters of the SHA-256 of the resolved repository path.
pub fn project_hash(repo_path: &Path) -> String {
    let resolved = repo_path.canonicalize().unwrap_or_else(|_| {
        if repo_path.is_absolute() { repo_path.to_path_buf() }
        else { std::env::current_dir().map_or_else(|_| repo_path.to_path_buf(), |c| c.join(repo_path)) }
    });
    Sha256Hex::hash_bytes(resolved.to_string_lossy().as_bytes()).to_hex()[..16].to_string()
}

fn card_code_with_hash(source: &str, p_hash: &str, id: &str) -> String {
    format!("{}-{p_hash}-{}", sanitize_card_segment(source, SOURCE), sanitize_card_segment(id, "task"))
}

/// Formats the anonymized unique card code (`<source>-<project_hash>-<id>`).
pub fn card_code(source: &str, repo_path: &Path, id: &str) -> String {
    card_code_with_hash(source, &project_hash(repo_path), id)
}

/// Pure in-memory bucket classification without reading `catalog-v1.json`.
pub fn classify_bucket(prompt: &str, selection: Option<SelectionOverride>) -> Result<TaskBucket> {
    resolve_bucket(classify_prompt(prompt).bucket, selection.as_ref())
}

/// Computes an advisory plan from `prompt`, optional `selection`, and the local catalog in `horizon_dir`.
pub fn plan(prompt: &str, selection: Option<SelectionOverride>, horizon_dir: &Path) -> Result<AdvisoryPlan> {
    let classified = classify_prompt(prompt);
    let bucket = resolve_bucket(classified.bucket, selection.as_ref())?;
    let (family, operation, c, d) = (bucket.family.as_str(), bucket.operation.as_str(), bucket.complexity.get(), bucket.difficulty.get());
    let (mut advisory, mut evidence) = ("No recent routing evidence for this draft.".to_string(), "No usable local catalog".to_string());
    let (mut pending, mut live_pending) = (0u64, 0u64);
    let mut comparison = "Compare Luna Low and Terra Low on one fresh, identical example.".to_string();
    let mut advisory_snapshot: Option<AdvisorySnapshot> = None;

    if let Some(snapshot) = read_fresh_catalog(horizon_dir, now_unix_secs()) {
        let mut snap = AdvisorySnapshot {
            policy: snapshot.opt_str("policy").map(str::to_owned),
            through: snapshot.i64("through"),
            ..Default::default()
        };
        pending = snapshot.u64("pending").unwrap_or(0);
        live_pending = snapshot.u64("pending_live").unwrap_or(0);
        let stamp = snapshot.opt_str("generated").and_then(|s| s.get(..10)).unwrap_or("recent");
        let row = snapshot.get("buckets").and_then(Value::as_object).and_then(|m| m.get(&format!("{family}/{c}/{d}")));
        match row {
            None => evidence = format!("No matching family and scores on {stamp}"),
            Some(rv) => {
                let (starts, passes, measured, comparisons) = (
                    rv.u64("starts").unwrap_or(0), rv.u64("passes").unwrap_or(0),
                    rv.u64("measured").unwrap_or(0), rv.u64("comparisons").unwrap_or(0),
                );
                if passes <= starts && measured <= starts {
                    evidence = format!("{stamp} family totals across operations · {passes}/{starts} first passes, {measured} with time and tokens, {comparisons} comparison answers");
                    if snap.policy.as_deref() == Some("shadow-3") {
                        let scope_key = format!("{operation}/{}/{}", bucket.role.as_str(), bucket.sources.as_str());
                        let scoped = rv.get("scopes").and_then(Value::as_object).and_then(|m| m.get(&scope_key));
                        let scoped_pick = scoped.and_then(|s| s.get("suggestion")).and_then(|p| validate_pick(p, starts));
                        let family_pick = rv.get("suggestion").and_then(|p| validate_pick(p, starts));
                        if bucket.role == Role::Unknown || bucket.sources == Sources::Unknown {
                            advisory = "Select a role and source type for a matched estimate.".into();
                            snap.hold_reason = Some("incomplete class labels".into());
                        } else if let Some(pick) = scoped_pick {
                            advisory = format_pick_advisory("Matched estimate", &pick);
                            (snap.model, snap.effort) = (Some(pick.model), Some(pick.effort));
                        } else if let Some(pick) = family_pick {
                            advisory = format_pick_advisory("Matched family estimate", &pick);
                            (snap.model, snap.effort) = (Some(pick.model), Some(pick.effort));
                        } else if let Some((r, msg)) = scoped.and_then(|s| s.opt_str("reason"))
                            .and_then(|r| hold_message(r).map(|msg| (r, msg)))
                        {
                            snap.hold_reason = Some(r.into());
                            advisory = msg.into();
                        } else {
                            snap.hold_reason = Some("no matching scope".into());
                            advisory = "No recent matching operation, role and source type.".into();
                        }
                    }
                    if starts > 0 && passes < starts {
                        comparison = "Hold the worker fixed and compare the original instructions with one typed example or explicit acceptance criterion.".into();
                    } else if comparisons > 0 {
                        comparison = "Repeat the leading comparison on a new task of this operation. Separate generation from inspection.".into();
                    } else if starts >= 3 {
                        comparison = "Compare Luna Low and Medium on the same input and check whether added effort changes acceptance.".into();
                    }
                    if measured < starts { comparison.push_str(" Fill missing timing and token evidence on the next measured attempt."); }
                }
            }
        }
        advisory_snapshot = Some(snap);
    }

    let check = operation_check_line(bucket.operation);
    if bucket.family == Family::Motion { comparison = "Compare the brief with typed helper semantics on a new trajectory.".into(); }
    else if bucket.family == Family::Validation { comparison = "Compare a single-source check with a matching join at the same settings.".into(); }
    if is_consequential_prompt(prompt) {
        advisory = "Manual decision required for consequential work.".into();
        let (policy, through) = advisory_snapshot.as_ref().map_or((None, None), |s| (s.policy.clone(), s.through));
        advisory_snapshot = Some(AdvisorySnapshot { policy, through, model: None, effort: None, hold_reason: Some("manual decision".into()) });
    }
    let plan_text = format!(
        "Provisional class · {family} / {operation} / complexity {c} / difficulty {d} / {} / {}.\n\
         Evidence · {evidence}.\n{}\n{check}\n\
         Work once within existing limits. Record the method and acceptance evidence where allowed. Leave unknowns blank. No additional runs.",
        bucket.role.as_str(), bucket.sources.as_str(), classified.boundary
    );
    if pending > 0 { advisory.push_str(&format!(" Research answers awaiting review · {pending}.")); }
    if live_pending > 0 { advisory.push_str(&format!(" Live submissions awaiting review · {live_pending}.")); }
    Ok(AdvisoryPlan {
        plan: plan_text, question: format!("Design one controlled {family} test. {comparison} {check}"),
        advisory, advisory_snapshot, pending, live_pending, bucket, inferred: classified.bucket,
    })
}

/// Validates opt-in Long Horizon metadata attached to a prompt via `[Long Horizon v1]`.
pub fn parse_attachment(
    selected: Option<SelectionOverride>,
    reuse: Option<u64>,
    advisory: Option<AdvisorySnapshot>,
    prompt: &str,
) -> Option<HorizonAttachment> {
    let marker = prompt.rfind(HORIZON_PREFIX).filter(|_| prompt.ends_with(HORIZON_SUFFIX))?;
    let original = prompt[..marker].trim();
    if original.is_empty() { return None; }
    let classified = classify_prompt(original);
    let effective = resolve_bucket(classified.bucket, selected.as_ref()).ok()?;
    Some(HorizonAttachment {
        version: 1, inferred: classified.bucket, selected: effective,
        is_override: classified.bucket != effective, input_digest: classified.input_digest.to_hex(),
        attached_at: now_rfc3339_fallback(), reuse: reuse.filter(|&r| r > 0), advisory: advisory.and_then(sanitize_advisory),
    })
}

/// Parses an RFC 3339 timestamp with explicit timezone offset into Unix epoch seconds.
pub fn parse_rfc3339_epoch(raw: &str) -> Option<i64> { parse_rfc3339_epoch_secs(raw) }

/// Refreshes `catalog-v1.json` inside `horizon_dir` when the ledger contains live events.
pub fn refresh_catalog_now(horizon_dir: &Path) -> Result<Option<i64>> {
    let db_path = horizon_dir.join("research.sqlite3");
    if !db_path.is_file() { return Ok(None); }
    let mut db = HubDb::open(&db_path)?;
    if !db.has_live_events()? { return Ok(None); }
    Ok(Some(refresh_catalog(&mut db, horizon_dir, false)?.through))
}

/// Lists pending submissions awaiting review via projected `HubDb` attempts.
pub fn list_pending(horizon_dir: &Path, live_only: bool) -> Result<Vec<Value>> {
    let db_path = horizon_dir.join("research.sqlite3");
    if !db_path.is_file() { return Ok(Vec::new()); }
    let db = HubDb::open_read_only(&db_path)?;
    let events = if live_only { db.all_live_history()? } else { db.all_history()? };
    let mut submit_meta: HashMap<i64, (String, String, String, String, Option<String>)> = HashMap::new();
    for ev in &events {
        if matches!(ev.kind.as_str(), "submit" | "recover") {
            let prefix = format!("{}/", ev.project);
            let orig_task = if ev.project != "longhorizen" {
                ev.task.strip_prefix(&prefix).unwrap_or(&ev.task).to_owned()
            } else {
                ev.task.clone()
            };
            let resolution = ev.data.opt_str("resolution").map(str::to_owned).or_else(|| {
                ev.data.opt_str("result")
                    .and_then(|r| r.split("Resolution ").nth(1))
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            });
            submit_meta.insert(ev.seq.get(), (ev.project.clone(), orig_task, ev.kind.clone(), ev.received_iso.clone(), resolution));
        }
    }
    let attempts = HubDb::project_core_attempts(&events)?;
    let mut rows = Vec::new();
    for a in attempts {
        if a.state != AttemptState::Pending { continue; }
        if live_only && (a.cohort != Cohort::Live || a.has_series || a.is_call) { continue; }
        let Some(sub_seq) = a.submission.map(|s| s.get()) else { continue; };
        let Some((project, task, kind, received, resolution)) = submit_meta.remove(&sub_seq) else { continue; };
        let served_model = (!a.model.is_empty() && a.model != "unknown").then_some(a.model);
        rows.push((sub_seq, json!({
            "seq": sub_seq, "project": project, "task": task, "kind": kind, "received": received,
            "served_model": served_model, "tokens_measured": a.tokens.map(|t| t.get()), "resolution": resolution,
        })));
    }
    rows.sort_by_key(|(seq, _)| *seq);
    Ok(rows.into_iter().map(|(_, v)| v).collect())
}

/// Records a human review event through `HubDb::record` (preserving transactions, blind-review,
/// self-review, interrupted-verdict, and pilot checks) and refreshes `catalog-v1.json`.
pub fn record_review(horizon_dir: &Path, ref_seq: i64, verdict: &str, evidence: &str) -> Result<i64> {
    let db_path = horizon_dir.join("research.sqlite3");
    if !db_path.is_file() { bail!("LongHoriZen database not found at {}", db_path.display()); }
    let mut db = HubDb::open(&db_path)?;
    let Some((project, task, kind)) = db.find_event_meta(ref_seq)? else {
        bail!("Submission seq {ref_seq} not found");
    };
    if kind != "submit" && kind != "recover" {
        bail!("Event seq {ref_seq} is '{kind}', not a submit/recover event");
    }
    let seq = db.record(
        &project,
        "human/operator",
        &format!("{task}/review-{ref_seq}"),
        "review",
        &json!({ "ref": ref_seq, "verdict": verdict, "evidence": evidence }),
    )?;
    if db.has_live_events()? {
        let _ = refresh_catalog(&mut db, horizon_dir, false)?;
    }
    Ok(seq)
}

/// Records or changes the operator's verdict on a card whose receipt is already in `<horizon_dir>/outcomes/`.
/// A graded card counts as finished work, so a receipt kept as interrupted becomes one that is ingested.
/// Returns `false`, having changed nothing, when the card has no receipt.
pub fn grade_card(horizon_dir: &Path, card_id: &str, verdict: &str, evidence: &str) -> Result<bool> {
    const PROJECT: &str = "longhorizen";
    const OPERATOR: &str = "human/operator";
    let path = horizon_dir.join("outcomes").join(format!("{card_id}.json"));
    if !path.is_file() { return Ok(false); }
    let Value::Object(mut receipt) = read_json_bom(&path)? else { bail!("receipt payload not an object"); };
    receipt.insert("interrupted".into(), json!(false));
    receipt.insert("human_review".into(), json!({ "verdict": verdict, "reviewer": OPERATOR, "evidence": evidence }));
    let task = format!("{}/{}/{card_id}", receipt.str("source"), receipt.str("project_hash"));
    atomic_write(&path, &serde_json::to_vec(&Value::Object(receipt))?)?;

    let mut db = HubDb::open(&horizon_dir.join("research.sqlite3"))?;
    let took = ingest_single_outcome(&mut db, &path)?;
    if took.invalid + took.conflict + took.unfinished > 0 { bail!("LongHoriZen could not take in the receipt {card_id}"); }
    let prior = db.history(PROJECT, Some(&task), None)?;
    let last = prior.iter().rev().find(|e| matches!(e.kind.as_str(), "review" | "correct"))
        .ok_or_else(|| anyhow!("no review was recorded for {card_id}"))?;
    if last.data.opt_str("verdict") != Some(verdict) {
        let seq = last.seq.get();
        db.record(PROJECT, OPERATOR, &format!("{task}/correct-{seq}"), "correct",
            &json!({ "ref": seq, "verdict": verdict, "evidence": evidence, "reason": "The operator changed the grade" }))?;
    }
    if db.has_live_events()? { let _ = refresh_catalog(&mut db, horizon_dir, false)?; }
    Ok(true)
}

/// Resolves 4-provider usage BEFORE cleanup, writes/patches the outcome receipt JSON in
/// `<horizon_dir>/outcomes/`, ingests into SQLite, and refreshes `catalog-v1.json` in-process.
pub fn emit_and_ingest(input: TaskOutcomeInput, horizon_dir: &Path) -> Result<EmitSummary> {
    emit_and_ingest_opts(input, horizon_dir, true)
}

/// Same as [`emit_and_ingest`], allowing callers such as backfill to defer `catalog-v1.json` refresh.
pub fn emit_and_ingest_opts(input: TaskOutcomeInput, horizon_dir: &Path, refresh_cat: bool) -> Result<EmitSummary> {
    emit_and_ingest_with_db(input, horizon_dir, refresh_cat, None)
}

/// Same as [`emit_and_ingest_opts`], optionally reusing an open [`HubDb`] handle across calls.
pub fn emit_and_ingest_with_db(
    input: TaskOutcomeInput,
    horizon_dir: &Path,
    refresh_cat: bool,
    existing_db: Option<&mut HubDb>,
) -> Result<EmitSummary> {
    let source = input.source.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(SOURCE);
    let p_hash = project_hash(&input.repo_path);
    let code = card_code_with_hash(source, &p_hash, &input.task_id);
    let objective = input.parent_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        .map_or_else(|| code.clone(), |p| card_code_with_hash(source, &p_hash, p));

    let measured = (input.session_id.as_deref().is_some_and(|s| !s.trim().is_empty()) || input.usage_source_path.is_some())
        .then(|| providers::locate_and_read_usage(
            &input.provider, input.session_id.as_deref().unwrap_or(""),
            input.worktree_path.as_deref(), input.config_dir.as_deref(), input.usage_source_path.as_deref(),
        ))
        .flatten();

    let (inferred, selected, is_override, input_digest, reuse, adv_snap, attached_at) = match &input.attachment {
        Some(a) => (a.inferred, a.selected, a.is_override, a.input_digest.clone(), a.reuse, a.advisory.clone(), Some(a.attached_at.clone())),
        None => { let c = classify_prompt(&input.prompt); (c.bucket, c.bucket, false, c.input_digest.to_hex(), None, None, None) }
    };
    let resolved_at = input.resolved_at.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(now_rfc3339_fallback);
    let created_at = input.created_at.clone().filter(|s| !s.trim().is_empty()).or(attached_at).unwrap_or_else(|| resolved_at.clone());
    let elapsed_seconds = input.elapsed_seconds.or_else(|| {
        let (s, e) = (parse_rfc3339_epoch_secs(&created_at)?, parse_rfc3339_epoch_secs(&resolved_at)?);
        (e >= s).then(|| u64::try_from(e.saturating_sub(s)).ok()).flatten()
    });

    let requested_model = clean_model(input.requested_model.as_deref());
    let served_model = clean_model(input.served_model.as_deref()).or_else(|| measured.as_ref().and_then(|m| m.served_model.clone()));
    let tokens_measured = measured.as_ref().map(|m| m.tokens);
    let fresh_tokens_measured = measured.as_ref().and_then(|m| m.fresh.filter(|&f| f <= m.tokens));
    let adv_ref = adv_snap.unwrap_or_default();

    let raw_profile = clean_word(input.profile.as_deref()).unwrap_or_else(|| "provider-defaults".into());
    let profile = normalize_profile(&raw_profile).map_err(|e| anyhow!("{e}"))?;
    let mut payload_val = json!({
        "version": 1, "source": source, "card_id": code, "objective": objective,
        "input_digest": input_digest, "project_hash": p_hash,
        "inferred": bucket_to_json(&inferred), "selected": bucket_to_json(&selected),
        "override": is_override, "reuse": reuse,
        "advisory": { "policy": adv_ref.policy, "through": adv_ref.through, "model": adv_ref.model, "effort": adv_ref.effort, "hold_reason": adv_ref.hold_reason },
        "provider": normalize_provider_label(&input.provider),
        "requested_model": requested_model, "served_model": served_model,
        "requested_effort": clean_word(input.requested_effort.as_deref()),
        "profile": profile,
        "resolution": input.resolution.as_str(), "independent_review_required": true,
        "checks_status": input.checks_status.as_deref().filter(|s| matches!(*s, "passed" | "failed")),
        "judged": Value::Null, "interrupted": input.interrupted, "turns": input.turns_count,
        "usage_runs": u64::from(measured.is_some()), "tokens_measured": tokens_measured,
        "created_at": created_at, "resolved_at": resolved_at, "elapsed_seconds": elapsed_seconds,
    });
    if let Some(m) = payload_val.as_object_mut() {
        if let Some(f) = fresh_tokens_measured { m.insert("fresh_tokens_measured".into(), json!(f)); }
        if let Some(a) = input.active_seconds { m.insert("active_seconds".into(), json!(a)); }
        if let Some(qd) = input.quota_delta_bps.and_then(bps_to_json_number) { m.insert("quota_delta_pct".into(), qd); }
        if let Some(ref hr) = input.human_review {
            m.insert("human_review".into(), json!({
                "verdict": hr.verdict.trim().to_ascii_lowercase(),
                "reviewer": hr.reviewer.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("human/operator"),
                "evidence": hr.evidence.trim(),
            }));
        }
    }

    let outcomes_dir = horizon_dir.join("outcomes");
    let receipt_path = outcomes_dir.join(format!("{code}.json"));
    let Some(payload) = payload_val.as_object() else { bail!("receipt payload not an object"); };
    if receipt_path.is_file() || !write_once(&receipt_path, &serde_json::to_vec(&payload_val)?)? {
        atomic_write(&receipt_path, &serde_json::to_vec(&Value::Object(merge_existing_receipt(&receipt_path, payload)?))?)?;
    }

    let mut owned_db;
    let db = match existing_db {
        Some(db) => db,
        None => {
            owned_db = HubDb::open(&input.db_path.unwrap_or_else(|| horizon_dir.join("research.sqlite3")))?;
            &mut owned_db
        }
    };
    let _ = ingest_single_outcome(db, &receipt_path)?;
    let latest_seq = db.latest_live_seq()?;
    let cached_cat = read_fresh_catalog(horizon_dir, now_unix_secs());
    let cached_through = cached_cat.as_ref().and_then(|c| c.i64("through"));
    let (catalog_refreshed, catalog_through) = if refresh_cat && latest_seq.is_some() && cached_through != latest_seq {
        (true, Some(refresh_catalog(db, horizon_dir, false)?.through))
    } else {
        (false, cached_through)
    };
    Ok(EmitSummary {
        receipt_path, card_id: code, tokens_measured, fresh_tokens_measured, served_model,
        usage_source: measured.and_then(|m| m.source_path), ingested: true, catalog_through, catalog_refreshed,
    })
}

/// Queues a sanitized research question into `<horizon_dir>/inbox/` without storing raw prompt text.
pub fn queue_question(prompt: &str, question: &str, selection: Option<SelectionOverride>, request_id: Option<&str>, horizon_dir: &Path) -> Result<PathBuf> {
    if question.chars().count() > MAX_QUESTION_CHARS { bail!("question exceeds {MAX_QUESTION_CHARS} characters"); }
    let c = classify_prompt(prompt);
    let sel_b = resolve_bucket(c.bucket, selection.as_ref())?;
    let mut obj = Map::new();
    insert_bucket_fields(&mut obj, &sel_b);
    for (k, v) in [
        ("inferred_family", json!(c.bucket.family.as_str())), ("inferred_operation", json!(c.bucket.operation.as_str())),
        ("inferred_complexity", json!(c.bucket.complexity.get())), ("inferred_difficulty", json!(c.bucket.difficulty.get())),
        ("inferred_sources", json!(c.bucket.sources.as_str())),
    ] { obj.insert(k.into(), v); }
    if let Some(sel) = selection.as_ref() {
        if sel.detail { obj.insert("detail".into(), json!(true)); }
        if let Some(r) = sel.reuse { if r == 0 { bail!("invalid reuse procedure id"); } obj.insert("reuse".into(), json!(r)); }
        if sel.count {
            let valid_short = sel_b.family == Family::Validation && sel_b.operation == Operation::Validate
                && sel_b.sources == Sources::Single && sel_b.complexity.get() == 2 && sel_b.difficulty.get() == 2
                && sel.reuse.is_none() && !sel.detail && question.chars().count() <= 100;
            if !valid_short { bail!("invalid short count workload"); }
            obj.insert("workload".into(), json!("count"));
            obj.insert("acceptance".into(), json!("Return only the integer count."));
        }
    }
    write_inbox_case(sel_b.family, obj, question, request_id, horizon_dir)
}

/// Persists a deterministic local numeric check (`remaining` or `tick`) into `<horizon_dir>/inbox/`.
pub fn save_local_check(kind: LocalCheckKind, values: &[i64], preview: &[i64], request_id: Option<&str>, horizon_dir: &Path) -> Result<PathBuf> {
    let max_mag = u64::try_from(MAX_LOCAL_MAGNITUDE).unwrap_or(1_000_000);
    if values.len() > MAX_LOCAL_VALUES || preview.len() > MAX_LOCAL_PREVIEW || values.iter().any(|&v| v.unsigned_abs() > max_mag) {
        bail!("invalid local numbers");
    }
    let (family, facts) = match kind {
        LocalCheckKind::Remaining => {
            if values.len() != 2 || preview.len() != 1 || values[1] < 0 || values[1] > values[0] { bail!("invalid local check"); }
            (Family::Validation, json!({ "check": "remaining", "rows": [{ "total": values[0], "excluded": values[1] }], "preview": preview }))
        }
        LocalCheckKind::Tick => {
            if values.len() < 4 || preview.len() != values.len().saturating_sub(3) || values[3..].iter().any(|&t| !(0..=MAX_TICK_TIME).contains(&t)) {
                bail!("invalid local check");
            }
            let rows: Vec<Value> = values[3..].iter().map(|&t| json!({ "rule": "tick", "initial": values[0], "velocity": values[1], "acceleration": values[2], "time": t })).collect();
            (Family::Motion, json!({ "check": "position", "rows": rows, "preview": preview }))
        }
    };
    let mut obj = Map::new();
    insert_bucket_fields(&mut obj, &TaskBucket { family, operation: Operation::Validate, complexity: Score::clamped(2), difficulty: Score::clamped(2), role: Role::Standalone, sources: Sources::Single });
    obj.insert("facts".into(), facts);
    write_inbox_case(family, obj, "", request_id, horizon_dir)
}

/// Reads current LongHoriZen status from `horizon_dir` for CLI, TUI, and follow frames.
pub fn status(horizon_dir: &Path) -> Result<HorizonStatus> {
    let cat_opt = read_fresh_catalog(horizon_dir, now_unix_secs());
    let enabled = horizon_dir.join("research.sqlite3").is_file() || cat_opt.is_some();
    let auto = read_json_bom(&horizon_dir.join("auto.json")).ok().is_some_and(|v| v.bool("auto"));
    let (through, pending_live, pending_live_metered, buckets_with_advice) = match cat_opt {
        None => (None, 0, 0, 0),
        Some(cat) => (
            cat.i64("through"), cat.u64("pending_live").unwrap_or(0), cat.u64("pending_live_metered").unwrap_or(0),
            cat.get("buckets").and_then(Value::as_object).map_or(0, |bs| {
                bs.values().filter(|b| {
                    b.get("suggestion").is_some_and(Value::is_object)
                        || b.get("scopes").and_then(Value::as_object).is_some_and(|sc| sc.values().any(|s| s.get("suggestion").is_some_and(Value::is_object)))
                }).count()
            }),
        ),
    };
    Ok(HorizonStatus { enabled, auto, through, buckets_with_advice, pending_live, pending_live_metered })
}

#[derive(Deserialize)]
struct RawRecovery {
    units: Option<u64>, reviewed: Option<u64>, metered: Option<u64>,
    #[serde(default)] retried: u64, metered_retries: Option<u64>,
    mean_when_retried: Option<Value>, #[serde(default)] before_first_tokens: u64,
}

#[derive(Deserialize)]
struct RawPick {
    hold: Option<Value>, model: String, effort: String, tokens_per_accept: u64,
    starts: u64, task_starts: Option<u64>, passed: u64, estimated_pass: Value,
    linked_tasks: Option<u64>, #[serde(default)] unlinked_tasks: u64, #[serde(default)] excluded_tasks: u64,
    recovery: Option<RawRecovery>,
}

struct ValidatedPick {
    model: String, effort: String, starts: u64, task_starts: u64, linked_tasks: u64, unlinked_tasks: u64,
    passed: u64, excluded_tasks: u64, tokens_per_accept: u64, retried: u64, mean_when_retried: Option<u64>, before_first_tokens: u64,
}

fn validate_pick(val: &Value, bucket_starts: u64) -> Option<ValidatedPick> {
    let p: RawPick = serde_json::from_value(val.clone()).ok()?;
    if p.hold.is_some_and(|h| !h.is_null()) || p.tokens_per_accept == 0 { return None; }
    let (model, effort) = (normalize_model(&p.model), normalize_effort(&p.effort));
    if !valid_model(&model) || Effort::parse_str(&effort).is_none() { return None; }
    let task_starts = p.task_starts.unwrap_or(p.starts);
    if p.starts < MIN_STARTS || p.starts > task_starts || task_starts > bucket_starts || p.passed > p.starts || !meets_estimated_pass_floor(&p.estimated_pass) {
        return None;
    }
    let (retried, mean_when_retried, before_first_tokens) = match p.recovery {
        None => (0, None, 0),
        Some(r) => {
            if r.units.unwrap_or(p.starts) != p.starts || r.reviewed.unwrap_or(p.starts) != p.starts
                || r.metered.unwrap_or(p.starts) != p.starts || r.metered_retries.unwrap_or(r.retried) != r.retried || r.retried > p.starts
            { return None; }
            (r.retried, r.mean_when_retried.as_ref().and_then(parse_rounded_u64), r.before_first_tokens)
        }
    };
    Some(ValidatedPick {
        model, effort, starts: p.starts, task_starts,
        linked_tasks: p.linked_tasks.unwrap_or_else(|| task_starts.saturating_sub(p.starts)),
        unlinked_tasks: p.unlinked_tasks, passed: p.passed, excluded_tasks: p.excluded_tasks,
        tokens_per_accept: p.tokens_per_accept, retried, mean_when_retried, before_first_tokens,
    })
}

fn format_pick_advisory(heading: &str, p: &ValidatedPick) -> String {
    let mut s = format!(
        "{heading} · {} {} · {}/{} first passes after grouping · {}",
        p.model, p.effort, p.passed, p.starts, if p.starts >= 30 { "larger sample" } else { "small sample" }
    );
    if p.linked_tasks > 0 && p.linked_tasks <= p.task_starts { s.push_str(&format!(" · {} related tasks grouped", p.linked_tasks)); }
    if p.unlinked_tasks > 0 { s.push_str(&format!(" · {} without a parent or input key", p.unlinked_tasks)); }
    s.push_str(&format!(" · {} tokens per acceptance · {}/{} needed another attempt", p.tokens_per_accept, p.retried, p.starts));
    if let Some(m) = p.mean_when_retried.filter(|_| p.retried > 0) { s.push_str(&format!(" averaging {m} extra tokens")); }
    if p.before_first_tokens > 0 { s.push_str(&format!(" · {} tokens on earlier interruptions", p.before_first_tokens)); }
    if p.excluded_tasks > 0 { s.push_str(&format!(" · {} tasks excluded to keep objectives whole", p.excluded_tasks)); }
    s.push_str(". Your settings stay unchanged.");
    s
}

fn meets_estimated_pass_floor(val: &Value) -> bool {
    let text = match val { Value::String(s) => s.clone(), Value::Number(n) => n.to_string(), _ => return false };
    let (Ok(rat), Ok(floor)) = (Rational128::parse_decimal_str(&text), Rational128::new(7, 10)) else { return false; };
    rat >= floor && rat <= Rational128::from_int(1)
}

fn parse_rounded_u64(val: &Value) -> Option<u64> {
    if let Some(u) = val.as_u64() { return Some(u); }
    let text = match val { Value::Number(n) => n.to_string(), Value::String(s) => s.clone(), _ => return None };
    let (int_part, frac_part) = text.split_once('.').unwrap_or((&text, ""));
    let base = int_part.parse::<u64>().ok()?;
    Some(if frac_part.as_bytes().first().is_some_and(|&b| b >= b'5') { base.saturating_add(1) } else { base })
}

fn merge_existing_receipt(path: &Path, incoming: &Map<String, Value>) -> Result<Map<String, Value>> {
    let raw = String::from_utf8_lossy(&fs::read(path)?).into_owned();
    let Ok(Value::Object(mut existing)) = serde_json::from_str::<Value>(raw.strip_prefix('\u{feff}').unwrap_or(&raw)) else {
        return Ok(incoming.clone());
    };
    if let Some(scrubbed) = existing.opt_str("profile").filter(|s| s.starts_with("strict:"))
        .and_then(|p| normalize_profile(p).ok())
    {
        existing.insert("profile".into(), json!(scrubbed));
    }
    if is_unfinished(&existing) && !is_unfinished(incoming) {
        existing.remove("human_review");
        return Ok(merge_receipts(incoming.clone(), &existing));
    }
    Ok(merge_receipts(existing, incoming))
}

fn is_unfinished(r: &Map<String, Value>) -> bool {
    let res = r.opt_str("resolution");
    r.bool("interrupted") || res == Some("cancelled") || (res == Some("discarded") && r.get("human_review").is_none_or(Value::is_null))
}

fn merge_receipts(mut existing: Map<String, Value>, incoming: &Map<String, Value>) -> Map<String, Value> {
    for &key in IMMUTABLE_KEYS {
        if existing.contains_key(key) { continue; }
        if let Some(v) = incoming.get(key) { existing.insert(key.into(), v.clone()); }
    }
    let eff_tokens = match (existing.u64("tokens_measured"), incoming.u64("tokens_measured")) {
        (None, Some(t)) => { existing.insert("tokens_measured".into(), json!(t)); Some(t) }
        (Some(t), _) => Some(t),
        (None, None) => None,
    };
    if existing.get("fresh_tokens_measured").is_none_or(Value::is_null) {
        if let Some(f) = incoming.u64("fresh_tokens_measured").filter(|&f| eff_tokens.is_some_and(|tot| f <= tot)) {
            existing.insert("fresh_tokens_measured".into(), json!(f));
        }
    }
    if existing.opt_str("served_model").is_none_or(|s| s.is_empty() || s == "unknown") {
        if let Some(m) = incoming.opt_str("served_model").filter(|s| !s.is_empty() && *s != "unknown") {
            existing.insert("served_model".into(), json!(m));
        }
    }
    for &k in LATE_KEYS {
        if existing.get(k).is_none_or(Value::is_null) {
            if let Some(v) = incoming.get(k).filter(|v| !v.is_null()) { existing.insert(k.into(), v.clone()); }
        }
    }
    if existing.u64("usage_runs").unwrap_or(0) == 0 {
        if let Some(r) = incoming.u64("usage_runs").filter(|&n| n > 0) {
            existing.insert("usage_runs".into(), json!(r));
        }
    }
    existing
}

fn write_inbox_case(family: Family, mut fields: Map<String, Value>, question: &str, request_id: Option<&str>, horizon_dir: &Path) -> Result<PathBuf> {
    let suffix = match request_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(req) => Sha256Hex::hash_bytes(req.as_bytes()).to_hex()[..16].to_string(),
        None => random_hex(8)?,
    };
    let task = format!("{}-{suffix}", family.as_str());
    fields.insert("task".into(), json!(task));
    fields.insert("question".into(), json!(question));
    let file = horizon_dir.join("inbox").join(format!("{task}.json"));
    let _ = write_once(&file, &serde_json::to_vec(&Value::Object(fields))?)?;
    Ok(file)
}

fn resolve_bucket(inferred: TaskBucket, selection: Option<&SelectionOverride>) -> Result<TaskBucket> {
    match selection {
        None => Ok(inferred),
        Some(s) => Ok(TaskBucket {
            family: s.family, operation: s.operation,
            complexity: Score::new(s.complexity)?, difficulty: Score::new(s.difficulty)?, role: s.role, sources: s.sources,
        }),
    }
}

fn sanitize_advisory(raw: AdvisorySnapshot) -> Option<AdvisorySnapshot> {
    let clean = AdvisorySnapshot {
        policy: raw.policy.filter(|s| s.len() <= 64), through: raw.through.filter(|&t| t >= 0),
        model: raw.model.filter(|s| s.len() <= 64), effort: raw.effort.filter(|s| s.len() <= 32),
        hold_reason: raw.hold_reason.filter(|s| s.len() <= 80),
    };
    (clean != AdvisorySnapshot::default()).then_some(clean)
}

fn bucket_to_json(b: &TaskBucket) -> Value {
    json!({ "family": b.family.as_str(), "operation": b.operation.as_str(), "complexity": b.complexity.get(), "difficulty": b.difficulty.get(), "role": b.role.as_str(), "sources": b.sources.as_str() })
}
fn insert_bucket_fields(map: &mut Map<String, Value>, b: &TaskBucket) { if let Value::Object(m) = bucket_to_json(b) { map.extend(m); } }

fn operation_check_line(op: Operation) -> &'static str {
    match op {
        Operation::Diagnose => "Reproduce the failure and distinguish the cause from a similar symptom.",
        Operation::Validate => "Count false approvals and false rejections against a known reference.",
        Operation::Critique => "Check each finding against the evidence and record missed defects.",
        Operation::Test => "Use one passing example and one known boundary with explicit expected results.",
        Operation::Synthesize => "Trace each conclusion to its inputs and flag unresolved disagreement.",
        Operation::Transform => "Compare before and after, including the parts that must stay unchanged.",
        Operation::Generate => "Score the result against the brief and record any unmet requirement.",
    }
}

fn hold_message(reason: &str) -> Option<&'static str> {
    match reason {
        "incomplete cost or review" => Some("Cost or review data is incomplete."),
        "below quality floor" => Some("The first-pass estimate is below the quality threshold."),
        "sparse evidence" => Some("Too few comparable starts after grouping related tasks."),
        "unknown setting" => Some("The worker setting is missing."),
        "incomplete linked work" => Some("Related work is awaiting a scored result."),
        "partial objective" => Some("Related tasks span different settings or classes. No complete match."),
        "critical error requires review" => Some("A critical error needs review."),
        "reopened task requires review" => Some("Reopened work needs review."),
        "mixed profiles" => Some("The recorded worker profiles differ."),
        "unsupported setting" => Some("The recorded worker setting is unavailable."),
        "incomplete class labels" => Some("Class or profile labels are incomplete."),
        "manual decision" => Some("This class requires a manual decision."),
        _ => None,
    }
}

fn is_consequential_prompt(text: &str) -> bool { has_any_word(&text.to_ascii_lowercase(), CONSEQUENTIAL_WORDS) }
fn normalize_provider_label(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" => "claude", "codex" => "codex", "grok" => "grok", "antigravity" => "antigravity", _ => "unknown",
    }
}
fn clean_word(raw: Option<&str>) -> Option<String> { let s = raw?.trim(); (!s.is_empty() && s.len() <= 200).then(|| s.into()) }
fn clean_model(raw: Option<&str>) -> Option<String> { clean_word(raw).filter(|n| { let m = normalize_model(n); m == "unknown" || valid_model(&m) }) }
fn sanitize_card_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw.trim().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').take(64).collect();
    if cleaned.is_empty() { fallback.into() } else { cleaned }
}
fn bps_to_json_number(bps: i32) -> Option<Value> { serde_json::from_str::<Value>(&format_scaled_decimal(i64::from(bps), 2, true)).ok() }
fn now_rfc3339_fallback() -> String { crate::longhorizen_store::now_rfc3339().unwrap_or_else(|_| "1970-01-01T00:00:00Z".into()) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consequential_guard_and_bps_format() {
        assert!(is_consequential_prompt("Please deploy this service now"));
        assert!(!is_consequential_prompt("Update deployment documentation"));
        assert_eq!(bps_to_json_number(120).map(|v| v.to_string()), Some("1.2".to_string()));
        assert_eq!(bps_to_json_number(-5).map(|v| v.to_string()), Some("-0.05".to_string()));
        assert_eq!(bps_to_json_number(0).map(|v| v.to_string()), Some("0".to_string()));
    }

    type TestRes = std::result::Result<(), Box<dyn std::error::Error>>;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Result<Self> {
            let dir = std::env::temp_dir().join(format!("longhorizen-embed-{}", random_hex(8)?));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn outcome(task: &str, resolution: Resolution) -> TaskOutcomeInput {
        TaskOutcomeInput {
            task_id: task.to_string(), parent_id: None, repo_path: PathBuf::from("/work/site"),
            provider: "claude".to_string(), requested_model: Some("claude-opus-5-6".to_string()),
            served_model: None, requested_effort: Some("high".to_string()), worktree_path: None,
            session_id: None, config_dir: None, usage_source_path: None,
            prompt: format!("Fix the sign-in form, part {task}"), attachment: None,
            active_seconds: Some(60), elapsed_seconds: Some(90), quota_delta_bps: None,
            turns_count: Some(2), checks_status: None, interrupted: false, resolution,
            human_review: None, created_at: Some("2026-12-24T10:00:00Z".to_string()),
            resolved_at: Some("2026-12-24T11:00:00Z".to_string()), profile: None, source: None, db_path: None,
        }
    }

    fn recorded(dir: &Path) -> Result<usize> {
        Ok(HubDb::open(&dir.join("research.sqlite3"))?.all_live_history()?.len())
    }

    #[test]
    fn a_first_task_that_was_not_finished_is_captured_without_an_error() -> TestRes {
        for (resolution, interrupted) in [(Resolution::Discarded, false), (Resolution::Cancelled, false), (Resolution::Finished, true)] {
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
            ("cut short", &whole[..whole.len() / 2]), ("empty", &b""[..]),
            ("not text", &b"\xFF\xFE\x00"[..]), ("a list", &b"[]"[..]), ("byte order mark", &with_mark),
        ] {
            let dir = TempDir::new()?;
            let name = card_code(SOURCE, Path::new("/work/site"), "1");
            let path = dir.0.join("outcomes").join(format!("{name}.json"));
            fs::create_dir_all(dir.0.join("outcomes"))?;
            fs::write(&path, bytes)?;
            let summary = emit_and_ingest(outcome("1", Resolution::Finished), &dir.0).map_err(|e| format!("{what}: {e:#}"))?;
            assert_eq!(summary.receipt_path, path);
            assert!(recorded(&dir.0)? > 0, "{what}");
        }
        Ok(())
    }

    #[test]
    fn attachment_recomputes_digest_and_override() {
        let prompt = format!("Check schema validation{HORIZON_PREFIX}Provisional plan{HORIZON_SUFFIX}");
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
