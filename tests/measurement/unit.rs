//! All of the sessions here are invented. `PRIVATE-TEXT` stands where a real one has text.

use super::collect::Collector;
use super::consent::Grant;
use super::control::{Control, State as Phase, Want};
use super::fact::Fact;
use super::ledger::{Asked, Ledger, Place, Stream};
use super::record::{Body, Record, Run, State, Verdict};
use super::source::{head, Adapter, Tail};
use super::store::Store;
use super::metric::{Metric, Reason};
use super::{labels, summary, Provider};
use crate::board::Board;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const PLACE: Place = Place { task: 1, root: 1 };
const DAY: i64 = 86_400;

fn identity() -> Result<String> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    Ok(format!("id-{}", NEXT.fetch_add(1, Ordering::Relaxed)))
}

fn ledger() -> Ledger {
    Ledger::new(HashSet::new(), true, identity)
}

fn stream(provider: Provider, worker: &str, allows_unreviewed: bool) -> Stream {
    let asked = Asked { model: "my-secret-model".into(), effort: "high".into(), permission: "ask".into() };
    Stream::new(provider, PLACE, worker.into(), asked, allows_unreviewed)
}

fn feed(ledger: &mut Ledger, stream: &mut Stream, adapter: &mut Adapter, lines: &str) -> Result<()> {
    for line in lines.lines() {
        let mut facts = Vec::new();
        adapter.line(&serde_json::from_str(line)?, &mut facts);
        facts.into_iter().try_for_each(|fact| ledger.take(stream, fact))?;
    }
    Ok(())
}

fn measured(provider: Provider, lines: &str) -> Result<(Ledger, Vec<Record>)> {
    let (mut ledger, mut stream) = (ledger(), stream(provider, "1", true));
    let mut adapter = Adapter::new(provider, None, true, false);
    feed(&mut ledger, &mut stream, &mut adapter, lines)?;
    ledger.cover()?;
    let records = ledger.take_records();
    Ok((ledger, records))
}

fn turn(records: &[Record]) -> Value {
    let turn = records.iter().rev().find(|record| matches!(record.body, Body::Turn(_)));
    serde_json::to_value(&turn.expect("a turn").body).expect("json")["record"].take()
}

