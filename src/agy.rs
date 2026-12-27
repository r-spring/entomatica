//! Antigravity transcript reader (read-only). Takes a store root, conversation id, and byte offset;
//! returns board events and the next offset.
//!
//! Layout (`brain/<id>/.system_generated/logs/transcript.jsonl` under `~/.gemini/antigravity-cli`
//! or `~/.gemini/antigravity`), step kinds, tool normalization, and WAIT status detection follow
//! `extractAgyTranscriptEvents`, `extractAgyText`, and `parseAgyToolCallInfo` in `src/agyStore.ts`
//! (`r-spring/entomatical` `development/entomatica` at `1a7e7f0`, GNU GPL v3). Changes: reads only
//! JSONL transcripts, supports word/numeric statuses, streams incrementally, settles replies on
//! next prompt or unchanged file state, and matches conversations by first prompt.
use crate::util::time::parse_iso8601_secs;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const CHUNK: u64 = 16 << 20;
const FIRST: u64 = 1 << 20;

fn gemini_dir(sub: &str) -> Option<PathBuf> { crate::home::user().ok().map(|h| h.join(".gemini").join(sub)) }
pub fn store() -> Option<PathBuf> { gemini_dir("antigravity-cli") }
pub fn panel_store() -> Option<PathBuf> { gemini_dir("antigravity") }

#[derive(Debug, Clone, PartialEq)]
pub enum Event { Prompt(String), Tool { name: String, input: Value }, Waiting(String), Error(String), Ended(String) }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen { length: u64, modified: Option<SystemTime> }

#[derive(Debug)]
pub struct Read { pub events: Vec<Event>, pub position: u64, pub seen: Seen }

pub fn transcript(root: &Path, conversation: &str) -> Option<PathBuf> {
    let ok = !conversation.is_empty() && conversation.len() <= 128
        && conversation.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then(|| root.join("brain").join(conversation).join(".system_generated").join("logs").join("transcript.jsonl"))
}

pub fn read(root: &Path, conversation: &str, position: u64, before: Option<Seen>) -> Option<Read> {
    read_settled(root, conversation, position, before, true, false)
}

pub fn read_settled(
    root: &Path, conversation: &str, position: u64, before: Option<Seen>, quiet_ready: bool, force_settle: bool,
) -> Option<Read> {
    let mut file = File::open(transcript(root, conversation)?).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() { return None; }
    let seen = Seen { length: meta.len(), modified: meta.modified().ok() };
    let position = if seen.length < position { 0 } else { position };
    file.seek(SeekFrom::Start(position)).ok()?;
    let mut bytes = Vec::new();
    file.take((seen.length - position).min(CHUNK)).read_to_end(&mut bytes).ok()?;
    let at_eof = position + bytes.len() as u64 == seen.length;
    let settled = at_eof && (force_settle || (quiet_ready && before == Some(seen)));
    let (mut events, mut used) = steps(&bytes, settled);
    if used == 0 && bytes.len() as u64 == CHUNK {
        // A line longer than a chunk is passed over. A reply held in front of one is told as ended,
        // so that the reader never waits at the same place for good.
        if bytes.contains(&b'\n') { (events, used) = steps(&bytes, true); } else { used = bytes.len(); }
    }
    Some(Read { events, position: position + used as u64, seen })
}

/// Whether a prompt the record holds is the one that was sent. The record cuts a long text in the
/// middle, where a line says how many bytes are gone. They were counted with the record's own line
/// ends, and a letter the cut went through is lost with them, so the count may be a little off.
fn same_prompt(recorded: &str, sent: &str) -> bool {
    if recorded == sent { return true; }
    let Some((head, (gone, tail))) = recorded.split_once("\n<truncated ")
        .and_then(|(head, rest)| Some((head, rest.split_once(" bytes>\n")?))) else { return false };
    let (head, tail) = (head.trim_end_matches('\u{fffd}'), tail.trim_start_matches('\u{fffd}'));
    let Some(middle) = sent.strip_prefix(head).and_then(|rest| rest.strip_suffix(tail)) else { return false };
    let near = |length: usize| gone.parse::<usize>().is_ok_and(|gone| gone.abs_diff(length) <= 8);
    near(middle.len()) || near(middle.len() + middle.matches('\n').count())
}

