//! Deterministic $O(n)$ prompt classifier with zero regex engine and zero post-hoc leakage.
//!
//! Uses only pre-execution prompt text (after stripping any attached `[Long Horizon v1]` block)
//! and never inspects tokens, turns, or execution duration.

use crate::types::{Family, Operation, Role, Score, Sha256Hex, Sources, TaskBucket};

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

/// Strips an attached `[Long Horizon v1] ... [/Long Horizon]` block from prompt text.
pub fn strip_horizon_block(text: &str) -> String {
    let Some(marker) = text.rfind(HORIZON_PREFIX) else {
        return text.trim().to_string();
    };
    let after_prefix = marker.saturating_add(HORIZON_PREFIX.len());
    let Some(rel_end) = text[after_prefix..].find(HORIZON_SUFFIX) else {
        return text.trim().to_string();
    };
    let end = after_prefix.saturating_add(rel_end);
    let before = text[..marker].trim();
    let after = text[end.saturating_add(HORIZON_SUFFIX.len())..].trim();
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
    let digest = Sha256Hex::hash_bytes(original.as_bytes());
    let lead_raw = first_paragraph(&original);
    let lead = lead_raw.to_ascii_lowercase();
    let full = original.to_ascii_lowercase();

    let (family, boundary) = match_family(&lead).unwrap_or_else(|| {
        match_family(&full).unwrap_or((
            Family::General,
            "Consider missing inputs and a case where no change is correct.",
        ))
    });
    let operation = pick_operation(&lead)
        .or_else(|| pick_operation(&full))
        .unwrap_or(Operation::Generate);

    let complexity = compute_complexity(&full, &original);
    let difficulty = compute_difficulty(&full, family, operation, complexity);
    let sources = if has_any_word(
        &full,
        &[
            "reconcile",
            "join",
            "crosswalk",
            "counterparts",
            "relocated",
            "compare",
            "across",
            "repositories",
            "repo",
            "repos",
            "modules",
            "worktree",
            "worktrees",
            "branch",
            "branches",
            "email",
            "emails",
        ],
    ) || has_phrase(&full, "multiple files")
        || has_phrase(&full, "all of them")
    {
        Sources::Join
    } else {
        Sources::Single
    };
    let role = if has_any_word(&full, &["subagent", "subagents", "swarm"])
        || has_word_prefix(&full, "orchestrat")
        || has_word_prefix(&full, "coordinat")
        || has_phrase(&full, "worker card")
        || has_phrase(&full, "worker cards")
        || has_phrase(&full, "fan-out")
        || has_phrase(&full, "fan out")
        || has_phrase(&full, "fanout")
        || has_phrase(&full, "across the team")
    {
        Role::Coordinator
    } else {
        Role::Standalone
    };

    ClassificationResult {
        bucket: TaskBucket {
            family,
            operation,
            complexity,
            difficulty,
            role,
            sources,
        },
        input_digest: digest,
        boundary,
    }
}

