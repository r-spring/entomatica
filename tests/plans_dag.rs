//! Integration tests for Wave 3 plans & DAG (F72, F78, F98, F99, F116, F119, F66).
//!
//! Uses `entomatica::vault::sha256_hex` directly (zero duplicate SHA-256 implementation) and
//! temporary directories only — never starts real provider sessions or shells.

use entomatica::{dag, plans};

use dag::{Dag, Error as DagError, Task};
use entomatica::vault::sha256_hex;
use plans::{
    approve, archive_plan, archive_plan_with_snapshot, find_plans, load_checks, parse,
    plan_first_instructions, plan_slug, plans_dir, preview, resolve_plan_write_path, run_plan,
    safe_rel, save_plan, to_json, verify_snapshot, Check, Checks, Delegation, InputStatus,
    InputValue, Values, DEFAULT_DELEGATION, MOST_DEPTH,
};
use serde_json::json;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn sample_checks() -> Checks {
    let mut c = Checks::new();
    c.insert(
        "unit".into(),
        Check { run: "cargo test --lib".into(), what: Some("Unit tests".into()) },
    );
    c.insert(
        "lint".into(),
        Check { run: "cargo clippy -- -D warnings".into(), what: None },
    );
    c
}

#[test]
fn v1_plan_validation_serialization_interpolation_and_refusals() {
    let raw = json!({
        "v": 1,
        "name": "Fix modules",
        "about": "Clean up target modules",
        "review": "checks",
        "account": "alice",
        "model": "opus",
        "vars": { "mods": "alpha, beta", "note": "strict" },
        "steps": [
            {
                "id": "prep",
                "title": "Prepare {{note}}",
                "goal": "Prepare workspace with {{note}} rules.",
                "checks": ["lint"]
            },
            {
                "id": "fix",
                "title": "Fix {{mod}}",
                "goal": "Fix module {{mod}} ({{item}}) under {{note}}.",
                "files": ["src/{{mod}}.rs"],
                "checks": ["unit"],
                "after": ["prep"],
                "each": "mods",
                "as": "mod"
            }
        ]
    });

    let plan = plans::validate(&raw).expect("valid v1 plan");
    let roundtrip = parse(&to_json(&plan)).expect("json roundtrip");
    assert_eq!(plan, roundtrip);

    let dir = tempdir().unwrap();
    let saved = save_plan(dir.path(), None, "shared/fix-mods.plan.json", &plan).unwrap();
    assert!(saved.is_file());

    let found = find_plans(dir.path());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].rel, "shared/fix-mods.plan.json");
    assert!(found[0].shared);
    assert!(found[0].error.is_none());

    let mut overrides = Values::new();
    overrides.insert("note".into(), InputValue::Text("pedantic".into()));
    let checks = sample_checks();
    let pv = preview(dir.path(), "fix-mods.plan.json", &overrides, &checks, sha256_hex).unwrap();
    assert_eq!(pv.specs.len(), 3);
    assert_eq!(pv.specs[0].key, "prep");
    assert_eq!(pv.specs[0].title, "Prepare pedantic");
    assert_eq!(pv.specs[1].key, "fix[1]");
    assert_eq!(pv.specs[1].title, "Fix alpha");
    assert!(pv.specs[1].prompt.contains("Fix module alpha (alpha) under pedantic."));
    assert_eq!(pv.specs[2].key, "fix[2]");
    assert_eq!(pv.specs[2].title, "Fix beta");
    assert_eq!(pv.specs[1].after, vec!["prep"]);
    assert_eq!(pv.waves, vec![vec!["prep"], vec!["fix[1]", "fix[2]"]]);

    let rendered = pv.render();
    assert!(rendered.contains("cargo test --lib"));
    assert!(rendered.contains("Fix module beta (beta) under pedantic."));
    assert!(rendered.contains("Nothing starts until you approve"));

    // Refuse invalid fields: missing name, unknown field, checks missing on review=checks, unknown var.
    let bad = json!({
        "v": 1,
        "bogus": 1,
        "review": "checks",
        "steps": [{ "id": "Bad_ID", "title": "Hi {{nope}}", "goal": "do it" }]
    });
    let errs = plans::validate(&bad).unwrap_err();
    let joined = errs.join("\n");
    assert!(joined.contains("Unknown field \"bogus\""));
    assert!(joined.contains("\"name\" is missing"));
    assert!(joined.contains("\"id\" must be lowercase"));
    assert!(joined.contains("unknown variable {{nope}}"));
    assert!(joined.contains("names no checks"));
}

