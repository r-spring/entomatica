//! What a provider's session tells the board about itself. Claude Code and Codex run a command
//! at each step of a session and pass it a JSON description. This is that command. Which steps
//! mean working, waiting for the user or turn ended follows `src/board.ts`
//! (the event table near line 921) and `hook/hook.js` (the question test at a turn's end), from
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE
//! file). The code is new: the original
//! appended to a file per card that the editor extension read, and this writes to the board.
use crate::attach;
use crate::board::{background, Board, Hooked, Step};
use crate::handoff;
use crate::limits;
use crate::provider;
use anyhow::Result;
use serde_json::{json, Value};
use std::env;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

// A provider waits for its hook, so nothing here may take long or be large.
const LARGEST: u64 = 4 << 20;
// The largest conversation file read for its title.
const TRANSCRIPT: u64 = 64 << 20;
// The longest title taken from a provider.
const TITLE: usize = 80;

// Does a prompt begin with this tag, as `<tag>` or `<tag ...>`?
fn tagged(prompt: &str, tag: &str) -> bool {
    prompt
        .trim_start()
        .strip_prefix('<')
        .and_then(|rest| rest.strip_prefix(tag))
        .is_some_and(|rest| rest.starts_with(|c: char| c == '>' || c.is_whitespace()))
}

/// Whether a prompt is one the provider's program gave the session itself, which nobody typed: a
/// background task reporting back, a message from another session, a reminder, what a command of
/// its own printed. Such a prompt is kept short, named for what it is, and never carried on as
/// the user's words. Which prompts are such is `notTyped` in
/// `src/sessions.ts` (r-spring/entomatical `development/entomatica` at
/// 1a7e7f0, GNU GPL version 3); the code is new and reads the tags without a pattern library.
pub(crate) fn not_typed(prompt: &str) -> bool {
    const TAGS: [&str; 17] = [
        "task-notification",
        "system-reminder",
        "teammate-message",
        "cross-session-message",
        "agent-message",
        "browser_instruction",
        "ide_opened_file",
        "ide_selection",
        "local-command-caveat",
        "local-command-stdout",
        "local-command-stderr",
        "command-name",
        "command-message",
        "command-args",
        "bash-input",
        "bash-stdout",
        "bash-stderr",
    ];
    let interrupted = prompt
        .trim_start()
        .strip_prefix("[Request interrupted")
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'));
    interrupted || TAGS.iter().any(|tag| tagged(prompt, tag))
}

// The two kinds of such a prompt that a task's line and timeline name. The words are new.
fn arrived(prompt: &str) -> Option<&'static str> {
    if tagged(prompt, "task-notification") {
        Some("A background task reported back")
    } else if ["teammate-message", "cross-session-message", "agent-message"].iter().any(|tag| tagged(prompt, tag)) {
        Some("A message from another session arrived")
    } else {
        None
    }
}

// The first line a person would read: a line that is only a comment, such as the one that names the
// handoff doc a prompt came from, is passed over.
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !(l.starts_with("<!--") && l.ends_with("-->")))
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

/// Does the last reply of a turn leave a question for the user? A session can say so outright with
/// a closing marker line. Otherwise the reply, with its code blocks set aside, ends in a question.
/// Such a turn is over all the same and its task goes to Review: only a prompt the session cannot
/// go on without puts it under Needs you (Robert, 2026-12-24). This is asked before anything is
/// typed after the reply that is not the user's, which the session could take for their answer.
pub fn asks(reply: &str) -> bool {
    let last = reply.lines().rev().map(str::trim).find(|l| !l.is_empty());
    match last {
        Some("[CARD:NEEDS_YOU]" | "[CARD:BLOCKED]") => return true,
        Some("[CARD:READY]") => return false,
        _ => {}
    }
    let mut prose = String::new();
    let mut code = false;
    for line in reply.lines() {
        if line.trim_start().starts_with("```") {
            code = !code;
        } else if !code {
            prose.push_str(line);
            prose.push('\n');
        }
    }
    let end = prose.trim_end();
    end.ends_with('?') || end.ends_with('？')
}