/// The shared contract's own fixture gives these totals for these two calls.
#[test]
fn codex_calls_count_once_whatever_repeats_them() -> Result<()> {
    let lines = include_str!("codex.jsonl");
    let (mut ledger, mut stream) = (ledger(), stream(Provider::Codex, "1", false));
    let mut adapter = Adapter::new(Provider::Codex, Some("thread-a".into()), true, false);
    ledger.started();
    ledger.seen(PLACE, None)?;
    ledger.state(PLACE, State::Running, 0)?;
    feed(&mut ledger, &mut stream, &mut adapter, lines)?;
    ledger.checked(PLACE, 1, true)?;
    ledger.judged(PLACE, Verdict::Pass)?;
    ledger.state(PLACE, State::Done, 20_000)?;
    ledger.observed();
    ledger.cover()?;
    let records = ledger.take_records();
    let told = summary::of(&records);

    let usage = &told["usage"][0];
    assert_eq!(told["usage"].as_array().map(Vec::len), Some(1));
    for (name, value) in [
        ("calls", 2), ("input", 160), ("cache_read", 100), ("cache_write", 0), ("output", 30), ("total", 190),
        ("fresh", 90), ("reasoning", 7), ("non_reasoning_output", 23),
    ] {
        assert_eq!(usage[name], json!({ "value": value, "known_part": value, "unknown": 0 }), "{name}");
    }
    assert_eq!(usage["group"], json!({ "provider": "codex", "served_model": "gpt-5", "requested_effort": "medium", "scope": "call" }));
    assert_eq!(told["coverage"]["repeated_readings"], 1);
    assert_eq!(told["coverage"]["eligible_starts"]["value"], 1);
    assert_eq!(told["provider_totals"], json!({ "agree": 1, "disagree": 0 }));
    assert_eq!(told["missing"]["reasoning_ms"], json!({ "unsupported": 2 }));
    assert_eq!((&told["outcomes"]["first_pass"], &told["outcomes"]["checks_passed"]), (&json!(1), &json!(1)));

    let turn = turn(&records);
    assert_eq!((&turn["waiting_ms"]["value"], &turn["unattributed_ms"]["value"]), (&json!(11_000), &json!(9_000)));
    assert_eq!(turn["reasoning_ms"], json!({ "value": null, "unit": "ms", "method": "unknown", "reason": "unsupported" }));

    // Each frame has the fields of the shared fixture's frame for its topic.
    let fields = |record: &Value| record.as_object().map(|it| it.keys().cloned().collect::<HashSet<_>>());
    let shared: Vec<Value> = include_str!("../addons/events.jsonl").lines().map(serde_json::from_str).collect::<Result<_, _>>()?;
    let frames: Vec<Value> = records.iter().filter_map(|record| record.frame(1)).collect();
    for shared in &shared {
        let topic = &shared["params"]["topic"];
        let frame = frames.iter().find(|frame| frame["params"]["topic"] == *topic).expect("a frame of each topic");
        assert_eq!(fields(&frame["params"]["record"]), fields(&shared["params"]["record"]), "{topic}");
    }
    let verdicts: Vec<_> = frames.iter().filter(|frame| frame["params"]["topic"] == "task.outcome").map(|frame| &frame["params"]["record"]).collect();
    assert_eq!(verdicts.last().map(|it| (&it["verdict"], &it["evidence_kind"])), Some((&json!("pass"), &json!("user"))));
    assert!(verdicts.windows(2).all(|two| two[0]["event_id"] == two[1]["event_id"] && two[0]["revision"].as_u64() < two[1]["revision"].as_u64()));

    let kept = serde_json::to_string(&records)?;
    for private in ["PRIVATE", "thread-a", "turn-a", "response-a", "tool-a", "my-secret-model"] {
        assert!(!kept.contains(private), "{private}");
    }
    assert!(records.iter().all(Record::is_sound));
    Ok(())
}

#[test]
fn a_running_total_that_goes_back_loses_its_interval_only() -> Result<()> {
    let (ledger, records) = measured(Provider::Codex, include_str!("codex-totals.jsonl"))?;
    let told = summary::of(&records);
    // The reading at the reset is only the new baseline, and the one after it counts from there.
    assert_eq!((ledger.readings(), ledger.gaps()), (3, 1));
    assert_eq!(told["usage"][0]["total"]["value"], 190 + 9);
    assert_eq!(told["coverage"]["gaps"], json!({ "reset": 1 }));

    // A session that was going on has no baseline until its next total.
    let (mut ledger, mut stream) = (self::ledger(), stream(Provider::Codex, "1", false));
    let mut adapter = Adapter::new(Provider::Codex, None, false, false);
    feed(&mut ledger, &mut stream, &mut adapter, &include_str!("codex-totals.jsonl").lines().take(6).collect::<Vec<_>>().join("\n"))?;
    let told = summary::of(&ledger.take_records());
    assert_eq!(told["usage"][0]["total"]["value"], 70);
    assert_eq!(told["coverage"]["gaps"], json!({ "baseline_missing": 1 }));
    Ok(())
}

#[test]
fn an_unreviewed_version_is_set_aside_and_a_copied_call_is_refused() -> Result<()> {
    let lines = include_str!("codex.jsonl").replace("0.150.0", "0.999.0");
    let (mut ledger, mut one) = (ledger(), stream(Provider::Codex, "1", false));
    feed(&mut ledger, &mut one, &mut Adapter::new(Provider::Codex, None, true, false), &lines)?;
    assert_eq!((ledger.readings(), ledger.set_aside()), (0, 3));

    let (mut one, mut two) = (stream(Provider::Codex, "1", true), stream(Provider::Codex, "2", true));
    feed(&mut ledger, &mut one, &mut Adapter::new(Provider::Codex, None, true, false), &lines)?;
    feed(&mut ledger, &mut two, &mut Adapter::new(Provider::Codex, None, true, false), &lines)?;
    assert_eq!(ledger.calls(), 2);
    ledger.cover()?;
    assert_eq!(summary::of(&ledger.take_records())["coverage"]["set_aside"], json!({ "quarantined": 3, "shared_call": 3 }));
    Ok(())
}

