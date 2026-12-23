//! Integration and parity tests for `longhorizen-core` (zero floats, zero unwrap/expect/panic).

use std::collections::{BTreeMap, BTreeSet};

use longhorizen_core::analytics::{
    RecommendQuery, catalog_snapshot, laplace_fixed3, laplace_meets_floor, recommend,
};
use longhorizen_core::canonical_json::canonical_py_json;
use longhorizen_core::checks::{
    MotionRule, check_balances, check_hours, check_intervals, check_position, check_remaining,
};
use longhorizen_core::classify::classify_prompt;
use longhorizen_core::grouping::{linked_units, separate};
use longhorizen_core::ledger::{EventRecord, pending_live, project_attempts};
use longhorizen_core::normalize::{normalize_family, normalize_setting, valid_model};
use longhorizen_core::outcome::{
    OutcomeDisposition, RawHumanReview, RawLabels, RawOutcomeReceipt, compute_late_patch,
    prepare_card_outcome,
};
use longhorizen_core::tokens::{
    parse_antigravity_jsonl, parse_claude_jsonl, parse_codex_jsonl, parse_grok_usage_json,
};
use longhorizen_core::types::{
    EventSeq, Family, Operation, OutcomeSource, Rational128, Resolution, Role, Sources, Tokens,
    Verdict,
};
use serde_json::json;

type TestRes = Result<(), Box<dyn std::error::Error>>;

#[test]
fn canonical_json_matches_python_format() -> TestRes {
    let val = json!({
        "z": [1, true, null, "caf\u{00e9}\n\t\"\\"],
        "a": {"d": 2, "b": 1}
    });
    let encoded = canonical_py_json(&val)?;
    assert_eq!(
        encoded,
        r#"{"a": {"b": 1, "d": 2}, "z": [1, true, null, "caf\u00e9\n\t\"\\"]}"#
    );
    Ok(())
}

#[test]
fn normalize_family_aliases_and_settings() -> TestRes {
    assert_eq!(normalize_family("coding")?, Family::Build);
    assert_eq!(normalize_family("audit")?, Family::Validation);
    assert_eq!(normalize_family("game-feature")?, Family::Mesh);
    assert_eq!(normalize_family("writing")?, Family::Design);
    assert_eq!(normalize_family("osint-research")?, Family::Research);
    assert_eq!(normalize_family("connectivity")?, Family::General);
    assert!(normalize_family("nonsense-fam").is_err());

    assert_eq!(
        normalize_setting("gemini-helium-xhigh", "unknown"),
        ("gemini-helium".to_string(), "xhigh".to_string())
    );
    assert_eq!(
        normalize_setting("gemini neon", "high"),
        ("gemini-4-neon".to_string(), "high".to_string())
    );
    assert_eq!(
        normalize_setting("gemini-4-neon-xhigh", "low"),
        ("gemini-4-neon-xhigh".to_string(), "low".to_string())
    );
    assert!(valid_model("gpt-6.3-astra"));
    assert!(!valid_model("unknown"));
    assert!(!valid_model("bad model with spaces"));
    Ok(())
}

#[test]
fn classifier_regressions_and_zero_leakage() {
    let approach = classify_prompt(
        "Okay, bring up our materials that we ended up deciding on as our approach for the District of North Vancouver.",
    );
    assert_ne!(approach.bucket.family, Family::Texture);
    assert_eq!(approach.bucket.family, Family::Research);

    let emails = classify_prompt(
        "check my emails, all of them for action items i need to take care of with regards to the sauna business",
    );
    assert_eq!(emails.bucket.family, Family::Research);
    assert_eq!(emails.bucket.operation, Operation::Synthesize);
    assert_eq!(emails.bucket.sources, Sources::Join);

    let audit = classify_prompt(
        "Audit GitHub files, worktrees, and branches across repositories and push latest changes",
    );
    assert_eq!(audit.bucket.complexity.get(), 3);
    assert_eq!(audit.bucket.sources, Sources::Join);

    let ocean =
        classify_prompt("Boil the ocean, full 1.0 hardening on Google Cloud using subagents");
    assert_eq!(ocean.bucket.complexity.get(), 5);
    assert_eq!(ocean.bucket.difficulty.get(), 5);
    assert_eq!(ocean.bucket.role, Role::Coordinator);

    let val = classify_prompt("Validate a single schema record");
    assert_eq!(val.bucket.family, Family::Validation);
    assert_eq!(val.bucket.operation, Operation::Validate);
    assert_eq!(val.bucket.complexity.get(), 2);
    assert_eq!(val.bucket.difficulty.get(), 2);
    assert_eq!(val.bucket.role, Role::Standalone);
    assert_eq!(val.bucket.sources, Sources::Single);

    // Stripping attached Long Horizon plan block preserves original digest.
    let base = classify_prompt("Validate a single schema record");
    let attached = classify_prompt(
        "Validate a single schema record\n\n[Long Horizon v1]\nProvisional class\n[/Long Horizon]",
    );
    assert_eq!(base.input_digest, attached.input_digest);
}