// A mark that is the same for the same call: the tool's name and what it was given. The original
// used the first eight characters of a SHA-1 of the two (`hook/hook.js`, `hash`). This is FNV-1a,
// which needs no library and is as good at telling two calls apart.
fn same(tool: &str, input: Option<&Value>) -> String {
    let given = input.map(Value::to_string).unwrap_or_default();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in tool.bytes().chain([0]).chain(given.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

// The file a tool wrote, for the tools that write one.
fn changed(tool: &str, input: Option<&Value>) -> Option<String> {
    if !matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
        return None;
    }
    let input = input?;
    let path = ["file_path", "notebook_path", "path"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())?;
    Some(path.replace('\\', "/").chars().take(400).collect())
}

// What a tool call was about: a file, a command, a pattern, an address. One line, and a path
// under the session's folder without that folder. The order of the fields is `describe` in
// `hook/hook.js`.
fn about(input: Option<&Value>, folder: &str) -> String {
    let Some(input) = input else {
        return String::new();
    };
    let raw = ["file_path", "notebook_path", "command", "pattern", "url", "query", "description", "skill", "question"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
        .or_else(|| input.get("questions")?.get(0)?.get("question")?.as_str())
        .or_else(|| input.get("prompt")?.as_str())
        .unwrap_or_default();
    let arg = raw.lines().next().unwrap_or_default().trim();
    let folder = folder.replace('\\', "/");
    let folder = folder.trim_end_matches('/');
    let flat = arg.replace('\\', "/");
    let under = !folder.is_empty()
        && flat.len() > folder.len() + 1
        && flat.is_char_boundary(folder.len())
        && flat.as_bytes()[folder.len()] == b'/'
        && flat[..folder.len()].eq_ignore_ascii_case(folder);
    if under {
        flat[folder.len() + 1..].to_owned()
    } else {
        arg.to_owned()
    }
}

fn in_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

// Does the text hold these words in a row from this place, with only spaces between? The last
// may go on, as in `pytest-xdist`, unless it must end there.
fn words_at(low: &str, start: usize, words: &[&str], ends: bool) -> bool {
    let bytes = low.as_bytes();
    let mut at = start;
    for (n, word) in words.iter().enumerate() {
        if n > 0 {
            let gap = bytes[at..].iter().take_while(|b| b.is_ascii_whitespace()).count();
            if gap == 0 {
                return false;
            }
            at += gap;
        }
        if !low.is_char_boundary(at) || !low[at..].starts_with(word) {
            return false;
        }
        at += word.len();
    }
    let goes_on = bytes.get(at).is_some_and(|b| in_word(*b));
    !(ends && goes_on)
}

// The same anywhere in the text, the first word starting a word.
fn holds(low: &str, words: &[&str], ends: bool) -> bool {
    let bytes = low.as_bytes();
    let mut from = 0;
    while let Some(found) = low[from..].find(words[0]) {
        let start = from + found;
        from = start + words[0].len();
        let begins = start == 0 || !in_word(bytes[start - 1]);
        if begins && words_at(low, start, words, ends) {
            return true;
        }
    }
    false
}

// A command that runs a project's tests or checks.
fn testing(low: &str) -> bool {
    const RUNS: [&[&str]; 14] = [
        &["npm", "test"],
        &["npm", "run", "test"],
        &["npm", "run", "lint"],
        &["npm", "run", "typecheck"],
        &["npm", "run", "check"],
        &["npm", "run", "parity"],
        &["node", "--test"],
        &["node", "test/"],
        &["pytest"],
        &["vitest"],
        &["jest"],
        &["mocha"],
        &["cargo", "test"],
        &["go", "test"],
    ];
    const WHOLE: [&[&str]; 2] = [&["tsc"], &["eslint"]];
    RUNS.iter().any(|words| holds(low, words, false)) || WHOLE.iter().any(|words| holds(low, words, true))
}

// A command that only looks.
fn looking(low: &str) -> bool {
    const GIT: [&str; 6] = ["status", "diff", "log", "show", "branch", "rev-parse"];
    const LOOKS: [&str; 14] = [
        "cat", "type", "head", "tail", "ls", "dir", "rg", "grep", "find", "fd", "pwd", "get-content",
        "get-childitem", "select-string",
    ];
    let git = GIT.iter().any(|sub| words_at(low, 0, &["git", sub], true));
    git || LOOKS.iter().any(|word| words_at(low, 0, &[word], true))
}

fn clip(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(most - 1).collect::<String>())
    }
}

/// One call of a tool as a line of the task's timeline, in plain words, with the kind of step it
/// folds into. The words and the kinds are `plainEventLabel` in
/// `src/status-line.ts` (r-spring/entomatical `development/entomatica` at
/// 1a7e7f0, GNU GPL version 3). The commands are told apart without a pattern library, and what
/// looks like a credential is masked before the line is kept.
fn tool_step(tool: &str, input: Option<&Value>, folder: &str, failed: bool) -> Step {
    let arg = about(input, folder);
    let low = tool.to_ascii_lowercase();
    let kind = |text: String, kind: &str, name: &str| Step {
        text: clip(&handoff::redact(&text), 80),
        fold: Some((kind.to_owned(), name.to_owned())),
    };
    let with = |verb: &str, bare: &str| {
        if arg.is_empty() {
            bare.to_owned()
        } else {
            format!("{verb} {arg}")
        }
    };
    match low.as_str() {
        "read" | "read_file" | "view" => kind(with("Reading", "Reading file"), "tool:Read", "Read"),
        "grep" | "glob" | "find" => kind(with("Searching", "Searching files"), "tool:Search", "Search"),
        "ls" | "list" => kind(with("Listing", "Listing files"), "tool:List", "List"),
        "edit" | "write" | "multiedit" | "notebookedit" | "apply_patch" | "edit_file" | "write_file" => {
            kind(with("Editing", "Editing file"), "tool:Edit", "Edit")
        }
        "webfetch" | "websearch" | "fetch" | "search_web" | "searchweb" => {
            kind(with("Checking web:", "Checking web"), "tool:Web", "Web")
        }
        "agent" | "task" | "dispatch" => kind(with("Delegated:", "Delegated subagent"), "tool:Agent", "Subagent"),
        _ if low.contains("subagent") => kind(with("Delegated:", "Delegated subagent"), "tool:Agent", "Subagent"),
        "bash" | "powershell" | "shell" | "terminal" | "exec" | "run" | "run_command" => {
            let command = arg.to_ascii_lowercase();
            let outcome = if failed { "fail" } else { "pass" };
            let ended = if failed { " (fail)" } else { "" };
            if testing(&command) {
                let said = format!("running tests ({outcome})");
                kind(said.clone(), &format!("tool:Test:{outcome}"), &said)
            } else if looking(&command) {
                kind(format!("Checking {arg}"), "tool:Read", "Read")
            } else if words_at(&command, 0, &["git"], true) {
                kind(format!("Running {arg}{ended}"), "tool:Git", "Git")
            } else {
                let first = command.split_whitespace().next().unwrap_or("shell").to_owned();
                kind(format!("Running {arg}{ended}"), &format!("tool:Shell:{first}"), "Shell")
            }
        }
        _ => Step {
            text: clip(&handoff::redact(format!("{tool} {arg}").trim()), 80),
            fold: None,
        },
    }
}