#[test]
fn claude_counts_the_last_line_of_a_message() -> Result<()> {
    let (ledger, records) = measured(Provider::Claude, include_str!("claude.jsonl"))?;
    let told = summary::of(&records);
    let usage = &told["usage"][0];
    assert_eq!(ledger.calls(), 2);
    assert_eq!((&usage["input"]["value"], &usage["cache_read"]["value"], &usage["output"]["value"]), (&json!(195), &json!(160), &json!(28)));
    // One message stated its thinking and the other did not, so the whole is unknown.
    assert_eq!(usage["reasoning"], json!({ "value": null, "known_part": 5, "unknown": 1 }));
    assert_eq!(told["coverage"]["set_aside"], json!({ "foreign": 1 }));
    let turn = turn(&records);
    assert_eq!((&turn["wall_ms"]["value"], &turn["tool_wait_ms"]["value"]), (&json!(10_000), &json!(4_000)));
    assert_eq!(told["tasks"], json!([]));
    assert!(records.iter().any(|record| matches!(&record.body, Body::Child(child) if !child.is_included && !child.is_measured)));
    Ok(())
}

#[test]
fn antigravity_input_is_unknown_until_the_session_shows_its_meaning() -> Result<()> {
    let lines = include_str!("antigravity.jsonl");
    let early = lines.lines().take(3).collect::<Vec<_>>().join("\n");
    let told = summary::of(&measured(Provider::Antigravity, &early)?.1);
    assert_eq!(told["usage"][0]["input"], json!({ "value": null, "known_part": 0, "unknown": 1 }));
    assert_eq!(told["usage"][0]["output"]["value"], 9);

    let told = summary::of(&measured(Provider::Antigravity, lines)?.1);
    assert_eq!(told["usage"][0]["input"]["value"], (50 + 40) + (10 + 90));
    assert_eq!(told["usage"][0]["group"]["scope"], "step");
    assert_eq!(told["usage"][0]["calls"]["value"], Value::Null);
    Ok(())
}

#[test]
fn grok_rows_are_intervals_and_waits_overlap_once() -> Result<()> {
    let file: Value = serde_json::from_str(include_str!("grok-usage.json"))?;
    let (mut ledger, mut stream) = (ledger(), stream(Provider::Grok, "1", true));
    let mut adapter = Adapter::new(Provider::Grok, None, true, false);
    feed(&mut ledger, &mut stream, &mut adapter, include_str!("grok-events.jsonl"))?;
    for _ in 0..2 {
        let mut facts = Vec::new();
        adapter.usage(&file, &mut facts);
        facts.into_iter().try_for_each(|fact| ledger.take(&mut stream, fact))?;
    }
    let records = ledger.take_records();
    let told = summary::of(&records);
    assert_eq!((ledger.readings(), ledger.calls()), (2, 5));
    let total = |served: Value| told["usage"].as_array().into_iter().flatten().find(|it| it["group"]["served_model"] == served).map(|it| it["total"]["value"].clone());
    assert_eq!(total(json!("grok-4.7")), Some(json!(300)));
    assert_eq!(total(Value::Null), Some(json!(150)));
    assert_eq!(told["provider_totals"], json!({ "agree": 1, "disagree": 0 }));
    let turn = turn(&records);
    let part = |name: &str| turn[name]["value"].clone();
    assert_eq!((part("tool_wait_ms"), part("user_wait_ms"), part("waiting_ms")), (json!(7_000), json!(6_000), json!(11_000)));
    assert_eq!((part("unattributed_ms"), part("reasoning_ms"), part("first_output_ms")), (json!(9_000), json!(2_000), json!(1_000)));

    // In a session that was going on, only what comes after the first look counts.
    let mut adapter = Adapter::new(Provider::Grok, None, false, false);
    let mut facts = Vec::new();
    adapter.usage(&file, &mut facts);
    assert_eq!(facts, [Fact::Gap(Reason::BaselineMissing)]);
    Ok(())
}

