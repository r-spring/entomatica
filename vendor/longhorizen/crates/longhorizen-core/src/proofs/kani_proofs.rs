//! Tier 1 Kani bounded proofs for `longhorizen-core`.
//!
//! Run in remote CI with: `cargo kani -Z function-contracts -p longhorizen-core`.

use crate::longhorizen_core::analytics::{RecommendQuery, laplace_meets_floor, recommend};
use crate::longhorizen_core::checks::{check_hours, check_remaining};
use crate::longhorizen_core::classify::{HORIZON_PREFIX, HORIZON_SUFFIX, classify_prompt};
use crate::longhorizen_core::governance::{GovernanceAttempt, PilotBudget, pilot_budget_reserve, review_hold};
use crate::longhorizen_core::grouping::linked_units;
use crate::longhorizen_core::ledger::Attempt;
use crate::longhorizen_core::normalize::normalize_setting;
use crate::longhorizen_core::outcome::{OutcomeDisposition, RawLabels, RawOutcomeReceipt, prepare_card_outcome};
use crate::longhorizen_core::tokens::parse_codex_jsonl;
use crate::longhorizen_core::types::{
    AttemptState, Cohort, EventSeq, Family, Operation, OutcomeSource, Resolution, Risk, Role,
    Sources, Stage, TokenUsage, Tokens, Verdict,
};

#[kani::proof]
fn proof_normalize_setting_idempotent() {
    let model_idx: u8 = kani::any();
    kani::assume(model_idx < 8);
    let model: &str = match model_idx {
        0 => "gemini-helium-xhigh",
        1 => "gemini neon",
        2 => "gemini-4-neon-xhigh",
        3 => "GPT-6.3-ASTRA-HIGH",
        4 => "claude-opus-5-6",
        5 => "unknown",
        6 => "",
        _ => "   ",
    };
    let effort_idx: u8 = kani::any();
    kani::assume(effort_idx < 5);
    let effort: &str = match effort_idx {
        0 => "unknown",
        1 => "low",
        2 => "HIGH",
        3 => "xhigh",
        _ => "",
    };
    let (m1, e1) = normalize_setting(model, effort);
    let (m2, e2) = normalize_setting(&m1, &e1);
    assert!(m1 == m2 && e1 == e2);
}

#[kani::proof]
fn proof_classify_bounds_and_determinism() {
    let idx: u8 = kani::any();
    kani::assume(idx < 7);
    let base: &str = match idx {
        0 => "Validate a single schema record",
        1 => "Bring up our approach materials for the municipal review",
        2 => "Boil the ocean full 1.0 hardening using subagents",
        3 => "check my emails, all of them for action items",
        4 => "Of 54 records, 4 are missing. How many are present?",
        5 => "1. Audit repo\n2. Migrate files\n3. Run test suite",
        _ => "",
    };
    let wrap: bool = kani::any();
    let prompt = if wrap {
        format!("{base}{HORIZON_PREFIX}Provisional plan{HORIZON_SUFFIX}")
    } else {
        base.to_string()
    };
    let r1 = classify_prompt(&prompt);
    let r2 = classify_prompt(&prompt);
    assert!(r1 == r2);
    assert!((1..=5).contains(&r1.bucket.complexity.get()));
    assert!((1..=5).contains(&r1.bucket.difficulty.get()));
    assert!(r1.bucket.role != Role::Unknown);
    assert!(r1.bucket.sources != Sources::Unknown);
    if wrap && !base.is_empty() {
        assert!(r1.input_digest == classify_prompt(base).input_digest);
    }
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
    assert!(parsed.usage.is_none() && parsed.model.is_none());
}

fn make_attempt(seq: i64, task: &str, objective: Option<&str>, input_digest: Option<&str>) -> Option<Attempt> {
    Some(Attempt {
        attempt: EventSeq::new(seq).ok()?,
        task: task.to_string(),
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
        objective: objective.map(str::to_owned),
        input_digest: input_digest.map(str::to_owned),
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
    })
}

#[kani::proof]
fn proof_recommend_quality_and_sample_floors() {
    let passed: u64 = kani::any();
    let starts: u64 = kani::any();
    kani::assume(passed <= starts && starts <= 100);
    let meets = laplace_meets_floor(passed, starts);
    if meets {
        assert!((u128::from(passed) + 1) * 100 >= 70 * (u128::from(starts) + 2));
    } else {
        assert!((u128::from(passed) + 1) * 100 < 70 * (u128::from(starts) + 2));
    }
    let Some(a1) = make_attempt(1, "t1", None, None) else { return; };
    let Some(a2) = make_attempt(2, "t2", None, None) else { return; };
    let Some(a3) = make_attempt(3, "t3", None, None) else { return; };
    let Some(a4) = make_attempt(4, "t4", None, None) else { return; };
    let Some(a5) = make_attempt(5, "t5", None, None) else { return; };
    let sample = vec![vec![a1], vec![a2], vec![a3], vec![a4], vec![a5]];
    let high_risk: bool = kani::any();
    let q = RecommendQuery {
        risk: high_risk.then_some("high"),
        ..Default::default()
    };
    let rec = recommend(&sample, &[0, 1, 2, 3, 4], &q, 1_700_000_010);
    if high_risk {
        assert!(rec.recommendation.is_none());
        assert!(rec.reason == "manual decision");
    } else {
        assert!(rec.recommendation.is_some());
    }
}

