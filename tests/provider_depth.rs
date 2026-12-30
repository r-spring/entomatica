//! Focused unit and integration tests for Wave 1 provider-depth modules.
//! Uses `tempfile` and synthetic fixtures only (`example.com` emails only; never touches real
//! user provider folders or spawns real providers).

// The modules as the library exports them, so that only what these tests use is compiled for
// them and nothing the library keeps for its own callers reads as unused here.
use entomatica::{discover, identity, transcripts, wsl};

use rusqlite::Connection;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use tempfile::tempdir;

fn list_tree(root: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    fn walk(base: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if let Ok(rel) = p.strip_prefix(base) {
                    out.insert(rel.to_string_lossy().replace('\\', "/"));
                }
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    walk(base, &p, out);
                }
            }
        }
    }
    walk(root, root, &mut out);
    out
}

// =============================================================================================
// transcripts.rs: incremental streaming, F13, F211, F204, F183, F42
// =============================================================================================

#[test]
fn transcript_cursor_seeks_handles_partial_lines_persistence_and_rotation() {
    use transcripts::{ContextBudgetCue, ProviderKind, TranscriptCursor};

    let tmp = tempdir().unwrap();
    let log = tmp.path().join("session.jsonl");

    let line1 = r#"{"type":"assistant","timestamp":"2026-12-20T10:00:00Z","message":{"role":"assistant","usage":{"input_tokens":50000,"cache_read_input_tokens":20000,"cache_creation_input_tokens":10000,"context_window":200000},"content":[{"type":"text","text":"Working"}]}}"#;
    fs::write(&log, format!("{line1}\n")).unwrap();

    let mut cursor = TranscriptCursor::new(&log, ProviderKind::Claude);
    let r1 = cursor.advance().unwrap();
    assert_eq!(r1.lines_parsed, 1);
    assert!(!r1.reset);
    assert_eq!(r1.offset, (line1.len() + 1) as u64);
    assert_eq!(cursor.state.context.as_ref().unwrap().percent, Some(40));
    assert_eq!(cursor.state.context.as_ref().unwrap().cue, ContextBudgetCue::Normal);
    assert!(!cursor.state.context.as_ref().unwrap().handoff_suggested);

    // Unchanged file: zero bytes read.
    let r_idle = cursor.advance().unwrap();
    assert_eq!(r_idle.bytes_read, 0);
    assert_eq!(r_idle.lines_parsed, 0);
    assert!(!r_idle.reset);
    assert_eq!(r_idle.offset, r1.offset);

    // Append a partial line without trailing '\n': offset must NOT advance past r1.offset.
    let line2 = r#"{"type":"assistant","timestamp":"2026-12-20T10:05:00Z","message":{"role":"assistant","usage":{"input_tokens":145000,"context_window":200000},"content":[{"type":"text","text":"Warm context"}]}}"#;
    let split = line2.len() / 2;
    {
        let mut f = OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(&line2.as_bytes()[..split]).unwrap();
    }
    let r_partial = cursor.advance().unwrap();
    assert_eq!(r_partial.lines_parsed, 0);
    assert_eq!(r_partial.offset, r1.offset);
    assert_eq!(cursor.state.context.as_ref().unwrap().cue, ContextBudgetCue::Normal);

    // Round-trip persist the cursor via JSON, complete the line with '\n', and advance.
    let persisted = serde_json::to_string(&cursor).unwrap();
    let mut restored: TranscriptCursor = serde_json::from_str(&persisted).unwrap();
    {
        let mut f = OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(&line2.as_bytes()[split..]).unwrap();
        f.write_all(b"\n").unwrap();
    }
    let r2 = restored.advance().unwrap();
    // Only the newly completed line2 + '\n' is read (never re-read line1 from byte 0!).
    assert_eq!(r2.bytes_read, (line2.len() + 1) as u64);
    assert_eq!(r2.lines_parsed, 1);
    assert!(!r2.reset);
    let ctx = restored.state.context.as_ref().unwrap();
    assert_eq!(ctx.percent, Some(73));
    assert_eq!(ctx.cue, ContextBudgetCue::Warm);
    assert!(ctx.handoff_suggested);

    // Escalate to Hot (>=85%).
    let line3 = r#"{"type":"assistant","timestamp":"2026-12-20T10:10:00Z","message":{"role":"assistant","usage":{"input_tokens":175000,"context_window":200000},"content":[{"type":"text","text":"Hot context"}]}}"#;
    {
        let mut f = OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(f, "{line3}").unwrap();
    }
    let r3 = restored.advance().unwrap();
    assert_eq!(r3.lines_parsed, 1);
    assert_eq!(restored.state.context.as_ref().unwrap().cue, ContextBudgetCue::Hot);
    assert_eq!(restored.state.context.as_ref().unwrap().percent, Some(88));

    // File truncation / rotation (smaller than offset): cleanly resets to 0 and re-parses new content.
    let rotated = r#"{"type":"assistant","timestamp":"2026-12-20T11:00:00Z","message":{"role":"assistant","usage":{"input_tokens":10000,"context_window":200000},"content":[{"type":"text","text":"Fresh"}]}}"#;
    fs::write(&log, format!("{rotated}\n")).unwrap();
    let r_rot = restored.advance().unwrap();
    assert!(r_rot.reset);
    assert_eq!(r_rot.lines_parsed, 1);
    assert_eq!(r_rot.offset, (rotated.len() + 1) as u64);
    assert_eq!(restored.state.context.as_ref().unwrap().percent, Some(5));
    assert_eq!(restored.state.context.as_ref().unwrap().cue, ContextBudgetCue::Normal);
}

