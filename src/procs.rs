//! Every process a task's session started, and those started in turn: a record on disk that a client
//! can read while the session runs and after it.
//!
//! Made to cost next to nothing. The program that already lives beside a session (its holder, the
//! wrapper in Claude's panel, the owner in the other panels) waits for word of a start or an end and
//! writes one short line for it. On Windows that word comes from a job object, so nothing is polled
//! and an idle session takes no processor time. Linux gives an ordinary user no such word, so there
//! the session's own tree, and only that, is looked at now and then, less often while nothing changes.
//! What a process is doing is worked out by the reader, never by the recorder.
//!
//! A panel's server runs several conversations. There a process belongs to a task when it runs a
//! command that the task's own conversation asked for. What cannot be told apart is marked `shared`.
use crate::board::Board;
use crate::{program, vault};
use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
#[path = "procs_windows.rs"]
mod os;
#[cfg(not(windows))]
#[path = "procs_unix.rs"]
mod os;

/// The most characters of a command line that are kept, and the size at which a record starts anew.
const COMMAND: usize = 2000;
const MOST_FILE: u64 = 4 << 20;
/// How long after a panel's conversation asked for a command its process is looked for.
const LOOKS: [u64; 4] = [30, 150, 600, 2000];

pub(crate) fn record(state_dir: &Path, task: u32, attempt: u32) -> PathBuf { state_dir.join("processes").join(format!("{task}-{attempt}.jsonl")) }
fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }

// ---------------------------------------------------------------------------------------------
// Recording

struct Book { path: PathBuf, file: Option<File>, size: u64, head: Value }

impl Book {
    fn open(path: PathBuf, head: Value) -> Option<Self> {
        fs::create_dir_all(path.parent()?).ok()?;
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
        let file = options.open(&path).ok()?;
        let size = file.metadata().map_or(0, |m| m.len());
        let mut book = Self { path, file: Some(file), size, head };
        let head = book.head.clone();
        book.write(&head);
        Some(book)
    }
    /// A failed write ends the record, never the session.
    fn write(&mut self, line: &Value) {
        let text = format!("{line}\n");
        self.size += text.len() as u64;
        if self.file.as_mut().is_some_and(|f| f.write_all(text.as_bytes()).is_err()) { self.file = None; }
    }
}

struct Row { id: String, kept: os::Kept, line: Value }

struct Recorder { book: Book, live: BTreeMap<u32, Row>, ids: HashMap<u32, (String, u64)>, apart: HashMap<u32, u64>, root: u32, shared: bool }

/// Secrets are hidden before it is cut, so that a cut never leaves half of one that no longer looks like one.
fn kept_command(command: &str) -> String { vault::redact_display(command).chars().take(COMMAND).collect() }

/// Whether a process is the board's own help or the system's, which would only be noise.
fn own_help(name: &str, command: &str) -> bool {
    matches!(name, "conhost" | "openconsole" | "crashpad_handler" | "crashpad-handler" | "werfault")
        || (name.starts_with("entomatica") && command.trim_end().rsplit([' ', '"']).any(|w| w == "hook"))
}
fn base(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
    name.strip_suffix(".exe").map(str::to_owned).unwrap_or(name)
}

