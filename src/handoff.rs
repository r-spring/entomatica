//! Handoff docs: the first prompt of a session that has none of another's context. The board
//! lists the ones in the project's `docs/handoffs`, turns one into a task's prompt, asks a task's
//! session to write one, moves a finished one out of the list, and builds the prompt that carries
//! a task on in a new conversation.
//!
//! Adapted from `src/handoffs.ts` and `src/handoff-continue.ts`, and the
//! credential patterns of `src/run-record.ts`, in r-spring/entomatical `development/entomatica`
//! at 1a7e7f0 (GNU GPL version 3, by its LICENSE file). What is kept: which files are listed and
//! in what order, how the `Handoff prompt` section is found and what is put around it, the words
//! of the request to write one, the line an archived doc gets, and the order and sizes of a
//! continuation's parts. What differs: the text is read without a pattern library; a doc is named
//! by its full path, because a task in its own worktree does not have the project's untracked
//! files; nothing here commits, and a doc is archived only when the user asks; and a continuation
//! is built from what the board itself recorded of the session, where the original read the
//! provider's transcript.
use crate::board::Board;
use crate::home;
use crate::session::plain;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// How to write one, for a session that is asked to. A project's own `docs/handoffs/README.md`
/// is used in its place.
const GUIDE: &str = include_str!("../docs/handoff-guide.md");
/// The longest a continuation may be: under what a Windows command line carries once the rest of
/// a start is added.
const CAP: usize = 20_000;
/// How the board's own request for a handoff doc begins.
const REQUEST: &str = "Write a handoff doc for this task's work, so a fresh session with none of your context can pick it up.";
const CARRY_ON: &str = "Continue this task in the existing worktree from the handoff above; check git status and do not redo completed work.";
const ENVELOPE: &str = "Continuation from this task.";
const PROGRESS: &str = "Progress summary (from board DB):";
const PROGRESS_CAP: usize = 1200;
const GAP: &str = "\n[… omitted to fit handoff …]\n";
const MASK: &str = "[redacted]";

pub struct Doc {
    pub name: String,
    pub file: PathBuf,
    /// The date its name starts with, or the day it was last written.
    pub day: String,
    modified: u64,
    pub title: String,
    /// Whether it has a `Handoff prompt` section, which alone becomes the prompt.
    pub section: bool,
}

/// The project's folder of handoff docs.
pub fn dir(project: &Path) -> PathBuf {
    plain(project).join("docs").join("handoffs")
}

fn forward(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

// A date from seconds since 1970, by the usual count of 400-year eras.
fn day_of(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn dated(name: &str) -> Option<&str> {
    let start = name.get(..10)?;
    start
        .bytes()
        .enumerate()
        .all(|(at, b)| if at == 4 || at == 7 { b == b'-' } else { b.is_ascii_digit() })
        .then_some(start)
}

// `## Title`: its level and its words.
fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|b| *b == b'#').count();
    let rest = line.get(level..)?;
    let text = rest.trim();
    ((1..=6).contains(&level) && rest.starts_with(char::is_whitespace) && !text.is_empty())
        .then_some((level, text))
}

fn fence(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("```") || line.starts_with("~~~")
}

fn title_of(text: &str, name: &str) -> String {
    let mut code = false;
    for line in text.lines().take(200) {
        if fence(line) {
            code = !code;
        } else if !code {
            if let Some((1, title)) = heading(line) {
                return title.chars().take(200).collect();
            }
        }
    }
    name.strip_suffix(".md").unwrap_or(name).to_owned()
}

// The body of the `Handoff prompt` section, at the second or third level: up to the next heading
// of its own level or above. A code block around the whole of it is taken off.
fn section(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let (mut code, mut level, mut start, mut end) = (false, 0, None, lines.len());
    for (at, line) in lines.iter().enumerate() {
        if fence(line) {
            code = !code;
            continue;
        }
        if code {
            continue;
        }
        let Some((depth, words)) = heading(line) else {
            continue;
        };
        match start {
            None => {
                let named = words.split_whitespace().collect::<Vec<_>>().join(" ");
                if (depth == 2 || depth == 3) && named.eq_ignore_ascii_case("handoff prompt") {
                    level = depth;
                    start = Some(at + 1);
                }
            }
            Some(_) if depth <= level => {
                end = at;
                break;
            }
            Some(_) => {}
        }
    }
    // Without the empty lines around it.
    fn bare<'a>(block: &[&'a str]) -> Vec<&'a str> {
        let first = block.iter().position(|l| !l.trim().is_empty());
        let last = block.iter().rposition(|l| !l.trim().is_empty());
        match (first, last) {
            (Some(first), Some(last)) => block[first..=last].to_vec(),
            _ => Vec::new(),
        }
    }
    let mut kept = bare(&lines[start?..end]);
    if kept.len() >= 2
        && kept[0].trim_start().starts_with("```")
        && kept[kept.len() - 1].trim() == "```"
    {
        kept = bare(&kept[1..kept.len() - 1]);
    }
    let body = kept.join("\n").trim().to_owned();
    (!body.is_empty()).then_some(body)
}