pub fn begun(root: &Path, prompt: &str, from: i64, to: i64) -> Vec<String> {
    let mut skip = HashMap::new();
    begun_cached(root, prompt, from, to, &mut skip)
}

pub fn begun_cached(
    root: &Path, prompt: &str, from: i64, to: i64, skip: &mut HashMap<String, (Option<SystemTime>, u64)>,
) -> Vec<String> {
    const MAX_SKIP_CACHE: usize = 4096;
    let Ok(entries) = fs::read_dir(root.join("brain")) else { return Vec::new() };
    let wanted = flat(prompt);
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let Some(path) = transcript(root, &id) else { continue };
        let Ok(meta) = fs::metadata(&path) else { continue };
        if !meta.is_file() { continue; }
        let stamp = (meta.modified().ok(), meta.len());
        if skip.get(&id) == Some(&stamp) { continue; }
        if stamp.0.and_then(seconds).is_some_and(|at| at < from) {
            if skip.len() < MAX_SKIP_CACHE { skip.insert(id, stamp); }
            continue;
        }
        let Some(step) = first_line(&path).and_then(|l| serde_json::from_slice::<Value>(&l).ok()) else { continue };
        if step.get("type").and_then(Value::as_str) != Some("USER_INPUT") {
            if skip.len() < MAX_SKIP_CACHE { skip.insert(id, stamp); }
            continue;
        }
        let raw = text(step.get("content"));
        if !same_prompt(&flat(&unwrap_user_request(&raw)), &wanted) && flat(&raw) != wanted {
            if skip.len() < MAX_SKIP_CACHE { skip.insert(id, stamp); }
            continue;
        }
        let at = step.get("created_at").and_then(Value::as_str).and_then(parse_iso8601_secs)
            .or_else(|| meta.created().ok().and_then(seconds));
        if at.is_some_and(|at| (from..=to).contains(&at)) {
            found.push(id);
        } else if skip.len() < MAX_SKIP_CACHE {
            skip.insert(id, stamp);
        }
    }
    found.sort();
    found
}

fn seconds(time: SystemTime) -> Option<i64> { i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok() }
fn flat(s: &str) -> String { s.trim().replace("\r\n", "\n") }

fn strip_tag_block(input: &str, tag: &str) -> String {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let (mut out, mut rest) = (String::with_capacity(input.len()), input);
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(&close) else { out.push_str(&rest[start..]); return out; };
        rest = &after[end + close.len()..];
    }
    out.push_str(rest);
    out
}

/// Strip Antigravity metadata blocks and unwrap `<USER_REQUEST>` only when it opens the text
/// (after leading whitespace), leaving mid-prose mentions intact.
fn unwrap_user_request(raw: &str) -> String {
    let cleaned = strip_tag_block(&strip_tag_block(raw, "ADDITIONAL_METADATA"), "USER_SETTINGS_CHANGE");
    if let Some(after) = cleaned.trim_start().strip_prefix("<USER_REQUEST>") {
        return after.rfind("</USER_REQUEST>").map_or_else(|| after.to_owned(), |end| after[..end].to_owned());
    }
    cleaned
}

fn first_line(path: &Path) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    BufReader::new(File::open(path).ok()?.take(FIRST)).read_until(b'\n', &mut line).ok()?;
    line.ends_with(b"\n").then_some(line)
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts.iter().filter_map(|p| match p {
            Value::String(s) => Some(s.as_str()),
            Value::Object(_) => p.get("text").or_else(|| p.get("content")).and_then(Value::as_str),
            _ => None,
        }).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

enum Kind { Prompt(String), Tools(Vec<Event>), Waiting(String), Reply(String), Error(String), Other }

