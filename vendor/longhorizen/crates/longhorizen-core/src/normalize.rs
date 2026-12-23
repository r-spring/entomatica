//! Family alias mapping, model/effort normalization, and identifier validation.

use crate::error::CoreError;
use crate::types::{EFFORTS, FAMILIES, Family};

/// Canonical alias table mapping historical/free-form family names onto the 12 [`Family`] values.
pub const FAMILY_ALIASES: [(&str, Family); 34] = [
    ("coding", Family::Build),
    ("code", Family::Build),
    ("code-fix", Family::Build),
    ("software", Family::Build),
    ("engineering", Family::Build),
    ("feature", Family::Build),
    ("debugging", Family::Build),
    ("refactoring", Family::Build),
    ("maintenance", Family::Build),
    ("release", Family::Build),
    ("finish-cleanup", Family::Build),
    ("build-install", Family::Build),
    ("engine-parity", Family::Build),
    ("editor-client", Family::Build),
    ("workstation-maintenance", Family::Build),
    ("automation", Family::Build),
    ("git", Family::Build),
    ("frontend", Family::Build),
    ("operate", Family::Build),
    ("testing", Family::Validation),
    ("audit", Family::Validation),
    ("review", Family::Validation),
    ("parity-audit", Family::Validation),
    ("game", Family::Mesh),
    ("game-feature", Family::Mesh),
    ("web-game", Family::Mesh),
    ("scene", Family::Mesh),
    ("geometry", Family::Mesh),
    ("geospatial", Family::Mesh),
    ("creative", Family::Design),
    ("writing", Family::Design),
    ("image-generation", Family::Design),
    ("game-art", Family::Design),
    ("osint-research", Family::Research),
];

/// Additional alias entry mapping `connectivity` to [`Family::General`].
pub const EXTRA_FAMILY_ALIASES: [(&str, Family); 1] = [("connectivity", Family::General)];

/// Canonical model name aliases.
pub const MODEL_ALIASES: [(&str, &str); 2] = [
    ("gemini-neon", "gemini-4-neon"),
    ("gemini-4-neon-pro", "gemini-4-neon"),
];

const _: () = {
    let mut i = 0;
    while i < FAMILY_ALIASES.len() {
        let target = FAMILY_ALIASES[i].1.as_str().as_bytes();
        let mut found = false;
        let mut j = 0;
        while j < FAMILIES.len() {
            if bytes_eq(target, FAMILIES[j].as_str().as_bytes()) {
                found = true;
                break;
            }
            j += 1;
        }
        assert!(found);
        i += 1;
    }
};

const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Normalizes a family string to a canonical [`Family`], returning an error when unrecognized.
pub fn normalize_family(raw: &str) -> Result<Family, CoreError> {
    let key = raw.trim().to_ascii_lowercase();
    if let Some(fam) = Family::parse_str(&key) {
        return Ok(fam);
    }
    for (alias, fam) in FAMILY_ALIASES.into_iter().chain(EXTRA_FAMILY_ALIASES) {
        if key == alias {
            return Ok(fam);
        }
    }
    Err(CoreError::InvalidModel(format!(
        "unknown family '{raw}'; expected one of 12 canonical families"
    )))
}

/// Lossily normalizes a family string for legacy read paths, falling back to the trimmed lowercase text.
pub fn normalize_family_lossy(raw: &str) -> String {
    match normalize_family(raw) {
        Ok(f) => f.as_str().to_string(),
        Err(_) => {
            let trimmed = raw.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                raw.to_string()
            } else {
                trimmed
            }
        }
    }
}

/// Normalizes a model identifier (trim, lowercase, collapse whitespace runs to `-`, apply aliases).
pub fn normalize_model(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut in_ws = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_whitespace() {
            if !in_ws {
                out.push('-');
                in_ws = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            in_ws = false;
        }
    }
    apply_model_alias(&out).to_string()
}

/// Normalizes an effort string (trim, lowercase, empty -> `"unknown"`).
pub fn normalize_effort(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// Normalizes a `(model, effort)` pair and splits trailing effort suffixes when `effort` is `"unknown"` or matches.
pub fn normalize_setting(model: &str, effort: &str) -> (String, String) {
    let mut m = normalize_model(model);
    let mut e = normalize_effort(effort);
    if m != "unknown" {
        for eff in EFFORTS {
            let s = eff.as_str();
            let needed_len = s.len().saturating_add(1);
            if m.len() > needed_len
                && m.ends_with(s)
                && m.as_bytes()[m.len() - needed_len] == b'-'
                && (e == "unknown" || e == s)
            {
                let base = &m[..m.len() - needed_len];
                m = apply_model_alias(base).to_string();
                e = s.to_string();
                break;
            }
        }
    }
    (m, e)
}

/// Returns `true` if `value` is a valid non-`"unknown"` model identifier (`[a-zA-Z0-9._:+/-]{1,100}`).
pub fn valid_model(value: &str) -> bool {
    if value.is_empty() || value.len() > 100 || value == "unknown" {
        return false;
    }
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'+' | b'/' | b'-'))
}

fn apply_model_alias(model: &str) -> &str {
    for (alias, target) in MODEL_ALIASES {
        if model == alias {
            return target;
        }
    }
    model
}
