//! Focused tests for F110 capability profiles (`src/profiles.rs`).
//!
//! Uses `entomatica::profiles` and `entomatica::vault::sha256_hex` directly with disposable
//! `tempfile::TempDir` directories — zero provider configs touched, zero child processes spawned.

use entomatica::profiles;

use entomatica::vault::sha256_hex;
use profiles::{
    apply_to_task, builtin_template, builtin_templates, canonical_digest, check_start, check_subset,
    cli, delete_profile, is_subset_of, list_profiles, load_board_profiles, load_profile,
    record_attestation, save_profile, validate_name, validate_profile, verify_attestation,
    CapabilityProfile, ProfileScope, ProviderCapabilities, StartCheck, SCHEMA_VERSION,
    TEMPLATE_ORCHESTRATOR_DELEGABLE, TEMPLATE_RESEARCH_ONLY, TEMPLATE_STANDARD_DEV,
    TEMPLATE_STRICT_READONLY,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use tempfile::TempDir;

fn make_profile(
    name: &str,
    strict: bool,
    claude_caps: ProviderCapabilities,
) -> CapabilityProfile {
    let mut providers = BTreeMap::new();
    providers.insert("claude".to_owned(), claude_caps);
    CapabilityProfile {
        schema_version: SCHEMA_VERSION,
        name: name.to_owned(),
        description: format!("Test profile {name}"),
        strict,
        providers,
        notes: "Test notes".to_owned(),
        updated_at: String::new(),
    }
}

fn s(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

#[test]
fn load_save_override_and_delete_round_trip() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("repo");
    fs::create_dir_all(&project).unwrap();

    // Path traversal, reserved device names, unknown fields, and secrets are rejected.
    for bad in ["../escape", "a/b", r"a\b", ".hidden", "CON", "nul.json", "bad:name", ""] {
        assert!(validate_name(bad).is_err(), "expected rejection for {bad:?}");
    }
    let poisoned_json = r#"{"schema_version":1,"name":"bad","strict":true,"providers":{},"command":"sh"}"#;
    assert!(serde_json::from_str::<CapabilityProfile>(poisoned_json).is_err());

    let mut secret_prof = make_profile(
        "secret-leak",
        false,
        ProviderCapabilities {
            credentials: vec!["account:sk-ant-1234567890".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    assert!(validate_profile(&secret_prof).is_err());
    secret_prof.providers.get_mut("claude").unwrap().credentials = vec!["env:API_KEY".to_owned()];
    assert!(validate_profile(&secret_prof).is_ok());

    // Save personal profile and verify load + list.
    let personal = make_profile(
        "dev-base",
        false,
        ProviderCapabilities {
            mcp_allow: vec!["fetch".to_owned(), "docs".to_owned(), "docs".to_owned()],
            mcp_deny: vec!["claude-in-chrome".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    let saved = save_profile(&home, Some(&project), ProfileScope::Personal, &personal).unwrap();
    assert_eq!(saved.providers["claude"].mcp_allow, vec!["docs", "fetch"]);
    assert!(!saved.updated_at.is_empty());

    let loaded = load_profile(&home, Some(&project), "dev-base").unwrap().unwrap();
    assert_eq!(loaded.scope, ProfileScope::Personal);
    assert_eq!(loaded.profile.name, "dev-base");

    // Board override shadows personal profile without overwriting personal JSON.
    let mut board_override = saved.clone();
    board_override.description = "Workspace override".to_owned();
    save_profile(&home, Some(&project), ProfileScope::Board, &board_override).unwrap();
    let loaded_board = load_profile(&home, Some(&project), "dev-base").unwrap().unwrap();
    assert_eq!(loaded_board.scope, ProfileScope::Board);
    assert_eq!(loaded_board.profile.description, "Workspace override");

    let listed = list_profiles(&home, Some(&project), sha256_hex).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].scope, ProfileScope::Board);
    assert!(listed[0].overrides_personal);

    // Delete board override restores personal profile; deleting personal removes it completely.
    delete_profile(&home, Some(&project), ProfileScope::Board, "dev-base").unwrap();
    assert_eq!(
        load_profile(&home, Some(&project), "dev-base").unwrap().unwrap().scope,
        ProfileScope::Personal
    );
    delete_profile(&home, Some(&project), ProfileScope::Personal, "dev-base").unwrap();
    assert!(load_profile(&home, Some(&project), "dev-base").unwrap().is_none());
    assert!(delete_profile(&home, Some(&project), ProfileScope::Template, TEMPLATE_STRICT_READONLY).is_err());
}

#[test]
fn builtin_templates_exist_validate_and_form_delegation_lattice() {
    let templates = builtin_templates();
    let names: Vec<&str> = templates.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            TEMPLATE_STRICT_READONLY,
            TEMPLATE_STANDARD_DEV,
            TEMPLATE_RESEARCH_ONLY,
            TEMPLATE_ORCHESTRATOR_DELEGABLE,
        ]
    );
    for tpl in &templates {
        validate_profile(tpl).unwrap();
        let digest = canonical_digest(tpl, sha256_hex).unwrap();
        assert_eq!(digest.len(), 64);
    }

    let strict_ro = builtin_template(TEMPLATE_STRICT_READONLY).unwrap();
    let std_dev = builtin_template(TEMPLATE_STANDARD_DEV).unwrap();
    let research = builtin_template(TEMPLATE_RESEARCH_ONLY).unwrap();
    let orch = builtin_template(TEMPLATE_ORCHESTRATOR_DELEGABLE).unwrap();

    assert!(is_subset_of(&std_dev, &orch));
    assert!(is_subset_of(&orch, &research));
    assert!(is_subset_of(&research, &strict_ro));
    assert!(is_subset_of(&orch, &strict_ro));

    assert!(!is_subset_of(&strict_ro, &research));
    assert!(!is_subset_of(&research, &orch));
    assert!(!is_subset_of(&orch, &std_dev));
}

#[test]
fn strict_refusal_before_verify_pass_after_verify_and_digest_mismatch_invalidation() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    // Non-strict profile passes start without attestation.
    let non_strict = make_profile("open-dev", false, ProviderCapabilities::default());
    assert!(matches!(
        check_start(&home, &non_strict, "claude", sha256_hex).unwrap(),
        StartCheck::AllowedNonStrict { .. }
    ));

    // Strict profile refuses start before explicit user verification.
    let mut strict = make_profile(
        "strict-mcp",
        true,
        ProviderCapabilities {
            mcp_allow: vec!["docs".to_owned()],
            mcp_deny: vec!["claude-in-chrome".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    save_profile(&home, None, ProfileScope::Personal, &strict).unwrap();

    let err_before = check_start(&home, &strict, "claude", sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err_before.contains("not verified"), "{err_before}");
    assert!(err_before.contains("profiles verify strict-mcp --provider claude"), "{err_before}");

    // Strict profile refuses provider with no variant configured.
    let err_no_variant = check_start(&home, &strict, "codex", sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err_no_variant.contains("no \"codex\" provider variant"), "{err_no_variant}");

    // Explicit user verification allows start for claude (still refuses unverified/unconfigured providers).
    let att = record_attestation(
        &home,
        &strict,
        "claude",
        "Verified by user",
        Some("2.1.327"),
        sha256_hex,
    )
    .unwrap();
    assert_eq!(att.provider, "claude");
    let verified = verify_attestation(&home, &strict, "claude", sha256_hex).unwrap();
    assert_eq!(verified.digest, att.digest);

    match check_start(&home, &strict, "claude", sha256_hex).unwrap() {
        StartCheck::VerifiedStrict { digest, attestation } => {
            assert_eq!(digest, att.digest);
            assert_eq!(attestation.note, "Verified by user");
        }
        other => panic!("expected VerifiedStrict, got {other:?}"),
    }

    // Mutating the profile changes the canonical digest and immediately invalidates the attestation!
    strict
        .providers
        .get_mut("claude")
        .unwrap()
        .mcp_allow
        .push("fetch".to_owned());
    save_profile(&home, None, ProfileScope::Personal, &strict).unwrap();

    let err_stale = check_start(&home, &strict, "claude", sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err_stale.contains("changed since verification"), "{err_stale}");
    assert!(err_stale.contains("Re-verify explicitly"), "{err_stale}");
}

#[test]
fn delegable_subset_enforcement_blocks_broader_capabilities_and_weaker_strict() {
    let parent = make_profile(
        "parent-strict",
        true,
        ProviderCapabilities {
            mcp_allow: vec!["docs".to_owned(), "fetch".to_owned()],
            skills_allow: vec!["research".to_owned()],
            plugins_allow: vec!["audit@org".to_owned()],
            credentials: vec!["env:DOCS_KEY".to_owned()],
            ..ProviderCapabilities::default()
        },
    );

    // Narrower strict child is accepted.
    let valid_child = make_profile(
        "child-narrow",
        true,
        ProviderCapabilities {
            mcp_allow: vec!["docs".to_owned()],
            skills_allow: vec![],
            plugins_allow: vec![],
            credentials: vec![],
            ..ProviderCapabilities::default()
        },
    );
    assert!(is_subset_of(&parent, &valid_child));

    // Weaker strict flag is refused.
    let mut weaker_strict = valid_child.clone();
    weaker_strict.strict = false;
    let err = check_subset(&parent, &weaker_strict).unwrap_err().to_string();
    assert!(err.contains("strict=false"), "{err}");

    // Broader MCP server is refused.
    let mut extra_mcp = valid_child.clone();
    extra_mcp.providers.get_mut("claude").unwrap().mcp_allow.push("shell".to_owned());
    let err = check_subset(&parent, &extra_mcp).unwrap_err().to_string();
    assert!(err.contains("shell"), "{err}");

    // Broader skill, plugin, and credential are all refused.
    let mut extra_caps = valid_child.clone();
    let cc = extra_caps.providers.get_mut("claude").unwrap();
    cc.skills_allow.push("deploy".to_owned());
    cc.plugins_allow.push("other@org".to_owned());
    cc.credentials.push("env:OTHER_KEY".to_owned());
    let err = check_subset(&parent, &extra_caps).unwrap_err().to_string();
    assert!(err.contains("deploy") && err.contains("other@org") && err.contains("env:OTHER_KEY"), "{err}");

    // Non-strict parent with deny list refuses child that drops a deny.
    let open_parent = make_profile(
        "open-parent",
        false,
        ProviderCapabilities {
            mcp_deny: vec!["chrome".to_owned(), "deploy".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    let open_child_bad = make_profile(
        "open-child-bad",
        false,
        ProviderCapabilities {
            mcp_deny: vec!["chrome".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    let open_child_ok = make_profile(
        "open-child-ok",
        false,
        ProviderCapabilities {
            mcp_deny: vec!["chrome".to_owned(), "deploy".to_owned(), "mail".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    assert!(!is_subset_of(&open_parent, &open_child_bad));
    assert!(is_subset_of(&open_parent, &open_child_ok));
}

#[test]
fn cli_full_flow_and_session_mutation_refusal() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("repo");
    fs::create_dir_all(&project).unwrap();

    // Templates command works for both user and agent sessions.
    let tpl_json = cli(&home, Some(&project), Some(5), &s(&["templates", "--json"]), sha256_hex).unwrap();
    let tpls: Value = serde_json::from_str(&tpl_json).unwrap();
    assert_eq!(tpls.as_array().unwrap().len(), 4);

    // Save via --file as user succeeds.
    let draft = make_profile(
        "team-strict",
        true,
        ProviderCapabilities {
            mcp_allow: vec!["docs".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    let draft_file = tmp.path().join("team-strict.json");
    fs::write(&draft_file, serde_json::to_string_pretty(&draft).unwrap()).unwrap();
    let file_str = draft_file.to_string_lossy().into_owned();

    // Agent session MUST be refused for save, verify, and delete.
    let err_save = cli(&home, Some(&project), Some(7), &s(&["save", "--file", &file_str]), sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err_save.contains("only the user"), "{err_save}");

    // User saves profile.
    let saved_out = cli(
        &home,
        Some(&project),
        None,
        &s(&["save", "--file", &file_str, "--json"]),
        sha256_hex,
    )
    .unwrap();
    let saved_val: Value = serde_json::from_str(&saved_out).unwrap();
    assert_eq!(saved_val["saved"], true);

    // Agent session refused for verify and delete.
    assert!(cli(&home, Some(&project), Some(7), &s(&["verify", "team-strict"]), sha256_hex).is_err());
    assert!(cli(&home, Some(&project), Some(7), &s(&["delete", "team-strict"]), sha256_hex).is_err());

    // Check refuses before verify.
    assert!(cli(
        &home,
        Some(&project),
        None,
        &s(&["check", "team-strict", "--provider", "claude"]),
        sha256_hex
    )
    .is_err());

    // User verifies explicitly -> check passes -> list & show report verified.
    let verify_out = cli(
        &home,
        Some(&project),
        None,
        &s(&["verify", "team-strict", "--provider", "claude", "--note", "manual check", "--json"]),
        sha256_hex,
    )
    .unwrap();
    let verify_val: Value = serde_json::from_str(&verify_out).unwrap();
    assert_eq!(verify_val["verified"], true);

    let check_out = cli(
        &home,
        Some(&project),
        None,
        &s(&["check", "team-strict", "--provider", "claude", "--json"]),
        sha256_hex,
    )
    .unwrap();
    assert!(check_out.contains("verified-strict"), "{check_out}");

    let show_out = cli(&home, Some(&project), Some(7), &s(&["show", "team-strict", "--json"]), sha256_hex).unwrap();
    let show_val: Value = serde_json::from_str(&show_out).unwrap();
    assert_eq!(show_val["attestations"]["claude"]["verified"], true);

    let list_out = cli(&home, Some(&project), None, &s(&["list", "--json"]), sha256_hex).unwrap();
    let list_val: Value = serde_json::from_str(&list_out).unwrap();
    assert_eq!(list_val[0]["name"], "team-strict");
    assert_eq!(list_val[0]["verified_providers"][0], "claude");

    // Apply to parent task #10; delegated session #10 cannot widen child #11 or change itself.
    let apply_out = cli(
        &home,
        Some(&project),
        None,
        &s(&["apply", "10", "orchestrator-delegable", "--json"]),
        sha256_hex,
    )
    .unwrap();
    assert!(apply_out.contains("orchestrator-delegable"));
    assert!(apply_to_task(&home, &project, 10, "standard-dev", None, Some(10), sha256_hex).is_err());
    assert!(cli(&home, Some(&project), Some(10), &s(&["apply", "11", "standard-dev", "--parent", "10"]), sha256_hex).is_err());
    cli(&home, Some(&project), Some(10), &s(&["apply", "11", "strict-readonly", "--parent", "10"]), sha256_hex).unwrap();

    let board_file = load_board_profiles(&project).unwrap();
    assert_eq!(board_file.task_profiles[&10].profile, "orchestrator-delegable");
    assert_eq!(board_file.task_profiles[&11].profile, "strict-readonly");

    // User deletes profile.
    cli(&home, Some(&project), None, &s(&["delete", "team-strict"]), sha256_hex).unwrap();
    assert!(load_profile(&home, Some(&project), "team-strict").unwrap().is_none());
}

#[test]
fn parent_never_shadows_caller_and_unauthorized_cross_task_apply_rejected() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("repo");
    fs::create_dir_all(&project).unwrap();

    // Pin strict orchestrator profile on #10 and strict-readonly on #20.
    apply_to_task(&home, &project, 10, TEMPLATE_ORCHESTRATOR_DELEGABLE, None, None, sha256_hex)
        .unwrap();
    apply_to_task(&home, &project, 20, TEMPLATE_STRICT_READONLY, None, None, sha256_hex).unwrap();

    // Spoofed --parent 99999 (unassigned) MUST NOT shadow caller #10's subset enforcement.
    let err = apply_to_task(&home, &project, 11, TEMPLATE_STANDARD_DEV, Some(99999), Some(10), sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err.contains("caller task #10"), "{err}");

    // Even when subset passes for caller #10, a spoofed/mismatched --parent is refused.
    let err = apply_to_task(&home, &project, 11, TEMPLATE_STRICT_READONLY, Some(99999), Some(10), sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not the parent"), "{err}");

    // Both caller AND parent are checked when distinct (research-only fits #10, violates parent #20).
    let err = apply_to_task(&home, &project, 11, TEMPLATE_RESEARCH_ONLY, Some(20), Some(10), sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err.contains("parent task #20"), "{err}");

    // Unprofiled agent session #50 cannot apply profiles to arbitrary other tasks.
    let err = apply_to_task(&home, &project, 12, TEMPLATE_STANDARD_DEV, None, Some(50), sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err.contains("no assigned capability profile"), "{err}");
}

#[test]
fn tampered_task_profiles_in_board_file_are_rejected() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("repo");
    fs::create_dir_all(&project).unwrap();

    apply_to_task(&home, &project, 10, TEMPLATE_STRICT_READONLY, None, None, sha256_hex).unwrap();
    let path = project.join(".entomatica").join("profiles.json");
    let original = fs::read_to_string(&path).unwrap();

    // Flipping strict=false inside the snapshot without recomputing digest must fail closed.
    let mut val: Value = serde_json::from_str(&original).unwrap();
    val["task_profiles"]["10"]["strict"] = Value::Bool(false);
    val["task_profiles"]["10"]["snapshot"]["strict"] = Value::Bool(false);
    fs::write(&path, serde_json::to_string_pretty(&val).unwrap()).unwrap();
    let err = format!("{:#}", load_board_profiles(&project).unwrap_err());
    assert!(err.contains("digest mismatch"), "{err}");

    // Malformed digest format is also rejected.
    let mut bad_digest: Value = serde_json::from_str(&original).unwrap();
    bad_digest["task_profiles"]["10"]["digest"] = Value::String("not-a-sha256".to_owned());
    fs::write(&path, serde_json::to_string_pretty(&bad_digest).unwrap()).unwrap();
    let err = format!("{:#}", load_board_profiles(&project).unwrap_err());
    assert!(err.contains("invalid digest"), "{err}");

    // Invalid snapshot schema/field (e.g. secret token) is rejected even if digest matches format.
    let mut bad_snap: Value = serde_json::from_str(&original).unwrap();
    bad_snap["task_profiles"]["10"]["snapshot"]["notes"] =
        Value::String("leaked sk-1234567890abcdef".to_owned());
    fs::write(&path, serde_json::to_string_pretty(&bad_snap).unwrap()).unwrap();
    let err = format!("{:#}", load_board_profiles(&project).unwrap_err());
    assert!(err.contains("secret") || err.contains("validating task #10"), "{err}");
}

#[test]
fn looks_like_secret_avoids_ordinary_words_and_blocks_real_tokens() {
    let ok_prof = make_profile(
        "task-runner",
        false,
        ProviderCapabilities {
            mcp_allow: vec!["task-runner".to_owned(), "risk-free".to_owned(), "desk-app".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    let mut ok_with_notes = ok_prof;
    ok_with_notes.description = "Runs task-runner checks for desk-app in risk-free mode".to_owned();
    ok_with_notes.notes = "Safe labels: task-scheduler-service, risk-free-sandbox, ask-user-first".to_owned();
    validate_profile(&ok_with_notes).unwrap();

    for token in [
        "sk-1234567890abcdef",
        "account:sk-ant-1234567890",
        "use sk-proj-abcdefghijklmno",
        "ghp_1234567890abcdef",
        "-----BEGIN PRIVATE KEY-----",
    ] {
        let mut bad = make_profile("bad-secret", false, ProviderCapabilities::default());
        bad.notes = token.to_owned();
        assert!(validate_profile(&bad).is_err(), "expected rejection for {token:?}");
    }
}

#[test]
fn cli_save_supports_data_file_and_rejects_multiple_sources() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("repo");
    fs::create_dir_all(&project).unwrap();

    let draft = make_profile(
        "from-data-file",
        false,
        ProviderCapabilities {
            mcp_allow: vec!["docs".to_owned()],
            ..ProviderCapabilities::default()
        },
    );
    let payload_path = tmp.path().join("payload.json");
    let payload_json = serde_json::to_string(&draft).unwrap();
    fs::write(&payload_path, &payload_json).unwrap();
    let payload_str = payload_path.to_string_lossy().into_owned();

    let out = cli(
        &home,
        Some(&project),
        None,
        &s(&["save", "--data-file", &payload_str, "--json"]),
        sha256_hex,
    )
    .unwrap();
    let val: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(val["saved"], true);
    assert_eq!(val["profile"]["name"], "from-data-file");
    assert_eq!(
        load_profile(&home, Some(&project), "from-data-file")
            .unwrap()
            .unwrap()
            .profile
            .providers["claude"]
            .mcp_allow,
        vec!["docs"]
    );

    // Passing both --data-file and --data must fail.
    assert!(cli(
        &home,
        Some(&project),
        None,
        &s(&["save", "--data-file", &payload_str, "--data", &payload_json]),
        sha256_hex
    )
    .is_err());
}

#[test]
fn profile_changes_made_at_the_same_time_all_stay() {
    let tmp = TempDir::new().unwrap();
    let (home, project) = (tmp.path().join("home"), tmp.path().join("repo"));
    fs::create_dir_all(&project).unwrap();
    let readonly = builtin_template(TEMPLATE_STRICT_READONLY).unwrap();
    std::thread::scope(|scope| {
        for id in 1..=8 {
            let (home, project) = (&home, &project);
            scope.spawn(move || {
                apply_to_task(home, project, id, TEMPLATE_STANDARD_DEV, None, None, sha256_hex).unwrap()
            });
        }
        for provider in profiles::PROVIDERS {
            let (home, readonly) = (&home, &readonly);
            scope.spawn(move || {
                record_attestation(home, readonly, provider, "", None, sha256_hex).unwrap()
            });
        }
    });
    assert_eq!(load_board_profiles(&project).unwrap().task_profiles.len(), 8);
    for provider in profiles::PROVIDERS {
        verify_attestation(&home, &readonly, provider, sha256_hex).unwrap();
    }
}