#[test]
fn v2_input_snapshot_untracked_bytes_and_tamper_detection() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    // Untracked input files (no git repo needed at all).
    let brief_bytes = b"Exact spec v1: keep deterministic order.\n";
    let ref_bytes = b"Untracked context notes.\n";
    write_file(&project.join("specs/brief.md"), brief_bytes);
    write_file(&project.join("notes/untracked.txt"), ref_bytes);
    write_file(
        &project.join(".entomatica/checks.json"),
        br#"{"unit":{"run":"cargo test --lib","what":"Unit suite"}}"#,
    );
    let checks = load_checks(project).unwrap();
    assert_eq!(checks["unit"].run, "cargo test --lib");

    let raw = json!({
        "v": 2,
        "name": "Governed build",
        "review": "checks",
        "reusable": true,
        "permission": "edits",
        "inputs": {
            "target": { "type": "text", "required": true },
            "items": { "type": "list", "required": true, "default": ["one", "two"] }
        },
        "steps": [
            {
                "id": "impl",
                "title": "Build {{target}} for {{item}}",
                "goal": "Implement {{item}} on {{target}}",
                "source": "specs/brief.md",
                "reads": ["notes/untracked.txt"],
                "checks": ["unit"],
                "each": "items"
            }
        ]
    });
    let plan = plans::validate(&raw).expect("valid v2 plan");
    save_plan(project, None, "private/gov.plan.json", &plan).unwrap();

    // Missing required input is refused.
    let err = preview(project, "private/gov.plan.json", &Values::new(), &checks, sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(err.contains("Required input \"target\" is empty"));

    let mut vals = Values::new();
    vals.insert("target".into(), InputValue::Text("engine".into()));
    let pv = preview(project, "private/gov.plan.json", &vals, &checks, sha256_hex).unwrap();
    assert!(pv.approvable());
    assert_eq!(pv.inputs.len(), 2);
    assert_eq!(pv.inputs[0].hash.as_deref(), Some(sha256_hex(ref_bytes).as_str()));
    assert_eq!(pv.inputs[1].hash.as_deref(), Some(sha256_hex(brief_bytes).as_str()));
    let text = pv.render();
    assert!(text.contains("pending approval"));

    // Approve snapshots approved bytes into .entomatica/plans/snapshots/<digest>/inputs/.
    let snap = approve(project, &pv, sha256_hex).unwrap();
    assert_eq!(fs::read(snap.join("inputs/specs/brief.md")).unwrap(), brief_bytes);
    assert_eq!(fs::read(snap.join("inputs/notes/untracked.txt")).unwrap(), ref_bytes);

    // Preview again now reports snapshot intact.
    let pv2 = preview(project, "private/gov.plan.json", &vals, &checks, sha256_hex).unwrap();
    assert!(pv2.render().contains("snapshot intact"));

    // Live file modified after approval -> verify_snapshot flags Changed, run_plan still uses approved copy!
    write_file(&project.join("specs/brief.md"), b"Modified live file after approval\n");
    let (_, status_after_live_edit) = verify_snapshot(project, &snap, sha256_hex).unwrap();
    let brief_status = status_after_live_edit.iter().find(|c| c.rel == "specs/brief.md").unwrap();
    assert_eq!(brief_status.status, InputStatus::Changed);
    let run = run_plan(project, &snap, &checks, sha256_hex).expect("run uses snapshotted bytes");
    assert_eq!(run.specs.len(), 2);
    assert!(run.specs[0].prompt.contains("inputs"));
    assert_eq!(run.waves[0], vec!["impl[1]", "impl[2]"]);

    // Check definition altered after approval -> run_plan refuses!
    let mut mutated_checks = checks.clone();
    mutated_checks.get_mut("unit").unwrap().run = "echo tampered".into();
    let check_err = run_plan(project, &snap, &mutated_checks, sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(check_err.contains("Check unit changed after approval"));

    // Tamper with the snapshotted copy itself -> SHA-256 detects tampering & refuses run!
    fs::write(snap.join("inputs/specs/brief.md"), b"TAMPERED BYTES").unwrap();
    let (_, tampered) = verify_snapshot(project, &snap, sha256_hex).unwrap();
    assert_eq!(
        tampered.iter().find(|c| c.rel == "specs/brief.md").unwrap().status,
        InputStatus::Tampered
    );
    let tamper_err = run_plan(project, &snap, &checks, sha256_hex)
        .unwrap_err()
        .to_string();
    assert!(tamper_err.contains("approved copy of input file specs/brief.md is changed"));
}

#[test]
fn worktree_resolution_path_traversal_refusal_and_plan_first() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    let wt = project.join(".entomatica").join("worktrees").join("7");
    let wt_nested = wt.join("src");
    fs::create_dir_all(&wt_nested).unwrap();

    // F98: worktree write resolves into main checkout .entomatica/plans/.
    let resolved = resolve_plan_write_path(project, Some(&wt), "fix-dag.plan.json").unwrap();
    assert_eq!(resolved, plans_dir(project).join("shared").join("fix-dag.plan.json"));

    let resolved_priv =
        resolve_plan_write_path(project, Some(&wt_nested), ".entomatica/plans/private/wip.plan.json")
            .unwrap();
    assert_eq!(resolved_priv, plans_dir(project).join("private").join("wip.plan.json"));

    // Path traversal & absolute path & bad subdir refusals.
    for bad in [
        "../escape.plan.json",
        "shared/../escape.plan.json",
        "/etc/passwd.json",
        "C:\\evil.plan.json",
        "other/foo.plan.json",
        "shared/sub/deep.plan.json",
        "shared/checks.json",
        "shared/noext.txt",
        ".entomatica/other/foo.plan.json",
    ] {
        assert!(
            resolve_plan_write_path(project, Some(&wt), bad).is_err(),
            "expected refusal for {bad}"
        );
    }

    // Worktree outside the project is refused.
    let outside = tempdir().unwrap();
    assert!(resolve_plan_write_path(project, Some(outside.path()), "ok.plan.json").is_err());

    // Symlink escaping root inside .entomatica/plans/shared is refused if OS permits symlinks.
    let escape_dir = tempdir().unwrap();
    let link_target = plans_dir(project).join("private").join("escape.plan.json");
    let _ = fs::remove_file(&link_target);
    #[cfg(unix)]
    let made_link = std::os::unix::fs::symlink(escape_dir.path().join("x.json"), &link_target).is_ok();
    #[cfg(windows)]
    let made_link = std::os::windows::fs::symlink_file(escape_dir.path().join("x.json"), &link_target).is_ok();
    if made_link {
        assert!(resolve_plan_write_path(project, None, "private/escape.plan.json").is_err());
        let _ = fs::remove_file(&link_target);
    }

    // F78: plan-first prompt guidance points at main checkout's plans dir and forbids implementing.
    let guidance = plan_first_instructions("My Wave 3 Plan!", &plans_dir(project));
    assert!(guidance.contains("Plan first. Do not do this task yet"));
    assert!(guidance.contains("my-wave-3-plan.plan.json"));
    assert!(guidance.contains("Nothing runs until the user previews and approves"));
    assert!(guidance.contains(&format!("depth at most {MOST_DEPTH}")));
}

