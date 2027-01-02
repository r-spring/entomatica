//! Focused integration tests for:
//! - Graceful panel detach (`{"detach": true}`) + 60 s reload grace + `panel ID --attach`
//! - Atomic `adopt` (untracked running tabs, idempotency, reactivation of `done` tasks, tombstones)
//! - Antigravity `conversation_summaries.db` child propagation and `agents` subtask discovery.
use entomatica::discover::{discover_sessions_with_liveness, DiscoverConfig, FoundProvider, FoundStatus, Tombstones};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");

struct Env {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Env {
    fn new(prefix: &str) -> Self {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
        fs::create_dir_all(&scratch).unwrap();
        let temp = tempfile::Builder::new().prefix(prefix).tempdir_in(scratch).unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("project")).unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("user")).unwrap();
        let env = Self { _temp: temp, root };
        env.ok(&["init", "4"]);
        env
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(CLI);
        c.current_dir(self.root.join("project"))
            .env("ENTOMATICA_HOME", self.root.join("home"))
            .env("ENTOMATICA_HORIZON_DIR", self.root.join("horizon"))
            .env("HOME", self.root.join("user"))
            .env("USERPROFILE", self.root.join("user"))
            .env_remove("ENTOMATICA_PROJECT")
            .env_remove("ENTOMATICA_TASK")
            .env_remove("ENTOMATICA_ATTEMPT")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("GROK_HOME")
            .args(args);
        c
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args).output().unwrap();
        assert!(
            out.status.success(),
            "command {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }

    fn task(&self, id: u32) -> Value {
        self.json(&["show", &id.to_string(), "--json"])["task"].clone()
    }
}

fn read_json_line(reader: &mut BufReader<impl std::io::Read>) -> Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "unexpected EOF from panel owner");
    serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad JSON line {line:?}: {e}"))
}

