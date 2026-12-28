//! The provider programs a session, or one of its agents, ran as a plain command: `codex exec`,
//! `claude -p`, `grok -p` and the like. Each is a subtask on the board, beside the agents.
//!
//! Read from the same records as the agents (see `agents.rs`): nothing is started, asked or hooked.
//! A run is known by the command line that started it. One started by a script that does not name
//! the program on its command line is not seen.
use crate::agents::{arguments, first_line, lines, time, word, words, State};
use crate::relay::contains;
use crate::transcripts::ProviderKind;
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The most of a session's own record read back when it is first seen, and the most runs kept of one
/// record. An agent's record is read back less far: a session can have hundreds of long ones.
pub(crate) const MOST_READ: u64 = 256 << 20;
/// The same for the live feed, which reads every task on the board when it starts.
pub(crate) const FEED_READ: u64 = 32 << 20;
const MOST_RUNS: usize = 500;
/// The most characters of a command and of its output that are kept to show.
const COMMAND: usize = 4000;
const OUTPUT: usize = 8000;
const NAMES: [&str; 9] = ["codex", "claude", "gemini", "grok", "agy", "copilot", "opencode", "cursor-agent", "provider_cli"];

/// What one command line asked of one provider's program.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Invoked { pub provider: &'static str, pub model: String, pub effort: String, pub prompt: String }

#[derive(Clone, Debug)]
pub(crate) struct Run {
    pub id: String, pub asked: Invoked, pub title: String, pub command: String, pub output: String,
    pub state: State, pub started: Option<u64>, pub ended: Option<u64>, pub file: Option<PathBuf>,
    call: String, waits: Option<String>, item: bool,
}

// ---------------------------------------------------------------------------------------------
// Reading a command line

fn known(name: &str) -> Option<&'static str> {
    Some(match name {
        "codex" | "@openai/codex" => "codex",
        "claude" | "@anthropic-ai/claude-code" => "claude",
        "gemini" | "@google/gemini-cli" => "gemini",
        "grok" => "grok",
        "agy" | "antigravity" => "antigravity",
        "copilot" | "@github/copilot" => "copilot",
        "opencode" | "opencode-ai" => "opencode",
        "cursor-agent" => "cursor",
        _ => return None,
    })
}

/// A package's name without its version, or a path's last part without `.exe` and the like.
fn program(word: &str) -> String {
    let low = word.to_ascii_lowercase();
    if let Some(rest) = low.strip_prefix('@') { return format!("@{}", rest.split('@').next().unwrap_or_default()); }
    let base = low.rsplit(['/', '\\']).next().unwrap_or_default().split('@').next().unwrap_or_default();
    [".exe", ".cmd", ".ps1", ".bat"].iter().find_map(|end| base.strip_suffix(end)).unwrap_or(base).to_owned()
}

/// Every provider's program that `command` runs without a screen of its own, in order.
pub(crate) fn invoked(command: &str) -> Vec<Invoked> { let mut out = Vec::new(); split(command, 0, &mut out); out }