fn kind(line: &[u8]) -> Kind {
    let Ok(step) = serde_json::from_slice::<Value>(line) else { return Kind::Other };
    let calls: Vec<_> = step.get("tool_calls").and_then(Value::as_array)
        .map(|list| list.iter().filter_map(call).collect()).unwrap_or_default();
    let waiting = match step.get("status") {
        Some(Value::Number(n)) => n.as_i64() == Some(9),
        Some(Value::String(w)) => crate::relay::contains_ascii_ci(w, "WAIT"),
        _ => false,
    };
    if waiting { return Kind::Waiting(calls.into_iter().next().map(|(n, _)| n).unwrap_or_default()); }
    if !calls.is_empty() { return Kind::Tools(calls.into_iter().map(|(name, input)| Event::Tool { name, input }).collect()); }
    match step.get("type").and_then(Value::as_str) {
        Some("USER_INPUT") => Kind::Prompt(unwrap_user_request(&text(step.get("content"))).trim().to_owned()),
        Some("PLANNER_RESPONSE") => Kind::Reply(text(step.get("content"))),
        Some("ERROR_MESSAGE") => {
            let said = text(step.get("error"));
            Kind::Error(if said.is_empty() { text(step.get("content")) } else { said })
        }
        _ => Kind::Other,
    }
}

fn call(item: &Value) -> Option<(String, Value)> {
    const FIELDS: [(&str, &[&str]); 5] = [
        ("file_path", &["file_path", "TargetFile", "AbsolutePath", "Path", "path"]),
        ("command", &["command", "CommandLine"]),
        ("pattern", &["pattern", "Pattern"]),
        ("query", &["query", "Query"]),
        ("url", &["url", "Url"]),
    ];
    let func = item.get("function");
    let name = ["name", "tool_name"].iter().find_map(|k| item.get(k)?.as_str())
        .or_else(|| func?.get("name")?.as_str())?.trim();
    if name.is_empty() { return None; }
    let given = ["input", "args", "arguments"].iter().find_map(|k| item.get(k)).or_else(|| func?.get("arguments"));
    let parsed = match given { Some(Value::String(raw)) => serde_json::from_str(raw).unwrap_or(Value::Null), Some(v) => v.clone(), None => Value::Null };
    let mut input = match parsed { Value::Object(m) => m, _ => Map::new() };
    // Each argument is JSON of its own, written out in a string. A long one is cut in the middle, where a line says so.
    for value in input.values_mut() {
        if let Some(plain) = value.as_str().and_then(|s| serde_json::from_str::<String>(&s.replace('\n', "\\n")).ok()) { *value = Value::String(plain); }
    }
    for (board, theirs) in FIELDS {
        if !input.contains_key(board) {
            if let Some(v) = theirs.iter().find_map(|k| input.get(*k)?.as_str()) { input.insert(board.to_owned(), json!(v)); }
        }
    }
    Some((name.to_owned(), Value::Object(input)))
}

