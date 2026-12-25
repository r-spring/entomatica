//! Antigravity's own record of a conversation, read. A store root, a conversation and a position
//! go in; what the session did since then, in the board's terms, and the new position come out.
//! Nothing here knows of a board, and nothing here writes: the store is only ever read.
//!
//! Where a conversation's steps are kept (`brain/<id>/.system_generated/logs/transcript.jsonl`
//! under `~/.gemini/antigravity-cli`, or `~/.gemini/antigravity` for the panel's), which kinds of line are a prompt, a reply and an error, the
//! names a tool call's name and arguments are found under, and that a status that says WAIT is
//! the session waiting for the user, follow `extractAgyTranscriptEvents`, `extractAgyText` and
//! `parseAgyToolCallInfo` in `src/agyStore.ts` (r-spring/entomatical
//! `development/entomatica` at 1a7e7f0, GNU GPL version 3). Changed from there: only the
//! transcript is read, never a conversation's database or the store's summaries (opening a
//! database read-only leaves files beside it that were not there); a status is a word in the
//! records seen on a real computer, and a number is still taken; reading goes on from a position
//! and takes only lines that are complete; a reply ends a turn only when the next step is a new
//! prompt, or when the record has not changed between two reads; and the matching of a
//! conversation to a task by its first prompt and its time is new.
use serde_json::{json, Map, Value};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The most of a record read at one time.
const CHUNK: u64 = 16 << 20;
/// The longest first line looked at when a conversation is matched to a task.
const FIRST: u64 = 1 << 20;

/// Where Antigravity's command line, `agy`, keeps its conversations for the user this command
/// runs for. A session this command starts is one of these.
pub fn store() -> Option<PathBuf> {
    crate::home::user()
        .ok()
        .map(|home| home.join(".gemini").join("antigravity-cli"))
}

/// Where the hub that serves Antigravity's panel in an editor keeps its conversations, with the
/// same layout (`AGY_HUB_STORE` in `src/agyStore.ts`). A conversation an
/// editor window runs for a panel task is one of these.
pub fn panel_store() -> Option<PathBuf> {
    crate::home::user()
        .ok()
        .map(|home| home.join(".gemini").join("antigravity"))
}

/// What one step of a session's record says.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A prompt the session was given.
    Prompt(String),
    /// A tool the session used, and what it was given, under Antigravity's own names and under
    /// the names the board reads (`file_path`, `command`, `pattern`, `query`, `url`).
    Tool { name: String, input: Value },
    /// The session waits for the user before it goes on. The tool, when the step names one.
    Waiting(String),
    /// The session stopped on an error.
    Error(String),
    /// The session's turn ended, with this reply.
    Ended(String),
}

/// How the record was when it was read. Two reads that agree say nothing was written between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    length: u64,
    modified: Option<SystemTime>,
}

/// What a read found, and where the next read starts.
#[derive(Debug)]
pub struct Read {
    pub events: Vec<Event>,
    pub position: u64,
    pub seen: Seen,
}

/// The file a conversation's steps are kept in. None for a name no conversation has.
pub fn transcript(root: &Path, conversation: &str) -> Option<PathBuf> {
    let plain = !conversation.is_empty()
        && conversation.len() <= 128
        && conversation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| {
        root.join("brain")
            .join(conversation)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl")
    })
}

/// Read a conversation's record from `position`, a byte offset that a read returned before (0
/// for the start). `before` is how the record was at the read before this one: a reply that is
/// the record's last step ends a turn only when the record is as it was then. None when the
/// record cannot be read now: read again later.
pub fn read(root: &Path, conversation: &str, position: u64, before: Option<Seen>) -> Option<Read> {
    let path = transcript(root, conversation)?;
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let seen = Seen {
        length: meta.len(),
        modified: meta.modified().ok(),
    };
    // A record that has become shorter was written anew. What was read is not read again.
    if seen.length < position {
        return Some(Read {
            events: Vec::new(),
            position: seen.length,
            seen,
        });
    }
    file.seek(SeekFrom::Start(position)).ok()?;
    let mut bytes = Vec::new();
    file.take((seen.length - position).min(CHUNK))
        .read_to_end(&mut bytes)
        .ok()?;
    let whole = position + bytes.len() as u64 == seen.length;
    let (events, mut used) = steps(&bytes, whole && before == Some(seen));
    // A line longer than a whole read is passed over.
    if used == 0 && bytes.len() as u64 == CHUNK && !bytes.contains(&b'\n') {
        used = bytes.len();
    }
    Some(Read {
        events,
        position: position + used as u64,
        seen,
    })
}