impl Recorder {
    /// Takes up `pid`, started by `parent`. False when it is not to be followed.
    fn begin(&mut self, pid: u32, parent: Option<u32>, shared: bool) -> bool {
        if pid == 0 || pid == std::process::id() { return false; }
        let Some(kept) = os::Kept::open(pid) else { return false };
        let start = kept.start();
        if self.live.get(&pid).is_some_and(|r| r.kept.start() == start) { if !shared { self.claim(pid); } return true; }
        if self.live.contains_key(&pid) { self.end(pid); }
        let parent = parent.or_else(|| kept.parent());
        // Below another task's session everything is that task's own.
        if parent.and_then(|p| self.apart.get(&p)).is_some_and(|s| *s <= start) { self.apart.insert(pid, start); return false; }
        // A number passes on to new processes: one older than its parent is a child of whoever had the number before.
        if parent.and_then(|p| self.ids.get(&p)).is_some_and(|(_, s)| *s > start) { return false; }
        let (path, command) = kept.facts();
        let name = base(&path);
        if own_help(&name, &command) { return false; }
        if name.starts_with("entomatica") && command.trim_end().ends_with("__hold") { self.apart.insert(pid, start); }
        let of = parent.and_then(|p| self.ids.get(&p)).filter(|(_, s)| *s <= start).map(|(id, _)| id.clone());
        let id = format!("{pid}-{start}");
        let mut line = json!({ "e": "start", "id": id, "pid": pid, "name": name, "cmd": kept_command(&command), "at": kept.started_ms() });
        if let Some(of) = of { line["of"] = json!(of); }
        if shared { line["shared"] = json!(true); }
        self.say(&line);
        self.ids.insert(pid, (id.clone(), start));
        self.live.insert(pid, Row { id, kept, line });
        true
    }
    /// On Linux a new process is a copy of its parent until it becomes the program it was started for,
    /// under the same number. One just started is read again, and its line written again if it changed.
    #[cfg(not(windows))]
    fn renew(&mut self) {
        let now = now_ms();
        let young: Vec<u32> = self.live.iter().filter(|(_, r)| r.kept.started_ms() + 5000 > now).map(|(p, _)| *p).collect();
        for pid in young {
            let Some(row) = self.live.get_mut(&pid) else { continue };
            let (path, command) = row.kept.facts();
            // It is ending, or is between the two.
            if command.is_empty() { continue; }
            let (name, kept) = (base(&path), kept_command(&command));
            if row.line["name"] == name.as_str() && row.line["cmd"] == kept.as_str() { continue; }
            if own_help(&name, &command) {
                let line = json!({ "e": "drop", "id": row.id });
                self.live.remove(&pid);
                self.say(&line);
                continue;
            }
            if name.starts_with("entomatica") && command.trim_end().ends_with("__hold") { self.apart.insert(pid, row.kept.start()); }
            row.line["name"] = json!(name);
            row.line["cmd"] = json!(kept);
            let line = row.line.clone();
            self.say(&line);
        }
    }
    fn is_shared(&self, pid: u32) -> bool { self.live.get(&pid).is_some_and(|r| r.line["shared"] == true) }
    /// One that ran before it could be told whose it is turns out to be this task's: its line is written again.
    fn claim(&mut self, pid: u32) {
        if !self.is_shared(pid) { return; }
        let Some(row) = self.live.get_mut(&pid) else { return };
        if let Some(line) = row.line.as_object_mut() { line.remove("shared"); }
        let line = row.line.clone();
        self.say(&line);
    }
    fn end(&mut self, pid: u32) {
        let Some(row) = self.live.remove(&pid) else { return };
        let mut line = json!({ "e": "end", "id": row.id, "at": now_ms() });
        if let Some(code) = row.kept.exit() { line["exit"] = json!(code); }
        self.say(&line);
    }
    /// Ends what has gone without a word.
    fn sweep(&mut self) {
        let gone: Vec<u32> = self.live.iter().filter(|(_, r)| r.kept.gone()).map(|(p, _)| *p).collect();
        for pid in gone { self.end(pid); }
    }
    fn say(&mut self, line: &Value) {
        if self.book.size > MOST_FILE { self.anew(); }
        self.book.write(line);
    }
    /// A long record starts anew with what still runs. The one before it is kept beside it.
    fn anew(&mut self) {
        self.book.file = None;
        let _ = fs::rename(&self.book.path, self.book.path.with_extension("old.jsonl"));
        let mut head = self.book.head.clone();
        head["again"] = json!(true);
        if let Some(mut book) = Book::open(self.book.path.clone(), head) {
            for row in self.live.values() { book.write(&row.line); }
            self.book = book;
        }
        self.ids.retain(|pid, _| self.live.contains_key(pid) || *pid == self.root);
    }
}

pub(crate) enum Word { Asked(String), Stop }

/// Ends the recording when it is dropped. What still runs then is left running, and the record says so.
pub(crate) struct Watching { tell: os::Teller, thread: Option<std::thread::JoinHandle<()>> }

impl Watching {
    /// A command that the task's own conversation asked its panel's server for.
    pub(crate) fn asked(&self, command: &str) { if norm(command).len() > 3 { self.tell.send(Word::Asked(command.to_owned())); } }
}
impl Drop for Watching {
    fn drop(&mut self) { self.tell.send(Word::Stop); if let Some(t) = self.thread.take() { let _ = t.join(); } }
}