#[test]
fn archive_lifecycle_preserves_snapshots_and_never_overwrites() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    write_file(&project.join("doc.md"), b"snapshot payload v1");
    let checks = sample_checks();

    let raw = json!({
        "v": 2,
        "name": "Archive test",
        "review": "checks",
        "reusable": false,
        "permission": "edits",
        "steps": [{
            "id": "one",
            "title": "Step one",
            "goal": "Read doc",
            "source": "doc.md",
            "checks": ["unit"]
        }]
    });
    let plan = plans::validate(&raw).unwrap();
    save_plan(project, None, "shared/release.plan.json", &plan).unwrap();

    let pv = preview(project, "shared/release.plan.json", &Values::new(), &checks, sha256_hex).unwrap();
    let snap = approve(project, &pv, sha256_hex).unwrap();
    assert!(snap.is_dir());

    // Archive first run (even if cancelled/incomplete: plan + snapshot preserved).
    let first = archive_plan(project, "shared/release.plan.json").unwrap();
    assert!(first.to.is_file());
    assert!(first.to.ends_with("release.plan.json"));
    assert!(first.snapshot.as_ref().is_some_and(|p| p.join("inputs/doc.md").is_file()));
    assert!(!snap.exists(), "snapshot moved into archive");
    assert!(find_plans(project).is_empty(), "archived plan no longer listed");

    // Re-create a new plan with the same name and archive again -> must NOT overwrite first!
    write_file(&project.join("doc.md"), b"snapshot payload v2");
    save_plan(project, None, "shared/release.plan.json", &plan).unwrap();
    let pv2 = preview(project, "shared/release.plan.json", &Values::new(), &checks, sha256_hex).unwrap();
    let _snap2 = approve(project, &pv2, sha256_hex).unwrap();

    let second = archive_plan(project, "shared/release.plan.json").unwrap();
    assert!(second.to.is_file());
    assert!(second.to.ends_with("release-2.plan.json"));
    assert!(first.to.is_file(), "first archived plan untouched");
    assert_eq!(
        fs::read(first.snapshot.unwrap().join("inputs/doc.md")).unwrap(),
        b"snapshot payload v1"
    );
    assert_eq!(
        fs::read(second.snapshot.unwrap().join("inputs/doc.md")).unwrap(),
        b"snapshot payload v2"
    );
}