#[test]
fn claude_subagents_mcp_health_interrupts_and_instruction_size_checks() {
    use transcripts::{
        check_instruction_file_sizes, doctor_instruction_checks, scan_claude_subagent_files,
        ContextBudgetCue, ProviderKind, SubagentState, TranscriptCursor,
        DEFAULT_INSTRUCTION_WARN_BYTES,
    };

    let tmp = tempdir().unwrap();
    let repo = tmp.path();
    let main_log = repo.join("sess-1.jsonl");
    let sub_dir = repo.join("sess-1").join("subagents");
    fs::create_dir_all(&sub_dir).unwrap();

    // Main Claude transcript with headless MCP init, interactive delta, Agent tool_use + tool_result,
    // background task-notification, Esc interrupt, and subsequent recovery turn.
    let lines = [
        json!({
            "type": "system",
            "subtype": "init",
            "mcp_servers": [
                {"name": "ok-srv", "status": "connected"},
                {"name": "bad-srv", "status": "failed"},
                {"name": "auth-srv", "status": "needs-auth"},
                {"name": "slow-srv", "status": "pending"}
            ]
        }),
        json!({
            "type": "attachment",
            "attachment": {
                "type": "deferred_tools_delta",
                "addedNames": ["mcp__slow-srv__ping"],
                "failedMcpServers": [{"name": "broken-mcp"}],
                "needsAuthMcpServers": ["oauth-mcp"]
            }
        }),
        json!({
            "type": "assistant",
            "timestamp": "2026-12-20T12:00:00Z",
            "message": {
                "role": "assistant",
                "usage": {"input_tokens": 110000},
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_01",
                    "name": "Agent",
                    "input": {"subagent_type": "Explore", "description": "Inspect parser", "model": "opus"}
                }]
            }
        }),
        json!({
            "type": "user",
            "timestamp": "2026-12-20T12:01:00Z",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_01",
                    "content": "Found 3 parser modules"
                }]
            }
        }),
        json!({
            "type": "user",
            "timestamp": "2026-12-20T12:02:00Z",
            "message": {
                "role": "user",
                "content": "<task-notification><task-id>bg-42</task-id><status>failed</status><summary>Timed out</summary></task-notification>"
            }
        }),
        json!({
            "type": "user",
            "timestamp": "2026-12-20T12:03:00Z",
            "message": {
                "role": "user",
                "content": "[Request interrupted by user for tool use]"
            }
        }),
    ];
    let mut raw = String::new();
    for l in &lines {
        raw.push_str(&l.to_string());
        raw.push('\n');
    }
    fs::write(&main_log, &raw).unwrap();

    let mut cur = TranscriptCursor::new(&main_log, ProviderKind::Claude);
    cur.advance().unwrap();

    // F204 fallback token threshold without explicit context_window (110k -> Warm)
    let ctx = cur.state.context.as_ref().unwrap();
    assert_eq!(ctx.percent, None);
    assert_eq!(ctx.cue, ContextBudgetCue::Warm);

    // F183 MCP health
    assert!(cur.state.mcp.has_problems());
    assert!(cur.state.mcp.failed.contains("bad-srv"));
    assert!(cur.state.mcp.failed.contains("broken-mcp"));
    assert!(cur.state.mcp.needs_auth.contains("auth-srv"));
    assert!(cur.state.mcp.needs_auth.contains("oauth-mcp"));
    assert!(!cur.state.mcp.pending.contains("slow-srv")); // cleared once mcp__slow-srv__ping loaded

    // F42 Esc interrupt active
    assert!(cur.state.interrupted);
    assert_eq!(cur.state.interrupt_count, 1);
    assert!(cur
        .state
        .last_interrupt_text
        .as_deref()
        .unwrap()
        .starts_with("[Request interrupted"));

    // Subsequent user turn clears active interrupted flag while keeping count.
    {
        let mut f = OpenOptions::new().append(true).open(&main_log).unwrap();
        writeln!(
            f,
            "{}",
            json!({"type": "user", "timestamp": "2026-12-20T12:04:00Z", "message": {"role": "user", "content": "Carry on"}})
        )
        .unwrap();
    }
    cur.advance().unwrap();
    assert!(!cur.state.interrupted);
    assert_eq!(cur.state.interrupt_count, 1);

    // F13 main-transcript subagents
    let sub1 = cur.state.subagents.get("toolu_01").unwrap();
    assert_eq!(sub1.role, "Explore");
    assert_eq!(sub1.state, SubagentState::Completed);
    assert!(sub1.started_at.is_some());
    assert!(sub1.ended_at.is_some());
    let bg = cur.state.subagents.get("bg-42").unwrap();
    assert_eq!(bg.state, SubagentState::Failed);

    // F13 standalone subagent file + .meta.json + tool ID deduplication
    let sub_log = sub_dir.join("agent-sub99.jsonl");
    let sub_meta = sub_dir.join("agent-sub99.meta.json");
    fs::write(
        &sub_meta,
        json!({"agentType": "general-purpose", "description": "Check README", "parentAgentId": "root-1"}).to_string(),
    )
    .unwrap();
    let sub_lines = [
        json!({
            "type": "assistant",
            "timestamp": "2026-12-20T12:00:10Z",
            "message": {
                "model": "claude-haiku-5-5",
                "stop_reason": "tool_use",
                "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "README.md"}}]
            }
        }),
        // Duplicate chunk with same tool_use id "t1" must not increment steps twice.
        json!({
            "type": "assistant",
            "timestamp": "2026-12-20T12:00:11Z",
            "message": {
                "model": "claude-haiku-5-5",
                "stop_reason": "tool_use",
                "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "README.md"}}]
            }
        }),
        json!({
            "type": "assistant",
            "timestamp": "2026-12-20T12:00:25Z",
            "message": {
                "model": "claude-haiku-5-5",
                "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "Done checking README"}]
            }
        }),
    ];
    fs::write(
        &sub_log,
        sub_lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();

    let mut sub_cursors = BTreeMap::new();
    let scanned = scan_claude_subagent_files(&main_log, &mut sub_cursors);
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].id, "sub99");
    assert_eq!(scanned[0].role, "general-purpose");
    assert_eq!(scanned[0].steps, 1);
    assert_eq!(scanned[0].state, SubagentState::Completed);
    assert_eq!(scanned[0].model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(scanned[0].parent_id.as_deref(), Some("root-1"));
    assert!(scanned[0].started_at.is_some());
    assert!(scanned[0].ended_at.is_some());

    // F183 instruction file size checks
    fs::write(repo.join("CLAUDE.md"), "a".repeat((DEFAULT_INSTRUCTION_WARN_BYTES + 1024) as usize)).unwrap();
    fs::write(repo.join("AGENTS.md"), "short instructions").unwrap();
    let warnings = check_instruction_file_sizes(repo, DEFAULT_INSTRUCTION_WARN_BYTES);
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].file, "CLAUDE.md");
    assert!(warnings[0].message.contains("25 KB"));
    let doc_checks = doctor_instruction_checks(repo);
    assert_eq!(doc_checks.len(), 1);
    assert_eq!(doc_checks[0]["status"], "warn");
}

