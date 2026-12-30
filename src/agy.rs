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
const LOG_SCAN: u64 = 256 << 10;
const TAIL_SCAN: u64 = 256 << 10;
const MAX_SKIP_CACHE: usize = 4096;

pub fn strip_mode_prefix(prompt: &str) -> &str {
    let mut rest = prompt.trim_start();
    while rest.starts_with('/') {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let cmd = &rest[..end];
        if !cmd.eq_ignore_ascii_case("/goal") && !cmd.eq_ignore_ascii_case("/swarm") { break; }
        rest = rest[end..].trim_start();
    }
    rest
}

fn valid_conversation_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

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
    valid_conversation_id(conversation).then(|| root.join("brain").join(conversation).join(".system_generated").join("logs").join("transcript.jsonl"))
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

/// Fallback when Antigravity's middle truncation (`\n<truncated N bytes>\n`) swallowed
/// `</USER_REQUEST>` because trailing metadata/settings exceeded the 2048-byte tail window.
fn same_truncated_unclosed_user_request(raw: &str, sent: &str) -> bool {
    let trimmed = raw.trim_start();
    if !trimmed.starts_with("<USER_REQUEST>") || raw.contains("</USER_REQUEST>") {
        return false;
    }
    let normalized = trimmed["<USER_REQUEST>".len()..].replace("\r\n", "\n");
    let body = normalized.trim_start();
    let Some((head, rest)) = body.split_once("\n<truncated ") else { return false };
    let Some((gone, _tail)) = rest.split_once(" bytes>\n") else { return false };
    let head = head.trim_end_matches(['\u{fffd}', '\r']);
    if head.len() < 1024 { return false; }
    let Some(remaining) = sent
        .strip_prefix(head)
        .or_else(|| head.strip_suffix('\n').and_then(|h| sent.strip_prefix(h)))
    else {
        return false;
    };
    gone.parse::<usize>().is_ok_and(|g| g.saturating_add(8) >= remaining.len())
}

#[cfg(test)]
pub fn begun(root: &Path, prompt: &str, from: i64, to: i64) -> Vec<String> {
    let mut skip = HashMap::new();
    begun_cached(root, prompt, from, to, &mut skip)
}

pub fn begun_cached(
    root: &Path, prompt: &str, from: i64, to: i64, skip: &mut HashMap<String, (Option<SystemTime>, u64)>,
) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root.join("brain")) else { return Vec::new() };
    let wanted = flat(prompt);
    let wanted_plain = flat(strip_mode_prefix(prompt));
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let Some(path) = transcript(root, &id) else { continue };
        let Ok(meta) = fs::metadata(&path) else { continue };
        if !meta.is_file() { continue; }
        let stamp = (meta.modified().ok(), meta.len());
        if skip.get(&id) == Some(&stamp) { continue; }
        let mut miss = |id, st| if skip.len() < MAX_SKIP_CACHE { skip.insert(id, st); };
        if stamp.0.and_then(seconds).is_some_and(|at| at < from) { miss(id, stamp); continue; }
        let Some(step) = first_line(&path).and_then(|l| serde_json::from_slice::<Value>(&l).ok()) else { continue };
        if step.get("type").and_then(Value::as_str) != Some("USER_INPUT") { miss(id, stamp); continue; }
        let raw = text(step.get("content"));
        let unwrapped = flat(&unwrap_user_request(&raw));
        let raw_flat = flat(&raw);
        let matched = same_prompt(&unwrapped, &wanted)
            || same_truncated_unclosed_user_request(&raw, &wanted)
            || raw_flat == wanted
            || (wanted_plain != wanted
                && (same_prompt(&unwrapped, &wanted_plain)
                    || same_truncated_unclosed_user_request(&raw, &wanted_plain)
                    || raw_flat == wanted_plain));
        if !matched { miss(id, stamp); continue; }
        let at = step.get("created_at").and_then(Value::as_str).and_then(parse_iso8601_secs)
            .or_else(|| meta.created().ok().and_then(seconds))
            .or_else(|| meta.modified().ok().and_then(seconds));
        if at.is_some_and(|at| (from..=to).contains(&at)) { found.push(id); } else { miss(id, stamp); }
    }
    found.sort();
    found
}