// The session's own list of what it has left to do, as it last wrote it: at most 20 lines of at
// most 120 characters, the limits `hook/hook.js` keeps.
fn todos(input: Option<&Value>) -> Option<Value> {
    let list = input?.get("todos")?.as_array()?;
    Some(Value::Array(
        list.iter()
            .take(20)
            .filter_map(|todo| {
                let content: String = todo.get("content")?.as_str()?.chars().take(120).collect();
                let status = todo.get("status").and_then(Value::as_str).unwrap_or("pending");
                Some(json!({ "content": content, "status": status }))
            })
            .collect(),
    ))
}

/// Does a turn that stopped on an error say the account cannot be billed: a subscription past
/// due, a payment that failed, credit used up? Returns the line that says so, with anything that
/// looks like a credential masked. Waiting does not mend this, which is why it is told apart from
/// a usage limit. The words are `BILLING_ERROR_RE` in `src/limits.ts`
/// (r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL version 3), matched here
/// without a pattern library: a word, and one of its endings within thirty characters on the
/// same line.
pub fn billing(text: &str) -> Option<String> {
    const DUE: [&str; 4] = ["past due", "past_due", "past-due", "pastdue"];
    const NEAR: [(&str, &[&str], bool); 5] = [
        ("subscription", &["expired", "inactive", "suspended", "canceled", "cancelled", "unpaid"], true),
        (
            "billing",
            &["error", "issue", "required", "disabled", "locked", "inactive", "hard limit", "hard_limit", "hard-limit", "hardlimit"],
            true,
        ),
        ("payment", &["required", "failed", "overdue", "declined"], true),
        ("credit balance", &["too low", "exhausted", "empty", "zero"], false),
        ("account", &["suspended", "delinquent", "unpaid"], true),
    ];
    const WHOLE: [&str; 4] = ["insufficient_quota", "insufficient quota", "payment_required", "billing_hard_limit_reached"];
    let says = |low: &str| {
        let near = NEAR.iter().any(|(lead, ends, due)| {
            let mut from = 0;
            while let Some(found) = low[from..].find(lead) {
                let after = from + found + lead.len();
                from = after;
                let within = |end: &&str| {
                    low[after..]
                        .find(*end)
                        .is_some_and(|at| low[after..after + at].chars().count() <= 30)
                };
                if ends.iter().any(within) || (*due && DUE.iter().any(within)) {
                    return true;
                }
            }
            false
        });
        // "HTTP 402", with or without the space.
        let refused = low.match_indices("http").any(|(at, _)| {
            let starts = at == 0 || !in_word(low.as_bytes()[at - 1]);
            let rest = low[at + 4..].trim_start();
            starts && rest.starts_with("402") && !rest[3..].bytes().next().is_some_and(in_word)
        });
        near || refused || WHOLE.iter().any(|word| holds(low, &[word], true))
    };
    let line = text.lines().map(str::trim).find(|line| says(&line.to_ascii_lowercase()))?;
    Some(handoff::redact(line).chars().take(160).collect())
}

/// Does a turn that stopped on an error say the account is at a usage limit? Returns what to show:
/// the limit, and when it resets if the provider said. Which messages are a limit and which are
/// not follows `parseLimitMessage` in `src/limits.ts` (r-spring/entomatical
/// `development/entomatica` at 1a7e7f0, GNU GPL version 3): a failed sign-in, a model at capacity,
/// a network fault and an unpaid account are not limits. The code is new and simpler: it reads
/// the words without a pattern library, and it keeps the provider's own reset text instead of
/// turning it into a time.
pub fn limited(provider: &str, reply: &str, error: &str) -> Option<String> {
    let text = format!("{reply}\n{error}");
    if billing(&text).is_some() {
        return None;
    }
    // Only the plain letters are lowered, so a place in this is the same place in the original.
    let low = text.to_ascii_lowercase();
    const NOT_A_LIMIT: &[&str] = &[
        "authentication_failed",
        "oauth_org_not_allowed",
        "server_error",
        "invalid_request",
        "at capacity",
        "revoked",
        "refresh_token_reused",
        "invalid_grant",
        "selectable model",
        "no such host",
        "enotfound",
        "econnrefused",
        "quota summary could not load",
        "past due",
        "past_due",
        "payment required",
        "payment_required",
        "payment failed",
        "insufficient_quota",
        "insufficient quota",
        "credit balance",
        "billing_hard_limit",
        "billing hard limit",
        "billing error",
        "billing issue",
        "http 402",
        "subscription expired",
    ];
    if NOT_A_LIMIT.iter().any(|word| low.contains(word)) {
        return None;
    }
    // Claude says which limit, and often when it resets: "You've hit your weekly limit · resets
    // Dec 3, 8pm (America/Vancouver)".
    let named = ["hit your ", "reached your "].iter().find_map(|lead| {
        let from = low.find(lead)? + lead.len();
        let length = low[from..].find("limit")?;
        (length <= 40).then(|| (from, low[from..from + length].trim().to_owned()))
    });
    let general = error.trim() == "rate_limit"
        || ["429", "rate limit", "rate-limit", "ratelimit", "usage limit", "usage-limit", "quota"]
            .iter()
            .any(|word| low.contains(word));
    if named.is_none() && !general {
        return None;
    }
    let which = match named.as_ref().map(|(_, name)| name.as_str()) {
        None | Some("" | "usage" | "rate") => "a usage limit".to_owned(),
        Some(name) => format!("the {name} limit"),
    };
    // When it resets is looked for only where the provider says it: on the line that names the
    // limit, or after Codex's "try again at".
    let rest_of_line = |from: usize| {
        let rest = &text[from..];
        &rest[..rest.find(['\r', '\n']).unwrap_or(rest.len())]
    };
    let resets = match &named {
        Some((from, _)) => {
            let line = rest_of_line(*from);
            line.to_ascii_lowercase().find("resets ").map(|at| &line[at..])
        }
        None => low.find("try again at ").map(rest_of_line),
    }
    .map(|said| said.trim().trim_end_matches('.').chars().take(80).collect::<String>())
    .filter(|said| !said.is_empty());
    let who = match provider {
        "claude" => "Claude",
        "codex" => "Codex",
        "grok" => "Grok",
        "antigravity" => "Antigravity",
        other => other,
    };
    Some(match resets {
        Some(resets) => format!("{who} stopped at {which}: {resets}"),
        None => format!("{who} stopped at {which}"),
    })
}