#[test]
fn codex_grok_and_antigravity_native_subagents_incremental() {
    use transcripts::{ContextBudgetCue, ProviderKind, SubagentState, TranscriptCursor};

    let tmp = tempdir().unwrap();

    // 1. Codex rollout subagents + token_count context + turn_aborted
    let codex_file = tmp.path().join("rollout-codex.jsonl");
    let codex_lines = [
        json!({
            "type": "event_msg",
            "timestamp": "2026-12-20T13:00:00Z",
            "payload": {
                "type": "item_completed",
                "item": {
                    "type": "CollabAgentToolCall",
                    "prompt": "Audit Cargo.toml",
                    "receiver_agents": [{"thread_id": "th-sub-1", "agent_nickname": "auditor"}],
                    "agents_states": {"th-sub-1": "running"}
                }
            }
        }),
        json!({
            "type": "event_msg",
            "timestamp": "2026-12-20T13:01:00Z",
            "payload": {
                "type": "item_completed",
                "item": {
                    "type": "SubAgentActivity",
                    "agent_thread_id": "th-sub-1",
                    "kind": "completed",
                    "model": "gpt-6-luna",
                    "reasoning_effort": "medium"
                }
            }
        }),
        json!({
            "type": "event_msg",
            "timestamp": "2026-12-20T13:01:30Z",
            "payload": {
                "type": "token_count",
                "info": {
                    "last_token_usage": {"input_tokens": 180000},
                    "model_context_window": 200000
                }
            }
        }),
        json!({
            "type": "event_msg",
            "timestamp": "2026-12-20T13:02:00Z",
            "payload": {"type": "turn_aborted"}
        }),
    ];
    fs::write(
        &codex_file,
        codex_lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();
    let mut cx = TranscriptCursor::new(&codex_file, ProviderKind::Codex);
    cx.advance().unwrap();
    let cx_sub = cx.state.subagents.get("th-sub-1").unwrap();
    assert_eq!(cx_sub.role, "auditor");
    assert_eq!(cx_sub.state, SubagentState::Completed);
    assert_eq!(cx_sub.steps, 1);
    assert_eq!(cx_sub.model.as_deref(), Some("gpt-6-luna"));
    assert_eq!(cx.state.context.as_ref().unwrap().cue, ContextBudgetCue::Hot);
    assert!(cx.state.interrupted);

    // 2. Grok events.jsonl subagents + turn_ended cleanup
    let grok_file = tmp.path().join("events.jsonl");
    let grok_lines = [
        json!({"type": "subagent_started", "ts": "2026-12-20T14:00:00Z", "subagent_id": "g1", "subagent_type": "researcher", "description": "Check docs"}),
        json!({"type": "subagent_progress", "ts": "2026-12-20T14:00:20Z", "subagent_id": "g1", "doing": "Reading docs"}),
        json!({"type": "subagent_completed", "ts": "2026-12-20T14:00:40Z", "subagent_id": "g1", "summary": "Done"}),
        json!({"type": "tool_started", "ts": "2026-12-20T14:01:00Z", "tool_name": "invoke_subagent", "tool_call_id": "g2", "description": "Still running"}),
        json!({"type": "turn_ended", "ts": "2026-12-20T14:02:00Z", "outcome": "interrupted"}),
    ];
    fs::write(
        &grok_file,
        grok_lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();
    let mut gk = TranscriptCursor::new(&grok_file, ProviderKind::Grok);
    gk.advance().unwrap();
    assert_eq!(gk.state.subagents["g1"].role, "researcher");
    assert_eq!(gk.state.subagents["g1"].steps, 1);
    assert_eq!(gk.state.subagents["g1"].state, SubagentState::Completed);
    assert_eq!(gk.state.subagents["g2"].state, SubagentState::Interrupted);
    assert!(gk.state.interrupted);

    // 3. Antigravity transcript.jsonl subagents
    let agy_file = tmp.path().join("transcript.jsonl");
    let agy_lines = [
        json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-20T15:00:00Z",
            "tool_calls": [{
                "name": "invoke_subagent",
                "args": {"TypeName": "\"explorer\"", "Role": "\"Map endpoints\""}
            }]
        }),
        json!({
            "type": "TOOL_RESPONSE",
            "created_at": "2026-12-20T15:00:02Z",
            "content": "Created the following subagent: {\"conversationId\": \"11111111-2222-3333-4444-555555555555\"}"
        }),
        json!({
            "type": "SUBAGENT_PROGRESS",
            "created_at": "2026-12-20T15:00:10Z",
            "conversationId": "11111111-2222-3333-4444-555555555555",
            "content": "Scanned 4 files"
        }),
        json!({
            "type": "SUBAGENT_COMPLETED",
            "created_at": "2026-12-20T15:00:30Z",
            "conversationId": "11111111-2222-3333-4444-555555555555",
            "content": "Finished mapping"
        }),
    ];
    fs::write(
        &agy_file,
        agy_lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();
    let mut ag = TranscriptCursor::new(&agy_file, ProviderKind::Antigravity);
    ag.advance().unwrap();
    let ag_sub = ag
        .state
        .subagents
        .get("11111111-2222-3333-4444-555555555555")
        .unwrap();
    assert_eq!(ag_sub.role, "explorer");
    assert_eq!(ag_sub.description, "Map endpoints");
    assert_eq!(ag_sub.steps, 1);
    assert_eq!(ag_sub.state, SubagentState::Completed);
    assert!(ag_sub.started_at.is_some());
    assert!(ag_sub.ended_at.is_some());
}

// =============================================================================================
// discover.rs: F17, F33, F139 + tombstones + strictly read-only on provider folders
// =============================================================================================

#[test]
fn discover_sessions_all_four_providers_tombstones_and_readonly_provider_dirs() {
    use discover::{
        discover_sessions_with_liveness, DiscoverConfig, FoundProvider, FoundStatus, Tombstones,
        MAX_TOMBSTONES,
    };

    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("my repo");
    let other_repo = tmp.path().join("other-repo");
    let wt_dir = repo.join(".entomatica").join("worktrees").join("7");
    let meta_tmp = repo.join(".entomatica").join("tmp");
    fs::create_dir_all(&wt_dir).unwrap();
    fs::create_dir_all(&meta_tmp).unwrap();
    fs::create_dir_all(&other_repo).unwrap();

    // --- Claude fixture ---
    let claude_dir = tmp.path().join("claude_home").join(".claude");
    fs::create_dir_all(claude_dir.join("sessions")).unwrap();
    // 1) Valid external session in repo
    fs::write(
        claude_dir.join("sessions").join("101.json"),
        json!({"pid": 101, "sessionId": "cl-ext-1", "cwd": repo, "status": "busy", "name": "Fix CLI"}).to_string(),
    )
    .unwrap();
    // 2) Dismissed (tombstoned) session in repo
    fs::write(
        claude_dir.join("sessions").join("102.json"),
        json!({"pid": 102, "sessionId": "cl-dismissed", "cwd": repo, "status": "idle"}).to_string(),
    )
    .unwrap();
    // 3) Already owned by the board
    fs::write(
        claude_dir.join("sessions").join("103.json"),
        json!({"pid": 103, "sessionId": "cl-board-owned", "cwd": wt_dir, "status": "waiting"}).to_string(),
    )
    .unwrap();
    // 4) Inside board metadata tmp (must be excluded)
    fs::write(
        claude_dir.join("sessions").join("104.json"),
        json!({"pid": 104, "sessionId": "cl-meta-tmp", "cwd": meta_tmp, "status": "busy"}).to_string(),
    )
    .unwrap();
    // 5) Dead PID
    fs::write(
        claude_dir.join("sessions").join("105.json"),
        json!({"pid": 99999, "sessionId": "cl-dead", "cwd": repo, "status": "busy"}).to_string(),
    )
    .unwrap();
    // 6) Other repo
    fs::write(
        claude_dir.join("sessions").join("106.json"),
        json!({"pid": 106, "sessionId": "cl-other", "cwd": other_repo, "status": "busy"}).to_string(),
    )
    .unwrap();

    // --- Codex /proc fixture ---
    let codex_home = tmp.path().join("codex_home").join(".codex");
    let rollout_dir = codex_home.join("sessions").join("2026").join("12").join("20");
    fs::create_dir_all(&rollout_dir).unwrap();
    let cx_tid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let rollout_file = rollout_dir.join(format!("rollout-2026-12-20-{cx_tid}.jsonl"));
    fs::write(
        &rollout_file,
        format!(
            "{}\n{}\n",
            json!({"type": "session_meta", "payload": {"id": cx_tid, "source": "cli", "cwd": repo}}),
            json!({"type": "event_msg", "payload": {"type": "task_started"}})
        ),
    )
    .unwrap();

    let proc_dir = tmp.path().join("fake_proc");
    let p201 = proc_dir.join("201");
    fs::create_dir_all(p201.join("fd")).unwrap();
    fs::create_dir_all(p201.join("fdinfo")).unwrap();
    fs::write(p201.join("comm"), "codex\n").unwrap();
    fs::write(p201.join("cmdline"), "codex\0--model\0gpt-6-luna\0").unwrap();
    fs::write(p201.join("cwd"), repo.to_string_lossy().as_ref()).unwrap();
    // Minimal Linux /proc/<pid>/stat with 20 fields after ') ' so index 19 is start_ticks.
    fs::write(
        p201.join("stat"),
        "201 (codex) S 1 201 201 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 987654 0 0\n",
    )
    .unwrap();
    fs::write(p201.join("fd").join("3"), rollout_file.to_string_lossy().as_ref()).unwrap();
    fs::write(p201.join("fdinfo").join("3"), "pos:\t0\nflags:\t0100002\n").unwrap();

    // --- Grok fixture ---
    let grok_home = tmp.path().join("grok_home").join(".grok");
    fs::create_dir_all(&grok_home).unwrap();
    let gk_id = "grok-sess-001";
    let encoded_repo: String = repo
        .to_string_lossy()
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let gk_sess_dir = grok_home.join("sessions").join(&encoded_repo).join(gk_id);
    fs::create_dir_all(&gk_sess_dir).unwrap();
    fs::write(
        gk_sess_dir.join("summary.json"),
        json!({"session_summary": "Grok refactor"}).to_string(),
    )
    .unwrap();
    fs::write(
        gk_sess_dir.join("events.jsonl"),
        format!("{}\n", json!({"type": "permission_requested", "ts": "2026-12-20T14:00:00Z"})),
    )
    .unwrap();
    fs::write(
        grok_home.join("active_sessions.json"),
        json!([{"session_id": gk_id, "pid": 301, "cwd": repo}]).to_string(),
    )
    .unwrap();

    // --- Antigravity fixture (real SQLite DB, verify zero -shm/-wal files created!) ---
    let agy_store = tmp.path().join("gemini_home").join("antigravity");
    fs::create_dir_all(&agy_store).unwrap();
    fs::write(agy_store.join("antigravity-cli-daemon.pid"), "401\n").unwrap();
    let agy_db_path = agy_store.join("conversation_summaries.db");
    {
        let conn = Connection::open(&agy_db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                status TEXT,
                not_fully_idle INTEGER,
                killed INTEGER,
                parent_conversation_id TEXT,
                workspace_uris TEXT
            );",
        )
        .unwrap();
        let repo_uri = format!(
            "file:///{}",
            repo.to_string_lossy().replace('\\', "/").trim_start_matches('/')
        );
        let uris_json = json!([repo_uri]).to_string();
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            ("agy-live-1", "Agy Active", "CASCADE_RUN_STATUS_RUNNING", 1, 0, "", &uris_json),
        )
        .unwrap();
        // Child conversation and killed conversation must be skipped.
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            ("agy-child-1", "Child", "CASCADE_RUN_STATUS_RUNNING", 1, 0, "agy-live-1", &uris_json),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            ("agy-killed-1", "Killed", "CASCADE_RUN_STATUS_RUNNING", 1, 1, "", &uris_json),
        )
        .unwrap();
    }

    // Snapshot provider folders BEFORE discovery to verify strictly read-only access!
    let before_claude = list_tree(&claude_dir);
    let before_codex = list_tree(&codex_home);
    let before_grok = list_tree(&grok_home);
    let before_agy = list_tree(&agy_store);

    let mut cfg = DiscoverConfig::default();
    cfg.claude_dirs.push(claude_dir.clone());
    cfg.codex_homes.push(codex_home.clone());
    cfg.grok_homes.push(grok_home.clone());
    cfg.agy_stores.push(agy_store.clone());
    cfg.proc_dir = Some(proc_dir);

    let board_sessions: HashSet<String> = ["cl-board-owned".to_owned()].into_iter().collect();
    let tombstone_file = tmp.path().join("board_state").join("dismissed.json");
    let mut tombstones = Tombstones::new();
    tombstones.dismiss("cl-dismissed");
    tombstones.save(&tombstone_file).unwrap();
    let loaded_tombstones = Tombstones::load(&tombstone_file).unwrap();
    assert!(loaded_tombstones.contains("cl-dismissed"));

    let alive_pids: HashSet<u32> = [101, 102, 103, 104, 106, 201, 301, 401].into_iter().collect();
    let report = discover_sessions_with_liveness(
        &repo,
        &cfg,
        &board_sessions,
        &loaded_tombstones,
        |pid| alive_pids.contains(&pid),
    );

    // Strictly read-only assertion: ZERO files created or modified in any provider folder!
    assert_eq!(before_claude, list_tree(&claude_dir));
    assert_eq!(before_codex, list_tree(&codex_home));
    assert_eq!(before_grok, list_tree(&grok_home));
    assert_eq!(before_agy, list_tree(&agy_store));

    assert_eq!(report.sessions.len(), 4);
    assert_eq!(report.sessions[0].provider, FoundProvider::Claude);
    assert_eq!(report.sessions[0].session_id, "cl-ext-1");
    assert_eq!(report.sessions[0].status, FoundStatus::Running);
    assert_eq!(report.sessions[0].title.as_deref(), Some("Fix CLI"));

    assert_eq!(report.sessions[1].provider, FoundProvider::Codex);
    assert_eq!(report.sessions[1].session_id, cx_tid);
    assert_eq!(report.sessions[1].status, FoundStatus::Running);

    assert_eq!(report.sessions[2].provider, FoundProvider::Grok);
    assert_eq!(report.sessions[2].session_id, gk_id);
    assert_eq!(report.sessions[2].status, FoundStatus::NeedsInput);
    assert_eq!(report.sessions[2].title.as_deref(), Some("Grok refactor"));

    assert_eq!(report.sessions[3].provider, FoundProvider::Antigravity);
    assert_eq!(report.sessions[3].session_id, "agy-live-1");
    assert_eq!(report.sessions[3].status, FoundStatus::Running);
    assert_eq!(report.sessions[3].title.as_deref(), Some("Agy Active"));

    // Tombstone capacity eviction test (F17: capped at 1000).
    let mut big = Tombstones::new();
    for i in 0..(MAX_TOMBSTONES + 25) {
        big.dismiss(&format!("sess-{i}"));
    }
    assert_eq!(big.len(), MAX_TOMBSTONES);
    assert!(!big.contains("sess-0"));
    assert!(big.contains(&format!("sess-{}", MAX_TOMBSTONES + 24)));
}