/// Records what `root` starts. `shared`: `root` is a panel's server, which other tasks may use too.
/// Never fails a session: with no record there is only no record.
pub(crate) fn watch(db: &Board, task: u32, attempt: u32, root: u32, shared: bool) -> Option<Watching> {
    if root == 0 { return None; }
    let me = std::process::id();
    let head = json!({ "e": "watch", "v": 1, "task": task, "attempt": attempt, "by": me, "since": program::process_start(me), "root": root, "shared": shared, "at": now_ms() });
    let book = Book::open(record(db.state_dir(), task, attempt), head)?;
    let recorder = Recorder { book, live: BTreeMap::new(), ids: HashMap::new(), apart: HashMap::new(), root, shared };
    let (tell, ear) = os::channel()?;
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let thread = std::thread::Builder::new().name("processes".into()).stack_size(256 << 10).spawn(move || os::run(recorder, ear, ready_tx)).ok()?;
    let _ = ready_rx.recv();
    Some(Watching { tell, thread: Some(thread) })
}

/// The server of Antigravity's panel. The window started it, as it started this program.
pub(crate) fn panel_server() -> Option<u32> {
    os::children(program::parent_id()?).into_iter().find(|pid| os::Kept::open(*pid).is_some_and(|k| base(&k.facts().0).starts_with("language_server")))
}

/// Letters and digits alone, so that a command is known again whatever a shell did to its quotes.
fn norm(text: &str) -> String { text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).take(4000).collect() }

