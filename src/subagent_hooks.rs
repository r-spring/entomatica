//! Scoped sub-agents (F96): `subagent_brief`, `receipt_gate`, and `write_scoped_settings`.
//!
//! SOURCE: hook/subagent-brief.js and hook/receipt-gate.js (r-spring/entomatical, branch
//! development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3
//! by its LICENSE file). Changes: rewritten in Rust; `en-*` roles overridable via
//! `<project>/.entomatica/agents.json`; caller-supplied facts; global-config write guard.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role { pub name: String, pub prefix: String, pub max_lines: usize, #[serde(default)] pub rules: Vec<String> }

pub const COMMON_RULES: [&str; 4] = [
    "Change nothing outside the worktree; never write under the Entomatica state folder or any provider's settings folder.",
    "Scratch files only in your temporary folder (TMP, TEMP or TMPDIR); delete them before you reply.",
    "Never read token or credential files.",
    "Reply in the format your role names, within its line cap.",
];
pub const GLOBAL_PROVIDER_DIRS: [&str; 6] = [".claude", ".codex", ".gemini", ".grok", ".config/claude", ".config/gemini"];
const EXTRA_GLOBAL_PROVIDER_DIRS: [&str; 2] = [".config/codex", ".config/grok"];
const PROVIDER_CONFIG_ENVS: [&str; 3] = ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "GROK_HOME"];

pub fn builtin_roles() -> Vec<Role> {
    let rules: Vec<String> = COMMON_RULES.iter().map(|&s| s.into()).collect();
    [("en-fixer", "RESULT: ", 25), ("en-mapper", "RESULT: ", 40), ("en-parity-checker", "RESULT: ", 40), ("en-host-investigator", "VERDICT: ", 40)]
        .into_iter()
        .map(|(name, prefix, max_lines)| Role { name: name.into(), prefix: prefix.into(), max_lines, rules: rules.clone() })
        .collect()
}

pub fn load_roles(project: &Path) -> Result<Vec<Role>> {
    let file = project.join(".entomatica").join("agents.json");
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(builtin_roles()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let roles: Vec<Role> = serde_json::from_str(&text).with_context(|| format!("reading {}", file.display()))?;
    for r in &roles {
        if r.name.trim().is_empty() || r.prefix.is_empty() || r.max_lines == 0 {
            bail!("{}: role {:?} needs a name, a prefix and a line cap", file.display(), r.name);
        }
    }
    Ok(roles)
}

fn find_role<'a>(roles: &'a [Role], event: &Value) -> Option<&'a Role> {
    let kind = event.get("agent_type")?.as_str()?;
    roles.iter().find(|r| r.name == kind)
}

pub fn subagent_brief(event: &Value, roles: &[Role], facts: &[(String, String)]) -> Option<Value> {
    let role = find_role(roles, event)?;
    let mut lines = vec![format!("Entomatica brief for {}:", role.name)];
    lines.extend(facts.iter().map(|(k, v)| { let v = v.trim(); format!("- {k}: {}", if v.is_empty() { "unknown" } else { v }) }));
    lines.push("Rules:".into());
    lines.extend(role.rules.iter().map(|r| format!("- {r}")));
    lines.push(format!("- Reply: first line starts with \"{}\", at most {} lines.", role.prefix, role.max_lines));
    Some(json!({ "hookSpecificOutput": { "hookEventName": "SubagentStart", "additionalContext": lines.join("\n") } }))
}

pub fn receipt_gate(event: &Value, roles: &[Role]) -> Option<Value> {
    let role = find_role(roles, event)?;
    if event.get("stop_hook_active").and_then(Value::as_bool) == Some(true) { return None; }
    let msg = event.get("last_assistant_message")?.as_str()?;
    if msg.is_empty() { return None; }
    let all: Vec<&str> = msg.split('\n').collect();
    let valid = all.iter().position(|l| !l.trim().is_empty())
        .zip(all.iter().rposition(|l| !l.trim().is_empty()))
        .is_some_and(|(first, last)| {
            all[first].trim_end_matches('\r').starts_with(&role.prefix) && last - first + 1 <= role.max_lines
        });
    if valid { return None; }
    Some(json!({
        "decision": "block",
        "reason": format!(
            "Reply format for {}: first line starts with \"{}\", at most {} lines. Send the reply again in that form and nothing else.",
            role.name, role.prefix, role.max_lines
        ),
    }))
}