fn match_family(s: &str) -> Option<(Family, &'static str)> {
    const TEXTURE_WORDS: &[&str] = &[
        "texture",
        "textures",
        "roughness",
        "albedo",
        "metallic",
        "pbr",
        "shader",
        "shaders",
        "dds",
        "bc7",
        "materialcraft",
        "texturecraft",
    ];
    const TEXTURE_CTX: &[&str] = &[
        "3d",
        "pbr",
        "shader",
        "godot",
        "blender",
        "mesh",
        "render",
        "surface",
        "roughness",
        "albedo",
        "metallic",
        "texture",
        "uv",
    ];
    if has_any_word(s, TEXTURE_WORDS)
        || has_phrase(s, "normal map")
        || has_phrase(s, "normal maps")
        || has_phrase(s, "uv map")
        || has_phrase(s, "uv maps")
        || has_window_pair(s, &["material", "materials"], TEXTURE_CTX, 60)
    {
        return Some((
            Family::Texture,
            "Check imports, dimensions, seams and rounding on a fresh input.",
        ));
    }
    if has_any_word(
        s,
        &[
            "mesh",
            "meshes",
            "vertices",
            "topology",
            "geometry",
            "godot",
            "3d",
            "solidcraft",
            "cadcraft",
            "gltf",
            "glb",
            "stl",
            "hull",
            "rigging",
        ],
    ) || has_phrase(s, "character model")
        || has_phrase(s, "flight controls")
    {
        return Some((
            Family::Mesh,
            "Check winding, open edges and valid shapes as well as rejected ones.",
        ));
    }
    if has_any_word(
        s,
        &[
            "animation",
            "motion",
            "clock",
            "movement",
            "timing",
            "physics",
            "storyboard",
            "storyboards",
            "screenplay",
            "video",
            "veo",
            "clip",
            "clips",
        ],
    ) || has_phrase(s, "each tick first adds")
    {
        return Some((
            Family::Motion,
            "Check units, endpoint and wraparound against a reference.",
        ));
    }
    if has_any_word(
        s,
        &[
            "compact",
            "refactor",
            "simplify",
            "codebase",
            "compiler",
            "compile",
            "build",
            "ci",
            "pipeline",
            "worktree",
            "worktrees",
            "branches",
            "github",
            "git",
            "hardening",
            "rust",
            "typescript",
            "python",
            "untested",
        ],
    ) || has_phrase(s, "test suite")
    {
        return Some((
            Family::Build,
            "Distinguish a fresh result from stale output and account for earlier errors.",
        ));
    }
    if has_any_word(
        s,
        &[
            "browser",
            "playwright",
            "webview",
            "website",
            "ui",
            "button",
            "layout",
            "double-click",
            "toolbar",
            "sidebar",
            "popover",
            "theme",
            "css",
            "html",
            "frontend",
        ],
    ) || has_phrase(s, "landing page")
    {
        return Some((
            Family::Browser,
            "Check the primary interaction, empty state, keyboard path and existing behavior.",
        ));
    }
    if has_any_word(
        s,
        &[
            "import",
            "ingest",
            "migrate",
            "migration",
            "transfer",
            "dns",
            "hosting",
            "cloudflare",
            "cloudflair",
            "backfill",
            "sync",
        ],
    ) {
        return Some((
            Family::Import,
            "Compare before and after counts, duplicates, missing data and repeated input.",
        ));
    }
    if has_any_word(
        s,
        &[
            "validate",
            "validation",
            "parse",
            "parser",
            "schema",
            "verify",
            "verification",
            "audit",
            "lint",
            "ponytail",
        ],
    ) || (has_phrase(s, "are missing. how many are present") && has_word(s, "records"))
    {
        return Some((
            Family::Validation,
            "Distinguish a valid input from a boundary case, a missing field and an invalid input.",
        ));
    }
    if has_any_word(
        s,
        &[
            "research",
            "investigate",
            "source",
            "sources",
            "citation",
            "citations",
            "compare",
            "pricing",
            "price",
            "quote",
            "quotes",
            "supplier",
            "suppliers",
            "email",
            "emails",
            "inbox",
            "briefing",
            "proposal",
        ],
    ) || has_phrase(s, "action items")
        || has_window_pair(s, &["material", "materials"], &["approach"], 60)
    {
        return Some((
            Family::Research,
            "Map claims to sources and identify conflicting or missing evidence.",
        ));
    }
    if has_any_word(
        s,
        &[
            "report",
            "analyze",
            "analyse",
            "data",
            "statistics",
            "cards",
            "summary",
            "summarize",
            "dashboard",
            "metrics",
            "catalog",
        ],
    ) {
        return Some((
            Family::Reporting,
            "Reconcile denominators, exclusions and unknowns with the source records.",
        ));
    }
    if has_any_word(
        s,
        &[
            "design", "creative", "write", "redesign", "draft", "story", "critique",
        ],
    ) {
        return Some((
            Family::Design,
            "Check audience, constraints and an alternative against the same rubric.",
        ));
    }
    None
}