/// Every command named in a message from a panel's server, at any depth.
pub(crate) fn commands_in(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => for (k, v) in m {
            match v {
                Value::String(s) if matches!(k.as_str(), "command" | "cmd" | "CommandLine") => out.push(s.clone()),
                Value::Array(a) if k == "command" && a.iter().all(Value::is_string) => out.extend(a.last().and_then(Value::as_str).map(str::to_owned)),
                _ => commands_in(v, out),
            }
        },
        Value::Array(a) => for v in a { commands_in(v, out); },
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Reading

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Proc {
    pub id: String, pub parent: Option<String>, pub pid: u32, pub program: String, pub kind: &'static str, pub doing: String,
    pub command: String, pub state: &'static str, pub started: u64, pub ended: Option<u64>, pub exit: Option<i32>, pub shared: bool,
}

/// One record, read on from where the last look ended.
#[derive(Default)]
pub(crate) struct Reader { offset: u64, pub watched: bool, pub shared: bool, pub root: String, root_pid: u32, by: Option<(u32, u64)>, pub all: BTreeMap<String, Proc>, changed: HashSet<String> }

impl Reader {
    /// Whether anything changed. Costs one look at the file's length when nothing did.
    pub fn advance(&mut self, path: &Path) -> bool {
        let len = fs::metadata(path).map_or(0, |m| m.len());
        if len < self.offset { *self = Self::default(); }
        if len > self.offset {
            let mut bytes = Vec::new();
            let read = File::open(path).and_then(|mut f| { f.seek(SeekFrom::Start(self.offset))?; f.take(len - self.offset).read_to_end(&mut bytes) });
            if read.is_ok() {
                let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
                self.offset += whole as u64;
                for line in bytes[..whole].split(|b| *b == b'\n') { if let Ok(v) = serde_json::from_slice::<Value>(line) { self.take(&v); } }
            }
        }
        // A recorder that was ended by force said nothing of what ended after it.
        if self.all.values().any(|p| p.state == "running")
            && !self.by.is_some_and(|(pid, start)| program::process_start(pid) == Some(start))
        {
            for p in self.all.values_mut().filter(|p| p.state == "running") {
                let start = p.id.split_once('-').and_then(|(_, s)| s.parse().ok());
                if start.is_none() || program::process_start(p.pid) != start { p.state = "unknown"; self.changed.insert(p.id.clone()); }
            }
        }
        !self.changed.is_empty()
    }
    pub fn news(&mut self) -> HashSet<String> { std::mem::take(&mut self.changed) }
    fn take(&mut self, v: &Value) {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        match v["e"].as_str() {
            Some("watch") => {
                self.watched = true;
                self.shared = v["shared"] == true;
                self.root_pid = v["root"].as_u64().unwrap_or_default() as u32;
                self.by = v["by"].as_u64().zip(v["since"].as_u64()).map(|(p, s)| (p as u32, s));
            }
            Some("start") => {
                let (id, pid, name, command) = (text("id"), v["pid"].as_u64().unwrap_or_default() as u32, text("name"), text("cmd"));
                if pid == self.root_pid { self.root.clone_from(&id); }
                let (kind, doing) = doing(&name, &command);
                self.changed.insert(id.clone());
                self.all.insert(id.clone(), Proc { id, parent: v["of"].as_str().map(str::to_owned), pid, program: name, kind, doing, command, state: "running", started: v["at"].as_u64().unwrap_or_default(), ended: None, exit: None, shared: v["shared"] == true });
            }
            Some("drop") => { let id = text("id"); self.all.remove(&id); self.changed.insert(id); }
            Some("end") => if let Some(p) = self.all.get_mut(v["id"].as_str().unwrap_or_default()) {
                (p.state, p.ended, p.exit) = ("ended", v["at"].as_u64(), v["exit"].as_i64().map(|n| n as i32));
                self.changed.insert(p.id.clone());
            },
            _ => {}
        }
    }
    /// The provider programs that ran without the session's own record naming them: one a script
    /// started, for example. Only the first of a chain, as `npx` starts `node`, which starts the program.
    pub fn asking(&self) -> impl Iterator<Item = &Proc> {
        self.all.values().filter(|p| p.kind == "asks" && !p.shared && p.id != self.root && {
            let (mut at, mut hops) = (p.parent.as_deref(), 0);
            loop {
                match at.and_then(|id| self.all.get(id)) {
                    Some(above) if above.kind == "asks" && above.id != self.root => break false,
                    Some(above) if hops < 64 => { at = above.parent.as_deref(); hops += 1; }
                    _ => break true,
                }
            }
        })
    }
}

/// Whether a run named in the session's record is the same as this process.
pub(crate) fn same_run(p: &Proc, provider: &str, started: Option<u64>, ended: Option<u64>) -> bool {
    let at = p.started / 1000;
    provider == asked(&p.program, &p.command).map_or("", |a| a.provider) && started.is_none_or(|s| s <= at + 3) && ended.is_none_or(|e| at <= e + 3)
}

pub(crate) fn asked(name: &str, command: &str) -> Option<crate::cli_runs::Invoked> {
    // A shell or a script runner that names a provider's program starts it as a process of its own.
    if is_shell(name) { return None; }
    crate::cli_runs::invoked(command).into_iter().next().or_else(|| {
        // `node …/codex.js exec …`: the script is the program.
        if !matches!(name, "node" | "bun" | "deno") { return None; }
        let words = words(command);
        let script = words.get(1)?.replace('\\', "/").to_ascii_lowercase();
        let program = [("@openai/codex", "codex"), ("claude-code", "claude"), ("gemini-cli", "gemini"), ("@github/copilot", "copilot"), ("opencode", "opencode")].iter().find(|(part, _)| script.contains(part))?.1;
        let line = std::iter::once(program.to_owned()).chain(words[2..].iter().map(|w| format!("'{}'", w.replace('\'', "\u{2019}")))).collect::<Vec<_>>().join(" ");
        crate::cli_runs::invoked(&line).into_iter().next()
    })
}

fn is_shell(name: &str) -> bool { matches!(name, "bash" | "sh" | "zsh" | "dash" | "fish" | "pwsh" | "powershell" | "cmd") }

fn words(line: &str) -> Vec<String> {
    let (mut out, mut now, mut quote, mut any) = (Vec::new(), String::new(), None::<char>, false);
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => now.push(c),
            None if c == '"' || c == '\'' => { quote = Some(c); any = true; }
            None if c.is_whitespace() => if any || !now.is_empty() { out.push(std::mem::take(&mut now)); any = false; },
            None => now.push(c),
        }
    }
    if any || !now.is_empty() { out.push(now); }
    out
}

