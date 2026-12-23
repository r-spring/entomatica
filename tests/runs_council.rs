//! Governed runs (F73-F76, F111, F112, F114) and the milestone council (F113), run against the
//! library crate on throwaway SQLite files. No board, provider, network or editor.

use entomatica::{council, runs};

use entomatica::vault::sha256_hex;
use runs::*;
use std::path::Path;

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn scratch(prefix: &str) -> tempfile::TempDir {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    tempfile::Builder::new().prefix(prefix).tempdir_in(scratch).unwrap()
}

fn plan(watchers: bool) -> PlanApproval {
    PlanApproval {
        caps: Caps { max_open: 6, max_total: 8, max_depth: 2, max_running: 2 },
        checks: vec!["test".into()],
        allow: vec!["git merge".into()],
        deny: vec!["git push".into()],
        watchers: WatcherPolicy { enabled: watchers, pending_threshold: 2, max_watchers: 1, per_watcher_cap: 2 },
    }
}

fn worker(card: i64) -> TaskSpec {
    TaskSpec { card, parent: 1, role: Role::Worker, permission: "default".into(), branch: Some(format!("entomatica/{card}")), worktree: Some(format!("wt/{card}")) }
}

fn approved_run(conn: &rusqlite::Connection, watchers: bool) -> i64 {
    let id = create_run(conn, 1, "Run", Some("profile:standard")).unwrap();
    approve_plan(conn, id, None, &plan(watchers)).unwrap();
    id
}

#[test]
fn approval_is_user_only_and_lifecycle_keeps_branches() {
    let dir = scratch("runs-life");
    let conn = open(dir.path()).unwrap();
    let id = create_run(&conn, 1, "Run", None).unwrap();
    // Nothing runs before Robert approves, and no card can approve.
    assert!(add_task(&conn, id, &worker(2)).unwrap_err().to_string().contains("no approved plan"));
    assert!(approve_plan(&conn, id, Some(1), &plan(false)).unwrap_err().to_string().contains("Only Robert"));
    approve_plan(&conn, id, None, &plan(false)).unwrap();
    assert_eq!(run(&conn, id).unwrap().state, RunState::Active);
    assert!(!run(&conn, id).unwrap().plan.unwrap().watchers.enabled);

    add_task(&conn, id, &worker(2)).unwrap();
    add_task(&conn, id, &worker(3)).unwrap();
    set_task_state(&conn, id, 2, TaskState::Running).unwrap();
    set_task_state(&conn, id, 3, TaskState::Running).unwrap();
    add_task(&conn, id, &worker(4)).unwrap();
    assert!(set_task_state(&conn, id, 4, TaskState::Running).unwrap_err().to_string().contains("max_running"));
    let deep = TaskSpec { parent: 2, ..worker(5) };
    add_task(&conn, id, &deep).unwrap();
    assert!(add_task(&conn, id, &TaskSpec { parent: 5, ..worker(6) }).unwrap_err().to_string().contains("max_depth"));

    pause(&conn, id).unwrap();
    assert!(add_task(&conn, id, &worker(7)).unwrap_err().to_string().contains("paused"));
    assert!(resume(&conn, id, Some(2)).is_err());
    resume(&conn, id, None).unwrap();
    let stopped = stop(&conn, id).unwrap();
    assert_eq!(stopped.interrupted, vec![2, 3]);
    assert!(archive(&conn, id, Some(1)).is_err());
    archive(&conn, id, None).unwrap();
    let t = task(&conn, id, 2).unwrap();
    assert_eq!((t.branch.as_deref(), t.worktree.as_deref(), t.state.as_str()), (Some("entomatica/2"), Some("wt/2"), "interrupted"));
    // The store itself refuses dropping a branch or a task.
    assert!(conn.execute("UPDATE run_task SET branch = NULL WHERE card = 2", []).is_err());
    assert!(conn.execute("DELETE FROM run_task WHERE card = 2", []).is_err());
    assert!(conn.execute("DELETE FROM run_journal", []).is_err());
    let rep = report(&conn, id).unwrap();
    assert_eq!(rep.tasks.len(), 5);
    assert!(rep.journal_entries >= 6);
}