#[test]
fn panel_detach_keeps_task_live_and_attach_resumes_same_attempt_without_prompt() {
    let env = Env::new("reload-detach-");
    env.ok(&["add", "--provider", "antigravity", "--place", "panel", "--prompt", "Initial prompt", "Reloadable task"]);
    env.ok(&["start", "1"]);

    // 1. First panel owner claims ticket, records conversation, sets running, then gracefully detaches.
    let mut p1 = env.cmd(&["panel", "1"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut p1_in = p1.stdin.take().unwrap();
    let mut p1_out = BufReader::new(p1.stdout.take().unwrap());
    let ready1 = read_json_line(&mut p1_out);
    assert_eq!(ready1["ready"]["task"], 1);
    assert_eq!(ready1["ready"]["attempt"], 1);
    assert!(ready1["ready"]["prompt"].as_str().unwrap().contains("Initial prompt"));

    writeln!(p1_in, "{}", json!({ "conversation": "conv-reload-1" })).unwrap();
    p1_in.flush().unwrap();
    let rec1 = read_json_line(&mut p1_out);
    assert_eq!(rec1["recorded"], "conv-reload-1");

    writeln!(p1_in, "{}", json!({ "state": "running" })).unwrap();
    p1_in.flush().unwrap();
    // Wait until running state is persisted.
    let deadline = Instant::now() + Duration::from_secs(5);
    while env.task(1)["attention"] != "working" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(env.task(1)["group"], "running");

    // Graceful window-reload detach!
    writeln!(p1_in, "{}", json!({ "detach": true, "why": "Editor window reloading" })).unwrap();
    p1_in.flush().unwrap();
    let ended1 = read_json_line(&mut p1_out);
    assert_eq!(ended1["ended"]["state"], "detached");
    assert_eq!(ended1["ended"]["how"], "detached");
    drop(p1_in);
    assert!(p1.wait().unwrap().success());

    // During reload grace window, task is NOT failed and NOT interrupted: stays in running with reattaching=true.
    let during = env.task(1);
    assert_eq!(during["state"], "running", "task should stay running across reload detach: {during}");
    assert_eq!(during["group"], "running", "task should stay in running column: {during}");
    assert_eq!(during["reattaching"], true, "task should expose reattaching=true: {during}");
    assert_eq!(during["attempt"], 1);

    // 2. Reloaded window re-attaches on the same attempt with zero duplicate prompt!
    let mut p2 = env.cmd(&["panel", "1", "--attach"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut p2_in = p2.stdin.take().unwrap();
    let mut p2_out = BufReader::new(p2.stdout.take().unwrap());
    let ready2 = read_json_line(&mut p2_out);
    assert_eq!(ready2["ready"]["task"], 1);
    assert_eq!(ready2["ready"]["attempt"], 1, "same attempt must be preserved on reload attach");
    assert_eq!(ready2["ready"]["prompt"], "", "re-attach must never send a duplicate prompt");
    assert_eq!(ready2["ready"]["conversation"], "conv-reload-1");

    // Another restored tab can report first. Keep the original session and permit a retry.
    writeln!(p2_in, "{}", json!({ "conversation": "unrelated-tab" })).unwrap();
    p2_in.flush().unwrap();
    let refused = read_json_line(&mut p2_out);
    assert!(refused["error"].is_string(), "{refused}");
    assert_eq!(env.task(1)["session"], "conv-reload-1");

    writeln!(p2_in, "{}", json!({ "conversation": "conv-reload-1" })).unwrap();
    p2_in.flush().unwrap();
    assert_eq!(read_json_line(&mut p2_out)["recorded"], "conv-reload-1");

    writeln!(p2_in, "{}", json!({ "state": "idle" })).unwrap();
    p2_in.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while env.task(1)["group"] != "review" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let after = env.task(1);
    assert_eq!(after["state"], "running");
    assert_eq!(after["group"], "review");
    assert!(after.get("reattaching").is_none(), "reattaching must clear after attach: {after}");

    writeln!(p2_in, "{}", json!({ "end": "closed", "why": "done" })).unwrap();
    p2_in.flush().unwrap();
    let _ = read_json_line(&mut p2_out);
    assert!(p2.wait().unwrap().success());
}

#[test]
fn panel_owner_crash_mid_message_preserves_the_recorded_session_for_one_replacement() {
    let env = Env::new("reload-owner-crash-");
    env.ok(&["add", "--provider", "antigravity", "--place", "panel", "--prompt", "Send once", "Interrupted owner"]);
    env.ok(&["start", "1"]);
    let open = |args: &[&str]| {
        let mut child = env.cmd(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let ready = read_json_line(&mut out);
        (child, out, ready["ready"].clone())
    };
    let (mut owner, mut out, first) = open(&["panel", "1"]);
    assert!(first["prompt"].as_str().unwrap().contains("Send once"));
    let input = owner.stdin.as_mut().unwrap();
    writeln!(input, "{}", json!({ "conversation": "conv-crash" })).unwrap();
    assert_eq!(read_json_line(&mut out)["recorded"], "conv-crash");

    // Only the disposable CLI owns this mock panel. Lose it halfway through a close message,
    // before a graceful detach or EOF can mark the attempt as ended.
    input.write_all(br#"{"end":"closed","why":"incomplete"#).unwrap();
    owner.kill().unwrap();
    assert!(!owner.wait().unwrap().success());
    let interrupted = env.json(&["list", "--json"]);
    let task = &interrupted["tasks"][0];
    assert_eq!(task["state"], "interrupted");
    assert_eq!(task["group"], "needs-input");
    assert_eq!(task["session"], "conv-crash");
    assert_eq!(task["attempt"], first["attempt"]);
    assert_eq!(interrupted["occupied"], 1);

    let attach = &["panel", "1", "--attach"];
    let (mut next, mut out, ready) = open(attach);
    assert_eq!(ready["attempt"], first["attempt"]);
    assert_eq!(ready["conversation"], "conv-crash");
    assert_eq!(ready["prompt"], "");
    let duplicate = env.cmd(attach).output().unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already owns"));
    let input = next.stdin.as_mut().unwrap();
    writeln!(input, "{}", json!({ "conversation": "conv-crash" })).unwrap();
    assert_eq!(read_json_line(&mut out)["recorded"], "conv-crash");
    assert_eq!(env.task(1)["state"], "running");
    writeln!(input, "{}", json!({ "end": "closed" })).unwrap();
    assert!(next.wait().unwrap().success());
    let after = env.json(&["list", "--json"]);
    assert_eq!(after["occupied"], 0);
    assert_eq!(after["tasks"][0]["attempt"], first["attempt"]);
    assert_eq!(after["tasks"][0]["session"], "conv-crash");
}

#[test]
fn attaching_a_restored_tab_cannot_consume_a_new_start_ticket() {
    let env = Env::new("reload-pending-start-");
    env.ok(&["add", "--provider", "antigravity", "--place", "panel", "Resume pending"]);
    let db = Connection::open(env.root.join("project/.entomatica/board.sqlite3")).unwrap();
    db.execute("UPDATE tasks SET state='review',attempt=1,session='original-tab' WHERE id=1", []).unwrap();
    drop(db);
    env.ok(&["requeue", "1"]);
    env.ok(&["start", "1"]);
    let ticketed = env.task(1);
    assert_eq!(ticketed["ticket"], true);
    let adopted = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", "original-tab", "--state", "running", "--json",
    ]);
    assert_eq!(adopted["action"], "unchanged");
    let refused = env.cmd(&["panel", "1", "--attach"]).output().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("waiting to start"));
    let after = env.task(1);
    assert_eq!(after["attempt"], ticketed["attempt"]);
    assert_eq!(after["ticket"], true);
    assert_eq!(after["session"], "original-tab");
    // The real ticket holder can still bind the same session and attempt.
    let mut panel = env.cmd(&["panel", "1"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut out = BufReader::new(panel.stdout.take().unwrap());
    let ready = read_json_line(&mut out);
    assert_eq!(ready["ready"]["attempt"], ticketed["attempt"]);
    assert_eq!(ready["ready"]["conversation"], "original-tab");
    writeln!(panel.stdin.as_mut().unwrap(), "{}", json!({ "conversation": "original-tab" })).unwrap();
    assert_eq!(read_json_line(&mut out)["recorded"], "original-tab");
    writeln!(panel.stdin.as_mut().unwrap(), "{}", json!({ "end": "closed" })).unwrap();
    assert!(panel.wait().unwrap().success());
}

#[test]
fn adopt_adds_untracked_tabs_reactivates_done_tasks_and_respects_delete_tombstones() {
    let env = Env::new("reload-adopt-");

    // 1. Adopt brand-new running Antigravity tab.
    let res1 = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", "conv-untracked-1", "--state", "running", "--title", "Release prep tab", "--json",
    ]);
    assert_eq!(res1, json!({ "action": "needs_attach", "id": 1, "created": true }));
    let t1 = env.task(1);
    assert_eq!(t1["title"], "Release prep tab");
    assert_eq!(t1["state"], "running");
    assert_eq!(t1["group"], "running");
    assert_eq!(t1["reattaching"], true);

    // A matching ID from another provider must not take this detached session.
    let other = env.json(&[
        "adopt", "--provider", "codex", "--place", "panel",
        "--session", "conv-untracked-1", "--state", "running", "--json",
    ]);
    assert_eq!(other, json!({ "action": "unchanged", "id": 1 }));

    // 2. Attach owner -> idempotent adopt reports already_live.
    let mut p = env.cmd(&["panel", "1", "--attach"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut p_in = p.stdin.take().unwrap();
    let mut p_out = BufReader::new(p.stdout.take().unwrap());
    let _ = read_json_line(&mut p_out);
    writeln!(p_in, "{}", json!({ "conversation": "conv-untracked-1" })).unwrap();
    p_in.flush().unwrap();
    assert_eq!(read_json_line(&mut p_out)["recorded"], "conv-untracked-1");

    let dup = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", "conv-untracked-1", "--state", "running", "--json",
    ]);
    assert_eq!(dup, json!({ "action": "already_live", "id": 1 }));

    // Close and mark done.
    writeln!(p_in, "{}", json!({ "end": "closed", "why": "finished" })).unwrap();
    p_in.flush().unwrap();
    let _ = read_json_line(&mut p_out);
    assert!(p.wait().unwrap().success());
    env.ok(&["done", "1"]);
    assert_eq!(env.task(1)["state"], "done");

    // 3. Idle adoption must NOT resurrect a done task.
    let idle = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", "conv-untracked-1", "--state", "review", "--json",
    ]);
    assert_eq!(idle, json!({ "action": "unchanged", "id": 1 }));
    assert_eq!(env.task(1)["state"], "done");

    // 4. Active adoption (exact #112 scenario!) returns needs_attach and panel --attach brings it back to running!
    let react = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", "conv-untracked-1", "--state", "running", "--json",
    ]);
    assert_eq!(react, json!({ "action": "needs_attach", "id": 1, "created": false }));
    let mut p2 = env.cmd(&["panel", "1", "--attach"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut p2_in = p2.stdin.take().unwrap();
    let mut p2_out = BufReader::new(p2.stdout.take().unwrap());
    let ready2 = read_json_line(&mut p2_out);
    assert_eq!(ready2["ready"]["attempt"], 2);
    assert_eq!(ready2["ready"]["prompt"], "");
    writeln!(p2_in, "{}", json!({ "conversation": "conv-untracked-1" })).unwrap();
    p2_in.flush().unwrap();
    assert_eq!(read_json_line(&mut p2_out)["recorded"], "conv-untracked-1");
    assert_eq!(env.task(1)["state"], "running");
    assert_eq!(env.task(1)["group"], "running");
    writeln!(p2_in, "{}", json!({ "end": "closed", "why": "done again" })).unwrap();
    p2_in.flush().unwrap();
    let _ = read_json_line(&mut p2_out);
    assert!(p2.wait().unwrap().success());

    // 5. External live PID stays running (not interrupted), and deleting records tombstone.
    let my_pid = std::process::id().to_string();
    let ext = env.json(&[
        "adopt", "--provider", "claude", "--place", "terminal",
        "--session", "claude-live-ext", "--state", "running", "--pid", &my_pid, "--title", "External Claude", "--json",
    ]);
    assert_eq!(ext, json!({ "action": "adopted", "id": 2 }));
    let t2 = env.task(2);
    assert_eq!(t2["state"], "running", "live external session must stay running, not interrupted: {t2}");
    assert_eq!(t2["group"], "running");

    // Delete #1 -> its session is tombstoned so auto-adopt will not recreate it.
    env.ok(&["delete", "1"]);
    let again = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", "conv-untracked-1", "--state", "running", "--json",
    ]);
    assert_eq!(again, json!({ "action": "dismissed" }));
}

