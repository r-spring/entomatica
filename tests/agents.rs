//! The agents a task's session started, read from the records each provider's own program keeps:
//! one tree at every depth for all four, what one agent did, and both as the feed sends them while
//! an agent works. The records here are made up. No provider, network or editor.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");

struct Place {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Place {
    fn new() -> Self {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
        fs::create_dir_all(&scratch).unwrap();
        let temp = tempfile::Builder::new().prefix("agents-").tempdir_in(scratch).unwrap();
        let root = temp.path().to_owned();
        fs::create_dir(root.join("project")).unwrap();
        let place = Place { _temp: temp, root };
        place.ok(&["init", "9"]);
        place
    }

    // The project and every folder of the user's are named outright, so that nothing here can reach
    // the board this test runs beside, or the sign-ins and sessions of whoever runs it.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(CLI);
        command
            .current_dir(self.root.join("project"))
            .env("ENTOMATICA_HOME", self.root.join("home"))
            .env("ENTOMATICA_HORIZON_DIR", self.root.join("horizon"))
            .env("HOME", self.root.join("user"))
            .env("USERPROFILE", self.root.join("user"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("GROK_HOME")
            .env_remove("ENTOMATICA_PROJECT")
            .env_remove("ENTOMATICA_TASK")
            .env_remove("ENTOMATICA_ATTEMPT")
            .arg("--project")
            .arg(self.root.join("project"))
            .args(args);
        command
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.command(args).stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    // A task whose session, of `provider`, keeps its record at `path`.
    fn session(&self, id: u32, provider: &str, state: &str, path: &Path) {
        let db = rusqlite::Connection::open(self.root.join("project/.entomatica/board.sqlite3")).unwrap();
        let pid: Option<u32> = (state == "running").then(std::process::id);
        db.execute("UPDATE tasks SET provider=?1,state=?2,attempt=1,session='s',pid=?3 WHERE id=?4", rusqlite::params![provider, state, pid, id]).unwrap();
        db.execute("INSERT INTO facts(task,key,value) VALUES (?1,'transcript.path',?2)", rusqlite::params![id, path.to_str().unwrap()]).unwrap();
    }

    fn write(&self, path: &str, lines: &[Value]) -> PathBuf {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&path, text).unwrap();
        path
    }

    // The tree, as `title -> (parent's id, depth, state, steps)`.
    fn tree(&self, id: &str) -> BTreeMap<String, (String, u64, String, u64)> {
        let rows: Vec<Value> = serde_json::from_str(&self.ok(&["agents", id, "--json"])).unwrap();
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        rows.iter()
            .map(|r| (text(&r["title"]), (text(&r["parent"]), r["depth"].as_u64().unwrap(), text(&r["state"]), r["steps"].as_u64().unwrap_or(0))))
            .collect()
    }
}

fn row(parent: &str, depth: u64, state: &str, steps: u64) -> (String, u64, String, u64) {
    (parent.to_owned(), depth, state.to_owned(), steps)
}

fn asked(text: &str) -> Value {
    json!({ "type": "user", "message": { "role": "user", "content": text } })
}

fn did(name: &str, id: &str, input: Value) -> Value {
    json!({ "type": "assistant", "message": { "model": "claude-opus-5-6", "stop_reason": "tool_use", "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] } })
}

fn answered(text: &str) -> Value {
    json!({ "type": "assistant", "message": { "model": "claude-opus-5-6", "stop_reason": "end_turn", "content": [{ "type": "text", "text": text }] } })
}

fn claude(place: &Place) -> PathBuf {
    let own = "claude/p/s1/subagents";
    let main = place.write("claude/p/s1.jsonl", &[asked("Lead")]);
    place.write(&format!("{own}/agent-a1.jsonl"), &[asked("Map the code"), did("Bash", "t1", json!({ "command": "ls src" }))]);
    place.write(&format!("{own}/agent-a1.meta.json"), &[json!({ "agentType": "Explore", "description": "Map code", "toolUseId": "toolu_1" })]);
    place.write(&format!("{own}/agent-a2.jsonl"), &[asked("Read the docs"), answered("Read them")]);
    place.write(&format!("{own}/agent-a2.meta.json"), &[json!({ "agentType": "researcher", "description": "Read docs", "parentAgentId": "a1" })]);
    // A workflow's agents are under its run, which names them and says how each ended.
    let run = format!("{own}/workflows/wf_1");
    place.write(&format!("{run}/agent-b1.jsonl"), &[asked("Judge it"), did("Read", "t2", json!({ "file_path": "a.md" }))]);
    place.write(&format!("{run}/agent-b1.meta.json"), &[json!({ "agentType": "workflow-subagent", "description": "judge:one", "workflowPhase": "Judge" })]);
    place.write(&format!("{run}/journal.jsonl"), &[json!({ "type": "started", "agentId": "b1" }), json!({ "type": "failed", "agentId": "b1" })]);
    place.write("claude/p/s1/workflows/scripts/review-all-wf_1.js", &[]);
    main
}

fn codex_thread(place: &Place, id: &str, parent: &str, path: &str, rest: &[Value]) -> PathBuf {
    let mut lines = vec![json!({ "type": "session_meta", "payload": { "id": id, "parent_thread_id": parent, "agent_path": path, "agent_nickname": "Nash", "subagent_history_start_ordinal": 2 } }),
        // Its parent's own history, which a forked thread starts with.
        json!({ "type": "response_item", "payload": { "type": "function_call", "name": "inherited", "arguments": "{}", "call_id": "c0" } })];
    if parent.is_empty() {
        lines = vec![json!({ "type": "session_meta", "payload": { "id": id } })];
    }
    lines.extend_from_slice(rest);
    place.write(&format!("codex/sessions/2026/01/05/rollout-2026-01-05T10-00-00-{id}.jsonl"), &lines)
}

fn codex(place: &Place) -> PathBuf {
    let id = |n: u32| format!("01a2a457-103e-77f2-b02d-{n:012}");
    let call = json!({ "type": "response_item", "payload": { "type": "function_call", "name": "exec", "arguments": "{\"command\":\"cargo test\"}", "call_id": "c1" } });
    let over = json!({ "type": "event_msg", "payload": { "type": "task_complete" } });
    let main = codex_thread(place, &id(1), "", "", &[]);
    codex_thread(place, &id(2), &id(1), "/root/check_build", &[call.clone(), over.clone()]);
    codex_thread(place, &id(3), &id(2), "/root/check_build/read_log", &[call.clone(), call, json!({ "type": "event_msg", "payload": { "type": "task_complete", "error": { "message": "Out of credits" } } })]);
    // Another session's agent, on the same day.
    codex_thread(place, &id(4), &id(9), "/root/not_ours", &[over]);
    main
}

fn grok(place: &Place) -> PathBuf {
    let main = place.write("grok/sessions/cwd/g1/chat_history.jsonl", &[]);
    let agent = |parent: &str, id: &str, title: &str, status: &str| {
        place.write(&format!("grok/sessions/cwd/{parent}/subagents/{id}/meta.json"),
            &[json!({ "subagent_id": id, "child_session_id": id, "subagent_type": "searcher", "description": title, "status": status, "tool_calls": 7 })]);
        place.write(&format!("grok/sessions/cwd/{id}/chat_history.jsonl"), &[json!({ "type": "user", "content": [{ "type": "text", "text": "<system-reminder>rules</system-reminder>Look" }] }),
            json!({ "type": "assistant", "content": "Looking", "tool_calls": [{ "id": "k1", "name": "web_fetch", "arguments": "{\"url\":\"https://example.com\"}" }], "model_id": "grok-4.7" })]);
    };
    agent("g1", "g2", "Search the archive", "completed");
    agent("g2", "g3", "Open each page", "failed");
    main
}

fn agy(place: &Place) -> PathBuf {
    let path = |id: &str| format!("agy/brain/{id}/.system_generated/logs/transcript.jsonl");
    let start = |role: &str| json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": "invoke_subagent", "args": { "Role": format!("\"{role}\""), "TypeName": "\"self\"", "Prompt": "\"Do it\"" } }] });
    let made = |id: &str| json!({ "source": "MODEL", "type": "GENERIC", "status": "DONE", "content": format!("Created At: x\nCompleted At: y\nCreated the following subagent:\n{{\n  \"conversationId\":  \"{id}\"\n}}") });
    let over = json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Finished" });
    // A file it read that holds the same words names no agent.
    let read = json!({ "source": "MODEL", "type": "GENERIC", "status": "DONE", "content": "Created At: x\nShowing lines\nCreated the following subagent:\n \"conversationId\": \"y9\"" });
    let main = place.write(&path("y1"), &[start("builder"), made("y2"), read]);
    place.write(&path("y2"), &[start("checker"), made("y3"), over.clone()]);
    place.write(&path("y3"), &[over]);
    main
}