#[test]
fn watchers_are_opt_in_and_suspend_on_stop_and_interruption() {
    let dir = scratch("runs-watch");
    let conn = open(dir.path()).unwrap();
    let off = approved_run(&conn, false);
    for c in 2..=4 {
        add_task(&conn, off, &worker(c)).unwrap();
    }
    assert!(watcher_trigger_spec(&conn, off, &[2, 3, 4], "brief").unwrap().is_none());

    let on = create_run(&conn, 10, "Watched", None).unwrap();
    approve_plan(&conn, on, None, &plan(true)).unwrap();
    for c in 12..=14 {
        add_task(&conn, on, &TaskSpec { parent: 10, ..worker(c) }).unwrap();
    }
    // At the threshold (or with duplicate ids) nothing opens; above it a visible spec within per_watcher_cap.
    assert!(watcher_trigger_spec(&conn, on, &[12, 13], "x").unwrap().is_none());
    assert!(watcher_trigger_spec(&conn, on, &[12, 12, 12], "x").unwrap().is_none());
    let brief = "---\nname: pressure-watcher\n---\nReview the cards.";
    let spec = watcher_trigger_spec(&conn, on, &[12, 13, 14], brief).unwrap().unwrap();
    assert_eq!((spec.cards.clone(), spec.visible, spec.root), (vec![12, 13], true, 10));
    assert!(spec.prompt.starts_with("Review the cards.") && spec.prompt.contains("- Cards: 12, 13") && spec.prompt.contains("deny: git push"));
    assert!(!spec.prompt.contains("name: pressure-watcher"));
    assert!(assign_watcher(&conn, on, 20, "default", &[12, 13, 14]).is_err());
    assign_watcher(&conn, on, 20, "default", &spec.cards).unwrap();
    assert_eq!(task(&conn, on, 12).unwrap().watched_by, Some(20));
    // max_watchers is 1.
    assert!(watcher_trigger_spec(&conn, on, &[14, 14, 14], "x").unwrap().is_none());

    // An interrupted watcher (reload without its session) returns its cards and suspends watchers.
    set_task_state(&conn, on, 20, TaskState::Running).unwrap();
    let rec = recover_on_reload(&conn, on, &[10]).unwrap();
    assert_eq!((rec.interrupted, rec.returned_to_root.clone(), rec.watchers_suspended), (vec![20], vec![12, 13], true));
    assert!(task(&conn, on, 12).unwrap().watched_by.is_none());
    assert!(run(&conn, on).unwrap().watchers_suspended);
    set_task_state(&conn, on, 20, TaskState::Cancelled).unwrap();
    assert!(watcher_trigger_spec(&conn, on, &[12, 13, 14], "x").unwrap().is_none());
    // Plan approval is unchanged by recovery; stop then Robert's resume lifts the suspension.
    assert_eq!(run(&conn, on).unwrap().state, RunState::Active);
    stop(&conn, on).unwrap();
    resume(&conn, on, None).unwrap();
    assert!(watcher_trigger_spec(&conn, on, &[12, 13, 14], "").unwrap().unwrap().prompt.contains("Supervise only"));
}