fn steps(bytes: &[u8], settled: bool) -> (Vec<Event>, usize) {
    let (mut events, mut used, mut at, mut held) = (Vec::new(), 0, 0, None::<String>);
    while let Some(n) = bytes[at..].iter().position(|&b| b == b'\n') {
        let (start, end) = (at, at + n + 1);
        at = end;
        let line = kind(&bytes[start..end]);
        if let Some(reply) = held.take() {
            match line {
                Kind::Other => { held = Some(reply); continue; }
                Kind::Prompt(_) => events.push(Event::Ended(reply)),
                _ => {}
            }
            used = start;
        }
        match line {
            Kind::Reply(r) => { held = Some(r); continue; }
            Kind::Prompt(p) => events.push(Event::Prompt(p)),
            Kind::Tools(t) => events.extend(t),
            Kind::Waiting(w) => events.push(Event::Waiting(w)),
            Kind::Error(e) => events.push(Event::Error(e)),
            Kind::Other => {}
        }
        used = end;
    }
    if let Some(reply) = held.filter(|_| settled) { events.push(Event::Ended(reply)); used = at; }
    (events, used)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_step(root: &Path, id: &str, step: Value) {
        let path = transcript(root, id).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{step}\n")).unwrap();
    }

    #[test]
    fn a_prompt_is_read_without_the_tags_around_it() {
        let root = tempfile::tempdir().unwrap();
        let meta = "\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-21T18:48:41Z.\n</ADDITIONAL_METADATA>";
        for (content, prompt) in [
            (format!("<USER_REQUEST>\nBuild the shed.\n\nThen paint it.\n</USER_REQUEST>{meta}"), "Build the shed.\n\nThen paint it."),
            ("<USER_REQUEST>\nBuild the shed.\nAnd then".into(), "Build the shed.\nAnd then"),
            ("Explain <USER_REQUEST> to me".into(), "Explain <USER_REQUEST> to me"),
            ("Explain <USER_REQUEST>literal</USER_REQUEST> here".into(), "Explain <USER_REQUEST>literal</USER_REQUEST> here"),
            ("Build the shed.".into(), "Build the shed."),
        ] {
            write_step(root.path(), "conv", json!({ "type": "USER_INPUT", "status": "DONE", "content": content }));
            assert_eq!(read(root.path(), "conv", 0, None).unwrap().events, [Event::Prompt(prompt.into())]);
        }
    }

    // A real record writes each argument of a tool call out as JSON of its own.
    #[test]
    fn a_tool_is_told_by_what_it_was_given_without_the_quotes_around_it() {
        let root = tempfile::tempdir().unwrap();
        write_step(
            root.path(),
            "conv",
            json!({ "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": [
                { "name": "run_command", "args": { "CommandLine": "\"git status\"", "Cwd": "\"C:\\\\work\\\\site\"", "WaitMsBeforeAsync": "500" } },
                { "name": "run_command", "args": { "CommandLine": "\"echo \\\"hi\\\"\"" } },
                { "name": "view", "args": { "AbsolutePath": "\"C:\\\\work\\\\site\\\\a.md\"" } },
                { "name": "run_command", "args": { "CommandLine": "git log" } },
                { "name": "run_command", "args": { "CommandLine": "\"git status --short\n<truncated 900 bytes>\n -- src\"" } },
            ] }),
        );
        let said: Vec<String> = read(root.path(), "conv", 0, None)
            .unwrap()
            .events
            .into_iter()
            .map(|event| {
                let Event::Tool { name, input } = event else { panic!("{event:?}") };
                let event = json!({ "hook_event_name": "PostToolUse", "tool_name": name, "tool_input": input, "cwd": "C:/work/site" });
                crate::hooks::told("antigravity", &event).step.unwrap().text
            })
            .collect();
        assert_eq!(said, ["Checking git status", "Running echo \"hi\"", "Reading a.md", "Checking git log", "Checking git status --short"]);
    }

    // The record keeps the first and the last 2048 bytes of a long text, and between them a line
    // that says how many are gone. A quarter of real first prompts are that long.
    #[test]
    fn a_conversation_begun_with_a_long_prompt_is_found() {
        let root = tempfile::tempdir().unwrap();
        let at = parse_iso8601_secs("2026-12-21T18:50:00Z").unwrap();
        let long = |middle: &str| format!("Fix the shed.\n{}{middle}{}\nThen paint it.", "One more plank.\n".repeat(200), "And a nail.\n".repeat(200));
        let recorded = |prompt: &str| {
            let whole = format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-21T18:50:00Z.\n</ADDITIONAL_METADATA>");
            let (head, tail) = (&whole.as_bytes()[..2048], &whole.as_bytes()[whole.len() - 2048..]);
            format!("{}\n<truncated {} bytes>\n{}", String::from_utf8_lossy(head), whole.len() - 4096, String::from_utf8_lossy(tail))
        };
        for (id, kept) in [
            ("plain", recorded(&long("Mind the cat."))),
            // One whose lines end the Windows way, and one cut inside a letter.
            ("windows", recorded(&long("Mind the cat.").replace('\n', "\r\n"))),
            ("letters", recorded(&"é木".repeat(1500))),
        ] {
            write_step(root.path(), id, json!({ "type": "USER_INPUT", "created_at": "2026-12-21T18:50:00Z", "content": kept }));
        }
        let find = |prompt: &str| { let mut ids = begun(root.path(), prompt, at - 60, at + 60); ids.sort(); ids };
        assert_eq!(find(&long("Mind the cat.")), ["plain", "windows"]);
        assert_eq!(find(&"é木".repeat(1500)), ["letters"]);
        // What is gone was longer than this one has there, or the text around it is another.
        assert!(find(&long("Mind the cat, the dog and all of the hens.")).is_empty());
        assert!(find(&long("Mind the cat.").replace("shed", "gate")).is_empty());
        assert!(find("Fix the shed.").is_empty());
    }

    #[test]
    fn a_line_longer_than_a_chunk_after_a_reply_does_not_stop_the_reader() {
        let root = tempfile::tempdir().unwrap();
        let path = transcript(root.path(), "conv").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let long = "x".repeat(CHUNK as usize + 10);
        fs::write(&path, format!(
            "{}\n{}\n{}\n",
            json!({ "type": "PLANNER_RESPONSE", "content": "All done." }),
            json!({ "type": "SYSTEM_MESSAGE", "content": long }),
            json!({ "type": "USER_INPUT", "content": "Next." }),
        )).unwrap();
        let (mut at, mut events) = (0, Vec::new());
        for _ in 0..4 {
            let read = read(root.path(), "conv", at, None).unwrap();
            at = read.position;
            events.extend(read.events);
        }
        assert_eq!(events, [Event::Ended("All done.".into()), Event::Prompt("Next.".into())]);
        assert_eq!(at, fs::metadata(&path).unwrap().len());
    }

    #[test]
    fn begun_matches_wrapped_user_request_and_strips_metadata() {
        let root = tempfile::tempdir().unwrap();
        let wrapped = "<USER_REQUEST>\r\nPick up where the claude session left off.\r\nKeep parity clean.\r\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-21T18:48:41Z.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nEffort set to high.\n</USER_SETTINGS_CHANGE>";
        write_step(root.path(), "conv-wrapped", json!({ "step_index": 0, "source": "USER", "type": "USER_INPUT", "created_at": "2026-12-21T18:48:41Z", "content": wrapped }));
        let at = parse_iso8601_secs("2026-12-21T18:48:41Z").unwrap();
        assert_eq!(begun(root.path(), "Pick up where the claude session left off.\nKeep parity clean.", at - 60, at + 60), vec!["conv-wrapped"]);
        assert!(begun(root.path(), "Different prompt", at - 60, at + 60).is_empty());
    }

    #[test]
    fn begun_falls_back_to_unwrapped_user_input_and_preserves_inner_tags() {
        let root = tempfile::tempdir().unwrap();
        let at = parse_iso8601_secs("2026-12-21T18:50:00Z").unwrap();
        for (id, content, expected) in [
            ("conv-plain", "  Plain prompt\r\nLine two  ", "Plain prompt\nLine two"),
            ("conv-inner-tags", "<USER_REQUEST>\nExplain <USER_REQUEST>x</USER_REQUEST> tags\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n<USER_REQUEST>ignored</USER_REQUEST>\n</ADDITIONAL_METADATA>", "Explain <USER_REQUEST>x</USER_REQUEST> tags"),
            ("conv-literal-tags", "Explain <USER_REQUEST>literal</USER_REQUEST> here", "Explain <USER_REQUEST>literal</USER_REQUEST> here"),
        ] {
            write_step(root.path(), id, json!({ "step_index": 0, "type": "USER_INPUT", "created_at": "2026-12-21T18:50:00Z", "content": content }));
            assert_eq!(begun(root.path(), expected, at - 60, at + 60), vec![id]);
        }
    }

    #[test]
    fn begun_skips_system_message_first_swarm_transcripts() {
        let root = tempfile::tempdir().unwrap();
        let at = parse_iso8601_secs("2026-12-21T18:52:00Z").unwrap();
        write_step(root.path(), "conv-swarm", json!({
            "step_index": 0, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "status": "DONE",
            "created_at": "2026-12-21T18:52:00Z", "content": "<SYSTEM_MESSAGE>\n<USER_REQUEST>\nFix the bug\n</USER_REQUEST>\n</SYSTEM_MESSAGE>",
        }));
        assert!(begun(root.path(), "Fix the bug", at - 60, at + 60).is_empty());
    }
}