fn pick_operation(s: &str) -> Option<Operation> {
    if has_any_word(
        s,
        &[
            "fix",
            "debug",
            "diagnose",
            "troubleshoot",
            "broken",
            "failing",
            "crash",
            "error",
            "bug",
        ],
    ) || starts_with_why_question(s)
    {
        return Some(Operation::Diagnose);
    }
    if has_any_word(
        s,
        &[
            "compact",
            "convert",
            "migrate",
            "transfer",
            "update",
            "edit",
            "refactor",
            "simplify",
            "overhaul",
            "harden",
            "hardening",
            "rebuild",
            "upgrade",
        ],
    ) {
        return Some(Operation::Transform);
    }
    if has_any_word(s, &["review", "critique", "ponytail"]) {
        return Some(Operation::Critique);
    }
    if has_any_word(s, &["test", "tests"]) {
        return Some(Operation::Test);
    }
    if has_any_word(s, &["validate", "verify", "audit", "schema", "lint"])
        || (has_word(s, "check") && !is_check_messages_phrase(s))
    {
        return Some(Operation::Validate);
    }
    if has_any_word(
        s,
        &[
            "compare",
            "research",
            "analyze",
            "analyse",
            "summarize",
            "summarise",
            "triage",
            "email",
            "emails",
            "inbox",
            "pricing",
            "price",
        ],
    ) || has_phrase(s, "action items")
        || has_phrase(s, "bring up")
    {
        return Some(Operation::Synthesize);
    }
    None
}

fn compute_complexity(full: &str, original: &str) -> Score {
    let steps = count_numbered_steps(original);
    let len = original.trim().len();
    let val = if has_any_word(
        full,
        &[
            "distributed",
            "cross-machine",
            "multi-host",
            "multi-wave",
            "5-wave",
        ],
    ) || has_phrase(full, "boil the ocean")
        || has_phrase(full, "full 1.0")
        || has_phrase(full, "every character")
        || has_phrase(full, "entire codebase")
        || (has_word(full, "swarm")
            && has_any_word(
                full,
                &["wave", "waves", "phase", "phases", "all", "rebuild", "full"],
            )) {
        5
    } else if has_any_word(
        full,
        &[
            "pipeline",
            "integration",
            "overhaul",
            "hardening",
            "subagent",
            "subagents",
            "swarm",
            "wave",
            "waves",
            "multi-step",
        ],
    ) || has_word_prefix(full, "orchestrat")
        || has_phrase(full, "end-to-end")
        || has_phrase(full, "end to end")
        || has_phrase(full, "zero-downtime")
        || has_phrase(full, "zero downtime")
        || has_phrase(full, "no downtime")
        || has_phrase(full, "seamless transfer")
        || has_phrase(full, "seemless transfer")
        || has_phrase(full, "full-on")
        || has_phrase(full, "full on")
        || has_phrase(full, "fan-out")
        || has_phrase(full, "fan out")
        || (steps >= 4 && len >= 500)
    {
        4
    } else if has_any_word(
        full,
        &[
            "modules",
            "repositories",
            "repo",
            "repos",
            "worktree",
            "worktrees",
            "branch",
            "branches",
            "across",
        ],
    ) || has_phrase(full, "multiple files")
        || has_phrase(full, "all of them")
        || has_phrase(full, "3d model and")
        || has_phrase(full, "controls and")
        || steps >= 2
        || len >= 400
    {
        3
    } else if has_any_word(full, &["typo", "rename"])
        || has_phrase(full, "single line")
        || has_phrase(full, "one line")
        || has_phrase(full, "download this file")
    {
        1
    } else {
        2
    };
    Score::clamped(val)
}

fn compute_difficulty(full: &str, family: Family, op: Operation, c: Score) -> Score {
    let val = if has_phrase(full, "boil the ocean")
        || has_phrase(full, "full 1.0")
        || has_phrase(full, "zero-downtime")
        || has_phrase(full, "zero downtime")
        || has_phrase(full, "no downtime")
        || has_word(full, "hardening")
        || has_phrase(full, "reverse-engineer")
        || has_phrase(full, "reverse engineer")
        || (family == Family::Research
            && (c.get() >= 3
                || has_any_word(full, &["all", "conflict", "investigate", "unknown", "deep"])))
    {
        5
    } else if family == Family::Design
        || family == Family::Research
        || c.get() >= 5
        || has_any_word(
            full,
            &[
                "architecture",
                "overhaul",
                "redesign",
                "seamless",
                "seemless",
                "migration",
            ],
        )
        || has_phrase(full, "full-on")
        || has_phrase(full, "full on")
        || has_phrase(full, "most accurate")
    {
        4
    } else if op == Operation::Diagnose
        || op == Operation::Critique
        || c.get() >= 4
        || has_phrase(full, "edge case")
        || has_phrase(full, "edge cases")
        || has_any_word(full, &["subtle", "intermittent", "race", "deadlock"])
        || has_word_prefix(full, "ambigu")
    {
        3
    } else if c.get() == 1 {
        1
    } else {
        2
    };
    Score::clamped(val)
}

