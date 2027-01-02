//! Deterministic $O(n)$ prompt classifier with zero regex engine and zero post-hoc leakage.

use crate::longhorizen_core::types::{Family, Operation, Role, Score, Sha256Hex, Sources, TaskBucket};

/// Opening marker of an attached Long Horizon plan block.
pub const HORIZON_PREFIX: &str = "\n\n[Long Horizon v1]\n";
/// Closing marker of an attached Long Horizon plan block.
pub const HORIZON_SUFFIX: &str = "\n[/Long Horizon]";

/// Output of classifying a prompt before execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassificationResult {
    /// Classified bucket tuple.
    pub bucket: TaskBucket,
    /// SHA-256 digest of the stripped prompt text.
    pub input_digest: Sha256Hex,
    /// Family-specific boundary guidance.
    pub boundary: &'static str,
}

struct FamilyRule {
    family: Family,
    boundary: &'static str,
    words: &'static [&'static str],
    phrases: &'static [&'static str],
    window: Option<(&'static [&'static str], &'static [&'static str])>,
}

const fn frule(
    family: Family,
    boundary: &'static str,
    words: &'static [&'static str],
    phrases: &'static [&'static str],
    window: Option<(&'static [&'static str], &'static [&'static str])>,
) -> FamilyRule {
    FamilyRule { family, boundary, words, phrases, window }
}

const MAT: &[&str] = &["material", "materials"];
const TEX_CTX: &[&str] = &["3d", "pbr", "shader", "godot", "blender", "mesh", "render", "surface", "roughness", "albedo", "metallic", "texture", "uv"];
const GENERAL_BOUNDARY: &str = "Consider missing inputs and a case where no change is correct.";

const FAMILY_RULES: &[FamilyRule] = &[
    frule(Family::Texture, "Check imports, dimensions, seams and rounding on a fresh input.",
     &["texture", "textures", "roughness", "albedo", "metallic", "pbr", "shader", "shaders", "dds", "bc7", "material-editor", "texture-tool"],
     &["normal map", "normal maps", "uv map", "uv maps"], Some((MAT, TEX_CTX))),
    frule(Family::Mesh, "Check winding, open edges and valid shapes as well as rejected ones.",
     &["mesh", "meshes", "vertices", "topology", "geometry", "godot", "3d", "mesh-editor", "cad-tool", "gltf", "glb", "stl", "hull", "rigging"],
     &["character model", "flight controls"], None),
    frule(Family::Motion, "Check units, endpoint and wraparound against a reference.",
     &["animation", "motion", "clock", "movement", "timing", "physics", "storyboard", "storyboards", "screenplay", "video", "veo", "clip", "clips"],
     &["each tick first adds"], None),
    frule(Family::Build, "Distinguish a fresh result from stale output and account for earlier errors.",
     &["compact", "refactor", "simplify", "codebase", "compiler", "compile", "build", "ci", "pipeline", "worktree", "worktrees", "branches", "github", "git", "hardening", "rust", "typescript", "python", "untested"],
     &["test suite"], None),
    frule(Family::Browser, "Check the primary interaction, empty state, keyboard path and existing behavior.",
     &["browser", "playwright", "webview", "website", "ui", "button", "layout", "double-click", "toolbar", "sidebar", "popover", "theme", "css", "html", "frontend"],
     &["landing page"], None),
    frule(Family::Import, "Compare before and after counts, duplicates, missing data and repeated input.",
     &["import", "ingest", "migrate", "migration", "transfer", "dns", "hosting", "cloudflare", "backfill", "sync"], &[], None),
    frule(Family::Validation, "Distinguish a valid input from a boundary case, a missing field and an invalid input.",
     &["validate", "validation", "parse", "parser", "schema", "verify", "verification", "audit", "lint", "style-preset"], &[], None),
    frule(Family::Research, "Map claims to sources and identify conflicting or missing evidence.",
     &["research", "investigate", "source", "sources", "citation", "citations", "compare", "pricing", "price", "quote", "quotes", "supplier", "suppliers", "email", "emails", "inbox", "briefing", "proposal"],
     &["action items"], Some((MAT, &["approach"]))),
    frule(Family::Reporting, "Reconcile denominators, exclusions and unknowns with the source records.",
     &["report", "analyze", "analyse", "data", "statistics", "cards", "summary", "summarize", "dashboard", "metrics", "catalog"], &[], None),
    frule(Family::Design, "Check audience, constraints and an alternative against the same rubric.",
     &["design", "creative", "write", "redesign", "draft", "story", "critique"], &[], None),
];