// The files a doc points to: the targets of its links, then the paths it names in code text.
fn links(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut add = |raw: &str| {
        let raw = raw.trim();
        let low = raw.to_ascii_lowercase();
        if ["http:", "https:", "mailto:", "data:", "file:", "#"].iter().any(|lead| low.starts_with(lead)) {
            return;
        }
        let mut cleaned = raw.trim_start_matches('<').trim_end_matches('>');
        cleaned = cleaned.split('#').next().unwrap_or_default();
        cleaned = cleaned.strip_prefix("./").unwrap_or(cleaned);
        if !cleaned.is_empty() && !found.iter().any(|f| f == cleaned) {
            found.push(cleaned.to_owned());
        }
    };
    // [words](target)
    let mut from = 0;
    while let Some(at) = text[from..].find("](") {
        let close = from + at;
        let target = &text[close + 2..];
        let worded = text[..close]
            .rfind('[')
            .is_some_and(|open| open + 1 < close && !text[open + 1..close].contains(']'));
        if let (true, Some(end)) = (worded, target.find(')')) {
            if end > 0 && !target[..end].contains(char::is_whitespace) {
                add(&target[..end]);
            }
        }
        from = close + 2;
    }
    // `folder/name.ending`
    for line in text.lines() {
        for (at, span) in line.split('`').enumerate() {
            let pathy = at % 2 == 1
                && span.contains('/')
                && span.split('/').all(|part| {
                    !part.is_empty()
                        && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                })
                && span.rsplit_once('.').is_some_and(|(_, ending)| {
                    !ending.is_empty() && ending.bytes().all(|b| b.is_ascii_alphanumeric())
                });
            if pathy {
                add(span);
            }
        }
    }
    found.truncate(20);
    found
}

/// The prompt a task started from this doc is given, and whether only its `Handoff prompt`
/// section was taken. The first line names the doc, so that the board knows what a task started
/// from.
pub fn prompt_of(file: &Path, text: &str) -> (String, bool) {
    let shown = forward(file);
    let Some(body) = section(text) else {
        return (format!("<!-- handoff: {shown} -->\n{text}"), false);
    };
    let extra: Vec<String> = links(text).into_iter().filter(|l| !body.contains(l.as_str())).collect();
    let mut parts = vec![body, format!("Full handoff: {shown}")];
    if !extra.is_empty() {
        let listed: Vec<String> = extra.iter().map(|p| format!("- {p}")).collect();
        parts.push(format!("Referenced files:\n{}", listed.join("\n")));
    }
    (format!("<!-- handoff: {shown} -->\n{}", parts.join("\n\n")), true)
}

/// The handoff docs directly in the project's folder of them, newest first: by the date a name
/// starts with, then by when the file was written. `README.md` is the folder's guide, not one.
pub fn list(project: &Path) -> Vec<Doc> {
    let mut docs: Vec<Doc> = Vec::new();
    let Ok(entries) = fs::read_dir(dir(project)) else {
        return docs;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let low = name.to_ascii_lowercase();
        if !low.ends_with(".md") || low == "readme.md" {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_secs());
        // A doc is a page or two. One far larger is listed by its name alone.
        let text = if meta.len() <= 1 << 20 {
            fs::read_to_string(entry.path()).unwrap_or_default()
        } else {
            String::new()
        };
        docs.push(Doc {
            day: dated(&name).map_or_else(|| day_of(modified), str::to_owned),
            title: title_of(&text, &name),
            section: section(&text).is_some(),
            file: entry.path(),
            name,
            modified,
        });
    }
    docs.sort_by(|a, b| {
        b.day
            .cmp(&a.day)
            .then(b.modified.cmp(&a.modified))
            .then(a.name.cmp(&b.name))
    });
    docs
}

/// The listed doc someone means by a name, with or without its ending, or by a path to it.
pub fn named(project: &Path, said: &str) -> Result<Doc> {
    let said = said.trim().replace('\\', "/");
    let name = said.rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
    ensure!(!name.is_empty(), "Name a handoff doc");
    let folder = dir(project);
    if let Some((parent, _)) = said.rsplit_once('/') {
        let parent = Path::new(parent);
        let parent = if parent.is_absolute() { parent.to_path_buf() } else { plain(project).join(parent) };
        let same = match (parent.canonicalize(), folder.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        ensure!(same, "Only a doc directly in {} can be used", forward(&folder));
    }
    list(project)
        .into_iter()
        .find(|doc| {
            let known = doc.name.to_ascii_lowercase();
            known == name || known.strip_suffix(".md") == Some(name.as_str())
        })
        .with_context(|| {
            format!("No handoff doc named {name} in {}. List them with  entomatica handoffs", forward(&folder))
        })
}

/// The doc a `<!-- handoff: PATH -->` line names.
pub(crate) fn marker(line: &str) -> Option<&str> {
    let inner = line.trim().strip_prefix("<!--")?.strip_suffix("-->")?;
    let path = inner.trim_start().strip_prefix("handoff:")?.trim();
    (!path.is_empty()).then_some(path)
}

/// The handoff doc a prompt says it started from: the line the board writes first, such a line
/// anywhere, or else the last `Full handoff:` line.
pub fn of_prompt(prompt: &str) -> Option<String> {
    if let Some(path) = prompt.lines().find_map(marker) {
        return Some(path.to_owned());
    }
    prompt
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("Full handoff:"))
        .map(|path| path.trim().to_owned())
        .filter(|path| !path.is_empty())
}