#[test]
fn every_provider_gives_one_tree_at_every_depth() {
    let place = Place::new();
    for title in ["Claude", "Codex", "Grok", "Antigravity"] {
        place.ok(&["add", title]);
    }
    place.ok(&["add", "Subtask", "--parent", "1"]);
    // One whose terminal has gone may still be at work, so its agents may be too.
    place.session(1, "claude", "running", &claude(&place));
    place.session(2, "codex", "review", &codex(&place));
    place.session(3, "grok", "review", &grok(&place));
    place.session(4, "antigravity", "review", &agy(&place));

    let tree = place.tree("1");
    assert_eq!(tree["Map code"], row("", 1, "running", 1), "{tree:?}");
    assert_eq!(tree["Read docs"], row("a1", 2, "completed", 0));
    assert_eq!(tree["review-all"].1, 1);
    assert_eq!(tree["judge:one"], row("wf_1", 2, "failed", 1));
    assert_eq!(tree["Subtask"].1, 1, "A subtask is in its parent's tree");

    let first = "01a2a457-103e-77f2-b02d-000000000002";
    let tree = place.tree("2");
    assert_eq!(tree.len(), 3, "Its own agents only: {tree:?}");
    assert_eq!(tree["check build"], row("", 1, "completed", 1));
    assert_eq!(tree["read log"], row(first, 2, "failed", 2));

    let tree = place.tree("3");
    assert_eq!(tree["Search the archive"], row("", 1, "completed", 7));
    assert_eq!(tree["Open each page"], row("g2", 2, "failed", 7));

    let tree = place.tree("4");
    assert_eq!(tree.len(), 3, "{tree:?}");
    assert_eq!(tree["builder"], row("", 1, "completed", 1));
    assert_eq!(tree["checker"], row("y2", 2, "completed", 0));

    let kinds = |id: &str, agent: &str| -> Vec<(String, String)> {
        let all: Vec<Value> = serde_json::from_str(&place.ok(&["agents", id, agent, "--json"])).unwrap();
        all.iter().map(|e| (e["kind"].as_str().unwrap().to_owned(), e["text"].as_str().unwrap().to_owned())).collect()
    };
    let pair = |kind: &str, text: &str| (kind.to_owned(), text.to_owned());
    assert_eq!(kinds("1", "a1"), [pair("prompt", "Map the code"), pair("tool", "ls src")]);
    // Not its parent's history.
    assert_eq!(kinds("2", first), [pair("tool", "cargo test")]);
    assert_eq!(kinds("3", "g3"), [pair("prompt", "Look"), pair("text", "Looking"), pair("tool", "https://example.com")]);
    assert_eq!(kinds("4", "y3"), [pair("text", "Finished")]);
}

