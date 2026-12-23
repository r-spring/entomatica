//! Scoped sub-agents (F96): two hooks a card's own settings file names, and nothing outside it.
//!
//! - `subagent_brief` (SubagentStart): gives a sub-agent of a known role, before its first prompt,
//!   the standing rules of that role and the live facts the caller gathered (branch, HEAD, ...), so a
//!   dispatch prompt holds only the task.
//! - `receipt_gate` (SubagentStop): when a reply breaks its role's format (first line starts with
//!   the role's prefix, at most its line cap), answers `block` with the reason, so the sub-agent
//!   sends it again. Never blocks a sub-agent already continuing because of a stop hook, an empty
//!   reply or an unknown role.
//!
//! Both fail open: on bad input they return nothing, and the sub-agent runs as it would without
//! them. `scoped_settings` builds the hook entries for one card's settings file; `write_scoped_settings`
//! refuses any path inside a provider's global configuration folder, so no global provider config
//! is ever changed.
//!
//! SOURCE: hook/subagent-brief.js and hook/receipt-gate.js
//! (r-spring/entomatical, branch development/entomatica, revision
//! 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file). Changes:
//! rewritten in Rust; the roles are `en-*` and may be replaced per project by
//! `<project>/.entomatica/agents.json`; the facts come from the caller instead of running git and
//! reading the parity spec here; the settings guard is new.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};

/// A sub-agent role: its reply format and its standing rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role {
    pub name: String,
    pub prefix: String,
    pub max_lines: usize,
    #[serde(default)]
    pub rules: Vec<String>,
}

pub const COMMON_RULES: [&str; 4] = [
    "Change nothing outside the worktree; never write under the Entomatica state folder or any provider's settings folder.",
    "Scratch files only in your temporary folder (TMP, TEMP or TMPDIR); delete them before you reply.",
    "Never read token or credential files.",
    "Reply in the format your role names, within its line cap.",
];

fn role(name: &str, prefix: &str, max_lines: usize) -> Role {
    Role { name: name.into(), prefix: prefix.into(), max_lines, rules: COMMON_RULES.iter().map(|s| s.to_string()).collect() }
}

/// The roles every project has unless it names its own.
pub fn builtin_roles() -> Vec<Role> {
    vec![
        role("en-fixer", "RESULT: ", 25),
        role("en-mapper", "RESULT: ", 40),
        role("en-parity-checker", "RESULT: ", 40),
        role("en-host-investigator", "VERDICT: ", 40),
    ]
}