// A title as the board takes one from a provider: one line of 1 to 80 characters.
pub(crate) fn fitting(title: &str) -> Option<String> {
    let title = title.trim();
    let length = title.chars().count();
    ((1..=TITLE).contains(&length) && !title.chars().any(char::is_control)).then(|| title.to_owned())
}

/// The title Claude Code gave a conversation, read from the conversation's own file: the newest
/// title the user gave it there (`custom-title`), or else the newest one Claude Code made
/// (`ai-title`). Which lines hold them, and that a title the user gave wins, follow
/// `sessionTitle` in `src/sessions.ts` (r-spring/entomatical
/// `development/entomatica` at 1a7e7f0, GNU GPL version 3). The code is new: it reads the file
/// through once and keeps nothing between calls, a title that does not fit on one line of 80
/// characters is passed over, and only the file named for the session is read, when it is a
/// plain file of at most 64 MiB. Nothing is written to it. Any failure is no title.
fn claude_title(path: &str, session: &str) -> Option<String> {
    let path = Path::new(path);
    if session.is_empty() || path.file_name()? != OsStr::new(&format!("{session}.jsonl")) {
        return None;
    }
    let plain = |meta: &std::fs::Metadata| meta.is_file() && meta.len() <= TRANSCRIPT;
    if !plain(&path.symlink_metadata().ok()?) {
        return None;
    }
    let file = File::open(path).ok()?;
    if !plain(&file.metadata().ok()?) {
        return None;
    }
    let mut lines = BufReader::new(file.take(TRANSCRIPT));
    let (mut given, mut made) = (None, None);
    let mut line = Vec::new();
    loop {
        line.clear();
        if lines.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        // Most lines are long and hold no title. They are not parsed.
        if !line.windows(7).any(|w| w == b"-title\"") {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let (kept, key) = match entry.get("type").and_then(Value::as_str) {
            Some("custom-title") => (&mut given, "customTitle"),
            Some("ai-title") => (&mut made, "aiTitle"),
            _ => continue,
        };
        if let Some(title) = entry.get(key).and_then(Value::as_str).and_then(fitting) {
            *kept = Some(title);
        }
    }
    given.or(made)
}

fn engine_name() -> String {
    provider::engine()
        .map(|p| format!("\"{}\"", p.to_string_lossy().replace('\\', "/")))
        .unwrap_or_else(|_| "entomatica".into())
}

/// What a session whose task holds a grant of delegation is told of it, with the grant's limits as
/// they stand: its own, the one it falls under, or the default every task has. None when the user
/// turned delegation off and it holds none.
pub(crate) fn delegation_brief(db: &Board, task: u32) -> Option<String> {
    use crate::board::delegation::{auto_delegate_enabled, default_limits, TOTAL};
    let own = db.grant(task).ok().flatten();
    let grant = if own.is_some() || !auto_delegate_enabled(db) {
        own?
    } else if let Some(holder) = db.under_grant(task).ok()? {
        db.grant(holder).ok().flatten()?
    } else {
        let limits = default_limits(db);
        serde_json::json!({
            "open": limits.open,
            "total": limits.total.unwrap_or(TOTAL),
            "depth": limits.depth,
            "running": limits.running,
            "used": { "total": 0 },
        })
    };
    let n = |key: &str| grant[key].as_u64().unwrap_or(0);
    Some(format!(
        "The user lets task #{task} delegate: start, stop, edit and close the tasks this session opens, \
         and those they open. Open one with  add --prompt-file FILE \"Title\"  (it goes under this task, \
         with a permission no wider than its parent's); start it with  start ID  (it runs held or in its \
         provider's panel, where the user can watch it); stop it with  stop ID; change one that has not \
         started with  edit ID  and --prompt-file, --model, --effort or a narrower --permission; close one \
         in Review whose work is in the project's branch already with  close ID. Limits: {} open at once, \
         {} in all ({} opened so far), {} level{} deep, {} running at once. When a task you opened ends \
         its turn, asks a question or ends, you are left a message (receive). Everything you do to \
         another task is recorded on both tasks, where the user reads it. Do not act on tasks you did \
         not open.",
        n("open"),
        n("total"),
        grant["used"]["total"].as_u64().unwrap_or(0),
        n("depth"),
        if n("depth") == 1 { "" } else { "s" },
        n("running"),
    ))
}

pub(crate) fn brief(db: &Board, task: u32, isolated: Option<&str>) -> String {
    let base = plain_brief(task, isolated);
    match delegation_brief(db, task) {
        Some(more) => format!("{base} {more}"),
        None => base,
    }
}

fn plain_brief(task: u32, isolated: Option<&str>) -> String {
    let command = engine_name();
    let ps_hint = if cfg!(windows) && command.starts_with('"') {
        format!(" (in PowerShell, prefix the quoted path with  & {command})")
    } else {
        String::new()
    };
    // What a session in a task's own worktree may do in the project's own folder.
    let fenced = isolated.map_or_else(String::new, |project| {
        format!(
            " This task has its own worktree. The project's own folder ({project}) moves forward \
             only by a fast-forward: commit here, then run  git merge --ff-only  there. Other \
             git commands that change that folder are refused."
        )
    });
    format!(
        "This session is task #{task} on an Entomatica board. The board's command is {command}{ps_hint} \
         (run it with no arguments for help). From this session you may: list the board (list), \
         read a task (show ID), read another session's terminal (screen ID), queue a subtask of \
         this one (add --parent self --prompt-file FILE \"Title\"), leave a message for another \
         task (send ID --text ...), read messages left for you (receive), wait for tasks \
         (wait --ids A,B), list the project's handoff docs (handoffs), and read the board's \
         record of a finished task (reference ID). Typing into, stopping and trusting are the \
         user's alone, and starting and deleting tasks are the user's decisions unless they tell \
         you otherwise.{fenced}"
    )
}

/// Record one hook call. Never fails the provider: a hook that cannot be understood is ignored.
pub fn run(db: &mut Board, provider: &str, task: Option<u32>, attempt: Option<u32>) -> Result<()> {
    let number = |name: &str| env::var(name).ok().and_then(|v| v.parse::<u32>().ok());
    let (Some(task), Some(attempt)) = (
        task.or_else(|| number("ENTOMATICA_TASK")),
        attempt.or_else(|| number("ENTOMATICA_ATTEMPT")),
    ) else {
        return Ok(());
    };
    let mut text = String::new();
    io::stdin().lock().take(LARGEST).read_to_string(&mut text)?;
    let Ok(event) = serde_json::from_str::<Value>(&text) else {
        return Ok(());
    };
    let word = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
    let name = word("hook_event_name");
    let inner = !word("agent_id").is_empty();
    let mut told = told(provider, &event);
    // Where the output of the commands a Stop leaves running is written: looked for once, here,
    // so that no reader of the board has to look.
    if let Some(left) = told.background.as_mut().filter(|left| !left.commands.is_empty()) {
        left.outputs = background::outputs(left.dir.as_deref(), word("session_id"));
    }
    // A task nobody named takes the title Claude Code gives its conversation, looked for in the
    // conversation's own file when a prompt is given and when a turn ends.
    let titled = matches!(name, "UserPromptSubmit" | "Stop" | "StopFailure");
    if provider == "claude" && !inner && titled && !db.named(task).unwrap_or(true) {
        told.title = claude_title(word("transcript_path"), word("session_id"));
    }
    // What it said before it asked, and what it asks, kept first so that the board never shows the
    // question without them. A notification of a question that is there already adds nothing.
    if !inner && told.attention == Some("asked") && !(name == "Notification" && db.attention(task)? == "asked") {
        let text = asked_text(Path::new(word("transcript_path").trim()), tool_asks(&event));
        db.set_fact(task, "said", &json!({ "attempt": attempt, "text": text }).to_string())?;
    }
    let taken = db.hooked(task, attempt, &told.hooked())?;
    // Where the session's own transcript is, as its provider says, so that `show` and the feed
    // can read its sub-agents and context without looking for it. Written only when it changes.
    let transcript = word("transcript_path").trim();
    if taken && !inner && !transcript.is_empty() && db.fact(task, "transcript.path")?.as_deref() != Some(transcript) {
        db.set_fact(task, "transcript.path", transcript)?;
    }
    // F185: the opt-in repeating-call circuit breaker stops the session the way  stop ID  does.
    if taken && !inner {
        repeating(db, task, name, &told)?;
    }
    let (mut attention, limit) = (told.attention, told.limit.clone());
    // A turn held for the work it left running is not at its prompt for messages yet.
    if taken && name == "Stop" && !inner && db.attention(task)? == "background" {
        attention = Some("background");
    }
    // A stop at a limit is kept for the sign-in as well, where every board sees it. A turn that
    // ends as usual on that sign-in takes it away again.
    if taken && !inner {
        match (name, &limit) {
            (_, Some(text)) => limits::note(provider, text, task, &db.project),
            ("Stop", None) => limits::ended(provider),
            _ => {}
        }
    }
    // A handoff doc the session wrote is remembered as this task's, so that it can be offered
    // when the task is carried on.
    if let (true, Some(doc)) = (taken, told.file.as_deref().and_then(|f| handoff::written(&db.project, f))) {
        db.set_fact(task, "handoff", &doc)?;
    }
    after(db, provider, task, attempt, &event, attention)
}

// The newest words of the session's own record, then what its prompt asks.
fn asked_text(transcript: &Path, asks: String) -> String {
    let before = crate::activity::partial_reply(transcript, crate::board::TURN_TEXT).unwrap_or_default();
    [before, asks].into_iter().filter(|part| !part.trim().is_empty()).collect::<Vec<_>>().join("\n\n")
}

// The questions with their choices, or the plan, that a prompt puts to the user.
fn tool_asks(event: &Value) -> String {
    let input = &event["tool_input"];
    match event["tool_name"].as_str().unwrap_or_default() {
        "AskUserQuestion" => {
            let mut lines = Vec::new();
            for asked in input["questions"].as_array().into_iter().flatten() {
                lines.extend(asked["question"].as_str().map(str::to_owned));
                for choice in asked["options"].as_array().into_iter().flatten() {
                    let label = choice["label"].as_str().unwrap_or_default();
                    match choice["description"].as_str().filter(|about| !about.is_empty()) {
                        Some(about) => lines.push(format!("- {label}: {about}")),
                        None => lines.push(format!("- {label}")),
                    }
                }
            }
            lines.join("\n")
        }
        "ExitPlanMode" => input["plan"].as_str().unwrap_or_default().to_owned(),
        _ => String::new(),
    }
}

// The main session's latest identical calls, as `fence::repeat_stop` reads them: no more than
// the threshold is kept, and the list starts again at each prompt.
const REPEAT_WINDOW: &str = "repeat.window";

// F185: the repeating-call circuit breaker. Off, with nothing read beyond the preference and
// nothing kept, unless the board's `ui.repeat_stop_after` is 2 or more. When the main session's
// last calls since its prompt are that many identical ones, the task gets a `paused_repeating`
// event and its session is asked to stop, as  stop ID  asks: through its holder when held, else
// through the owner that listens for a stop.
fn repeating(db: &mut Board, task: u32, name: &str, told: &Told) -> Result<()> {
    let threshold = crate::fence::repeat_threshold(db.pref(crate::fence::REPEAT_PREF)?.as_deref());
    if threshold == 0 {
        return Ok(());
    }
    let window: Vec<Value> = match (name, &told.tool) {
        ("UserPromptSubmit", _) => Vec::new(),
        ("PostToolUse" | "PostToolUseFailure", Some((tool, hash))) => {
            let mut kept: Vec<Value> = db
                .fact(task, REPEAT_WINDOW)?
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default();
            let mut call = json!({ "hook_event_name": name, "tool_name": tool, "hash": hash });
            if let Some(step) = &told.step {
                call["desc"] = json!(step.text);
            }
            kept.push(call);
            let most = threshold as usize;
            if kept.len() > most {
                kept.drain(..kept.len() - most);
            }
            kept
        }
        _ => return Ok(()),
    };
    let Some(repeat) = crate::fence::repeat_stop(&window, threshold) else {
        db.set_fact(task, REPEAT_WINDOW, &Value::Array(window).to_string())?;
        return Ok(());
    };
    // Stop the session first so the window reset and `paused_repeating` event reflect reality.
    let held = db.task(task).map(|t| t.held).unwrap_or(false);
    let stopped = if held {
        attach::stop(db, task)
    } else {
        db.ask_stop(task).map(|_| ())
    };
    match stopped {
        Ok(()) => {
            // Counted once: the next call starts a new run.
            db.set_fact(task, REPEAT_WINDOW, "[]")?;
            db.record(task, "paused_repeating", &repeat.line())?;
        }
        Err(err) => {
            db.set_fact(task, REPEAT_WINDOW, &Value::Array(window).to_string())?;
            db.record(task, "repeat_stop_failed", &format!("{}: {err:#}", repeat.line()))?;
        }
    }
    Ok(())
}

/// F96: whether a Claude session of this project gets the scoped sub-agent hooks
/// (`hook subagent-brief` at `SubagentStart`, `hook receipt-gate` at `SubagentStop`). Only a
/// project that keeps its own roles file (`.entomatica/agents.json`) with at least one role asks
/// for them; without one, the session's hooks are as they were. A malformed roles file returns an
/// error so a typo never silently drops a role's rules.
pub(crate) fn subagent_roles(project: &Path) -> Result<bool> {
    if !project.join(".entomatica").join("agents.json").is_file() {
        return Ok(false);
    }
    Ok(!crate::subagent_hooks::load_roles(project)?.is_empty())
}

/// What one step of a session says, owned, so that it can be recorded at once or together with
/// others. A provider's hook and the reader of Antigravity's own record both say it this way, so
/// that what the board shows of a session is worked out in one place.
#[derive(Default)]
pub(crate) struct Told {
    pub attention: Option<&'static str>,
    pub line: Option<String>,
    pub session: Option<String>,
    pub note: String,
    pub prompt: Option<String>,
    pub reply: Option<String>,
    pub tool: Option<(String, String)>,
    pub failed: bool,
    pub file: Option<String>,
    pub agents: i32,
    pub todos: Option<Value>,
    pub limit: Option<String>,
    pub billing: Option<String>,
    pub step: Option<Step>,
    pub title: Option<String>,
    pub turn: Option<bool>,
    pub stop: bool,
    pub background: Option<background::Left>,
    pub agent: Option<String>,
    pub inner: bool,
    pub who: Option<String>,
    pub asks: Option<String>,
    pub ran: Option<i64>,
    pub reopened: bool,
}

impl Told {
    /// The same, as the board records it.
    pub(crate) fn hooked(&self) -> Hooked<'_> {
        Hooked {
            step: self.step.clone(),
            attention: self.attention,
            line: self.line.as_deref(),
            session: self.session.as_deref(),
            note: self.note.clone(),
            prompt: self.prompt.as_deref(),
            reply: self.reply.as_deref(),
            tool: self.tool.as_ref().map(|(name, same)| (name.as_str(), same.clone())),
            failed: self.failed,
            file: self.file.clone(),
            agents: self.agents,
            todos: self.todos.clone(),
            limit: self.limit.as_deref(),
            billing: self.billing.as_deref(),
            title: self.title.clone(),
            turn: self.turn,
            stop: self.stop,
            background: self.background.clone(),
            agent: self.agent.clone(),
            inner: self.inner,
            who: self.who.as_deref(),
            asks: self.asks.clone(),
            ran: self.ran,
            reopened: self.reopened,
        }
    }
}

