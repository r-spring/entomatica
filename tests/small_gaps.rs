//! Small gaps checked on their own: `entomatica::activity` (F172, F12, F83, F106), the Linux
//! memory cap in a child shell only (F138), and `close` refusals on a throwaway repository (F120).
//! No provider, network, editor or model.

use entomatica::activity;

use activity::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");

fn scratch(prefix: &str) -> tempfile::TempDir {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    tempfile::Builder::new().prefix(prefix).tempdir_in(scratch).unwrap()
}

fn hidden(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(Stdio::null());
    cmd
}

// ---------------------------------------------------------------------------------------------
// F172

#[test]
fn activity_strip_buckets_and_caps() {
    assert!(activity_strip(&[], 60, 10).is_empty());
    let one = [EventPoint { at: 5, error: false }];
    assert!(activity_strip(&one, 0, 10).is_empty());
    assert!(activity_strip(&one, -1, 10).is_empty());
    assert!(activity_strip(&one, 60, 0).is_empty());

    let events = [
        EventPoint { at: 125, error: false },
        EventPoint { at: 0, error: false },
        EventPoint { at: 10, error: true },
        EventPoint { at: 20, error: false },
        EventPoint { at: 59, error: false },
        EventPoint { at: 130, error: true },
    ];
    let strip = activity_strip(&events, 60, 10);
    assert_eq!(strip.len(), 3);
    assert_eq!((strip[0].start, strip[0].end, strip[0].count, strip[0].errors, strip[0].intensity), (0, 60, 4, 1, 4));
    assert_eq!((strip[1].count, strip[1].intensity), (0, 0));
    assert_eq!((strip[2].start, strip[2].count, strip[2].errors, strip[2].intensity), (120, 2, 1, 2));
    // Deterministic, and only the newest buckets are kept under the cap.
    assert_eq!(activity_strip(&events, 60, 10), strip);
    let capped = activity_strip(&events, 60, 2);
    assert_eq!(capped.len(), 2);
    assert_eq!((capped[0].start, capped[1].start), (60, 120));
    assert_eq!((capped[1].count, capped[1].intensity), (2, 4));
    // Negative times land in their own floor bucket.
    let neg = activity_strip(&[EventPoint { at: -1, error: false }], 60, 5);
    assert_eq!((neg[0].start, neg[0].end, neg[0].intensity), (-60, 0, 4));
    // A far-apart pair never allocates more than the cap.
    let wide = activity_strip(&[EventPoint { at: i64::MIN / 2, error: false }, EventPoint { at: i64::MAX / 2, error: false }], 1, 4);
    assert_eq!(wide.len(), 4);
}

#[test]
fn context_summary_cues() {
    let normal = context_summary(64_000, Some(100_000));
    assert_eq!((normal.percent, normal.cue.as_str()), (Some(64), "normal"));
    assert_eq!(context_summary(65_000, Some(100_000)).cue, "warm");
    assert_eq!(context_summary(84_499, Some(100_000)).cue, "warm");
    assert_eq!(context_summary(84_999, Some(100_000)).cue, "hot");
    let hot = context_summary(85_000, Some(100_000));
    assert_eq!((hot.percent, hot.cue.as_str()), (Some(85), "hot"));
    assert_eq!(context_summary(500_000, Some(100_000)).percent, Some(100));
    // No limit (or zero): token fallback, no percent.
    let none = context_summary(99_999, None);
    assert_eq!((none.limit_tokens, none.percent, none.cue.as_str()), (None, None, "normal"));
    assert_eq!(context_summary(100_000, None).cue, "warm");
    assert_eq!(context_summary(160_000, Some(0)).cue, "hot");
    let value = serde_json::to_value(context_summary(10, Some(200))).unwrap();
    assert_eq!(value, json!({ "used_tokens": 10, "limit_tokens": 200, "percent": 5, "cue": "normal" }));
    // Unified with `ContextBudgetCue::evaluate`: rounded percent (129k/200k = 64.5% -> 65% warm).
    let (pct, cue) = entomatica::transcripts::ContextBudgetCue::evaluate(129_000, Some(200_000));
    let rounded = context_summary(129_000, Some(200_000));
    assert_eq!((rounded.percent, rounded.cue.as_str()), (Some(65), "warm"));
    assert_eq!(rounded.percent, pct);
    assert_eq!(cue, entomatica::transcripts::ContextBudgetCue::Warm);
}

