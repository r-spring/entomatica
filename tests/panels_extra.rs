//! Wave 3 panels-extra: the Grok relay (`entomatica-grok`, F131).
//!
//! Uses `entomatica::grok_panel` directly. The relay is run for real, as the Grok extension runs
//! it, with this test program standing in for `grok` (libtest runs only `grok_stand_in` when
//! started with the relay's `agent ... stdio` words). No real Grok, editor or provider folder is
//! used: everything lives in a temporary ENTOMATICA_HOME.
use entomatica::grok_panel;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");
const CODEX_RELAY: &str = env!("CARGO_BIN_EXE_entomatica-codex");
const RELAY: &str = env!("CARGO_BIN_EXE_entomatica-grok");
const WAIT: Duration = Duration::from_secs(15);
static GROK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn no_window(command: &mut Command) -> &mut Command {
    for name in [
        "ENTOMATICA_TASK",
        "ENTOMATICA_ATTEMPT",
        "ENTOMATICA_PROJECT",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "GROK_HOME",
    ] {
        command.env_remove(name);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

#[test]
fn owner_lines_are_requests_only() {
    use grok_panel::validate_owner_request as check;
    let prompt = json!({ "id": "ento-1", "method": "session/prompt", "params": { "sessionId": "s-1", "prompt": [] } });
    assert!(check(&prompt, true).is_ok());
    assert!(check(&prompt, false).is_err(), "nothing goes before initialize is answered");
    // Never an answer, never an unmarked or relay-reserved id, never another method.
    assert!(check(&json!({ "id": "ento-2", "result": {} }), true).is_err());
    assert!(check(&json!({ "id": "ento-2", "method": "session/prompt", "error": {}, "params": { "sessionId": "s" } }), true).is_err());
    assert!(check(&json!({ "id": 7, "method": "session/new" }), true).is_err());
    assert!(check(&json!({ "id": "ento-relay-load", "method": "session/load" }), true).is_err());
    assert!(check(&json!({ "id": "ento-3", "method": "session/request_permission" }), true).is_err());
    assert!(check(&json!({ "id": "ento-4", "method": "session/prompt", "params": { "sessionId": "../x" } }), true).is_err());
    // Stop: the ACP cancel notice goes without an id.
    assert!(check(&json!({ "method": "session/cancel", "params": { "sessionId": "s-1" } }), true).is_ok());
    assert!(check(&json!({ "method": "session/new" }), true).is_err());

    assert_eq!(grok_panel::resume_op(&json!({ "op": "resume", "sessionId": "s-1" })), Ok(("s-1".to_owned(), None)));
    assert!(grok_panel::resume_op(&json!({ "op": "resume", "sessionId": "pending" })).is_err());
    assert!(grok_panel::resume_op(&json!({ "op": "resume", "sessionId": "s", "cwd": "relative" })).is_err());

    assert_eq!(grok_panel::quote_prompt("a\r\nb\n"), "> a\n> b\n> ");
    assert!(grok_panel::is_user_wait_method("session/request_permission"));
    assert!(grok_panel::is_user_wait_method("_x.ai/exit_plan_mode"));

    // quoted_replay is strictly scoped to the held session id.
    let replay = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "old-9",
            "update": { "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "hi" } }
        }
    });
    assert!(grok_panel::quoted_replay(&replay, "old-9").is_some());
    assert!(grok_panel::quoted_replay(&replay, "other-session").is_none());
}

/// The fake `grok`: a few ACP answers, and an echo of any other line so the test can see it
/// arrived byte for byte. Runs only when the relay starts this program.
#[test]
#[ignore = "started by the relay as its grok"]
fn grok_stand_in() {
    if std::env::var_os("PANELS_EXTRA_STAND_IN").is_none() {
        return;
    }
    let mut out = std::io::stdout().lock();
    let mut say = |v: Value| {
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    say(json!({ "jsonrpc": "2.0", "method": "stand-in/ready" }));
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
        let id = m["id"].clone();
        let sid = m["params"]["sessionId"].clone();
        match m["method"].as_str().unwrap_or_default() {
            "initialize" => say(json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": 1 } })),
            "session/new" => say(json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": "new-1" } })),
            "session/load" => {
                say(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": sid,
                    "update": { "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "old\nline" } } } }));
                say(json!({ "jsonrpc": "2.0", "id": id, "result": { "modes": null, "loadedCwd": m["params"]["cwd"] } }));
            }
            "session/prompt" => say(json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn",
                "_got": m["params"]["prompt"][0]["text"], "_quote": m.get("quote").is_some() } })),
            "session/cancel" => say(json!({ "jsonrpc": "2.0", "method": "stand-in/cancelled", "params": { "sessionId": sid, "id": id } })),
            "test/permission" => say(json!({ "jsonrpc": "2.0", "id": 77, "method": "session/request_permission", "params": { "sessionId": sid } })),
            _ => say(json!({ "jsonrpc": "2.0", "method": "stand-in/echo", "params": { "line": line } })),
        }
    }
}

struct Lines(mpsc::Receiver<String>);

impl Lines {
    fn spawn(from: impl std::io::Read + Send + 'static) -> Self {
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(from).lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Self(recv)
    }

    /// The next JSON line that passes `test`; every JSON line read on the way is kept in `seen`.
    fn until(&self, seen: &mut Vec<Value>, what: &str, test: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.0.recv_timeout(left).unwrap_or_else(|_| panic!("no {what} within {WAIT:?}; saw {seen:#?}"));
            // libtest's own words from the stand-in pass through too: not JSON, skipped.
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            seen.push(v.clone());
            if test(&v) {
                return v;
            }
        }
    }
}