#[test]
fn may_open_coordinator_steps_and_delegation_ceilings() {
    // Valid default delegation + explicit bounded delegation.
    let ok = json!({
        "v": 1,
        "name": "Coordinator plan",
        "review": "model",
        "steps": [
            {
                "id": "lead",
                "title": "Lead step",
                "goal": "Coordinate sub-tasks",
                "may_open": true
            },
            {
                "id": "sub",
                "title": "Bounded coordinator",
                "goal": "Fan out bounded workers",
                "after": ["lead"],
                "may_open": true,
                "delegation": { "open": 6, "total": 24, "depth": 8, "running": 3 }
            }
        ]
    });
    let plan = plans::validate(&ok).expect("valid may_open steps");
    assert_eq!(plan.steps[0].delegation, Some(DEFAULT_DELEGATION));
    assert_eq!(
        plan.steps[1].delegation,
        Some(Delegation { open: 6, total: 24, depth: 8, running: 3 })
    );

    let dir = tempdir().unwrap();
    save_plan(dir.path(), None, "shared/coord.plan.json", &plan).unwrap();
    let pv = preview(dir.path(), "coord.plan.json", &Values::new(), &Checks::new(), sha256_hex).unwrap();
    let snap = approve(dir.path(), &pv, sha256_hex).unwrap();
    let run = run_plan(dir.path(), &snap, &Checks::new(), sha256_hex).unwrap();
    assert!(run.specs[0].may_open);
    assert_eq!(run.specs[0].delegation, Some(DEFAULT_DELEGATION));
    assert!(run.specs[1].may_open);
    assert_eq!(
        run.specs[1].delegation,
        Some(Delegation { open: 6, total: 24, depth: 8, running: 3 })
    );
    assert!(run.specs[1].prompt.contains("6 open at once, 24 in all, 8 levels deep, 3 running at once"));

    // Depth > 8 refused.
    let too_deep = json!({
        "v": 1, "name": "Too deep", "review": "model",
        "steps": [{
            "id": "lead", "title": "Lead", "goal": "Work",
            "may_open": true,
            "delegation": { "open": 4, "total": 10, "depth": 9, "running": 2 }
        }]
    });
    let errs = plans::validate(&too_deep).unwrap_err().join("\n");
    assert!(errs.contains("from 1 to 8"));

    // running > open refused.
    let bad_bounds = json!({
        "v": 1, "name": "Bad bounds", "review": "model",
        "steps": [{
            "id": "lead", "title": "Lead", "goal": "Work",
            "may_open": true,
            "delegation": { "open": 2, "total": 10, "depth": 2, "running": 4 }
        }]
    });
    let errs = plans::validate(&bad_bounds).unwrap_err().join("\n");
    assert!(errs.contains("running <= open <= total"));

    // delegation without may_open refused.
    let no_flag = json!({
        "v": 1, "name": "Missing flag", "review": "model",
        "steps": [{
            "id": "lead", "title": "Lead", "goal": "Work",
            "delegation": { "open": 2, "total": 10, "depth": 2, "running": 2 }
        }]
    });
    let errs = plans::validate(&no_flag).unwrap_err().join("\n");
    assert!(errs.contains("may_open"));
}

#[test]
fn dag_cycle_detection_topo_order_and_waves() {
    // 1. Cycle detection (with non-cycle tail node to verify cycle extraction strips stem).
    let cyclic = vec![
        Task { id: "tail".into(), after: vec!["a".into()] },
        Task { id: "a".into(), after: vec!["c".into()] },
        Task { id: "b".into(), after: vec!["a".into()] },
        Task { id: "c".into(), after: vec!["b".into()] },
    ];
    match Dag::new(&cyclic).unwrap_err() {
        DagError::Cycle(path) => {
            assert_eq!(path.first(), path.last());
            assert_eq!(path.len(), 4); // a -> b -> c -> a (no tail!)
            assert!(!path.contains(&"tail".to_string()));
        }
        other => panic!("expected Cycle, got {other:?}"),
    }

    // Self-wait refused.
    assert_eq!(
        Dag::new(&[Task { id: "x".into(), after: vec!["x".into()] }]).unwrap_err(),
        DagError::SelfWait("x".into())
    );

    // 2. Deterministic topological order (ties broken by declaration index, NOT alphabetical).
    let tasks = vec![
        Task { id: "zebra".into(), after: vec![] },
        Task { id: "alpha".into(), after: vec![] },
        Task { id: "mid-1".into(), after: vec![] },
        Task { id: "finish".into(), after: vec!["zebra".into(), "alpha".into()] },
    ];
    let g = Dag::new(&tasks).unwrap();
    assert_eq!(g.len(), 4);
    assert!(!g.is_empty());
    assert_eq!(g.order(), vec!["zebra", "alpha", "mid-1", "finish"]);

    // 3. What could run side by side, with room for all and with two slots.
    assert_eq!(g.waves(4), vec![vec!["zebra", "alpha", "mid-1"], vec!["finish"]]);
    assert_eq!(g.waves(2), vec![vec!["zebra", "alpha"], vec!["mid-1", "finish"]]);
}