#[kani::proof]
fn proof_linked_units_partition() {
    let obj_sel = || -> Option<&'static str> {
        let v: u8 = kani::any();
        kani::assume(v < 4);
        match v {
            0 => None,
            1 => Some("o0"),
            2 => Some("o1"),
            _ => Some("o2"),
        }
    };
    let dig_sel = || -> Option<&'static str> {
        let v: u8 = kani::any();
        kani::assume(v < 3);
        match v {
            0 => None,
            1 => Some("d0"),
            _ => Some("d1"),
        }
    };
    let objs = [obj_sel(), obj_sel(), obj_sel(), obj_sel()];
    let digs = [dig_sel(), dig_sel(), dig_sel(), dig_sel()];
    let Some(a0) = make_attempt(1, "t0", objs[0], digs[0]) else { return; };
    let Some(a1) = make_attempt(2, "t1", objs[1], digs[1]) else { return; };
    let Some(a2) = make_attempt(3, "t2", objs[2], digs[2]) else { return; };
    let Some(a3) = make_attempt(4, "t3", objs[3], digs[3]) else { return; };
    let groups = vec![vec![a0], vec![a1], vec![a2], vec![a3]];
    let units = linked_units(&groups);
    let mut seen = [0u8; 4];
    let mut unit_of = [usize::MAX; 4];
    for (uid, u) in units.iter().enumerate() {
        assert!(!u.is_empty());
        for &idx in u {
            assert!(idx < 4);
            seen[idx] = seen[idx].saturating_add(1);
            unit_of[idx] = uid;
        }
    }
    let mut i = 0usize;
    while i < 4 {
        assert!(seen[i] == 1);
        let mut j = i + 1;
        while j < 4 {
            let same_obj = objs[i].is_some() && objs[i] == objs[j];
            let same_dig = digs[i].is_some() && digs[i] == digs[j];
            if same_obj || same_dig {
                assert!(unit_of[i] == unit_of[j]);
            }
            j += 1;
        }
        i += 1;
    }
}

#[kani::proof]
fn proof_outcome_privacy_and_validation() {
    let bad_card_id: bool = kani::any();
    let fresh_gt_total: bool = kani::any();
    let is_strict_profile: bool = kani::any();
    let is_unfinished: bool = kani::any();
    let tokens: u64 = kani::any();
    kani::assume(tokens < u64::MAX);
    let fresh = if fresh_gt_total { tokens + 1 } else { tokens / 2 };
    let card_id = if bad_card_id { "../escape" } else { "card01" };
    let profile = if is_strict_profile { "strict:/private/path" } else { "provider-defaults" };
    let raw = RawOutcomeReceipt {
        version: 1,
        source: OutcomeSource::Entomatica,
        card_id: card_id.to_string(),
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
        profile: profile.to_string(),
        resolution: if is_unfinished { Resolution::Cancelled } else { Resolution::Finished },
        independent_review_required: true,
        human_review: None,
        interrupted: false,
        tokens_measured: Some(tokens),
        fresh_tokens_measured: Some(fresh),
        quota_delta_bps: None,
        resolved_at: "2026-12-23T00:00:00Z".to_string(),
        active_ms: Some(1000),
        elapsed_ms: Some(1000),
    };
    let res = prepare_card_outcome(&raw, card_id);
    if bad_card_id {
        assert!(res.is_err());
    } else if is_unfinished {
        assert!(matches!(res, Ok(OutcomeDisposition::Unfinished)));
    } else if fresh_gt_total {
        assert!(res.is_err());
    } else {
        assert!(matches!(res, Ok(OutcomeDisposition::Ingest(_))));
        if let Ok(OutcomeDisposition::Ingest(prep)) = res {
            if is_strict_profile {
                assert!(prep.profile.starts_with("strict-"));
                assert!(!prep.profile.contains("/private"));
            }
            assert!(prep.usage.is_none_or(|u| u.fresh.map_or(0, Tokens::get) <= u.total.get()));
        }
    }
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
    let valid = (0..1440).contains(&minute)
        && (-1439..1440).contains(&offset)
        && (0..1440).contains(&start)
        && (0..=1440).contains(&end)
        && start != end;
    let res = check_hours(minute, offset, start, end);
    if !valid {
        assert!(res.is_err());
    } else if let Ok(inside) = res {
        let loc = (minute + offset).rem_euclid(1440);
        let expected = if start < end { loc >= start && loc < end } else { loc >= start || loc < end };
        assert!(inside == expected);
        if start == 0 && end == 1440 {
            assert!(inside);
        }
    }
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
