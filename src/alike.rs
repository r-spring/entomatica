//! Duplicate-task word/ID/path warning (never blocks adding a task).
//! Adapted from `duplicateSignals` and `findDuplicateCards` in `tools/board.js`, r-spring/entomatical
//! `development/entomatica` @ 1a7e7f0 (GNU GPL version 3). Regex-free Rust with binary-searched stopwords.
use crate::board::Task;
use crate::util::text::clip_chars;
use std::collections::BTreeSet;

const COMMON: &[&str] = &[
    "about", "after", "before", "board", "build", "card", "cards", "change", "check", "checks",
    "create", "doing", "done", "each", "edit", "entomatica", "entomatical", "extension", "feature",
    "file", "files", "finish", "from", "have", "into", "investigate", "issue", "just", "keep",
    "list", "make", "more", "need", "needs", "next", "only", "open", "plan", "prompt", "really",
    "review", "running", "session", "should", "show", "some", "start", "stop", "task", "tasks",
    "test", "tests", "that", "their", "them", "then", "there", "these", "they", "this", "through",
    "update", "using", "want", "when", "where", "which", "while", "with", "work", "working",
    "workspace", "write",
];
const PREFIXES: [&str; 5] = ["fr", "bug", "gap", "m", "issue"];
const STANDARDS: [&str; 14] = ["utf", "sha", "md", "iso", "rfc", "gpt", "tls", "ssl", "aes", "rsa", "http", "ipv", "cp", "es"];

#[derive(Default)]
struct Signals { ids: BTreeSet<String>, paths: BTreeSet<String>, words: BTreeSet<String>, body_words: BTreeSet<String> }

pub struct Hit { pub id: u32, pub title: String, pub state: String, pub reasons: Vec<String>, score: usize }

fn named(token: &str) -> bool {
    let bytes = token.as_bytes();
    let letters = bytes.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    let (word, rest) = (&token.as_bytes()[..letters], &token.as_bytes()[letters..]);
    if rest.is_empty() || letters == 0 { return false; }
    let digits = |d: &[u8]| !d.is_empty() && d.iter().all(u8::is_ascii_digit);
    match rest[0] {
        b'-' => {
            let low = token[..letters].to_ascii_lowercase();
            digits(&rest[1..]) && (PREFIXES.contains(&low.as_str())
                || (word.iter().all(u8::is_ascii_uppercase) && (2..=10).contains(&letters) && !STANDARDS.contains(&low.as_str())))
        }
        _ => letters == 1 && bytes[0].eq_ignore_ascii_case(&b'f') && (2..=4).contains(&rest.len()) && digits(rest),
    }
}

fn path_like(token: &str) -> Option<String> {
    let t = token.replace('\\', "/");
    if t.contains("//") || !t.contains('/') { return None; }
    let plain = t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
    let ended = t.rsplit('/').next().unwrap_or_default().rsplit_once('.')
        .is_some_and(|(s, e)| !s.is_empty() && !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric()));
    (plain && ended).then(|| t.trim_start_matches("./").to_ascii_lowercase())
}

fn signals(text: &str) -> Signals {
    let (mut found, mut after_id) = (Signals::default(), false);
    for raw in text.split_whitespace() {
        let token = raw.trim_start_matches(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/')))
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        let is_kebab = token.contains('-') && token.split('-').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
        if named(token) {
            found.ids.insert(token.to_ascii_uppercase());
        } else if (after_id || (raw.starts_with('`') && raw.trim_end_matches(['.', ',', ';', ':', ')']).ends_with('`'))) && is_kebab {
            found.ids.insert(token.to_owned());
        }
        if let Some(p) = path_like(token) { found.paths.insert(p); }
        after_id = raw.eq_ignore_ascii_case("id:");
    }
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    found.words = words(first);
    if !rest.is_empty() {
        found.body_words = words(&clip_chars(rest, 500));
    }
    found
}

pub fn words(text: &str) -> BTreeSet<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .map(|w| w.trim_matches(['-', '_']))
        .filter(|w| w.len() >= 4 && COMMON.binary_search(w).is_err())
        .map(str::to_owned).collect()
}

pub fn holds_word(low: &str, phrase: &str) -> bool {
    let inside = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    low.match_indices(phrase).any(|(at, _)| {
        (at == 0 || !inside(low.as_bytes()[at - 1])) && low.as_bytes().get(at + phrase.len()).is_none_or(|b| !inside(*b))
    })
}

pub fn overlap(title: &str, prompt: &str, tasks: &[Task], parent: Option<u32>) -> Vec<Hit> {
    let draft = signals(&format!("{title}\n{}", clip_chars(prompt, 4096)));
    if draft.ids.is_empty() && draft.paths.is_empty() && draft.words.len() < 3 && draft.body_words.len() < 4 { return Vec::new(); }
    let mut hits: Vec<Hit> = tasks.iter().filter(|t| t.state != "done" && Some(t.id) != parent).filter_map(|task| {
        let other = signals(&format!("{}\n{}", task.title, clip_chars(&task.prompt, 4096)));
        let (mut reasons, mut score) = (Vec::new(), 0);
        fn shared<'a>(a: &'a BTreeSet<String>, b: &'a BTreeSet<String>) -> Vec<&'a str> { a.intersection(b).map(String::as_str).collect() }
        let (ids, paths, wds) = (shared(&draft.ids, &other.ids), shared(&draft.paths, &other.paths), shared(&draft.words, &other.words));
        if !ids.is_empty() { reasons.push(ids.iter().take(3).copied().collect::<Vec<_>>().join(", ")); score += 10 * ids.len(); }
        if !paths.is_empty() { reasons.push(paths.iter().take(2).copied().collect::<Vec<_>>().join(", ")); score += 8 * paths.len(); }
        if wds.len() >= 3 && wds.len() * 2 >= draft.words.len().min(other.words.len()) {
            reasons.push(format!("the words {}", wds.iter().take(4).copied().collect::<Vec<_>>().join(", ")));
            score += wds.len();
        } else {
            let body = shared(&draft.body_words, &other.body_words);
            if body.len() >= 4 && body.len() * 3 >= draft.body_words.len().min(other.body_words.len()) * 2 {
                reasons.push(format!("the words {}", body.iter().take(4).copied().collect::<Vec<_>>().join(", ")));
                score += body.len();
            }
        }
        (score > 0).then(|| Hit { id: task.id, title: task.title.clone(), state: task.state.clone(), reasons, score })
    }).collect();
    hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.id.cmp(&b.id)));
    hits.truncate(3);
    hits
}