fn split(command: &str, depth: usize, out: &mut Vec<Invoked>) {
    if depth > 4 { return; }
    let c: Vec<char> = command.chars().collect();
    let (mut i, mut words, mut now, mut any, mut drop) = (0, Vec::<String>::new(), String::new(), false, false);
    let mut here: VecDeque<String> = VecDeque::new();
    let end_word = |now: &mut String, any: &mut bool, drop: &mut bool, words: &mut Vec<String>| {
        if !*any && now.is_empty() { return; }
        let word = std::mem::take(now);
        *any = false;
        if !std::mem::take(drop) { words.push(word); }
    };
    while i < c.len() {
        let (ch, next) = (c[i], c.get(i + 1).copied());
        match ch {
            // PowerShell's here-string: @' … '@ on lines of their own.
            '@' if now.is_empty() && matches!(next, Some('\'' | '"')) && matches!(c.get(i + 2), Some('\n' | '\r')) => {
                let quote = c[i + 1];
                i += 2;
                while i < c.len() && !(c[i] == '\n' && c.get(i + 1) == Some(&quote) && c.get(i + 2) == Some(&'@')) { now.push(c[i]); i += 1; }
                now = now.trim().to_owned();
                (any, i) = (true, i + 2);
            }
            '\'' => {
                any = true;
                i += 1;
                while i < c.len() && c[i] != '\'' { now.push(c[i]); i += 1; }
            }
            '"' => {
                any = true;
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if matches!(c[i], '\\' | '`') && matches!(c.get(i + 1), Some('"' | '$' | '`')) { i += 1; now.push(c[i]); }
                    else if c[i] == '$' && c.get(i + 1) == Some(&'(') {
                        let (from, mut open) = (i + 2, 1usize);
                        i += 2;
                        while i < c.len() && open > 0 { match c[i] { '(' => open += 1, ')' => open -= 1, _ => {} } i += 1; }
                        let inner: String = c[from..i.saturating_sub(1).max(from)].iter().collect();
                        split(&inner, depth + 1, out);
                        now.push_str("$(");
                        now.push_str(&inner);
                        now.push(')');
                        continue;
                    } else { now.push(c[i]); }
                    i += 1;
                }
            }
            // A line carried on, in either shell.
            '\\' | '`' if matches!(next, Some('\n' | '\r')) => { i += 1; if next == Some('\r') && c.get(i + 1) == Some(&'\n') { i += 1; } }
            // A backslash before anything else is part of a Windows path.
            '\\' if matches!(next, Some('"' | '\'' | ' ' | '$' | ';' | '&' | '|' | '(' | ')')) => { now.push(c[i + 1]); i += 1; }
            '#' if now.is_empty() && !any => { while i + 1 < c.len() && c[i + 1] != '\n' { i += 1; } }
            '<' if next == Some('<') && c.get(i + 2) != Some(&'<') => {
                end_word(&mut now, &mut any, &mut drop, &mut words);
                i += 2;
                while matches!(c.get(i), Some('-' | ' ')) { i += 1; }
                let mut mark = String::new();
                while i < c.len() && !c[i].is_whitespace() && !matches!(c[i], ';' | '|' | '&' | ')' | '>') { if !matches!(c[i], '\'' | '"' | '\\') { mark.push(c[i]); } i += 1; }
                here.push_back(mark);
                continue;
            }
            '<' | '>' => {
                if now.chars().all(|d| d.is_ascii_digit()) { now.clear(); any = false; }
                end_word(&mut now, &mut any, &mut drop, &mut words);
                while matches!(c.get(i + 1), Some('<' | '>' | '&')) { i += 1; }
                drop = true;
            }
            '\n' | ';' | '|' | '&' | '(' | ')' | '`' => {
                end_word(&mut now, &mut any, &mut drop, &mut words);
                drop = false;
                simple(&std::mem::take(&mut words), depth, out);
                if ch == '\n' {
                    while let Some(mark) = here.pop_front() {
                        loop {
                            let from = i + 1;
                            if from >= c.len() { break; }
                            let to = c[from..].iter().position(|x| *x == '\n').map_or(c.len(), |n| from + n);
                            i = to;
                            if c[from..to].iter().collect::<String>().trim() == mark || to >= c.len() { break; }
                        }
                    }
                }
            }
            _ if ch.is_whitespace() => end_word(&mut now, &mut any, &mut drop, &mut words),
            _ => now.push(ch),
        }
        i += 1;
    }
    end_word(&mut now, &mut any, &mut drop, &mut words);
    simple(&words, depth, out);
}

fn assigns(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b':')))
}