fn matches_summary_preview(preview: &str, wanted: &str) -> bool {
    if wanted.is_empty() { return false; }
    let unwrapped = flat(&unwrap_user_request(preview));
    let raw = flat(preview);
    let prefix_ok = |cand: &str| cand.chars().count() >= 100 && wanted.starts_with(cand);
    same_prompt(&unwrapped, wanted) || raw == wanted || prefix_ok(&unwrapped) || prefix_ok(&raw)
}

/// Fallback conversation matcher using `conversation_summaries.db` (read-only immutable WAL copy).
/// Catches retried sessions whose `transcript.jsonl` no longer starts at step 0 with the initial
/// prompt, while `conversation_summaries.preview` still preserves it.
pub fn begun_from_summaries(root: &Path, prompt: &str, folder: &Path, from: i64, to: i64) -> Vec<String> {
    let wanted = flat(prompt);
    if wanted.is_empty() { return Vec::new(); }
    let wanted_plain = flat(strip_mode_prefix(prompt));
    let mut found = Vec::new();
    for row in crate::discover::agy_summary_prompts_for(root) {
        if !valid_conversation_id(&row.id) || row.preview.trim().is_empty() { continue; }
        if !folder.as_os_str().is_empty() && !row.workspaces.is_empty()
            && !row.workspaces.iter().any(|w| crate::discover::same_norm_path(w, folder))
        {
            continue;
        }
        let prompt_ok = matches_summary_preview(&row.preview, &wanted)
            || (wanted_plain != wanted && matches_summary_preview(&row.preview, &wanted_plain));
        if !prompt_ok { continue; }
        let at = row.last_user_input.or(row.last_modified).or_else(|| {
            fs::metadata(root.join("brain").join(&row.id)).ok()
                .and_then(|m| m.created().ok().or_else(|| m.modified().ok()))
                .and_then(seconds)
        });
        let in_window = at.is_some_and(|t| (from..=to).contains(&t))
            || row.last_modified.is_some_and(|t| (from..=to).contains(&t));
        if in_window { found.push(row.id); }
    }
    found.sort();
    found.dedup();
    found
}

fn log_pid_and_conversation(text: &str) -> (Option<u32>, Option<String>) {
    const PID_PREFIX: &str = "Starting language server process with pid ";
    const CONV_PREFIXES: [&str; 3] = [
        "Created conversation ",
        "Starting conversation update stream for ",
        "Streaming conversation ",
    ];
    let (mut pid, mut conv) = (None, None);
    for line in text.lines() {
        if pid.is_none() {
            if let Some(rest) = line.split_once(PID_PREFIX).map(|(_, r)| r.trim_start()) {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Some(n) = digits.parse::<u32>().ok().filter(|&n| n > 0) { pid = Some(n); }
            }
        }
        if conv.is_none() {
            for prefix in CONV_PREFIXES {
                if let Some(rest) = line.split_once(prefix).map(|(_, r)| r.trim_start()) {
                    let token = rest.split_whitespace().next().unwrap_or("");
                    if valid_conversation_id(token) && token.len() >= 8 {
                        conv = Some(token.to_owned());
                        break;
                    }
                }
            }
        }
        if pid.is_some() && conv.is_some() { break; }
    }
    (pid, conv)
}

