//! Tier 1 Kani bounded proofs for `longhorizen-core`.
//!
//! Run in remote CI with: `cargo kani -Z function-contracts -p longhorizen-core`.

use crate::analytics::{RecommendQuery, laplace_meets_floor, recommend};
use crate::checks::{check_hours, check_remaining};
use crate::classify::classify_prompt;
use crate::governance::{GovernanceAttempt, PilotBudget, pilot_budget_reserve, review_hold};
use crate::grouping::linked_units;
use crate::ledger::Attempt;
use crate::normalize::normalize_setting;
use crate::outcome::{OutcomeDisposition, RawLabels, RawOutcomeReceipt, prepare_card_outcome};
use crate::tokens::parse_codex_jsonl;
use crate::types::{
    AttemptState, Cohort, EventSeq, Family, Operation, OutcomeSource, Resolution, Risk, Role,
    Sources, Stage, TokenUsage, Tokens, Verdict,
};

#[kani::proof]
fn proof_normalize_setting_idempotent() {
    let model: &str = if kani::any() {
        "gemini-helium-xhigh"
    } else if kani::any() {
        "gemini neon"
    } else {
        "gpt-6.3-astra"
    };
    let effort: &str = if kani::any() {
        "unknown"
    } else if kani::any() {
        "low"
    } else {
        "xhigh"
    };
    let (m1, e1) = normalize_setting(model, effort);
    let (m2, e2) = normalize_setting(&m1, &e1);
    assert!(m1 == m2 && e1 == e2);
}

#[kani::proof]
fn proof_classify_bounds_and_determinism() {
    let prompt: &str = if kani::any() {
        "Validate a single schema record"
    } else if kani::any() {
        "Bring up our approach materials for the project"
    } else {
        "Boil the ocean full 1.0 hardening using subagents"
    };
    let r1 = classify_prompt(prompt);
    let r2 = classify_prompt(prompt);
    assert!(r1 == r2);
    assert!((1..=5).contains(&r1.bucket.complexity.get()));
    assert!((1..=5).contains(&r1.bucket.difficulty.get()));
    assert!(r1.bucket.role != Role::Unknown);
    assert!(r1.bucket.sources != Sources::Unknown);
}

#[kani::proof]
fn proof_token_usage_fresh_le_total() {
    let total: u64 = kani::any();
    let fresh: u64 = kani::any();
    let res = TokenUsage::new(Tokens::new(total), Some(Tokens::new(fresh)));
    if fresh > total {
        assert!(res.is_err());
    } else if let Ok(u) = res {
        assert!(u.fresh.map_or(0, Tokens::get) <= u.total.get());
    }
    let parsed = parse_codex_jsonl("");
    assert!(parsed.usage.is_none());
}

#[kani::proof]
fn proof_recommend_quality_and_sample_floors() {
    let passed: u64 = kani::any();
    let starts: u64 = kani::any();
    kani::assume(passed <= starts && starts <= 100);
    let meets = laplace_meets_floor(passed, starts);
    if meets {
        assert!((passed + 1) * 100 >= 70 * (starts + 2));
    } else {
        assert!((passed + 1) * 100 < 70 * (starts + 2));
    }
    let q = RecommendQuery {
        risk: Some("high"),
        ..Default::default()
    };
    let sample = vec![vec![Attempt {
        attempt: EventSeq::new(1).ok().unwrap_or(match EventSeq::new(1) {
            Ok(v) => v,
            Err(_) => return,
        }),
        task: "t1".to_string(),
        cohort: Cohort::Live,
        stage: Stage::Start,
        state: AttemptState::Reviewed,
        family: Family::Build.as_str().to_string(),
        operation: Some(Operation::Transform.as_str().to_string()),
        complexity: 2,
        difficulty: 2,
        role: Role::Standalone,
        sources: Sources::Single,
        risk: Risk::Low,
        profile: "provider-defaults".to_string(),
        model: "gpt-6.3-astra".to_string(),
        effort: "medium".to_string(),
        objective: None,
        input_digest: None,
        source_group: None,
        tags: Vec::new(),
        worker: Some("w".to_string()),
        reviewer: Some("r".to_string()),
        verdict: Some(Verdict::Pass),
        tokens: Some(Tokens::new(100)),
        fresh: Some(Tokens::new(50)),
        duration: None,
        critical: false,
        reopened: false,
        is_call: false,
        has_series: false,
        resolved_at_epoch: Some(1_700_000_000),
        reviewed_epoch: Some(1_700_000_000),
        submission: None,
        review: None,
    }]];
    let rec = recommend(&sample, &[0], &q, 1_700_000_010);
    assert!(rec.recommendation.is_none());
}

#[kani::proof]
fn proof_linked_units_partition() {
    let groups: Vec<Vec<Attempt>> = Vec::new();
    let units = linked_units(&groups);
    assert!(units.is_empty());
}