#[test]
fn all_four_provider_token_parsers() {
    let claude = [
        json!({"message": {"id": "m1", "model": "claude-fable-5-2", "usage": {"input_tokens": 10, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 500, "output_tokens": 20}}}).to_string(),
        json!({"message": {"id": "m1", "model": "claude-fable-5-2", "usage": {"input_tokens": 10, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 500, "output_tokens": 50}}}).to_string(),
        json!({"message": {"id": "m2", "model": "claude-fable-5-2", "usage": {"input_tokens": 5, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 600, "output_tokens": 40}}}).to_string(),
    ].join("\n");
    let cu = parse_claude_jsonl(&claude);
    assert_eq!(cu.model.as_deref(), Some("claude-fable-5-2"));
    assert_eq!(
        cu.usage.map(|u| (u.total.get(), u.fresh.map(Tokens::get))),
        Some((1305, Some(205)))
    );

    let codex = [
        json!({"type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": {"input_tokens": 1000, "cached_input_tokens": 800, "output_tokens": 100, "total_tokens": 1100}}}}).to_string(),
        json!({"type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": {"input_tokens": 2000, "cached_input_tokens": 1500, "output_tokens": 250, "total_tokens": 2250}}}}).to_string(),
    ].join("\n");
    let xu = parse_codex_jsonl(&codex);
    assert_eq!(
        xu.usage.map(|u| (u.total.get(), u.fresh.map(Tokens::get))),
        Some((2250, Some(750)))
    );

    let agy = [
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "model": "gemini-helium-xhigh", "input_tokens": 30000, "cache_read_tokens": 0, "output_tokens": 500}).to_string(),
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "model": "gemini-helium-xhigh", "input_tokens": 30000, "cache_read_tokens": 0, "output_tokens": 600}).to_string(),
        json!({"step_index": 5, "type": "PLANNER_RESPONSE", "model": "gemini-helium-xhigh", "input_tokens": 10000, "cache_read_tokens": 30000, "output_tokens": 250}).to_string(),
    ].join("\n");
    let au = parse_antigravity_jsonl(&agy);
    assert_eq!(au.model.as_deref(), Some("gemini-helium-xhigh"));
    assert_eq!(
        au.usage.map(|u| (u.total.get(), u.fresh.map(Tokens::get))),
        Some((70850, Some(40850)))
    );

    let grok = json!({
        "sessionId": "s1",
        "session": {"inputTokens": 6_000_000, "outputTokens": 20_000, "cachedReadTokens": 5_500_000, "totalTokens": 6_020_000, "primaryModelId": "grok-4.7-build-fast"}
    }).to_string();
    let gu = parse_grok_usage_json(&grok);
    assert_eq!(gu.model.as_deref(), Some("grok-4.7-build-fast"));
    assert_eq!(
        gu.usage.map(|u| (u.total.get(), u.fresh.map(Tokens::get))),
        Some((6_020_000, Some(520_000)))
    );
}