#[test]
fn standing_roles_leases_submissions_and_ops() {
    let dir = scratch("runs-gov");
    let conn = open(dir.path()).unwrap();
    let id = approved_run(&conn, false);
    assert_eq!(run(&conn, id).unwrap().profile.as_deref(), Some("profile:standard"));
    assert!(role_spec(Role::Judge).waits_on_board && role_spec(Role::Scribe).waits_on_board);
    let judge = TaskSpec { role: Role::Judge, ..worker(2) };
    add_task(&conn, id, &judge).unwrap();
    assert!(add_task(&conn, id, &TaskSpec { role: Role::Judge, ..worker(3) }).unwrap_err().to_string().contains("already stands"));
    let research = TaskSpec { role: Role::Research, ..worker(3) };
    assert!(add_task(&conn, id, &research).unwrap_err().to_string().contains("read-only"));
    add_task(&conn, id, &TaskSpec { permission: "plan".into(), ..research }).unwrap();
    add_task(&conn, id, &worker(4)).unwrap();
    add_task(&conn, id, &worker(5)).unwrap();

    let res = assignment_resource(4);
    let l = acquire_lease(&conn, id, 4, &res, 60, 1000).unwrap();
    assert_eq!(l.expires, 1060);
    assert!(acquire_lease(&conn, id, 5, &res, 60, 1030).unwrap_err().to_string().contains("leased by card 4"));
    assert!(heartbeat(&conn, &res, 5, 60, 1030).is_err());
    assert_eq!(heartbeat(&conn, &res, 4, 60, 1030).unwrap().expires, 1090);
    assert!(heartbeat(&conn, &res, 4, 60, 1100).unwrap_err().to_string().contains("expired"));
    assert_eq!(acquire_lease(&conn, id, 5, &res, 60, 1100).unwrap().card, 5);
    assert!(release_lease(&conn, &res, 4).is_err());
    release_lease(&conn, &res, 5).unwrap();
    acquire_lease(&conn, id, 4, "file:src/a.rs", 10, 2000).unwrap();
    assert_eq!(expire_leases(&conn, 2010).unwrap().len(), 1);

    let sub = Submission { commit_sha: A.into(), files: vec!["src/a.rs".into()], summary: "did a".into(), submitted_at: 5 };
    assert!(submit(&conn, id, 4, &sub).unwrap_err().to_string().contains("no assignment"));
    assign(&conn, id, 4, &Assignment { goal: "a".into(), files: vec!["src/".into()], acceptance: vec!["test".into()] }).unwrap();
    assert!(submit(&conn, id, 4, &Submission { files: vec!["docs/x.md".into()], ..sub.clone() }).is_err());
    assert!(submit(&conn, id, 4, &Submission { commit_sha: "abc".into(), ..sub.clone() }).is_err());
    submit(&conn, id, 4, &sub).unwrap();
    assert_eq!(task(&conn, id, 4).unwrap().state, "review");
    assert_eq!(submissions(&conn, id).unwrap()[0].commit_sha, A);

    let op = begin_op(&conn, id, "integrate", "{\"card\":4}").unwrap();
    assert_eq!(recover_on_reload(&conn, id, &[1]).unwrap().pending_ops[0].id, op);
    complete_op(&conn, op).unwrap();
    assert!(fail_op(&conn, op, "again").is_err());
    let op2 = begin_op(&conn, id, "integrate", "{}").unwrap();
    fail_op(&conn, op2, "conflict").unwrap();
    assert!(pending_ops(&conn, id).unwrap().is_empty());
    pause(&conn, id).unwrap();
    assert!(begin_op(&conn, id, "integrate", "{}").is_err());
    assert!(acquire_lease(&conn, id, 4, "x", 10, 1).is_err());
}

