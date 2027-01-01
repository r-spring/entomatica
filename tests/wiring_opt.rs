//! Wave 5 wiring and optimization, checked through the command itself on disposable boards:
//! transcript cards in `show --json` (F13, F204, F211, F42), billing at start (F217), the
//! repeating-call breaker (F185), Codex in WSL (F61, F186), scoped sub-agent hooks (F96), and the
//! board's write-ahead log, child query and bounded `show`. No provider is started: hooks are fed
//! by hand, and `__plan` only prints what a start would run. Every command runs without a console
//! window, with its per-user files in the test's own folder. Emails, if any, are example.com.

use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");

fn scratch(prefix: &str) -> tempfile::TempDir {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    tempfile::Builder::new().prefix(prefix).tempdir_in(scratch).unwrap()
}

fn project(temp: &tempfile::TempDir) -> PathBuf {
    let dir = temp.path().join("project");
    std::fs::create_dir(&dir).unwrap();
    dir
}

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(CLI);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.current_dir(dir)
        .env("ENTOMATICA_HOME", dir.parent().unwrap().join("home"))
        .env("ENTOMATICA_PROJECT", dir)
        .env_remove("ENTOMATICA_TASK")
        .env_remove("ENTOMATICA_ATTEMPT")
        .args(args);
    cmd
}

fn invoke(cmd: &mut Command, input: Option<&[u8]>) -> Output {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    {
        let mut to = child.stdin.take().unwrap();
        if let Some(bytes) = input {
            to.write_all(bytes).unwrap();
        }
    }
    child.wait_with_output().unwrap()
}