// =============================================================================================
// wsl.rs: F61, F186, F138
// =============================================================================================

#[test]
fn wsl_paths_codex_command_attachments_and_linux_memory_limits() {
    use wsl::{
        apply_memory_limit_mb, check_wsl_resumable, from_wsl, parse_memory_limit_mb,
        resolve_provider_memory_limit_mb, to_wsl, translate_attachment_text, wsl_codex_command,
        wsl_env,
    };
    #[cfg(not(target_os = "linux"))]
    use wsl::MemoryLimitOutcome;

    // F61 path round-trips
    assert_eq!(to_wsl(r"C:\Users\dev\repo", Some("Ubuntu")).unwrap(), "/mnt/c/Users/dev/repo");
    assert_eq!(to_wsl(r"c:\", Some("Ubuntu")).unwrap(), "/mnt/c");
    assert_eq!(to_wsl(r"\\?\D:\work\app\", Some("Ubuntu")).unwrap(), "/mnt/d/work/app");
    assert_eq!(
        to_wsl(r"\\wsl.localhost\Ubuntu\home\dev\app", Some("Ubuntu")).unwrap(),
        "/home/dev/app"
    );
    assert_eq!(
        to_wsl(r"\\?\UNC\wsl$\Ubuntu\var\log", Some("Ubuntu")).unwrap(),
        "/var/log"
    );
    assert!(to_wsl(r"\\wsl.localhost\Debian\home\dev", Some("Ubuntu")).is_err());
    assert!(to_wsl(r"\\.\Pipe\test", Some("Ubuntu")).is_err());
    assert!(to_wsl(r"\\fileserver\share\repo", Some("Ubuntu")).is_err());

    assert_eq!(from_wsl("/mnt/c/Users/dev/repo", "Ubuntu"), r"C:\Users\dev\repo");
    assert_eq!(from_wsl("/mnt/d", "Ubuntu"), r"D:\");
    assert_eq!(from_wsl("/home/dev/app", "Ubuntu"), r"\\wsl.localhost\Ubuntu\home\dev\app");

    // Cross-runtime resume guard
    assert!(check_wsl_resumable(Some(r"\\wsl.localhost\Ubuntu\home\dev\.codex\sessions\a.jsonl"), false).is_err());
    assert!(check_wsl_resumable(Some(r"\\wsl.localhost\Ubuntu\home\dev\.codex\sessions\a.jsonl"), true).is_ok());

    // WSL Codex command spec + WSLENV
    let spec = wsl_codex_command(
        "Ubuntu",
        &["-m".into(), "gpt-6-luna".into()],
        Some(r"C:\work\repo"),
        Some(Path::new(r"C:\Windows\System32\wsl.exe")),
    )
    .unwrap();
    assert_eq!(spec.program, Path::new(r"C:\Windows\System32\wsl.exe"));
    assert_eq!(spec.args[0..4], ["-d", "Ubuntu", "--cd", r"C:\work\repo"]);
    assert_eq!(spec.args[4..7], ["--exec", "/bin/bash", "-lc"]);
    assert!(spec.args[7].contains("systemd-run"));
    assert_eq!(spec.args[8..], ["codex", "-m", "gpt-6-luna"]);
    let _cmd = spec.to_command();

    let present: HashSet<String> = ["ENTOMATICAL_EVENTS", "ENTOMATICAL_TASK"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let merged = wsl_env(
        Some("FOO/u:ENTOMATICAL_EVENTS/p"),
        &present,
        &["ENTOMATICAL_EVENTS", "TMPDIR"],
        &["ENTOMATICAL_TASK"],
    );
    assert_eq!(merged, "FOO/u:ENTOMATICAL_EVENTS/p:ENTOMATICAL_TASK");

    // F186 attachment path translation preserving CRLF and leaving non-attachment text intact
    let prompt = "Check these:\r\n[attached image: C:\\temp\\shot.png]\r\n[attached file: \\\\wsl.localhost\\Ubuntu\\home\\dev\\notes.md]\r\n[attached file: \\\\server\\share\\skip.txt]\r\nDone.";
    let translated = translate_attachment_text(prompt, "Ubuntu");
    assert_eq!(
        translated,
        "Check these:\r\n[attached image: /mnt/c/temp/shot.png]\r\n[attached file: /home/dev/notes.md]\r\n[attached file: \\\\server\\share\\skip.txt]\r\nDone."
    );

    // F138 memory limit parsing & platform wrapper
    let meminfo_16g = "MemTotal:       32768000 kB\nMemAvailable:   16777216 kB\n";
    let meminfo_4g = "MemAvailable:   4194304 kB\n";
    assert_eq!(parse_memory_limit_mb("6G", None), Some(6144));
    assert_eq!(parse_memory_limit_mb("512M", None), Some(512));
    assert_eq!(parse_memory_limit_mb("auto", Some(meminfo_16g)), Some(14336));
    assert_eq!(parse_memory_limit_mb("auto", Some(meminfo_4g)), Some(4096));
    assert_eq!(parse_memory_limit_mb("0G", None), None);
    assert_eq!(parse_memory_limit_mb("bad", None), None);

    let cfg = json!({"claude": "6G", "codex": "auto"});
    assert_eq!(resolve_provider_memory_limit_mb(&cfg, "claude", None), Some(6144));
    assert_eq!(resolve_provider_memory_limit_mb(&cfg, "codex", Some(meminfo_16g)), Some(14336));
    assert_eq!(resolve_provider_memory_limit_mb(&cfg, "grok", None), None);

    assert!(apply_memory_limit_mb(0).is_err());
    #[cfg(not(target_os = "linux"))]
    assert_eq!(
        apply_memory_limit_mb(4096).unwrap(),
        MemoryLimitOutcome::UnsupportedPlatform
    );
}

// =============================================================================================
// identity.rs: F93 read-only Grok auth.json & Antigravity log email extraction
// =============================================================================================

#[test]
fn identity_reads_grok_auth_and_antigravity_logs_readonly_without_exposing_tokens() {
    use identity::{
        mask_email, read_antigravity_identity, read_grok_identity, AntigravityIdentity,
        GrokIdentity,
    };

    let tmp = tempdir().unwrap();

    // Grok auth.json with synthetic token and email
    let grok_home = tmp.path().join("grok");
    fs::create_dir_all(&grok_home).unwrap();
    let secret_token = "synthetic-refresh-token-do-not-expose-12345";
    fs::write(
        grok_home.join("auth.json"),
        json!({
            "xai": {
                "refresh_token": secret_token,
                "email": "Alice.Example@Example.COM"
            }
        })
        .to_string(),
    )
    .unwrap();
    let before_grok = list_tree(&grok_home);
    let gid = read_grok_identity(&grok_home);
    assert_eq!(before_grok, list_tree(&grok_home));
    assert_eq!(
        gid,
        GrokIdentity {
            signed_in: true,
            email: Some("alice.example@example.com".to_owned())
        }
    );
    let serialized = serde_json::to_string(&gid).unwrap();
    assert!(!serialized.contains(secret_token));

    // Corrupt / missing Grok auth.json returns signed_in: false safely
    let bad_grok = tmp.path().join("grok_bad");
    fs::create_dir_all(&bad_grok).unwrap();
    fs::write(bad_grok.join("auth.json"), "{not-json").unwrap();
    assert_eq!(read_grok_identity(&bad_grok), GrokIdentity::default());
    assert_eq!(read_grok_identity(&tmp.path().join("missing")), GrokIdentity::default());

    // Antigravity log dir with chunk-boundary straddling & startup "not logged into" line
    let log_dir = tmp.path().join("agy_logs");
    fs::create_dir_all(&log_dir).unwrap();
    let mut big_log = String::new();
    big_log.push_str("2026-12-20 INFO You are not logged into Antigravity.\n");
    big_log.push_str("2026-12-20 INFO applyAuthResult: email=old.user@example.com, ok=true\n");
    // Pad past 64 KiB so the backwards chunk reader exercises multi-chunk scanning + overlap.
    for _ in 0..1200 {
        big_log.push_str("2026-12-20 DEBUG heartbeat payload padding line 0123456789abcdef\n");
    }
    big_log.push_str("2026-12-20 INFO applyAuthResult: email=Bob@Example.com, status=ok\n");
    big_log.push_str("2026-12-20 INFO You are not logged into Antigravity.\n");
    fs::write(log_dir.join("agy-2026-12-20.log"), &big_log).unwrap();

    let before_logs = list_tree(&log_dir);
    let aid = read_antigravity_identity(&log_dir);
    assert_eq!(before_logs, list_tree(&log_dir));
    assert_eq!(aid.email.as_deref(), Some("bob@example.com"));
    assert!(aid.log_mtime.is_some());

    // Missing log dir returns empty safely
    assert_eq!(
        read_antigravity_identity(&tmp.path().join("no_logs")),
        AntigravityIdentity::default()
    );

    // Masking helper
    assert_eq!(mask_email("alice@example.com"), "a***@example.com");
    assert_eq!(mask_email("not-an-email"), "***");

    // Multi-entry auth.json: first credential lacks email, later entry has email.
    let multi_grok = tmp.path().join("grok_multi");
    fs::create_dir_all(&multi_grok).unwrap();
    let tok1 = "synthetic-first-token-no-email";
    let tok2 = "synthetic-second-token-with-email";
    fs::write(
        multi_grok.join("auth.json"),
        json!({
            "aaa_host": { "key": tok1 },
            "zzz_host": { "refresh_token": tok2, "email": "Second.User@Example.COM" }
        })
        .to_string(),
    )
    .unwrap();
    let multi_id = read_grok_identity(&multi_grok);
    assert_eq!(
        multi_id,
        GrokIdentity {
            signed_in: true,
            email: Some("second.user@example.com".to_owned()),
        }
    );
    let multi_json = serde_json::to_string(&multi_id).unwrap();
    assert!(!multi_json.contains(tok1));
    assert!(!multi_json.contains(tok2));

    // Credential without email anywhere still reports signed_in: true, email: None.
    let no_email_grok = tmp.path().join("grok_no_email");
    fs::create_dir_all(&no_email_grok).unwrap();
    fs::write(
        no_email_grok.join("auth.json"),
        json!({ "only": { "key": tok1 } }).to_string(),
    )
    .unwrap();
    assert_eq!(
        read_grok_identity(&no_email_grok),
        GrokIdentity {
            signed_in: true,
            email: None,
        }
    );
}

#[test]
fn discover_wal_db_tombstone_corruption_truncation_and_proc_resilience() {
    use discover::{
        discover_sessions_with_liveness, DiscoverConfig, FoundProvider, Tombstones,
        MAX_SCAN_ENTRIES,
    };

    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let repo_uri = format!(
        "file:///{}",
        repo.to_string_lossy().replace('\\', "/").trim_start_matches('/')
    );
    let uris_json = json!([repo_uri]).to_string();

    // 1. WAL-mode Antigravity DB with uncheckpointed committed row living only in `-wal`.
    let agy_store = tmp.path().join("agy_wal");
    fs::create_dir_all(&agy_store).unwrap();
    fs::write(agy_store.join("antigravity-cli-daemon.pid"), "501\n").unwrap();
    let db_path = agy_store.join("conversation_summaries.db");
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE conversation_summaries (
                 conversation_id TEXT PRIMARY KEY,
                 title TEXT,
                 status TEXT,
                 not_fully_idle INTEGER,
                 killed INTEGER,
                 parent_conversation_id TEXT,
                 workspace_uris TEXT
             );",
        )
        .unwrap();
    writer
        .execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            ("agy-wal-live", "WAL Session", "CASCADE_RUN_STATUS_RUNNING", 1, 0, "", &uris_json),
        )
        .unwrap();
    let wal_path = agy_store.join("conversation_summaries.db-wal");
    assert!(
        fs::metadata(&wal_path).is_ok_and(|m| m.len() > 0),
        "expected non-empty WAL sidecar for test fixture"
    );

    let before_agy = list_tree(&agy_store);
    let mut cfg = DiscoverConfig::default();
    cfg.agy_stores.push(agy_store.clone());
    let alive: HashSet<u32> = [501].into_iter().collect();
    let report = discover_sessions_with_liveness(
        &repo,
        &cfg,
        &HashSet::new(),
        &Tombstones::new(),
        |pid| alive.contains(&pid),
    );
    assert_eq!(before_agy, list_tree(&agy_store));
    assert!(
        report
            .sessions
            .iter()
            .any(|s| s.provider == FoundProvider::Antigravity && s.session_id == "agy-wal-live"),
        "expected uncheckpointed WAL row to be discovered"
    );
    drop(writer);

    // 2. Truncation warnings in active_sessions.json and conversation_summaries.db.
    let grok_home = tmp.path().join("grok_trunc");
    fs::create_dir_all(&grok_home).unwrap();
    let many_grok: Vec<_> = (0..(MAX_SCAN_ENTRIES + 5))
        .map(|i| json!({"session_id": format!("gk-{i}"), "pid": 999999, "cwd": repo}))
        .collect();
    fs::write(
        grok_home.join("active_sessions.json"),
        serde_json::to_string(&many_grok).unwrap(),
    )
    .unwrap();

    let agy_trunc = tmp.path().join("agy_trunc");
    fs::create_dir_all(&agy_trunc).unwrap();
    fs::write(agy_trunc.join("antigravity-cli-daemon.pid"), "502\n").unwrap();
    {
        let conn = Connection::open(agy_trunc.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                 conversation_id TEXT PRIMARY KEY,
                 title TEXT,
                 status TEXT,
                 not_fully_idle INTEGER,
                 killed INTEGER,
                 parent_conversation_id TEXT,
                 workspace_uris TEXT
             );
             BEGIN;",
        )
        .unwrap();
        let mut stmt = conn
            .prepare("INSERT INTO conversation_summaries VALUES (?1, '', 'IDLE', 0, 0, '', '[]')")
            .unwrap();
        for i in 0..(MAX_SCAN_ENTRIES + 5) {
            stmt.execute([format!("agy-{i}")]).unwrap();
        }
        drop(stmt);
        conn.execute_batch("COMMIT;").unwrap();
    }

    let mut trunc_cfg = DiscoverConfig::default();
    trunc_cfg.grok_homes.push(grok_home);
    trunc_cfg.agy_stores.push(agy_trunc);
    let alive_trunc: HashSet<u32> = [502].into_iter().collect();
    let trunc_report = discover_sessions_with_liveness(
        &repo,
        &trunc_cfg,
        &HashSet::new(),
        &Tombstones::new(),
        |pid| alive_trunc.contains(&pid),
    );
    assert!(trunc_report.truncated);
    assert!(trunc_report.warnings.iter().any(|w| w.contains("Grok active_sessions")));
    assert!(trunc_report.warnings.iter().any(|w| w.contains("Antigravity summaries")));

    // 3. Shared /proc pass: non-PID entries ignored, unreadable fdinfo skipped, incomplete_cwds warned.
    let codex_home = tmp.path().join("codex_proc");
    let rollout_dir = codex_home.join("sessions").join("2026").join("12").join("21");
    fs::create_dir_all(&rollout_dir).unwrap();
    let tid = "11111111-2222-3333-4444-555555555555";
    let rollout = rollout_dir.join(format!("rollout-2026-12-21-{tid}.jsonl"));
    fs::write(
        &rollout,
        format!(
            "{}\n{}\n",
            json!({"type": "session_meta", "payload": {"id": tid, "source": "cli", "cwd": repo}}),
            json!({"type": "event_msg", "payload": {"type": "task_started"}})
        ),
    )
    .unwrap();
    let proc_dir = tmp.path().join("proc");
    fs::create_dir_all(proc_dir.join("self")).unwrap();
    fs::write(proc_dir.join("meminfo"), "MemTotal: 0 kB\n").unwrap();
    let p601 = proc_dir.join("601");
    fs::create_dir_all(p601.join("fd")).unwrap();
    fs::create_dir_all(p601.join("fdinfo")).unwrap();
    fs::write(p601.join("comm"), "codex\n").unwrap();
    fs::write(p601.join("cmdline"), "codex\0").unwrap();
    fs::write(p601.join("cwd"), repo.to_string_lossy().as_ref()).unwrap();
    fs::write(
        p601.join("stat"),
        "601 (codex) S 1 601 601 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12345 0 0\n",
    )
    .unwrap();
    // fd 3 has missing fdinfo (simulates transient race); fd 4 is valid writable rollout.
    fs::write(p601.join("fd").join("3"), rollout.to_string_lossy().as_ref()).unwrap();
    fs::write(p601.join("fd").join("4"), rollout.to_string_lossy().as_ref()).unwrap();
    fs::write(p601.join("fdinfo").join("4"), "pos:\t0\nflags:\t0100002\n").unwrap();

    let mut proc_cfg = DiscoverConfig::default();
    proc_cfg.codex_homes.push(codex_home);
    proc_cfg.proc_dir = Some(proc_dir.clone());
    let proc_report = discover_sessions_with_liveness(
        &repo,
        &proc_cfg,
        &HashSet::new(),
        &Tombstones::new(),
        |_| true,
    );
    assert!(
        proc_report
            .sessions
            .iter()
            .any(|s| s.provider == FoundProvider::Codex && s.session_id == tid),
        "single unreadable fdinfo must not poison valid rollout fd"
    );

    // Add a second Codex process missing `stat` so incomplete_cwds suppresses and warns.
    let p602 = proc_dir.join("602");
    fs::create_dir_all(&p602).unwrap();
    fs::write(p602.join("comm"), "codex\n").unwrap();
    fs::write(p602.join("cmdline"), "codex\0").unwrap();
    fs::write(p602.join("cwd"), repo.to_string_lossy().as_ref()).unwrap();
    let inc_report = discover_sessions_with_liveness(
        &repo,
        &proc_cfg,
        &HashSet::new(),
        &Tombstones::new(),
        |_| true,
    );
    assert!(inc_report.sessions.is_empty());
    assert!(inc_report.warnings.iter().any(|w| w.contains("incomplete /proc metadata")));

    // 4. Corrupt tombstones JSON is surfaced by parse_json_str while from_json_str stays compatible.
    assert!(Tombstones::parse_json_str("{corrupt").is_err());
    let parsed = Tombstones::parse_json_str(r#"["s1","s2"]"#).unwrap();
    assert!(parsed.contains("s1"));
    assert!(parsed.contains("s2"));
    assert!(Tombstones::from_json_str("{corrupt").is_empty());
}

// After it compacts, Codex says how full the context is only in the total.
#[test]
fn a_compacted_codex_context_is_not_empty() {
    use transcripts::{ProviderKind, TranscriptCursor};
    let tmp = tempdir().unwrap();
    let log = tmp.path().join("rollout.jsonl");
    let count = |last: serde_json::Value| json!({ "type": "event_msg", "timestamp": "2026-12-20T10:00:00Z", "payload": { "type": "token_count", "info": { "last_token_usage": last, "model_context_window": 200_000 } } });
    for (last, tokens) in [(json!({ "input_tokens": 0, "total_tokens": 20_000 }), 20_000), (json!({ "input_tokens": 0, "total_tokens": 0 }), 90_000)] {
        fs::write(&log, format!("{}\n{}\n", count(json!({ "input_tokens": 90_000, "total_tokens": 91_000 })), count(last))).unwrap();
        let mut cursor = TranscriptCursor::new(&log, ProviderKind::Codex);
        cursor.advance().unwrap();
        assert_eq!(cursor.state.context.as_ref().unwrap().tokens, tokens);
    }
}