const OP_RULES: &[(Operation, &[&str], &[&str])] = &[
    (Operation::Diagnose, &["fix", "debug", "diagnose", "troubleshoot", "broken", "failing", "crash", "error", "bug"], &[]),
    (Operation::Transform, &["compact", "convert", "migrate", "transfer", "update", "edit", "refactor", "simplify", "overhaul", "harden", "hardening", "rebuild", "upgrade"], &[]),
    (Operation::Critique, &["review", "critique", "style-preset"], &[]),
    (Operation::Test, &["test", "tests"], &[]),
    (Operation::Validate, &["validate", "verify", "audit", "schema", "lint"], &[]),
    (Operation::Synthesize, &["compare", "research", "analyze", "analyse", "summarize", "summarise", "triage", "email", "emails", "inbox", "pricing", "price"], &["action items", "bring up"]),
];

const JOIN_WORDS: &[&str] = &["reconcile", "join", "crosswalk", "counterparts", "relocated", "compare", "across", "repositories", "repo", "repos", "modules", "worktree", "worktrees", "branch", "branches", "email", "emails"];
const JOIN_PHRASES: &[&str] = &["multiple files", "all of them"];
const COORD_WORDS: &[&str] = &["subagent", "subagents", "swarm"];
const COORD_PHRASES: &[&str] = &["worker card", "worker cards", "fan-out", "fan out", "fanout", "across the team"];

/// Strips an attached `[Long Horizon v1] ... [/Long Horizon]` block from prompt text.
pub fn strip_horizon_block(text: &str) -> String {
    let Some(marker) = text.rfind(HORIZON_PREFIX) else { return text.trim().to_string(); };
    let after_prefix = marker.saturating_add(HORIZON_PREFIX.len());
    let Some(rel_end) = text[after_prefix..].find(HORIZON_SUFFIX) else { return text.trim().to_string(); };
    let (before, after) = (text[..marker].trim(), text[after_prefix.saturating_add(rel_end).saturating_add(HORIZON_SUFFIX.len())..].trim());
    match (before.is_empty(), after.is_empty()) {
        (false, false) => format!("{before}\n\n{after}"),
        (false, true) => before.to_string(),
        (true, false) => after.to_string(),
        (true, true) => String::new(),
    }
}

/// Classifies a prompt using deterministic ASCII word-boundary and phrase-window rules.
pub fn classify_prompt(raw_text: &str) -> ClassificationResult {
    let original = strip_horizon_block(raw_text);
    let input_digest = Sha256Hex::hash_bytes(original.as_bytes());
    let full = original.to_ascii_lowercase();
    let lead = first_paragraph(&full);
    let (family, boundary) = match_family(lead).or_else(|| match_family(&full)).unwrap_or((Family::General, GENERAL_BOUNDARY));
    let operation = pick_operation(lead).or_else(|| pick_operation(&full)).unwrap_or(Operation::Generate);
    let complexity = compute_complexity(&full, &original);
    let difficulty = compute_difficulty(&full, family, operation, complexity);
    let sources = if has_any_word(&full, JOIN_WORDS) || has_any_phrase(&full, JOIN_PHRASES) { Sources::Join } else { Sources::Single };
    let role = if has_any_word(&full, COORD_WORDS)
        || has_word_prefix(&full, "orchestrat")
        || has_word_prefix(&full, "coordinat")
        || has_any_phrase(&full, COORD_PHRASES)
    { Role::Coordinator } else { Role::Standalone };
    ClassificationResult { bucket: TaskBucket { family, operation, complexity, difficulty, role, sources }, input_digest, boundary }
}

