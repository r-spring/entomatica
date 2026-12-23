//! Does a new task look like one that is already on the board? A warning for whoever adds it, from
//! the words alone. It never stops a task from being added.
//!
//! The signals and the scoring follow `duplicateSignals` and `findDuplicateCards` in
//! `tools/board.js`, from r-spring/entomatical `development/entomatica` at
//! 1a7e7f0 (GNU GPL version 3, by its LICENSE file). The list of common words is the original's,
//! with this project's name added; the rest of the code is new. What differs: the text is read
//! without a pattern library; an identifier is the original's own prefixes in any case, or any
//! capitals-hyphen-number such as `PROJ-12` that is not the name of a standard; and a path is any
//! name with a folder and an ending, where the original listed its own top folders.
use crate::board::Task;
use std::collections::BTreeSet;

// Words that say nothing about which piece of work is meant.
const COMMON: &str = "about after before board build card cards change check checks create doing done each edit entomatica entomatical extension feature file files finish from have into investigate issue just keep list make more need needs next only open plan prompt really review running session should show some start stop task tasks test tests that their them then there these they this through update using want when where which while with work working workspace write";

#[derive(Default)]
struct Signals {
    ids: BTreeSet<String>,
    paths: BTreeSet<String>,
    words: BTreeSet<String>,
}

pub struct Hit {
    pub id: u32,
    pub title: String,
    pub state: String,
    /// What the two share, in the order it counts: identifiers, files, then words.
    pub reasons: Vec<String>,
    score: usize,
}

// The prefixes the original took in any case, and names with a number that are standards and
// models, which two unrelated tasks may both mention.
const PREFIXES: [&str; 5] = ["fr", "bug", "gap", "m", "issue"];
const STANDARDS: [&str; 14] = [
    "utf", "sha", "md", "iso", "rfc", "gpt", "tls", "ssl", "aes", "rsa", "http", "ipv", "cp", "es",
];

// `F205`, `BUG-12`, `FR-09`, `PROJ-7`: a name people give one piece of work.
fn named(token: &str) -> bool {
    let bytes = token.as_bytes();
    let letters = bytes.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    let (word, rest) = token.split_at(letters);
    let rest = rest.as_bytes();
    if rest.is_empty() || letters == 0 {
        return false;
    }
    let numbered = |digits: &[u8]| !digits.is_empty() && digits.iter().all(u8::is_ascii_digit);
    match rest[0] {
        b'-' => {
            let low = word.to_ascii_lowercase();
            let capitals = word.bytes().all(|b| b.is_ascii_uppercase());
            numbered(&rest[1..])
                && (PREFIXES.contains(&low.as_str())
                    || (capitals && (2..=10).contains(&letters) && !STANDARDS.contains(&low.as_str())))
        }
        _ => letters == 1 && bytes[0].eq_ignore_ascii_case(&b'f') && (2..=4).contains(&rest.len()) && numbered(rest),
    }
}

// `some-plan-name`, as written between backticks or after "id:".
fn kebab(token: &str) -> bool {
    token.contains('-')
        && token
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

// `src/board.rs`: a folder, a name and an ending, and not an address on the web.
fn path_like(token: &str) -> Option<String> {
    let token = token.replace('\\', "/");
    if token.contains("//") || !token.contains('/') {
        return None;
    }
    let plain = token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
    let name = token.rsplit('/').next().unwrap_or_default();
    let ended = name
        .rsplit_once('.')
        .is_some_and(|(stem, ending)| !stem.is_empty() && !ending.is_empty() && ending.bytes().all(|b| b.is_ascii_alphanumeric()));
    (plain && ended).then(|| token.trim_start_matches("./").to_ascii_lowercase())
}

fn signals(text: &str) -> Signals {
    let mut found = Signals::default();
    // What surrounds a name or a path in a sentence is not part of it.
    let bare = |token: &'_ str| -> String {
        token
            .trim_start_matches(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/')))
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_owned()
    };
    let mut after_id = false;
    for raw in text.split_whitespace() {
        let token = bare(raw);
        if named(&token) {
            found.ids.insert(token.to_ascii_uppercase());
        } else if (after_id || (raw.starts_with('`') && raw.trim_end_matches(['.', ',', ';', ':', ')']).ends_with('`')))
            && kebab(&token)
        {
            found.ids.insert(token.clone());
        }
        if let Some(path) = path_like(&token) {
            found.paths.insert(path);
        }
        after_id = raw.eq_ignore_ascii_case("id:");
    }
    // The words that count are the title's: a prompt's own words are too many to mean much.
    let first = text.lines().next().unwrap_or_default().to_ascii_lowercase();
    for word in first.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        let word = word.trim_matches(['-', '_']);
        if word.len() >= 4 && !COMMON.split(' ').any(|common| common == word) {
            found.words.insert(word.to_owned());
        }
    }
    found
}

/// The words of a text that say something about what it is about: four letters or more, and not
/// among the common ones.
pub fn words(text: &str) -> BTreeSet<String> {
    let low = text.to_ascii_lowercase();
    low.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .map(|word| word.trim_matches(['-', '_']))
        .filter(|word| word.len() >= 4 && !COMMON.split(' ').any(|common| common == *word))
        .map(str::to_owned)
        .collect()
}

/// Does a lowered text hold these words as words, not as part of longer ones?
pub fn holds_word(low: &str, phrase: &str) -> bool {
    let inside = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    low.match_indices(phrase).any(|(at, _)| {
        let before = at == 0 || !inside(low.as_bytes()[at - 1]);
        let after = low.as_bytes().get(at + phrase.len()).is_none_or(|byte| !inside(*byte));
        before && after
    })
}

/// The tasks still open that a new one looks like, most alike first, at most three.
pub fn overlap(title: &str, prompt: &str, tasks: &[Task], parent: Option<u32>) -> Vec<Hit> {
    let draft = signals(&format!("{title}\n{prompt}"));
    if draft.ids.is_empty() && draft.paths.is_empty() && draft.words.len() < 3 {
        return Vec::new();
    }
    let mut hits: Vec<Hit> = tasks
        .iter()
        // A subtask is expected to sound like the task it is part of.
        .filter(|task| task.state != "done" && Some(task.id) != parent)
        .filter_map(|task| {
            let first = task.prompt.lines().next().unwrap_or_default();
            let other = signals(&format!("{}\n{first}", task.title));
            let mut reasons = Vec::new();
            let mut score = 0;
            let ids: Vec<&str> = draft.ids.intersection(&other.ids).map(String::as_str).collect();
            if !ids.is_empty() {
                reasons.push(ids.iter().take(3).copied().collect::<Vec<_>>().join(", "));
                score += 10 * ids.len();
            }
            let paths: Vec<&str> = draft.paths.intersection(&other.paths).map(String::as_str).collect();
            if !paths.is_empty() {
                reasons.push(paths.iter().take(2).copied().collect::<Vec<_>>().join(", "));
                score += 8 * paths.len();
            }
            let words: Vec<&str> = draft.words.intersection(&other.words).map(String::as_str).collect();
            let fewer = draft.words.len().min(other.words.len());
            if words.len() >= 3 && words.len() * 2 >= fewer {
                reasons.push(format!(
                    "the words {}",
                    words.iter().take(4).copied().collect::<Vec<_>>().join(", ")
                ));
                score += words.len();
            }
            (score > 0).then(|| Hit {
                id: task.id,
                title: task.title.clone(),
                state: task.state.clone(),
                reasons,
                score,
            })
        })
        .collect();
    hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.id.cmp(&b.id)));
    hits.truncate(3);
    hits
}