fn simple(words: &[String], depth: usize, out: &mut Vec<Invoked>) {
    let mut at = 0;
    while let Some(w) = words.get(at) {
        let name = program(w);
        match name.as_str() {
            "do" | "then" | "else" | "if" | "while" | "until" | "!" | "{" | "}" | "try" | "time" | "nohup" | "exec" | "command" | "sudo"
            | "env" | "call" | "winpty" | "stdbuf" | "nice" | "=" | "return" => at += 1,
            "npx" | "bunx" | "pnpx" | "wsl" => { at += 1; while words.get(at).is_some_and(|f| f.starts_with('-')) { at += 1; } }
            "timeout" | "gtimeout" => {
                at += 1;
                while let Some(f) = words.get(at).filter(|f| f.starts_with('-')) { at += if matches!(f.as_str(), "-k" | "-s") { 2 } else { 1 }; }
                at += 1;
            }
            "with-secrets" => match words[at..].iter().position(|x| x == "--") { Some(n) => at += n + 1, None => return },
            "bash" | "sh" | "zsh" | "dash" | "pwsh" | "powershell" | "cmd" => {
                let runs = |f: &String| { let f = f.to_ascii_lowercase(); matches!(f.as_str(), "-c" | "-lc" | "-ic" | "-command" | "/c" | "/s/c") };
                if let Some(n) = words[at + 1..].iter().position(runs) {
                    let rest = &words[at + n + 2..];
                    // `cmd /c` and `pwsh -Command` take the rest of the line; the others take one word.
                    let whole = matches!(name.as_str(), "cmd" | "pwsh" | "powershell") && rest.len() > 1;
                    if whole { simple(rest, depth + 1, out); } else if let Some(one) = rest.first() { split(one, depth + 1, out); }
                }
                return;
            }
            "python" | "python3" | "py" | "uv" => {
                if let Some(n) = words[at..].iter().position(|x| program(x) == "provider_cli.py") { packaged(&words[at + n + 1..], out); }
                return;
            }
            "provider_cli.py" => { packaged(&words[at + 1..], out); return; }
            _ if assigns(w) || (w.starts_with('$') && words.get(at + 1).is_some_and(|x| x == "=")) => at += 1,
            _ => { if let Some(provider) = known(&name) { out.extend(headless(provider, &words[at + 1..])); } return; }
        }
    }
}

fn flag<'a>(words: &'a [String], names: &[&str]) -> Option<&'a str> {
    words.iter().enumerate().find_map(|(i, w)| {
        if names.contains(&w.as_str()) { return Some(words.get(i + 1).map(String::as_str).unwrap_or_default()); }
        w.split_once('=').filter(|(n, _)| n.starts_with("--") && names.contains(n)).map(|(_, v)| v)
    })
}

/// A runner script that names the provider and model itself, and sends only with `--execute`.
fn packaged(words: &[String], out: &mut Vec<Invoked>) {
    let Some(provider) = flag(words, &["--provider"]).and_then(known).filter(|_| words.iter().any(|w| w == "--execute")) else { return };
    let of = |n: &str| flag(words, &[n]).unwrap_or_default().to_owned();
    out.push(Invoked { provider, model: of("--model"), effort: of("--effort"), prompt: String::new() });
}

fn takes_value(provider: &str, flag: &str) -> bool {
    match flag {
        "-m" | "--model" | "--effort" | "--reasoning-effort" | "--output-format" | "--input-format" | "--permission-mode" | "--permission-prompts"
        | "--allowedTools" | "--allowed-tools" | "--disallowedTools" | "--disallowed-tools" | "--tools" | "--add-dir" | "--append-system-prompt"
        | "--system-prompt" | "--system-prompt-file" | "--append-system-prompt-file" | "--max-turns" | "--max-budget-usd" | "--session-id" | "--settings" | "--setting-sources"
        | "--mcp-config" | "--fallback-model" | "--json-schema" | "--agent" | "--agents" | "--cwd" | "-C" | "--cd" | "--config" | "--ask-for-approval"
        | "--profile" | "--output-last-message" | "--output-schema" | "--image" | "--color" | "--prompt-file" | "--approval-mode" | "--mode"
        | "--print-timeout" | "--policy" | "--admin-policy" | "--include-directories" | "--log-file" | "--conversation" | "--project" | "--extensions"
        | "--allow" | "--deny" | "--debug-file" | "--enable" | "--disable" | "--local-provider" | "--format" | "--resume" => true,
        "-c" | "-s" | "--sandbox" | "-a" | "-i" | "-o" | "-p" => provider == "codex" || (flag == "-o" && provider == "gemini"),
        "-r" => provider != "codex",
        "-e" => provider == "gemini",
        _ => false,
    }
}