/// The project's roles from `<project>/.entomatica/agents.json` (a JSON list of roles), else the
/// built-in ones. A broken file is an error, so a typo never silently drops a role's rules.
pub fn load_roles(project: &Path) -> Result<Vec<Role>> {
    let file = project.join(".entomatica").join("agents.json");
    match std::fs::read_to_string(&file) {
        Ok(text) => {
            let roles: Vec<Role> = serde_json::from_str(&text).with_context(|| format!("reading {}", file.display()))?;
            for r in &roles {
                if r.name.trim().is_empty() || r.prefix.is_empty() || r.max_lines == 0 {
                    bail!("{}: role {:?} needs a name, a prefix and a line cap", file.display(), r.name);
                }
            }
            Ok(roles)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(builtin_roles()),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

fn find_role<'a>(roles: &'a [Role], event: &Value) -> Option<&'a Role> {
    let kind = event.get("agent_type")?.as_str()?;
    roles.iter().find(|r| r.name == kind)
}

/// The SubagentStart output for a sub-agent of a known role, or None.
pub fn subagent_brief(event: &Value, roles: &[Role], facts: &[(String, String)]) -> Option<Value> {
    let role = find_role(roles, event)?;
    let mut lines = vec![format!("Entomatica brief for {}:", role.name)];
    for (k, v) in facts {
        let v = if v.trim().is_empty() { "unknown" } else { v.trim() };
        lines.push(format!("- {k}: {v}"));
    }
    lines.push("Rules:".into());
    lines.extend(role.rules.iter().map(|r| format!("- {r}")));
    lines.push(format!("- Reply: first line starts with \"{}\", at most {} lines.", role.prefix, role.max_lines));
    Some(json!({ "hookSpecificOutput": { "hookEventName": "SubagentStart", "additionalContext": lines.join("\n") } }))
}

/// The SubagentStop output that sends a sub-agent back to fix its reply, or None to let it stop.
pub fn receipt_gate(event: &Value, roles: &[Role]) -> Option<Value> {
    let role = find_role(roles, event)?;
    if event.get("stop_hook_active").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let message = event.get("last_assistant_message")?.as_str()?;
    let all: Vec<&str> = message.split('\n').collect();
    let first = all.iter().position(|l| !l.trim().is_empty())?;
    let last = all.iter().rposition(|l| !l.trim().is_empty())?;
    let count = last - first + 1;
    if all[first].trim_end_matches('\r').starts_with(&role.prefix) && count <= role.max_lines {
        return None;
    }
    Some(json!({
        "decision": "block",
        "reason": format!(
            "Reply format for {}: first line starts with \"{}\", at most {} lines. Send the reply again in that form and nothing else.",
            role.name, role.prefix, role.max_lines
        ),
    }))
}

/// Runs a hook on its stdin text, failing open: any bad input prints nothing.
pub fn run_hook(kind: &str, stdin: &str, roles: &[Role], facts: &[(String, String)]) -> String {
    let Ok(event) = serde_json::from_str::<Value>(stdin) else { return String::new() };
    let out = match kind {
        "subagent-brief" => subagent_brief(&event, roles, facts),
        "receipt-gate" => receipt_gate(&event, roles),
        _ => None,
    };
    out.map(|v| v.to_string()).unwrap_or_default()
}

/// The hook entries for one card's own settings file. `command` is how the card's session runs
/// this program (for example `"C:/.../entomatica.exe" hook`).
pub fn scoped_settings(command: &str) -> Value {
    let entry = |kind: &str| json!([{ "hooks": [{ "type": "command", "command": format!("{command} {kind}") }] }]);
    json!({ "hooks": { "SubagentStart": entry("subagent-brief"), "SubagentStop": entry("receipt-gate") } })
}

/// Folders under the home folder that hold a provider's global configuration.
pub const GLOBAL_PROVIDER_DIRS: [&str; 6] = [".claude", ".codex", ".gemini", ".grok", ".config/claude", ".config/gemini"];

fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolved(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let norm = normal(path);
    let mut missing = Vec::new();
    let mut ancestor = norm.as_path();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            return norm;
        };
        missing.push(name);
        let Some(parent) = ancestor.parent() else {
            return norm;
        };
        ancestor = parent;
    }
    let Ok(mut base) = std::fs::canonicalize(ancestor) else {
        return norm;
    };
    for name in missing.into_iter().rev() {
        base.push(name);
    }
    base
}

fn lower(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/").to_lowercase();
    if let Some(rest) = s.strip_prefix("//?/unc/") {
        format!("//{rest}")
    } else if let Some(rest) = s.strip_prefix("//?/") {
        rest.to_owned()
    } else {
        s
    }
}

fn matches_global(path: &Path, home: &Path) -> bool {
    let p = lower(path);
    let h = lower(home);
    let h = h.trim_end_matches('/');
    GLOBAL_PROVIDER_DIRS.iter().any(|d| {
        let dir = format!("{h}/{d}");
        p == dir || p.starts_with(&format!("{dir}/")) || p == format!("{dir}.json")
    })
}

/// Whether `path` is inside a provider's global configuration (`~/.claude`, `~/.claude.json`, ...).
pub fn is_global_provider_config(path: &Path, home: &Path) -> bool {
    matches_global(&normal(path), &normal(home)) || matches_global(&resolved(path), &resolved(home))
}

/// Writes a card's settings file, refusing any provider's global configuration.
pub fn write_scoped_settings(path: &Path, home: &Path, settings: &Value) -> Result<()> {
    if !path.is_absolute() {
        bail!("scoped settings need an absolute path, not {}", path.display());
    }
    if is_global_provider_config(path, home) {
        bail!("refusing to write {}: that is a provider's global configuration", path.display());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(settings)?)?;
    Ok(())
}