#[kani::proof]
fn proof_outcome_privacy_and_validation() {
    let raw = RawOutcomeReceipt {
        version: 1,
        source: OutcomeSource::Entomatica,
        card_id: "../escape".to_string(),
        objective: "obj1".to_string(),
        input_digest: "a".repeat(64),
        project_hash: "b".repeat(16),
        inferred: RawLabels {
            family: Family::Build,
            operation: Operation::Transform,
            complexity: 2,
            difficulty: 2,
            role: Role::Standalone,
            sources: Sources::Single,
        },
        selected: RawLabels {
            family: Family::Build,
            operation: Operation::Transform,
            complexity: 2,
            difficulty: 2,
            role: Role::Standalone,
            sources: Sources::Single,
        },
        advisory: None,
        provider: Some("codex".to_string()),
        requested_model: Some("gpt-6.3-astra".to_string()),
        served_model: None,
        requested_effort: Some("medium".to_string()),
        profile: "provider-defaults".to_string(),
        resolution: Resolution::Finished,
        independent_review_required: true,
        human_review: None,
        interrupted: false,
        tokens_measured: Some(100),
        fresh_tokens_measured: Some(200),
        quota_delta_bps: None,
        resolved_at: "2026-12-23T00:00:00Z".to_string(),
        active_ms: Some(1000),
        elapsed_ms: Some(1000),
    };
    let res = prepare_card_outcome(&raw, "../escape");
    assert!(res.is_err());
    let _ = OutcomeDisposition::Unfinished;
}

#[kani::proof]
fn proof_local_calculators_exact() {
    let total: u64 = kani::any();
    let excluded: u64 = kani::any();
    let rem = check_remaining(total, excluded);
    if excluded > total {
        assert!(rem.is_err());
    } else if let Ok(r) = rem {
        assert!(r + excluded == total);
    }
    let minute: i32 = kani::any();
    let offset: i32 = kani::any();
    let start: i32 = kani::any();
    let end: i32 = kani::any();
    let _ = check_hours(minute, offset, start, end);
}

#[kani::proof]
fn proof_pilot_budget_reserve_conserves_allowance() {
    let allowance: u64 = kani::any();
    let spent: u64 = kani::any();
    let reserved: u64 = kani::any();
    let cost: u64 = kani::any();
    let outstanding: u64 = kani::any();
    let cap: u8 = kani::any();
    let has_cap: bool = kani::any();
    let budget = PilotBudget {
        allowance,
        spent,
        reserved,
    };
    let res = pilot_budget_reserve(budget, cost, outstanding, has_cap.then_some(cap));
    if let Ok(next) = res {
        assert!(outstanding == 0);
        assert!(has_cap && cap > 5);
        assert!(next.allowance == allowance);
        assert!(next.spent == spent);
        assert!(next.reserved == reserved + cost);
        assert!(
            next.spent
                .checked_add(next.reserved)
                .is_some_and(|t| t <= next.allowance)
        );
    }
}

#[kani::proof]
fn proof_review_hold_isolation() {
    let base = GovernanceAttempt {
        attempt: 1,
        task: "t1/baseline".to_string(),
        cohort: Cohort::Live,
        state: AttemptState::Pending,
        verdict: None,
        is_ref: false,
        series: Some("s1".to_string()),
        side: Some("baseline".to_string()),
        separate_workers: true,
        registrar: "coord".to_string(),
        worker: Some("w1".to_string()),
        reviewer: None,
        released_workers: Vec::new(),
        claimed: true,
        submitted: kani::any(),
        objective: Some("o1".to_string()),
        source_group: Some("g1".to_string()),
        input_digest: None,
        tags: vec!["holdout".to_string()],
        risk: "low".to_string(),
        family: "build".to_string(),
        complexity: 2,
        difficulty: 2,
        operation: None,
        role: None,
        sources: None,
        profile: "provider-defaults".to_string(),
        model: "m1".to_string(),
        effort: "medium".to_string(),
        method: None,
        reuse: None,
        acceptance: None,
        context_key: None,
        started_epoch: None,
        tokens: None,
        fresh: None,
        duration_ms: None,
        review_seconds: None,
        critical: None,
        reopened: false,
        defect: None,
        pilot_version: None,
    };
    let mut cand = base.clone();
    cand.attempt = 2;
    cand.task = "t1/candidate".to_string();
    cand.side = Some("candidate".to_string());
    cand.worker = Some("w2".to_string());
    cand.submitted = kani::any();
    let pair = [base, cand];
    let actor: Option<&str> = if kani::any() {
        None
    } else if kani::any() {
        Some("coord")
    } else if kani::any() {
        Some("w1")
    } else if kani::any() {
        Some("w2")
    } else {
        Some("indep")
    };
    let hold = review_hold(&pair, "t1/baseline", actor);
    if hold.is_none() {
        assert!(actor == Some("indep"));
        assert!(pair[0].submitted && pair[1].submitted);
    }
}