// Whether a path a prompt or a session named is this doc.
fn is_doc(project: &Path, said: &str, doc: &Path) -> bool {
    let said = Path::new(said);
    let said = if said.is_absolute() { said.to_path_buf() } else { plain(project).join(said) };
    if let (Ok(a), Ok(b)) = (said.canonicalize(), doc.canonicalize()) {
        return a == b;
    }
    let lowered = |path: &Path| {
        let text = forward(&plain(path));
        if cfg!(windows) { text.to_ascii_lowercase() } else { text }
    };
    lowered(&said) == lowered(doc)
}

/// A file a session wrote, if it is a handoff doc in the project's folder of them.
pub fn written(project: &Path, file: &str) -> Option<String> {
    let path = Path::new(file);
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if !path.is_absolute() || !name.ends_with(".md") || name == "readme.md" {
        return None;
    }
    let parent = forward(&plain(path.parent()?));
    let folder = forward(&dir(project));
    let same = if cfg!(windows) { parent.eq_ignore_ascii_case(&folder) } else { parent == folder };
    same.then(|| forward(path))
}

/// Every listed doc with the task that started from it and the task whose session wrote it, as
/// far as the board knows either.
pub fn rows(db: &mut Board) -> Result<Vec<Value>> {
    let project = db.project.clone();
    let tasks = db.snapshot()?.tasks;
    let writers = db.facts("handoff")?;
    Ok(list(&project)
        .into_iter()
        .map(|doc| {
            let started = tasks
                .iter()
                .rev()
                .find(|t| of_prompt(&t.prompt).is_some_and(|said| is_doc(&project, &said, &doc.file)));
            let by = writers
                .iter()
                .rev()
                .find(|(_, said)| is_doc(&project, said, &doc.file))
                .map(|(id, _)| *id);
            json!({
                "name": doc.name,
                "path": forward(&doc.file),
                "day": doc.day,
                "title": doc.title,
                "section": doc.section,
                "task": started.map(|t| t.id),
                "state": started.map(|t| t.state.clone()),
                "by": by,
            })
        })
        .collect())
}

/// The listed docs whose text holds every word, whatever its case, each with the line that holds
/// the first of them.
pub fn search(project: &Path, words: &[String]) -> Vec<Value> {
    let wanted: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    list(project)
        .into_iter()
        .filter_map(|doc| {
            let text = fs::read_to_string(&doc.file).ok()?;
            let low = text.to_lowercase();
            if wanted.is_empty() || !wanted.iter().all(|word| low.contains(word)) {
                return None;
            }
            let found = text
                .lines()
                .find(|line| line.to_lowercase().contains(&wanted[0]))
                .unwrap_or_default()
                .trim();
            Some(json!({
                "handoff": doc.name,
                "title": doc.title,
                "day": doc.day,
                "match": found.chars().take(200).collect::<String>(),
            }))
        })
        .collect()
}

/// What a task's session is asked when the user wants a handoff doc from it.
pub fn request(db: &Board) -> Result<String> {
    let folder = dir(&db.project);
    let own = folder.join("README.md");
    let guide = if own.is_file() {
        own
    } else {
        // Kept current in this command's own folder, where a session in any project can read it.
        let home = home::dir()?;
        fs::create_dir_all(&home)?;
        let file = home.join("HANDOFF-GUIDE.md");
        if fs::read_to_string(&file).ok().as_deref() != Some(GUIDE) {
            fs::write(&file, GUIDE).with_context(|| format!("Cannot write {}", file.display()))?;
        }
        file
    };
    Ok([
        REQUEST.to_owned(),
        format!(
            "Follow the guide at {}: its sections, word budgets and template. Check each State claim against a tool result from this session; put the rest under done but unverified.",
            forward(&guide)
        ),
        format!(
            "Save it as {}/{}-<short-kebab-name>.md: that folder is in the project folder, not your own worktree, and the board lists it.",
            forward(&folder),
            db.clock("%Y-%m-%d")?
        ),
        "Do not start the work it describes. Reply with the doc's path.".to_owned(),
    ]
    // One paragraph: it may be typed into a session, where a line break could send half of it.
    .join(" "))
}