#[test]
fn shadow3_quality_floor_grouping_and_catalog_isolation() -> TestRes {
    assert!(laplace_meets_floor(4, 5));
    assert!(!laplace_meets_floor(3, 5));
    assert_eq!(laplace_fixed3(4, 5).to_decimal_string(), "0.714");
    assert_eq!(laplace_fixed3(3, 5).to_decimal_string(), "0.571");

    let now_iso = "2026-12-23T12:00:00Z";
    let now_secs = 1_798_027_200_i64;
    let mut events = Vec::new();
    let mut seq = 1i64;
    for i in 0..5 {
        let s_seq = seq;
        seq += 1;
        events.push(EventRecord {
            seq: EventSeq::new(s_seq)?,
            project: "longhorizen".to_string(),
            task: format!("mod-{i}"),
            kind: "start".to_string(),
            actor: "w".to_string(),
            received_iso: now_iso.to_string(),
            request: format!("ms-{i}"),
            data: json!({
                "family": "build", "operation": "transform", "complexity": 2, "difficulty": 2,
                "role": "standalone", "sources": "single", "profile": "provider-defaults",
                "model": "gpt-6.3-astra", "effort": "persistent", "resolved_at": now_iso,
                "tags": ["entomatical"]
            }),
        });
        let sub_seq = seq;
        seq += 1;
        events.push(EventRecord {
            seq: EventSeq::new(sub_seq)?,
            project: "longhorizen".to_string(),
            task: format!("mod-{i}"),
            kind: "submit".to_string(),
            actor: "w".to_string(),
            received_iso: now_iso.to_string(),
            request: format!("ma-{i}"),
            data: json!({"ref": s_seq, "result": "ok", "tokens": 20000, "seconds": 30}),
        });
        let rev_seq = seq;
        seq += 1;
        events.push(EventRecord {
            seq: EventSeq::new(rev_seq)?,
            project: "longhorizen".to_string(),
            task: format!("mod-{i}"),
            kind: "review".to_string(),
            actor: "human/operator".to_string(),
            received_iso: now_iso.to_string(),
            request: format!("mr-{i}"),
            data: json!({"ref": sub_seq, "verdict": "pass", "evidence": "ok"}),
        });
    }
    // Add a conflicting recent offline import that must NOT poison provider-defaults scope.
    events.push(EventRecord {
        seq: EventSeq::new(seq)?,
        project: "longhorizen".to_string(),
        task: "legacy-off".to_string(),
        kind: "import".to_string(),
        actor: "ledger".to_string(),
        received_iso: now_iso.to_string(),
        request: "m/off".to_string(),
        data: json!({
            "cohort": "production", "family": "build", "operation": "transform",
            "complexity": 2, "difficulty": 2, "role": "standalone", "sources": "single",
            "profile": "offline", "model": "gpt-6-luna", "effort": "low",
            "verdict": "pass", "tokens": 100, "seconds": 1, "reviewed": now_iso
        }),
    });

    let snap = catalog_snapshot(&events, now_secs)?;
    let bucket = snap
        .buckets
        .get("build/2/2")
        .ok_or("missing build/2/2 bucket")?;
    let scope = bucket
        .scopes
        .get("transform/standalone/single")
        .ok_or("missing transform/standalone/single scope")?;
    let pick = scope.suggestion.as_ref().ok_or("expected recommendation")?;
    assert_eq!(pick.model, "gpt-6.3-astra");
    assert_eq!(pick.effort, "persistent");
    assert_eq!(pick.starts, 5);
    assert_eq!(pick.tokens_per_accept, Some(20_000));

    // Verify pending_live and grouping separation helpers.
    let atts = project_attempts(&events)?;
    assert!(pending_live(&atts).is_empty());
    let groups: Vec<_> = atts.into_iter().map(|a| vec![a]).collect();
    let units = linked_units(&groups);
    assert_eq!(units.len(), 6);
    let kept = separate(
        &groups,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
    );
    assert_eq!(kept.len(), 6);
    let hi = recommend(
        &groups,
        &[0, 1, 2, 3, 4],
        &RecommendQuery {
            risk: Some("high"),
            ..Default::default()
        },
        now_secs,
    );
    assert!(hi.recommendation.is_none());
    assert_eq!(hi.reason, "manual decision");
    Ok(())
}