#[test]
fn review_regressions_plans_and_dag() {
    // 1. Missing checks.json returns empty map; broken symlink returns Err.
    let dir = tempdir().unwrap();
    let project = dir.path();
    assert!(load_checks(project).unwrap().is_empty());
    let checks_link = project.join(".entomatica").join("checks.json");
    fs::create_dir_all(checks_link.parent().unwrap()).unwrap();
    let missing_target = project.join("does-not-exist.json");
    #[cfg(unix)]
    let made_checks_link = std::os::unix::fs::symlink(&missing_target, &checks_link).is_ok();
    #[cfg(windows)]
    let made_checks_link = std::os::windows::fs::symlink_file(&missing_target, &checks_link).is_ok();
    if made_checks_link {
        assert!(load_checks(project).is_err(), "broken checks.json symlink must error");
        let _ = fs::remove_file(&checks_link);
    }

    // 2. archive_plan_with_snapshot rejects mismatched explicit_snapshot before creating archive slot.
    let arch_dir = tempdir().unwrap();
    let ap = arch_dir.path();
    write_file(&ap.join("a.md"), b"plan a");
    write_file(&ap.join("b.md"), b"plan b");
    let checks = sample_checks();
    let make_v2 = |name: &str, src: &str| {
        plans::validate(&json!({
            "v": 2,
            "name": name,
            "review": "checks",
            "reusable": false,
            "permission": "edits",
            "steps": [{
                "id": "s",
                "title": "Step",
                "goal": "Read",
                "source": src,
                "checks": ["unit"]
            }]
        }))
        .unwrap()
    };
    let plan_a = make_v2("Plan A", "a.md");
    let plan_b = make_v2("Plan B", "b.md");
    save_plan(ap, None, "shared/a.plan.json", &plan_a).unwrap();
    save_plan(ap, None, "shared/b.plan.json", &plan_b).unwrap();
    let pv_b = preview(ap, "shared/b.plan.json", &Values::new(), &checks, sha256_hex).unwrap();
    let snap_b = approve(ap, &pv_b, sha256_hex).unwrap();
    let err = archive_plan_with_snapshot(ap, "shared/a.plan.json", Some(&snap_b))
        .unwrap_err()
        .to_string();
    assert!(err.contains("belongs to plan"), "unexpected error: {err}");
    assert!(plans_dir(ap).join("shared/a.plan.json").is_file());
    assert!(snap_b.is_dir());
    assert!(!plans_dir(ap).join("archive").exists());

    // 3. safe_rel and real_file block .entomatica symlinks.
    assert!(!safe_rel(".entomatica/secret.txt"));
    let sym_dir = tempdir().unwrap();
    let sp = sym_dir.path();
    write_file(&sp.join(".entomatica/secret.txt"), b"internal secret");
    fs::create_dir_all(sp.join("notes")).unwrap();
    let link_path = sp.join("notes/link.txt");
    #[cfg(unix)]
    let made_secret_link = std::os::unix::fs::symlink(sp.join(".entomatica/secret.txt"), &link_path).is_ok();
    #[cfg(windows)]
    let made_secret_link = std::os::windows::fs::symlink_file(sp.join(".entomatica/secret.txt"), &link_path).is_ok();
    if made_secret_link {
        let plan_sym = make_v2("Sym test", "notes/link.txt");
        save_plan(sp, None, "shared/sym.plan.json", &plan_sym).unwrap();
        let pv = preview(sp, "shared/sym.plan.json", &Values::new(), &checks, sha256_hex).unwrap();
        assert!(!pv.approvable());
        let problem = pv.inputs[0].problem.as_deref().unwrap_or("");
        assert!(problem.contains(".entomatica"), "unexpected problem: {problem}");
        assert!(approve(sp, &pv, sha256_hex).is_err());
    }

    // 4. Windows reserved plan slugs are escaped.
    for reserved in ["CON", "prn", "Aux", "nul", "COM1", "lpt9"] {
        let slug = plan_slug(reserved);
        assert_ne!(slug, reserved.to_ascii_lowercase(), "reserved slug not escaped: {reserved}");
        assert!(safe_rel(&format!("{slug}.plan.json")), "slug not safe_rel: {slug}");
    }
}