fn read_log_head(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() { return None; }
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(LOG_SCAN).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads an explicit `agy --log-file` and extracts the first conversation ID it created or streamed.
pub fn conversation_from_log_file(path: &Path) -> Option<String> {
    let text = read_log_head(path)?;
    log_pid_and_conversation(&text).1
}

#[cfg(any(target_os = "linux", test))]
fn read_fd_target(path: &Path, fallback: bool) -> Option<PathBuf> {
    if let Ok(target) = fs::read_link(path) {
        return Some(target);
    }
    if fallback {
        let raw = fs::read_to_string(path).ok()?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn conversation_for_pid_in_proc(proc_dir: &Path, root: &Path, pid: u32) -> Option<String> {
    if pid == 0 { return None; }
    let fallback = proc_dir != Path::new("/proc");
    let entries = fs::read_dir(proc_dir.join(pid.to_string()).join("fd")).ok()?;
    let (mut presence_conv, mut log_path) = (None::<String>, None::<PathBuf>);
    for entry in entries.flatten() {
        let Some(target) = read_fd_target(&entry.path(), fallback) else { continue };
        let Some(file_name) = target.file_name().and_then(|n| n.to_str()) else { continue };
        let Some(parent) = target.parent() else { continue };
        let Some(parent_name) = parent.file_name().and_then(|n| n.to_str()) else { continue };
        let Some(store) = parent.parent() else { continue };
        if !crate::discover::same_norm_path(store, root) { continue; }
        match parent_name {
            "conversations" => {
                if let Some(id) = file_name.strip_suffix(".db").filter(|s| valid_conversation_id(s)) {
                    return Some(id.to_owned());
                }
            }
            "presence" if presence_conv.is_none() => {
                if let Some(id) = file_name.strip_suffix(".lock").filter(|s| valid_conversation_id(s)) {
                    presence_conv = Some(id.to_owned());
                }
            }
            "log" if log_path.is_none() && file_name.starts_with("cli-") && file_name.ends_with(".log") => {
                log_path = Some(target);
            }
            _ => {}
        }
    }
    presence_conv.or_else(|| log_path.as_deref().and_then(conversation_from_log_file))
}

#[cfg(target_os = "linux")]
fn conversation_for_pid_proc(root: &Path, pid: u32) -> Option<String> {
    conversation_for_pid_in_proc(Path::new("/proc"), root, pid)
}

/// Returns true if `pid` currently holds `<root>/conversations/<conv>.db` open.
pub fn pid_has_open_conv_db(root: &Path, pid: u32, conv: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        if pid == 0 || !valid_conversation_id(conv) { return false; }
        let want = format!("{conv}.db");
        let Ok(entries) = fs::read_dir(Path::new("/proc").join(pid.to_string()).join("fd")) else { return false };
        for entry in entries.flatten() {
            let Ok(target) = fs::read_link(entry.path()) else { continue };
            let Some(file_name) = target.file_name().and_then(|n| n.to_str()) else { continue };
            if file_name != want { continue; }
            let Some(parent) = target.parent() else { continue };
            if parent.file_name().and_then(|n| n.to_str()) != Some("conversations") { continue; }
            if parent.parent().is_some_and(|store| crate::discover::same_norm_path(store, root)) {
                return true;
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, pid, conv);
        false
    }
}

/// Reads at most the last 256 KiB of `transcript.jsonl` and returns the latest terminal/waiting
/// event (`Ended`, `Error`, or `Waiting`) together with the file length.
pub fn last_settled_event(root: &Path, conversation: &str) -> Option<(Option<Event>, u64)> {
    let mut file = File::open(transcript(root, conversation)?).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() { return None; }
    let len = meta.len();
    let start = len.saturating_sub(TAIL_SCAN);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_SCAN).read_to_end(&mut bytes).ok()?;
    let slice = if start > 0 {
        let Some(nl) = bytes.iter().position(|&b| b == b'\n') else { return Some((None, len)) };
        &bytes[nl + 1..]
    } else {
        &bytes[..]
    };
    let (events, _) = steps(slice, true);
    let last = events.into_iter().rev().find(|e| matches!(e, Event::Ended(_) | Event::Error(_) | Event::Waiting(_)));
    Some((last, len))
}

/// Finds the Antigravity conversation ID created/streamed by a specific `agy` CLI process PID
/// from `/proc/<pid>/fd` (on Linux) or `<root>/log/cli-*.log`. Caches log files known to belong
/// to other PIDs so they are not re-opened on subsequent polls.
pub fn conversation_for_pid(
    root: &Path, pid: u32, from: i64, wrong_pid_cache: &mut HashMap<String, Option<u32>>,
) -> Option<String> {
    if pid == 0 { return None; }
    #[cfg(target_os = "linux")]
    if let Some(conv) = conversation_for_pid_proc(root, pid) {
        return Some(conv);
    }
    let Ok(entries) = fs::read_dir(root.join("log")) else { return None };
    let mut files: Vec<(Option<SystemTime>, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !name.starts_with("cli-") || !name.ends_with(".log") { continue; }
        if matches!(wrong_pid_cache.get(&name), Some(Some(other)) if *other != pid) { continue; }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.is_file() { continue; }
        let mtime = meta.modified().ok();
        if mtime.and_then(seconds).is_some_and(|at| at < from) {
            if wrong_pid_cache.len() < MAX_SKIP_CACHE { wrong_pid_cache.insert(name, Some(0)); }
            continue;
        }
        files.push((mtime, name, path));
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, name, path) in files {
        let Some(text) = read_log_head(&path) else { continue };
        let (found_pid, conv) = log_pid_and_conversation(&text);
        match found_pid {
            Some(p) if p == pid => return conv,
            Some(other) if wrong_pid_cache.len() < MAX_SKIP_CACHE => { wrong_pid_cache.insert(name, Some(other)); }
            _ => {}
        }
    }
    None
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

    #[test]
    fn begun_from_summaries_matches_retried_session_truncated_preview_and_workspace() {
        let root = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let other_ws = tempfile::tempdir().unwrap();
        let uri_of = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.starts_with('/') { format!("file://{s}") } else { format!("file:///{s}") }
        };
        let db_path = root.path().join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT,
                status TEXT,
                not_fully_idle INTEGER,
                workspace_uris TEXT,
                killed INTEGER,
                has_waiting_steps INTEGER,
                parent_conversation_id TEXT,
                spawner_conversation_id TEXT,
                last_modified_time TEXT,
                last_user_input_time TEXT
            );",
        ).unwrap();
        let long_prompt = format!("Fix button layout across every board view {}", "details ".repeat(80));
        let truncated_preview: String = long_prompt.chars().take(400).collect();
        let ws_json = serde_json::to_string(&[uri_of(ws.path())]).unwrap();
        let other_json = serde_json::to_string(&[uri_of(other_ws.path())]).unwrap();
        for (id, preview, uris, mod_t, in_t) in [
            ("conv-retried-1111", "Fix button layout", ws_json.as_str(), "2026-01-02 10:05:00+00:00", "2026-01-02 10:01:00+00:00"),
            ("conv-wrong-ws-2222", "Fix button layout", other_json.as_str(), "2026-01-02 10:05:00+00:00", "2026-01-02 10:01:00+00:00"),
            ("conv-stale-3333", "Fix button layout", ws_json.as_str(), "2026-01-01 01:00:00+00:00", "2026-01-01 01:00:00+00:00"),
            ("conv-long-4444", truncated_preview.as_str(), ws_json.as_str(), "2026-01-02 10:02:00+00:00", "2026-01-02 10:01:30+00:00"),
        ] {
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, '', ?2, 'CASCADE_RUN_STATUS_RUNNING', 1, ?3, 0, 0, '', '', ?4, ?5)",
                rusqlite::params![id, preview, uris, mod_t, in_t],
            ).unwrap();
        }
        drop(conn);
        // Transcript on disk starts at step 2 with "retry" — line-1 matching misses it,
        // while conversation_summaries.db still matches by preview + workspace + time.
        write_step(root.path(), "conv-retried-1111", json!({
            "step_index": 2, "type": "USER_INPUT", "created_at": "2026-01-02T10:01:00Z", "content": "<USER_REQUEST>\nretry\n</USER_REQUEST>",
        }));
        let from = parse_iso8601_secs("2026-01-02T10:00:00Z").unwrap();
        let to = parse_iso8601_secs("2026-01-02T10:06:00Z").unwrap();
        assert!(begun(root.path(), "Fix button layout", from, to).is_empty());
        assert_eq!(begun_from_summaries(root.path(), "Fix button layout", ws.path(), from, to), vec!["conv-retried-1111"]);
        assert_eq!(begun_from_summaries(root.path(), "/goal Fix button layout", ws.path(), from, to), vec!["conv-retried-1111"]);
        assert_eq!(begun_from_summaries(root.path(), &long_prompt, ws.path(), from, to), vec!["conv-long-4444"]);
    }

    #[test]
    fn conversation_for_pid_and_explicit_log_file_match_exact_process() {
        let root = tempfile::tempdir().unwrap();
        let log_dir = root.path().join("log");
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(
            log_dir.join("cli-20260101_100000.log"),
            "I0101 10:00:00.000 10 server.go:100] Starting language server process with pid 1111\n\
             I0101 10:00:01.000 10 server.go:200] Created conversation aaaaaaaa-1111-4000-8000-000000000001 (backend=UNSPECIFIED)\n",
        ).unwrap();
        fs::write(
            log_dir.join("cli-20260101_100001.log"),
            "I0101 10:00:02.000 10 server.go:100] Starting language server process with pid 2222\n\
             I0101 10:00:03.000 10 server.go:200] Created conversation bbbbbbbb-2222-4000-8000-000000000002 (backend=UNSPECIFIED)\n\
             I0101 10:00:04.000 10 server.go:200] Created conversation cccccccc-3333-4000-8000-000000000003 (backend=UNSPECIFIED)\n",
        ).unwrap();
        let stream_log = log_dir.join("cli-20260101_100002.log");
        fs::write(
            &stream_log,
            "I0101 10:00:05.000 10 server.go:100] Starting language server process with pid 3333\n\
             I0101 10:00:06.000 10 server.go:210] Starting conversation update stream for dddddddd-4444-4000-8000-000000000004\n",
        ).unwrap();

        let mut cache = HashMap::new();
        assert_eq!(
            conversation_for_pid(root.path(), 2222, 0, &mut cache).as_deref(),
            Some("bbbbbbbb-2222-4000-8000-000000000002"),
        );
        assert_eq!(
            conversation_for_pid(root.path(), 3333, 0, &mut HashMap::new()).as_deref(),
            Some("dddddddd-4444-4000-8000-000000000004"),
        );
        assert_eq!(conversation_for_pid(root.path(), 99999, 0, &mut cache), None);
        assert_eq!(cache.get("cli-20260101_100000.log"), Some(&Some(1111)));
        assert_eq!(conversation_from_log_file(&stream_log).as_deref(), Some("dddddddd-4444-4000-8000-000000000004"));
    }

    #[test]
    fn begun_matches_truncated_user_request_when_closing_tag_is_swallowed() {
        let root = tempfile::tempdir().unwrap();
        let at = parse_iso8601_secs("2026-12-21T18:50:00Z").unwrap();
        let meta_tail = format!(
            "\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n{}\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\n{}\n</USER_SETTINGS_CHANGE>",
            "Skill note line.\n".repeat(120),
            "Setting entry line.\n".repeat(120),
        );
        let truncate = |prompt: &str| {
            let whole = format!("<USER_REQUEST>\n{prompt}{meta_tail}");
            let (head, tail) = (&whole.as_bytes()[..2048], &whole.as_bytes()[whole.len() - 2048..]);
            format!("{}\n<truncated {} bytes>\n{}", String::from_utf8_lossy(head), whole.len() - 4096, String::from_utf8_lossy(tail))
        };
        let long = format!("Start task.\n{}End task.", "One line of detail.\n".repeat(130));
        let utf8_long = "é木".repeat(600);
        // "<USER_REQUEST>\n" (15 bytes) + 2032 bytes + "\n" (1 byte) == 2048 bytes.
        let boundary = "a".repeat(2032);
        let short_unclosed = format!(
            "<USER_REQUEST>\n{}\n<truncated 500 bytes>\n</USER_SETTINGS_CHANGE>",
            "short ".repeat(50),
        );
        for (id, kept) in [
            ("plain-unclosed", truncate(&long)),
            ("crlf-unclosed", truncate(&long.replace('\n', "\r\n"))),
            ("utf8-unclosed", truncate(&utf8_long)),
            ("boundary-unclosed", truncate(&boundary)),
            ("short-unclosed", short_unclosed),
        ] {
            write_step(root.path(), id, json!({ "type": "USER_INPUT", "created_at": "2026-12-21T18:50:00Z", "content": kept }));
        }
        let find = |prompt: &str| begun(root.path(), prompt, at - 60, at + 60);
        assert_eq!(find(&long), ["crlf-unclosed", "plain-unclosed"]);
        assert_eq!(find(&format!("/swarm {long}")), ["crlf-unclosed", "plain-unclosed"]);
        assert_eq!(find(&utf8_long), ["utf8-unclosed"]);
        assert_eq!(find(&boundary), ["boundary-unclosed"]);
        // Wrong prefix must not match.
        assert!(find(&long.replace("Start task.", "Other task.")).is_empty());
        // Remaining text far longer than the truncated byte count must not match.
        assert!(find(&format!("{long}{}", "Extra line.\n".repeat(500))).is_empty());
        // Short (< 1024 bytes) unclosed truncated prefix must not match.
        assert!(find(&format!("{}tail", "short ".repeat(50))).is_empty());
    }

    #[test]
    fn conversation_for_pid_in_proc_handles_db_presence_log_and_root_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("antigravity-cli");
        let other = tmp.path().join("other-store");
        let proc_dir = tmp.path().join("proc");
        let log_dir = root.join("log");
        fs::create_dir_all(&log_dir).unwrap();
        let log_file = log_dir.join("cli-20260101_100003.log");
        fs::write(
            &log_file,
            "I0101 10:00:00.000 10 server.go:100] Starting language server process with pid 5003\n\
             I0101 10:00:01.000 10 server.go:200] Created conversation conv-from-log (backend=UNSPECIFIED)\n",
        ).unwrap();

        let add_fd = |pid: &str, fd: &str, target: &Path| {
            let dir = proc_dir.join(pid).join("fd");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(fd), target.to_string_lossy().as_bytes()).unwrap();
        };
        // PID 5001: has both presence lock and active conversation DB -> DB wins.
        add_fd("5001", "3", &root.join("presence").join("conv-old.lock"));
        add_fd("5001", "4", &root.join("conversations").join("conv-db.db"));
        // PID 5002: idle CLI holding only presence/<id>.lock.
        add_fd("5002", "3", &root.join("presence").join("conv-presence.lock"));
        // PID 5003: only cli-*.log open -> parses log.
        add_fd("5003", "3", &log_file);
        // PID 5004: FD points at a different store root -> ignored for root isolation.
        add_fd("5004", "3", &other.join("conversations").join("conv-other.db"));
        add_fd("5004", "4", &other.join("presence").join("conv-other.lock"));

        assert_eq!(conversation_for_pid_in_proc(&proc_dir, &root, 5001).as_deref(), Some("conv-db"));
        assert_eq!(conversation_for_pid_in_proc(&proc_dir, &root, 5002).as_deref(), Some("conv-presence"));
        assert_eq!(conversation_for_pid_in_proc(&proc_dir, &root, 5003).as_deref(), Some("conv-from-log"));
        assert_eq!(conversation_for_pid_in_proc(&proc_dir, &root, 5004), None);
        assert_eq!(conversation_for_pid_in_proc(&proc_dir, &root, 0), None);
    }

    #[test]
    fn last_settled_event_reads_small_and_large_transcripts() {
        let root = tempfile::tempdir().unwrap();
        // Small transcript ending with PLANNER_RESPONSE.
        let small = transcript(root.path(), "conv-small").unwrap();
        fs::create_dir_all(small.parent().unwrap()).unwrap();
        let small_body = format!(
            "{}\n{}\n",
            json!({ "type": "USER_INPUT", "status": "DONE", "content": "hi" }),
            json!({ "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Final small reply." }),
        );
        fs::write(&small, &small_body).unwrap();
        let (ev, len) = last_settled_event(root.path(), "conv-small").unwrap();
        assert_eq!(len, small_body.len() as u64);
        assert_eq!(ev, Some(Event::Ended("Final small reply.".into())));

        // Large transcript (> 256 KiB) skips torn leading line and finds final reply.
        let large = transcript(root.path(), "conv-large").unwrap();
        fs::create_dir_all(large.parent().unwrap()).unwrap();
        let pad_line = format!("{}\n", json!({ "type": "GENERIC", "status": "DONE", "content": "x".repeat(4000) }));
        let mut content = pad_line.repeat(80);
        content.push_str(&format!("{}\n", json!({ "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Final large reply." })));
        assert!(content.len() as u64 > TAIL_SCAN);
        fs::write(&large, &content).unwrap();
        let (ev, len) = last_settled_event(root.path(), "conv-large").unwrap();
        assert_eq!(len, content.len() as u64);
        assert_eq!(ev, Some(Event::Ended("Final large reply.".into())));

        // Transcript with only USER_INPUT returns None event with full file length.
        let only_prompt = transcript(root.path(), "conv-prompt").unwrap();
        fs::create_dir_all(only_prompt.parent().unwrap()).unwrap();
        let p_body = format!("{}\n", json!({ "type": "USER_INPUT", "status": "DONE", "content": "working" }));
        fs::write(&only_prompt, &p_body).unwrap();
        let (ev, len) = last_settled_event(root.path(), "conv-prompt").unwrap();
        assert_eq!(len, p_body.len() as u64);
        assert_eq!(ev, None);
    }
}