#[test]
fn agy_child_conversations_propagate_activity_and_appear_as_subtasks() {
    let env = Env::new("reload-agy-subs-");
    let store = env.root.join("user").join(".gemini").join("antigravity");
    let daemon = store.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    fs::write(daemon.join("hub_1.json"), json!({ "pid": 99991 }).to_string()).unwrap();

    // Parent transcript + child transcript.
    let parent_id = "conv-parent-100";
    let child_id = "conv-child-101";
    let wf_child_id = "conv-wf-102";
    let now_ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    for cid in [parent_id, child_id, wf_child_id] {
        let logs = store.join("brain").join(cid).join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();
        let line = json!({
            "type": "USER_INPUT", "source": "USER", "status": "DONE",
            "created_at": now_ts, "content": format!("Work for {cid}")
        });
        fs::write(logs.join("transcript.jsonl"), format!("{line}\n")).unwrap();
    }

    // Create conversation_summaries.db + conversation_parents with idle parent and running child!
    let db_path = store.join("conversation_summaries.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT '',
            not_fully_idle INTEGER NOT NULL DEFAULT 0,
            workspace_uris TEXT NOT NULL DEFAULT '[]',
            killed INTEGER NOT NULL DEFAULT 0,
            has_waiting_steps INTEGER NOT NULL DEFAULT 0,
            parent_conversation_id TEXT NOT NULL DEFAULT '',
            spawner_conversation_id TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE conversation_parents (
            conversation_id TEXT PRIMARY KEY,
            parent_id TEXT NOT NULL
        ) WITHOUT ROWID;",
    ).unwrap();
    let plain_proj = env.root.join("project").to_string_lossy().to_string();
    let plain_proj = plain_proj.strip_prefix(r"\\?\").unwrap_or(&plain_proj).replace('\\', "/");
    let proj_uri = format!("file:///{}", plain_proj.trim_start_matches('/'));
    let uris = serde_json::to_string(&vec![proj_uri]).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries(conversation_id,title,status,not_fully_idle,workspace_uris,killed,has_waiting_steps,parent_conversation_id,spawner_conversation_id) VALUES (?1,?2,?3,?4,?5,0,0,'','')",
        rusqlite::params![parent_id, "Parent tab", "CASCADE_RUN_STATUS_IDLE", 0, uris],
    ).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries(conversation_id,title,status,not_fully_idle,workspace_uris,killed,has_waiting_steps,parent_conversation_id,spawner_conversation_id) VALUES (?1,?2,?3,?4,?5,0,0,?6,'')",
        rusqlite::params![child_id, "Subagent child", "CASCADE_RUN_STATUS_RUNNING", 1, uris, parent_id],
    ).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries(conversation_id,title,status,not_fully_idle,workspace_uris,killed,has_waiting_steps,parent_conversation_id,spawner_conversation_id) VALUES (?1,?2,?3,?4,?5,0,0,'','')",
        rusqlite::params![wf_child_id, "Workflow worker", "CASCADE_RUN_STATUS_RUNNING", 1, uris],
    ).unwrap();
    conn.execute(
        "INSERT INTO conversation_parents(conversation_id,parent_id) VALUES (?1,?2)",
        rusqlite::params![wf_child_id, parent_id],
    ).unwrap();
    drop(conn);

    // 1. Discover propagates running child to idle parent and does NOT emit child as a duplicate top-level session!
    let mut cfg = DiscoverConfig::default();
    cfg.agy_stores.push(store.clone());
    let report = discover_sessions_with_liveness(&env.root.join("project"), &cfg, &HashSet::new(), &Tombstones::new(), |p| p == 99991);
    assert_eq!(report.sessions.len(), 1, "expected only top-level parent: {:?}", report.sessions);
    assert_eq!(report.sessions[0].provider, FoundProvider::Antigravity);
    assert_eq!(report.sessions[0].session_id, parent_id);
    assert_eq!(report.sessions[0].status, FoundStatus::Running);

    // 2. Adopt parent onto board via CLI -> `agents 1 --json` lists BOTH child conversations as running subtasks!
    let adopted = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", parent_id, "--state", "running", "--title", "Parent tab", "--json",
    ]);
    assert_eq!(adopted, json!({ "action": "needs_attach", "id": 1, "created": true }));

    let agents = env.json(&["agents", "1", "--json"]);
    let list = agents.as_array().expect("agents json array");
    let ids: HashSet<&str> = list.iter().filter_map(|a| a["id"].as_str()).collect();
    assert!(ids.contains(child_id), "missing parent_conversation_id child in agents: {agents}");
    assert!(ids.contains(wf_child_id), "missing conversation_parents child in agents: {agents}");
    for cid in [child_id, wf_child_id] {
        let row = list.iter().find(|a| a["id"] == cid).unwrap();
        assert_eq!(row["state"], "running", "child {cid} should be running: {row}");
    }

    // 3. Normal `add` gets next ID after adopted task.
    env.ok(&["add", "Normal task"]);
    assert_eq!(env.task(2)["title"], "Normal task");
}

