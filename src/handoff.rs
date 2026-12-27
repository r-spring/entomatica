//! Handoff docs: listing `docs/handoffs`, building start prompts, requesting handoffs,
//! archiving finished docs, and constructing continuations from the board DB.
//!
//! Adapted from `src/handoffs.ts`, `src/handoff-continue.ts`, and `src/run-record.ts` in
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, LICENSE). Kept:
//! listing order, `Handoff prompt` extraction, request wording, archive banner, and continuation
//! layout/budgets. Changed: full paths for worktree safety, archive only on user request, and
//! continuations sourced from the board DB.
use crate::board::{Board, Task};
use crate::home;
use crate::util::{fsx::read_capped, path::{forward, is_symlink_or_reparse, plain_path}, redact::redact_text, text::{clip_chars, strip_bom}};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_DOC_BYTES: usize = 1 << 20;

const GUIDE: &str = include_str!("../docs/handoff-guide.md");
const CAP: usize = 20_000;
const REQUEST: &str = "Write a handoff doc for this task's work, so a fresh session with none of your context can pick it up.";
const CARRY_ON: &str = "Continue this task in the existing worktree from the handoff above; check git status and do not redo completed work.";
const ENVELOPE: &str = "Continuation from this task.";
const PROGRESS: &str = "Progress summary (from board DB):";
const PROGRESS_CAP: usize = 1200;
const GAP: &str = "\n[… omitted to fit handoff …]\n";

pub struct Doc { pub name: String, pub file: PathBuf, pub day: String, modified: u64, pub title: String, pub section: bool, pub status: Option<String>, pub schema: Option<String> }
pub fn dir(project: &Path) -> PathBuf { plain_path(project).join("docs").join("handoffs") }

fn strip_frontmatter(text: &str) -> (Option<&str>, &str) {
    let clean = strip_bom(text);
    let Some(after_open) = clean.strip_prefix("---\r\n").or_else(|| clean.strip_prefix("---\n")) else {
        return (None, clean);
    };
    let mut offset = 0;
    for line in after_open.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\r', '\n']);
        if bare == "---" || bare == "..." {
            return (Some(&after_open[..offset]), &after_open[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, clean)
}

fn frontmatter_field(yaml: &str, key: &str) -> Option<String> {
    for raw in yaml.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        let Some((k, v)) = line.split_once(':') else { continue };
        if !k.trim().eq_ignore_ascii_case(key) { continue; }
        let v = v.trim();
        let val = if let Some(rest) = v.strip_prefix('"') {
            rest.split_once('"').map_or(rest, |(s, _)| s)
        } else if let Some(rest) = v.strip_prefix('\'') {
            rest.split_once('\'').map_or(rest, |(s, _)| s)
        } else {
            let cut = v.as_bytes().windows(2).position(|w| (w[0] == b' ' || w[0] == b'\t') && w[1] == b'#').unwrap_or(v.len());
            v[..cut].trim()
        };
        let val = val.trim();
        if !val.is_empty() { return Some(clip_chars(val, 40)); }
    }
    None
}

fn strip_line_suffix(path: &str) -> &str {
    let Some((prefix, tail)) = path.rsplit_once(':') else { return path };
    let valid_tail = !tail.is_empty() && match tail.split_once('-') {
        Some((a, b)) => !a.is_empty() && !b.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit()),
        None => tail.bytes().all(|c| c.is_ascii_digit()),
    };
    if valid_tail && !prefix.is_empty() { prefix } else { path }
}

fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

// Whether one code block is around the whole of it: the block the first line opens is closed by the last.
fn outer_fence_wrapped(lines: &[&str]) -> bool {
    let mut around = Blocks::default();
    lines.len() >= 2 && lines.iter().position(|l| { around.code(l); around.0.is_empty() }) == Some(lines.len() - 1)
}

fn looks_like_path(span: &str) -> bool {
    let span = span.trim();
    if span.is_empty() { return false; }
    let low = span.to_ascii_lowercase();
    if ["http:", "https:", "mailto:", "data:", "file:", "vscode:", "#"].iter().any(|p| low.starts_with(p)) { return false; }
    let path = strip_line_suffix(span);
    if path.is_empty() || path.contains(" -") || path.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\t' | b'|' | b'&' | b';' | b'<' | b'>' | b'$' | b'(' | b')' | b'"' | b'\'' | b'*' | b'?')) {
        return false;
    }
    let bytes = path.as_bytes();
    let (allow_spaces, rest) = if bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        (true, &path[3..])
    } else if let Some(stripped) = path.strip_prefix('/') {
        (true, stripped)
    } else if path.contains('/') {
        (false, path.strip_prefix("./").unwrap_or(path))
    } else {
        return false;
    };
    if rest.is_empty() || rest.ends_with('/') { return false; }
    let segs: Vec<&str> = rest.split('/').collect();
    if segs.iter().any(|s| s.is_empty() || s.starts_with(' ') || s.ends_with(' ') || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-@+".contains(&b) || (allow_spaces && b == b' '))) {
        return false;
    }
    let last = *segs.last().unwrap_or(&"");
    last.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty() && ext.len() <= 12 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn dated(name: &str) -> Option<&str> {
    let s = name.get(..10)?;
    s.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() }).then_some(s)
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    let rest = line.get(level..)?;
    let text = rest.trim();
    ((1..=6).contains(&level) && rest.starts_with(char::is_whitespace) && !text.is_empty()).then_some((level, text))
}

// The code blocks that are open, each by its fence's character and length. A bare fence closes the
// block it is long enough for. One with a word after it opens a block, inside another as well: that
// is how a prompt that has blocks of its own is put in a block.
#[derive(Default)]
struct Blocks(Vec<(u8, usize)>);