/// Read one event of a session, given in the shape Claude Code's hooks give it.
pub(crate) fn told(provider: &str, event: &Value) -> Told {
    let word = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
    let name = word("hook_event_name");
    let tool = word("tool_name");
    // A sub-agent's steps are the session still working. Only its request for permission is the
    // user's to answer.
    let inner = !word("agent_id").is_empty();
    let (mut attention, mut line): (Option<&'static str>, Option<String>) = match name {
        "UserPromptSubmit" => (
            Some("working"),
            Some(arrived(word("prompt")).map_or_else(|| first_line(word("prompt")), str::to_owned)),
        ),
        "PostToolUse" | "PostToolUseFailure" => (Some("working"), Some(tool.to_owned())),
        "PreToolUse" | "PermissionRequest" => (
            Some("asked"),
            Some(match tool {
                "AskUserQuestion" => "Asked you something".to_owned(),
                "ExitPlanMode" => "Has a plan for you to approve".to_owned(),
                "" => "Waiting for your permission".to_owned(),
                tool => format!("Wants to use {tool}"),
            }),
        ),
        "Notification" => (Some("asked"), Some(first_line(word("message")))),
        "Stop" => {
            let reply = word("last_assistant_message");
            (Some("idle"), Some(first_line(reply)))
        }
        "StopFailure" => (
            Some("idle"),
            Some(format!("Stopped on an error: {}", first_line(word("error")))),
        ),
        "Interrupt" => (Some("idle"), Some("Interrupted".to_owned())),
        _ => (None, None),
    };
    if inner && attention != Some("asked") {
        (attention, line) = (None, None);
    }
    if line.as_deref() == Some("") {
        line = None;
    }
    // A turn that stopped because the account has used what it may is named as that, in the
    // provider's own words, so that the user can choose another account or wait.
    let limit = (name == "StopFailure" && !inner)
        .then(|| limited(provider, word("last_assistant_message"), word("error")))
        .flatten();
    if let Some(limit) = &limit {
        line = Some(limit.clone());
    }
    // An account that cannot be billed is not at a limit, and is named as what it is.
    let unpaid = (name == "StopFailure" && !inner)
        .then(|| billing(&format!("{}\n{}", word("last_assistant_message"), word("error"))))
        .flatten()
        .map(|said| format!("Stopped on a billing or subscription problem: {said}"));
    if let Some(unpaid) = &unpaid {
        line = Some(unpaid.clone());
    }
    let session = Some(word("session_id")).filter(|s| !s.is_empty() && !inner).map(str::to_owned);
    let mut note = json!({ "event": name });
    for (key, value) in [("tool", tool), ("agent", word("agent_type")), ("source", word("source"))] {
        if !value.is_empty() {
            note[key] = json!(value);
        }
    }
    if limit.is_some() {
        note["limit"] = json!(true);
    }
    let input = event.get("tool_input");
    // A background task reporting back arrives as a prompt. It is kept short.
    let prompt = word("prompt");
    let prompt = if not_typed(prompt) {
        prompt.chars().take(500).collect()
    } else {
        prompt.to_owned()
    };
    let mut told = Told {
        attention,
        line: line.clone(),
        session,
        note: note.to_string(),
        limit,
        billing: unpaid,
        ..Told::default()
    };
    // The main session's steps make the task's timeline. A sub-agent's are its own business.
    if !inner {
        let plain = |text: String| Some(Step { text: clip(&handoff::redact(&text), 80), fold: None });
        told.step = match name {
            "UserPromptSubmit" => plain(match arrived(&prompt) {
                Some(what) => what.to_owned(),
                None => format!("Prompt: {}", first_line(&prompt)),
            }),
            "Stop" => plain(match first_line(word("last_assistant_message")) {
                said if said.is_empty() => "Finished turn".to_owned(),
                said => format!("Finished turn: {said}"),
            }),
            "StopFailure" => plain(match first_line(word("error")) {
                error if error.is_empty() => "Stopped with error: API error".to_owned(),
                error => format!("Stopped with error: {error}"),
            }),
            "PreToolUse" | "PermissionRequest" | "Notification" | "Interrupt" => line.clone().and_then(plain),
            "SessionStart" => match word("source") {
                "compact" => Some(Step {
                    text: "Compacted context".to_owned(),
                    fold: Some(("life:Compact".to_owned(), "Compacted context".to_owned())),
                }),
                "resume" => plain("Resumed session".to_owned()),
                "" => plain("Started session".to_owned()),
                source => plain(format!("Started session ({source})")),
            },
            "PostToolUse" | "PostToolUseFailure" if !tool.is_empty() => {
                Some(tool_step(tool, input, word("cwd"), name == "PostToolUseFailure"))
            }
            _ => None,
        };
    }
    match name {
        "UserPromptSubmit" if !inner => told.prompt = Some(prompt),
        "Stop" if !inner => told.reply = Some(word("last_assistant_message").to_owned()),
        "StopFailure" if !inner => told.reply = line,
        "PostToolUse" | "PostToolUseFailure" if !tool.is_empty() => {
            told.tool = Some((tool.to_owned(), same(tool, input)));
            told.failed = name == "PostToolUseFailure";
            told.file = changed(tool, input);
            if tool == "TodoWrite" && !inner {
                told.todos = todos(input);
            }
        }
        "SubagentStart" => {
            told.agents = 1;
            told.agent = Some(word("agent_id")).filter(|id| background::plain_id(id)).map(str::to_owned);
        }
        "SubagentStop" => told.agents = -1,
        _ => {}
    }
    // What a Claude turn leaves running when it ends: only Claude Code's Stop lists it, and the
    // other programs' Stop leaves nothing to hold.
    if provider == "claude" && name == "Stop" && !inner {
        told.background = Some(background::left(event));
    }
    // Any report that carries a sub-agent's id says that sub-agent is still there.
    told.inner = inner;
    // Which sub-agent, so that the task stops asking once that one's request was answered.
    if inner {
        told.who = Some(word("agent_id").to_owned());
        told.asks = (attention == Some("asked")).then(|| same(tool, input));
        told.ran = event.get("duration_ms").and_then(Value::as_f64).map(|ms| ms as i64);
    }
    // The main session's last word says whether its turn is over. The end of a turn says it is;
    // any word but these says it is at work, which errs toward holding a delivery back. A
    // notification says neither: Claude Code sends one for a permission prompt within a turn,
    // and one when a session has waited a while for the user after it. Sub-agents are counted
    // apart, by their start and stop.
    if !inner && !name.is_empty() && !matches!(name, "Notification" | "SubagentStart" | "SubagentStop") {
        told.turn = Some(matches!(name, "Stop" | "StopFailure" | "Interrupt"));
        told.stop = name == "Stop";
    }
    // A conversation Claude Code opened again waits at its prompt: the board gives it nothing to do.
    told.reopened = provider == "claude" && !inner && name == "SessionStart" && word("source") == "resume";
    told
}