#[test]
fn outcome_validation_discard_miss_and_late_patch() -> TestRes {
    let mut raw = RawOutcomeReceipt {
        version: 1,
        source: OutcomeSource::Entomatica,
        card_id: "card01".to_string(),
        objective: "card01".to_string(),
        input_digest: "a".repeat(64),
        project_hash: "b".repeat(16),
        inferred: RawLabels {
            family: Family::Design,
            operation: Operation::Critique,
            complexity: 2,
            difficulty: 4,
            role: Role::Unknown,
            sources: Sources::Unknown,
        },
        selected: RawLabels {
            family: Family::Design,
            operation: Operation::Critique,
            complexity: 2,
            difficulty: 4,
            role: Role::Unknown,
            sources: Sources::Unknown,
        },
        advisory: None,
        provider: Some("antigravity".to_string()),
        requested_model: Some("gemini-helium-xhigh".to_string()),
        served_model: None,
        requested_effort: None,
        profile: "provider-defaults".to_string(),
        resolution: Resolution::Discarded,
        independent_review_required: true,
        human_review: None,
        interrupted: false,
        tokens_measured: None,
        fresh_tokens_measured: None,
        quota_delta_bps: None,
        resolved_at: "2026-12-23T12:00:00Z".to_string(),
        active_ms: Some(42_500),
        elapsed_ms: Some(90_000),
    };

    // Plain discard stays unfinished.
    assert_eq!(
        prepare_card_outcome(&raw, "card01")?,
        OutcomeDisposition::Unfinished
    );

    // Discard · Miss is ingested as a real fail with normalized labels/setting.
    raw.human_review = Some(RawHumanReview {
        verdict: "fail".to_string(),
        reviewer: Some("human/operator".to_string()),
        evidence: "Marked miss on Discard".to_string(),
    });
    raw.tokens_measured = Some(5_000);
    raw.fresh_tokens_measured = Some(1_200);

    let OutcomeDisposition::Ingest(prep) = prepare_card_outcome(&raw, "card01")? else {
        return Err("expected Ingest for Discard · Miss".into());
    };
    assert_eq!(prep.source, OutcomeSource::Entomatica);
    assert_eq!(prep.role, Role::Standalone);
    assert_eq!(prep.sources, Sources::Single);
    assert_eq!(prep.model, "gemini-helium");
    assert_eq!(prep.effort, "xhigh");
    assert_eq!(prep.duration.map(|d| d.get()), Some(42_500));

    // Late patch fills missing tokens/fresh on matching input_digest.
    let events = vec![EventRecord {
        seq: EventSeq::new(1)?,
        project: "longhorizen".to_string(),
        task: prep.task_key.clone(),
        kind: "start".to_string(),
        actor: "card/card01".to_string(),
        received_iso: "2026-12-23T12:00:00Z".to_string(),
        request: "s1".to_string(),
        data: json!({
            "family": "design", "operation": "critique", "complexity": 2, "difficulty": 4,
            "role": "standalone", "sources": "single", "profile": "provider-defaults",
            "model": "unknown", "effort": "unknown", "input_digest": "a".repeat(64)
        }),
    }];
    let att = project_attempts(&events)?;
    let patch = compute_late_patch(&att[0], &prep).ok_or("expected late patch")?;
    assert_eq!(patch.tokens.map(Tokens::get), Some(5_000));
    assert_eq!(patch.fresh.map(Tokens::get), Some(1_200));
    assert_eq!(patch.model.as_deref(), Some("gemini-helium"));
    assert_eq!(patch.effort.as_deref(), Some("xhigh"));
    assert_eq!(att[0].verdict, None);
    let _ = Verdict::Fail;
    Ok(())
}

#[test]
fn local_calculators_are_exact() -> TestRes {
    assert!(check_intervals(&[
        ("A", Rational128::from_int(1), Rational128::from_int(4)),
        ("A", Rational128::from_int(4), Rational128::from_int(6)),
    ])?);
    assert!(!check_intervals(&[
        ("A", Rational128::from_int(1), Rational128::from_int(5)),
        ("A", Rational128::from_int(4), Rational128::from_int(6)),
    ])?);

    let mut opening = BTreeMap::new();
    opening.insert("A".to_string(), Rational128::from_int(3));
    assert!(check_balances(
        &opening,
        &[
            ("A", Rational128::from_int(-3)),
            ("A", Rational128::from_int(1))
        ]
    )?);
    assert!(!check_balances(
        &opening,
        &[
            ("A", Rational128::from_int(-4)),
            ("A", Rational128::from_int(2))
        ]
    )?);

    assert!(check_hours(360, 180, 540, 1020)?);
    assert!(check_hours(1400, 0, 1320, 300)?); // overnight wrap
    assert!(!check_hours(600, 0, 1320, 300)?);

    let pos = check_position(MotionRule::Tick {
        initial: Rational128::from_int(1),
        velocity: Rational128::from_int(2),
        acceleration: Rational128::from_int(3),
        time: 4,
    })?;
    assert_eq!(pos.to_string(), "39");

    let belt = check_position(MotionRule::Belt {
        initial: Rational128::from_int(0),
        velocity: Rational128::from_int(2),
        relative: Rational128::from_int(5),
        duration: Rational128::from_int(3),
        time: Rational128::from_int(10),
    })?;
    assert_eq!(belt.to_string(), "35");

    let brake = check_position(MotionRule::Brake {
        initial: Rational128::from_int(0),
        velocity: Rational128::from_int(10),
        acceleration: Rational128::from_int(-4),
        time: Rational128::from_int(10),
    })?;
    assert_eq!(brake.to_string(), "25/2");

    assert_eq!(check_remaining(54, 4)?, 50);
    assert!(check_remaining(4, 5).is_err());
    Ok(())
}