#[test]
fn the_feed_follows_an_agent_as_it_works() {
    let place = Place::new();
    place.ok(&["add", "Claude"]);
    place.session(1, "claude", "running", &claude(&place));
    let record = place.root.join("claude/p/s1/subagents/agent-a1.jsonl");

    let mut feed = place.command(&["follow"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let (send, lines) = mpsc::channel();
    let out = feed.stdout.take().unwrap();
    thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if send.send(serde_json::from_str::<Value>(&line).unwrap()).is_err() {
                break;
            }
        }
    });
    let find = |kind: &str, check: &dyn Fn(&Value) -> bool| -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let line = lines.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("No such {kind} line"));
            if line["type"] == kind && check(&line) {
                return line;
            }
        }
    };
    // A card need not be open for its agents to be known.
    let all = find("agents", &|_| true);
    assert_eq!((all["id"].as_u64(), all["reset"].as_bool(), all["agents"].as_array().unwrap().len()), (Some(1), Some(true), 4), "{all}");

    let mut input = feed.stdin.take().unwrap();
    writeln!(input, "{}", json!({ "type": "agent_open", "open": [{ "id": 1, "agent": "a1" }] })).unwrap();
    let log = find("agent_log", &|v| v["how"] == "start");
    assert_eq!((log["entries"].as_array().unwrap().len(), log["whole"].as_bool()), (2, Some(true)), "{log}");

    // It gets a long answer and ends its turn: only what is new is sent, and long text is cut.
    let long = "x".repeat(9000);
    let mut file = fs::OpenOptions::new().append(true).open(&record).unwrap();
    writeln!(file, "{}", json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": long }] } })).unwrap();
    writeln!(file, "{}", answered("Mapped")).unwrap();
    drop(file);
    let mut more = Vec::new();
    while more.len() < 2 {
        more.extend(find("agent_log", &|v| v["how"] == "more")["entries"].as_array().unwrap().clone());
    }
    assert_eq!((more[0]["kind"].as_str(), more[0]["call"].as_str(), more[0]["size"].as_u64()), (Some("result"), Some("t1"), Some(9000)));
    assert_eq!(more[1]["text"], "Mapped");
    let news = find("agents", &|v| v["reset"] == false);
    assert_eq!(news["agents"].as_array().unwrap().len(), 1, "Only the agent that changed: {news}");
    assert_eq!(news["agents"][0]["state"], "completed");

    writeln!(input, "{}", json!({ "type": "agent_entry", "id": 1, "agent": "a1", "o": more[0]["o"], "i": 0 })).unwrap();
    assert_eq!(find("agent_log", &|v| v["how"] == "entry")["entries"][0]["text"], long);
    drop(input);
    assert!(feed.wait().unwrap().success());
}