impl Blocks {
    // Read the next line. Whether it is a fence or in a block, and so no heading.
    fn code(&mut self, line: &str) -> bool {
        let line = line.trim_start();
        let mark = line.bytes().next().unwrap_or_default();
        let length = line.bytes().take_while(|b| *b == mark).count();
        let word = line.get(length..).unwrap_or_default().trim();
        // ```cargo test``` is code within a line, not a fence.
        let fence = length >= 3 && (mark == b'~' || (mark == b'`' && !word.contains('`')));
        if !fence {
            return !self.0.is_empty();
        }
        match self.0.last() {
            Some(&(open, least)) if open != mark || length < least => {}
            Some(_) if word.is_empty() => {
                self.0.pop();
            }
            _ => self.0.push((mark, length)),
        }
        true
    }
}

fn title_of_body(body: &str, name: &str) -> String {
    let mut blocks = Blocks::default();
    for line in body.lines().take(200) {
        if !blocks.code(line) { if let Some((1, t)) = heading(line) { return clip_chars(t, 200); } }
    }
    name.strip_suffix(".md").unwrap_or(name).to_owned()
}

fn title_of(text: &str, name: &str) -> String {
    title_of_body(strip_frontmatter(text).1, name)
}

fn section_of_body(body: &str) -> Option<String> {
    let lines: Vec<&str> = body.lines().collect();
    let (mut blocks, mut level, mut start, mut end) = (Blocks::default(), 0, None, lines.len());
    for (at, line) in lines.iter().enumerate() {
        if blocks.code(line) { continue; }
        let Some((depth, words)) = heading(line) else { continue };
        match start {
            None if (depth == 2 || depth == 3) && words.split_whitespace().collect::<Vec<_>>().join(" ").eq_ignore_ascii_case("handoff prompt") => (level, start) = (depth, Some(at + 1)),
            Some(_) if depth <= level => { end = at; break; }
            _ => {}
        }
    }
    fn bare<'a>(b: &[&'a str]) -> Vec<&'a str> { match (b.iter().position(|l| !l.trim().is_empty()), b.iter().rposition(|l| !l.trim().is_empty())) { (Some(a), Some(z)) => b[a..=z].to_vec(), _ => Vec::new() } }
    let mut kept = bare(&lines[start?..end]);
    if outer_fence_wrapped(&kept) { kept = bare(&kept[1..kept.len() - 1]); }
    let body = kept.join("\n").trim().to_owned();
    (!body.is_empty()).then_some(body)
}

fn section(text: &str) -> Option<String> {
    section_of_body(strip_frontmatter(text).1)
}

fn links(text: &str) -> Vec<String> {
    let (_, body) = strip_frontmatter(text);
    let mut found = Vec::new();
    let mut add = |raw: &str| {
        let raw = raw.trim();
        let low = raw.to_ascii_lowercase();
        if ["http:", "https:", "mailto:", "data:", "file:", "vscode:", "#"].iter().any(|p| low.starts_with(p)) { return; }
        let c = raw.trim_start_matches('<').trim_end_matches('>').split('#').next().unwrap_or_default();
        let c = c.strip_prefix("./").unwrap_or(c);
        if !c.is_empty() && !found.iter().any(|f: &String| same_path(f, c)) { found.push(c.to_owned()); }
    };
    let mut from = 0;
    while let Some(at) = body[from..].find("](") {
        let (close, target) = (from + at, &body[from + at + 2..]);
        if body[..close].rfind('[').is_some_and(|o| o + 1 < close && !body[o + 1..close].contains(']')) {
            if let Some(end) = target.find(')').filter(|&e| e > 0 && !target[..e].contains(char::is_whitespace)) { add(&target[..end]); }
        }
        from = close + 2;
    }
    for line in body.lines() {
        for (at, span) in line.split('`').enumerate() {
            if at % 2 == 1 && looks_like_path(span) { add(span); }
        }
    }
    found.truncate(20);
    found
}