// ---------------------------------------------------------------------------------------------
// A run set up by the person, through the command itself, on a board of the test's own.

fn entomatica(project: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_entomatica"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.current_dir(project)
        .env("ENTOMATICA_HOME", project.parent().unwrap().join("home"))
        .env("ENTOMATICA_PROJECT", project)
        .env_remove("ENTOMATICA_TASK")
        .env_remove("ENTOMATICA_ATTEMPT")
        .args(args)
        .output()
        .unwrap()
}

fn said(project: &Path, args: &[&str]) -> String {
    let out = entomatica(project, args);
    assert!(out.status.success(), "{args:?} failed\n{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn refused(project: &Path, args: &[&str]) -> String {
    let out = entomatica(project, args);
    assert!(!out.status.success(), "{args:?} was not refused");
    String::from_utf8(out.stderr).unwrap()
}

/// A board with one plan on it, `shared/ship.plan.json`.
fn board_with(plan: &serde_json::Value) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempdir().unwrap();
    let project = temp.path().join("project");
    fs::create_dir(&project).unwrap();
    said(&project, &["init", "2"]);
    write_file(&project.join(".entomatica/plans/shared/ship.plan.json"), plan.to_string().as_bytes());
    (temp, project)
}

fn approved(project: &Path, args: &[&str]) -> String {
    let out = said(project, &[&["plans", "approve", "ship.plan.json", "--json"][..], args].concat());
    let out: serde_json::Value = serde_json::from_str(&out).unwrap();
    out["snapshot"].as_str().unwrap().to_owned()
}

fn queued(project: &Path) -> Vec<[String; 7]> {
    let db = rusqlite::Connection::open(project.join(".entomatica/board.sqlite3")).unwrap();
    let mut rows = db
        .prepare("SELECT title,provider,account,model,effort,permission,needs FROM tasks ORDER BY id")
        .unwrap();
    let rows = rows
        .query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?]))
        .unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

#[test]
fn a_run_queues_its_tasks_as_the_person_set_it_up() {
    let (temp, project) = board_with(&json!({
        "v": 1,
        "name": "Ship it",
        "review": "model",
        "provider": "claude",
        "model": "opus",
        "steps": [
            { "id": "last", "title": "Last", "goal": "Wrap up", "after": ["first"] },
            { "id": "first", "title": "First", "goal": "Begin", "model": "haiku" },
            { "id": "other", "title": "Other", "goal": "Beside it", "provider": "codex", "model": "sol" }
        ]
    }));
    let folder = temp.path().join("work");
    fs::create_dir(&folder).unwrap();
    said(&project, &["account", "add", "work", "--provider", "claude", "--dir", folder.to_str().unwrap()]);
    let setup = temp.path().join("setup.json");
    let choices = json!({
        "defaults": { "account": "work", "effort": "high", "permission": "edits" },
        "steps": { "other": { "effort": "low", "permission": "plan" } },
        "order": ["other", "last", "first"],
        "after": { "other": ["first"] }
    });
    fs::write(&setup, choices.to_string()).unwrap();

    let snapshot = approved(&project, &["--setup-file", setup.to_str().unwrap()]);
    said(&project, &["plans", "run", &snapshot]);
    // First what the others wait for, then the order asked for. The step's own model wins over the
    // plan's, and an account of Claude's is not given to Codex.
    assert_eq!(
        queued(&project),
        [
            ["First", "claude", "work", "haiku", "high", "edits", ""],
            ["Other", "codex", "", "sol", "low", "plan", "1"],
            ["Last", "claude", "work", "opus", "high", "edits", "1"],
        ]
    );
}

// What the board would refuse when a step's task is queued is refused before the plan can be
// approved, so that no run stops halfway with part of its tasks queued.
#[test]
fn what_the_board_would_refuse_is_refused_before_approval() {
    let step = |field: &str, value: &str| {
        let mut step = json!({ "id": "one", "title": "One", "goal": "Do it" });
        step[field] = json!(value);
        plans::validate(&json!({ "v": 1, "name": "Sample", "review": "model", "vars": { "gap": "a\tb", "none": " " }, "steps": [step] }))
    };
    for (field, value) in [("title", "Fix\tit"), ("account", "work\tcopy"), ("model", "opus\u{85}")] {
        assert!(step(field, value).is_err(), "{field}");
    }
    let dir = tempdir().unwrap();
    for (name, field, value) in [("tab.plan.json", "title", "Fix {{gap}}"), ("goal.plan.json", "goal", "{{none}}")] {
        save_plan(dir.path(), None, name, &step(field, value).unwrap()).unwrap();
        assert!(preview(dir.path(), name, &Values::new(), &Checks::new(), sha256_hex).is_err(), "{name}");
    }
    for run in ["make\ttest".to_owned(), "x".repeat(2001)] {
        write_file(&dir.path().join(".entomatica/checks.json"), json!({ "unit": { "run": run } }).to_string().as_bytes());
        assert!(load_checks(dir.path()).is_err(), "{run}");
    }
}