// Strip bracketed-paste markers and terminal control sequences so untrusted prompt text cannot
// break out of `\x1b[200~...\x1b[201~` and inject live keystrokes.
fn sanitize_paste(prompt: &str) -> String {
    let mut text = prompt.trim().replace("\r\n", "\r").replace('\n', "\r");
    while text.contains("\x1b[201~") || text.contains("\x1b[200~") || text.contains("\u{9b}201~") || text.contains("\u{9b}200~") {
        text = text
            .replace("\x1b[201~", "")
            .replace("\x1b[200~", "")
            .replace("\u{9b}201~", "")
            .replace("\u{9b}200~", "");
    }
    text.chars()
        .filter(|&c| c == '\r' || c == '\t' || !c.is_control())
        .collect()
}

// What a hook does after the board has its report: offer messages left for the task, and at a
// session's start type its prompt in and brief it.
fn after(db: &mut Board, provider: &str, task: u32, attempt: u32, event: &Value, attention: Option<&str>) -> Result<()> {
    let word = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
    let name = word("hook_event_name");
    let inner = !word("agent_id").is_empty();
    // Messages left while the session was busy or asking. During a turn the session is told they
    // are there. At the end of a turn that leaves no question, a held session is prompted to read
    // them, which is what a message sent a moment later would have done.
    // A session is told in passing that its own message was read, and is never woken for it.
    if !inner {
        let command = engine_name();
        let ps_hint = if cfg!(windows) && command.starts_with('"') {
            format!("  (in PowerShell: & {command} receive)")
        } else {
            String::new()
        };
        let hint = format!(
            "Messages were left for this task. Read them with  {command} receive{ps_hint}"
        );
        match (name, provider) {
            ("PostToolUse", "claude") if db.unread(task, true)? > 0 => println!(
                "{}",
                json!({
                    "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": hint }
                })
            ),
            ("Stop", _)
                if attention == Some("idle")
                    && !asks(word("last_assistant_message"))
                    && db.unread(task, false)? > 0 =>
            {
                let _ = attach::type_later(db, task, &hint, 300);
            }
            _ => {}
        }
    }

    if name == "SessionStart" && !inner {
        let fresh = word("source") == "startup";
        // A prompt is typed in once, into a new conversation. A resumed one already has it.
        if provider == "claude" && fresh {
            if let Some(prompt) = db.prompt_once(task, attempt)? {
                let pasted = format!("\x1b[200~{}\x1b[201~", sanitize_paste(&prompt));
                if attach::type_later(db, task, &pasted, 1200).is_err() {
                    // Not a session this command holds: the prompt went another way.
                }
            }
        }
        if provider == "claude" {
            let project = db
                .task(task)
                .ok()
                .filter(|task| task.isolated)
                .map(|_| crate::session::plain(&db.project).to_string_lossy().replace('\\', "/"));
            println!(
                "{}",
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "SessionStart",
                        "additionalContext": brief(db, task, project.as_deref()),
                    }
                })
            );
        }
    }
    Ok(())
}