pub fn prompt_of(file: &Path, text: &str) -> (String, bool) {
    let (shown, text) = (forward(file), strip_bom(text));
    let Some(body) = section(text) else { return (format!("<!-- handoff: {shown} -->\n{text}"), false) };
    let extra: Vec<String> = links(text).into_iter().filter(|l| {
        let base = strip_line_suffix(l);
        !same_path(base, &shown) && !body.contains(l.as_str()) && !body.contains(base)
    }).collect();
    let mut parts = vec![body, format!("Full handoff: {shown}")];
    if !extra.is_empty() { parts.push(format!("Referenced files:\n{}", extra.iter().map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n"))); }
    (format!("<!-- handoff: {shown} -->\n{}", parts.join("\n\n")), true)
}

fn read_doc_capped(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path).with_context(|| format!("Cannot inspect {}", path.display()))?;
    ensure!(!is_symlink_or_reparse(path) && meta.is_file(), "{} must be a regular file (not a symlink)", path.display());
    ensure!(meta.len() <= MAX_DOC_BYTES as u64, "{} exceeds {} bytes", path.display(), MAX_DOC_BYTES);
    let bytes = read_capped(path, MAX_DOC_BYTES + 1).with_context(|| format!("Cannot read {}", path.display()))?;
    ensure!(bytes.len() <= MAX_DOC_BYTES, "{} exceeds {} bytes", path.display(), MAX_DOC_BYTES);
    String::from_utf8(bytes).with_context(|| format!("{} is not valid UTF-8", path.display()))
}

fn build_doc_with_text(path: PathBuf, name: String) -> Option<(Doc, String)> {
    let low = name.to_ascii_lowercase();
    if !low.ends_with(".md") || low == "readme.md" || is_symlink_or_reparse(&path) { return None; }
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() { return None; }
    let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let text = if meta.len() <= MAX_DOC_BYTES as u64 { read_doc_capped(&path).unwrap_or_default() } else { String::new() };
    let (fm, body) = strip_frontmatter(&text);
    let status = fm.and_then(|y| frontmatter_field(y, "status"));
    let schema = fm.and_then(|y| frontmatter_field(y, "schema"));
    let doc = Doc {
        day: dated(&name).map_or_else(|| crate::history::day(modified), str::to_owned),
        title: title_of_body(body, &name),
        section: section_of_body(body).is_some(),
        status,
        schema,
        file: path,
        name,
        modified,
    };
    Some((doc, text))
}

pub(crate) fn list_with_text(project: &Path) -> Vec<(Doc, String)> {
    let folder = dir(project);
    if is_symlink_or_reparse(&folder) { return Vec::new(); }
    let Ok(entries) = fs::read_dir(&folder) else { return Vec::new() };
    let mut docs: Vec<(Doc, String)> = entries.flatten().filter_map(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        build_doc_with_text(e.path(), name)
    }).collect();
    docs.sort_by(|(a, _), (b, _)| b.day.cmp(&a.day).then(b.modified.cmp(&a.modified)).then(a.name.cmp(&b.name)));
    docs
}

pub fn list(project: &Path) -> Vec<Doc> {
    list_with_text(project).into_iter().map(|(d, _)| d).collect()
}

pub fn named(project: &Path, said: &str) -> Result<Doc> {
    let said = said.trim().replace('\\', "/");
    let name = said.rsplit('/').next().unwrap_or_default();
    ensure!(!name.is_empty(), "Name a handoff doc");
    let folder = dir(project);
    if let Some((parent, _)) = said.rsplit_once('/') {
        let p = Path::new(parent);
        let p = if p.is_absolute() { p.to_path_buf() } else { plain_path(project).join(p) };
        ensure!(matches!((p.canonicalize(), folder.canonicalize()), (Ok(a), Ok(b)) if a == b), "Only a doc directly in {} can be used", forward(&folder));
    }
    // Fast path: match an exact filename (or exact stem + `.md`) directly before scanning all docs.
    if !is_symlink_or_reparse(&folder) && !name.contains(['/', '\\', '\0']) {
        let candidates: [String; 2] = [name.to_owned(), format!("{name}.md")];
        let count = if name.to_ascii_lowercase().ends_with(".md") { 1 } else { 2 };
        for cand in &candidates[..count] {
            let direct = folder.join(cand);
            if direct.is_file() && !is_symlink_or_reparse(&direct) {
                // On case-insensitive filesystems, confirm the actual directory entry casing matches.
                let exact_case = direct.canonicalize().ok()
                    .and_then(|c| c.file_name().map(|n| n.to_string_lossy() == *cand))
                    .unwrap_or(false);
                if exact_case {
                    if let Some((doc, _)) = build_doc_with_text(direct, cand.clone()) {
                        return Ok(doc);
                    }
                }
            }
        }
    }
    // Every name ends with `.md`. The name as it was given comes before one that only resembles it.
    let stem = |d: &Doc| d.name[..d.name.len() - 3].to_owned();
    let docs = list(project);
    let place = docs.iter().position(|d| d.name == name)
        .or_else(|| docs.iter().position(|d| stem(d) == name))
        .or_else(|| docs.iter().position(|d| d.name.eq_ignore_ascii_case(name)))
        .or_else(|| docs.iter().position(|d| stem(d).eq_ignore_ascii_case(name)));
    place.and_then(|at| docs.into_iter().nth(at))
        .with_context(|| format!("No handoff doc named {name} in {}. List them with  entomatica handoffs", forward(&folder)))
}

pub(crate) fn marker(line: &str) -> Option<&str> {
    let path = line.trim().strip_prefix("<!--")?.strip_suffix("-->")?.trim_start().strip_prefix("handoff:")?.trim();
    (!path.is_empty()).then_some(path)
}

pub fn of_prompt(prompt: &str) -> Option<String> {
    prompt.lines().find_map(marker).map(str::to_owned)
        .or_else(|| prompt.lines().rev().find_map(|l| l.trim().strip_prefix("Full handoff:")).map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()))
}

fn path_key(path: &Path) -> String {
    let resolved = path.canonicalize().unwrap_or_else(|_| plain_path(path));
    let s = forward(&plain_path(&resolved));
    if cfg!(windows) { s.to_ascii_lowercase() } else { s }
}

fn doc_ref_key(project: &Path, said: &str) -> String {
    let p = Path::new(said);
    let full = if p.is_absolute() { p.to_path_buf() } else { plain_path(project).join(p) };
    path_key(&full)
}

pub fn written(project: &Path, file: &str) -> Option<String> {
    let path = Path::new(file);
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if !path.is_absolute() || !name.ends_with(".md") || name == "readme.md" { return None; }
    let (parent, folder) = (forward(&plain_path(path.parent()?)), forward(&dir(project)));
    (if cfg!(windows) { parent.eq_ignore_ascii_case(&folder) } else { parent == folder }).then(|| forward(path))
}

pub fn rows(db: &mut Board) -> Result<Vec<Value>> {
    let (project, tasks, writers) = (db.project.clone(), db.snapshot()?.tasks, db.facts("handoff")?);
    let mut started_by_doc: HashMap<String, (u32, String)> = HashMap::new();
    for t in &tasks {
        if let Some(s) = of_prompt(&t.prompt) {
            started_by_doc.insert(doc_ref_key(&project, &s), (t.id, t.state.clone()));
        }
    }
    let mut writer_by_doc: HashMap<String, u32> = HashMap::new();
    for (id, s) in &writers {
        writer_by_doc.insert(doc_ref_key(&project, s), *id);
    }
    Ok(list(&project).into_iter().map(|doc| {
        let key = path_key(&doc.file);
        let started = started_by_doc.get(&key);
        let by = writer_by_doc.get(&key).copied();
        json!({ "name": doc.name, "path": forward(&doc.file), "day": doc.day, "title": doc.title, "section": doc.section, "status": doc.status, "schema": doc.schema, "task": started.map(|(id, _)| *id), "state": started.map(|(_, st)| st.clone()), "by": by })
    }).collect())
}