fn first_paragraph(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'\n' {
                let lead = text[..i].trim();
                return if lead.is_empty() { text } else { lead };
            }
        }
        i += 1;
    }
    let lead = text.trim();
    if lead.is_empty() { text } else { lead }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn has_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let mut pos = 0;
    while let Some(rel) = haystack[pos..].find(needle) {
        let start = pos + rel;
        let end = start + nb.len();
        let left_ok = start == 0 || !is_word_byte(hb[start - 1]);
        let right_ok = end == hb.len() || !is_word_byte(hb[end]);
        if left_ok && right_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn has_word_prefix(haystack: &str, prefix: &str) -> bool {
    if prefix.is_empty() || prefix.len() > haystack.len() {
        return false;
    }
    let hb = haystack.as_bytes();
    let mut pos = 0;
    while let Some(rel) = haystack[pos..].find(prefix) {
        let start = pos + rel;
        if start == 0 || !is_word_byte(hb[start - 1]) {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn has_any_word(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| has_word(haystack, n))
}

fn has_phrase(haystack: &str, phrase: &str) -> bool {
    haystack.contains(phrase)
}

fn find_word_positions(haystack: &str, words: &[&str]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let hb = haystack.as_bytes();
    for &w in words {
        if w.is_empty() || w.len() > haystack.len() {
            continue;
        }
        let mut pos = 0;
        while let Some(rel) = haystack[pos..].find(w) {
            let start = pos + rel;
            let end = start + w.len();
            let left_ok = start == 0 || !is_word_byte(hb[start - 1]);
            let right_ok = end == hb.len() || !is_word_byte(hb[end]);
            if left_ok && right_ok {
                out.push((start, end));
            }
            pos = start + 1;
        }
    }
    out
}

fn has_window_pair(haystack: &str, group_a: &[&str], group_b: &[&str], max_gap: usize) -> bool {
    let pa = find_word_positions(haystack, group_a);
    if pa.is_empty() {
        return false;
    }
    let pb = find_word_positions(haystack, group_b);
    for &(a_start, a_end) in &pa {
        for &(b_start, b_end) in &pb {
            let gap = if a_end <= b_start {
                b_start - a_end
            } else {
                a_start.saturating_sub(b_end)
            };
            if gap <= max_gap {
                return true;
            }
        }
    }
    false
}

fn starts_with_why_question(s: &str) -> bool {
    let trimmed = s.trim_start();
    let Some(rest) = trimmed.strip_prefix("why") else {
        return false;
    };
    let rest = rest.trim_start();
    ["do", "does", "did", "is", "are", "was", "were"]
        .iter()
        .any(|aux| {
            rest.strip_prefix(aux)
                .is_some_and(|after| after.is_empty() || !is_word_byte(after.as_bytes()[0]))
        })
}

fn is_check_messages_phrase(s: &str) -> bool {
    let mut pos = 0;
    while let Some(rel) = s[pos..].find("check") {
        let start = pos + rel;
        let end = start + 5;
        let left_ok = start == 0 || !is_word_byte(s.as_bytes()[start - 1]);
        let right_ok = end == s.len() || !is_word_byte(s.as_bytes()[end]);
        if left_ok && right_ok {
            let tail = s[end..].trim_start();
            let tail = tail
                .strip_prefix("my")
                .or_else(|| tail.strip_prefix("all"))
                .or_else(|| tail.strip_prefix("the"))
                .map_or(tail, str::trim_start);
            if ["email", "emails", "inbox", "message", "messages"]
                .iter()
                .any(|w| {
                    tail.strip_prefix(w)
                        .is_some_and(|a| a.is_empty() || !is_word_byte(a.as_bytes()[0]))
                })
            {
                return true;
            }
        }
        pos = start + 1;
    }
    false
}

fn count_numbered_steps(text: &str) -> usize {
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            let after = &trimmed[digits..];
            if let Some(punct) = after.bytes().next()
                && (punct == b'.' || punct == b')')
                && after
                    .as_bytes()
                    .get(1)
                    .is_some_and(|b| b.is_ascii_whitespace())
            {
                count = count.saturating_add(1);
            }
        }
    }
    count
}