fn match_family(s: &str) -> Option<(Family, &'static str)> {
    FAMILY_RULES.iter().find_map(|r| {
        let hit = has_any_word(s, r.words)
            || has_any_phrase(s, r.phrases)
            || r.window.is_some_and(|(a, b)| has_window_pair(s, a, b, 60))
            || (r.family == Family::Validation && s.contains("are missing. how many are present") && has_word(s, "records"));
        hit.then_some((r.family, r.boundary))
    })
}

fn pick_operation(s: &str) -> Option<Operation> {
    OP_RULES.iter().find_map(|&(op, words, phrases)| {
        let extra = match op {
            Operation::Diagnose => starts_with_why_question(s),
            Operation::Validate => has_word(s, "check") && !is_check_messages_phrase(s),
            _ => false,
        };
        (has_any_word(s, words) || has_any_phrase(s, phrases) || extra).then_some(op)
    })
}

fn compute_complexity(full: &str, original: &str) -> Score {
    let (steps, len) = (count_numbered_steps(original), original.trim().len());
    let val = if has_any_word(full, &["distributed", "cross-machine", "multi-host", "multi-wave", "5-wave"])
        || has_any_phrase(full, &["boil the ocean", "full 1.0", "every character", "entire codebase"])
        || (has_word(full, "swarm") && has_any_word(full, &["wave", "waves", "phase", "phases", "all", "rebuild", "full"]))
    { 5 } else if has_any_word(full, &["pipeline", "integration", "overhaul", "hardening", "subagent", "subagents", "swarm", "wave", "waves", "multi-step"])
        || has_word_prefix(full, "orchestrat")
        || has_any_phrase(full, &["end-to-end", "end to end", "zero-downtime", "zero downtime", "no downtime", "seamless transfer", "seemless transfer", "full-on", "full on", "fan-out", "fan out"])
        || (steps >= 4 && len >= 500)
    { 4 } else if has_any_word(full, &["modules", "repositories", "repo", "repos", "worktree", "worktrees", "branch", "branches", "across"])
        || has_any_phrase(full, &["multiple files", "all of them", "3d model and", "controls and"])
        || steps >= 2 || len >= 400
    { 3 } else if has_any_word(full, &["typo", "rename"]) || has_any_phrase(full, &["single line", "one line", "download this file"])
    { 1 } else { 2 };
    Score::clamped(val)
}

fn compute_difficulty(full: &str, family: Family, op: Operation, c: Score) -> Score {
    let val = if has_any_phrase(full, &["boil the ocean", "full 1.0", "zero-downtime", "zero downtime", "no downtime", "reverse-engineer", "reverse engineer"])
        || has_word(full, "hardening")
        || (family == Family::Research && (c.get() >= 3 || has_any_word(full, &["all", "conflict", "investigate", "unknown", "deep"])))
    { 5 } else if matches!(family, Family::Design | Family::Research)
        || c.get() >= 5
        || has_any_word(full, &["architecture", "overhaul", "redesign", "seamless", "seemless", "migration"])
        || has_any_phrase(full, &["full-on", "full on", "most accurate"])
    { 4 } else if matches!(op, Operation::Diagnose | Operation::Critique)
        || c.get() >= 4
        || has_any_phrase(full, &["edge case", "edge cases"])
        || has_any_word(full, &["subtle", "intermittent", "race", "deadlock"])
        || has_word_prefix(full, "ambigu")
    { 3 } else if c.get() == 1 { 1 } else { 2 };
    Score::clamped(val)
}

fn first_paragraph(text: &str) -> &str {
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let mut j = i + 1;
            while bytes.get(j).is_some_and(|c| matches!(c, b' ' | b'\t' | b'\r')) { j += 1; }
            if bytes.get(j) == Some(&b'\n') {
                let lead = text[..i].trim();
                return if lead.is_empty() { text } else { lead };
            }
        }
    }
    let lead = text.trim();
    if lead.is_empty() { text } else { lead }
}

const fn is_word_byte(b: u8) -> bool { b.is_ascii_alphanumeric() || b == b'_' }
fn step_after(s: &str) -> usize { s.chars().next().map_or(1, char::len_utf8) }