// The limits a plan sets for a step's subtasks hold on a board that runs fewer at once than they
// say. Refused, they left the step the board's own, which are wider.
#[test]
fn a_steps_limits_hold_on_a_small_board() {
    let (_temp, project) = board_with(&json!({
        "v": 1, "name": "Ship it", "review": "model", "provider": "claude",
        "steps": [{ "id": "one", "title": "One", "goal": "Begin", "may_open": true, "delegation": { "open": 5, "total": 6, "depth": 1, "running": 4 } }]
    }));
    let snapshot = approved(&project, &[]);
    said(&project, &["plans", "run", &snapshot]);
    let db = rusqlite::Connection::open(project.join(".entomatica/board.sqlite3")).unwrap();
    let grant: String = db.query_row("SELECT value FROM facts WHERE task=1 AND key='delegation'", [], |r| r.get(0)).unwrap();
    let grant: serde_json::Value = serde_json::from_str(&grant).unwrap();
    assert_eq!([&grant["open"], &grant["total"], &grant["depth"], &grant["running"]], [5, 6, 1, 2]);
}

#[test]
fn a_plan_that_runs_once_is_archived_with_its_last_task() {
    for once in [true, false] {
        let (_temp, project) = board_with(&json!({
            "v": 2,
            "name": "Ship it",
            "review": "model",
            "reusable": !once,
            "permission": "edits",
            "provider": "claude",
            "steps": [
                { "id": "one", "title": "One", "goal": "Begin" },
                { "id": "two", "title": "Two", "goal": "Go on", "after": ["one"] }
            ]
        }));
        let file = project.join(".entomatica/plans/shared/ship.plan.json");
        let snapshot = approved(&project, &[]);
        said(&project, &["plans", "run", &snapshot]);
        said(&project, &["done", "1"]);
        assert!(file.exists(), "a task of it is still open");
        said(&project, &["done", "2"]);
        assert_eq!(file.exists(), !once);
        assert_eq!(project.join(".entomatica/plans/archive/ship.plan.json").exists(), once);
    }
}

#[test]
fn a_run_that_cannot_be_right_queues_nothing() {
    let plan = json!({
        "v": 1,
        "name": "Ship it",
        "review": "model",
        "steps": [
            { "id": "one", "title": "One", "goal": "Begin", "provider": "claude" },
            { "id": "two", "title": "Two", "goal": "Go on", "after": ["one"] }
        ]
    });
    let (temp, project) = board_with(&plan);
    let setup = temp.path().join("setup.json");
    let setup_file = setup.to_str().unwrap();

    // A step with no agent, though the one before it has one.
    let snapshot = approved(&project, &[]);
    assert!(refused(&project, &["plans", "run", &snapshot]).contains("Step \"two\" has no agent"));

    for (choices, says) in [
        (json!({ "defaults": { "permission": "yolo" } }), "unknown permission \"yolo\""),
        (json!({ "defaults": { "provider": "nobody" } }), "unknown agent \"nobody\""),
        (json!({ "steps": { "three": { "model": "opus" } } }), "no step \"three\""),
        (json!({ "order": ["one"] }), "every step of the plan once"),
        (json!({ "after": { "one": ["two"] } }), "in a circle"),
    ] {
        fs::write(&setup, choices.to_string()).unwrap();
        let err = refused(&project, &["plans", "preview", "ship.plan.json", "--setup-file", setup_file]);
        assert!(err.contains(says), "{err}");
    }

    // An account nobody named, and a plan that changed after it was approved.
    fs::write(&setup, json!({ "defaults": { "provider": "claude", "account": "gone" } }).to_string()).unwrap();
    let snapshot = approved(&project, &["--setup-file", setup_file]);
    assert!(refused(&project, &["plans", "run", &snapshot]).contains("No claude account is named gone"));
    fs::write(&setup, json!({ "defaults": { "provider": "claude" } }).to_string()).unwrap();
    let snapshot = approved(&project, &["--setup-file", setup_file]);
    write_file(&project.join(".entomatica/plans/shared/ship.plan.json"), format!("{plan} ").as_bytes());
    assert!(refused(&project, &["plans", "run", &snapshot]).contains("changed after approval"));
    assert!(queued(&project).is_empty());
}