#[test]
fn readiness_gate_council_and_evidence() {
    let dir = scratch("runs-ready");
    let conn = open(dir.path()).unwrap();
    let id = approved_run(&conn, false);
    add_task(&conn, id, &worker(2)).unwrap();
    assign(&conn, id, 2, &Assignment { goal: "g".into(), ..Default::default() }).unwrap();
    submit(&conn, id, 2, &Submission { commit_sha: A.into(), files: vec!["a.txt".into()], summary: "s".into(), submitted_at: 1 }).unwrap();
    let input = ReadinessInput { card: 2, commit_sha: A.into(), clean: true, push: false, caller: None, now: 0 };
    let r = readiness(&conn, id, &input).unwrap();
    assert!(!r.ready && r.blockers.iter().any(|b| b.contains("check test has not run")), "{:?}", r.blockers);
    record_check(&conn, id, 2, "test", B, true).unwrap();
    record_check(&conn, id, 2, "test", A, false).unwrap();
    assert!(readiness(&conn, id, &input).unwrap().blockers.iter().any(|b| b.contains("failed")));
    assert!(record_check(&conn, id, 2, "lint", A, true).is_err());
    record_check(&conn, id, 2, "test", A, true).unwrap();
    let r = readiness(&conn, id, &input).unwrap();
    assert!(r.ready && !r.push && r.council.is_none(), "{:?}", r.blockers);
    let dirty = readiness(&conn, id, &ReadinessInput { clean: false, push: true, caller: Some(2), ..input.clone() }).unwrap();
    assert!(!dirty.ready && !dirty.push && dirty.blockers.len() == 2, "{:?}", dirty.blockers);
    assert!(readiness(&conn, id, &ReadinessInput { push: true, ..input.clone() }).unwrap().push);
    // A conflicting lease blocks readiness until released or expired.
    add_task(&conn, id, &worker(3)).unwrap();
    acquire_lease(&conn, id, 3, &assignment_resource(2), 60, 10).unwrap();
    assert!(readiness(&conn, id, &ReadinessInput { now: 20, ..input.clone() }).unwrap().blockers.iter().any(|b| b.contains("holds lease")));
    release_lease(&conn, &assignment_resource(2), 3).unwrap();
    set_task_state(&conn, id, 3, TaskState::Done).unwrap();
    // The root is not ready while a child is open.
    let root = readiness(&conn, id, &ReadinessInput { card: 1, ..input.clone() }).unwrap();
    assert!(root.blockers.iter().any(|b| b.contains("still open")));

    // Council: configured by Robert only; stale digests refused; deterministic reconciliation.
    let m = |id: &str, required: bool| council::Member {
        id: id.into(), role: "reviewer".into(), provider: "claude".into(), model: "opus".into(), effort: "high".into(), weight: 1, required,
    };
    assert!(council::save_members(&conn, id, Some(1), &[m("a", true)]).is_err());
    council::save_members(&conn, id, None, &[m("a", true), m("b", true), m("c", false)]).unwrap();
    let old = council::build_package(&conn, id, B, "old diff", &[("log", b"x")], sha256_hex).unwrap();
    let pkg = council::build_package(&conn, id, A, "diff", &[("log", b"x"), ("checks", b"ok")], sha256_hex).unwrap();
    assert_ne!(old.digest, pkg.digest);
    assert_eq!(pkg.digest.len(), 64);
    assert!(council::judge(&conn, id, "a", &old.digest, council::Verdict::Pass, "ok").unwrap_err().to_string().contains("Stale"));
    let tasks = council::member_task_specs(&conn, id).unwrap();
    assert!(tasks.len() == 3 && tasks.iter().all(|t| t.permission == "plan" && t.visible && t.package_digest == pkg.digest));
    council::judge(&conn, id, "a", &pkg.digest, council::Verdict::Pass, "fine").unwrap();
    assert!(council::judge(&conn, id, "a", &pkg.digest, council::Verdict::Fail, "again").is_err());
    let o = council::reconcile(&conn, id).unwrap();
    assert_eq!((o.verdict, o.pending.clone()), (None, vec!["b".to_string()]));
    assert!(readiness(&conn, id, &input).unwrap().blockers.iter().any(|b| b.contains("pending")));
    council::judge(&conn, id, "b", &pkg.digest, council::Verdict::Pass, "fine").unwrap();
    council::judge(&conn, id, "c", &pkg.digest, council::Verdict::Concerns, "naming").unwrap();
    assert_eq!(council::reconcile(&conn, id).unwrap().verdict, Some(council::Verdict::Concerns));
    assert!(!readiness(&conn, id, &input).unwrap().ready);
    assert!(council::override_verdict(&conn, id, Some(2), &pkg.digest, "ship").is_err());
    council::override_verdict(&conn, id, None, &pkg.digest, "naming is fine").unwrap();
    let o = council::reconcile(&conn, id).unwrap();
    assert!(o.overridden && o.verdict == Some(council::Verdict::Pass));
    assert!(readiness(&conn, id, &input).unwrap().ready);
    // A required member's fail blocks a fresh package.
    let next = council::build_package(&conn, id, A, "diff 2", &[], sha256_hex).unwrap();
    council::judge(&conn, id, "a", &next.digest, council::Verdict::Pass, "ok").unwrap();
    council::judge(&conn, id, "b", &next.digest, council::Verdict::Fail, "broken").unwrap();
    assert_eq!(council::reconcile(&conn, id).unwrap().verdict, Some(council::Verdict::Fail));

    // Evidence: hashes match, traversal and absolute paths refused, never overwritten.
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("logs")).unwrap();
    std::fs::write(src.join("logs/check.log"), b"ok\n").unwrap();
    std::fs::write(dir.path().join("secret.txt"), b"no").unwrap();
    let out = dir.path().join("out");
    assert!(export_evidence(&conn, id, &src, &["../secret.txt"], &out, sha256_hex).is_err());
    let abs = dir.path().join("secret.txt");
    assert!(export_evidence(&conn, id, &src, &[abs.to_str().unwrap()], &out, sha256_hex).is_err());
    let man = export_evidence(&conn, id, &src, &["logs/check.log"], &out, sha256_hex).unwrap();
    assert_eq!(man.artifacts[0].path, "logs/check.log");
    assert_eq!(man.artifacts[0].sha256, sha256_hex(b"ok\n"));
    assert_eq!(std::fs::read(out.join("artifacts/logs/check.log")).unwrap(), b"ok\n");
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(json["artifacts"][0]["sha256"], sha256_hex(b"ok\n"));
    assert!(json["roles"].as_array().unwrap().iter().any(|r| r["role"] == "worker" && r["submissions"] == 1));
    assert!(export_evidence(&conn, id, &src, &["logs/check.log"], &out, sha256_hex).is_err());
}