#[test]
fn two_workers_at_once_take_the_time_of_one() -> Result<()> {
    assert_eq!(summary::time_of(&[(0, 8_000), (0, 5_000)]), (8_000, 13_000));

    let mut ledger = ledger();
    let (root, child) = (Place { task: 1, root: 1 }, Place { task: 2, root: 1 });
    ledger.seen(root, None)?;
    ledger.seen(child, Some(1))?;
    let run = |end| Run { queued_ms: Metric::derived_ms(0), start_ms: 0, end_ms: Some(end) };
    ledger.attempt(root, 1, run(8_000))?;
    ledger.attempt(child, 1, run(5_000))?;
    // The parent's 300 already contain what its subagent used, so nothing is added.
    let mut parent = stream(Provider::Grok, "1", true);
    let row = json!({ "session": { "inputTokens": 250, "outputTokens": 50 }, "turns": [{ "turnNumber": 1, "inputTokens": 250, "outputTokens": 50 }] });
    let mut facts = vec![Fact::Child { key: "inside".into(), is_included: true }];
    Adapter::new(Provider::Grok, None, true, false).usage(&row, &mut facts);
    facts.into_iter().try_for_each(|fact| ledger.take(&mut parent, fact))?;
    let mut records = ledger.take_records();
    let task = summary::of(&records)["tasks"][0].take();
    assert_eq!((&task["tasks"], &task["total"]["value"], &task["fresh"]["value"]), (&json!(2), &json!(300), &Value::Null));
    assert_eq!((&task["elapsed_ms"], &task["worker_ms"], &task["is_complete"]), (&json!(8_000), &json!(13_000), &json!(true)));
    ledger.take(&mut parent, Fact::Child { key: "elsewhere".into(), is_included: false })?;
    records.extend(ledger.take_records());
    assert_eq!(summary::of(&records)["tasks"][0]["is_complete"], false);
    Ok(())
}

#[test]
fn a_verdict_after_a_correction_is_not_a_first_pass() -> Result<()> {
    let mut ledger = ledger();
    ledger.judged(PLACE, Verdict::Rejected)?;
    ledger.judged(PLACE, Verdict::Pass)?;
    let told = summary::of(&ledger.take_records());
    assert_eq!(told["outcomes"]["verdicts"], json!({ "pass_after_rework": 1 }));
    Ok(())
}

#[test]
fn a_file_is_read_from_where_measuring_began() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("session.jsonl");
    let lines = include_str!("codex.jsonl");
    let at = |time| super::time::written_ms(time).expect("a time");
    let readings = |facts: &[Fact]| facts.iter().filter(|fact| matches!(fact, Fact::Usage(_))).count();
    fs::write(&path, "")?;
    assert!(head(&path, 0)?.is_none());

    // Half a line waits for its other half.
    let (early, late) = lines.split_at(lines.find("response-b").expect("second call"));
    fs::write(&path, early)?;
    let (mut adapter, mut facts) = (Adapter::new(Provider::Codex, None, true, false), Vec::new());
    let first = head(&path, at("2030-01-01T00:00:00Z"))?.expect("dated");
    assert!(first.is_whole);
    let mut tail = Tail::new(path.clone(), &first, at("2030-01-01T00:00:00Z"))?;
    assert!(tail.read(&mut adapter, &mut facts)?);
    assert_eq!(readings(&facts), 2);
    fs::OpenOptions::new().append(true).open(&path)?.write_all(late.as_bytes())?;
    assert!(tail.read(&mut adapter, &mut facts)?);
    assert_eq!(readings(&facts), 3);
    fs::write(&path, "{}\n")?;
    assert!(!tail.read(&mut adapter, &mut facts)?);

    // What was there before does not count, but the version in the first line does.
    fs::write(&path, lines)?;
    let since = at("2030-01-01T00:00:12Z");
    let first = head(&path, since)?.expect("dated");
    assert!(!first.is_whole);
    let (mut adapter, mut facts) = (Adapter::new(Provider::Codex, None, false, false), Vec::new());
    let mut tail = Tail::new(path, &first, since)?;
    tail.begin(first, &mut adapter, &mut facts);
    assert_eq!(facts, [Fact::Version("0.150.0".into())]);
    assert!(tail.read(&mut adapter, &mut facts)?);
    assert_eq!(readings(&facts), 1);
    Ok(())
}