/// `words` are the arguments of `provider`'s program: what it was asked, when it runs without a screen.
fn headless(provider: &'static str, words: &[String]) -> Option<Invoked> {
    if words.iter().any(|w| matches!(w.as_str(), "--help" | "-h" | "--version" | "-V")) { return None; }
    let print: &[&str] = match provider {
        "claude" | "cursor" => &["-p", "--print"],
        "gemini" | "copilot" => &["-p", "--prompt"],
        "grok" => &["-p", "--single", "--prompt-file", "--prompt-json"],
        "antigravity" => &["-p", "--print", "--prompt"],
        _ => &[],
    };
    let (mut plain, mut printed, mut i) = (Vec::<&str>::new(), None::<&str>, 0);
    while let Some(w) = words.get(i) {
        let (name, given) = w.split_once('=').filter(|_| w.starts_with("--")).map_or((w.as_str(), None), |(n, v)| (n, Some(v)));
        if print.contains(&name) {
            // Claude's and Cursor's -p is a switch: the prompt is a word of its own.
            let own = !matches!(provider, "claude" | "cursor");
            printed = Some(given.or_else(|| words.get(i + 1).filter(|_| own).map(String::as_str)).filter(|_| !name.starts_with("--prompt-")).unwrap_or_default());
            i += if own && given.is_none() { 2 } else { 1 };
            continue;
        }
        if w == "--" { plain.extend(words[i + 1..].iter().map(String::as_str)); break; }
        if w.len() > 1 && w.starts_with('-') { i += if given.is_none() && takes_value(provider, name) { 2 } else { 1 }; continue; }
        plain.push(w);
        i += 1;
    }
    let first = plain.first().copied().unwrap_or_default();
    let prompt = match provider {
        "codex" => match first {
            "exec" | "e" => match plain.get(1).copied().unwrap_or_default() {
                "resume" => plain.get(3).or(plain.get(2)).copied().unwrap_or_default(),
                "review" => plain.get(2).copied().unwrap_or("Review"),
                other => other,
            },
            "review" => plain.get(1).copied().unwrap_or("Review"),
            _ => return None,
        },
        "opencode" => if first == "run" { plain.get(1).copied().unwrap_or_default() } else { return None },
        // With no screen to draw on, Gemini answers a prompt given as plain words too.
        "gemini" if printed.is_none() => match first { "" | "mcp" | "extensions" | "extension" | "skills" | "skill" | "hooks" | "hook" | "gemma" | "models" => return None, _ => first },
        _ => match printed? { "" => first, said => said },
    };
    // A prompt from a file, a variable or another command has no words to show here.
    let literal = !(prompt == "-" || prompt.starts_with('$') || prompt.starts_with('@'));
    let effort = flag(words, &["--effort", "--reasoning-effort"]).map(str::to_owned).or_else(|| words.iter().find_map(|w| w.strip_prefix("model_reasoning_effort=")).map(|v| v.trim_matches('"').to_owned()));
    let model = flag(words, &["-m", "--model"]).map(str::to_owned).or_else(|| words.iter().find_map(|w| w.strip_prefix("model=")).map(|v| v.trim_matches('"').to_owned()));
    let plain_word = |v: Option<String>| v.filter(|v| !v.starts_with(['$', '-'])).unwrap_or_default();
    Some(Invoked { provider, model: plain_word(model), effort: plain_word(effort), prompt: if literal { prompt.to_owned() } else { String::new() } })
}

// ---------------------------------------------------------------------------------------------
// Reading a record

struct Call { id: String, command: String, about: String, invoked: Option<Vec<Invoked>> }
struct Got { call: String, text: String, state: Option<State>, waits: Option<String>, file: Option<PathBuf> }

/// The strings written in a piece of JavaScript: Codex runs its commands from one.
fn literals(code: &str) -> Vec<String> {
    let (c, mut out, mut i): (Vec<char>, Vec<String>, usize) = (code.chars().collect(), Vec::new(), 0);
    while i < c.len() {
        if matches!(c[i], '"' | '\'' | '`') {
            let (quote, mut text) = (c[i], String::new());
            i += 1;
            while i < c.len() && c[i] != quote {
                if c[i] == '\\' && i + 1 < c.len() { i += 1; text.push(match c[i] { 'n' => '\n', 't' => '\t', o => o }); } else { text.push(c[i]); }
                i += 1;
            }
            out.push(text);
        }
        i += 1;
    }
    out
}

fn command_of(input: &Value) -> String {
    ["command", "cmd", "CommandLine", "script"].iter().find_map(|k| input.get(*k)).map(|v| match v {
        Value::Array(parts) => argv(parts),
        other => other.as_str().unwrap_or_default().to_owned(),
    }).unwrap_or_default()
}