#[test]
fn agy_swarm_members_propagate_without_sqlite_parents_and_keep_task_in_review() {
    let env = Env::new("reload-agy-swarm-");
    let store = env.root.join("user").join(".gemini").join("antigravity");
    let daemon = store.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    fs::write(daemon.join("hub_1.json"), json!({ "pid": 99992 }).to_string()).unwrap();

    let parent_id = "swarm-parent-200";
    let worker_id = "swarm-worker-201";
    let sys_dir = store.join("brain").join(parent_id).join(".system_generated");
    fs::create_dir_all(sys_dir.join("swarm")).unwrap();
    fs::create_dir_all(sys_dir.join("logs")).unwrap();
    fs::write(sys_dir.join("logs").join("transcript.jsonl"), "").unwrap();

    let write_members = |phase: &str, wake_mode: &str, killed: bool| {
        fs::write(
            sys_dir.join("swarm").join("members.json"),
            json!({
                "members": {
                    "coordinator": { "conversation_id": parent_id, "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
                    "builder": { "conversation_id": worker_id, "role": "worker", "phase": phase, "wake_mode": wake_mode, "killed": killed }
                }
            }).to_string(),
        ).unwrap();
    };

    // SQLite has NO parent_conversation_id or conversation_parents rows linking worker to parent.
    let db_path = store.join("conversation_summaries.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT '',
            not_fully_idle INTEGER NOT NULL DEFAULT 0,
            workspace_uris TEXT NOT NULL DEFAULT '[]',
            killed INTEGER NOT NULL DEFAULT 0,
            has_waiting_steps INTEGER NOT NULL DEFAULT 0,
            parent_conversation_id TEXT NOT NULL DEFAULT '',
            spawner_conversation_id TEXT NOT NULL DEFAULT ''
        );",
    ).unwrap();
    let plain_proj = env.root.join("project").to_string_lossy().to_string();
    let plain_proj = plain_proj.strip_prefix(r"\\?\").unwrap_or(&plain_proj).replace('\\', "/");
    let proj_uri = format!("file:///{}", plain_proj.trim_start_matches('/'));
    let uris = serde_json::to_string(&vec![proj_uri]).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries(conversation_id,title,status,not_fully_idle,workspace_uris,killed,has_waiting_steps,parent_conversation_id,spawner_conversation_id) VALUES (?1,'Swarm root','CASCADE_RUN_STATUS_IDLE',0,?2,0,0,'','')",
        rusqlite::params![parent_id, uris],
    ).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries(conversation_id,title,status,not_fully_idle,workspace_uris,killed,has_waiting_steps,parent_conversation_id,spawner_conversation_id) VALUES (?1,'Worker','CASCADE_RUN_STATUS_IDLE',0,?2,0,0,'','')",
        rusqlite::params![worker_id, uris],
    ).unwrap();

    // 1. Active worker in members.json (RUNNING + working) propagates to idle parent in discover AND board!
    write_members("RUNNING", "working", false);
    let mut cfg = DiscoverConfig::default();
    cfg.agy_stores.push(store.clone());
    let report = discover_sessions_with_liveness(&env.root.join("project"), &cfg, &HashSet::new(), &Tombstones::new(), |p| p == 99992);
    assert_eq!(report.sessions.len(), 1, "swarm worker must not duplicate as top-level: {:?}", report.sessions);
    assert_eq!((report.sessions[0].session_id.as_str(), report.sessions[0].status), (parent_id, FoundStatus::Running));

    // The parent keeps its reply and review lane while workers run.
    env.ok(&["add", "--provider", "antigravity", "--place", "panel", "Swarm parent card"]);
    let bconn = Connection::open(env.root.join("project/.entomatica/board.sqlite3")).unwrap();
    bconn.execute("UPDATE tasks SET state='review',attempt=1,session=?1 WHERE id=1", [parent_id]).unwrap();
    bconn.execute("INSERT INTO turns(task,attempt,prompt,reply,replied) VALUES (1,1,'go','Waiting on swarm',unixepoch())", []).unwrap();
    drop(bconn);

    let listed = env.json(&["list", "--json"]);
    let t_list = &listed["tasks"][0];
    let t_show = env.task(1);
    for t in [t_list, &t_show] {
        assert_eq!((t["group"].as_str(), t["running_via"].as_str(), t["said"].as_str()), (Some("review"), Some("agents"), Some("Waiting on swarm")), "{t}");
    }
    let text_list = env.ok(&["list"]);
    assert!(text_list.contains("subagents") && text_list.contains("1 to review"), "{text_list}");

    // 2. A parked worker with idle SQLite clears the activity hint.
    write_members("RUNNING", "mentions", false);
    let t_parked = env.task(1);
    assert_eq!((t_parked["group"].as_str(), t_parked.get("running_via")), (Some("review"), None), "{t_parked}");

    // 3. The hint returns when SQLite reports work.
    conn.execute("UPDATE conversation_summaries SET status='CASCADE_RUN_STATUS_RUNNING',not_fully_idle=1 WHERE conversation_id=?1", [worker_id]).unwrap();
    let t_woke = env.task(1);
    assert_eq!((t_woke["group"].as_str(), t_woke["running_via"].as_str()), (Some("review"), Some("agents")), "{t_woke}");

    // 4. Killed parent never revives even with busy worker!
    conn.execute("UPDATE conversation_summaries SET killed=1 WHERE conversation_id=?1", [parent_id]).unwrap();
    let t_dead = env.task(1);
    assert_eq!((t_dead["group"].as_str(), t_dead.get("running_via")), (Some("review"), None), "{t_dead}");
    let report_dead = discover_sessions_with_liveness(&env.root.join("project"), &cfg, &HashSet::new(), &Tombstones::new(), |p| p == 99992);
    assert!(report_dead.sessions.is_empty(), "killed parent must not appear: {:?}", report_dead.sessions);
}