pub fn run_hook(kind: &str, stdin: &str, roles: &[Role], facts: &[(String, String)]) -> String {
    let Ok(event) = serde_json::from_str::<Value>(stdin) else { return String::new() };
    match kind { "subagent-brief" => subagent_brief(&event, roles, facts), "receipt-gate" => receipt_gate(&event, roles), _ => None }
        .map(|v| v.to_string()).unwrap_or_default()
}

pub fn scoped_settings(command: &str) -> Value {
    let entry = |k: &str| json!([{ "hooks": [{ "type": "command", "command": format!("{command} {k}") }] }]);
    json!({ "hooks": { "SubagentStart": entry("subagent-brief"), "SubagentStop": entry("receipt-gate") } })
}

fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c { Component::ParentDir => { out.pop(); } Component::CurDir => {} other => out.push(other.as_os_str()) }
    }
    out
}

fn resolved_hops(path: &Path, depth: usize) -> PathBuf {
    if depth >= 16 { return normal(path); }
    if let Ok(canon) = std::fs::canonicalize(path) { return canon; }
    let norm = normal(path);
    let (mut missing, mut anc) = (Vec::new(), norm.as_path());
    loop {
        if let Ok(meta) = std::fs::symlink_metadata(anc) {
            if meta.file_type().is_symlink() || crate::util::path::is_symlink_or_reparse(anc) {
                if let Ok(target) = std::fs::read_link(anc) {
                    let mut redirected = if target.is_absolute() { target } else { anc.parent().map_or(target.clone(), |p| p.join(&target)) };
                    for name in missing.into_iter().rev() { redirected.push(name); }
                    return resolved_hops(&redirected, depth + 1);
                }
            }
            if anc.exists() { break; }
        }
        let (Some(name), Some(parent)) = (anc.file_name(), anc.parent()) else { return norm };
        missing.push(name.to_os_string());
        anc = parent;
    }
    let Ok(mut base) = std::fs::canonicalize(anc) else { return norm };
    for name in missing.into_iter().rev() { base.push(name); }
    base
}

fn resolved(path: &Path) -> PathBuf { resolved_hops(path, 0) }

fn lower(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/").to_lowercase();
    s.strip_prefix("//?/unc/").map(|r| format!("//{r}")).or_else(|| s.strip_prefix("//?/").map(str::to_owned)).unwrap_or(s)
}
fn inside_dir(p: &str, dir: &str) -> bool {
    let d = dir.trim_end_matches('/');
    !d.is_empty() && (p == d || p.starts_with(&format!("{d}/")) || p == format!("{d}.json"))
}
fn matches_global(path: &Path, home: &Path) -> bool {
    let (p, h_raw) = (lower(path), lower(home));
    let h = h_raw.trim_end_matches('/');
    if GLOBAL_PROVIDER_DIRS.iter().chain(EXTRA_GLOBAL_PROVIDER_DIRS.iter()).any(|d| inside_dir(&p, &format!("{h}/{d}"))) {
        return true;
    }
    #[cfg(unix)]
    {
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let xdg_l = lower(&xdg);
        let xdg_r = lower(&resolved(&xdg));
        for base in [xdg_l.as_str(), xdg_r.as_str()] {
            if ["claude", "codex", "gemini", "grok"].iter().any(|name| inside_dir(&p, &format!("{}/{name}", base.trim_end_matches('/')))) {
                return true;
            }
        }
    }
    PROVIDER_CONFIG_ENVS.iter().filter_map(std::env::var_os).filter(|v| !v.is_empty()).any(|env_dir| {
        let env_path = PathBuf::from(env_dir);
        env_path.is_absolute() && (inside_dir(&p, &lower(&normal(&env_path))) || inside_dir(&p, &lower(&resolved(&env_path))))
    })
}
pub fn is_global_provider_config(path: &Path, home: &Path) -> bool {
    matches_global(&normal(path), &normal(home)) || matches_global(&resolved(path), &resolved(home))
}
pub fn write_scoped_settings(path: &Path, home: &Path, settings: &Value) -> Result<()> {
    if !path.is_absolute() { bail!("scoped settings need an absolute path, not {}", path.display()); }
    if crate::util::path::is_symlink_or_reparse(path) {
        bail!("refusing to write {}: target is a symlink or reparse point", path.display());
    }
    if is_global_provider_config(path, home) { bail!("refusing to write {}: that is a provider's global configuration", path.display()); }
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    if is_global_provider_config(path, home) { bail!("refusing to write {}: that is a provider's global configuration", path.display()); }
    crate::util::fsx::atomic_write(path, serde_json::to_string_pretty(settings)?.as_bytes())?;
    Ok(())
}