/// What a shell was told to run, without what the provider wraps around it.
fn script(command: &str) -> Option<String> {
    let low = command.to_ascii_lowercase();
    let at = [" -command ", " -c ", " -lc ", " -ic ", " /c ", " /s /c "].iter().filter_map(|f| low.find(f).map(|n| n + f.len())).min()?;
    let text = command.get(at..)?.trim();
    // Claude Code runs `… && eval 'the command' …`. Also accept `\u{2019}` when a mixed-quote
    // argv word was formatted by `procs_unix::format_cmdline`.
    let text = text.find("eval ").and_then(|n| {
        let rest = text[n + 5..].trim_start();
        let q = rest.chars().next().filter(|c| matches!(c, '\'' | '"' | '\u{2019}'))?;
        let rest = &rest[q.len_utf8()..];
        let end = rest.rfind(&format!("{q} ")).or_else(|| rest.rfind(q)).unwrap_or(rest.len());
        Some(&rest[..end])
    }).unwrap_or(text);
    let text = text.trim();
    // One pair of quotes around all of it is the caller's, not the command's.
    let unwrapped = ['"', '\'', '\u{2019}'].iter().find_map(|q| text.strip_prefix(*q)?.strip_suffix(*q)).unwrap_or(text).trim();
    Some(unwrapped.to_owned())
}

/// What kind of work a process is, and that in a few words.
pub(crate) fn doing(name: &str, command: &str) -> (&'static str, String) {
    let clip = |s: &str| crate::agents::first_line(s, 140);
    if name.starts_with("entomatica") && command.trim_end().ends_with("__hold") { return ("session", "Runs another task's session".into()); }
    if let Some(a) = asked(name, command) {
        let who = if a.model.is_empty() { a.provider.to_owned() } else { format!("{} ({})", a.provider, a.model) };
        return ("asks", clip(&if a.prompt.is_empty() { format!("Asks {who}") } else { format!("Asks {who}: {}", a.prompt) }));
    }
    if is_shell(name) { return ("shell", script(command).filter(|s| !s.is_empty()).map_or_else(|| "A shell".to_owned(), |s| clip(&s))); }
    let words = words(command);
    let rest: Vec<&str> = words.iter().skip(1).map(String::as_str).collect();
    // `node …/node_modules/vitest/vitest.mjs run` is known by the script's name.
    let mut tool = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.').to_owned();
    let mut args = &rest[..];
    if matches!(tool.as_str(), "node" | "python" | "pythonw" | "py" | "bun" | "deno" | "ruby" | "uv" | "uvx" | "npx") {
        while let Some((first, more)) = args.split_first() {
            if matches!(*first, "-m" | "run" | "exec") { args = more; continue; }
            if first.starts_with('-') { args = more; continue; }
            let own = base(first);
            tool = own.split_once('.').map_or(own.clone(), |(a, _)| a.to_owned());
            if matches!(tool.as_str(), "npm-cli" | "npx-cli" | "pnpm" | "yarn") { tool = tool.trim_end_matches("-cli").to_owned(); }
            args = more;
            break;
        }
    }
    let has = |w: &str| args.contains(&w);
    let first = args.iter().find(|a| !a.starts_with('-') && !a.starts_with('+')).copied().unwrap_or_default();
    let low = command.to_ascii_lowercase();
    let kind = match tool.as_str() {
        "git" | "gh" => "git",
        "pytest" | "jest" | "vitest" | "mocha" | "ctest" | "nextest" => "test",
        "cargo" | "go" | "dotnet" | "npm" | "pnpm" | "yarn" | "bun" | "make" | "gradle" | "mvn" if matches!(first, "test" | "t" | "nextest") || args.iter().any(|a| a.starts_with("test:")) => "test",
        "node" if has("--test") || rest.contains(&"--test") => "test",
        "cargo" | "go" | "dotnet" | "npm" | "pnpm" | "yarn" | "bun" if matches!(first, "install" | "i" | "ci" | "add" | "get" | "restore") => "install",
        "npm" | "pnpm" | "yarn" | "bun" if has("dev") || has("start") || has("serve") => "server",
        "pip" | "uv" | "winget" | "apt" | "apt-get" | "brew" => "install",
        "cargo" | "go" | "dotnet" | "make" | "gradle" | "mvn" | "rustc" | "tsc" | "cl" | "link" | "gcc" | "cc" | "clang" | "ninja" | "cmake" | "msbuild" | "esbuild" | "webpack" | "rollup" | "npm" | "pnpm" | "yarn" => "build",
        "vite" | "uvicorn" | "gunicorn" | "nginx" | "http" | "http-server" | "serve" | "next" | "flask" | "caddy" => "server",
        "chrome" | "msedge" | "firefox" | "chromium" | "headless_shell" | "chrome-headless-shell" => "browser",
        "rg" | "grep" | "find" | "fd" | "findstr" | "ag" => "search",
        "codex" | "claude" | "gemini" | "grok" | "agy" | "copilot" | "opencode" | "cursor-agent" => "provider",
        _ if low.contains("mcp") => "mcp",
        _ if rest.contains(&"--test") => "test",
        _ if tool != name => "script",
        _ => "other",
    };
    // The program's name, not its whole path, and what it was given.
    let shown = clip(&std::iter::once(tool.as_str()).chain(args.iter().copied()).collect::<Vec<_>>().join(" "));
    let lead = match kind { "test" => "Runs tests: ", "build" => "Builds: ", "server" => "Serves: ", "install" => "Installs: ", "mcp" => "Tool server: ", "browser" => return (kind, format!("Browser: {tool}")), "search" => "Searches: ", "provider" => "Runs ", _ => "" };
    (kind, format!("{lead}{shown}"))
}

