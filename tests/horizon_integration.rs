//! Hermetic end-to-end integration test for native LongHoriZen wiring in Entomatica.
//!
//! Uses disposable temp directories, synthetic 4-provider session logs (Claude, Codex,
//! Antigravity, Grok), and zero real provider spawns, network access, or Python subprocesses.

use rusqlite::{params, Connection};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");

struct Env {
    _root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
    horizon: PathBuf,
    user_home: PathBuf,
    codex_home: PathBuf,
}

impl Env {
    fn new() -> Self {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
        fs::create_dir_all(&scratch).unwrap();
        let root = tempfile::Builder::new()
            .prefix("horizon-it-")
            .tempdir_in(scratch)
            .unwrap();
        let project = root.path().join("repo");
        let home = root.path().join("em-home");
        let horizon = root.path().join("lh-dir");
        let user_home = root.path().join("user");
        let codex_home = user_home.join(".codex");
        for dir in [&project, &home, &horizon, &user_home, &codex_home] {
            fs::create_dir_all(dir).unwrap();
        }
        Self {
            _root: root,
            project,
            home,
            horizon,
            user_home,
            codex_home,
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(CLI);
        c.current_dir(&self.project)
            .env("ENTOMATICA_HOME", &self.home)
            .env("ENTOMATICA_HORIZON_DIR", &self.horizon)
            .env("HOME", &self.user_home)
            .env("USERPROFILE", &self.user_home)
            .env("CODEX_HOME", &self.codex_home)
            .env_remove("ENTOMATICA_PROJECT")
            .env_remove("ENTOMATICA_TASK")
            .env_remove("ENTOMATICA_ATTEMPT")
            .arg("--project")
            .arg(&self.project)
            .args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        c
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let out: Output = self.cmd(args).stdin(Stdio::null()).output().unwrap();
        assert!(
            out.status.success(),
            "command {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn run_err(&self, args: &[&str]) -> String {
        let out: Output = self.cmd(args).stdin(Stdio::null()).output().unwrap();
        assert!(
            !out.status.success(),
            "expected failure for {args:?}, got stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn board_db(&self) -> Connection {
        Connection::open(self.project.join(".entomatica").join("board.sqlite3")).unwrap()
    }

    fn git_ok(&self, args: &[&str]) {
        let mut c = Command::new("git");
        c.current_dir(&self.project).args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        let out = c.stdin(Stdio::null()).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn encode_cwd_dash(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.chars()
        .map(|ch| match ch {
            ':' | '\\' | '/' => '-',
            other => other,
        })
        .collect()
}

fn add_task(env: &Env, provider: &str, model: &str, effort: &str, prompt: &str, isolated: bool) -> u32 {
    let mut args = vec![
        "add",
        "--provider",
        provider,
        "--model",
        model,
        "--effort",
        effort,
        "--prompt",
        prompt,
    ];
    if isolated {
        args.push("--worktree");
    }
    let out = env.run_ok(&args);
    let id_token = out
        .split_whitespace()
        .find(|w| w.starts_with('#'))
        .expect("add should print #ID");
    id_token[1..].trim_end_matches(|c: char| !c.is_ascii_digit()).parse().unwrap()
}

fn seed_task_session(env: &Env, id: u32, session_id: &str, turn_count: u32, state: &str) {
    let conn = env.board_db();
    conn.execute(
        "UPDATE tasks SET session=?1, state=?2, attempt=1 WHERE id=?3",
        params![session_id, state, id],
    )
    .unwrap();
    for i in 1..=turn_count {
        conn.execute(
            "INSERT INTO turns(task, attempt, at, prompt, reply, replied) VALUES (?1, 1, 1700000000 + ?2, 'step prompt', 'step reply', 1700000005 + ?2)",
            params![id, i64::from(i)],
        )
        .unwrap();
    }
}

fn find_receipt_for_task(horizon_dir: &Path, task_id: u32) -> (PathBuf, Value) {
    let outcomes = horizon_dir.join("outcomes");
    let suffix = format!("-{task_id}.json");
    let entries = fs::read_dir(&outcomes).expect("outcomes dir should exist");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("entomatica-") && name.ends_with(&suffix) {
            let text = fs::read_to_string(entry.path()).unwrap();
            let val: Value = serde_json::from_str(&text).unwrap();
            return (entry.path(), val);
        }
    }
    panic!("No entomatica-*.json receipt found for task #{task_id} in {}", outcomes.display());
}

#[test]
fn four_provider_receipts_discard_miss_cli_and_follow() {
    let env = Env::new();
    env.git_ok(&["init", "-b", "main"]);
    env.git_ok(&["config", "user.name", "Test User"]);
    env.git_ok(&["config", "user.email", "test@users.noreply.github.com"]);
    fs::write(env.project.join("README.md"), "hello\n").unwrap();
    env.git_ok(&["add", "README.md"]);
    env.git_ok(&["commit", "-m", "init"]);

    env.run_ok(&["init"]);

    // 1. Toggle auto-capture ON and verify status JSON.
    let status_before: Value =
        serde_json::from_str(&env.run_ok(&["horizon", "status", "--json"])).unwrap();
    assert_eq!(status_before["auto"], false);
    let toggled: Value =
        serde_json::from_str(&env.run_ok(&["horizon", "toggle", "--on", "--json"])).unwrap();
    assert_eq!(toggled["auto"], true);
    assert_eq!(toggled["enabled"], true);

    // 2. Check preview, queue, local commands.
    let prompt_file = env._root.path().join("draft.txt");
    fs::write(&prompt_file, "Validate schema compatibility for JSON records").unwrap();
    let preview_out: Value = serde_json::from_str(&env.run_ok(&[
        "horizon",
        "preview",
        "--prompt-file",
        prompt_file.to_str().unwrap(),
        "--json",
    ]))
    .unwrap();
    assert!(preview_out["plan"].is_string());
    assert!(preview_out["bucket"]["family"].is_string());

    let queue_out: Value = serde_json::from_str(&env.run_ok(&[
        "horizon",
        "queue",
        "--prompt-file",
        prompt_file.to_str().unwrap(),
        "--question",
        "Does strict validation catch missing fields?",
        "--request-id",
        "req-1",
        "--json",
    ]))
    .unwrap();
    assert!(Path::new(queue_out["queued"].as_str().unwrap()).is_file());

    let local_out: Value = serde_json::from_str(&env.run_ok(&[
        "horizon",
        "local",
        "--kind",
        "remaining",
        "--values",
        "10,3",
        "--preview",
        "7",
        "--request-id",
        "loc-1",
        "--json",
    ]))
    .unwrap();
    assert!(Path::new(local_out["saved"].as_str().unwrap()).is_file());

    // 3. Claude task with --pass + explicit attachment via `horizon attach`.
    let claude_id = add_task(
        &env,
        "claude",
        "claude-sonnet-4-5",
        "medium",
        "Validate schema compatibility for JSON records",
        false,
    );
    let claude_sid = "sess-claude-001";
    seed_task_session(&env, claude_id, claude_sid, 2, "review");
    let attached_prompt = env._root.path().join("attached.txt");
    fs::write(
        &attached_prompt,
        format!(
            "Validate schema compatibility for JSON records{}plan{}",
            longhorizen_embed::HORIZON_PREFIX,
            longhorizen_embed::HORIZON_SUFFIX
        ),
    )
    .unwrap();
    env.run_ok(&[
        "horizon",
        "attach",
        &claude_id.to_string(),
        "--prompt-file",
        attached_prompt.to_str().unwrap(),
        "--raw-json",
        r#"{"reuse":2}"#,
    ]);
    let claude_dir = env
        .user_home
        .join(".claude")
        .join("projects")
        .join(encode_cwd_dash(&env.project));
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join(format!("{claude_sid}.jsonl")),
        concat!(
            r#"{"message":{"id":"m1","model":"claude-sonnet-4-5","usage":{"input_tokens":100,"cache_creation_input_tokens":20,"cache_read_input_tokens":300,"output_tokens":50}}}"#,
            "\n",
            r#"{"message":{"id":"m2","model":"claude-sonnet-4-5","usage":{"input_tokens":80,"cache_creation_input_tokens":0,"cache_read_input_tokens":100,"output_tokens":40}}}"#,
            "\n"
        ),
    )
    .unwrap();
    // Mutually exclusive --pass and --miss must fail.
    let both_err = env.run_err(&["done", &claude_id.to_string(), "--pass", "--miss"]);
    assert!(both_err.contains("not both"), "unexpected err: {both_err}");
    env.run_ok(&[
        "done",
        &claude_id.to_string(),
        "--pass",
        "--evidence",
        "schema checks green",
    ]);

    let (_, claude_rec) = find_receipt_for_task(&env.horizon, claude_id);
    assert_eq!(claude_rec["tokens_measured"], 690);
    assert_eq!(claude_rec["fresh_tokens_measured"], 290);
    assert_eq!(claude_rec["served_model"], "claude-sonnet-4-5");
    assert_eq!(claude_rec["turns"], 2);
    assert_eq!(claude_rec["resolution"], "done");
    assert_eq!(claude_rec["human_review"]["verdict"], "pass");
    assert_eq!(claude_rec["reuse"], 2);

    // 4. Codex task with --miss.
    let codex_id = add_task(
        &env,
        "codex",
        "gpt-5-codex",
        "high",
        "Fix parser edge case in tokenizer",
        false,
    );
    let codex_sid = "sess-codex-002";
    seed_task_session(&env, codex_id, codex_sid, 3, "review");
    let codex_dir = env.codex_home.join("sessions").join("2026").join("12").join("23");
    fs::create_dir_all(&codex_dir).unwrap();
    fs::write(
        codex_dir.join(format!("rollout-2026-12-23-{codex_sid}.jsonl")),
        r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":500,"cached_input_tokens":200,"output_tokens":100,"total_tokens":600}}}}"#,
    )
    .unwrap();
    env.run_ok(&[
        "done",
        &codex_id.to_string(),
        "--miss",
        "--evidence",
        "missed empty input case",
    ]);

    let (_, codex_rec) = find_receipt_for_task(&env.horizon, codex_id);
    assert_eq!(codex_rec["tokens_measured"], 600);
    assert_eq!(codex_rec["fresh_tokens_measured"], 400);
    assert!(codex_rec["served_model"].is_null());
    assert_eq!(codex_rec["turns"], 3);
    assert_eq!(codex_rec["human_review"]["verdict"], "fail");

    // 5. Antigravity task (no verdict flag -> pending live review).
    let agy_id = add_task(
        &env,
        "antigravity",
        "gemini-2.5-pro",
        "medium",
        "Review diff for missing error handling",
        false,
    );
    let agy_sid = "sess-agy-003";
    seed_task_session(&env, agy_id, agy_sid, 1, "review");
    let agy_dir = env
        .user_home
        .join(".gemini")
        .join("antigravity")
        .join("brain")
        .join(agy_sid)
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&agy_dir).unwrap();
    fs::write(
        agy_dir.join("transcript.jsonl"),
        r#"{"step_index":1,"model":"gemini-2.5-pro","input_tokens":150,"cache_read_tokens":50,"output_tokens":25}"#,
    )
    .unwrap();
    env.run_ok(&["done", &agy_id.to_string()]);

    let (_, agy_rec) = find_receipt_for_task(&env.horizon, agy_id);
    assert_eq!(agy_rec["tokens_measured"], 225);
    assert_eq!(agy_rec["fresh_tokens_measured"], 175);
    assert_eq!(agy_rec["served_model"], "gemini-2.5-pro");
    assert_eq!(agy_rec["turns"], 1);
    assert!(agy_rec.get("human_review").is_none() || agy_rec["human_review"].is_null());

    // 6. Grok isolated worktree task -> `discard --miss` (Discard · Miss ingestion).
    let grok_id = add_task(
        &env,
        "grok",
        "grok-4",
        "medium",
        "Draft refactor plan for module",
        true,
    );
    let wt = env.project.join(".entomatica").join("worktrees").join(grok_id.to_string());
    let branch = format!("entomatica/{grok_id}");
    fs::create_dir_all(wt.parent().unwrap()).unwrap();
    env.git_ok(&["worktree", "add", "-b", &branch, wt.to_str().unwrap()]);
    let grok_sid = "sess-grok-004";
    seed_task_session(&env, grok_id, grok_sid, 4, "review");
    let grok_dir = env
        .user_home
        .join(".grok")
        .join("sessions")
        .join(encode_cwd_dash(&wt))
        .join(grok_sid);
    fs::create_dir_all(&grok_dir).unwrap();
    fs::write(
        grok_dir.join("usage.json"),
        r#"{"session":{"inputTokens":400,"cachedReadTokens":100,"outputTokens":100,"totalTokens":500,"primaryModelId":"grok-4"}}"#,
    )
    .unwrap();
    // Grok's hooks name updates.jsonl, which has no totals. Capture must read usage.json beside it.
    let updates = grok_dir.join("updates.jsonl");
    fs::write(&updates, "{}\n").unwrap();
    env.board_db()
        .execute(
            "INSERT INTO facts(task,key,value) VALUES(?1,'transcript.path',?2)",
            params![grok_id, updates.to_str().unwrap()],
        )
        .unwrap();
    env.run_ok(&[
        "discard",
        &grok_id.to_string(),
        "--miss",
        "--evidence",
        "wrong approach discarded",
    ]);
    assert!(!wt.exists(), "worktree should be removed after discard");

    let (_, grok_rec) = find_receipt_for_task(&env.horizon, grok_id);
    assert_eq!(grok_rec["tokens_measured"], 500);
    assert_eq!(grok_rec["fresh_tokens_measured"], 400);
    assert_eq!(grok_rec["served_model"], "grok-4");
    assert_eq!(grok_rec["turns"], 4);
    assert_eq!(grok_rec["resolution"], "discarded");
    assert_eq!(grok_rec["human_review"]["verdict"], "fail");

    // 7. Verify research.sqlite3 ingestion + catalog-v1.json refresh in-process (zero Python).
    let cat_path = env.horizon.join("catalog-v1.json");
    assert!(cat_path.is_file(), "catalog-v1.json must be written in-process");
    let cat: Value = serde_json::from_str(&fs::read_to_string(&cat_path).unwrap()).unwrap();
    assert_eq!(cat["version"], 1);
    assert!(cat["through"].as_i64().unwrap_or(0) > 0);
    assert!(env.horizon.join("research.sqlite3").is_file());

    // 8. Verify brief, pending --live, review, and suggest CLI verbs.
    let brief: Value = serde_json::from_str(&env.run_ok(&["horizon", "brief", "--json"])).unwrap();
    assert!(brief["through"].as_i64().unwrap_or(0) > 0);

    let pending: Value =
        serde_json::from_str(&env.run_ok(&["horizon", "pending", "--live", "--json"])).unwrap();
    let pending_arr = pending.as_array().expect("pending should be JSON array");
    assert_eq!(pending_arr.len(), 1, "only antigravity task without verdict should be pending: {pending}");
    let agy_seq = pending_arr[0]["seq"].as_i64().unwrap();
    env.run_ok(&[
        "horizon",
        "review",
        &agy_seq.to_string(),
        "pass",
        "--evidence",
        "manual review ok",
    ]);
    let pending_after: Value =
        serde_json::from_str(&env.run_ok(&["horizon", "pending", "--live", "--json"])).unwrap();
    assert_eq!(pending_after.as_array().unwrap().len(), 0);

    let suggest: Value = serde_json::from_str(&env.run_ok(&[
        "horizon",
        "suggest",
        "--family",
        "validation",
        "--complexity",
        "2",
        "--difficulty",
        "2",
        "--json",
    ]))
    .unwrap();
    assert_eq!(suggest["bucket"], "validation/2/2");

    // 9. Verify `follow` emits `{"type":"horizon","horizon": ...}` on startup.
    let mut feed = env
        .cmd(&["follow"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = feed.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let start = Instant::now();
    let mut found_horizon = None;
    let mut line = String::new();
    while start.elapsed() < Duration::from_secs(5) {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if v.get("type").and_then(Value::as_str) == Some("horizon") {
                found_horizon = Some(v);
                break;
            }
        }
    }
    drop(feed.stdin.take());
    let _ = feed.wait();
    let hf = found_horizon.expect("follow feed must emit horizon frame on startup");
    assert_eq!(hf["horizon"]["auto"], true);
    assert_eq!(hf["horizon"]["enabled"], true);
    assert_eq!(hf["horizon"]["catalog_fresh"], true);
}

#[test]
fn passive_telemetry_off_by_default_then_advise_control_insights_and_backfill() {
    let env = Env::new();
    // A repository of its own: without one, Finish below would act on the one these tests are in.
    env.git_ok(&["init", "-b", "main"]);
    env.git_ok(&["config", "user.name", "Test User"]);
    env.git_ok(&["config", "user.email", "test@users.noreply.github.com"]);
    fs::write(env.project.join("README.md"), "hello\n").unwrap();
    env.git_ok(&["add", "README.md"]);
    env.git_ok(&["commit", "-m", "init"]);
    env.run_ok(&["init"]);

    // 1. Default OFF: adding and completing a task writes zero telemetry or outcomes.
    let pre_id = add_task(
        &env,
        "claude",
        "opus",
        "high",
        "Validate schema rules across repo modules and verify tests pass",
        false,
    );
    seed_task_session(&env, pre_id, "sess-pre", 2, "review");
    env.run_ok(&["done", &pre_id.to_string()]);
    let tel_dir = env.horizon.join("telemetry");
    assert!(!tel_dir.exists(), "passive telemetry must stay off by default");

    // 2. Toggle ON: passive accumulation starts immediately.
    let toggled: Value =
        serde_json::from_str(&env.run_ok(&["horizon", "toggle", "--on", "--json"])).unwrap();
    assert_eq!(toggled["auto"], true);
    assert_eq!(toggled["auto_explicit"], true);
    assert_eq!(toggled["algo_policy"], "horizon-control-v1");

    // 3. Backfill picks up the previously settled task idempotently.
    let bf1: Value = serde_json::from_str(&env.run_ok(&["horizon", "backfill", "--json"])).unwrap();
    assert_eq!(bf1["captured"], 1);
    let bf2: Value = serde_json::from_str(&env.run_ok(&["horizon", "backfill", "--json"])).unwrap();
    assert_eq!(bf2["captured"], 0);
    assert_eq!(bf2["skipped"], 1);

    // 4. Queuing a new task while ON passively writes shadow prediction + task_queued telemetry.
    let active_id = add_task(
        &env,
        "codex",
        "gpt-6-luna",
        "low",
        "1. Audit multiple sources\n2. Reconcile mismatched keys\n3. Update schema\n4. Run cargo test",
        false,
    );
    let advice: Value = serde_json::from_str(&env.run_ok(&[
        "horizon",
        "advise",
        "--task",
        &active_id.to_string(),
        "--json",
    ]))
    .unwrap();
    assert_eq!(advice["policy"], "horizon-control-v1");
    assert_eq!(advice["horizon_class"], "long_horizon");
    assert_eq!(advice["queue_strategy"], "decompose_coordinator");
    assert_eq!(advice["checkpoint_turn_budget"], 4);

    // 5. Simulate 4 turns on active task -> deterministic control flags checkpoint_due.
    seed_task_session(&env, active_id, "sess-active", 4, "running");
    let controls: Value =
        serde_json::from_str(&env.run_ok(&["horizon", "control", "--json"])).unwrap();
    let arr = controls.as_array().expect("controls should be an array");
    let item = arr
        .iter()
        .find(|d| d["task_id"].as_u64() == Some(u64::from(active_id)))
        .expect("active task should have control directive");
    assert_eq!(item["signal"], "checkpoint_due");
    assert_eq!(item["checkpoint_due"], true);

    // 6. Settle with --pass and verify insights aggregate both tasks cleanly with zero PII.
    env.board_db()
        .execute("UPDATE tasks SET state='review' WHERE id=?1", [active_id])
        .unwrap();
    env.run_ok(&["done", &active_id.to_string(), "--pass"]);
    let insights: Value =
        serde_json::from_str(&env.run_ok(&["horizon", "insights", "--json"])).unwrap();
    assert_eq!(insights["insights"]["settled_episodes"], 2);
    assert_eq!(insights["insights"]["passes"], 1);
    assert_eq!(insights["insights"]["turn_4_plus_count"], 1);

    // 7. A grade given later lands on the settled record: nothing is counted twice, a change replaces it.
    let counts = || {
        let v: Value = serde_json::from_str(&env.run_ok(&["horizon", "insights", "--json"])).unwrap();
        let n = |k: &str| v["insights"][k].as_u64().unwrap();
        (n("settled_episodes"), n("passes"), n("misses"))
    };
    let pre = pre_id.to_string();
    env.run_ok(&["horizon", "grade", &pre, "pass"]);
    assert_eq!(counts(), (2, 2, 0));
    env.run_ok(&["horizon", "grade", &pre, "miss"]);
    assert_eq!(counts(), (2, 1, 1));
    assert_eq!(find_receipt_for_task(&env.horizon, pre_id).1["human_review"]["verdict"], "fail");
    let shown: Value = serde_json::from_str(&env.run_ok(&["show", &pre, "--json"])).unwrap();
    assert_eq!(shown["task"]["grade"], "fail");

    // 8. A task stopped before it was done is kept as interrupted, and its grade makes it count.
    let cut_id = add_task(&env, "claude", "opus", "high", "Rename one field", false);
    let cut = cut_id.to_string();
    seed_task_session(&env, cut_id, "sess-cut", 1, "review");
    env.board_db().execute("UPDATE tasks SET stopped=1 WHERE id=?1", [cut_id]).unwrap();
    assert!(env.run_err(&["horizon", "grade", &cut, "pass"]).contains("is not done"));
    env.run_ok(&["done", &cut]);
    assert_eq!(find_receipt_for_task(&env.horizon, cut_id).1["interrupted"], true);
    env.run_ok(&["horizon", "grade", &cut, "pass"]);
    let rec = find_receipt_for_task(&env.horizon, cut_id).1;
    assert_eq!((&rec["interrupted"], &rec["human_review"]["verdict"]), (&Value::Bool(false), &Value::from("pass")));
    assert_eq!(counts(), (3, 2, 1));
    let verdicts: Vec<String> = Connection::open(env.horizon.join("research.sqlite3")).unwrap()
        .prepare("SELECT kind || ' ' || json_extract(payload,'$.verdict') FROM events WHERE kind IN ('review','correct') ORDER BY seq").unwrap()
        .query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(verdicts, ["review pass", "review pass", "correct fail", "review pass"]);

    // 9. Finish stops an open session first. That does not make the finished work an interrupted one.
    let fin_id = add_task(&env, "claude", "opus", "high", "Rename one more field", true);
    let wt = env.project.join(".entomatica").join("worktrees").join(fin_id.to_string());
    fs::create_dir_all(wt.parent().unwrap()).unwrap();
    env.git_ok(&["worktree", "add", "-b", &format!("entomatica/{fin_id}"), wt.to_str().unwrap()]);
    seed_task_session(&env, fin_id, "sess-fin", 1, "review");
    env.board_db().execute("UPDATE tasks SET stopped=1 WHERE id=?1", [fin_id]).unwrap();
    // Its work is in main before Finish, which removes the folder. The size of the change is kept all the same.
    fs::write(wt.join("field.txt"), "one\ntwo\n").unwrap();
    env.git_ok(&["-C", wt.to_str().unwrap(), "add", "field.txt"]);
    env.git_ok(&["-C", wt.to_str().unwrap(), "commit", "-m", "Rename a field"]);
    env.git_ok(&["merge", "--ff-only", &format!("entomatica/{fin_id}")]);
    env.run_ok(&["finish", &fin_id.to_string(), "--pass"]);
    let settled = fs::read_dir(&tel_dir).unwrap().flatten()
        .flat_map(|e| fs::read_to_string(e.path()).unwrap().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>())
        .find(|v| v["event_kind"] == "task_settled" && v["task_id"] == fin_id).unwrap();
    assert_eq!((&settled["files_changed"], &settled["insertions"], &settled["deletions"]), (&Value::from(1), &Value::from(2), &Value::from(0)));
    let rec = find_receipt_for_task(&env.horizon, fin_id).1;
    assert_eq!((&rec["interrupted"], &rec["human_review"]["verdict"]), (&Value::Bool(false), &Value::from("pass")));
    assert_eq!(counts(), (4, 3, 1));

    // That task waits for GitHub's checks. This project has no remote, so asking says so and starts nothing.
    assert!(env.run_err(&["horizon", "checks"]).contains("no Git remote named origin"));

    // Confirm no raw prompt text leaked into telemetry JSONL.
    let mut all_text = String::new();
    for entry in fs::read_dir(&tel_dir).unwrap().flatten() {
        all_text.push_str(&fs::read_to_string(entry.path()).unwrap());
    }
    assert!(!all_text.contains("Audit multiple sources"));
    assert!(!all_text.contains("Validate schema rules"));
}