#[test]
fn child_lanes_are_direct_children_by_id() {
    let tasks = [
        ChildTask { id: 1, parent: None, title: "Parent", state: "running", group: "", line: "" },
        ChildTask { id: 4, parent: Some(1), title: "Later", state: "queued", group: "g", line: "waiting" },
        ChildTask { id: 2, parent: Some(1), title: "First", state: "running", group: "g", line: "editing a.rs" },
        ChildTask { id: 3, parent: Some(2), title: "Grandchild", state: "done", group: "", line: "" },
        ChildTask { id: 5, parent: Some(9), title: "Other", state: "done", group: "", line: "" },
    ];
    let lanes = child_lanes(&tasks, 1);
    assert_eq!(lanes.iter().map(|l| l.id).collect::<Vec<_>>(), [2, 4]);
    assert_eq!((lanes[0].title.as_str(), lanes[0].line.as_str()), ("First", "editing a.rs"));
    assert_eq!(child_lanes(&tasks, 2).len(), 1);
    assert!(child_lanes(&tasks, 7).is_empty());
}

// ---------------------------------------------------------------------------------------------
// F12

#[test]
fn partial_reply_reads_the_tail() {
    let tmp = scratch("partial-");
    let missing = tmp.path().join("missing.jsonl");
    assert_eq!(partial_reply(&missing, 100), None);

    // Claude: the newest assistant text, past a user line and a malformed one.
    let claude = tmp.path().join("claude.jsonl");
    let lines = [
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"old"}]}}).to_string(),
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"  Working on "},{"type":"tool_use","name":"x"},{"type":"text","text":"it now  "}]}}).to_string(),
        json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]}}).to_string(),
        "{not json".to_owned(),
    ];
    std::fs::write(&claude, lines.join("\n")).unwrap();
    let before = std::fs::read(&claude).unwrap();
    assert_eq!(partial_reply(&claude, 100).as_deref(), Some("Working on it now"));
    assert_eq!(std::fs::read(&claude).unwrap(), before, "The transcript was changed");
    // Truncated to the newest characters, on a char boundary.
    let cut = partial_reply(&claude, 7).unwrap();
    assert_eq!(cut.chars().count(), 7);
    assert_eq!(cut, "…it now");
    assert_eq!(partial_reply(&claude, 0), None);

    // Codex: output_text, then trailing deltas joined in order.
    let codex = tmp.path().join("codex.jsonl");
    let lines = [
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done before"}]}}).to_string(),
        json!({"type":"event_msg","payload":{"type":"agent_message_delta","delta":"Héllo "}}).to_string(),
        json!({"type":"event_msg","payload":{"type":"agent_message_delta","delta":"wörld"}}).to_string(),
    ];
    std::fs::write(&codex, lines.join("\n")).unwrap();
    assert_eq!(partial_reply(&codex, 50).as_deref(), Some("Héllo wörld"));
    assert_eq!(partial_reply(&codex, 4).as_deref(), Some("…rld"));

    // Only the tail is read: a huge head is skipped and the newest line still found.
    let big = tmp.path().join("big.jsonl");
    let mut text = String::new();
    let filler = json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"x".repeat(1000)}]}}).to_string();
    for _ in 0..400 {
        text.push_str(&filler);
        text.push('\n');
    }
    text.push_str(&json!({"role":"assistant","text":"newest"}).to_string());
    std::fs::write(&big, text).unwrap();
    assert!(std::fs::metadata(&big).unwrap().len() > PARTIAL_TAIL_BYTES);
    assert_eq!(partial_reply(&big, 100).as_deref(), Some("newest"));

    // Nothing an assistant wrote.
    let users = tmp.path().join("users.jsonl");
    std::fs::write(&users, json!({"type":"user","message":{"role":"user","content":"hi"}}).to_string()).unwrap();
    assert_eq!(partial_reply(&users, 100), None);

    // Chunk boundary immediately after '\n' keeps the first line in the tail window.
    let exact = tmp.path().join("exact_boundary.jsonl");
    // Build exact size tail: `exact_record` length == PARTIAL_TAIL_BYTES, preceded by `{"type":"user"}\n`.
    let fixed_prefix = "{\"role\":\"assistant\",\"text\":\"";
    let fixed_suffix = "\"}";
    let exact_text = "E".repeat(PARTIAL_TAIL_BYTES as usize - fixed_prefix.len() - fixed_suffix.len());
    let exact_record = format!("{fixed_prefix}{exact_text}{fixed_suffix}");
    assert_eq!(exact_record.len() as u64, PARTIAL_TAIL_BYTES);
    std::fs::write(&exact, format!("{{\"type\":\"user\"}}\n{exact_record}")).unwrap();
    assert_eq!(
        partial_reply(&exact, exact_text.len()).as_deref(),
        Some(exact_text.as_str())
    );

    // Intervening non-assistant event does not break trailing delta joining, and non-assistant
    // `record["delta"]` is ignored while assistant `delta` is joined.
    let interleaved = tmp.path().join("interleaved.jsonl");
    let ilines = [
        json!({"type":"assistant_delta","delta":"One "}).to_string(),
        json!({"type":"usage","input_tokens":123}).to_string(),
        json!({"type":"tool","delta":"IGNORED"}).to_string(),
        json!({"role":"assistant","delta":{"text":"two"}}).to_string(),
        json!({"type":"progress","step":2}).to_string(),
        json!({"role":"assistant","delta":"!"}).to_string(),
    ];
    std::fs::write(&interleaved, ilines.join("\n")).unwrap();
    assert_eq!(partial_reply(&interleaved, 100).as_deref(), Some("One two!"));
}