#[test]
fn agy_swarm_workers_suppressed_across_discover_scan_proc_fallback_and_adopt() {
    let env = Env::new("reload-agy-swarm-fold-");
    let store = env.root.join("user").join(".gemini").join("antigravity-cli");
    let daemon = store.join("daemon");
    let convs = store.join("conversations");
    fs::create_dir_all(&daemon).unwrap();
    fs::create_dir_all(&convs).unwrap();
    fs::write(daemon.join("hub_1.json"), json!({ "pid": 99992 }).to_string()).unwrap();

    let coord_id = "11111111-1111-4111-8111-111111111112";
    let worker_id = "22222222-2222-4222-8222-222222222223";
    let now_ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();

    // Coordinator parked on swarm_wait; worker actively running mid-turn (no DB parent edge!).
    let coord_logs = store.join("brain").join(coord_id).join(".system_generated").join("logs");
    let worker_logs = store.join("brain").join(worker_id).join(".system_generated").join("logs");
    let swarm_dir = store.join("brain").join(coord_id).join(".system_generated").join("swarm");
    fs::create_dir_all(&coord_logs).unwrap();
    fs::create_dir_all(&worker_logs).unwrap();
    fs::create_dir_all(&swarm_dir).unwrap();
    fs::write(
        coord_logs.join("transcript.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            json!({ "type": "USER_INPUT", "source": "USER", "status": "DONE", "created_at": now_ts, "content": "Run swarm" }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE", "tool_calls": [{ "name": "swarm_wait", "args": {} }] }),
            json!({ "type": "GENERIC", "source": "MODEL", "status": "DONE", "content": "Waiting for a message" }),
        ),
    ).unwrap();
    fs::write(
        worker_logs.join("transcript.jsonl"),
        format!(
            "{}\n{}\n",
            json!({ "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "status": "DONE", "created_at": now_ts, "content": "Assigned worker task" }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE", "tool_calls": [{ "name": "run_command", "args": { "CommandLine": "\"cargo check\"" } }] }),
        ),
    ).unwrap();
    fs::write(
        swarm_dir.join("members.json"),
        json!({
            "title": "Folding Swarm",
            "members": {
                "coordinator": { "conversation_id": coord_id, "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
                "worker-a": { "conversation_id": worker_id, "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false }
            }
        }).to_string(),
    ).unwrap();

    // conversation_summaries.db with NO parent_conversation_id on worker and idle coordinator!
    let db_path = store.join("conversation_summaries.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT '',
            not_fully_idle INTEGER NOT NULL DEFAULT 0,
            workspace_uris TEXT NOT NULL DEFAULT '[]',
            killed INTEGER NOT NULL DEFAULT 0,
            has_waiting_steps INTEGER NOT NULL DEFAULT 0,
            parent_conversation_id TEXT NOT NULL DEFAULT '',
            spawner_conversation_id TEXT NOT NULL DEFAULT ''
        );",
    ).unwrap();
    let plain_proj = env.root.join("project").to_string_lossy().to_string();
    let plain_proj = plain_proj.strip_prefix(r"\\?\").unwrap_or(&plain_proj).replace('\\', "/");
    let proj_uri = format!("file:///{}", plain_proj.trim_start_matches('/'));
    let uris = serde_json::to_string(&vec![proj_uri]).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries(conversation_id,title,status,not_fully_idle,workspace_uris,killed,has_waiting_steps,parent_conversation_id,spawner_conversation_id) VALUES (?1,'Coord tab','CASCADE_RUN_STATUS_IDLE',0,?2,0,0,'','')",
        rusqlite::params![coord_id, uris],
    ).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries(conversation_id,title,status,not_fully_idle,workspace_uris,killed,has_waiting_steps,parent_conversation_id,spawner_conversation_id) VALUES (?1,'Worker tab','CASCADE_RUN_STATUS_RUNNING',1,?2,0,0,'','')",
        rusqlite::params![worker_id, uris],
    ).unwrap();
    drop(conn);

    // 1. DB discover suppresses worker even without parent_conversation_id and keeps parked coordinator running.
    let mut cfg = DiscoverConfig::default();
    cfg.agy_stores.push(store.clone());
    let report = discover_sessions_with_liveness(&env.root.join("project"), &cfg, &HashSet::new(), &Tombstones::new(), |p| p == 99992);
    assert_eq!(report.sessions.len(), 1, "worker must be suppressed: {:?}", report.sessions);
    assert_eq!(report.sessions[0].session_id, coord_id);
    assert_eq!(report.sessions[0].status, FoundStatus::Running);

    // 2. Fallback last_conversations.json suppresses worker when DB is absent.
    fs::remove_file(&db_path).unwrap();
    fs::create_dir_all(store.join("cache")).unwrap();
    fs::write(
        store.join("cache").join("last_conversations.json"),
        json!({ env.root.join("project").to_string_lossy().to_string(): worker_id }).to_string(),
    ).unwrap();
    let fb_report = discover_sessions_with_liveness(&env.root.join("project"), &cfg, &HashSet::new(), &Tombstones::new(), |p| p == 99992);
    assert!(fb_report.sessions.is_empty(), "fallback must suppress worker: {:?}", fb_report.sessions);

    // 3. scan_proc suppresses open conversations/<worker>.db FD and keeps open coordinator .db FD.
    let worker_db = convs.join(format!("{worker_id}.db"));
    let coord_db = convs.join(format!("{coord_id}.db"));
    fs::write(&worker_db, b"").unwrap();
    fs::write(&coord_db, b"").unwrap();
    let proc_dir = env.root.join("fake-proc");
    for (pid, db_file) in [("7001", &worker_db), ("7002", &coord_db)] {
        let pdir = proc_dir.join(pid);
        fs::create_dir_all(pdir.join("fd")).unwrap();
        fs::write(pdir.join("comm"), "agy\n").unwrap();
        fs::write(pdir.join("cmdline"), b"agy\0").unwrap();
        fs::write(pdir.join("cwd"), env.root.join("project").to_string_lossy().as_bytes()).unwrap();
        fs::write(pdir.join("fd").join("3"), db_file.to_string_lossy().as_bytes()).unwrap();
    }
    let mut proc_cfg = DiscoverConfig::default();
    proc_cfg.agy_stores.push(store.clone());
    proc_cfg.proc_dir = Some(proc_dir);
    let proc_report = discover_sessions_with_liveness(&env.root.join("project"), &proc_cfg, &HashSet::new(), &Tombstones::new(), |_| false);
    assert_eq!(proc_report.sessions.len(), 1, "scan_proc must suppress worker FD: {:?}", proc_report.sessions);
    assert_eq!(proc_report.sessions[0].session_id, coord_id);
    assert_eq!(proc_report.sessions[0].status, FoundStatus::Running);

    // 4. `adopt` refuses to create a top-level task for the worker and returns `folded_worker`.
    let folded_before = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", worker_id, "--state", "running", "--title", "Noisy worker", "--json",
    ]);
    assert_eq!(folded_before, json!({ "action": "folded_worker", "coordinator_session": coord_id }));

    let coord_adopt = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", coord_id, "--state", "running", "--title", "Coord tab", "--json",
    ]);
    assert_eq!(coord_adopt, json!({ "action": "needs_attach", "id": 1, "created": true }));

    let folded_after = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", worker_id, "--state", "running", "--title", "Noisy worker", "--json",
    ]);
    assert_eq!(folded_after, json!({ "action": "folded_worker", "coordinator_session": coord_id, "coordinator_task": 1 }));
    let list = env.json(&["list", "--json"]);
    assert_eq!(list["tasks"].as_array().unwrap().len(), 1, "worker must never create a second task card");
}