fn ok_with(dir: &Path, args: &[&str], input: Option<&[u8]>) -> String {
    let out = invoke(&mut command(dir, args), input);
    assert!(
        out.status.success(),
        "{args:?} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    ok_with(dir, args, None)
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

fn board(dir: &Path) -> Connection {
    Connection::open(dir.join(".entomatica").join("board.sqlite3")).unwrap()
}

fn count(db: &Connection, task: u32, kind: &str) -> i64 {
    db.query_row("SELECT count(*) FROM events WHERE task=?1 AND kind=?2", rusqlite::params![task, kind], |r| r.get(0))
        .unwrap()
}

fn set_fact(db: &Connection, task: u32, key: &str, value: &str) {
    db.execute(
        "INSERT INTO facts(task,key,value) VALUES (?1,?2,?3) ON CONFLICT(task,key) DO UPDATE SET value=excluded.value",
        rusqlite::params![task, key, value],
    )
    .unwrap();
}

// ---------------------------------------------------------------------------------------------
// 1. show --json: transcript cards beside, never over, the linked context

#[test]
fn show_json_fills_subagents_and_context_budget_without_touching_context() {
    let tmp = scratch("wire-show-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "--provider", "claude", "Parent"]);

    let transcript = tmp.path().join("session.jsonl");
    let lines = [
        json!({
            "type": "assistant",
            "timestamp": "2026-12-20T12:00:00Z",
            "message": {
                "role": "assistant",
                "usage": {"input_tokens": 150000, "context_window": 200000},
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_01",
                    "name": "Agent",
                    "input": {"subagent_type": "Explore", "description": "Inspect parser"}
                }]
            }
        }),
        json!({
            "type": "user",
            "timestamp": "2026-12-20T12:01:00Z",
            "message": {"role": "user", "content": "[Request interrupted by user for tool use]"}
        }),
    ];
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&transcript, &text).unwrap();
    // The agent's own record, beside the session's, is what puts it in the list.
    let agents = tmp.path().join("session").join("subagents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("agent-a1.meta.json"), json!({"agentType": "Explore", "description": "Inspect parser"}).to_string()).unwrap();
    std::fs::write(
        agents.join("agent-a1.jsonl"),
        format!("{}\n", json!({"type": "user", "timestamp": "2026-12-20T12:00:01Z", "message": {"role": "user", "content": "Inspect parser"}})),
    )
    .unwrap();

    let context = json!({"kind": "obsidian", "folder": "Vault", "note": "Plan.md"});
    {
        let db = board(&dir);
        set_fact(&db, 1, "transcript.path", &transcript.to_string_lossy());
        set_fact(&db, 1, "context", &context.to_string());
    }

    let shown = json_of(&ok(&dir, &["show", "1", "--json"]));
    let detail = &shown["detail"];
    assert_eq!(detail["context"], context, "the linked context is left as it was");
    let agents = detail["subagents"].as_array().expect("subagents");
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0]["role"], "Explore");
    assert!(agents[0]["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(agents[0]["state"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(agents[0]["steps"].is_u64());
    let budget = &detail["context_budget"];
    assert_eq!(budget["tokens"], 150000);
    assert_eq!(budget["limit"], 200000);
    assert_eq!(budget["percent"], 75);
    assert_eq!(budget["tier"], "warm");
    assert_eq!(budget["source"], "transcript");
    assert_eq!(detail["interrupt_marker"]["count"], 1);

    // The reader's place is kept, at the end of what it read.
    let db = board(&dir);
    let reader: String = db
        .query_row("SELECT value FROM facts WHERE task=1 AND key='transcript.reader'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(json_of(&reader)["offset"], text.len() as u64);

    // A task with no transcript gets no cards.
    ok(&dir, &["add", "Plain"]);
    let plain = json_of(&ok(&dir, &["show", "2", "--json"]));
    assert!(plain["detail"].get("subagents").is_none());
    assert!(plain["detail"].get("context_budget").is_none());
}

// ---------------------------------------------------------------------------------------------
// 2. billing at start

#[test]
fn billing_at_start_records_a_billing_note_only_for_a_failed_start() {
    let tmp = scratch("wire-billing-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "Task"]);

    // An exit as usual is never read, and a usage limit is not billing.
    let said = b"\x1b[31mError: HTTP 402 payment required\x1b[0m\r\n";
    assert_eq!(ok_with(&dir, &["__start-failed", "1", "--exit", "0"], Some(said)), "");
    assert_eq!(ok_with(&dir, &["__start-failed", "1", "--exit", "1"], Some(b"You've hit your usage limit\n")), "");
    assert_eq!(count(&board(&dir), 1, "billing"), 0);

    let line = ok_with(&dir, &["__start-failed", "1", "--exit", "1"], Some(said));
    assert!(line.contains("billing or subscription problem"), "{line}");
    assert!(!line.contains('\u{1b}'), "terminal escapes are taken out: {line:?}");
    let db = board(&dir);
    assert_eq!(count(&db, 1, "billing"), 1);
    let limit: String = db
        .query_row("SELECT value FROM facts WHERE task=1 AND key='limit'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(json_of(&limit)["kind"], "billing");
}

// ---------------------------------------------------------------------------------------------
// 3. the repeating-call breaker

fn hook(dir: &Path, event: &Value) {
    ok_with(
        dir,
        &["hook", "claude", "--task", "1", "--attempt", "1"],
        Some(event.to_string().as_bytes()),
    );
}

fn same_call(dir: &Path, times: usize) {
    let call = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "s1",
        "tool_name": "Bash",
        "tool_input": {"command": "ls"},
    });
    for _ in 0..times {
        hook(dir, &call);
    }
}

#[test]
fn repeat_stop_trips_only_when_the_preference_is_above_zero() {
    let tmp = scratch("wire-repeat-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "--provider", "claude", "Loop"]);
    board(&dir)
        .execute("UPDATE tasks SET state='running', attempt=1, began=unixepoch() WHERE id=1", [])
        .unwrap();

    // Unset: off, and nothing kept for it.
    same_call(&dir, 4);
    let db = board(&dir);
    assert_eq!(count(&db, 1, "paused_repeating"), 0);
    let kept: i64 = db
        .query_row("SELECT count(*) FROM facts WHERE task=1 AND key='repeat.window'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, 0);
    drop(db);

    // 0: still off.
    ok(&dir, &["pref", "ui.repeat_stop_after", "--value", "0"]);
    same_call(&dir, 4);
    assert_eq!(count(&board(&dir), 1, "paused_repeating"), 0);

    // 3: a prompt starts the count again, and the third identical call trips it, once.
    ok(&dir, &["pref", "ui.repeat_stop_after", "--value", "3"]);
    hook(&dir, &json!({"hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": "go"}));
    same_call(&dir, 2);
    assert_eq!(count(&board(&dir), 1, "paused_repeating"), 0);
    same_call(&dir, 1);
    let db = board(&dir);
    // Unowned session is auto-settled to Review by `ask_stop()` (18b6dfa), logging `paused_repeating`.
    assert_eq!(count(&db, 1, "paused_repeating"), 1);
    assert_eq!(count(&db, 1, "repeat_stop_failed"), 0);
    let line: String = db
        .query_row("SELECT data FROM events WHERE task=1 AND kind='paused_repeating'", [], |r| r.get(0))
        .unwrap();
    assert!(line.contains("Bash"), "{line}");
    let win: String = db
        .query_row("SELECT value FROM facts WHERE task=1 AND key='repeat.window'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(win, "[]");
    let state: String = db
        .query_row("SELECT state FROM tasks WHERE id=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "review");
}

// ---------------------------------------------------------------------------------------------
// 4. Codex in WSL

// A stand-in `codex` on PATH, never run: `__plan` only prints what a start would run.
fn fake_codex(tmp: &tempfile::TempDir) -> std::ffi::OsString {
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let file = bin.join(if cfg!(windows) { "codex.exe" } else { "codex" });
    std::fs::write(&file, b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
    std::env::join_paths(paths).unwrap()
}

fn plan(dir: &Path, path: &std::ffi::OsStr) -> Value {
    let out = invoke(command(dir, &["__plan", "1"]).env("PATH", path), None);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    json_of(&String::from_utf8(out.stdout).unwrap())
}

fn args_of(plan: &Value) -> Vec<String> {
    plan["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_owned()).collect()
}

#[test]
fn wsl_translation_only_when_the_preference_is_set() {
    let tmp = scratch("wire-wsl-");
    let dir = project(&tmp);
    let path = fake_codex(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "--provider", "codex", "--prompt", "Look at this\n[attached file: C:\\Users\\example\\shot.png]", "Codex"]);

    let native = plan(&dir, &path);
    let stem = |p: &Value| Path::new(p["program"].as_str().unwrap()).file_stem().unwrap().to_string_lossy().to_lowercase();
    assert_eq!(stem(&native), "codex");
    let args = args_of(&native);
    assert!(args.iter().any(|a| a.contains("C:\\Users\\example\\shot.png")), "{args:?}");
    assert!(!args.iter().any(|a| a.contains("/mnt/")), "{args:?}");
    assert!(!native["env"].as_array().unwrap().contains(&json!("WSLENV")));

    ok(&dir, &["pref", "ui.codex.wsl", "--value", "Ubuntu"]);
    let named = plan(&dir, &path);
    if cfg!(windows) {
        assert_eq!(stem(&named), "wsl");
        let args = args_of(&named);
        assert_eq!(&args[..2], ["-d", "Ubuntu"]);
        assert!(args.contains(&"--exec".to_owned()));
        assert!(args.iter().any(|a| a.contains("[attached file: /mnt/c/Users/example/shot.png]")), "{args:?}");
        assert!(args.iter().any(|a| a.contains("/mnt/") && a.contains("hook codex")), "{args:?}");
        assert!(named["env"].as_array().unwrap().contains(&json!("WSLENV")));

        ok(&dir, &["pref", "ui.codex.wsl", "--value", "true"]);
        let default = plan(&dir, &path);
        assert_eq!(stem(&default), "wsl");
        assert!(!args_of(&default).contains(&"-d".to_owned()));
    } else {
        // Elsewhere than Windows there is no WSL: Codex is started as before.
        assert_eq!(named, native);
    }

    ok(&dir, &["pref", "ui.codex.wsl", "--clear"]);
    assert_eq!(plan(&dir, &path), native);
}

// ---------------------------------------------------------------------------------------------
// 5. scoped sub-agent hooks

fn settings(dir: &Path) -> Value {
    json_of(&ok(dir, &["__plan", "1"]))["settings"]["hooks"].clone()
}

#[test]
fn subagent_hooks_only_when_the_project_keeps_roles() {
    let tmp = scratch("wire-roles-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "--provider", "claude", "Claude"]);

    let before = settings(&dir);
    assert_eq!(before["SubagentStart"].as_array().unwrap().len(), 1);
    assert_eq!(before["SubagentStop"].as_array().unwrap().len(), 1);
    assert!(!before.to_string().contains("subagent-brief"));

    let roles = dir.join(".entomatica").join("agents.json");
    std::fs::write(&roles, "[]").unwrap();
    assert_eq!(settings(&dir), before, "an empty roles file asks for nothing");

    std::fs::write(&roles, r#"[{"name":"en-fixer","prefix":"RESULT: ","max_lines":25}]"#).unwrap();
    let after = settings(&dir);
    let start = after["SubagentStart"].as_array().unwrap();
    let stop = after["SubagentStop"].as_array().unwrap();
    assert_eq!((start.len(), stop.len()), (2, 2));
    assert_eq!(start[0], before["SubagentStart"][0], "the board's own report stays");
    assert!(start[1].to_string().contains("subagent-brief"));
    assert!(stop[1].to_string().contains("receipt-gate"));
    for key in ["PostToolUse", "Stop", "UserPromptSubmit", "PreToolUse"] {
        assert_eq!(after[key], before[key]);
    }
}

// ---------------------------------------------------------------------------------------------
// 6. write-ahead log, children, bounded show

#[test]
fn wal_children_and_bounded_show_events() {
    let tmp = scratch("wire-wal-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "Parent"]);
    ok(&dir, &["add", "--parent", "1", "Kid A"]);
    ok(&dir, &["add", "Other"]);
    ok(&dir, &["add", "--parent", "1", "Kid B"]);

    let db = board(&dir);
    let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode.to_lowercase(), "wal");

    // A long history: what is there already and 400 events ten days old, then 30 in the last
    // minute, 5 of them errors.
    let now: i64 = db.query_row("SELECT unixepoch()", [], |r| r.get(0)).unwrap();
    db.execute("UPDATE events SET at=?1 WHERE task=1", [now - 20 * 86_400]).unwrap();
    for i in 0..400 {
        db.execute("INSERT INTO events(task,at,kind,data) VALUES (1,?1,'step',?2)", rusqlite::params![now - 10 * 86_400, i.to_string()])
            .unwrap();
    }
    for i in 0..30 {
        let kind = if i % 6 == 0 { "error" } else { "step" };
        db.execute("INSERT INTO events(task,at,kind,data) VALUES (1,?1,?2,?3)", rusqlite::params![now - 60, kind, format!("r{i}")])
            .unwrap();
    }
    let newest: i64 = db.query_row("SELECT max(id) FROM events WHERE task=1", [], |r| r.get(0)).unwrap();
    drop(db);

    let shown = json_of(&ok(&dir, &["show", "1", "--json"]));
    let events = shown["events"].as_array().unwrap();
    assert_eq!(events.len(), 15);
    assert_eq!(events.last().unwrap()["id"], newest);
    assert_eq!(events.first().unwrap()["data"], "r15");

    let strip = shown["detail"]["activity_strip"].as_array().unwrap();
    assert_eq!(strip.len(), 12, "older events still widen the strip to its twelve slots");
    let total: u64 = strip.iter().map(|b| b["count"].as_u64().unwrap()).sum();
    let errors: u64 = strip.iter().map(|b| b["errors"].as_u64().unwrap()).sum();
    assert_eq!((total, errors), (30, 5));
    for pair in strip.windows(2) {
        assert_eq!(pair[0]["end"], pair[1]["start"]);
    }

    let lanes = shown["detail"]["child_lanes"].as_array().unwrap();
    let ids: Vec<u64> = lanes.iter().map(|l| l["id"].as_u64().unwrap()).collect();
    assert_eq!(ids, [2, 4]);
    assert_eq!(lanes[0]["title"], "Kid A");
    assert_eq!(lanes[0]["group"], "queued");
}

// ---------------------------------------------------------------------------------------------
// 7. Wave 3 CLI wiring and security regression checks

fn err_with(dir: &Path, args: &[&str], extra_env: &[(&str, Option<&str>)]) -> String {
    let mut cmd = command(dir, args);
    for (k, v) in extra_env {
        match v {
            Some(val) => {
                cmd.env(k, val);
            }
            None => {
                cmd.env_remove(k);
            }
        }
    }
    let out = invoke(&mut cmd, None);
    assert!(
        !out.status.success(),
        "{args:?} unexpectedly succeeded\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn run_enforces_strict_limits_and_fail_closed_profiles() {
    let tmp = scratch("wire-run-guards-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "--provider", "claude", "Guarded"]);
    ok(&dir, &["pref", "ui.limits.strict", "--value", "on"]);

    let limits_dir = tmp.path().join("home").join("limits");
    std::fs::create_dir_all(&limits_dir).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        limits_dir.join("claude-default.json"),
        json!({
            "provider": "claude",
            "dir": "",
            "text": "You've hit your usage limit",
            "at": now,
            "task": 1,
            "project": dir.to_string_lossy().replace('\\', "/")
        })
        .to_string(),
    )
    .unwrap();

    // `run` refuses under ui.limits.strict just like `start`.
    let stderr = err_with(&dir, &["run", "1"], &[("CLAUDE_CONFIG_DIR", None)]);
    assert!(stderr.to_lowercase().contains("limit"), "expected strict limit refusal, got: {stderr}");

    // A corrupt `.entomatica/profiles.json` fails closed on both `start --anyway` and `run --anyway`.
    std::fs::write(dir.join(".entomatica").join("profiles.json"), "{not-json").unwrap();
    let run_err = err_with(&dir, &["run", "1", "--anyway"], &[("CLAUDE_CONFIG_DIR", None)]);
    assert!(run_err.contains("profiles.json"), "expected fail-closed profile error on run, got: {run_err}");
    let start_err = err_with(&dir, &["start", "1", "--anyway"], &[("CLAUDE_CONFIG_DIR", None)]);
    assert!(start_err.contains("profiles.json"), "expected fail-closed profile error on start, got: {start_err}");
}

#[test]
fn delete_on_running_task_leaves_no_outcome_tombstone() {
    let tmp = scratch("wire-delete-tomb-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "RunningTask"]);
    board(&dir)
        .execute("UPDATE tasks SET state='running', attempt=1, began=unixepoch() WHERE id=1", [])
        .unwrap();

    let _ = err_with(&dir, &["delete", "1"], &[]);
    let tomb_path = dir.join(".entomatica").join("report-outcomes.jsonl");
    assert!(!tomb_path.exists(), "failed delete must not write an outcome tombstone");
}

#[test]
fn profiles_apply_rejects_spoofed_parent_on_root_and_self() {
    let tmp = scratch("wire-prof-parent-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "--provider", "claude", "Root"]);

    for args in [
        &["profiles", "apply", "1", "strict-readonly", "--parent", "999"][..],
        &["profiles", "apply", "--parent", "999", "1", "strict-readonly"][..],
        &["profiles", "apply", "1", "strict-readonly", "--parent=999"][..],
    ] {
        let stderr = err_with(&dir, args, &[]);
        assert!(stderr.contains("Refusing --parent"), "{args:?} stderr: {stderr}");
    }
    let self_err = err_with(
        &dir,
        &["profiles", "apply", "self", "strict-readonly", "--parent", "999"],
        &[("ENTOMATICA_TASK", Some("1"))],
    );
    assert!(self_err.contains("Refusing --parent"), "self stderr: {self_err}");
}

#[test]
fn status_line_shows_asked_and_chat_read_does_not_create_db() {
    let tmp = scratch("wire-status-chat-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "NeedsUser"]);
    board(&dir)
        .execute("UPDATE tasks SET state='running', attention='asked', attempt=1, pid=?1, began=unixepoch() WHERE id=1", [std::process::id()])
        .unwrap();

    let line = ok(&dir, &["status-line", "1"]);
    assert!(line.contains("asks:yes"), "expected asks:yes for attention='asked', got: {line}");

    let chat_db = dir.join(".entomatica").join("chat.sqlite3");
    assert!(!chat_db.exists());
    let plain = ok(&dir, &["chat", "read"]);
    assert_eq!(plain.trim(), "No chat messages.");
    assert!(!chat_db.exists(), "chat read must not create chat.sqlite3");
    let empty_json = ok(&dir, &["chat", "read", "--json"]);
    assert_eq!(empty_json.trim(), "[]");
    assert!(!chat_db.exists(), "chat read --json must not create chat.sqlite3");
}

#[test]
fn own_fails_closed_on_malformed_entomatica_task_and_user_only_gates() {
    let tmp = scratch("wire-own-gates-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    ok(&dir, &["add", "Task"]);

    for bad in ["abc", "", "0"] {
        for args in [
            &["limit", "3"][..],
            &["delete", "1"][..],
            &["resolve", "1"][..],
        ] {
            let stderr = err_with(&dir, args, &[("ENTOMATICA_TASK", Some(bad))]);
            assert!(
                stderr.contains("ENTOMATICA_TASK must be a positive integer"),
                "bad={bad:?} args={args:?} stderr={stderr}"
            );
        }
    }

    // Valid session caller is still blocked from user-only verbs.
    for args in [
        &["limit", "3"][..],
        &["delete", "1"][..],
        &["resolve", "1"][..],
        &["pref", "ui.limits.strict", "--value", "0"][..],
        &["pref", "ui.codex.wsl", "--value", "1"][..],
        &["pref", "ui.retention_days", "--value", "1"][..],
    ] {
        let stderr = err_with(&dir, args, &[("ENTOMATICA_TASK", Some("1"))]);
        assert!(stderr.contains("Only the user"), "{args:?} stderr: {stderr}");
    }
}

// ---------------------------------------------------------------------------------------------
// 8. Ultracode, a setting of Claude Code's that a task can carry

#[test]
fn ultracode_reaches_a_claude_start_as_the_user_set_it() {
    let tmp = scratch("wire-ultracode-");
    let dir = project(&tmp);
    ok(&dir, &["init", "2"]);
    let told = |id: &str| json_of(&ok(&dir, &["__plan", id]))["settings"]["ultracode"].clone();
    let kept = |id: &str| json_of(&ok(&dir, &["show", id, "--json"]))["task"]["ultracode"].clone();

    // Off is told as well as on, so that it holds where the user's own settings turn it on. A task
    // told neither says nothing of it.
    ok(&dir, &["add", "--provider", "claude", "--ultracode", "on", "On"]);
    ok(&dir, &["add", "--provider", "claude", "--ultracode", "off", "Off"]);
    ok(&dir, &["add", "--provider", "claude", "Neither"]);
    assert_eq!(["1", "2", "3"].map(told), [json!(true), json!(false), Value::Null]);
    assert_eq!(["1", "2", "3"].map(kept), [json!("on"), json!("off"), json!("")]);

    // It can be changed and cleared, an edit of anything else leaves it, and a move to another
    // provider drops it.
    ok(&dir, &["edit", "1", "--ultracode", ""]);
    ok(&dir, &["edit", "2", "--ultracode", "on"]);
    ok(&dir, &["edit", "2", "--effort", "high"]);
    assert_eq!(["1", "2"].map(told), [Value::Null, json!(true)]);
    ok(&dir, &["edit", "2", "--provider", "codex"]);
    ok(&dir, &["edit", "2", "--provider", "claude"]);
    assert_eq!(told("2"), Value::Null);

    let session = [("ENTOMATICA_TASK", Some("3"))];
    for (args, env, why) in [
        (&["add", "--provider", "codex", "--ultracode", "on", "Codex"][..], &[][..], "Claude Code's own"),
        (&["add", "--provider", "claude", "--ultracode", "max", "Word"][..], &[][..], "one of: on, off"),
        (&["add", "--provider", "claude", "--ultracode", "on", "Subtask"][..], &session[..], "Only the user"),
        (&["edit", "3", "--ultracode", "on"][..], &session[..], "this session's own task"),
    ] {
        let stderr = err_with(&dir, args, env);
        assert!(stderr.contains(why), "{args:?} stderr: {stderr}");
    }

    // A client is told which models take it.
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let listed = json!({
        "claude": { "at": 1, "account": "", "models": [
            { "id": "claude-opus-5-6", "efforts": ["low", "high", "xhigh"] }, { "id": "claude-sonnet-4-5", "efforts": ["low", "high"] },
        ] },
        "codex": { "at": 1, "account": "", "models": [{ "id": "gpt-6.2-sol", "efforts": ["high", "xhigh"] }] },
    });
    std::fs::write(home.join("models.json"), listed.to_string()).unwrap();
    let report = json_of(&ok(&dir, &["models", "--json"]));
    let takes = |provider: &str| {
        let row = report["providers"].as_array().unwrap().iter().find(|row| row["provider"] == provider).unwrap();
        let each = row["choices"].as_array().unwrap().iter().map(|c| (c["id"].as_str().unwrap().to_owned(), c["ultracode"] == true)).collect::<Vec<_>>();
        (row["ultracode"] == true, each)
    };
    assert_eq!(takes("claude"), (true, vec![("claude-opus-5-6".to_owned(), true), ("claude-sonnet-4-5".to_owned(), false)]));
    assert_eq!(takes("codex"), (false, vec![("gpt-6.2-sol".to_owned(), false)]));
}