/// The conversations in the store whose first step is this prompt, given between `from` and `to`
/// (seconds since 1970). Only a record changed since `from` is opened, and only its first line
/// is read. The time is the one the step carries, or else the file's own.
pub fn begun(root: &Path, prompt: &str, from: i64, to: i64) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root.join("brain")) else {
        return Vec::new();
    };
    let wanted = flat(prompt);
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(path) = transcript(root, &id) else {
            continue;
        };
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.modified().ok().and_then(seconds).is_some_and(|at| at < from) {
            continue;
        }
        let Some(first) = first_line(&path) else {
            continue;
        };
        let Ok(step) = serde_json::from_slice::<Value>(&first) else {
            continue;
        };
        // Only USER_INPUT starts a prompt-matched session; swarm/agent-spawned transcripts
        // start with SYSTEM_MESSAGE and are skipped cleanly without matching their payload.
        if step.get("type").and_then(Value::as_str) != Some("USER_INPUT") {
            continue;
        }
        let raw = text(step.get("content"));
        if flat(&unwrap_user_request(&raw)) != wanted && flat(&raw) != wanted {
            continue;
        }
        let at = step
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(crate::usage::seconds)
            .and_then(|at| i64::try_from(at).ok())
            .or_else(|| meta.created().ok().and_then(seconds));
        if at.is_some_and(|at| (from..=to).contains(&at)) {
            found.push(id);
        }
    }
    found.sort();
    found
}

fn seconds(time: SystemTime) -> Option<i64> {
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

// Remove Antigravity's appended wrapper blocks before matching a prompt.
fn strip_tag_block(input: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open.len()..];
        let Some(end) = after_open.find(&close) else {
            // Unclosed tag: preserve the remainder rather than dropping prompt text.
            out.push_str(&rest[start..]);
            return out;
        };
        rest = &after_open[end + close.len()..];
    }
    out.push_str(rest);
    out
}

// Extract the user prompt from Antigravity's `<USER_REQUEST>` wrapper, stripping
// `<ADDITIONAL_METADATA>` and `<USER_SETTINGS_CHANGE>` blocks. Unwrapped text is kept as-is.
fn unwrap_user_request(raw: &str) -> String {
    let cleaned = strip_tag_block(raw, "ADDITIONAL_METADATA");
    let cleaned = strip_tag_block(&cleaned, "USER_SETTINGS_CHANGE");
    if let Some(start) = cleaned.find("<USER_REQUEST>") {
        let after_open = &cleaned[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after_open.rfind("</USER_REQUEST>") {
            return after_open[..end].to_owned();
        }
    }
    // A long prompt is cut in the record, and its closing tag with it.
    match cleaned.strip_prefix("<USER_REQUEST>") {
        Some(cut) => cut.to_owned(),
        None => cleaned,
    }
}

// A prompt as it is compared: without the space around it, and with one kind of line end.
fn flat(text: &str) -> String {
    text.trim().replace("\r\n", "\n")
}

// The first line of a file, when it is complete and not too long.
fn first_line(path: &Path) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    BufReader::new(File::open(path).ok()?.take(FIRST))
        .read_until(b'\n', &mut line)
        .ok()?;
    line.ends_with(b"\n").then_some(line)
}

// What a step's text is: a string, or a list of strings and parts that carry text. Pictures
// are left out.
fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.as_str()),
                Value::Object(_) => part
                    .get("text")
                    .or_else(|| part.get("content"))
                    .and_then(Value::as_str),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

// One line of the record, as the board takes it.
enum Kind {
    Prompt(String),
    Tools(Vec<Event>),
    Waiting(String),
    Reply(String),
    Error(String),
    // A line that says nothing the board shows, or that is not a step at all.
    Other,
}