#[test]
fn transcript_cursor_fingerprint_resume_async_fifo_and_cap() {
    use entomatica::transcripts::{ProviderKind, SubagentState, TranscriptCursor};

    let tmp = scratch("tx-fixes-");

    // 1. Head fingerprint resets when overwritten to equal or greater length.
    let log = tmp.path().join("rotate.jsonl");
    let line_a = json!({
        "type": "assistant",
        "message": {"role": "assistant", "usage": {"input_tokens": 1000, "context_window": 10000}, "content": [{"type": "text", "text": "aaaa"}]}
    })
    .to_string();
    std::fs::write(&log, format!("{line_a}\n")).unwrap();
    let (mut cursor, moved) = TranscriptCursor::resume(None, &log, ProviderKind::Claude).unwrap();
    assert!(moved);
    assert_eq!(cursor.state.context.as_ref().unwrap().tokens, 1000);
    let saved = serde_json::to_string(&cursor).unwrap();

    // 2. Partial trailing line: resume() reports moved == false.
    let partial = "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\"";
    std::fs::write(&log, format!("{line_a}\n{partial}")).unwrap();
    let (c_partial, moved_partial) =
        TranscriptCursor::resume(Some(&saved), &log, ProviderKind::Claude).unwrap();
    assert!(!moved_partial);
    assert_eq!(c_partial.offset, cursor.offset);

    // Overwrite with DIFFERENT content of equal/greater length -> resets and re-parses.
    let line_b = json!({
        "type": "assistant",
        "message": {"role": "assistant", "usage": {"input_tokens": 9000, "context_window": 10000}, "content": [{"type": "text", "text": "bbbb-longer"}]}
    })
    .to_string();
    assert!(line_b.len() >= line_a.len());
    std::fs::write(&log, format!("{line_b}\n")).unwrap();
    let r_reset = cursor.advance().unwrap();
    assert!(r_reset.reset);
    assert_eq!(r_reset.lines_parsed, 1);
    assert_eq!(cursor.state.context.as_ref().unwrap().tokens, 9000);

    // 3. Async Claude Agent launch stays Running and links <task-notification> to original entry.
    let async_log = tmp.path().join("async.jsonl");
    let async_lines = [
        json!({
            "type": "assistant",
            "timestamp": "2026-12-20T10:00:00Z",
            "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Agent", "input": {"subagent_type": "reviewer", "description": "Check diff"}}]}
        })
        .to_string(),
        json!({
            "type": "user",
            "timestamp": "2026-12-20T10:00:01Z",
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "Async agent launched successfully.\nagentId: bg-42"}]}
        })
        .to_string(),
    ];
    std::fs::write(&async_log, format!("{}\n", async_lines.join("\n"))).unwrap();
    let mut ac = TranscriptCursor::new(&async_log, ProviderKind::Claude);
    ac.advance().unwrap();
    assert_eq!(ac.subagents().len(), 1);
    assert_eq!(ac.subagents()[0].id, "toolu_1");
    assert_eq!(ac.subagents()[0].state, SubagentState::Running);

    let done_line = json!({
        "type": "user",
        "timestamp": "2026-12-20T10:01:00Z",
        "message": {"role": "user", "content": "<task-notification><task-id>bg-42</task-id><status>completed</status><summary>Looks clean</summary></task-notification>"}
    })
    .to_string();
    std::fs::write(&async_log, format!("{}\n{done_line}\n", async_lines.join("\n"))).unwrap();
    ac.advance().unwrap();
    assert_eq!(ac.subagents().len(), 1, "expected task-notification to update original entry");
    assert_eq!(ac.subagents()[0].id, "toolu_1");
    assert_eq!(ac.subagents()[0].role, "reviewer");
    assert_eq!(ac.subagents()[0].state, SubagentState::Completed);
    assert_eq!(ac.subagents()[0].doing, "Looks clean");

    // 4. seen_tool_ids evicts oldest (FIFO), not lexicographically smallest.
    let sub_log = tmp.path().join("agent-fifo.jsonl");
    let mut sub_lines = Vec::with_capacity(4100);
    sub_lines.push(
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"z-first","name":"Read","input":{}}]}})
            .to_string(),
    );
    for i in 0..4096 {
        sub_lines.push(
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":format!("a-{i:04}"),"name":"Read","input":{}}]}})
                .to_string(),
        );
    }
    sub_lines.push(
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"a-0000","name":"Read","input":{}}]}})
            .to_string(),
    );
    std::fs::write(&sub_log, format!("{}\n", sub_lines.join("\n"))).unwrap();
    let mut sc = TranscriptCursor::for_claude_subagent(&sub_log);
    sc.advance().unwrap();
    assert_eq!(sc.subagents()[0].steps, 4097, "a-0000 should still be deduplicated");
    let replay_oldest = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"z-first","name":"Read","input":{}}]}}).to_string();
    std::fs::write(&sub_log, format!("{}\n{replay_oldest}\n", sub_lines.join("\n"))).unwrap();
    sc.advance().unwrap();
    assert_eq!(sc.subagents()[0].steps, 4098, "z-first should have been evicted first");

    // 5. pending_agy_subagents queue is capped.
    let agy_log = tmp.path().join("agy-cap.jsonl");
    let mut agy_lines = Vec::new();
    for i in 0..80 {
        agy_lines.push(
            json!({"tool_calls":[{"name":"invoke_subagent","args":{"TypeName":format!("role-{i}"),"Prompt":"work"}}]})
                .to_string(),
        );
    }
    agy_lines.push(
        json!({"content":"Created the following subagent {\"conversationId\":\"cid-1\"}"}).to_string(),
    );
    std::fs::write(&agy_log, format!("{}\n", agy_lines.join("\n"))).unwrap();
    let mut ag = TranscriptCursor::new(&agy_log, ProviderKind::Antigravity);
    ag.advance().unwrap();
    assert_eq!(ag.subagents().len(), 1);
    assert_eq!(ag.subagents()[0].role, "role-16");
    let serialized = serde_json::to_value(&ag).unwrap();
    assert_eq!(serialized["state"]["pending_agy_subagents"].as_array().unwrap().len(), 63);
}