pub fn search(project: &Path, words: &[String]) -> Vec<Value> {
    let wanted: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    if wanted.is_empty() { return Vec::new(); }
    list_with_text(project).into_iter().filter_map(|(doc, text)| {
        if text.is_empty() { return None; }
        let low = text.to_lowercase();
        wanted.iter().all(|w| low.contains(w)).then(|| {
            let found = text.lines().find(|l| l.to_lowercase().contains(&wanted[0])).unwrap_or_default().trim();
            json!({ "handoff": doc.name, "title": doc.title, "day": doc.day, "match": clip_chars(found, 200) })
        })
    }).collect()
}

pub fn request(db: &Board) -> Result<String> {
    let folder = dir(&db.project);
    let own = folder.join("README.md");
    let guide = if own.is_file() { own } else {
        let home = home::dir()?;
        fs::create_dir_all(&home)?;
        let file = home.join("HANDOFF-GUIDE.md");
        if fs::read_to_string(&file).ok().as_deref() != Some(GUIDE) { fs::write(&file, GUIDE).with_context(|| format!("Cannot write {}", file.display()))?; }
        file
    };
    Ok([
        REQUEST.to_owned(),
        format!("Follow the guide at {}: its sections, word budgets and template. Include the YAML frontmatter and a self-contained ## Handoff prompt section (mission, baseline, preflight re-check commands, hard boundaries, ordered steps with done-when gates, and at most 5 Read First pointers). Check each State claim against a tool result from this session; put anything unconfirmed under Unverified and list any dirty or in-flight files explicitly.", forward(&guide)),
        format!("Save it as {}/{}-<short-kebab-name>.md: that folder is in the project folder, not your own worktree, and the board lists it.", forward(&folder), db.clock("%Y-%m-%d")?),
        "Do not start the work it describes. Reply with the doc's path.".to_owned(),
    ].join(" "))
}

pub fn archive(db: &mut Board, said: &str) -> Result<(String, String)> {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let project = db.project.clone();
    let doc = named(&project, said)?;
    let target_key = path_key(&doc.file);
    let started = db.snapshot()?.tasks.into_iter().rev().find(|t| of_prompt(&t.prompt).is_some_and(|p| doc_ref_key(&project, &p) == target_key));
    let day = format!("{} {} {}", db.clock("%d")?.trim_start_matches('0'), MONTHS[db.clock("%m")?.parse::<usize>().unwrap_or(1).clamp(1, 12) - 1], db.clock("%Y")?);
    let note = match &started {
        Some(t) if t.state == "done" => format!("**Archived {day} by Entomatica: task #{} ({}), started from this handoff, is done.**", t.id, t.title.split_whitespace().collect::<Vec<_>>().join(" ")),
        _ => format!("**Archived {day} by Entomatica.**"),
    };
    let raw = read_doc_capped(&doc.file)?;
    let text = strip_bom(&raw);
    let (bom, eol) = (if text.len() < raw.len() { "\u{feff}" } else { "" }, if text.contains("\r\n") { "\r\n" } else { "\n" });
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let mut body = if lines.first() == Some(&"---") { lines.iter().skip(1).position(|l| *l == "---" || *l == "...").map_or(0, |c| c + 2) } else { 0 };
    while body + 1 < lines.len() && lines[body].trim().is_empty() { body += 1; }
    let (front, rest) = lines.split_at(body.min(lines.len()));
    let mut out = front.to_vec();
    let tail = if rest.first().is_some_and(|l| heading(l).is_some_and(|(lvl, _)| lvl == 1)) { out.extend([rest[0], "", note.as_str()]); &rest[1..] } else { out.push(note.as_str()); rest };
    if tail.first().is_some_and(|l| !l.trim().is_empty()) { out.push(""); }
    out.extend(tail);
    let content = format!("{bom}{}", out.join(eol));
    let folder = dir(&project).join("archive");
    ensure!(!is_symlink_or_reparse(&folder), "{} is a symlink", forward(&folder));
    fs::create_dir_all(&folder)?;
    ensure!(folder.is_dir() && !is_symlink_or_reparse(&folder), "{} is not a folder", forward(&folder));
    let (stem, stamp, mut target) = (doc.name.strip_suffix(".md").unwrap_or(&doc.name), db.clock("%Y%m%d-%H%M%S")?, None);
    for n in 0..1000 {
        let cand = folder.join(match n { 0 => doc.name.clone(), 1 => format!("{stem}-{stamp}.md"), n => format!("{stem}-{stamp}-{n}.md") });
        match fs::OpenOptions::new().write(true).create_new(true).open(&cand) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(content.as_bytes()) { drop(f); let _ = fs::remove_file(&cand); return Err(e).with_context(|| format!("Cannot write {}", cand.display())); }
                target = Some(cand);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("Cannot write {}", cand.display())),
        }
    }
    let target = target.context("Could not find an unused name in the archive")?;
    if let Err(e) = fs::remove_file(&doc.file) {
        // Still listed where it was, so it is not archived, and no copy stays to be taken for it.
        let _ = fs::remove_file(&target);
        return Err(e).with_context(|| format!("Cannot remove {}", doc.file.display()));
    }
    let root = format!("{}/", forward(&plain_path(&project)));
    let within = |p: &Path| { let s = forward(&plain_path(p)); s.strip_prefix(&root).map(str::to_owned).unwrap_or(s) };
    Ok((within(&doc.file), within(&target)))
}