#[test]
fn agy_hub_subagents_and_cross_workspace_suppressed_and_kind_tagged() {
    let env = Env::new("reload-agy-hub-subagents-");
    let proj = env.root.join("project");
    let other_proj = env.root.join("other-project");
    fs::create_dir_all(&other_proj).unwrap();

    let to_uri = |p: &std::path::Path| {
        let s = p.to_string_lossy().to_string();
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/");
        serde_json::to_string(&vec![format!("file:///{}", s.trim_start_matches('/'))]).unwrap()
    };
    let proj_uris = to_uri(&proj);
    let other_uris = to_uri(&other_proj);

    let cli_store = env.root.join("user").join(".gemini").join("antigravity-cli");
    let panel_store = env.root.join("user").join(".gemini").join("antigravity");
    let cli_convs = cli_store.join("conversations");
    let panel_daemon = panel_store.join("daemon");
    fs::create_dir_all(&cli_convs).unwrap();
    fs::create_dir_all(&panel_daemon).unwrap();
    fs::write(panel_daemon.join("hub_1.json"), json!({ "pid": 99993 }).to_string()).unwrap();

    let hub_only_id = "11111111-1111-4111-8111-111111111121";
    let cli_live_id = "22222222-2222-4222-8222-222222222222";
    let subagent_id = "33333333-3333-4333-8333-333333333323";
    let killed_id = "44444444-4444-4444-8444-444444444424";
    let cross_ws_id = "55555555-5555-4555-8555-555555555525";
    let panel_live_id = "66666666-6666-4666-8666-666666666626";
    let panel_non_top_id = "77777777-7777-4777-8777-777777777727";
    let panel_cli_mirror_id = "88888888-8888-4888-8888-888888888828";

    let schema = "CREATE TABLE conversation_summaries (
        conversation_id TEXT PRIMARY KEY,
        title TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT '',
        not_fully_idle INTEGER NOT NULL DEFAULT 0,
        workspace_uris TEXT NOT NULL DEFAULT '[]',
        killed INTEGER NOT NULL DEFAULT 0,
        has_waiting_steps INTEGER NOT NULL DEFAULT 0,
        parent_conversation_id TEXT NOT NULL DEFAULT '',
        spawner_conversation_id TEXT NOT NULL DEFAULT '',
        non_top_level INTEGER NOT NULL DEFAULT 0,
        source TEXT NOT NULL DEFAULT '',
        app_data_dir TEXT NOT NULL DEFAULT ''
    );";

    // CLI store DB.
    let cli_conn = Connection::open(cli_store.join("conversation_summaries.db")).unwrap();
    cli_conn.execute_batch(schema).unwrap();
    cli_conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'CLI Live','CASCADE_RUN_STATUS_RUNNING',1,?2,0,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli')",
        rusqlite::params![cli_live_id, proj_uris],
    ).unwrap();
    cli_conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'CLI Subagent','CASCADE_RUN_STATUS_RUNNING',1,?2,0,0,?3,?3,1,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli')",
        rusqlite::params![subagent_id, proj_uris, cli_live_id],
    ).unwrap();
    cli_conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'CLI Killed','CASCADE_RUN_STATUS_RUNNING',1,?2,1,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli')",
        rusqlite::params![killed_id, proj_uris],
    ).unwrap();
    cli_conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'Other Repo','CASCADE_RUN_STATUS_RUNNING',1,?2,0,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli')",
        rusqlite::params![cross_ws_id, other_uris],
    ).unwrap();
    drop(cli_conn);

    // Panel store DB.
    let panel_conn = Connection::open(panel_store.join("conversation_summaries.db")).unwrap();
    panel_conn.execute_batch(schema).unwrap();
    panel_conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'Panel Live','CASCADE_RUN_STATUS_RUNNING',1,?2,0,0,'','',0,'','antigravity')",
        rusqlite::params![panel_live_id, proj_uris],
    ).unwrap();
    panel_conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'Panel NonTop','CASCADE_RUN_STATUS_RUNNING',1,?2,0,0,'','',1,'','antigravity')",
        rusqlite::params![panel_non_top_id, proj_uris],
    ).unwrap();
    panel_conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'Mirrored CLI','CASCADE_RUN_STATUS_RUNNING',1,?2,0,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli')",
        rusqlite::params![panel_cli_mirror_id, proj_uris],
    ).unwrap();
    drop(panel_conn);

    // 1. Fake /proc with an agy --hub process (must be ignored) and interactive agy processes.
    let proc_dir = env.root.join("fake-proc");
    for id in [hub_only_id, cli_live_id, subagent_id, killed_id, cross_ws_id] {
        fs::write(cli_convs.join(format!("{id}.db")), b"").unwrap();
    }
    let add_proc = |pid: &str, cmdline: &[u8], conv_id: &str| {
        let pdir = proc_dir.join(pid);
        fs::create_dir_all(pdir.join("fd")).unwrap();
        fs::write(pdir.join("comm"), "agy\n").unwrap();
        fs::write(pdir.join("cmdline"), cmdline).unwrap();
        fs::write(pdir.join("cwd"), proj.to_string_lossy().as_bytes()).unwrap();
        fs::write(pdir.join("fd").join("3"), cli_convs.join(format!("{conv_id}.db")).to_string_lossy().as_bytes()).unwrap();
    };
    add_proc("8001", b"/usr/bin/agy\0--hub\0--hub-port=33283\0--app_data_dir=antigravity\0", hub_only_id);
    add_proc("8002", b"agy\0", cli_live_id);
    add_proc("8003", b"agy\0", subagent_id);
    add_proc("8004", b"agy\0", killed_id);
    add_proc("8005", b"agy\0", cross_ws_id);

    let mut proc_cfg = DiscoverConfig::default();
    proc_cfg.agy_stores.push(cli_store.clone());
    proc_cfg.proc_dir = Some(proc_dir);
    let proc_report = discover_sessions_with_liveness(&proj, &proc_cfg, &HashSet::new(), &Tombstones::new(), |_| false);
    assert_eq!(proc_report.sessions.len(), 1, "expected only cli_live_id: {:?}", proc_report.sessions);
    assert_eq!(proc_report.sessions[0].session_id, cli_live_id);
    assert_eq!(proc_report.sessions[0].kind.as_deref(), Some("cli"));
    assert_eq!(proc_report.sessions[0].title.as_deref(), Some("CLI Live"));

    // 2. agy_summaries_immutable on panel store emits only panel_live_id with kind="panel".
    let mut panel_cfg = DiscoverConfig::default();
    panel_cfg.agy_stores.push(panel_store);
    let panel_report = discover_sessions_with_liveness(&proj, &panel_cfg, &HashSet::new(), &Tombstones::new(), |p| p == 99993);
    assert_eq!(panel_report.sessions.len(), 1, "expected only panel_live_id: {:?}", panel_report.sessions);
    assert_eq!(panel_report.sessions[0].session_id, panel_live_id);
    assert_eq!(panel_report.sessions[0].kind.as_deref(), Some("panel"));

    // 3. agy_summaries_immutable on CLI store emits only cli_live_id with kind="cli".
    fs::write(cli_store.join("antigravity-cli-daemon.pid"), "99994\n").unwrap();
    let mut cli_cfg = DiscoverConfig::default();
    cli_cfg.agy_stores.push(cli_store);
    let cli_report = discover_sessions_with_liveness(&proj, &cli_cfg, &HashSet::new(), &Tombstones::new(), |p| p == 99994);
    assert_eq!(cli_report.sessions.len(), 1, "expected only cli_live_id: {:?}", cli_report.sessions);
    assert_eq!(cli_report.sessions[0].session_id, cli_live_id);
    assert_eq!(cli_report.sessions[0].kind.as_deref(), Some("cli"));

    // 4. adopt folds a DB-parented subagent instead of creating a second task card.
    let folded_before = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "terminal",
        "--session", subagent_id, "--state", "running", "--title", "CLI Subagent", "--json",
    ]);
    assert_eq!(folded_before, json!({ "action": "folded_worker", "coordinator_session": cli_live_id }));

    let parent_adopt = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "terminal",
        "--session", cli_live_id, "--state", "running", "--title", "CLI Live", "--json",
    ]);
    assert_eq!(parent_adopt, json!({ "action": "adopted", "id": 1 }));

    let folded_after = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "terminal",
        "--session", subagent_id, "--state", "running", "--title", "CLI Subagent", "--json",
    ]);
    assert_eq!(folded_after, json!({ "action": "folded_worker", "coordinator_session": cli_live_id, "coordinator_task": 1 }));
    let list = env.json(&["list", "--json"]);
    assert_eq!(list["tasks"].as_array().unwrap().len(), 1, "subagent must never create a second task card");
}