/// An argument list as one command line that `split` reads back as the same words.
fn argv(parts: &[Value]) -> String {
    parts.iter().filter_map(Value::as_str).map(|w| if !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./=@,+".contains(&b)) { w.to_owned() } else { format!("'{}'", w.replace('\'', "'\\''")) }).collect::<Vec<_>>().join(" ")
}

fn calls(kind: ProviderKind, v: &Value) -> Vec<Call> {
    let call = |id: &str, input: &Value| Call { id: id.to_owned(), command: command_of(input), about: ["description", "toolSummary", "justification"].iter().map(|k| word(input, k)).find(|t| !t.is_empty()).unwrap_or_default().to_owned(), invoked: None };
    fn list(v: &Value) -> &[Value] { v.as_array().map_or(&[], Vec::as_slice) }
    match kind {
        ProviderKind::Claude => list(&v["message"]["content"]).iter().filter(|p| word(p, "type") == "tool_use").map(|p| call(word(p, "id"), &p["input"])).collect(),
        ProviderKind::Grok => list(&v["tool_calls"]).iter().map(|c| call(word(c, "id"), &arguments(c.get("arguments")))).collect(),
        ProviderKind::Antigravity => list(&v["tool_calls"]).iter().map(|c| {
            let mut input = arguments(["args", "input", "arguments"].iter().find_map(|k| c.get(*k)));
            for val in input.as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
                if let Value::String(s) = val { if let Ok(plain) = serde_json::from_str::<String>(s.trim()) { *s = plain; } }
            }
            call("", &input)
        }).collect(),
        ProviderKind::Codex => {
            let p = &v["payload"];
            if word(v, "type") != "response_item" || !word(p, "type").ends_with("_call") { return Vec::new(); }
            let input = arguments(["arguments", "input", "action"].iter().find_map(|k| p.get(*k)));
            match input.as_str() {
                Some(code) => literals(code).into_iter().filter_map(|command| {
                    let found = invoked(&command);
                    (!found.is_empty()).then(|| Call { id: word(p, "call_id").to_owned(), command, about: String::new(), invoked: Some(found) })
                }).collect(),
                None => vec![call(word(p, "call_id"), &input)],
            }
        }
    }
}

fn number_after(text: &str, mark: &str) -> Option<i64> {
    let rest = text[text.find(mark)? + mark.len()..].trim_start_matches([':', ' ']);
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '-')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}
fn exit_state(text: &str) -> State {
    let head: String = text.chars().take(600).collect::<String>().to_ascii_lowercase();
    let code = ["exited with code", "exit code", "exit:"].iter().find_map(|m| number_after(&head, m));
    if code.is_some_and(|n| n != 0) { State::Failed } else { State::Completed }
}
fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> { let rest = &text[text.find(open)? + open.len()..]; Some(rest[..rest.find(close).unwrap_or(rest.len())].trim()) }
fn file_in(text: &str, mark: &str) -> Option<PathBuf> {
    let line = between(text, mark, "\n")?;
    let path = line.split(". ").next().unwrap_or(line).trim_end_matches('.');
    let path = if cfg!(windows) { path.strip_prefix("file:///") } else { path.strip_prefix("file://") }.unwrap_or(path).replace("%20", " ");
    let path = PathBuf::from(path);
    // A path from a record is read only when it names a file of this computer.
    (path.is_absolute() && !path.to_string_lossy().starts_with("\\\\") && !path.to_string_lossy().starts_with("//")).then_some(path)
}

/// The answers to calls that a line holds. One that only says the command went to the background
/// has no state yet, and says what the word of its end will name.
fn answers(kind: ProviderKind, v: &Value) -> Vec<Got> {
    let got = |call: &str, text: String, failed: bool| {
        let first = first_line(&text, 400);
        let (waits, file) = if first.contains("running in background with ID") {
            (between(&text, "with ID:", ".").map(str::to_owned), file_in(&text, "written to:"))
        } else if text.contains("background task with task id:") {
            (between(&text, "with task id:", "\n").map(str::to_owned), file_in(&text, "logs are available at:"))
        } else if ["running with session ID", "running with cell ID"].iter().any(|m| text.contains(m)) { (Some(String::new()), None) } else { (None, None) };
        let state = if waits.is_some() { None } else if failed { Some(State::Failed) } else { Some(exit_state(&text)) };
        Got { call: call.to_owned(), text, state, waits, file }
    };
    match kind {
        ProviderKind::Claude => v["message"]["content"].as_array().into_iter().flatten().filter(|p| word(p, "type") == "tool_result")
            // Claude says itself whether a command failed, so its output's own words are not read for it.
            .map(|p| { let mut g = got(word(p, "tool_use_id"), words(&p["content"]), p["is_error"] == true); if g.state == Some(State::Failed) && p["is_error"] != true { g.state = Some(State::Completed); } g }).collect(),
        ProviderKind::Grok if word(v, "type") == "tool_result" => vec![got(word(v, "tool_call_id"), words(&v["content"]), false)],
        ProviderKind::Codex if word(v, "type") == "response_item" && word(&v["payload"], "type").ends_with("_call_output") => {
            let p = &v["payload"];
            vec![got(word(p, "call_id"), match &p["output"] { Value::Object(m) if m.contains_key("content") => words(&m["content"]), o => words(o) }, false)]
        }
        _ => Vec::new(),
    }
}