#[test]
fn kept_days_expire_and_changed_lines_are_refused() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let store = Store::new(folder.path().join("kept"));
    store.protect()?;
    store.protect()?;
    let records = measured(Provider::Claude, include_str!("claude.jsonl"))?.1;
    store.append("a", 7, &records, 100 * DAY)?;
    store.append("a", 30, &records, 101 * DAY)?;
    assert!(store.append("a", 0, &records, 0).is_err());
    assert_eq!(store.read()?.0.len(), records.len() * 2);
    let stored = store.stored()?;
    assert_eq!((stored.days, stored.oldest.as_deref()), (2, Some("1970-04-11")));

    let mut changed = serde_json::to_value(records.iter().find(|it| matches!(it.body, Body::Usage(_))).expect("a reading"))?;
    changed["body"]["record"]["input"]["reason"] = json!("reset");
    let file = fs::read_dir(folder.path().join("kept"))?.next().expect("a file")?.path();
    fs::OpenOptions::new().append(true).open(file)?.write_all(format!("{changed}\n{{\"half\":").as_bytes())?;
    assert_eq!(store.read()?.1, 2);

    store.prune(106 * DAY)?;
    assert_eq!(store.stored()?.days, 2);
    store.prune(107 * DAY)?;
    assert_eq!(store.stored()?.days, 1);
    store.delete()?;
    assert_eq!(store.stored()?.days, 0);
    Ok(())
}

#[test]
fn consent_names_providers_and_transcripts_and_closed_words() {
    let grant = |providers: &[Provider], transcripts, keep_days| Grant { providers: providers.to_vec(), transcripts, keep_days, ..Grant::default() };
    assert!(grant(&[], true, 0).check().is_err());
    assert!(grant(&[Provider::Codex], false, 0).check().is_err());
    assert!(grant(&[Provider::Codex], true, 8).check().is_err());
    assert!(grant(&[Provider::Codex], true, 30).check().is_ok());
    assert!(grant(&[Provider::Grok], false, 0).check().is_ok());

    let listed = HashSet::from(["house-model".to_owned()]);
    for (raw, known) in [
        ("GPT-6.2-sol", Some("gpt-6.2-sol")), ("claude-opus-5-6", Some("claude-opus-5-6")), ("house-model", Some("house-model")),
        ("gpt-5-for-acme", None), ("someone's model", None), ("", None),
    ] {
        assert_eq!(labels::model(raw, &listed).as_deref(), known, "{raw}");
    }
    assert_eq!(labels::effort("Very hard, for Sam"), None);
    assert_eq!(labels::version("2.1.320-beta"), Some((2, 1, 320)));
    assert_eq!(labels::version("2.1"), None);
}