// ---------------------------------------------------------------------------------------------
// F83

fn write_receipt(state: &Path, name: &str, value: &Value) {
    let dir = state.join(RECEIPTS_SUBDIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), serde_json::to_string_pretty(value).unwrap()).unwrap();
}

#[test]
fn receipts_list_read_and_replay() {
    let tmp = scratch("receipts-");
    let state = tmp.path().join("state");
    assert!(list_receipts(&state).unwrap().is_empty());

    write_receipt(&state, "100-title-3.json", &json!({"kind":"title","provider":"claude","model":"m","sent":"Name it","started":100,"outcome":"answered","error":null,"title":"Fix the login"}));
    write_receipt(&state, "200-refine-3.json", &json!({"kind":"refine","sent":"Refine","started":200,"outcome":"answered","result":{"kind":"questions","revision":"","questions":[{"question":"Which?","reason":"r","suggested":"a"}]}}));
    write_receipt(&state, "150-title-4.json", &json!({"kind":"title","sent":"Name it","started":150,"outcome":"answered","title":"   "}));
    write_receipt(&state, "160-refine-5.json", &json!({"kind":"refine","sent":"Refine","started":160,"outcome":"answered","result":{"kind":"revision","revision":"","questions":[]}}));
    write_receipt(&state, "170-refine-6.json", &json!({"kind":"refine","prompt":"Refine","started":170,"outcome":"timed_out","error":"took too long"}));
    write_receipt(&state, "180-refine-7.json", &json!({"kind":"refine","started":180,"outcome":"running"}));
    let dir = state.join(RECEIPTS_SUBDIR);
    std::fs::write(dir.join(".hidden.json"), "{}").unwrap();
    std::fs::write(dir.join("notes.txt"), "x").unwrap();

    let listed = list_receipts(&state).unwrap();
    let names: Vec<&str> = listed.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["200-refine-3.json", "180-refine-7.json", "170-refine-6.json", "160-refine-5.json", "150-title-4.json", "100-title-3.json"]);
    assert_eq!((listed[5].kind.as_str(), listed[5].provider.as_str()), ("title", "claude"));

    assert_eq!(read_receipt(&state, "100-title-3.json").unwrap()["title"], "Fix the login");
    std::fs::write(tmp.path().join("outside.json"), "{}").unwrap();
    for bad in ["../outside.json", "..\\outside.json", "a/b.json", "a\\b.json", ".hidden.json", "notes.txt", "", ".json", "C:x.json", "missing.json"] {
        assert!(read_receipt(&state, bad).is_err(), "{bad:?} was read");
    }

    let ok = replay_receipt(&state, "100-title-3.json").unwrap();
    assert!(ok.valid && ok.output_checked, "{ok:?}");
    assert!(replay_receipt(&state, "200-refine-3.json").unwrap().valid);
    let empty_title = replay_receipt(&state, "150-title-4.json").unwrap();
    assert!(!empty_title.valid && empty_title.problems.iter().any(|p| p.contains("title is empty")));
    let empty_revision = replay_receipt(&state, "160-refine-5.json").unwrap();
    assert!(!empty_revision.valid && empty_revision.problems.iter().any(|p| p.contains("revision")));
    let timed_out = replay_receipt(&state, "170-refine-6.json").unwrap();
    assert!(timed_out.valid && !timed_out.output_checked, "{timed_out:?}");
    let running = replay_receipt(&state, "180-refine-7.json").unwrap();
    assert!(!running.valid && running.problems.iter().any(|p| p.contains("sent")) && running.problems.iter().any(|p| p.contains("running")));
    assert!(replay_receipt(&state, "../outside.json").is_err());

    // The shapes directly.
    assert!(validate_output("title", &json!({"title":"A"})).is_empty());
    assert!(!validate_output("title", &json!({"title":7})).is_empty());
    assert!(!validate_output("title", &json!("A")).is_empty());
    assert!(validate_output("refine", &json!({"kind":"unchanged","revision":"","questions":[]})).is_empty());
    assert!(!validate_output("refine", &json!({"kind":"maybe"})).is_empty());
    assert!(!validate_output("refine", &json!({"kind":"unchanged","questions":[{"question":"q"}]})).is_empty());
    assert!(!validate_output("refine", &json!({"kind":"questions","questions":[{"question":"a"},{"question":"b"},{"question":"c"},{"question":"d"}]})).is_empty());
    assert!(!validate_output("other", &json!({})).is_empty());
}