fn tail(text: &str, most: usize) -> String {
    let n = text.chars().count();
    if n <= most { return text.to_owned(); }
    format!("(Only the last {most} characters are shown.)\n{}", text.chars().skip(n - most).collect::<String>())
}

/// The runs in one record, read on from where the last look ended.
#[derive(Default)]
pub(crate) struct Runs { offset: u64, pub list: Vec<Run>, queue: Vec<(u64, Vec<usize>)> }

impl Runs {
    pub fn advance(&mut self, kind: ProviderKind, path: &Path, most: u64) {
        let Ok(len) = fs::metadata(path).map(|m| m.len()) else { return };
        if len < self.offset { *self = Self::default(); }
        if len == self.offset { return; }
        let Ok(mut file) = File::open(path) else { return };
        let from = if self.offset == 0 { len.saturating_sub(most) } else { self.offset };
        // A forked thread's record begins with its parent's, whose runs are not its own.
        let from = if self.offset == 0 { from.max(crate::agents::own_start(kind, &mut file, len)) } else { from };
        if let Ok(read) = lines(&mut file, from, len, |_, bytes| { self.take(kind, bytes); true }) { self.offset = read; }
    }

    fn wanted(&self, kind: ProviderKind, bytes: &[u8]) -> bool {
        let marked = match kind {
            ProviderKind::Claude => contains(bytes, "\"tool_use\""),
            ProviderKind::Codex => contains(bytes, "_call\"") || contains(bytes, "CommandExecution") || contains(bytes, "exec_command_end"),
            ProviderKind::Grok | ProviderKind::Antigravity => contains(bytes, "tool_calls"),
        };
        (marked && NAMES.iter().any(|n| contains(bytes, n))) || !self.queue.is_empty()
            || self.list.iter().any(|r| r.state == State::Running && ((!r.call.is_empty() && contains(bytes, &r.call)) || r.waits.as_deref().is_some_and(|w| !w.is_empty() && contains(bytes, w))))
    }

    fn take(&mut self, kind: ProviderKind, bytes: &[u8]) {
        if !self.wanted(kind, bytes) { return; }
        let Ok(v) = serde_json::from_slice::<Value>(bytes) else { return };
        let at = time(&v);
        if kind == ProviderKind::Codex { self.codex_item(&v, at); }
        let made = calls(kind, &v);
        // Antigravity names no call in its answers: call k of step n is answered by step n + 1 + k.
        let step = v["step_index"].as_u64();
        for (k, call) in made.iter().enumerate() {
            let from = self.list.len();
            self.add(call, at);
            if let Some(step) = step.filter(|_| self.list.len() > from) { self.queue.push((step + 1 + k as u64, (from..self.list.len()).collect())); }
        }
        if kind == ProviderKind::Antigravity {
            if let Some(i) = self.queue.iter().position(|(s, _)| Some(*s) == step) { let (_, of) = self.queue.remove(i); self.agy_answer(&v, at, &of); return; }
        }
        for g in answers(kind, &v) {
            for r in self.list.iter_mut().filter(|r| r.state == State::Running && r.call == g.call) { r.settle(&g, at); }
        }
        self.heard(&v, at);
    }

    fn add(&mut self, call: &Call, at: Option<u64>) {
        let parsed = call.invoked.as_deref().map(std::borrow::Cow::Borrowed).unwrap_or_else(|| std::borrow::Cow::Owned(invoked(&call.command)));
        for asked in parsed.into_owned() {
            if self.list.len() >= MOST_RUNS { return; }
            let title = [first_line(&asked.prompt, 160), first_line(&call.about, 160)].into_iter().find(|t| !t.is_empty()).unwrap_or_else(|| format!("Asked {}", if asked.model.is_empty() { asked.provider } else { &asked.model }));
            let n = self.list.iter().filter(|r| r.call == call.id).count();
            let id = if call.id.is_empty() { format!("cli-{}-{}", at.unwrap_or_default(), self.list.len()) } else { format!("cli-{}{}", call.id, if n > 0 { format!("-{n}") } else { String::new() }) };
            self.list.push(Run { id, asked, title, command: tail(&call.command, COMMAND), output: String::new(), state: State::Running, started: at, ended: None, file: None, call: call.id.clone(), waits: None, item: false });
        }
    }