#[test]
fn wave2_security_and_state_regressions() {
    let dir = scratch("runs-wave2");
    let conn = open(dir.path()).unwrap();
    let id = approved_run(&conn, true);
    add_task(&conn, id, &worker(2)).unwrap();
    add_task(&conn, id, &worker(3)).unwrap();
    add_task(&conn, id, &worker(4)).unwrap();

    // run_for_card_checked returns Some/None and fails closed on SQL error.
    assert_eq!(run_for_card_checked(&conn, 2).unwrap(), Some(id));
    assert_eq!(run_for_card_checked(&conn, 999).unwrap(), None);
    let empty_db = rusqlite::Connection::open_in_memory().unwrap();
    assert!(run_for_card_checked(&empty_db, 2).is_err());

    // Lease takeover blocks expired owner's heartbeat and release; TTL saturates.
    let res = "file:src/shared.rs";
    acquire_lease(&conn, id, 2, res, 10, 100).unwrap();
    assert_eq!(heartbeat(&conn, res, 2, i64::MAX, 105).unwrap().expires, i64::MAX);
    // Force expiry and let card 3 take over.
    conn.execute("UPDATE run_lease SET expires = 109 WHERE resource = ?1", [res]).unwrap();
    assert_eq!(acquire_lease(&conn, id, 3, res, 60, 110).unwrap().card, 3);
    assert!(heartbeat(&conn, res, 2, 60, 115).is_err());
    assert!(release_lease(&conn, res, 2).is_err());
    assert_eq!(lease(&conn, res).unwrap().unwrap().card, 3);

    // safe_rel blocks .git, .entomatica, .entomatical, control chars, and Windows reserved names.
    for bad in [
        ".git/config",
        ".entomatica/runs.sqlite3",
        ".entomatical/board.sqlite3",
        "dir/con.txt",
        "aux",
        "nul.log",
        "bad\nname",
        "bad\tname",
    ] {
        assert!(
            assign(&conn, id, 2, &Assignment { goal: "g".into(), files: vec![bad.into()], acceptance: vec![] }).is_err(),
            "assign should reject {bad:?}"
        );
    }
    assign(&conn, id, 2, &Assignment { goal: "g".into(), files: vec![], acceptance: vec![] }).unwrap();
    for bad in [".git/config", ".entomatica/runs.sqlite3", ".entomatical/board.sqlite3", "con.rs"] {
        assert!(
            submit(&conn, id, 2, &Submission { commit_sha: A.into(), files: vec![bad.into()], summary: "s".into(), submitted_at: 1 }).is_err(),
            "submit should reject {bad:?}"
        );
    }

    // export_evidence blocks internal dirs, overlapping out_dir, and overwriting existing artifacts.
    let base = dir.path().join("base");
    std::fs::create_dir_all(base.join(".git")).unwrap();
    std::fs::create_dir_all(base.join(".entomatica")).unwrap();
    std::fs::create_dir_all(base.join(".entomatical")).unwrap();
    std::fs::write(base.join(".git/config"), b"x").unwrap();
    std::fs::write(base.join(".entomatica/runs.sqlite3"), b"x").unwrap();
    std::fs::write(base.join(".entomatical/board.sqlite3"), b"x").unwrap();
    std::fs::write(base.join("ok.txt"), b"ok").unwrap();
    let out = dir.path().join("ev-out");
    for bad in [".git/config", ".entomatica/runs.sqlite3", ".entomatical/board.sqlite3"] {
        assert!(export_evidence(&conn, id, &base, &[bad], &out, sha256_hex).is_err(), "export should reject {bad:?}");
    }
    assert!(export_evidence(&conn, id, &base, &["ok.txt"], &base.join("sub"), sha256_hex).is_err());
    assert!(export_evidence(&conn, id, &base, &["ok.txt"], &base, sha256_hex).is_err());
    assert!(export_evidence(&conn, id, &base, &["ok.txt"], dir.path(), sha256_hex).is_err());
    // Pre-existing artifact without manifest.json must not be overwritten.
    std::fs::create_dir_all(out.join("artifacts")).unwrap();
    std::fs::write(out.join("artifacts/ok.txt"), b"keep").unwrap();
    assert!(export_evidence(&conn, id, &base, &["ok.txt"], &out, sha256_hex).is_err());
    assert_eq!(std::fs::read(out.join("artifacts/ok.txt")).unwrap(), b"keep");

    // watcher_trigger_spec only counts direct children of root (parent == root).
    add_task(&conn, id, &TaskSpec { parent: 2, ..worker(5) }).unwrap();
    set_task_state(&conn, id, 4, TaskState::Done).unwrap();
    // Only workers 2 and 3 are direct children of root (threshold is 2, needs > 2); worker 5 is under 2.
    assert!(watcher_trigger_spec(&conn, id, &[2, 3, 5], "b").unwrap().is_none());

    // Council guards: nonexistent run, evidence_digest validation, preemptive override refused,
    // save_members blocked when judgments exist, council_override UPDATE trigger, journal entries.
    let m = |mid: &str, required: bool, weight: u32| council::Member {
        id: mid.into(), role: "reviewer".into(), provider: "claude".into(), model: "opus".into(), effort: "high".into(), weight, required,
    };
    assert!(council::save_members(&conn, 9999, None, &[m("a", true, 1)]).is_err());
    assert!(council::evidence_digest(&[("a\tb", b"1")], sha256_hex).is_err());
    assert!(council::evidence_digest(&[("a\nb", b"1")], sha256_hex).is_err());
    assert!(council::evidence_digest(&[("dup", b"1"), ("dup", b"2")], sha256_hex).is_err());

    council::save_members(&conn, id, None, &[m("a", true, u32::MAX), m("b", true, 2)]).unwrap();
    let pkg = council::build_package(&conn, id, A, "diff", &[("log", b"x")], sha256_hex).unwrap();
    // Pending override is refused.
    assert!(council::override_verdict(&conn, id, None, &pkg.digest, "preemptive").is_err());
    council::judge(&conn, id, "a", &pkg.digest, council::Verdict::Pass, "ok").unwrap();
    // save_members refuses changing members while current package has judgments.
    assert!(council::save_members(&conn, id, None, &[m("a", true, 1)]).is_err());
    // Saturating weight sum on reconcile.
    assert_eq!(council::reconcile(&conn, id).unwrap().total_weight, u32::MAX);
    assert_eq!(council::reconcile(&conn, id).unwrap().pass_weight, u32::MAX);
    council::judge(&conn, id, "b", &pkg.digest, council::Verdict::Fail, "nope").unwrap();
    council::override_verdict(&conn, id, None, &pkg.digest, "accepted risk").unwrap();
    // Second override refused.
    assert!(council::override_verdict(&conn, id, None, &pkg.digest, "different reason").is_err());
    // UPDATE trigger refuses modifying override reason.
    assert!(conn.execute("UPDATE council_override SET reason = 'rewritten' WHERE run = ?1", [id]).is_err());
    // All council mutations wrote run_journal entries.
    let council_logs: u32 = conn
        .query_row("SELECT COUNT(*) FROM run_journal WHERE run = ?1 AND event = 'council'", [id], |r| r.get(0))
        .unwrap();
    assert_eq!(council_logs, 5); // save, package, judge a, judge b, override

    // Terminal state guards: readiness blocks cancelled card; set_task_state blocks done mutations;
    // recover_on_reload does not revive on stopped run; archived run blocks task mutations.
    set_task_state(&conn, id, 3, TaskState::Cancelled).unwrap();
    let r = readiness(&conn, id, &ReadinessInput { card: 3, commit_sha: A.into(), clean: true, push: false, caller: None, now: 0 }).unwrap();
    assert!(!r.ready && r.blockers.iter().any(|b| b.contains("cancelled")));
    assert!(set_task_state(&conn, id, 4, TaskState::Running).is_err()); // card 4 is done
    set_task_state(&conn, id, 2, TaskState::Running).unwrap();
    stop(&conn, id).unwrap();
    let rec = recover_on_reload(&conn, id, &[1, 2]).unwrap();
    assert!(rec.revived.is_empty());
    assert_eq!(task(&conn, id, 2).unwrap().state, "interrupted");
    archive(&conn, id, None).unwrap();
    assert!(set_task_state(&conn, id, 2, TaskState::Done).is_err());
}