#[test]
fn regression_runs_fixtures() {
    let tmp = scratch("regression-");
    let dir = tmp.path().join("fixtures");
    assert!(run_regression(&dir).is_err());
    std::fs::create_dir_all(&dir).unwrap();
    let fixtures = [
        ("a.json", json!({"name":"good title","kind":"title","output":{"title":"Ship it"},"expect_valid":true})),
        ("b.json", json!({"name":"blank title","kind":"title","output":{"title":""},"expect_valid":false})),
        ("c.json", json!({"name":"revision","kind":"refine","output":{"kind":"revision","revision":"New draft","questions":[]},"expect_valid":true})),
        ("d.json", json!({"name":"wrong expectation","kind":"refine","output":{"kind":"questions","questions":[]},"expect_valid":true})),
    ];
    for (file, value) in &fixtures {
        std::fs::write(dir.join(file), value.to_string()).unwrap();
    }
    std::fs::write(dir.join("e.json"), "{broken").unwrap();
    std::fs::write(dir.join("readme.md"), "ignored").unwrap();
    let report = run_regression(&dir).unwrap();
    assert_eq!((report.total, report.passed, report.failed), (5, 3, 2), "{report:?}");
    assert_eq!(report.failures[0].name, "wrong expectation");
    assert!(report.failures[0].reason.contains("expected valid"));
    assert_eq!(report.failures[1].file, "e.json");
    assert_eq!(run_regression(&dir).unwrap(), report);
}