#[test]
fn adopt_and_discover_do_not_steal_active_owned_unattached_agy_task() {
    let env = Env::new("reload-no-steal-");
    let proj = env.root.join("project");
    let state_dir = proj.join(".entomatica");
    let cli_store = env.root.join("user").join(".gemini").join("antigravity-cli");
    let log_dir = cli_store.join("log");
    fs::create_dir_all(&log_dir).unwrap();
    let conv_read = "11111111-2222-4333-8444-555555555501";
    let conv_log = "11111111-2222-4333-8444-555555555502";

    // Spawn a harmless long-lived sleeper so we have a real live PID.
    #[cfg(unix)]
    let mut sleeper = Command::new("sleep").arg("60").spawn().unwrap();
    #[cfg(windows)]
    let mut sleeper = Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();
    let live_pid = sleeper.id();
    let live_pid_s = live_pid.to_string();

    env.ok(&["add", "--provider", "antigravity", "--place", "terminal", "In-flight via agy.read"]);
    let lock = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(state_dir.join("task-1.lock")).unwrap();
    lock.try_lock().unwrap();
    let conn = Connection::open(state_dir.join("board.sqlite3")).unwrap();
    conn.execute(
        "UPDATE tasks SET state='running', attempt=1, pid=?1, session='', updated=unixepoch() WHERE id=1",
        [live_pid],
    ).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO facts(task, key, value) VALUES (1, 'agy.read', ?1)",
        [json!({ "conversation": conv_read, "position": 0 }).to_string()],
    ).unwrap();
    drop(conn);

    // 1. adopt by matching PID returns already_live (never creates a duplicate).
    let by_pid = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "terminal",
        "--session", "99999999-9999-4999-8999-999999999999", "--state", "running",
        "--title", "Dup by pid", "--pid", &live_pid_s, "--json",
    ]);
    assert_eq!(by_pid, json!({ "action": "already_live", "id": 1 }));

    // 2. adopt by panel session matching agy.read returns already_live.
    let by_read = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", conv_read, "--state", "running", "--title", "Dup by read", "--json",
    ]);
    assert_eq!(by_read, json!({ "action": "already_live", "id": 1 }));

    // 3. Clearing agy.read lets adopt match via cli-*.log on the live PID.
    fs::write(
        log_dir.join("cli-20261229_225000.log"),
        format!(
            "I1229 22:50:00.000 10 server.go:4855] Starting language server process with pid {live_pid}\n\
             I1229 22:50:01.000 10 server.go:1563] Created conversation {conv_log} (backend=UNSPECIFIED)\n"
        ),
    ).unwrap();
    let conn = Connection::open(state_dir.join("board.sqlite3")).unwrap();
    conn.execute("DELETE FROM facts WHERE task=1 AND key='agy.read'", []).unwrap();
    drop(conn);

    let by_log = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "panel",
        "--session", conv_log, "--state", "running", "--title", "Dup by log", "--json",
    ]);
    assert_eq!(by_log, json!({ "action": "already_live", "id": 1 }));

    let list = env.json(&["list", "--json"]);
    assert_eq!(list["tasks"].as_array().unwrap().len(), 1);
    drop(lock);
    let _ = sleeper.kill();
    let _ = sleeper.wait();
}

#[test]
fn reconcile_agy_live_moves_idle_cli_to_review_and_ignores_stale_panel_mirror() {
    let env = Env::new("reload-reconcile-");
    let proj = env.root.join("project");
    let state_dir = proj.join(".entomatica");
    let cli_store = env.root.join("user").join(".gemini").join("antigravity-cli");
    let panel_store = env.root.join("user").join(".gemini").join("antigravity");
    fs::create_dir_all(cli_store.join("log")).unwrap();
    fs::create_dir_all(&panel_store).unwrap();

    let conv_idle = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeee0001";
    let conv_busy = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeee0002";

    let to_uri = |p: &Path| {
        let s = p.to_string_lossy().to_string();
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/");
        serde_json::to_string(&vec![format!("file:///{}", s.trim_start_matches('/'))]).unwrap()
    };
    let proj_uris = to_uri(&proj);
    let schema = "CREATE TABLE conversation_summaries (
        conversation_id TEXT PRIMARY KEY,
        title TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT '',
        not_fully_idle INTEGER NOT NULL DEFAULT 0,
        workspace_uris TEXT NOT NULL DEFAULT '[]',
        killed INTEGER NOT NULL DEFAULT 0,
        has_waiting_steps INTEGER NOT NULL DEFAULT 0,
        parent_conversation_id TEXT NOT NULL DEFAULT '',
        spawner_conversation_id TEXT NOT NULL DEFAULT '',
        non_top_level INTEGER NOT NULL DEFAULT 0,
        source TEXT NOT NULL DEFAULT '',
        app_data_dir TEXT NOT NULL DEFAULT '',
        preview TEXT NOT NULL DEFAULT '',
        last_modified_time TEXT NOT NULL DEFAULT '',
        last_user_input_time TEXT NOT NULL DEFAULT ''
    );";

    let cli_db = Connection::open(cli_store.join("conversation_summaries.db")).unwrap();
    cli_db.execute_batch(schema).unwrap();
    cli_db.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'Idle Task','CASCADE_RUN_STATUS_IDLE',0,?2,0,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli','','','')",
        rusqlite::params![conv_idle, proj_uris],
    ).unwrap();
    cli_db.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'Busy Task','CASCADE_RUN_STATUS_RUNNING',1,?2,0,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli','','','')",
        rusqlite::params![conv_busy, proj_uris],
    ).unwrap();
    drop(cli_db);

    // Panel store mirror falsely reports Busy Task as IDLE! Reconciliation must ignore it.
    let panel_db = Connection::open(panel_store.join("conversation_summaries.db")).unwrap();
    panel_db.execute_batch(schema).unwrap();
    panel_db.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'Busy Task','CASCADE_RUN_STATUS_IDLE',0,?2,0,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli','','','')",
        rusqlite::params![conv_busy, proj_uris],
    ).unwrap();
    drop(panel_db);

    let write_tr = |cid: &str, content: &str| {
        let tr = cli_store.join("brain").join(cid).join(".system_generated").join("logs").join("transcript.jsonl");
        fs::create_dir_all(tr.parent().unwrap()).unwrap();
        fs::write(&tr, format!(
            "{}\n{}\n",
            json!({ "type": "USER_INPUT", "status": "DONE", "content": "Do it" }),
            json!({ "type": "PLANNER_RESPONSE", "status": "DONE", "content": content }),
        )).unwrap();
        tr
    };
    let tr_idle = write_tr(conv_idle, "Finished cleanly.");
    let tr_busy = write_tr(conv_busy, "Intermediate note.");

    // Backdate mtime by 30 seconds so the >=5s settle guard passes.
    let old_time = std::time::SystemTime::now() - Duration::from_secs(30);
    let set_mtime = |p: &Path| {
        let f = fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(old_time).unwrap();
    };
    set_mtime(&tr_idle);
    set_mtime(&tr_busy);

    #[cfg(unix)]
    let (mut p_idle, mut p_busy) = (
        Command::new("sleep").arg("60").spawn().unwrap(),
        Command::new("sleep").arg("60").spawn().unwrap(),
    );
    #[cfg(windows)]
    let (mut p_idle, mut p_busy) = (
        Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap(),
        Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap(),
    );
    let (pid_idle, pid_busy) = (p_idle.id(), p_busy.id());

    fs::write(
        cli_store.join("log").join("cli-20261229_200001.log"),
        format!(
            "I1229 20:00:01.000 10 server.go:4855] Starting language server process with pid {pid_idle}\n\
             I1229 20:00:02.000 10 server.go:1563] Created conversation {conv_idle} (backend=UNSPECIFIED)\n"
        ),
    ).unwrap();
    fs::write(
        cli_store.join("log").join("cli-20261229_200003.log"),
        format!(
            "I1229 20:00:03.000 10 server.go:4855] Starting language server process with pid {pid_busy}\n\
             I1229 20:00:04.000 10 server.go:1563] Created conversation {conv_busy} (backend=UNSPECIFIED)\n"
        ),
    ).unwrap();

    env.ok(&["add", "--provider", "antigravity", "--place", "terminal", "Stuck idle CLI"]);
    env.ok(&["add", "--provider", "antigravity", "--place", "terminal", "Actually busy CLI"]);
    let lock1 = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(state_dir.join("task-1.lock")).unwrap();
    let lock2 = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(state_dir.join("task-2.lock")).unwrap();
    lock1.try_lock().unwrap();
    lock2.try_lock().unwrap();
    let conn = Connection::open(state_dir.join("board.sqlite3")).unwrap();
    conn.execute(
        "UPDATE tasks SET state='running', attempt=1, pid=?1, updated=unixepoch()-60, attention='working', session='' WHERE id=1",
        [pid_idle],
    ).unwrap();
    conn.execute(
        "UPDATE tasks SET state='running', attempt=1, pid=?1, updated=unixepoch()-60, attention='working', session='' WHERE id=2",
        [pid_busy],
    ).unwrap();
    drop(conn);

    let list = env.json(&["list", "--json"]);
    let tasks = list["tasks"].as_array().unwrap();
    let t_idle = tasks.iter().find(|t| t["id"] == 1).unwrap();
    let t_busy = tasks.iter().find(|t| t["id"] == 2).unwrap();

    assert_eq!(t_idle["session"], conv_idle, "idle task should attach its real conversation id");
    assert_eq!(t_idle["attention"], "idle", "idle CLI task must move out of working");
    assert_eq!(t_idle["group"], "review", "idle CLI task must move to Review");
    assert_eq!(t_idle["line"], "Finished cleanly.");

    assert_eq!(t_busy["group"], "running", "CLI task marked RUNNING in antigravity-cli must stay Running despite stale panel mirror");
    assert_eq!(t_busy["attention"], "working");

    drop((lock1, lock2));
    let _ = p_idle.kill();
    let _ = p_idle.wait();
    let _ = p_busy.kill();
    let _ = p_busy.wait();
}