    /// Codex says itself which commands it ran, when each has ended.
    fn codex_item(&mut self, v: &Value, at: Option<u64>) {
        let p = &v["payload"];
        if word(v, "type") != "event_msg" { return; }
        let item = match word(p, "type") { "item_completed" if word(&p["item"], "type") == "CommandExecution" => &p["item"], "exec_command_end" => p, _ => return };
        let command = command_of(item);
        let took = item["duration"]["secs"].as_u64().unwrap_or_default();
        for asked in invoked(&command) {
            let state = match (word(item, "status"), item["exit_code"].as_i64()) { ("declined", _) => State::Interrupted, (_, Some(n)) if n != 0 => State::Failed, ("failed", _) => State::Failed, _ => State::Completed };
            let known = self.list.iter().position(|r| !r.item && r.asked == asked);
            let i = known.unwrap_or_else(|| {
                let id = [word(item, "id"), word(item, "call_id")].into_iter().find(|i| !i.is_empty()).unwrap_or_default().to_owned();
                self.add(&Call { id, command: command.clone(), about: String::new(), invoked: Some(vec![asked]) }, at.map(|at| at.saturating_sub(took)));
                self.list.len() - 1
            });
            let r = &mut self.list[i];
            (r.state, r.ended, r.item, r.waits) = (state, at, true, None);
            if !word(item, "aggregated_output").is_empty() { r.output = tail(word(item, "aggregated_output"), OUTPUT); }
        }
    }

    fn agy_answer(&mut self, v: &Value, at: Option<u64>, of: &[usize]) {
        let text = words(&v["content"]);
        let waits = between(&text, "with task id:", "\n").filter(|_| word(v, "status") == "RUNNING").map(str::to_owned);
        let state = if waits.is_some() { None } else if word(v, "status") == "ERROR" || v["exit_code"].as_i64().is_some_and(|n| n != 0) { Some(State::Failed) } else { Some(exit_state(&text)) };
        let g = Got { call: String::new(), file: waits.as_ref().and_then(|_| file_in(&text, "logs are available at:")), text, state, waits };
        for &i in of { if let Some(r) = self.list.get_mut(i) { r.settle(&g, at); } }
    }

    /// The word that a command in the background has ended names the command, wherever it stands.
    fn heard(&mut self, v: &Value, at: Option<u64>) {
        if !self.list.iter().any(|r| r.state == State::Running && r.waits.as_deref().is_some_and(|w| !w.is_empty())) { return; }
        let text = match (&v["message"]["content"], &v["content"]) { (Value::Null, Value::Null) => v.to_string(), (Value::Null, c) | (c, _) => words(c) };
        for r in self.list.iter_mut().filter(|r| r.state == State::Running) {
            let Some(name) = r.waits.as_deref().filter(|w| !w.is_empty() && text.contains(*w)) else { continue };
            // Only what is said from the name on is about this command.
            let about = text[text.find(name).unwrap_or(0)..].chars().take(1200).collect::<String>().to_ascii_lowercase();
            let said = between(&about, "<status>", "</status>").unwrap_or(&about);
            let state = if said.contains("killed") || said.contains("cancel") || said.contains("stopped") { State::Interrupted }
                else if said.contains("failed") { State::Failed }
                else if said.contains("exited with code") { exit_state(said) }
                else if said.contains("completed") || said.contains("finished") { State::Completed } else { continue };
            (r.state, r.ended, r.waits) = (state, at, None);
        }
    }
}