fn kind(line: &[u8]) -> Kind {
    let Ok(step) = serde_json::from_slice::<Value>(line) else {
        return Kind::Other;
    };
    let calls: Vec<(String, Value)> = step
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(call).collect())
        .unwrap_or_default();
    let waiting = match step.get("status") {
        Some(Value::Number(n)) => n.as_i64() == Some(9),
        Some(Value::String(word)) => word.to_ascii_uppercase().contains("WAIT"),
        _ => false,
    };
    if waiting {
        return Kind::Waiting(calls.into_iter().next().map(|(name, _)| name).unwrap_or_default());
    }
    if !calls.is_empty() {
        let tools = calls
            .into_iter()
            .map(|(name, input)| Event::Tool { name, input })
            .collect();
        return Kind::Tools(tools);
    }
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

// A tool call's name, and what it was given with the names the board reads added.
fn call(item: &Value) -> Option<(String, Value)> {
    let function = item.get("function");
    let name = ["name", "tool_name"]
        .iter()
        .find_map(|key| item.get(key)?.as_str())
        .or_else(|| function?.get("name")?.as_str())?
        .trim()
        .to_owned();
    if name.is_empty() {
        return None;
    }
    let given = ["input", "args", "arguments"]
        .iter()
        .find_map(|key| item.get(key))
        .or_else(|| function?.get("arguments"));
    // Arguments may come as JSON written out in a string.
    let given = match given {
        Some(Value::String(written)) => serde_json::from_str(written).unwrap_or(Value::Null),
        Some(value) => value.clone(),
        None => Value::Null,
    };
    let mut input = match given {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let names: [(&str, &[&str]); 5] = [
        ("file_path", &["file_path", "TargetFile", "AbsolutePath", "Path", "path"]),
        ("command", &["command", "CommandLine"]),
        ("pattern", &["pattern", "Pattern"]),
        ("query", &["query", "Query"]),
        ("url", &["url", "Url"]),
    ];
    for (board, theirs) in names {
        if input.contains_key(board) {
            continue;
        }
        if let Some(found) = theirs.iter().find_map(|key| input.get(*key)?.as_str()) {
            let found = json!(found);
            input.insert(board.to_owned(), found);
        }
    }
    Some((name, Value::Object(input)))
}

// The events of the complete lines of `bytes`, and how many bytes they took. A reply is held
// back, and not taken, until what follows says whether it ended the turn: a new prompt says it
// did, any other step that it was said within the turn. When nothing follows it, `settled` says
// the record was not written between this read and the one before, and the reply ended the turn.
fn steps(bytes: &[u8], settled: bool) -> (Vec<Event>, usize) {
    let mut events = Vec::new();
    let (mut used, mut at) = (0, 0);
    let mut held: Option<String> = None;
    while let Some(n) = bytes[at..].iter().position(|b| *b == b'\n') {
        let (start, end) = (at, at + n + 1);
        at = end;
        let line = kind(&bytes[start..end]);
        if let Some(reply) = held.take() {
            match line {
                Kind::Other => {
                    held = Some(reply);
                    continue;
                }
                Kind::Prompt(_) => events.push(Event::Ended(reply)),
                // The session went on: the reply was said within the turn.
                _ => {}
            }
            used = start;
        }
        match line {
            Kind::Reply(reply) => {
                held = Some(reply);
                continue;
            }
            Kind::Prompt(prompt) => events.push(Event::Prompt(prompt)),
            Kind::Tools(tools) => events.extend(tools),
            Kind::Waiting(tool) => events.push(Event::Waiting(tool)),
            Kind::Error(error) => events.push(Event::Error(error)),
            Kind::Other => {}
        }
        used = end;
    }
    if let Some(reply) = held {
        if settled {
            events.push(Event::Ended(reply));
            used = at;
        }
    }
    (events, used)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn temp_root(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "entomatica-agy-test-{}-{}-{nanos}",
            std::process::id(),
            name
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_transcript(root: &Path, id: &str, first_step: Value) {
        let path = transcript(root, id).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut line = serde_json::to_string(&first_step).unwrap();
        line.push('\n');
        fs::write(path, line).unwrap();
    }

    // Every prompt in a real record has the program's own tags around it. The board shows its
    // first line on the card, so it is told as the user wrote it.
    #[test]
    fn a_prompt_is_read_without_the_tags_around_it() {
        let root = temp_root("prompt");
        let after = "\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-21T18:48:41Z.\n</ADDITIONAL_METADATA>";
        for (content, prompt) in [
            (format!("<USER_REQUEST>\nBuild the shed.\n\nThen paint it.\n</USER_REQUEST>{after}"), "Build the shed.\n\nThen paint it."),
            // A long prompt is cut in the record, and its closing tag with it.
            ("<USER_REQUEST>\nBuild the shed.\nAnd then".to_owned(), "Build the shed.\nAnd then"),
            ("Explain <USER_REQUEST> to me".to_owned(), "Explain <USER_REQUEST> to me"),
            ("Build the shed.".to_owned(), "Build the shed."),
        ] {
            write_transcript(&root, "conv", json!({ "type": "USER_INPUT", "status": "DONE", "content": content }));
            assert_eq!(read(&root, "conv", 0, None).unwrap().events, [Event::Prompt(prompt.to_owned())]);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn begun_matches_wrapped_user_request_and_strips_metadata() {
        let root = temp_root("wrapped");
        let wrapped = "<USER_REQUEST>\r\nPick up where the claude session left off.\r\nKeep parity clean.\r\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-21T18:48:41Z.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nEffort set to high.\n</USER_SETTINGS_CHANGE>";
        write_transcript(
            &root,
            "conv-wrapped",
            json!({
                "step_index": 0,
                "source": "USER",
                "type": "USER_INPUT",
                "created_at": "2026-12-21T18:48:41Z",
                "content": wrapped,
            }),
        );
        let at = crate::usage::seconds("2026-12-21T18:48:41Z").unwrap() as i64;
        let prompt = "Pick up where the claude session left off.\nKeep parity clean.";
        assert_eq!(begun(&root, prompt, at - 60, at + 60), vec!["conv-wrapped"]);
        assert!(begun(&root, "Different prompt", at - 60, at + 60).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn begun_falls_back_to_unwrapped_user_input_and_preserves_inner_tags() {
        let root = temp_root("unwrapped");
        let at = crate::usage::seconds("2026-12-21T18:50:00Z").unwrap() as i64;
        write_transcript(
            &root,
            "conv-plain",
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-12-21T18:50:00Z",
                "content": "  Plain prompt\r\nLine two  ",
            }),
        );
        write_transcript(
            &root,
            "conv-inner-tags",
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-12-21T18:50:00Z",
                "content": "<USER_REQUEST>\nExplain <USER_REQUEST>x</USER_REQUEST> tags\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n<USER_REQUEST>ignored</USER_REQUEST>\n</ADDITIONAL_METADATA>",
            }),
        );
        write_transcript(
            &root,
            "conv-literal-tags",
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-12-21T18:50:00Z",
                "content": "Explain <USER_REQUEST>literal</USER_REQUEST> here",
            }),
        );
        assert_eq!(begun(&root, "Plain prompt\nLine two", at - 60, at + 60), vec!["conv-plain"]);
        assert_eq!(
            begun(&root, "Explain <USER_REQUEST>x</USER_REQUEST> tags", at - 60, at + 60),
            vec!["conv-inner-tags"]
        );
        assert_eq!(
            begun(&root, "Explain <USER_REQUEST>literal</USER_REQUEST> here", at - 60, at + 60),
            vec!["conv-literal-tags"]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn begun_skips_system_message_first_swarm_transcripts() {
        let root = temp_root("system-first");
        let at = crate::usage::seconds("2026-12-21T18:52:00Z").unwrap() as i64;
        write_transcript(
            &root,
            "conv-swarm",
            json!({
                "step_index": 0,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "created_at": "2026-12-21T18:52:00Z",
                "content": "<SYSTEM_MESSAGE>\n<USER_REQUEST>\nFix the bug\n</USER_REQUEST>\n</SYSTEM_MESSAGE>",
            }),
        );
        assert!(begun(&root, "Fix the bug", at - 60, at + 60).is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}