// ---------------------------------------------------------------------------------------------
// F106

fn task(id: u32, source: &str, state: &str, checks: &str, discarded: bool, follow_ups: u32) -> ReportTask {
    ReportTask { id, source: source.into(), state: state.into(), checks: checks.into(), discarded, follow_ups }
}

fn stone(id: u32, source: &str, outcome: &str, checks: &str, reviewed: bool, at: i64) -> OutcomeTombstone {
    OutcomeTombstone { id, source: source.into(), outcome: outcome.into(), checks: checks.into(), reviewed, at }
}

#[test]
fn tombstones_and_enhanced_report() {
    let tmp = scratch("report-");
    let state = tmp.path().join("state").join("nested");
    assert!(load_tombstones(&state).unwrap().is_empty());
    let first = stone(10, "refine", "passed", "passed", false, 1);
    let second = stone(11, "", "", "", true, 2);
    append_tombstone(&state, &first).unwrap();
    append_tombstone(&state, &second).unwrap();
    let file = state.join(TOMBSTONES_FILE);
    let mut text = std::fs::read_to_string(&file).unwrap();
    text.push_str("\n   \n");
    std::fs::write(&file, text).unwrap();
    let loaded = load_tombstones(&state).unwrap();
    assert_eq!(loaded, [first.clone(), second.clone()]);

    let tasks = [
        task(1, "refine", "done", "passed", false, 1),
        task(2, "refine", "done", "", false, 0),     // reviewed below
        task(3, "refine", "done", "failed", false, 2),
        task(4, "refine", "done", "passed", true, 0), // discarded
        task(5, "manual", "done", "", false, 0),
        task(6, "manual", "running", "", false, 0),
        task(7, "manual", "queued", "", false, 0),
    ];
    let mut stones = loaded;
    stones.push(stone(10, "refine", "failed", "failed", false, 0)); // older, ignored
    stones.push(stone(1, "refine", "failed", "", false, 9)); // still on the board, ignored
    let report = enhanced_report(&tasks, &stones, &[2]);
    let refine = &report["sources"]["refine"];
    assert_eq!(refine["total"], 5);
    assert_eq!(refine["passed"], 3); // 1, 2 by review, tombstone 10
    assert_eq!(refine["failed"], 2); // 3, 4 discarded
    assert_eq!(refine["unverified"], 0);
    assert_eq!((refine["reviewed"].clone(), refine["deleted"].clone(), refine["follow_ups"].clone()), (json!(1), json!(1), json!(3)));
    let manual = &report["sources"]["manual"];
    assert_eq!((manual["total"].clone(), manual["unverified"].clone(), manual["queued_or_active"].clone()), (json!(3), json!(1), json!(2)));
    let unknown = &report["sources"]["unknown"];
    assert_eq!((unknown["deleted"].clone(), unknown["reviewed"].clone(), unknown["passed"].clone()), (json!(1), json!(1), json!(1)));
    let totals = &report["totals"];
    assert_eq!(totals["total"], 9);
    assert_eq!((totals["passed"].clone(), totals["failed"].clone(), totals["deleted"].clone(), totals["reviewed"].clone()), (json!(4), json!(2), json!(2), json!(2)));
    assert_eq!(enhanced_report(&[], &[], &[])["totals"]["total"], 0);
}

// ---------------------------------------------------------------------------------------------
// F138: the cap is checked inside child shells only; the test runner is never capped.