#[test]
fn resource_and_plan_limits_reach_the_queue() {
    let (_temp, project) = board_with(&json!({
        "v": 1, "name": "Ship it", "review": "model", "provider": "claude",
        "max_running": 2, "resources": { "gpu": 1 },
        "memory": {"reserve_mib":4096,"per_task_mib":1024},
        "steps": [
            { "id":"one", "title":"One", "goal":"Begin", "resources":["gpu"] },
            { "id":"two", "title":"Two", "goal":"Continue", "resources":["gpu"] },
            { "id":"three", "title":"Three", "goal":"Finish" }
        ]
    }));
    let plan: serde_json::Value = serde_json::from_str(&said(&project, &["plans", "preview", "ship.plan.json", "--json"])).unwrap();
    assert_eq!(plan["waves"], json!([["one"], ["two","three"]]));
    said(&project, &["plans", "run", &approved(&project, &[])]);
    let tasks = queued(&project);
    assert_eq!(tasks.len(),3);
    assert_eq!(tasks[1][6],"1");
    assert_eq!(tasks[2][6],"1");
    let db = rusqlite::Connection::open(project.join(".entomatica/board.sqlite3")).unwrap();
    let n: u32 = db.query_row("SELECT count(*) FROM facts WHERE key='plan.memory' AND json_extract(value,'$.per_task_mib')=1024", [], |r| r.get(0)).unwrap();
    assert_eq!(n,3);
}

// The plan-first instructions once showed steps with resources that the plan did not declare.
#[test]
fn an_undeclared_resource_limits_nothing_and_the_preview_says_so() {
    let (_temp, project) = board_with(&json!({
        "v": 1, "name": "Ship it", "review": "model", "provider": "claude", "resources": { "disk": 1 },
        "steps": [
            { "id": "one", "title": "One", "goal": "Begin", "resources": ["gpu", "disk"] },
            { "id": "two", "title": "Two", "goal": "Go on", "resources": ["gpu"] },
            { "id": "three", "title": "Three", "goal": "Finish", "resources": ["disk"] }
        ]
    }));
    let shown = said(&project, &["plans", "preview", "ship.plan.json"]);
    assert!(shown.contains("No limit for: gpu."), "{shown}");
    let plan: serde_json::Value = serde_json::from_str(&said(&project, &["plans", "preview", "ship.plan.json", "--json"])).unwrap();
    assert_eq!(plan["waves"], json!([["one", "two"], ["three"]]));
    said(&project, &["plans", "run", &approved(&project, &[])]);
    assert_eq!(queued(&project).len(), 3);
}

#[test]
fn large_inputs_and_expansion() {
    let paths = (0..110).map(|i| format!("src/item-{i}")).collect::<Vec<_>>();
    let mut steps = (0..50).map(|i| json!({"id":format!("s{i}"),"title":"Task","goal":"Work"})).collect::<Vec<_>>();
    steps[0]["reads"] = json!(paths);
    let mut raw = json!({"v":2,"name":"Large","review":"model","permission":"edits",
                         "reusable":true,"inputs":{},"steps":steps});
    assert!(parse(&raw.to_string()).is_ok());
    raw["memory"] = json!({"reserve_mib": 1,"per_task_mib": 0});
    assert!(parse(&raw.to_string()).is_err());
    let (_temp, project) = board_with(&json!({
        "v":1,"name":"Batch","review":"model","max_running":1,
        "vars":{"items":(0..110).map(|n|n.to_string()).collect::<Vec<_>>().join(",")},
        "steps":[{"id":"work","title":"Work {{item}}","goal":"Handle {{item}}","each":"items"}]
    }));
    let result: serde_json::Value = serde_json::from_str(&said(&project, &["plans","preview","ship.plan.json","--json"])).unwrap();
    assert_eq!(result["waves"].as_array().unwrap().len(),110);
}

#[test]
fn a_plan_is_run_a_second_time_only_when_that_is_asked_for() {
    let (_temp, project) = board_with(&json!({
        "v": 1, "name": "Ship it", "review": "model", "provider": "claude",
        "steps": [{ "id": "one", "title": "One", "goal": "Begin" }]
    }));
    let snapshot = approved(&project, &[]);
    said(&project, &["plans", "run", &snapshot]);
    let why = refused(&project, &["plans", "run", &snapshot]);
    assert!(why.contains("#1") && why.contains("--again"), "{why}");
    let approval: serde_json::Value = serde_json::from_str(&said(&project, &["plans", "approve", "ship.plan.json", "--json"])).unwrap();
    assert_eq!(approval["ran"], json!([1]));
    assert_eq!(queued(&project).len(), 1);
    said(&project, &["plans", "run", &snapshot, "--again"]);
    assert_eq!(queued(&project).len(), 2);
}