/// The rows a client is sent: all that run, and the newest of those that ended.
pub(crate) struct Shown { reader: Reader, path: PathBuf, sent: HashMap<String, Proc> }

const MOST_ENDED: usize = 200;

impl Shown {
    pub fn new(path: PathBuf) -> Self { Self { reader: Reader::default(), path, sent: HashMap::new() } }
    pub fn is(&self, path: &Path) -> bool { self.path == path }
    pub fn line(&mut self, task: u32, whole: bool) -> Option<Value> {
        let changed = self.reader.advance(&self.path);
        if !changed && !whole { return None; }
        self.reader.news();
        let all = &self.reader.all;
        let mut ended: Vec<&Proc> = all.values().filter(|p| p.state != "running").collect();
        ended.sort_unstable_by_key(|p| std::cmp::Reverse(p.ended.unwrap_or(p.started)));
        let hidden = ended.len().saturating_sub(MOST_ENDED);
        ended.truncate(MOST_ENDED);
        let now: HashMap<String, Proc> = all.values().filter(|p| p.state == "running").chain(ended).map(|p| (p.id.clone(), { let mut p = p.clone(); if p.command.chars().count() > 600 { p.command = crate::util::text::clip_chars(&p.command, 600); } p })).collect();
        let news: Vec<&Proc> = now.iter().filter(|(id, p)| whole || self.sent.get(*id) != Some(p)).map(|(_, p)| p).collect();
        let gone: Vec<&String> = self.sent.keys().filter(|id| !whole && !now.contains_key(*id)).collect();
        let line = json!({ "id": task, "reset": whole, "watched": self.reader.watched, "shared": self.reader.shared, "hidden": hidden, "processes": news, "gone": gone });
        self.sent = now;
        Some(line)
    }
}