// A provider's program that a session, or an agent of its own, ran as a command is in the tree as well,
// with the model it was asked for, how it ended, and what it was told and said.
#[test]
fn a_provider_program_run_as_a_command_is_in_the_tree() {
    let place = Place::new();
    for title in ["Claude", "Codex", "Grok", "Antigravity"] {
        place.ok(&["add", title]);
    }
    let got = |id: &str, text: &str, error: bool| json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": id, "content": text, "is_error": error }] } });
    let bash = |id: &str, command: &str| did("Bash", id, json!({ "command": command, "description": "Ask another model" }));
    let main = place.write("claude/p/s1.jsonl", &[
        asked("Consult the others"),
        bash("c1", "codex exec -m gpt-6.2-sol 'Is it right?'"), got("c1", "It is.", false),
        bash("c2", "grok -m grok-4.7 -p 'And this?'"), got("c2", "Exit code 1\nNo sign-in", true),
        bash("c3", "agy --print 'Long one'"), got("c3", "Command running in background with ID: b77. Output is being written to: nowhere", false),
        bash("c4", "gemini -p 'Other long one'"), got("c4", "Command running in background with ID: b78. Output is being written to: nowhere", false),
        json!({ "type": "queue-operation", "operation": "enqueue", "content": "<task-notification>\n<task-id>b78</task-id>\n<status>completed</status>\n</task-notification>" }),
        bash("c5", "rg 'claude -p' docs"), got("c5", "docs/a.md", false),
    ]);
    place.write("claude/p/s1/subagents/agent-a1.jsonl", &[asked("Check"), bash("d1", "claude -p --model opus 'Below an agent'")]);
    place.write("claude/p/s1/subagents/agent-a1.meta.json", &[json!({ "agentType": "Explore", "description": "Checker" })]);
    place.session(1, "claude", "running", &main);
    let ran = |code: i64, command: &str| json!({ "type": "event_msg", "payload": { "type": "item_completed", "item": { "type": "CommandExecution", "id": "exec-1", "command": ["pwsh", "-Command", command], "status": "completed", "exit_code": code, "aggregated_output": "Looks fine" } } });
    let main = codex_thread(&place, "01a2a457-103e-77f2-b02d-000000000001", "", "", &[
        json!({ "type": "response_item", "payload": { "type": "custom_tool_call", "name": "exec", "call_id": "x1", "input": "await tools.exec_command({cmd:`claude -p --model opus 'Second view'`})" } }),
        ran(0, "claude -p --model opus 'Second view'"),
    ]);
    place.session(2, "codex", "review", &main);
    let main = place.write("grok/sessions/cwd/g1/chat_history.jsonl", &[
        json!({ "type": "assistant", "content": "", "tool_calls": [{ "id": "k1", "name": "run_terminal_command", "arguments": "{\"command\":\"codex exec 'From Grok'\"}" }] }),
        json!({ "type": "tool_result", "tool_call_id": "k1", "content": "exit: 2\nno" }),
    ]);
    place.session(3, "grok", "review", &main);
    let step = |n: u64, text: &str| json!({ "step_index": n, "source": "MODEL", "type": "GENERIC", "status": "DONE", "content": text });
    let main = place.write("agy/brain/y1/.system_generated/logs/transcript.jsonl", &[
        json!({ "step_index": 4, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": "read_file", "args": {} }, { "name": "run_command", "args": { "CommandLine": "\"claude -p 'From Antigravity'\"" } }] }),
        step(5, "Command exited with code 9."), step(6, "Command exited with code 0.\n\nYes"),
    ]);
    place.session(4, "antigravity", "review", &main);

    let tree = place.tree("1");
    assert_eq!(tree.len(), 7, "A search for the words is no run: {tree:?}");
    for (title, state) in [("Is it right?", "completed"), ("And this?", "failed"), ("Long one", "running"), ("Other long one", "completed")] {
        assert_eq!(tree[title], row("", 1, state, 0), "{title}");
    }
    assert_eq!(tree["Below an agent"], row("a1", 2, "running", 0));
    let rows: Vec<Value> = serde_json::from_str(&place.ok(&["agents", "1", "--json"])).unwrap();
    let codex = rows.iter().find(|r| r["title"] == "Is it right?").unwrap();
    assert_eq!((codex["provider"].as_str(), codex["model"].as_str(), codex["cli"].as_bool()), (Some("codex"), Some("gpt-6.2-sol"), Some(true)));
    let log: Vec<Value> = serde_json::from_str(&place.ok(&["agents", "1", codex["id"].as_str().unwrap(), "--json"])).unwrap();
    assert_eq!(log.iter().map(|e| e["text"].as_str().unwrap()).collect::<Vec<_>>(), ["Is it right?", "codex exec -m gpt-6.2-sol 'Is it right?'", "It is."]);

    // Codex names the command twice, before and after: it is one run.
    let tree = place.tree("2");
    assert_eq!((tree.len(), &tree["Second view"]), (2, &row("", 1, "completed", 0)), "{tree:?}");
    assert_eq!(place.tree("3")["From Grok"], row("", 1, "failed", 0));
    assert_eq!(place.tree("4")["From Antigravity"], row("", 1, "completed", 0));
}