#[test]
fn idle_agy_presence_lock_updates_external_task_to_review() {
    let env = Env::new("reload-presence-lock-");
    let proj = env.root.join("project");
    let store = env.root.join("user").join(".gemini").join("antigravity-cli");
    fs::create_dir_all(&store).unwrap();
    let cid = "55555555-5555-4555-8555-555555555555";
    let to_uri = |p: &Path| {
        let s = p.to_string_lossy().to_string();
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/");
        serde_json::to_string(&vec![format!("file:///{}", s.trim_start_matches('/'))]).unwrap()
    };
    let conn = Connection::open(store.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT '',
            not_fully_idle INTEGER NOT NULL DEFAULT 0,
            workspace_uris TEXT NOT NULL DEFAULT '[]',
            killed INTEGER NOT NULL DEFAULT 0,
            has_waiting_steps INTEGER NOT NULL DEFAULT 0,
            parent_conversation_id TEXT NOT NULL DEFAULT '',
            spawner_conversation_id TEXT NOT NULL DEFAULT '',
            non_top_level INTEGER NOT NULL DEFAULT 0,
            source TEXT NOT NULL DEFAULT '',
            app_data_dir TEXT NOT NULL DEFAULT ''
        );",
    ).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1,'External Presence','CASCADE_RUN_STATUS_IDLE',0,?2,0,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli')",
        rusqlite::params![cid, to_uri(&proj)],
    ).unwrap();
    drop(conn);
    let tr = store.join("brain").join(cid).join(".system_generated").join("logs").join("transcript.jsonl");
    fs::create_dir_all(tr.parent().unwrap()).unwrap();
    fs::write(&tr, format!("{}\n", json!({ "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Done." }))).unwrap();

    // Fake /proc holds only presence/<cid>.lock (closed conversations/<cid>.db).
    let proc_dir = env.root.join("fake-proc");
    let pdir = proc_dir.join("9200");
    fs::create_dir_all(pdir.join("fd")).unwrap();
    fs::write(pdir.join("comm"), "agy\n").unwrap();
    fs::write(pdir.join("cmdline"), b"agy\0").unwrap();
    fs::write(pdir.join("cwd"), proj.to_string_lossy().as_bytes()).unwrap();
    fs::write(pdir.join("fd").join("3"), store.join("presence").join(format!("{cid}.lock")).to_string_lossy().as_bytes()).unwrap();

    let mut cfg = DiscoverConfig::default();
    cfg.agy_stores.push(store);
    cfg.proc_dir = Some(proc_dir);
    let report = discover_sessions_with_liveness(&proj, &cfg, &HashSet::new(), &Tombstones::new(), |_| false);
    assert_eq!(report.sessions.len(), 1);
    assert_eq!(report.sessions[0].session_id, cid);
    assert_eq!(report.sessions[0].status, FoundStatus::Review);

    // Adopt as running with a live PID first, then feed the discovered review status -> updates external task to review/idle.
    #[cfg(unix)]
    let mut proc_h = Command::new("sleep").arg("60").spawn().unwrap();
    #[cfg(windows)]
    let mut proc_h = Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();
    let pid_s = proc_h.id().to_string();

    let adopted = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "terminal",
        "--session", cid, "--state", "running", "--pid", &pid_s, "--title", "External Presence", "--json",
    ]);
    assert_eq!(adopted, json!({ "action": "adopted", "id": 1 }));
    let updated = env.json(&[
        "adopt", "--provider", "antigravity", "--place", "terminal",
        "--session", cid, "--state", "review", "--pid", &pid_s, "--title", "External Presence", "--json",
    ]);
    assert_eq!(updated, json!({ "action": "updated", "id": 1 }));
    let t = env.task(1);
    assert_eq!(t["attention"], "idle");
    assert_eq!(t["group"], "review");
    let _ = proc_h.kill();
    let _ = proc_h.wait();
}