/// Move a doc to the folder's `archive`, with one dated line under its title, so that it is no
/// longer offered. The doc is written to its new place before it leaves the old one, and nothing
/// is committed. Returns where it was and where it is, from the project folder.
pub fn archive(db: &mut Board, said: &str) -> Result<(String, String)> {
    let project = db.project.clone();
    let doc = named(&project, said)?;
    let started = db
        .snapshot()?
        .tasks
        .into_iter()
        .rev()
        .find(|t| of_prompt(&t.prompt).is_some_and(|p| is_doc(&project, &p, &doc.file)));
    let months = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September",
        "October", "November", "December",
    ];
    let month: usize = db.clock("%m")?.parse().unwrap_or(1);
    let day = format!(
        "{} {} {}",
        db.clock("%d")?.trim_start_matches('0'),
        months[month.clamp(1, 12) - 1],
        db.clock("%Y")?
    );
    let note = match &started {
        Some(t) if t.state == "done" => format!(
            "**Archived {day} by Entomatica: task #{} ({}), started from this handoff, is done.**",
            t.id,
            t.title.split_whitespace().collect::<Vec<_>>().join(" ")
        ),
        _ => format!("**Archived {day} by Entomatica.**"),
    };
    let raw = fs::read_to_string(&doc.file).with_context(|| format!("Cannot read {}", doc.file.display()))?;
    let (bom, text) = match raw.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", raw.as_str()),
    };
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    // Front matter stays first. The line goes under the title, or at the top when there is none.
    let mut body = 0;
    if lines.first() == Some(&"---") {
        if let Some(close) = lines.iter().skip(1).position(|l| *l == "---" || *l == "...") {
            body = close + 2;
        }
    }
    while body + 1 < lines.len() && lines[body].trim().is_empty() {
        body += 1;
    }
    let (front, rest) = lines.split_at(body.min(lines.len()));
    let mut out: Vec<&str> = front.to_vec();
    if rest.first().is_some_and(|l| heading(l).is_some_and(|(level, _)| level == 1)) {
        out.extend([rest[0], "", note.as_str()]);
        if rest.get(1).is_some_and(|l| !l.trim().is_empty()) {
            out.push("");
        }
        out.extend(&rest[1..]);
    } else {
        out.push(note.as_str());
        if rest.first().is_some_and(|l| !l.trim().is_empty()) {
            out.push("");
        }
        out.extend(rest);
    }
    let content = format!("{bom}{}", out.join(eol));
    let folder = dir(&project).join("archive");
    fs::create_dir_all(&folder)?;
    ensure!(folder.is_dir(), "{} is not a folder", forward(&folder));
    let stem = doc.name.strip_suffix(".md").unwrap_or(&doc.name);
    let stamp = db.clock("%Y%m%d-%H%M%S")?;
    let mut target = None;
    for n in 0..1000 {
        let name = match n {
            0 => doc.name.clone(),
            1 => format!("{stem}-{stamp}.md"),
            n => format!("{stem}-{stamp}-{n}.md"),
        };
        let candidate = folder.join(name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(mut file) => {
                file.write_all(content.as_bytes())?;
                target = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("Cannot write {}", candidate.display())),
        }
    }
    let target = target.context("Could not find an unused name in the archive")?;
    fs::remove_file(&doc.file).with_context(|| format!("Cannot remove {}", doc.file.display()))?;
    let within = |path: &Path| {
        let (path, root) = (forward(&plain(path)), forward(&plain(&project)));
        path.strip_prefix(&format!("{root}/")).map_or(path.clone(), str::to_owned)
    };
    Ok((within(&doc.file), within(&target)))
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

// How many of the bytes at the start are all of one kind.
fn run(bytes: &[u8], kind: impl Fn(u8) -> bool) -> usize {
    bytes.iter().take_while(|b| kind(**b)).count()
}

// The length of a credential that starts here, by the shapes the common ones have.
fn secret(s: &[u8]) -> Option<usize> {
    let alnum = |b: u8| b.is_ascii_alphanumeric();
    let token = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let lead = |lead: &str, kind: &dyn Fn(u8) -> bool, least: usize| -> Option<usize> {
        let rest = s.strip_prefix(lead.as_bytes())?;
        let length = run(rest, kind);
        (length >= least).then_some(lead.len() + length)
    };
    for (start, least) in [("sk-", 16), ("xai-", 20), ("AIza", 35)] {
        if let Some(found) = lead(start, &token, least) {
            return Some(found);
        }
    }
    for start in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "gsk_"] {
        if let Some(found) = lead(start, &alnum, 20) {
            return Some(found);
        }
    }
    if let Some(found) = lead("github_pat_", &|b| alnum(b) || b == b'_', 20) {
        return Some(found);
    }
    for start in ["xoxa-", "xoxb-", "xoxp-", "xoxr-", "xoxs-"] {
        if let Some(found) = lead(start, &|b| alnum(b) || b == b'-', 10) {
            return Some(found);
        }
    }
    if let Some(found) = lead("AKIA", &|b| b.is_ascii_digit() || b.is_ascii_uppercase(), 16) {
        return Some(found);
    }
    // A signed token: three runs with a dot between each.
    if s.starts_with(b"eyJ") {
        let first = run(s, token);
        if first >= 11 && s.get(first) == Some(&b'.') {
            let second = run(&s[first + 1..], token);
            if second >= 8 && s.get(first + 1 + second) == Some(&b'.') {
                let third = run(&s[first + 2 + second..], token);
                if third >= 8 {
                    return Some(first + second + third + 2);
                }
            }
        }
    }
    if s.len() > 6 && s[..6].eq_ignore_ascii_case(b"bearer") {
        let gap = run(&s[6..], |b| b.is_ascii_whitespace());
        let value = run(&s[6 + gap..], |b| alnum(b) || b"._~+/-".contains(&b));
        if gap > 0 && value >= 8 {
            let pad = run(&s[6 + gap + value..], |b| b == b'=');
            return Some(6 + gap + value + pad);
        }
    }
    None
}