#[test]
fn antigravity_swarm_workers_and_subagent_metadata_and_claude_jsonl_without_meta_are_found() {
    let place = Place::new();
    place.ok(&["add", "Antigravity Swarm"]);
    place.ok(&["add", "Claude No Meta"]);

    let agy_log = |id: &str| format!("agy/brain/{id}/.system_generated/logs/transcript.jsonl");
    let agy_sub = |parent: &str, id: &str| format!("agy/brain/{parent}/.system_generated/subagents/{id}.json");
    let agy_tool = |name: &str| json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": name, "args": {} }] });
    let agy_msg = |text: &str| json!({ "source": "MODEL", "type": "GENERIC", "status": "DONE", "content": format!("Created At: x\nCompleted At: y\n{text}") });
    let agy_over = json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Finished" });

    // Coordinator transcript has no invoke_subagent lines: swarm workers live in subagents/*.json + swarm/members.json.
    let main = place.write(&agy_log("coord1"), &[agy_tool("swarm_wait")]);
    place.write("agy/brain/coord1/.system_generated/swarm/members.json", &[json!({
        "title": "Parallel Swarm",
        "members": {
            "coordinator": { "conversation_id": "coord1", "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
            "w-running": { "conversation_id": "sw1", "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false, "applied_model": "gemini-4-neon-xhigh" },
            "w-waiting": { "conversation_id": "sw2", "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false, "model": "gemini-4-neon-high" },
            "w-done": { "conversation_id": "sw3", "role": "worker", "phase": "KILLED", "wake_mode": "working", "killed": true, "model": "gemini-4-neon-high" },
            "w-killed-mid": { "conversation_id": "sw4", "role": "worker", "phase": "KILLED", "wake_mode": "working", "killed": true, "model": "gemini-4-neon-high" },
            "w-helper": { "conversation_id": "sw5", "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false, "model": "gemini-4-neon-high" }
        }
    })]);
    for (id, role, state) in [
        ("sw1", "Swarm Worker (w-running)", "SUBAGENT_STATE_ALIVE"),
        ("sw2", "Swarm Worker (w-waiting)", "SUBAGENT_STATE_ALIVE"),
        ("sw3", "Swarm Worker (w-done)", "SUBAGENT_STATE_KILLED"),
        ("sw4", "Swarm Worker (w-killed-mid)", "SUBAGENT_STATE_KILLED"),
        ("inv1", "Audit Specialist", "SUBAGENT_STATE_KILLED"),
    ] {
        let kind = if id == "inv1" { "research" } else { "worker" };
        place.write(&agy_sub("coord1", id), &[json!({ "conversationId": id, "subagentDescriptor": { "typeName": kind, "role": role }, "state": state })]);
    }
    // Helper worker nested under w-running.
    place.write(&agy_sub("sw1", "sw5"), &[json!({ "conversationId": "sw5", "subagentDescriptor": { "typeName": "worker", "role": "Swarm Worker (w-helper)" }, "state": "SUBAGENT_STATE_ALIVE" })]);

    place.write(&agy_log("sw1"), &[agy_tool("read_file")]);
    place.write(&agy_log("sw2"), &[agy_tool("swarm_wait"), agy_msg("Waiting for a message that calls on you by name.")]);
    place.write(&agy_log("sw3"), &[agy_tool("post_message"), agy_tool("swarm_wait"), agy_msg("Waiting for a message that calls on you by name.")]);
    place.write(&agy_log("sw4"), &[agy_tool("run_command"), agy_msg("Command exited with code 1.")]);
    place.write(&agy_log("sw5"), &[agy_tool("edit_file")]);
    place.write(&agy_log("inv1"), &[agy_tool("read_file"), agy_over]);
    place.session(1, "antigravity", "running", &main);

    let tree = place.tree("1");
    assert_eq!(tree["w-running"], row("", 1, "running", 1), "{tree:?}");
    assert_eq!(tree["w-helper"], row("sw1", 2, "running", 1), "{tree:?}");
    assert_eq!(tree["w-waiting"], row("", 1, "quiet", 1), "{tree:?}");
    assert_eq!(tree["w-done"], row("", 1, "completed", 2), "{tree:?}");
    assert_eq!(tree["w-killed-mid"], row("", 1, "interrupted", 1), "{tree:?}");
    assert_eq!(tree["Audit Specialist"], row("", 1, "completed", 1), "{tree:?}");
    let rows: Vec<Value> = serde_json::from_str(&place.ok(&["agents", "1", "--json"])).unwrap();
    let w1 = rows.iter().find(|r| r["title"] == "w-running").unwrap();
    assert_eq!((w1["role"].as_str(), w1["model"].as_str()), (Some("swarm"), Some("gemini-4-neon-xhigh")));
    assert_eq!((w1["swarm_phase"].as_str(), w1["swarm_role"].as_str(), w1["wake_mode"].as_str()), (Some("working"), Some("worker"), Some("working")));
    let w2 = rows.iter().find(|r| r["title"] == "w-waiting").unwrap();
    assert_eq!((w2["swarm_phase"].as_str(), w2["wake_mode"].as_str()), (Some("waiting"), Some("mentions")));
    let w3 = rows.iter().find(|r| r["title"] == "w-done").unwrap();
    assert_eq!(w3["swarm_phase"].as_str(), Some("killed"));

    // Claude subagent whose .jsonl exists before/without a matching .meta.json is still found.
    let claude_main = place.write("claude/p/s2.jsonl", &[asked("Lead")]);
    place.write("claude/p/s2/subagents/agent-nometa1.jsonl", &[asked("Run live check"), did("Bash", "t1", json!({ "command": "cargo check" }))]);
    place.session(2, "claude", "running", &claude_main);
    let tree = place.tree("2");
    assert_eq!(tree["Run live check"], row("", 1, "running", 1), "{tree:?}");
}

#[test]
fn antigravity_db_busy_overrides_stale_parked_swarm_worker_and_reads_nested_swarms() {
    let place = Place::new();
    place.ok(&["add", "Antigravity Busy Override"]);
    let agy_log = |id: &str| format!("agy/brain/{id}/.system_generated/logs/transcript.jsonl");
    let agy_sub = |parent: &str, id: &str| format!("agy/brain/{parent}/.system_generated/subagents/{id}.json");
    let agy_tool = |name: &str| json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": name, "args": {} }] });
    let agy_msg = |text: &str| json!({ "source": "MODEL", "type": "GENERIC", "status": "DONE", "content": format!("Created At: x\nCompleted At: y\n{text}") });

    let main = place.write(&agy_log("root_ov"), &[agy_tool("swarm_wait")]);
    place.write("agy/brain/root_ov/.system_generated/swarm/members.json", &[json!({
        "members": {
            "coordinator": { "conversation_id": "root_ov", "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
            "w-woke": { "conversation_id": "w_woke", "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
            "w-parked": { "conversation_id": "w_parked", "role": "worker", "phase": "WAITING", "wake_mode": "mentions", "killed": false },
            "w-killed": { "conversation_id": "w_killed", "role": "worker", "phase": "KILLED", "wake_mode": "working", "killed": true },
            "w-stopped": { "conversation_id": "w_stopped", "role": "worker", "phase": "STOPPED", "wake_mode": "working", "killed": false }
        }
    })]);
    for (id, role, state) in [
        ("w_woke", "Swarm Worker (w-woke)", "SUBAGENT_STATE_ALIVE"),
        ("w_parked", "Swarm Worker (w-parked)", "SUBAGENT_STATE_ALIVE"),
        ("w_killed", "Swarm Worker (w-killed)", "SUBAGENT_STATE_KILLED"),
        ("w_stopped", "Swarm Worker (w-stopped)", "SUBAGENT_STATE_ALIVE"),
    ] {
        place.write(&agy_sub("root_ov", id), &[json!({ "conversationId": id, "subagentDescriptor": { "typeName": "worker", "role": role }, "state": state })]);
    }
    place.write(&agy_log("w_woke"), &[agy_tool("swarm_wait"), agy_msg("Waiting for a message that calls on you by name.")]);
    place.write(&agy_log("w_parked"), &[agy_tool("swarm_wait"), agy_msg("Waiting for a message that calls on you by name.")]);
    place.write(&agy_log("w_killed"), &[agy_tool("run_command")]);
    place.write(&agy_log("w_stopped"), &[agy_tool("run_command")]);

    // Nested swarm owned by w_woke with NO subagents/ entry.
    place.write("agy/brain/w_woke/.system_generated/swarm/members.json", &[json!({
        "members": {
            "coordinator": { "conversation_id": "w_woke", "role": "coordinator", "phase": "RUNNING", "wake_mode": "working", "killed": false },
            "nested-helper": { "conversation_id": "w_nested", "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false }
        }
    })]);
    place.write(&agy_log("w_nested"), &[agy_tool("read_file")]);

    // SQLite marks w_woke busy (even with NO parent_conversation_id!), w_killed & w_stopped busy (must NOT revive!).
    let db = rusqlite::Connection::open(place.root.join("agy/conversation_summaries.db")).unwrap();
    db.execute_batch(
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
    for (id, status, busy, killed) in [
        ("root_ov", "CASCADE_RUN_STATUS_IDLE", 0, 0),
        ("w_woke", "CASCADE_RUN_STATUS_RUNNING", 1, 0),
        ("w_parked", "CASCADE_RUN_STATUS_IDLE", 0, 0),
        ("w_killed", "CASCADE_RUN_STATUS_RUNNING", 1, 0),
        ("w_stopped", "CASCADE_RUN_STATUS_RUNNING", 1, 0),
    ] {
        db.execute(
            "INSERT INTO conversation_summaries(conversation_id,status,not_fully_idle,killed) VALUES (?1,?2,?3,?4)",
            rusqlite::params![id, status, busy, killed],
        ).unwrap();
    }
    drop(db);

    place.session(1, "antigravity", "running", &main);
    let tree = place.tree("1");
    assert_eq!(tree["w-woke"], row("", 1, "running", 1), "db_busy must override stale wake_mode=mentions: {tree:?}");
    assert_eq!(tree["nested-helper"], row("w_woke", 2, "running", 1), "nested swarm/members.json must be discovered: {tree:?}");
    assert_eq!(tree["w-parked"], row("", 1, "quiet", 1), "{tree:?}");
    assert_eq!(tree["w-killed"], row("", 1, "interrupted", 1), "killed worker must never revive: {tree:?}");
    assert_eq!(tree["w-stopped"], row("", 1, "interrupted", 1), "stopped worker must never revive: {tree:?}");
}

#[test]
fn antigravity_swarm_phases_nested_swarm_record_flag_and_review_liveness() {
    let place = Place::new();
    place.ok(&["add", "Coordinator Review"]);
    let store = place.root.join("user").join(".gemini").join("antigravity-cli");
    let coord = "11111111-1111-4111-8111-111111111111";
    let w_work = "22222222-2222-4222-8222-222222222222";
    let w_wait = "33333333-3333-4333-8333-333333333333";
    let w_done = "44444444-4444-4444-8444-444444444444";
    let w_kill = "55555555-5555-4555-8555-555555555555";
    let w_err = "66666666-6666-4666-8666-666666666666";
    let w_quota = "77777777-7777-4777-8777-777777777777";
    let w_mon = "88888888-8888-4888-8888-888888888888";
    let w_notx = "99999999-9999-4999-8999-999999999999";
    let w_nested = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

    let agy_log = |id: &str| format!("user/.gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript.jsonl");
    let swarm_file = |id: &str, name: &str| format!("user/.gemini/antigravity-cli/brain/{id}/.system_generated/swarm/{name}");
    let tool = |name: &str| json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": name, "args": { "CommandLine": "\"cargo test\"" } }] });
    let wait_done = json!({ "source": "MODEL", "type": "GENERIC", "status": "DONE", "content": "Waiting for a message" });

    let coord_tx = place.write(&agy_log(coord), &[
        json!({ "source": "USER", "type": "USER_INPUT", "status": "DONE", "content": "Coordinate swarm" }),
        json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": "swarm_wait", "args": {} }] }),
        wait_done.clone(),
    ]);
    place.write(&agy_log(w_work), &[tool("run_command")]);
    place.write(&agy_log(w_wait), &[
        json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": "swarm_wait", "args": {} }] }),
        wait_done.clone(),
    ]);
    place.write(&agy_log(w_done), &[
        json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": "swarm_wait", "args": {} }] }),
        wait_done.clone(),
    ]);
    place.write(&agy_log(w_kill), &[tool("read_file")]);
    place.write(&agy_log(w_err), &[json!({ "source": "SYSTEM", "type": "ERROR_MESSAGE", "status": "ERROR", "error": "boom failed" })]);
    place.write(&agy_log(w_quota), &[json!({ "source": "SYSTEM", "type": "ERROR_MESSAGE", "status": "ERROR", "error": "RESOURCE_EXHAUSTED 429 quota" })]);
    place.write(&agy_log(w_mon), &[
        json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [{ "name": "swarm_wait", "args": {} }] }),
        wait_done,
    ]);
    // w_notx intentionally has NO transcript.jsonl on disk!
    place.write(&agy_log(w_nested), &[tool("edit_file")]);

    place.write(&swarm_file(coord, "swarm.json"), &[json!({ "version": 1, "backend": "local", "swarm_id": coord, "created_at": "2026-12-29T00:00:00Z" })]);
    place.write(&swarm_file(coord, "members.json"), &[json!({
        "title": "Build Swarm",
        "members": {
            "coordinator": { "conversation_id": coord, "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false, "last_read_seq": 35 },
            "builder": { "conversation_id": w_work, "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false, "model": "gemini-4-neon" },
            "parked": { "conversation_id": w_wait, "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
            "finisher": { "conversation_id": w_done, "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
            "stopped_mid": { "conversation_id": w_kill, "role": "worker", "phase": "KILLED", "wake_mode": "working", "killed": true },
            "broken": { "conversation_id": w_err, "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false },
            "throttled": { "conversation_id": w_quota, "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false },
            "monitor": { "conversation_id": w_mon, "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
            "pending": { "conversation_id": w_notx, "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false }
        }
    })]);
    place.write(&swarm_file(coord, "plan.json"), &[json!({
        "goal": { "title": "Ship tracking", "line": "Zero card spam" },
        "tasks": { "builder": "Wire Rust engine", "pending": "Await startup" },
        "threads": [{ "id": "t1", "title": "Core", "goal": "Engine", "tasks": ["builder", "pending"] }]
    })]);
    // Write 35 board posts to verify detail.swarm.posts is capped to newest 30 in ascending seq order.
    let mut posts = Vec::new();
    for seq in 1..=35u64 {
        let (agent, text) = if seq == 2 {
            ("finisher", "@coordinator [done] finished slice")
        } else {
            ("builder", "progress update")
        };
        posts.push(json!({ "seq": seq, "agent": agent, "text": text, "time": "2026-12-29 12:00:00" }));
    }
    place.write(&swarm_file(coord, "board.jsonl"), &posts);
    // Nested swarm owned by builder!
    place.write(&swarm_file(w_work, "members.json"), &[json!({
        "title": "Nested Swarm",
        "members": {
            "coordinator": { "conversation_id": w_work, "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
            "subhelper": { "conversation_id": w_nested, "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false }
        }
    })]);
    let _ = store;

    // Set task #1 to state='review' (NOT 'running') with session=coord and no transcript.path fact needed.
    let db = rusqlite::Connection::open(place.root.join("project/.entomatica/board.sqlite3")).unwrap();
    db.execute(
        "UPDATE tasks SET provider='antigravity',state='review',attempt=1,session=?1 WHERE id=1",
        rusqlite::params![coord],
    ).unwrap();
    drop(db);
    let _ = coord_tx;

    // `list --json` hydrates Task.swarm and promotes coordinator from review -> running via agents.
    let snap: Value = serde_json::from_str(&place.ok(&["list", "--json"])).unwrap();
    let t1 = &snap["tasks"][0];
    assert_eq!(t1["state"], "review");
    assert_eq!(t1["group"], "running", "active swarm keeps review coordinator in running group: {t1}");
    assert_eq!(t1["running_via"], "agents");
    assert_eq!(t1["swarm"]["state"], "active");
    assert_eq!(t1["swarm"]["workers"], 7, "excludes coordinator and monitor: {}", t1["swarm"]);
    assert_eq!(t1["swarm"]["attention"], 2, "error + quota count as attention: {}", t1["swarm"]);
    assert_eq!(t1["swarm"]["posts"], 35);
    assert_eq!(t1["swarm"]["head_seq"], 35);

    // `show 1 --json` includes detail.swarm with newest 30 posts ascending.
    let shown: Value = serde_json::from_str(&place.ok(&["show", "1", "--json"])).unwrap();
    let detail_posts = shown["detail"]["swarm"]["posts"].as_array().unwrap();
    assert_eq!(detail_posts.len(), 30);
    assert_eq!(detail_posts.first().unwrap()["seq"], 6);
    assert_eq!(detail_posts.last().unwrap()["seq"], 35);
    assert_eq!(shown["detail"]["swarm"]["goal_line"], "Zero card spam");

    // Human CLI views include compact swarm summary without crashing.
    let list_txt = place.ok(&["list"]);
    assert!(list_txt.contains("Swarm [active]"), "{list_txt}");
    let show_txt = place.ok(&["show", "1"]);
    assert!(show_txt.contains("Swarm") && show_txt.contains("Zero card spam"), "{show_txt}");

    // `agents 1 --json` polls as live even though coordinator task state is 'review'.
    let agents: Vec<Value> = serde_json::from_str(&place.ok(&["agents", "1", "--json"])).unwrap();
    let find = |title: &str| agents.iter().find(|a| a["title"] == title).unwrap_or_else(|| panic!("missing {title} in {agents:?}"));
    assert_eq!((find("builder")["state"].as_str(), find("builder")["swarm_phase"].as_str(), find("builder")["swarm_task"].as_str()), (Some("running"), Some("working"), Some("Wire Rust engine")));
    assert_eq!((find("parked")["state"].as_str(), find("parked")["swarm_phase"].as_str()), (Some("quiet"), Some("waiting")));
    assert_eq!((find("finisher")["state"].as_str(), find("finisher")["swarm_phase"].as_str()), (Some("completed"), Some("done")));
    assert_eq!((find("stopped_mid")["state"].as_str(), find("stopped_mid")["swarm_phase"].as_str()), (Some("interrupted"), Some("killed")));
    assert_eq!((find("broken")["state"].as_str(), find("broken")["swarm_phase"].as_str()), (Some("failed"), Some("error")));
    assert_eq!((find("throttled")["state"].as_str(), find("throttled")["swarm_phase"].as_str()), (Some("failed"), Some("quota")));
    assert_eq!(find("monitor")["swarm_role"].as_str(), Some("monitor"));
    assert_eq!(find("pending")["record"].as_bool(), Some(false), "missing transcript must report record=false");
    assert_eq!((find("subhelper")["parent"].as_str(), find("subhelper")["state"].as_str()), (Some(w_work), Some("running")));
}