#[cfg(target_os = "linux")]
#[test]
fn memory_limit_applies_to_a_child_only() {
    use entomatica::wsl::{apply_memory_limit_mb, MemoryLimitOutcome};
    use std::os::unix::process::CommandExt;
    let _: fn(u64) -> anyhow::Result<MemoryLimitOutcome> = apply_memory_limit_mb;
    assert!(apply_memory_limit_mb(0).is_err());
    let before = std::fs::read_to_string("/proc/self/limits").unwrap();

    let out = Command::new("/bin/sh").args(["-c", "ulimit -v 262144 && ulimit -v"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "262144");

    // The helper itself, run in the child between fork and exec.
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "ulimit -v"]);
    // SAFETY: `apply_memory_limit_mb_io` only calls getrlimit/setrlimit and never allocates.
    unsafe {
        cmd.pre_exec(|| entomatica::wsl::apply_memory_limit_mb_io(256).map(|_| ()));
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let shown = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    // A hard limit below 256 MiB is kept; otherwise the child reports exactly 256 MiB in KiB.
    assert!(shown == "262144" || shown.parse::<u64>().is_ok_and(|kib| kib < 262_144), "{shown}");

    assert_eq!(std::fs::read_to_string("/proc/self/limits").unwrap(), before, "The test runner was capped");
}

#[cfg(not(target_os = "linux"))]
#[test]
fn memory_limit_is_a_clean_no_op_off_linux() {
    use entomatica::wsl::{apply_memory_limit_mb, MemoryLimitOutcome};
    let _: fn(u64) -> anyhow::Result<MemoryLimitOutcome> = apply_memory_limit_mb;
    assert_eq!(apply_memory_limit_mb(256).unwrap(), MemoryLimitOutcome::UnsupportedPlatform);
    assert!(apply_memory_limit_mb(0).is_err());
}

// ---------------------------------------------------------------------------------------------
// F120: `close` refuses, changing nothing, on a throwaway repository.

fn git(cwd: &Path, args: &[&str]) -> String {
    let mut cmd = hidden("git");
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE"] {
        cmd.env_remove(key);
    }
    let out = cmd
        .current_dir(cwd)
        .args(["-c", "user.name=Close Test", "-c", "user.email=close@example.invalid"])
        .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn cli(dir: &Path, args: &[&str]) -> Output {
    hidden(CLI)
        .current_dir(dir)
        .env("ENTOMATICA_HOME", dir.parent().unwrap().join("home"))
        .env("ENTOMATICA_PROJECT", dir)
        .env_remove("ENTOMATICA_TASK")
        .env_remove("ENTOMATICA_ATTEMPT")
        .args(args)
        .output()
        .unwrap()
}

fn cli_ok(dir: &Path, args: &[&str]) -> String {
    let out = cli(dir, args);
    assert!(out.status.success(), "entomatica {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn refused(dir: &Path, args: &[&str]) -> String {
    let out = cli(dir, args);
    assert!(!out.status.success(), "entomatica {args:?} was not refused");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn close_refuses_and_changes_nothing() {
    let tmp = scratch("close-");
    let dir: PathBuf = tmp.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("readme.txt"), "fixture").unwrap();
    git(&dir, &["add", "readme.txt"]);
    git(&dir, &["commit", "-qm", "start"]);
    cli_ok(&dir, &["init", "1"]);
    cli_ok(&dir, &["add", "--worktree", "Isolated"]);
    cli_ok(&dir, &["add", "In place"]);
    let before: Value = serde_json::from_str(&cli_ok(&dir, &["list", "--json"])).unwrap();

    let queued = refused(&dir, &["close", "1"]);
    assert!(queued.contains("nothing was changed") && queued.contains("only a task in Review"), "{queued}");
    let in_place = refused(&dir, &["close", "2"]);
    assert!(in_place.contains("nothing was changed") && in_place.contains("project folder"), "{in_place}");
    refused(&dir, &["close", "99"]);
    refused(&dir, &["close"]);

    let after: Value = serde_json::from_str(&cli_ok(&dir, &["list", "--json"])).unwrap();
    let states = |v: &Value| v["tasks"].as_array().unwrap().iter().map(|t| t["state"].clone()).collect::<Vec<_>>();
    assert_eq!(states(&before), states(&after));
    assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]), "1");
    assert!(git(&dir, &["status", "--porcelain", "--untracked-files=no"]).is_empty());
}
