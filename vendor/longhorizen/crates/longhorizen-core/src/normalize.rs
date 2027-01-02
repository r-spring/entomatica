//! Family alias mapping, model/effort normalization, and identifier validation.

use crate::longhorizen_core::error::CoreError;
use crate::longhorizen_core::types::{EFFORTS, FAMILIES, Family};

/// Canonical alias table mapping historical/free-form family names onto the 12 [`Family`] values.
pub const FAMILY_ALIASES: [(&str, Family); 34] = [
    ("coding", Family::Build), ("code", Family::Build), ("code-fix", Family::Build),
    ("software", Family::Build), ("engineering", Family::Build), ("feature", Family::Build),
    ("debugging", Family::Build), ("refactoring", Family::Build), ("maintenance", Family::Build),
    ("release", Family::Build), ("finish-cleanup", Family::Build), ("build-install", Family::Build),
    ("engine-parity", Family::Build), ("editor-client", Family::Build),
    ("workstation-maintenance", Family::Build), ("automation", Family::Build),
    ("git", Family::Build), ("frontend", Family::Build), ("operate", Family::Build),
    ("testing", Family::Validation), ("audit", Family::Validation), ("review", Family::Validation),
    ("parity-audit", Family::Validation),
    ("game", Family::Mesh), ("game-feature", Family::Mesh), ("web-game", Family::Mesh),
    ("scene", Family::Mesh), ("geometry", Family::Mesh), ("geospatial", Family::Mesh),
    ("creative", Family::Design), ("writing", Family::Design),
    ("image-generation", Family::Design), ("game-art", Family::Design),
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
        let (mut j, mut found) = (0, false);
        while j < FAMILIES.len() {
            if FAMILY_ALIASES[i].1 as u8 == FAMILIES[j] as u8 {
                found = true;
                break;
            }
            j += 1;
        }
        assert!(found);
        i += 1;
    }
};

/// Normalizes a family string to a canonical [`Family`], returning an error when unrecognized.
pub fn normalize_family(raw: &str) -> Result<Family, CoreError> {
    let key = raw.trim().to_ascii_lowercase();
    Family::parse_str(&key)
        .or_else(|| {
            FAMILY_ALIASES
                .into_iter()
                .chain(EXTRA_FAMILY_ALIASES)
                .find_map(|(alias, fam)| (key == alias).then_some(fam))
        })
        .ok_or_else(|| {
            CoreError::InvalidModel(format!("unknown family '{raw}'; expected one of 12 canonical families"))
        })
}

/// Lossily normalizes a family string for legacy read paths, falling back to the trimmed lowercase text.
pub fn normalize_family_lossy(raw: &str) -> String {
    normalize_family(raw).map_or_else(
        |_| {
            let trimmed = raw.trim().to_ascii_lowercase();
            if trimmed.is_empty() { raw.to_string() } else { trimmed }
        },
        |f| f.as_str().to_string(),
    )
}

/// Normalizes a model identifier (trim, lowercase, collapse whitespace runs to `-`, apply aliases).
pub fn normalize_model(raw: &str) -> String {
    let joined = raw.split_ascii_whitespace().collect::<Vec<_>>().join("-").to_ascii_lowercase();
    if joined.is_empty() { "unknown".to_string() } else { apply_model_alias(&joined).to_string() }
}

/// Normalizes an effort string (trim, lowercase, empty -> `"unknown"`).
pub fn normalize_effort(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { "unknown".to_string() } else { trimmed.to_ascii_lowercase() }
}

/// Normalizes a `(model, effort)` pair and splits trailing effort suffixes when `effort` is `"unknown"` or matches.
pub fn normalize_setting(model: &str, effort: &str) -> (String, String) {
    let (m, e) = (normalize_model(model), normalize_effort(effort));
    if m != "unknown" {
        for eff in EFFORTS {
            let s = eff.as_str();
            if let Some(base) = m.strip_suffix(s).and_then(|p| p.strip_suffix('-')) {
                if !base.is_empty() && (e == "unknown" || e == s) {
                    return (apply_model_alias(base).to_string(), s.to_string());
                }
            }
        }
    }
    (m, e)
}

/// Returns `true` if `value` is a valid non-`"unknown"` model identifier (`[a-zA-Z0-9._:+/-]{1,100}`).
pub fn valid_model(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value != "unknown"
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'+' | b'/' | b'-'))
}

fn apply_model_alias(model: &str) -> &str {
    MODEL_ALIASES.into_iter().find_map(|(a, t)| (model == a).then_some(t)).unwrap_or(model)
}
