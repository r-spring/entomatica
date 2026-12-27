//! Closed lists for the few words that may leave the host. Anything else becomes unknown, since a
//! custom name can say who or what it was made for.

use std::collections::HashSet;

pub(super) const EFFORTS: [&str; 9] =
    ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];

/// The parts that public model names are made of, besides numbers. Change it with the registry's
/// version in `mod.rs`.
const FAMILIES: [&str; 4] = ["claude", "gpt", "gemini", "grok"];
const PARTS: [&str; 34] = [
    "opus", "sonnet", "haiku", "fable", "astra", "sol", "terra", "luna", "neon", "argon", "carbon",
    "codex", "pro", "flash", "lite", "mini", "nano", "max", "high", "medium", "low", "xhigh",
    "minimal", "fast", "thinking", "preview", "latest", "turbo", "code", "build", "beta", "exp",
    "reasoning", "chat",
];

/// A public model's name, or one that the provider's own program listed.
pub(super) fn model(raw: &str, listed: &HashSet<String>) -> Option<String> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 64 {
        return None;
    }
    let mut parts = name.split('-');
    let is_public = parts.next().is_some_and(|family| FAMILIES.contains(&family))
        && parts.all(|part| PARTS.contains(&part) || is_number(part));
    let is_plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
    (is_public || (is_plain && listed.contains(&name))).then_some(name)
}

/// 5, 5.6, 20261001 and the like.
fn is_number(part: &str) -> bool {
    !part.is_empty() && part.split('.').all(|digits| {
        (1..=8).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

pub(super) fn effort(raw: &str) -> Option<String> {
    let name = raw.trim().to_ascii_lowercase();
    EFFORTS.contains(&name.as_str()).then_some(name)
}

pub(super) fn permission(raw: &str) -> &'static str {
    match raw {
        "" => "provider_default",
        "ask" => "ask",
        "edits" => "edits",
        "auto" => "auto",
        "bypass" => "bypass",
        "plan" => "plan",
        _ => "unknown",
    }
}

/// The numbers of a written version. What follows a hyphen or plus is left out.
pub(super) fn version(raw: &str) -> Option<(u32, u32, u32)> {
    let numbers = raw.trim().split(['-', '+']).next()?;
    let mut parts = numbers.split('.').map(|part| part.parse().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// Whether somebody has compared this version's format with the adapter. Antigravity's and Grok's
/// lines never state one.
pub(super) const fn is_reviewed(provider: super::Provider, version: (u32, u32, u32)) -> bool {
    match provider {
        super::Provider::Codex => version.0 == 0 && version.1 >= 100 && version.1 <= 181,
        super::Provider::Claude => version.0 == 2 && version.1 == 1,
        super::Provider::Antigravity | super::Provider::Grok => false,
    }
}