impl Run {
    /// A run known only by its process. What it said went to whatever started it.
    pub fn seen(p: &crate::procs::Proc) -> Option<Self> {
        let asked = crate::procs::asked(&p.program, &p.command)?;
        let title = Some(first_line(&asked.prompt, 160)).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("Asked {}", if asked.model.is_empty() { asked.provider } else { &asked.model }));
        let state = match (p.state, p.exit) { ("running", _) => State::Running, ("ended", None | Some(0)) => State::Completed, ("ended", _) => State::Failed, _ => State::Interrupted };
        let output = if p.state == "running" { String::new() } else { format!("Started by a script or another program, which got its answer.{}", p.exit.map_or_else(String::new, |n| format!(" It ended with exit code {n}."))) };
        Some(Self { id: format!("proc-{}", p.id), asked, title, command: p.command.clone(), output, state, started: Some(p.started / 1000), ended: p.ended.map(|e| e / 1000), file: None, call: String::new(), waits: None, item: false })
    }
    fn settle(&mut self, g: &Got, at: Option<u64>) {
        if g.file.is_some() { self.file.clone_from(&g.file); }
        if let Some(state) = g.state { (self.state, self.ended, self.waits) = (state, at, None); } else { self.waits.clone_from(&g.waits); }
        if g.state.is_some() { self.output = tail(&g.text, OUTPUT); }
    }
    /// Its state as the board shows it: `live` and `going` say whether its task's session, and the
    /// agent that ran it, are still at work.
    pub fn now(&self, live: bool, going: bool, now: u64) -> State {
        if self.state != State::Running { return self.state; }
        if !live || (!going && self.waits.is_none()) { return State::Interrupted; }
        let wrote = self.file.as_ref().and_then(|p| fs::metadata(p).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
        let heard = wrote.max(self.started);
        if self.waits.is_some() && heard.is_some_and(|at| now.saturating_sub(at) >= crate::agents::QUIET) { State::Quiet } else { State::Running }
    }
    /// What it wrote: its answer in the record, or the end of the file its output goes to.
    pub fn said(&self) -> String {
        let Some(mut file) = self.file.as_ref().filter(|p| p.is_file()).and_then(|p| File::open(p).ok()) else { return self.output.clone() };
        let len = file.metadata().map(|m| m.len()).unwrap_or_default();
        let mut bytes = Vec::new();
        let most = (OUTPUT * 4) as u64;
        if file.seek(SeekFrom::Start(len.saturating_sub(most))).is_err() || file.take(most).read_to_end(&mut bytes).is_err() || bytes.is_empty() { return self.output.clone(); }
        tail(String::from_utf8_lossy(&bytes).trim_start_matches('\u{fffd}'), OUTPUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(command: &str) -> Vec<(&'static str, String, String)> { invoked(command).into_iter().map(|i| (i.provider, i.model, i.prompt)).collect() }

    #[test]
    fn a_command_line_that_asks_a_provider_is_known_in_any_shell() {
        let one = |c: &str, p: &'static str, m: &str, said: &str| assert_eq!(asks(c), [(p, m.to_owned(), said.to_owned())], "{c}");
        one("codex exec -m gpt-6.2-sol -c model_reasoning_effort=high 'Is this right?'", "codex", "gpt-6.2-sol", "Is this right?");
        one("cd /x && timeout 600 claude -p --model opus \"Look at a; then b\" 2>&1 | tee out.txt", "claude", "opus", "Look at a; then b");
        one("& \"C:\\Program Files\\x\\grok.exe\" -m grok-4.7 -p 'hi' > out.txt", "grok", "grok-4.7", "hi");
        one("$answer = agy --model gemini-4-neon --print 'hi'", "antigravity", "gemini-4-neon", "hi");
        one("OUT=\"$(gemini -m pro -p 'hi')\"; echo done", "gemini", "pro", "hi");
        one("cat <<'EOF' | codex exec -\nclaude -p no\nEOF\necho codex exec", "codex", "", "");
        one("bash -lc \"npx -y @openai/codex exec 'hi'\"", "codex", "", "hi");
        one("python C:/x/provider_cli.py --provider agy --model m --prompt-file p.md --execute", "antigravity", "m", "");
        one("codex exec `\n  --model m `\n  'hi'", "codex", "m", "hi");
    }

    #[test]
    fn a_command_that_only_names_a_provider_is_no_run() {
        for c in ["codex --version", "claude --help", "claude mcp list", "grok models", "echo 'codex exec hi'", "rg 'claude -p' src", "gemini mcp list",
            "ls ~/.codex", "git commit -m 'codex exec'", "entomatica add --provider codex --model m T", "python provider_cli.py --provider codex --model m", "# codex exec hi"] {
            assert_eq!(asks(c), [], "{c}");
        }
    }
}