pub fn redact(text: &str) -> String {
    const MASK: &[u8] = b"[redacted]";
    let out = redact_text(text);
    let (b, mut res, mut i) = (out.as_bytes(), Vec::with_capacity(out.len()), 0);
    while i < b.len() {
        let boundary = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if boundary && b[i..].len() >= 6 && b[i..i + 6].eq_ignore_ascii_case(b"bearer") {
            let gap = b[i + 6..].iter().take_while(|&&c| c == b' ' || c == b'\t').count();
            if gap > 0 && b[i + 6 + gap..].starts_with(MASK) { res.extend_from_slice(MASK); i += 6 + gap + MASK.len(); continue; }
        }
        res.push(b[i]);
        i += 1;
    }
    String::from_utf8(res).unwrap_or(out)
}

fn portable(text: &str) -> String {
    let kept: Vec<&str> = text.lines().map(|l| {
        let low = l.trim().to_ascii_lowercase();
        if (low.starts_with("[attached image: ") || low.starts_with("[attached file: ")) && low.ends_with(']') { "[attachment omitted]" } else { l }
    }).collect();
    redact(kept.join("\n").replace(['\x1b', '\0'], "").trim())
}

fn excerpt(text: &str, budget: usize) -> String {
    let len = text.chars().count();
    if len <= budget { return text.to_owned(); }
    let front = budget.saturating_sub(GAP.chars().count()) / 2;
    let back = budget.saturating_sub(GAP.chars().count()) - front;
    format!("{}{GAP}{}", text.chars().take(front).collect::<String>(), text.chars().skip(len - back).collect::<String>())
}

fn boards_own(prompt: &str) -> bool {
    let p = prompt.trim_start();
    p.starts_with("<!-- handoff:") || crate::hooks::not_typed(prompt) || p.starts_with("Messages were left for this task.") || [REQUEST, CARRY_ON, ENVELOPE].iter().any(|s| prompt.contains(s))
}

/// Whether a turn's reply is what the board wrote for one that stopped on an error or at a limit
/// (`told` and `limited` in `hooks.rs`), and no answer of the session's.
fn stopped(reply: &str) -> bool {
    let reply = reply.trim();
    let limit = ["Claude", "Codex", "Grok", "Antigravity"].iter().any(|who| {
        let which = reply.strip_prefix(who).and_then(|rest| rest.strip_prefix(" stopped at "));
        which.is_some_and(|which| {
            let which = which.split(": ").next().unwrap_or_default();
            which == "a usage limit" || (which.starts_with("the ") && which.ends_with(" limit"))
        })
    });
    !reply.contains('\n')
        && (limit
            || reply.starts_with("Stopped on an error:")
            || reply.starts_with("Stopped on a billing or subscription problem:"))
}

// A program reports a prompt with its own line ends, and may have spaces for tabs, so two texts are
// compared without their blanks.
fn solid(text: &str) -> impl Iterator<Item = char> + '_ { text.chars().filter(|c| !c.is_whitespace() && !c.is_control()) }

pub(crate) fn is_follow_up(original: &str, prompt: &str) -> bool {
    let g = prompt.trim();
    if g.is_empty() || boards_own(prompt) { return false; }
    // The board keeps the start of a long prompt, with a mark where it was cut.
    let first = solid(g).eq(solid(original)) || g.strip_suffix('…').is_some_and(|s| {
        let mut whole = solid(original);
        s.chars().count() >= crate::board::TURN_TEXT && solid(s).all(|c| whole.next() == Some(c))
    });
    !first
}

pub fn follow_ups(db: &Board, id: u32, original: &str) -> Result<Vec<String>> {
    Ok(db.turns(id, 200)?.into_iter().map(|t| t.prompt).filter(|p| is_follow_up(original, p)).collect())
}

fn one_line(text: &str, budget: usize) -> String {
    excerpt(&portable(text).lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" "), budget).replace('\n', " ")
}

fn progress_summary(db: &Board, task: &Task, more: &Value) -> Result<Option<String>> {
    let mut lines = Vec::new();
    let mut labeled = |k: &str, v: &str, cap: usize| { let s = one_line(v, cap); if !s.is_empty() { lines.push(format!("{k}: {s}")); } };
    labeled("Status line", &task.line, 240);
    if let Some(lim) = more["limit"]["text"].as_str() { labeled("Limit", lim, 240); }
    if let Some(todos) = more["todos"].as_array() {
        let open: Vec<String> = todos.iter().filter(|t| t["status"].as_str() != Some("completed")).filter_map(|t| {
            let txt = one_line(t["content"].as_str().unwrap_or_default(), 120);
            (!txt.is_empty()).then(|| format!("[{}] {txt}", if t["status"].as_str() == Some("in_progress") { ">" } else { " " }))
        }).take(4).collect();
        if !open.is_empty() { lines.push(format!("Open todos: {}", open.join("; "))); }
    }
    let mut push_rev = |title: &str, items: Vec<String>| if !items.is_empty() { lines.push(title.to_owned()); lines.extend(items.into_iter().rev()); };
    if let Some(steps) = more["timeline"].as_array() {
        push_rev("Recent timeline:", steps.iter().rev().filter_map(|s| {
            let (txt, tm) = (one_line(s["text"].as_str().unwrap_or_default(), 160), one_line(s["time"].as_str().unwrap_or_default(), 16));
            (!txt.is_empty()).then(|| if tm.is_empty() { format!("- {txt}") } else { format!("- {tm} {txt}") })
        }).take(5).collect());
    }
    push_rev("Recent events:", db.recent_events(task.id, 20)?.into_iter().filter(|e| !matches!(e.kind.as_str(), "hook" | "added") && !e.data.trim().is_empty()).rev().take(5)
        .filter_map(|e| { let (k, d) = (one_line(&e.kind, 32), one_line(&e.data, 180)); (!k.is_empty() && !d.is_empty()).then(|| format!("- {k}: {d}")) }).collect());
    let flag = one_line(&task.flag, 40);
    if lines.is_empty() && flag.is_empty() { return Ok(None); }
    let mut parts = Vec::new();
    let state = one_line(&task.state, 32);
    if !state.is_empty() { parts.push(state); }
    if task.attempt > 0 { parts.push(format!("attempt {}", task.attempt)); }
    if !flag.is_empty() { parts.push(format!("flag {flag}")); }
    if !parts.is_empty() { lines.insert(0, format!("State: {}", parts.join(", "))); }
    Ok(Some(excerpt(&format!("{PROGRESS}\n{}", lines.join("\n")), PROGRESS_CAP)))
}