/// A board of its own in a temporary folder, and a session file that grows as a provider's would.
#[test]
fn only_what_runs_on_the_board_after_the_start_is_measured() -> Result<()> {
    let _alone = crate::TEST_ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let folder = tempfile::tempdir()?;
    // A test run can itself be inside a task of a board.
    let before = ["ENTOMATICA_HOME", "ENTOMATICA_TASK"].map(|name| (name, std::env::var_os(name)));
    std::env::set_var("ENTOMATICA_HOME", folder.path().join("home"));
    std::env::remove_var("ENTOMATICA_TASK");
    let result = measure_a_board(&folder.path().canonicalize()?);
    for (name, value) in before {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
    result
}

fn measure_a_board(folder: &std::path::Path) -> Result<()> {
    let project = crate::util::path::plain_path(&folder.join("project"));
    fs::create_dir_all(&project)?;
    Board::init(&project, 4)?;
    let board = Board::open(&project)?;
    crate::home::trust(&board)?;
    let add = |id: u32, provider: &str, state: &str, session: &str| -> Result<PathBuf> {
        let path = crate::util::path::plain_path(&folder.join(format!("{session}.jsonl")));
        board.conn().execute(
            "INSERT INTO tasks(id,title,isolated,state,attempt,provider,model,created) VALUES (?1,'PRIVATE-TEXT',0,?2,?3,?4,'gpt-5',unixepoch())",
            (id, state, u32::from(state == "running"), provider),
        )?;
        board.set_fact(id, "transcript.path", &path.to_string_lossy())?;
        Ok(path)
    };
    // The fixture's year is far ahead, so its lines are all from after the start.
    let lines = include_str!("codex.jsonl");
    let old = lines.replace("2030-", "2020-").replace("response-", "old-response-");
    let other = add(1, "claude", "running", "not-chosen")?;
    fs::write(other, include_str!("claude.jsonl"))?;
    let earlier = add(2, "codex", "review", "earlier")?;
    fs::write(earlier, lines)?;
    let ongoing = add(3, "codex", "running", "ongoing")?;
    fs::write(&ongoing, &old)?;

    let reader = Board::open_preview(&project)?;
    let control = Control::of(&reader)?;
    let grant = Grant { providers: vec![Provider::Codex], transcripts: true, starts_counted: true, keep_days: 7, ..Grant::default() };
    control.store().protect()?;
    let owner = control.begin(&grant, 7)?;
    assert!(control.begin(&grant, 8).is_err());
    let mut collector = Collector::new(&reader, &control, grant, 7)?;
    collector.look()?;
    assert_eq!((collector.progress().tasks, collector.progress().readings), (1, 0));

    fs::write(add(4, "codex", "running", "new")?, lines)?;
    board.record(4, "checks", "passed")?;
    board.record(4, "grade", "pass")?;
    collector.look()?;
    assert_eq!((collector.progress().tasks, collector.progress().calls), (2, 2));

    // While paused, nothing that is written counts, then or later.
    collector.pause()?;
    fs::OpenOptions::new().append(true).open(&ongoing)?.write_all(old.replace("old-", "paused-").as_bytes())?;
    collector.baseline()?;
    collector.look()?;
    collector.flush()?;
    assert_eq!(collector.progress().calls, 2);
    let told = summary::of(&control.store().read()?.0);
    assert_eq!((&told["coverage"]["eligible_starts"]["value"], &told["coverage"]["observed_starts"]), (&json!(1), &json!(1)));
    assert_eq!((&told["coverage"]["pauses"], &told["coverage"]["cut_off"]), (&json!(1), &json!(1)));
    assert_eq!(told["outcomes"]["verdicts"], json!({ "pass": 1, "unreviewed": 1 }));
    assert_eq!(told["tasks"].as_array().map(Vec::len), Some(2));
    assert!(!serde_json::to_string(&control.store().read()?.0)?.contains("PRIVATE"));

    // A process that is gone without a word is seen as cut off.
    assert_eq!(control.heard(7)?, Some(Want::Run));
    assert_eq!(control.heard(8)?, None);
    control.report(7, Phase::Active, collector.progress())?;
    drop((collector, owner));
    assert_eq!(super::manage(&project, "status")?["state"], "interrupted");
    assert!(super::manage(&project, "pause").is_err());
    assert_eq!(super::export(&project)?["kind"], "entomatica-measurement");
    let mut frames = Vec::new();
    super::export_events(&project, &mut frames)?;
    assert!(frames.ends_with(b"\n"));
    assert_eq!(super::manage(&project, "stop")?["state"], "off");
    assert_eq!(super::manage(&project, "delete")?["stored"]["days"], 0);
    assert!(super::export(&project).is_err());
    Ok(())
}