/// `processes ID`: the tree as text, or every row as JSON.
pub(crate) fn told(db: &Board, id: u32, all: bool, as_json: bool) -> Result<String> {
    let mut reader = Reader::default();
    reader.advance(&db.processes(id));
    let mut rows: Vec<&Proc> = reader.all.values().filter(|p| all || p.state == "running").collect();
    rows.sort_by_key(|p| (p.started, p.pid));
    if as_json { return Ok(serde_json::to_string(&json!({ "task": id, "watched": reader.watched, "shared": reader.shared, "processes": rows }))? + "\n"); }
    if !reader.watched { return Ok(format!("No processes were recorded for task #{id}: it has not run, or it ran on a version without this record\n")); }
    if rows.is_empty() { return Ok(format!("Nothing that task #{id} started is running{}\n", if reader.all.is_empty() { "" } else { ". Add --all for what has ended" })); }
    let shown: HashSet<&str> = rows.iter().map(|p| p.id.as_str()).collect();
    let above = |p: &Proc| { let (mut at, mut hops) = (p.parent.as_deref(), 0); while let Some(id) = at { if shown.contains(id) || hops > 64 { break; } hops += 1; at = reader.all.get(id).and_then(|p| p.parent.as_deref()); } at.map(str::to_owned) };
    let mut below: HashMap<Option<String>, Vec<&Proc>> = HashMap::new();
    for p in &rows { below.entry(above(p)).or_default().push(p); }
    let (mut out, mut stack) = (String::new(), below.get(&None).into_iter().flatten().rev().map(|p| (*p, 0)).collect::<Vec<_>>());
    while let Some((p, depth)) = stack.pop() {
        let took = p.ended.unwrap_or_else(now_ms).saturating_sub(p.started) / 1000;
        let end = match (p.state, p.exit) { ("running", _) => "running".to_owned(), (_, Some(n)) => format!("exit {n}"), ("unknown", _) => "ended unseen".to_owned(), _ => "ended".to_owned() };
        out.push_str(&format!("{}{} [{} {}, {took} s, {end}{}]\n", "  ".repeat(depth), p.doing, p.program, p.pid, if p.shared { ", shared with the panel" } else { "" }));
        stack.extend(below.get(&Some(p.id.clone())).into_iter().flatten().rev().map(|c| (*c, depth + 1)));
    }
    Ok(out.chars().filter(|c| *c == '\n' || !c.is_control()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_process_does_is_said_in_a_few_words() {
        for (name, command, kind, says) in [
            ("cargo", r#""C:\tools\cargo.exe" test --lib"#, "test", "Runs tests: cargo test --lib"),
            ("node", r#""C:\Program Files\nodejs\node.exe" C:\p\node_modules\vitest\vitest.mjs run"#, "test", "Runs tests: vitest run"),
            ("python3.12", "/usr/bin/python3.12 -m http.server 80", "server", "Serves: http 80"),
            ("git", "git status --short", "git", "git status --short"),
            ("bash", r#"/usr/bin/bash -c "source /x/snap.sh && eval 'npm run build' < /dev/null && pwd""#, "shell", "npm run build"),
            ("codex", "codex.exe exec -m gpt-6.2-sol \"Is it right?\"", "asks", "Asks codex (gpt-6.2-sol): Is it right?"),
            ("bash", "bash -c \"codex exec 'Is it right?'\"", "shell", "codex exec 'Is it right?'"),
            ("node", "node /lib/node_modules/@modelcontextprotocol/server-mcp/index.js", "mcp", "Tool server: index"),
        ] { assert_eq!(doing(name, command), (kind, says.to_owned()), "{command}"); }
    }

    /// A process of this program that starts others and waits, for the test below.
    #[test]
    #[ignore = "run by the test below"]
    fn starts_others() {
        let shell = |line: &str| { let mut c = if cfg!(windows) { let mut c = std::process::Command::new("cmd"); c.arg("/c"); c } else { let mut c = std::process::Command::new("sh"); c.arg("-c"); c }; program::windowless(&mut c).arg(line).status().unwrap() };
        std::io::stdin().read_line(&mut String::new()).unwrap();
        shell(if cfg!(windows) { "ping -n 3 127.0.0.1 >nul & exit 3" } else { "sleep 2; exit 3" });
    }

    #[test]
    fn a_shared_servers_process_belongs_to_the_task_that_asked_for_it() {
        let folder = tempfile::tempdir().unwrap();
        let project = folder.path().canonicalize().unwrap();
        Board::init(&project, 1).unwrap();
        let db = Board::open(&project).unwrap();
        let server = |stdin| { let mut c = std::process::Command::new(std::env::current_exe().unwrap()); c.args(["procs::tests::starts_others", "--exact", "--ignored"]).stdin(stdin).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()); program::windowless(&mut c).spawn().unwrap() };
        let mut root = server(std::process::Stdio::piped());
        // Two tasks in one panel: only the first asked for the command.
        let (mine, other) = (watch(&db, 1, 1, root.id(), true).unwrap(), watch(&db, 2, 1, root.id(), true).unwrap());
        root.stdin.take().unwrap().write_all(b"\n").unwrap();
        mine.asked(if cfg!(windows) { "ping -n 3 127.0.0.1 >nul & exit 3" } else { "sleep 2; exit 3" });
        other.asked("cargo test --workspace");
        root.wait().unwrap();
        drop((mine, other));
        let read = |task| { let mut r = Reader::default(); r.advance(&record(db.state_dir(), task, 1)); r.all.into_values().map(|p| (p.program, p.shared)).collect::<Vec<_>>() };
        let (shell, inner) = if cfg!(windows) { ("cmd", "ping") } else { ("sh", "sleep") };
        for name in [shell, inner] {
            assert!(read(1).contains(&(name.to_owned(), false)), "{:?}", read(1));
            assert!(!read(2).contains(&(name.to_owned(), false)), "{:?}", read(2));
        }
    }

    #[test]
    fn every_process_below_a_session_is_recorded_with_its_parent_and_its_end() {
        let folder = tempfile::tempdir().unwrap();
        let project = folder.path().canonicalize().unwrap();
        Board::init(&project, 1).unwrap();
        let db = Board::open(&project).unwrap();
        let mut root = std::process::Command::new(std::env::current_exe().unwrap());
        root.args(["procs::tests::starts_others", "--exact", "--ignored", "token=hunter2secret"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        let mut root = program::windowless(&mut root).spawn().unwrap();
        let watching = watch(&db, 1, 1, root.id(), false).unwrap();
        root.stdin.take().unwrap().write_all(b"\n").unwrap();
        root.wait().unwrap();
        drop(watching);
        let text = fs::read_to_string(record(db.state_dir(), 1, 1)).unwrap();
        let mut reader = Reader::default();
        assert!(reader.advance(&record(db.state_dir(), 1, 1)), "{text}");
        let find = |name: &str| reader.all.values().find(|p| p.program == name).unwrap_or_else(|| panic!("{name}: {text}"));
        let (shell, inner) = if cfg!(windows) { ("cmd", "ping") } else { ("sh", "sleep") };
        assert_eq!(find(shell).parent.as_deref(), Some(reader.root.as_str()));
        assert_eq!(find(inner).parent.as_deref(), Some(find(shell).id.as_str()));
        assert!(reader.all.values().all(|p| p.state == "ended"), "{text}");
        if cfg!(windows) { assert_eq!(find(shell).exit, Some(3)); }
        assert!(!text.contains("hunter2secret"), "{text}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_facts_preserve_claude_eval_script_and_sh_via_bash() {
        // CORE-10: /bin/sh -> /usr/bin/bash preserves "sh" while regular bash keeps its exe path.
        assert_eq!(base(&os::resolve_exe_path("/usr/bin/bash".into(), Some("sh"))), "sh");
        assert_eq!(base(&os::resolve_exe_path("/usr/bin/bash".into(), Some("/bin/sh"))), "sh");
        assert_eq!(base(&os::resolve_exe_path("/usr/bin/bash".into(), Some("-sh"))), "sh");
        assert_eq!(base(&os::resolve_exe_path("/usr/bin/bash".into(), Some("bash"))), "bash");
        assert_eq!(base(&os::resolve_exe_path("/usr/bin/dash".into(), Some("/bin/sh"))), "sh");

        // CORE-7: format_cmdline output feeds cleanly into doing()/script() for both single-quoted
        // and mixed-quote Claude Code eval wrappers.
        let single = os::format_cmdline(&[
            "/usr/bin/bash".into(), "-c".into(),
            "source /x/snap.sh && eval 'npm run build' < /dev/null && pwd".into(),
        ]);
        assert_eq!(doing("bash", &single), ("shell", "npm run build".to_owned()));

        let mixed = os::format_cmdline(&[
            "/usr/bin/bash".into(), "-c".into(),
            r#"source /x/snap.sh && eval 'echo "hello world"' < /dev/null && pwd"#.into(),
        ]);
        assert_eq!(doing("bash", &mixed), ("shell", r#"echo "hello world""#.to_owned()));

        // Exercise real Linux Kept::facts() on a live bash subprocess.
        let mut child = std::process::Command::new("bash")
            .args(["-c", "source /dev/null && eval 'sleep 30' < /dev/null"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let kept = os::Kept::open(child.id()).expect("live bash process");
        // Immediately after spawn(), execve() can close Rust's CLOEXEC error pipe after setting
        // /proc/<pid>/exe but before populating /proc/<pid>/cmdline; poll briefly like renew().
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let facts = loop {
            let facts = kept.facts();
            if !facts.1.is_empty() || std::time::Instant::now() >= deadline {
                break facts;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(doing(&base(&facts.0), &facts.1), ("shell", "sleep 30".to_owned()), "facts={facts:?}");
    }
}