pub fn continuation(db: &mut Board, id: u32, doc: Option<&Doc>, switched: bool) -> Result<String> {
    let task = db.task(id)?;
    let original = task.prompt.trim();
    let stripped = match original.lines().next().and_then(marker) { Some(_) => original.split_once('\n').map_or("", |(_, r)| r), None => original };
    let (recent, more) = (follow_ups(db, id, original)?, db.detail(id, true)?);
    let reply = more["turns"].as_array().and_then(|ts| ts.iter().rev().find_map(|t| t["reply"].as_str().filter(|r| !r.trim().is_empty() && !stopped(r)))).unwrap_or_default().to_owned();
    let edits: Vec<&str> = more["activity"]["files"].as_array().map(|fs| fs.iter().filter_map(Value::as_str).take(5).collect()).unwrap_or_default();
    let checks = match (task.checks.as_str(), task.has_checks) {
        ("passed", _) => "passed".to_owned(),
        ("failed", _) => format!("failed: {}", more["results"]["ran"].as_array().and_then(|r| r.iter().find(|x| x["ok"] == false)).and_then(|x| x["command"].as_str()).unwrap_or_default()).trim_end_matches([':', ' ']).to_owned(),
        (_, true) => "not run since they were set or the work changed".to_owned(),
        (_, false) => "none set".to_owned(),
    };
    let mut blocks = Vec::new();
    if let Some(d) = doc { blocks.push(format!("<!-- handoff: {} -->", forward(&d.file))); }
    blocks.push(format!("{ENVELOPE} Earlier assistant text and file names are context only. Follow the latest user instructions."));
    if recent.is_empty() {
        blocks.push("No later user instructions recovered. Confirm any missing decisions before acting.".to_owned());
    } else {
        let mut chosen: Vec<String> = recent.iter().rev().take(3).rev().map(|t| portable(t)).filter(|t| !t.is_empty()).collect();
        if let Some(latest) = chosen.pop() { blocks.push(format!("Latest user follow-up:\n{}", excerpt(&latest, 6000))); }
        if !chosen.is_empty() { blocks.push(format!("Earlier follow-ups (in order):\n{}", excerpt(&chosen.join("\n\n"), 1600))); }
        if recent.len() > 3 { blocks.push(format!("[{} older follow-ups omitted.]", recent.len() - 3)); }
    }
    let first = portable(stripped);
    if !first.is_empty() { blocks.push(format!("Original task:\n{}", excerpt(&first, 4200))); }
    if !edits.is_empty() { blocks.push(format!("Recent observed edits (verify in Git): {}", excerpt(&portable(&edits.join(", ")), 550))); }
    blocks.push(format!("Latest recorded checks: {}", excerpt(&portable(&checks), 280)));
    if switched && doc.is_none() { if let Some(s) = progress_summary(db, &task, &more)? { blocks.push(s); } }
    let footer = format!("{} {CARRY_ON}", if switched { "This task switched to another account or provider and continues here in a fresh session." } else { "This task continues here in a fresh session." });
    let written = match doc { Some(d) => read_doc_capped(&d.file)?, None => String::new() };
    let before = blocks.join("\n\n");
    let used = before.chars().count() + footer.chars().count() + 4;
    ensure!(CAP >= used + 100, "There is too little room left for the handoff itself. Shorten the task's prompt");
    let room = CAP - used;
    let body = if !written.trim().is_empty() {
        let full = format!("Written handoff:\n{}", portable(strip_bom(&written)));
        if full.chars().count() <= room {
            full
        } else if let (Some(d), Some(distilled)) = (doc, section(&written)) {
            let shown = forward(&d.file);
            let body_text = portable(&distilled);
            let extra: Vec<String> = links(&written).into_iter().filter(|l| {
                let base = strip_line_suffix(l);
                !same_path(base, &shown) && !body_text.contains(l.as_str()) && !body_text.contains(base)
            }).collect();
            let mut parts = vec![
                format!("Written handoff (Handoff prompt section; full doc exceeded continuation budget — read Full handoff below for detailed State/History):\n{body_text}"),
                format!("Full handoff: {shown}"),
            ];
            if !extra.is_empty() {
                parts.push(format!("Referenced files:\n{}", extra.iter().map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n")));
            }
            parts.join("\n\n")
        } else {
            full
        }
    } else if !reply.trim().is_empty() {
        format!("Latest assistant reply:\n{}", portable(&reply))
    } else {
        "No written handoff or previous reply available.".to_owned()
    };
    Ok([before, excerpt(&body, room), footer].join("\n\n"))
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
        assert!(out.contains("continues here in a fresh session."));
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
            status: None,
            schema: None,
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

    // A task started from a doc is given the section's own text, whole, and nothing after it.
    #[test]
    fn a_prompt_section_keeps_its_code_blocks_and_ends_at_the_next_heading() {
        let ends = "```\ncargo test\n```\n\nThen fix it.\n\n```\ncargo run\n```";
        let inner = "Run this:\n\n```sh\n# all of it\ncargo test\n```\n\nThen stop.";
        let spoken = "```cargo test``` must pass.\n\nThen stop.";
        for (body, wanted) in [
            (ends.to_owned(), ends),
            (inner.to_owned(), inner),
            (spoken.to_owned(), spoken),
            (format!("```\n{spoken}\n```"), spoken),
            (format!("````md\n{inner}\n````"), inner),
            (format!("```text\n{inner}\n```"), inner),
            (format!("~~~\n{inner}\n~~~"), inner),
        ] {
            let doc = format!("# Doc\n\n```npm test``` passes.\n\n## Handoff prompt\n\n{body}\n\n## History\nOld.\n");
            assert_eq!(section(&doc).as_deref(), Some(wanted), "{body}");
            assert_eq!(section(&doc.replace('\n', "\r\n")).as_deref(), Some(wanted), "with CRLF: {body}");
        }
        for empty in ["", "```\n```", "\n \n"] {
            assert_eq!(section(&format!("## Handoff prompt\n{empty}\n## Next\nText\n")), None, "{empty:?}");
        }
    }

    #[test]
    fn a_byte_order_mark_hides_no_heading() {
        assert_eq!(title_of("\u{feff}# Drawers\n", "2026-12-01-x.md"), "Drawers");
        assert_eq!(section("\u{feff}## Handoff prompt\nSort them.\n").as_deref(), Some("Sort them."));
        let (whole, section) = prompt_of(Path::new("C:/work/site/docs/handoffs/x.md"), "\u{feff}# Drawers\n");
        assert_eq!((whole.as_str(), section), ("<!-- handoff: C:/work/site/docs/handoffs/x.md -->\n# Drawers\n", false));
    }

    #[test]
    fn a_doc_is_found_by_its_own_name_before_any_other() {
        let (_tmp, db) = board();
        let folder = dir(&db.project);
        fs::create_dir_all(&folder).unwrap();
        let mut names = vec!["2026-12-01-plan.md", "2026-12-01-plan.md.md"];
        if cfg!(not(windows)) {
            names.push("2026-12-01-Plan.md");
        }
        // The one written last is listed first.
        for (at, name) in names.iter().enumerate() {
            fs::write(folder.join(name), "# Plan\n").unwrap();
            let file = fs::File::options().write(true).open(folder.join(name)).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_000_000 + at as u64)).unwrap();
        }
        for (said, wanted) in [
            ("2026-12-01-plan.md", "2026-12-01-plan.md"),
            ("2026-12-01-plan", "2026-12-01-plan.md"),
            ("docs/handoffs/2026-12-01-plan.md.md", "2026-12-01-plan.md.md"),
        ] {
            assert_eq!(named(&db.project, said).unwrap().name, wanted, "{said}");
        }
        assert!(named(&db.project, "2026-12-01-PLAN.MD").unwrap().name.eq_ignore_ascii_case("2026-12-01-plan.md"));
        for said in ["", "..", "../2026-12-01-plan.md", "/2026-12-01-plan.md", "docs/handoffs/"] {
            assert!(named(&db.project, said).is_err(), "{said:?}");
        }
    }

    #[test]
    fn a_doc_with_no_date_has_the_day_it_was_written_by_this_computers_clock() {
        let (_tmp, db) = board();
        let file = dir(&db.project).join("undated.md");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "Notes\n").unwrap();
        for hour in 0..24 {
            let at = 1_790_000_000 + hour * 3600;
            let open = fs::File::options().write(true).open(&file).unwrap();
            open.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at)).unwrap();
            drop(open);
            assert_eq!(list(&db.project)[0].day, db.day(at as i64).unwrap(), "written at {at}");
        }
    }

    // One turn of a task that runs: what its session was given and how the turn ended.
    fn turn(db: &mut Board, id: u32, attempt: u32, prompt: &str, reply: &str) {
        for (prompt, reply) in [(Some(prompt), None), (None, Some(reply))] {
            assert!(db.hooked(id, attempt, &Hooked { prompt, reply, ..Hooked::default() }).unwrap());
        }
    }

    #[test]
    fn a_first_prompt_reported_with_other_blanks_is_no_follow_up() {
        let (_tmp, mut db) = board();
        let long = "Sort the drawers:\r\n\tbiggest first\r\n".repeat(400);
        for prompt in ["Sort the drawers:\r\n\tbiggest first\r\n", long.as_str()] {
            let id = seed_task(&mut db, prompt);
            let attempt = db.claim(Some(id)).unwrap().attempt;
            turn(&mut db, id, attempt, &prompt.replace("\r\n", "\n").replace('\t', "    "), "Sorted.");
            turn(&mut db, id, attempt, "Label them too", "Labelled.");
            assert_eq!(follow_ups(&db, id, prompt).unwrap(), ["Label them too"]);
        }
    }

    // What the board writes for a turn that stopped on an error is not the session's answer.
    #[test]
    fn a_stop_at_a_limit_does_not_replace_the_last_answer() {
        for stop in [
            "Claude stopped at the weekly limit: resets Dec 28, 8pm",
            "Codex stopped at a usage limit",
            "Stopped on an error: server_error",
            "Stopped on an error:",
            "Stopped on a billing or subscription problem: payment required",
        ] {
            let (_tmp, mut db) = board();
            let id = seed_task(&mut db, "Build the parser");
            let attempt = db.claim(Some(id)).unwrap().attempt;
            turn(&mut db, id, attempt, "Build the parser", "Codex stopped at the third test.\nThe parser is half done.");
            turn(&mut db, id, attempt, "Go on", stop);
            let out = continuation(&mut db, id, None, true).unwrap();
            assert!(out.contains("Latest assistant reply:\nCodex stopped at the third test.\nThe parser is half done."), "{stop}: {out}");
        }
    }

    #[test]
    fn a_snippet_of_the_summary_stays_on_one_line() {
        let cut = one_line(&"word ".repeat(100), 120);
        assert!(!cut.contains('\n') && cut.contains("omitted") && cut.chars().count() <= 120, "{cut:?}");
    }

    // A doc that could not leave the list is not in the archive either.
    #[cfg(windows)]
    #[test]
    fn a_doc_held_open_elsewhere_is_not_left_in_both_places() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_tmp, mut db) = board();
        let file = dir(&db.project).join("2026-12-01-plan.md");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "# Plan\n").unwrap();
        // Open for reading, and shared for reading only.
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(&file).unwrap();
        archive(&mut db, "2026-12-01-plan.md").unwrap_err();
        let left = fs::read_dir(dir(&db.project).join("archive")).unwrap().count();
        assert_eq!((file.exists(), left), (true, 0));
        drop(held);
        let (_, to) = archive(&mut db, "2026-12-01-plan.md").unwrap();
        assert_eq!((to.as_str(), file.exists()), ("docs/handoffs/archive/2026-12-01-plan.md", false));
    }

    #[test]
    fn continuation_switched_without_doc_omits_empty_summary() {
        let (_tmp, mut db) = board();
        let id = seed_task(&mut db, "Fresh task");
        let out = continuation(&mut db, id, None, true).unwrap();
        assert!(!out.contains(PROGRESS), "empty progress should omit summary:\n{out}");
        assert!(out.contains("No written handoff or previous reply available."));
    }

    #[test]
    fn v2_frontmatter_nested_fences_and_absolute_links() {
        let text = "\u{feff}---\n# YAML comment must not become H1\nschema: entomatica-handoff/v2\nstatus: partial # active\n---\n\n# Handoff: Auth refactor\n\n## Handoff prompt\n\n### Preflight Re-Check\n```bash\ngit status --short\n```\n\n### Execution Plan\n1. Update `C:/Users/me/repo/src/auth.rs:10-40`.\n\n```bash\ncargo test auth\n```\n\n## Reference Pointers\n- `C:/Users/me/Dev Stuff/Entomatica/src/handoff.rs:55`\n- `/home/me/repo/src/lib.rs:12`\n- `docs/spec.md`\n- Run `git status --short` and `cargo test --lib` (not paths).\n- Self: `C:/Users/me/repo/docs/handoffs/2026-12-26-auth.md`\n";
        assert_eq!(title_of(text, "fallback.md"), "Handoff: Auth refactor");
        let fm = strip_frontmatter(text).0.expect("frontmatter");
        assert_eq!(frontmatter_field(fm, "schema").as_deref(), Some("entomatica-handoff/v2"));
        assert_eq!(frontmatter_field(fm, "status").as_deref(), Some("partial"));
        let file = Path::new("C:/Users/me/repo/docs/handoffs/2026-12-26-auth.md");
        let (prompt, has_section) = prompt_of(file, text);
        assert!(has_section);
        // Inner code fences must remain intact (not stripped as an outer wrapper).
        assert!(prompt.contains("```bash\ngit status --short\n```"), "{prompt}");
        assert!(prompt.contains("```bash\ncargo test auth\n```"), "{prompt}");
        // Unmentioned absolute and relative paths are extracted; self and already-mentioned paths are excluded.
        assert!(prompt.contains("- C:/Users/me/Dev Stuff/Entomatica/src/handoff.rs:55"), "{prompt}");
        assert!(prompt.contains("- /home/me/repo/src/lib.rs:12"), "{prompt}");
        assert!(prompt.contains("- docs/spec.md"), "{prompt}");
        assert!(!prompt.contains("- C:/Users/me/repo/src/auth.rs"), "{prompt}");
        assert!(!prompt.contains("- C:/Users/me/repo/docs/handoffs/2026-12-26-auth.md"), "{prompt}");
        assert!(!prompt.contains("- git status"), "{prompt}");
        assert!(!prompt.contains("- cargo test"), "{prompt}");
    }

    #[test]
    fn continuation_prefers_handoff_prompt_when_full_doc_overflows() {
        let (_tmp, mut db) = board();
        let id = seed_task(&mut db, "Build feature");
        let doc_path = dir(&db.project).join("2026-12-26-big.md");
        fs::create_dir_all(doc_path.parent().unwrap()).unwrap();
        let huge_state = format!("## State\n{}\n", "Old verified history item. ".repeat(900));
        let doc_text = format!(
            "---\nschema: entomatica-handoff/v2\nstatus: partial\n---\n\n# Handoff: Big task\n\n## Handoff prompt\n\n### Hard Boundaries (Do Not)\n- Never touch production DB.\n\n### Execution Plan\n1. Finish `src/core.rs`. Done when `cargo test` passes.\n\n{huge_state}\n## Reference Pointers\n- `docs/architecture.md`\n"
        );
        fs::write(&doc_path, &doc_text).unwrap();
        let doc = Doc {
            name: "2026-12-26-big.md".to_owned(),
            file: doc_path,
            day: "2026-12-26".to_owned(),
            modified: 0,
            title: "Handoff: Big task".to_owned(),
            section: true,
            status: Some("partial".to_owned()),
            schema: Some("entomatica-handoff/v2".to_owned()),
        };
        let out = continuation(&mut db, id, Some(&doc), false).unwrap();
        assert!(out.chars().count() <= CAP);
        assert!(out.contains("Never touch production DB."), "{out}");
        assert!(out.contains("Finish `src/core.rs`."), "{out}");
        assert!(out.contains("Full handoff:"), "{out}");
        assert!(out.contains("- docs/architecture.md"), "{out}");
        assert!(!out.contains("Old verified history item."), "overflow should distill to Handoff prompt instead of middle-chopping:\n{out}");
    }
}