#[test]
fn relay_passes_lines_and_adds_only_the_board_prompt_resume_and_cancel() {
    let _guard = GROK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    let me = std::env::current_exe().unwrap();
    std::fs::write(home.path().join(grok_panel::NAMES), format!("{}\n", me.display())).unwrap();
    // `connect` below finds the announcement in this process's ENTOMATICA_HOME.
    std::env::set_var("ENTOMATICA_HOME", home.path());

    let mut command = Command::new(RELAY);
    command
        .args(["agent", "-q", "--include-ignored", "--exact", "grok_stand_in", "--nocapture", "stdio"])
        .env("ENTOMATICA_HOME", home.path())
        .env("PANELS_EXTRA_STAND_IN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut relay = command.spawn().unwrap();
    let mut ext = relay.stdin.take().unwrap();
    let from_relay = Lines::spawn(relay.stdout.take().unwrap());
    let mut seen = Vec::new();
    let mut to_relay = |v: &str| {
        ext.write_all(v.as_bytes()).unwrap();
        ext.write_all(b"\n").unwrap();
        ext.flush().unwrap();
    };

    from_relay.until(&mut seen, "stand-in ready", |v| v["method"] == "stand-in/ready");
    to_relay(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#);
    from_relay.until(&mut seen, "initialize answer", |v| v["id"] == 1);

    // The relay announces this window (its parent: this test) with a token only this user reads.
    let window = std::process::id();
    let file = grok_panel::announced(window).unwrap();
    let deadline = Instant::now() + WAIT;
    while !file.exists() {
        assert!(Instant::now() < deadline, "no announcement at {}", file.display());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(grok_panel::connect_with_token(window, "wrong").is_ok_and(|mut l| {
        let mut line = String::new();
        // A wrong token is dropped without a word.
        l.recv.read_line(&mut line).map(|n| n == 0).unwrap_or(true)
    }));
    let mut link = grok_panel::connect(window).unwrap();
    let owner_lines = Lines::spawn(link.recv);
    let mut told = Vec::new();
    owner_lines.until(&mut told, "relay hello", |v| v.get("relay").is_some());
    let mut ask = |v: Value| {
        link.send.write_all(format!("{v}\n").as_bytes()).unwrap();
        link.send.flush().unwrap();
    };

    // An owner may never answer anything.
    ask(json!({ "id": "ento-1", "result": { "outcome": "allow" } }));
    owner_lines.until(&mut told, "refusal", |v| v["refused"]["id"] == "ento-1");

    // An extension line the relay has no part in passes byte for byte.
    let custom = r#"{"jsonrpc":"2.0","id":7,"method":"x.ai/custom","params":{"a":[1,2],"b":"\u00e9"}}"#;
    to_relay(custom);
    let echo = from_relay.until(&mut seen, "echo", |v| v["method"] == "stand-in/echo");
    assert_eq!(echo["params"]["line"], custom);

    // Resume: the extension's next session/new loads the card's session instead.
    ask(json!({ "op": "resume", "sessionId": "old-9" }));
    owner_lines.until(&mut told, "armed", |v| v["armed"]["sessionId"] == "old-9");
    to_relay(r#"{"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/w","mcpServers":[]}}"#);
    let replay = from_relay.until(&mut seen, "quoted replay", |v| v["method"] == "session/update");
    assert_eq!(replay["params"]["update"]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(replay["params"]["update"]["content"]["text"], "\n\n> old\n> line\n\n");
    let loaded = from_relay.until(&mut seen, "session/new answer", |v| v["id"] == 2);
    assert_eq!(loaded["result"]["sessionId"], "old-9");
    assert_eq!(loaded["result"]["loadedCwd"], "/w");
    owner_lines.until(&mut told, "resume loaded", |v| v["resume"]["loaded"] == "old-9");

    // A board prompt: shown quoted in the panel, sent to Grok without `quote`, answered to the
    // owner only.
    ask(json!({ "id": "ento-2", "method": "session/prompt", "quote": "hello\nthere",
        "params": { "sessionId": "old-9", "prompt": [{ "type": "text", "text": "brief\n\nhello\nthere" }] } }));
    let shown = from_relay.until(&mut seen, "board prompt", |v| v["method"] == "session/update");
    assert_eq!(shown["params"]["sessionId"], "old-9");
    assert_eq!(shown["params"]["update"]["content"]["text"], "\n\n> From the Entomatica board:\n> hello\n> there\n\n");
    // The relay's word that it sent the line and the answer to it come in either order.
    let answer = owner_lines.until(&mut told, "prompt answer", |v| v["server"]["id"] == "ento-2");
    if !told.iter().any(|v| v["sent"]["id"] == "ento-2") {
        owner_lines.until(&mut told, "sent", |v| v["sent"]["id"] == "ento-2");
    }
    assert_eq!(answer["server"]["result"]["_got"], "brief\n\nhello\nthere");
    assert_eq!(answer["server"]["result"]["_quote"], false);

    // Stop goes as the ACP cancel notice.
    ask(json!({ "method": "session/cancel", "params": { "sessionId": "old-9" } }));
    let cancelled = from_relay.until(&mut seen, "cancel", |v| v["method"] == "stand-in/cancelled");
    assert_eq!(cancelled["params"], json!({ "sessionId": "old-9", "id": null }));

    assert!(
        !seen.iter().any(|v| v["id"].as_str().is_some_and(|i| i.starts_with("ento-"))),
        "an answer to the relay or an owner reached the extension: {seen:#?}"
    );

    drop(to_relay);
    drop(ext);
    let status = relay.wait().unwrap();
    assert!(status.success(), "relay ended with {status}");
    assert!(!file.exists(), "the relay left its announcement behind");
}

#[test]
fn grok_relay_forwards_user_wait_resolution_and_disconnects_cleanly() {
    let _guard = GROK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    let me = std::env::current_exe().unwrap();
    std::fs::write(home.path().join(grok_panel::NAMES), format!("{}\n", me.display())).unwrap();
    std::env::set_var("ENTOMATICA_HOME", home.path());

    let mut command = Command::new(RELAY);
    no_window(&mut command);
    let mut relay = command
        .args(["agent", "-q", "--include-ignored", "--exact", "grok_stand_in", "--nocapture", "stdio"])
        .env("ENTOMATICA_HOME", home.path())
        .env("PANELS_EXTRA_STAND_IN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut ext = relay.stdin.take().unwrap();
    let from_relay = Lines::spawn(relay.stdout.take().unwrap());
    let mut seen = Vec::new();
    let mut to_relay = |v: &str| {
        ext.write_all(v.as_bytes()).unwrap();
        ext.write_all(b"\n").unwrap();
        ext.flush().unwrap();
    };

    from_relay.until(&mut seen, "stand-in ready", |v| v["method"] == "stand-in/ready");
    to_relay(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#);
    from_relay.until(&mut seen, "initialize answer", |v| v["id"] == 1);

    let window = std::process::id();
    let file = grok_panel::announced(window).unwrap();
    let deadline = Instant::now() + WAIT;
    while !file.exists() {
        assert!(Instant::now() < deadline, "no announcement at {}", file.display());
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut link = grok_panel::connect(window).unwrap();
    let owner_lines = Lines::spawn(link.recv);
    let mut told = Vec::new();
    owner_lines.until(&mut told, "relay hello", |v| v["relay"]["ready"] == true);
    let mut ask = |v: Value| {
        link.send.write_all(format!("{v}\n").as_bytes()).unwrap();
        link.send.flush().unwrap();
    };

    // Owner session/new binds a new session id.
    ask(json!({ "id": "ento-10", "method": "session/new", "params": { "cwd": "/w", "mcpServers": [] } }));
    let created = owner_lines.until(&mut told, "session/new reply", |v| v["server"]["id"] == "ento-10");
    if !told.iter().any(|v| v["sent"]["id"] == "ento-10") {
        owner_lines.until(&mut told, "session/new sent", |v| v["sent"]["id"] == "ento-10");
    }
    assert_eq!(created["server"]["result"]["sessionId"], "new-1");

    // Server user-wait request reaches BOTH extension and owner; relay never answers it.
    to_relay(r#"{"jsonrpc":"2.0","method":"test/permission","params":{"sessionId":"new-1"}}"#);
    let ext_perm = from_relay.until(&mut seen, "permission to extension", |v| v["id"] == 77);
    assert_eq!(ext_perm["method"], "session/request_permission");
    let owner_perm = owner_lines.until(&mut told, "permission to owner", |v| v["server"]["id"] == 77);
    assert_eq!(owner_perm["server"]["method"], "session/request_permission");
    assert!(grok_panel::is_user_wait_method(owner_perm["server"]["method"].as_str().unwrap()));

    // Owner trying to answer the user-wait request is refused.
    ask(json!({ "id": 77, "result": { "decision": "allow" } }));
    owner_lines.until(&mut told, "answer refused", |v| v["refused"]["id"] == 77);

    // Extension user resolution notifies owner.
    to_relay(r#"{"jsonrpc":"2.0","id":77,"result":{"decision":"allow"}}"#);
    let resolved = owner_lines.until(&mut told, "extension resolved", |v| v["extension"]["resolved"] == 77);
    assert_eq!(resolved["extension"]["session"], "new-1");

    // Owner prompt + cancel + clean disconnect.
    ask(json!({ "id": "ento-11", "method": "session/prompt", "params": { "sessionId": "new-1", "prompt": [{ "type": "text", "text": "hi" }] } }));
    let prompt_done = owner_lines.until(&mut told, "prompt result", |v| v["server"]["id"] == "ento-11");
    assert_eq!(prompt_done["server"]["result"]["stopReason"], "end_turn");

    ask(json!({ "method": "session/cancel", "params": { "sessionId": "new-1" } }));
    from_relay.until(&mut seen, "cancel reached stand-in", |v| v["method"] == "stand-in/cancelled");

    drop(ask);
    drop(link.send);
    drop(to_relay);
    drop(ext);
    let status = relay.wait().unwrap();
    assert!(status.success(), "relay ended with {status}");
    assert!(!file.exists(), "the relay left its announcement behind");
}

/// Stand-in Codex app-server for F195 Goal mode end-to-end verification.
#[test]
#[ignore = "started by entomatica-codex as its codex"]
fn codex_stand_in() {
    if std::env::var_os("PANELS_EXTRA_CODEX_STAND_IN").is_none() {
        return;
    }
    let mut out = std::io::stdout().lock();
    let mut say = |v: Value| {
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    let mut goal_status = "active".to_owned();
    let mut goal_objective = "Ship goal".to_owned();
    say(json!({ "jsonrpc": "2.0", "method": "codex-stand-in/ready" }));
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
        let id = m["id"].clone();
        match m["method"].as_str().unwrap_or_default() {
            "initialize" => say(json!({ "jsonrpc": "2.0", "id": id, "result": { "userAgent": "codex-stand-in" } })),
            "thread/start" => say(json!({ "jsonrpc": "2.0", "id": id, "result": { "thread": { "id": "thr-goal-1" } } })),
            "thread/name/set" => say(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
            "thread/resume" => say(json!({ "jsonrpc": "2.0", "id": id, "result": { "thread": { "id": m["params"]["threadId"] } } })),
            "turn/start" => {
                let text = m["params"]["input"][0]["text"].clone();
                say(json!({ "jsonrpc": "2.0", "id": id, "result": { "turn": { "id": "turn-1" } } }));
                say(json!({ "jsonrpc": "2.0", "method": "codex-stand-in/turn-start", "params": { "text": text } }));
                say(json!({ "jsonrpc": "2.0", "method": "turn/started", "params": { "threadId": "thr-goal-1", "turn": { "id": "turn-1" } } }));
            }
            "thread/goal/get" => {
                say(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "goal": {
                            "threadId": "thr-goal-1",
                            "objective": goal_objective,
                            "status": goal_status,
                            "tokensUsed": 2500,
                            "timeUsedSeconds": 125,
                            "tokenBudget": 5000
                        }
                    }
                }));
            }
            "thread/goal/set" => {
                if let Some(st) = m["params"]["status"].as_str() {
                    goal_status = st.to_owned();
                }
                if let Some(obj) = m["params"]["objective"].as_str() {
                    goal_objective = obj.to_owned();
                }
                say(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "goal": {
                            "threadId": "thr-goal-1",
                            "objective": goal_objective,
                            "status": goal_status,
                            "tokensUsed": 2500,
                            "timeUsedSeconds": 125,
                            "tokenBudget": 5000
                        }
                    }
                }));
            }
            "test/goal-update" => {
                say(json!({
                    "jsonrpc": "2.0",
                    "method": "thread/goal/updated",
                    "params": {
                        "threadId": "thr-goal-1",
                        "goal": {
                            "threadId": "thr-goal-1",
                            "objective": "Ship goal",
                            "status": "active",
                            "tokensUsed": 2500,
                            "timeUsedSeconds": 125,
                            "tokenBudget": 5000
                        }
                    }
                }));
            }
            "test/approval" => {
                say(json!({
                    "jsonrpc": "2.0",
                    "id": 99,
                    "method": "item/commandExecution/requestApproval",
                    "params": { "threadId": "thr-goal-1", "command": "cargo test" }
                }));
            }
            "test/goal-clear" => {
                say(json!({
                    "jsonrpc": "2.0",
                    "method": "thread/goal/cleared",
                    "params": { "threadId": "thr-goal-1" }
                }));
            }
            "test/turn-complete" => {
                say(json!({
                    "jsonrpc": "2.0",
                    "method": "turn/completed",
                    "params": { "threadId": "thr-goal-1", "turn": { "id": "turn-1", "status": "completed", "items": [] } }
                }));
            }
            "" if id == 99 => {
                // Intentionally emit string "99" to cover normalized numeric/string id matching.
                say(json!({
                    "jsonrpc": "2.0",
                    "method": "serverRequest/resolved",
                    "params": { "threadId": "thr-goal-1", "requestId": "99" }
                }));
            }
            _ => {}
        }
    }
}

fn connect_raw_relay(file: &std::path::Path) -> (BufReader<grok_panel::Pipe>, grok_panel::Pipe) {
    use interprocess::local_socket::{prelude::*, Stream};
    let info: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let name = info["name"].as_str().unwrap();
    let token = info["token"].as_str().unwrap();
    #[cfg(windows)]
    let stream = Stream::connect(name.to_ns_name::<interprocess::local_socket::GenericNamespaced>().unwrap()).unwrap();
    #[cfg(unix)]
    let stream = Stream::connect(std::path::Path::new(name).to_fs_name::<interprocess::local_socket::GenericFilePath>().unwrap()).unwrap();
    let mut link = grok_panel::Link::new(stream);
    link.send.write_all(format!("{token}\n").as_bytes()).unwrap();
    link.send.flush().unwrap();
    (link.recv, link.send)
}

#[test]
fn codex_goal_mode_tracks_budget_and_refuses_overrides() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let me = std::env::current_exe().unwrap();
    std::fs::write(home.join("codex-program"), format!("{}\n", me.display())).unwrap();

    let run_cli = |args: &[&str]| {
        let mut cmd = Command::new(CLI);
        no_window(&mut cmd);
        let out = cmd
            .args(["--project", project.to_str().unwrap()])
            .args(args)
            .env("ENTOMATICA_HOME", &home)
            .output()
            .unwrap();
        assert!(out.status.success(), "cli {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run_cli(&["init", "1"]);
    run_cli(&["add", "--provider", "codex", "--place", "panel", "--prompt", "Work goal", "Goal card"]);
    run_cli(&["start", "1"]);

    // Start entomatica-codex as the extension's app-server.
    let mut relay_cmd = Command::new(CODEX_RELAY);
    no_window(&mut relay_cmd);
    let mut relay = relay_cmd
        .args(["-q", "--include-ignored", "--exact", "codex_stand_in", "--nocapture", "app-server"])
        .env("ENTOMATICA_HOME", &home)
        .env("PANELS_EXTRA_CODEX_STAND_IN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut ext = relay.stdin.take().unwrap();
    let from_relay = Lines::spawn(relay.stdout.take().unwrap());
    let mut ext_seen = Vec::new();
    let mut ext_send = |v: Value| {
        writeln!(ext, "{v}").unwrap();
        ext.flush().unwrap();
    };
    from_relay.until(&mut ext_seen, "codex stand-in ready", |v| v["method"] == "codex-stand-in/ready");

    let window = std::process::id();
    let announced = home.join("codex-relay").join(format!("{window}.json"));
    let deadline = Instant::now() + WAIT;
    while !announced.exists() {
        assert!(Instant::now() < deadline, "no codex relay announcement");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Start the panel owner (`entomatica panel 1 --window <pid>`).
    let mut panel_cmd = Command::new(CLI);
    no_window(&mut panel_cmd);
    let mut panel = panel_cmd
        .args(["--project", project.to_str().unwrap(), "panel", "1", "--window", &window.to_string()])
        .env("ENTOMATICA_HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut win_in = panel.stdin.take().unwrap();
    let from_panel = Lines::spawn(panel.stdout.take().unwrap());
    let mut win_seen = Vec::new();
    let mut win_send = |v: Value| {
        writeln!(win_in, "{v}").unwrap();
        win_in.flush().unwrap();
    };

    from_panel.until(&mut win_seen, "panel ready", |v| v.get("ready").is_some());
    ext_send(json!({ "id": 1, "method": "initialize", "params": {} }));
    from_relay.until(&mut ext_seen, "initialize answer", |v| v["id"] == 1);
    let open = from_panel.until(&mut win_seen, "open thread", |v| v.get("open").is_some());
    assert_eq!(open["open"]["thread"], "thr-goal-1");
    ext_send(json!({ "id": 2, "method": "thread/resume", "params": { "threadId": "thr-goal-1" } }));
    from_relay.until(&mut ext_seen, "turn started", |v| v["method"] == "turn/started");

    // 1. thread/goal/updated flows through entomatica-codex -> codex_panel -> codex.goal fact + window.
    ext_send(json!({ "method": "test/goal-update", "params": {} }));
    let goal_msg = from_panel.until(&mut win_seen, "goal updated", |v| v.get("goal").is_some());
    assert_eq!(goal_msg["goal"]["status"], "active");
    assert_eq!(goal_msg["goal"]["tokensUsed"], 2500);
    assert_eq!(goal_msg["goal"]["tokenBudget"], 5000);
    assert_eq!(goal_msg["goal"]["budgetPercent"], 50);
    assert_eq!(goal_msg["goal"]["budgetRemaining"], 2500);
    assert_eq!(goal_msg["goal"]["label"], "Goal active");

    let db = rusqlite::Connection::open(project.join(".entomatica").join("board.sqlite3")).unwrap();
    let read_goal_fact = || -> String {
        db.query_row("SELECT value FROM facts WHERE task=1 AND key='codex.goal'", [], |r| r.get(0)).unwrap()
    };
    let stored: Value = serde_json::from_str(&read_goal_fact()).unwrap();
    assert_eq!(stored["budgetPercent"], 50);
    assert_eq!(stored["objective"], "Ship goal");

    // 2. Relay enforces zero budget overrides on thread/goal/set and zero auto-approvals.
    let (raw_recv, mut raw_send) = connect_raw_relay(&announced);
    let raw_lines = Lines::spawn(raw_recv);
    let mut raw_seen = Vec::new();
    raw_lines.until(&mut raw_seen, "raw relay ready", |v| v["relay"]["ready"] == true);
    writeln!(raw_send, "{}", json!({ "id": "ento-override", "method": "thread/goal/set", "params": { "threadId": "thr-goal-1", "status": "active", "tokenBudget": 999999 } })).unwrap();
    raw_send.flush().unwrap();
    let refused = raw_lines.until(&mut raw_seen, "budget override refused", |v| v["refused"]["id"] == "ento-override");
    assert!(refused["refused"]["why"].as_str().unwrap().contains("budget override"));
    writeln!(raw_send, "{}", json!({ "id": "ento-nested-override", "method": "thread/goal/set", "params": { "threadId": "thr-goal-1", "goal": { "tokenBudget": 999999 } } })).unwrap();
    raw_send.flush().unwrap();
    let nested_refused = raw_lines.until(&mut raw_seen, "nested budget override refused", |v| v["refused"]["id"] == "ento-nested-override");
    assert!(nested_refused["refused"]["why"].as_str().unwrap().contains("budget override"));
    writeln!(raw_send, "{}", json!({ "id": "ento-approve", "result": { "decision": "accept" } })).unwrap();
    raw_send.flush().unwrap();
    raw_lines.until(&mut raw_seen, "auto-approve refused", |v| v["refused"]["id"] == "ento-approve");

    // Invalid UTF-8 and over-long lines are drained/skipped without breaking framing or dropping the owner.
    raw_send.write_all(&[0xff, 0xfe, b'\n']).unwrap();
    raw_send.flush().unwrap();
    raw_lines.until(&mut raw_seen, "bad utf8 refused", |v| v["refused"]["why"].as_str().is_some_and(|w| w.contains("UTF-8")));
    let chunk = vec![b'x'; 1 << 20];
    for _ in 0..17 {
        raw_send.write_all(&chunk).unwrap();
    }
    raw_send.write_all(b"\n").unwrap();
    writeln!(raw_send, "{}", json!({ "id": "ento-after-long", "result": {} })).unwrap();
    raw_send.flush().unwrap();
    raw_lines.until(&mut raw_seen, "too-long refused", |v| v["refused"]["why"].as_str().is_some_and(|w| w.contains("longer")));
    raw_lines.until(&mut raw_seen, "frame after too-long intact", |v| v["refused"]["id"] == "ento-after-long");

    // 3. Pause goal works; pending approval blocks resume until resolved by the user in the panel.
    win_send(json!({ "goal": "pause", "objective": "Wrong objective" }));
    let stale = from_panel.until(&mut win_seen, "stale pause refused", |v| v.get("error").is_some());
    assert!(stale["error"].as_str().unwrap().contains("goal changed"));

    win_send(json!({ "goal": "pause", "objective": "Ship goal" }));
    let paused = from_panel.until(&mut win_seen, "goal paused", |v| v["goal"]["status"] == "paused");
    assert_eq!(paused["goal"]["needsAttention"], true);

    ext_send(json!({ "method": "test/approval", "params": {} }));
    from_relay.until(&mut ext_seen, "approval reached extension", |v| v["id"] == 99);
    // Wait until the owner records the pending question before attempting resume.
    let deadline = Instant::now() + WAIT;
    loop {
        let task_out = run_cli(&["show", "1", "--json"]);
        let shown: Value = serde_json::from_str(&task_out).unwrap();
        if shown["task"]["attention"] == "asked" {
            break;
        }
        assert!(Instant::now() < deadline, "panel never recorded pending approval");
        std::thread::sleep(Duration::from_millis(50));
    }
    win_send(json!({ "goal": "resume", "objective": "Ship goal" }));
    let blocked = from_panel.until(&mut win_seen, "resume blocked by approval", |v| v["error"].as_str().is_some_and(|e| e.contains("waiting for your answer")));
    assert!(blocked["error"].as_str().unwrap().contains("Resolve it in the panel"));

    // User resolves approval in extension (stand-in replies with string "99" for numeric id 99);
    // resume must no longer be blocked by the stale question.
    ext_send(json!({ "id": 99, "result": { "decision": "accept" } }));
    from_relay.until(&mut ext_seen, "approval resolved", |v| v["method"] == "serverRequest/resolved");
    let deadline = Instant::now() + WAIT;
    loop {
        let task_out = run_cli(&["show", "1", "--json"]);
        let shown: Value = serde_json::from_str(&task_out).unwrap();
        if shown["task"]["attention"] == "working" {
            break;
        }
        assert!(Instant::now() < deadline, "panel never cleared resolved approval");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Resume goal now succeeds and flips status back to active in SQLite.
    win_send(json!({ "goal": "resume", "objective": "Ship goal" }));
    let resumed_goal = from_panel.until(&mut win_seen, "goal resumed active", |v| v["goal"]["status"] == "active");
    assert_eq!(resumed_goal["goal"]["objective"], "Ship goal");
    let stored_resumed: Value = serde_json::from_str(&read_goal_fact()).unwrap();
    assert_eq!(stored_resumed["status"], "active");

    ext_send(json!({ "method": "test/turn-complete", "params": {} }));
    from_relay.until(&mut ext_seen, "turn completed", |v| v["method"] == "turn/completed");

    ext_send(json!({ "method": "test/goal-clear", "params": {} }));
    let cleared = from_panel.until(&mut win_seen, "goal cleared", |v| v.get("goal").is_some_and(Value::is_null));
    assert!(cleared["goal"].is_null());
    assert_eq!(read_goal_fact(), "null");

    // Clean shutdown.
    win_send(json!({ "end": "closed", "why": "test finished" }));
    from_panel.until(&mut win_seen, "panel ended", |v| v.get("ended").is_some());
    drop(win_send);
    drop(win_in);
    assert!(panel.wait().unwrap().success());
    drop(raw_send);
    drop(ext_send);
    drop(ext);
    assert!(relay.wait().unwrap().success());
}

#[test]
fn codex_panel_reopen_emits_seen_and_resumes_paused_goal() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let me = std::env::current_exe().unwrap();
    std::fs::write(home.join("codex-program"), format!("{}\n", me.display())).unwrap();

    let run_cli = |args: &[&str]| {
        let mut cmd = Command::new(CLI);
        no_window(&mut cmd);
        let out = cmd
            .args(["--project", project.to_str().unwrap()])
            .args(args)
            .env("ENTOMATICA_HOME", &home)
            .output()
            .unwrap();
        assert!(out.status.success(), "cli {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run_cli(&["init", "1"]);
    run_cli(&["add", "--provider", "codex", "--place", "panel", "--goal", "--prompt", "Ship goal", "Reopen goal"]);
    run_cli(&["start", "1"]);

    let mut relay_cmd = Command::new(CODEX_RELAY);
    no_window(&mut relay_cmd);
    let mut relay = relay_cmd
        .args(["-q", "--include-ignored", "--exact", "codex_stand_in", "--nocapture", "app-server"])
        .env("ENTOMATICA_HOME", &home)
        .env("PANELS_EXTRA_CODEX_STAND_IN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut ext = relay.stdin.take().unwrap();
    let from_relay = Lines::spawn(relay.stdout.take().unwrap());
    let mut ext_seen = Vec::new();
    let mut ext_send = |v: Value| {
        writeln!(ext, "{v}").unwrap();
        ext.flush().unwrap();
    };
    from_relay.until(&mut ext_seen, "codex stand-in ready", |v| v["method"] == "codex-stand-in/ready");

    let window = std::process::id();
    let announced = home.join("codex-relay").join(format!("{window}.json"));
    let deadline = Instant::now() + WAIT;
    while !announced.exists() {
        assert!(Instant::now() < deadline, "no codex relay announcement");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Attempt 1: create thread and pause goal, then close cleanly to review.
    let spawn_panel = || {
        let mut panel_cmd = Command::new(CLI);
        no_window(&mut panel_cmd);
        panel_cmd
            .args(["--project", project.to_str().unwrap(), "panel", "1", "--window", &window.to_string()])
            .env("ENTOMATICA_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap()
    };
    let mut panel1 = spawn_panel();
    let mut win1 = panel1.stdin.take().unwrap();
    let from_panel1 = Lines::spawn(panel1.stdout.take().unwrap());
    let mut p1_seen = Vec::new();
    from_panel1.until(&mut p1_seen, "panel1 ready", |v| v.get("ready").is_some());
    ext_send(json!({ "id": 1, "method": "initialize", "params": {} }));
    from_relay.until(&mut ext_seen, "initialize answer", |v| v["id"] == 1);
    from_panel1.until(&mut p1_seen, "panel1 open", |v| v["open"]["thread"] == "thr-goal-1");
    ext_send(json!({ "id": 2, "method": "thread/resume", "params": { "threadId": "thr-goal-1" } }));
    from_relay.until(&mut ext_seen, "initial turn started", |v| v["method"] == "turn/started");
    from_panel1.until(&mut p1_seen, "initial goal active", |v| v["goal"]["status"] == "active");
    writeln!(win1, "{}", json!({ "goal": "pause", "objective": "Ship goal" })).unwrap();
    win1.flush().unwrap();
    from_panel1.until(&mut p1_seen, "goal paused", |v| v["goal"]["status"] == "paused");
    ext_send(json!({ "method": "test/turn-complete", "params": {} }));
    from_relay.until(&mut ext_seen, "turn1 complete", |v| v["method"] == "turn/completed");
    writeln!(win1, "{}", json!({ "end": "closed", "why": "closing before reopen" })).unwrap();
    win1.flush().unwrap();
    from_panel1.until(&mut p1_seen, "panel1 ended", |v| v.get("ended").is_some());
    drop(win1);
    assert!(panel1.wait().unwrap().success());

    // Attempt 2: reopen sends thread/goal/get, emits {seen:true}, resumes goal, and delivers "Resume.".
    run_cli(&["requeue", "1"]);
    run_cli(&["start", "1"]);
    let mut panel2 = spawn_panel();
    let mut win2 = panel2.stdin.take().unwrap();
    let from_panel2 = Lines::spawn(panel2.stdout.take().unwrap());
    let mut p2_seen = Vec::new();
    from_panel2.until(&mut p2_seen, "panel2 ready", |v| v["ready"]["conversation"] == "thr-goal-1");
    from_panel2.until(&mut p2_seen, "panel2 open", |v| v["open"]["thread"] == "thr-goal-1");
    let got_goal = from_panel2.until(&mut p2_seen, "reopened paused goal", |v| v["goal"]["status"] == "paused");
    assert_eq!(got_goal["goal"]["objective"], "Ship goal");
    ext_send(json!({ "id": 3, "method": "thread/resume", "params": { "threadId": "thr-goal-1" } }));
    if !p2_seen.iter().any(|v| v["seen"] == true) {
        from_panel2.until(&mut p2_seen, "panel2 seen", |v| v["seen"] == true);
    }

    writeln!(win2, "{}", json!({ "goal": "resume", "objective": "Ship goal" })).unwrap();
    win2.flush().unwrap();
    from_panel2.until(&mut p2_seen, "panel2 goal resumed active", |v| v["goal"]["status"] == "active");

    writeln!(win2, "{}", json!({ "send": "Resume." })).unwrap();
    win2.flush().unwrap();
    let sent_prompt = from_relay.until(&mut ext_seen, "turn/start Resume.", |v| v["method"] == "codex-stand-in/turn-start" && v["params"]["text"] == "Resume.");
    assert_eq!(sent_prompt["params"]["text"], "Resume.");
    from_panel2.until(&mut p2_seen, "panel2 sent", |v| v.get("sent").is_some());

    ext_send(json!({ "method": "test/turn-complete", "params": {} }));
    from_relay.until(&mut ext_seen, "turn2 complete", |v| v["method"] == "turn/completed");
    writeln!(win2, "{}", json!({ "end": "closed", "why": "test finished" })).unwrap();
    win2.flush().unwrap();
    from_panel2.until(&mut p2_seen, "panel2 ended", |v| v.get("ended").is_some());
    drop(win2);
    assert!(panel2.wait().unwrap().success());
    drop(ext_send);
    drop(ext);
    assert!(relay.wait().unwrap().success());
}

#[test]
fn grok_panel_multi_session_resume_switches_back_and_sends_prompt() {
    let _guard = GROK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let me = std::env::current_exe().unwrap();
    std::fs::write(home.join(grok_panel::NAMES), format!("{}\n", me.display())).unwrap();
    std::env::set_var("ENTOMATICA_HOME", &home);

    let run_cli = |args: &[&str]| {
        let mut cmd = Command::new(CLI);
        no_window(&mut cmd);
        let out = cmd
            .args(["--project", project.to_str().unwrap()])
            .args(args)
            .env("ENTOMATICA_HOME", &home)
            .output()
            .unwrap();
        assert!(out.status.success(), "cli {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run_cli(&["init", "1"]);
    run_cli(&["add", "--provider", "grok", "--place", "panel", "--prompt", "Initial", "Grok switch"]);
    let db = rusqlite::Connection::open(project.join(".entomatica").join("board.sqlite3")).unwrap();
    db.execute("UPDATE tasks SET state='review', attempt=1, session='sess-a' WHERE id=1", []).unwrap();
    drop(db);

    let mut relay_cmd = Command::new(RELAY);
    no_window(&mut relay_cmd);
    let mut relay = relay_cmd
        .args(["agent", "-q", "--include-ignored", "--exact", "grok_stand_in", "--nocapture", "stdio"])
        .env("ENTOMATICA_HOME", &home)
        .env("PANELS_EXTRA_STAND_IN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut ext = relay.stdin.take().unwrap();
    let from_relay = Lines::spawn(relay.stdout.take().unwrap());
    let mut ext_seen = Vec::new();
    let mut ext_send = |v: &str| {
        ext.write_all(v.as_bytes()).unwrap();
        ext.write_all(b"\n").unwrap();
        ext.flush().unwrap();
    };
    from_relay.until(&mut ext_seen, "grok stand-in ready", |v| v["method"] == "stand-in/ready");
    ext_send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#);
    from_relay.until(&mut ext_seen, "initialize answer", |v| v["id"] == 1);

    // Load sess-a first, then create new-1 so sess-a is known in sessions while new-1 is active in front.
    ext_send(r#"{"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"sess-a","cwd":"/w","mcpServers":[]}}"#);
    from_relay.until(&mut ext_seen, "sess-a loaded", |v| v["id"] == 2);
    ext_send(r#"{"jsonrpc":"2.0","id":3,"method":"session/new","params":{"cwd":"/w","mcpServers":[]}}"#);
    let created = from_relay.until(&mut ext_seen, "new-1 created", |v| v["id"] == 3);
    assert_eq!(created["result"]["sessionId"], "new-1");

    let window = std::process::id();
    let file = grok_panel::announced(window).unwrap();
    let deadline = Instant::now() + WAIT;
    while !file.exists() {
        assert!(Instant::now() < deadline, "no grok relay announcement");
        std::thread::sleep(Duration::from_millis(50));
    }

    run_cli(&["requeue", "1"]);
    run_cli(&["start", "1"]);
    let mut panel_cmd = Command::new(CLI);
    no_window(&mut panel_cmd);
    let mut panel = panel_cmd
        .args(["--project", project.to_str().unwrap(), "panel", "1", "--window", &window.to_string()])
        .env("ENTOMATICA_HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut win_in = panel.stdin.take().unwrap();
    let from_panel = Lines::spawn(panel.stdout.take().unwrap());
    let mut p_seen = Vec::new();
    from_panel.until(&mut p_seen, "grok panel ready", |v| v["ready"]["conversation"] == "sess-a");
    let open = from_panel.until(&mut p_seen, "grok panel open resume=true", |v| v.get("open").is_some());
    assert_eq!(open["open"], json!({ "session": "sess-a", "resume": true }));

    // Extension calls session/new (matching grok.newSession); relay rewrites it to session/load for sess-a.
    ext_send(r#"{"jsonrpc":"2.0","id":4,"method":"session/new","params":{"cwd":"/w","mcpServers":[]}}"#);
    let switched = from_relay.until(&mut ext_seen, "session/new rewritten to load sess-a", |v| v["id"] == 4);
    assert_eq!(switched["result"]["sessionId"], "sess-a");
    from_panel.until(&mut p_seen, "grok panel seen", |v| v["seen"] == true);
    let deadline = Instant::now() + WAIT;
    loop {
        let shown: Value = serde_json::from_str(&run_cli(&["show", "1", "--json"])).unwrap();
        if shown["task"]["attention"] == "idle" {
            break;
        }
        assert!(Instant::now() < deadline, "grok panel did not record attention=idle after seen");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Window sends "Resume." and relay quotes it to the extension and delivers it to grok_stand_in.
    writeln!(win_in, "{}", json!({ "send": "Resume." })).unwrap();
    win_in.flush().unwrap();
    let quoted = from_relay.until(&mut ext_seen, "quoted Resume. prompt", |v| {
        v["method"] == "session/update" && v["params"]["sessionId"] == "sess-a"
            && v["params"]["update"]["content"]["text"].as_str().is_some_and(|t| t.contains("Resume."))
    });
    assert_eq!(quoted["params"]["update"]["content"]["text"], "\n\n> From the Entomatica board:\n> Resume.\n\n");
    let sent = from_panel.until(&mut p_seen, "grok panel sent", |v| v.get("sent").is_some());
    assert_eq!(sent["sent"]["session"], "sess-a");

    writeln!(win_in, "{}", json!({ "end": "closed", "why": "test finished" })).unwrap();
    win_in.flush().unwrap();
    from_panel.until(&mut p_seen, "grok panel ended", |v| v.get("ended").is_some());
    drop(win_in);
    assert!(panel.wait().unwrap().success());
    drop(ext_send);
    drop(ext);
    assert!(relay.wait().unwrap().success());
}