fn has_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() { return false; }
    let (hb, step, mut pos) = (haystack.as_bytes(), step_after(needle), 0);
    while let Some(rel) = haystack[pos..].find(needle) {
        let (start, end) = (pos + rel, pos + rel + needle.len());
        if (start == 0 || !is_word_byte(hb[start - 1])) && (end == hb.len() || !is_word_byte(hb[end])) { return true; }
        pos = start + step;
    }
    false
}

fn has_word_prefix(haystack: &str, prefix: &str) -> bool {
    if prefix.is_empty() || prefix.len() > haystack.len() { return false; }
    let (hb, step, mut pos) = (haystack.as_bytes(), step_after(prefix), 0);
    while let Some(rel) = haystack[pos..].find(prefix) {
        let start = pos + rel;
        if start == 0 || !is_word_byte(hb[start - 1]) { return true; }
        pos = start + step;
    }
    false
}

/// Returns `true` if any needle appears in `haystack` bounded by non-word ASCII characters.
pub fn has_any_word(haystack: &str, needles: &[&str]) -> bool { needles.iter().any(|n| has_word(haystack, n)) }
fn has_any_phrase(haystack: &str, phrases: &[&str]) -> bool { phrases.iter().any(|p| haystack.contains(p)) }

fn find_word_positions(haystack: &str, words: &[&str]) -> Vec<(usize, usize)> {
    let (hb, mut out) = (haystack.as_bytes(), Vec::new());
    for &w in words {
        if w.is_empty() || w.len() > haystack.len() { continue; }
        let (step, mut pos) = (step_after(w), 0);
        while let Some(rel) = haystack[pos..].find(w) {
            let (start, end) = (pos + rel, pos + rel + w.len());
            if (start == 0 || !is_word_byte(hb[start - 1])) && (end == hb.len() || !is_word_byte(hb[end])) {
                out.push((start, end));
            }
            pos = start + step;
        }
    }
    out
}

fn has_window_pair(haystack: &str, group_a: &[&str], group_b: &[&str], max_gap: usize) -> bool {
    if !has_any_word(haystack, group_a) { return false; }
    let (pa, pb) = (find_word_positions(haystack, group_a), find_word_positions(haystack, group_b));
    pa.iter().any(|&(a_s, a_e)| pb.iter().any(|&(b_s, b_e)| {
        (if a_e <= b_s { b_s - a_e } else { a_s.saturating_sub(b_e) }) <= max_gap
    }))
}

fn starts_with_word(s: &str, word: &str) -> bool {
    s.strip_prefix(word).is_some_and(|a| a.is_empty() || !is_word_byte(a.as_bytes()[0]))
}

fn starts_with_why_question(s: &str) -> bool {
    s.trim_start().strip_prefix("why").is_some_and(|rest| {
        let rest = rest.trim_start();
        ["do", "does", "did", "is", "are", "was", "were"].iter().any(|aux| starts_with_word(rest, aux))
    })
}

fn is_check_messages_phrase(s: &str) -> bool {
    let mut pos = 0;
    while let Some(rel) = s[pos..].find("check") {
        let (start, end) = (pos + rel, pos + rel + 5);
        if (start == 0 || !is_word_byte(s.as_bytes()[start - 1])) && (end == s.len() || !is_word_byte(s.as_bytes()[end])) {
            let tail = s[end..].trim_start();
            let tail = tail.strip_prefix("my").or_else(|| tail.strip_prefix("all")).or_else(|| tail.strip_prefix("the")).map_or(tail, str::trim_start);
            if ["email", "emails", "inbox", "message", "messages"].iter().any(|w| starts_with_word(tail, w)) {
                return true;
            }
        }
        pos = start + 1;
    }
    false
}

fn count_numbered_steps(text: &str) -> usize {
    text.lines().filter(|line| {
        let t = line.trim_start();
        let d = t.bytes().take_while(u8::is_ascii_digit).count();
        d > 0 && matches!(t.as_bytes().get(d), Some(b'.' | b')')) && t.as_bytes().get(d + 1).is_some_and(u8::is_ascii_whitespace)
    }).count()
}