/// The text with what looks like a credential masked: the keys and tokens of the common
/// services, a sign-in inside an address, and what follows `NAME_KEY=`, `…TOKEN=`, `…SECRET=`
/// and `…PASSWORD=`.
pub fn redact(text: &str) -> String {
    let s = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut at = 0;
    while at < s.len() {
        let boundary = at == 0 || !word_byte(s[at - 1]);
        if boundary {
            if let Some(length) = secret(&s[at..]) {
                out.extend(MASK.as_bytes());
                at += length;
                continue;
            }
            // NAME_TOKEN = value
            let name = run(&s[at..], |b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            let named = &s[at..at + name];
            if name > 0
                && s[at].is_ascii_uppercase()
                && [&b"KEY"[..], b"TOKEN", b"SECRET", b"PASSWORD"].iter().any(|end| named.ends_with(end))
            {
                let mut next = at + name;
                let before = run(&s[next..], |b| b == b' ' || b == b'\t');
                if s.get(next + before) == Some(&b'=') {
                    next += before + 1;
                    next += run(&s[next..], |b| b == b' ' || b == b'\t');
                    let value = match s.get(next) {
                        Some(quote @ (b'"' | b'\'')) => s[next + 1..]
                            .iter()
                            .position(|b| b == quote || *b == b'\n' || *b == b'\r')
                            .filter(|end| s[next + 1 + end] == *quote)
                            .map(|end| end + 2),
                        _ => Some(run(&s[next..], |b| !b.is_ascii_whitespace() && b != b'"' && b != b'\'')),
                    };
                    if let Some(value) = value.filter(|v| *v > 0) {
                        out.extend(&s[at..next]);
                        out.extend(MASK.as_bytes());
                        at = next + value;
                        continue;
                    }
                }
            }
        }
        // //name:password@
        if s[at..].starts_with(b"//") {
            let name = run(&s[at + 2..], |b| !b.is_ascii_whitespace() && !b"/:@".contains(&b));
            if name > 0 && s.get(at + 2 + name) == Some(&b':') {
                let word = run(&s[at + 3 + name..], |b| !b.is_ascii_whitespace() && !b"/@".contains(&b));
                if word > 0 && s.get(at + 3 + name + word) == Some(&b'@') {
                    out.extend(b"//");
                    out.extend(MASK.as_bytes());
                    at += 3 + name + word;
                    continue;
                }
            }
        }
        out.push(s[at]);
        at += 1;
    }
    // Only whole runs of plain letters were replaced, so what is left is still text.
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

// Text fit to go to another session: no attachment lines, which name files only the first
// session had; no control characters; no credentials.
fn portable(text: &str) -> String {
    let kept: Vec<&str> = text
        .lines()
        .map(|line| {
            let low = line.trim().to_ascii_lowercase();
            if (low.starts_with("[attached image: ") || low.starts_with("[attached file: ")) && low.ends_with(']') {
                "[attachment omitted]"
            } else {
                line
            }
        })
        .collect();
    redact(kept.join("\n").replace(['\x1b', '\0'], "").trim())
}

// The start and the end of a text that is too long, with a line between that says so.
fn excerpt(text: &str, budget: usize) -> String {
    let length = text.chars().count();
    if length <= budget {
        return text.to_owned();
    }
    let gap = GAP.chars().count();
    let front = budget.saturating_sub(gap) / 2;
    let back = budget.saturating_sub(gap) - front;
    let head: String = text.chars().take(front).collect();
    let tail: String = text.chars().skip(length - back).collect();
    format!("{head}{GAP}{tail}")
}

/// Whether a prompt a session was given is the board's own: its request for a handoff, the
/// envelope of an earlier continuation, its note that messages are waiting, or a background
/// task reporting back.
fn boards_own(prompt: &str) -> bool {
    let p = prompt.trim_start();
    p.starts_with("<!-- handoff:")
        || crate::hooks::not_typed(prompt)
        || p.starts_with("Messages were left for this task.")
        || prompt.contains(REQUEST)
        || prompt.contains(CARRY_ON)
        || prompt.contains(ENVELOPE)
}

/// The prompts a task was given after its first, as its sessions reported them, oldest first.
pub fn follow_ups(db: &Board, id: u32, original: &str) -> Result<Vec<String>> {
    let original = original.trim();
    // The board keeps the start of a long prompt, with a mark where it was cut.
    let first = |given: &str| {
        given == original
            || given.strip_suffix('…').is_some_and(|start| {
                start.chars().count() >= crate::board::TURN_TEXT && original.starts_with(start)
            })
    };
    Ok(db
        .turns(id, 200)?
        .into_iter()
        .map(|turn| turn.prompt)
        .filter(|p| !p.trim().is_empty() && !first(p.trim()) && !boards_own(p))
        .collect())
}

// Compact, redacted, single-line snippet for the progress summary. Redact before truncating so a
// partial credential can never survive a boundary cut.
fn one_line(text: &str, budget: usize) -> String {
    let flat = portable(text)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    excerpt(&flat, budget)
}

// Compact, redacted progress summary pulled strictly from Entomatica's board DB for an
// account-switch continuation that has no written handoff doc. Returns None when no progress
// fields beyond task creation exist.
fn progress_summary(db: &Board, task: &crate::board::Task, more: &Value) -> Result<Option<String>> {
    let mut lines: Vec<String> = Vec::new();
    let status_line = one_line(&task.line, 240);
    if !status_line.is_empty() {
        lines.push(format!("Status line: {status_line}"));
    }
    if let Some(limit) = more["limit"]["text"].as_str() {
        let limit = one_line(limit, 240);
        if !limit.is_empty() {
            lines.push(format!("Limit: {limit}"));
        }
    }
    if let Some(todos) = more["todos"].as_array() {
        let open: Vec<String> = todos
            .iter()
            .filter(|t| t["status"].as_str() != Some("completed"))
            .filter_map(|t| {
                let text = one_line(t["content"].as_str().unwrap_or_default(), 120);
                if text.is_empty() {
                    return None;
                }
                let mark = if t["status"].as_str() == Some("in_progress") { ">" } else { " " };
                Some(format!("[{mark}] {text}"))
            })
            .take(4)
            .collect();
        if !open.is_empty() {
            lines.push(format!("Open todos: {}", open.join("; ")));
        }
    }
    if let Some(steps) = more["timeline"].as_array() {
        let recent_steps: Vec<String> = steps
            .iter()
            .rev()
            .filter_map(|step| {
                let text = one_line(step["text"].as_str().unwrap_or_default(), 160);
                if text.is_empty() {
                    return None;
                }
                let time = one_line(step["time"].as_str().unwrap_or_default(), 16);
                Some(if time.is_empty() {
                    format!("- {text}")
                } else {
                    format!("- {time} {text}")
                })
            })
            .take(5)
            .collect();
        if !recent_steps.is_empty() {
            lines.push("Recent timeline:".to_owned());
            lines.extend(recent_steps.into_iter().rev());
        }
    }
    let events: Vec<String> = db
        .recent_events(task.id, 20)?
        .into_iter()
        .filter(|e| !matches!(e.kind.as_str(), "hook" | "added") && !e.data.trim().is_empty())
        .rev()
        .take(5)
        .filter_map(|e| {
            let kind = one_line(&e.kind, 32);
            let data = one_line(&e.data, 180);
            (!kind.is_empty() && !data.is_empty()).then(|| format!("- {kind}: {data}"))
        })
        .collect();
    if !events.is_empty() {
        lines.push("Recent events:".to_owned());
        lines.extend(events.into_iter().rev());
    }
    let flag = one_line(&task.flag, 40);
    if lines.is_empty() && flag.is_empty() {
        return Ok(None);
    }
    let mut state_parts = Vec::new();
    let state = one_line(&task.state, 32);
    if !state.is_empty() {
        state_parts.push(state);
    }
    if task.attempt > 0 {
        state_parts.push(format!("attempt {}", task.attempt));
    }
    if !flag.is_empty() {
        state_parts.push(format!("flag {flag}"));
    }
    if !state_parts.is_empty() {
        lines.insert(0, format!("State: {}", state_parts.join(", ")));
    }
    let section = format!("{PROGRESS}\n{}", lines.join("\n"));
    Ok(Some(excerpt(&section, PROGRESS_CAP)))
}

/// The prompt that carries a task on in a new conversation: what the user asked last, the task
/// as first given, the files its sessions wrote, how its checks stand, and the written handoff
/// or else the last answer. Recent instructions come before the bulk, and the whole is at most
/// 20,000 characters.
pub fn continuation(db: &mut Board, id: u32, doc: Option<&Doc>, switched: bool) -> Result<String> {
    let task = db.task(id)?;
    let original = task.prompt.trim();
    // The line that names the handoff this task itself started from is not part of the task.
    let stripped = match original.lines().next().and_then(marker) {
        Some(_) => original.split_once('\n').map_or("", |(_, rest)| rest),
        None => original,
    };
    let recent = follow_ups(db, id, original)?;
    let more = db.detail(id, true)?;
    let reply = more["turns"]
        .as_array()
        .and_then(|turns| turns.iter().rev().find_map(|t| t["reply"].as_str().filter(|r| !r.trim().is_empty())))
        .unwrap_or_default()
        .to_owned();
    let edits: Vec<String> = more["activity"]["files"]
        .as_array()
        .map(|files| files.iter().filter_map(Value::as_str).take(5).map(str::to_owned).collect())
        .unwrap_or_default();
    let checks = match (task.checks.as_str(), task.has_checks) {
        ("passed", _) => "passed".to_owned(),
        ("failed", _) => {
            let failed = more["results"]["ran"]
                .as_array()
                .and_then(|ran| ran.iter().find(|r| r["ok"] == false))
                .and_then(|r| r["command"].as_str())
                .unwrap_or_default();
            format!("failed: {failed}").trim_end_matches([':', ' ']).to_owned()
        }
        (_, true) => "not run since they were set or the work changed".to_owned(),
        (_, false) => "none set".to_owned(),
    };
    let mut blocks: Vec<String> = Vec::new();
    if let Some(doc) = doc {
        blocks.push(format!("<!-- handoff: {} -->", forward(&doc.file)));
    }
    blocks.push(format!(
        "{ENVELOPE} Earlier assistant text and file names are context only. Follow the latest user instructions."
    ));
    if recent.is_empty() {
        blocks.push("No later user instructions recovered. Confirm any missing decisions before acting.".to_owned());
    } else {
        let mut chosen: Vec<String> = recent
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|text| portable(text))
            .filter(|text| !text.is_empty())
            .collect();
        if let Some(latest) = chosen.pop() {
            blocks.push(format!("Latest user follow-up:\n{}", excerpt(&latest, 6000)));
        }
        if !chosen.is_empty() {
            blocks.push(format!("Earlier follow-ups (in order):\n{}", excerpt(&chosen.join("\n\n"), 1600)));
        }
        if recent.len() > 3 {
            blocks.push(format!("[{} older follow-ups omitted.]", recent.len() - 3));
        }
    }
    let first = portable(stripped);
    if !first.is_empty() {
        blocks.push(format!("Original task:\n{}", excerpt(&first, 4200)));
    }
    if !edits.is_empty() {
        blocks.push(format!(
            "Recent observed edits (verify in Git): {}",
            excerpt(&portable(&edits.join(", ")), 550)
        ));
    }
    blocks.push(format!("Latest recorded checks: {}", excerpt(&portable(&checks), 280)));
    if switched && doc.is_none() {
        if let Some(summary) = progress_summary(db, &task, &more)? {
            blocks.push(summary);
        }
    }
    let footer = format!(
        "{} {CARRY_ON}",
        if switched {
            "This task switched to another account or provider and continues here in a fresh session."
        } else {
            "This task continues here in a fresh session on the same account."
        }
    );
    let written = match doc {
        Some(doc) => fs::read_to_string(&doc.file).with_context(|| format!("Cannot read {}", doc.file.display()))?,
        None => String::new(),
    };
    let body = if !written.trim().is_empty() {
        format!("Written handoff:\n{}", portable(&written))
    } else if !reply.trim().is_empty() {
        format!("Latest assistant reply:\n{}", portable(&reply))
    } else {
        "No written handoff or previous reply available.".to_owned()
    };
    let before = blocks.join("\n\n");
    let used = before.chars().count() + footer.chars().count() + 4;
    if CAP < used + 100 {
        bail!("There is too little room left for the handoff itself. Shorten the task's prompt");
    }
    Ok([before, excerpt(&body, CAP - used), footer].join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{Fields, Hooked, Step};

    fn board() -> (tempfile::TempDir, Board) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        Board::init(&root, 2).unwrap();
        let db = Board::open(&root).unwrap();
        (tmp, db)
    }

    fn seed_task(db: &mut Board, prompt: &str) -> u32 {
        db.add(
            Some("Test task"),
            true,
            false,
            &Fields {
                prompt: Some(prompt.to_owned()),
                ..Fields::default()
            },
        )
        .unwrap()
    }

    fn seed_progress(db: &mut Board, id: u32) {
        let lease = db.claim(Some(id)).unwrap();
        let ok = db
            .hooked(
                id,
                lease.attempt,
                &Hooked {
                    step: Some(Step {
                        text: "Edited src/app.rs using token sk-test1234567890abcdef".to_owned(),
                        fold: None,
                    }),
                    attention: Some("idle"),
                    line: Some("Working on auth with ghp_1234567890abcdefghij"),
                    note: "{\"raw\":\"hook-json-omitted\"}".to_owned(),
                    reply: Some("Last assistant reply before switch."),
                    todos: Some(json!([
                        { "content": "Finish migration", "status": "in_progress" },
                        { "content": "Already shipped", "status": "completed" },
                        { "content": "Check Bearer tok1234567890abcdef", "status": "pending" }
                    ])),
                    limit: Some("Rate limit hit for API_TOKEN=supersecretvalue99"),
                    ..Hooked::default()
                },
            )
            .unwrap();
        assert!(ok);
        db.record(id, "note", "Retrying after Bearer abcdefghij1234567890").unwrap();
    }

    #[test]
    fn continuation_switched_false_unchanged() {
        let (_tmp, mut db) = board();
        let id = seed_task(&mut db, "Build feature");
        seed_progress(&mut db, id);
        let out = continuation(&mut db, id, None, false).unwrap();
        assert!(!out.contains(PROGRESS), "unexpected progress summary:\n{out}");
        assert!(out.contains("Latest assistant reply:\nLast assistant reply before switch."));
        assert!(out.contains("continues here in a fresh session on the same account."));
    }

    #[test]
    fn continuation_switched_with_doc_prioritizes_doc() {
        let (_tmp, mut db) = board();
        let id = seed_task(&mut db, "Build feature");
        seed_progress(&mut db, id);
        let doc_path = dir(&db.project).join("2026-12-22-test.md");
        fs::create_dir_all(doc_path.parent().unwrap()).unwrap();
        fs::write(&doc_path, "# Test\n\nResume from step 3.\n").unwrap();
        let doc = Doc {
            name: "2026-12-22-test.md".to_owned(),
            file: doc_path,
            day: "2026-12-22".to_owned(),
            modified: 0,
            title: "Test".to_owned(),
            section: false,
        };
        let out = continuation(&mut db, id, Some(&doc), true).unwrap();
        assert!(!out.contains(PROGRESS), "progress summary should not appear when doc exists:\n{out}");
        assert!(out.contains("Written handoff:\n# Test\n\nResume from step 3."));
        assert!(out.contains("switched to another account or provider"));
    }

    #[test]
    fn continuation_switched_without_doc_includes_redacted_summary() {
        let (_tmp, mut db) = board();
        let id = seed_task(&mut db, "Build feature");
        seed_progress(&mut db, id);
        let out = continuation(&mut db, id, None, true).unwrap();
        assert!(out.contains(PROGRESS), "missing progress summary:\n{out}");
        assert!(out.contains("Status line: Working on auth with [redacted]"));
        assert!(out.contains("Limit: Rate limit hit for API_TOKEN=[redacted]"));
        assert!(out.contains("[>] Finish migration"));
        assert!(!out.contains("Already shipped"));
        assert!(out.contains("[ ] Check [redacted]"));
        assert!(out.contains("Edited src/app.rs using token [redacted]"));
        assert!(out.contains("- note: Retrying after [redacted]"));
        assert!(!out.contains("hook-json-omitted"));
        assert!(!out.contains("- added:"));
        assert!(!out.contains("sk-test1234567890abcdef"));
        assert!(!out.contains("ghp_1234567890abcdefghij"));
        assert!(!out.contains("tok1234567890abcdef"));
        assert!(!out.contains("abcdefghij1234567890"));
        assert!(!out.contains("supersecretvalue99"));
        assert!(out.contains("switched to another account or provider"));
    }

    #[test]
    fn continuation_switched_without_doc_caps_oversized_summary() {
        let (_tmp, mut db) = board();
        let id = seed_task(&mut db, "Build feature");
        let huge = format!("sk-start1234567890abcdef {} ghp_end1234567890abcdefghij", "x".repeat(2500));
        db.set_fact(
            id,
            "limit",
            &json!({ "text": huge, "at": 1 }).to_string(),
        )
        .unwrap();
        db.set_fact(
            id,
            "todos",
            &json!([
                { "content": "a".repeat(900), "status": "pending" },
                { "content": "b".repeat(900), "status": "in_progress" },
                { "content": "c".repeat(900), "status": "pending" },
                { "content": "d".repeat(900), "status": "pending" }
            ])
            .to_string(),
        )
        .unwrap();
        db.set_fact(
            id,
            "timeline",
            &json!([
                { "at": 1, "text": "step1 ".repeat(150), "n": 1 },
                { "at": 2, "text": "step2 ".repeat(150), "n": 1 },
                { "at": 3, "text": "step3 ".repeat(150), "n": 1 },
                { "at": 4, "text": "step4 ".repeat(150), "n": 1 },
                { "at": 5, "text": "step5 ".repeat(150), "n": 1 }
            ])
            .to_string(),
        )
        .unwrap();
        for n in 0..6 {
            db.record(id, "note", &format!("ev{n} {}", "z".repeat(800))).unwrap();
        }
        let out = continuation(&mut db, id, None, true).unwrap();
        let start = out.find(PROGRESS).expect("progress summary should be present");
        let section = out[start..].split("\n\n").next().unwrap();
        assert!(
            section.chars().count() <= PROGRESS_CAP,
            "summary exceeded cap: {} > {PROGRESS_CAP}",
            section.chars().count()
        );
        assert!(!section.contains("sk-start1234567890abcdef"));
        assert!(!section.contains("ghp_end1234567890abcdefghij"));
        assert!(section.contains("[redacted]"));
    }

    #[test]
    fn continuation_switched_without_doc_omits_empty_summary() {
        let (_tmp, mut db) = board();
        let id = seed_task(&mut db, "Fresh task");
        let out = continuation(&mut db, id, None, true).unwrap();
        assert!(!out.contains(PROGRESS), "empty progress should omit summary:\n{out}");
        assert!(out.contains("No written handoff or previous reply available."));
    }
}
