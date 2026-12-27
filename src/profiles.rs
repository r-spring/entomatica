//! Capability profiles (F110): per-provider MCP/skill/plugin allow/deny policies, built-in
//! templates, strict-mode verification attestations, delegable subset enforcement, and CLI.
//! Adapted from `src/profiles.ts`, `src/strict-attest.ts`, `src/strict-claude.ts`, and
//! `src/profile-editor.ts` (r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL v3).
use crate::util::cli::CliArgs;
use crate::util::fsx::{atomic_write, atomic_write_private, read_capped, remove_if_exists};
use crate::util::hash::sha256_hex;
use crate::util::path::{ensure_private_dir, is_symlink_or_reparse, is_windows_reserved_name};
use crate::util::redact::redact_text;
use crate::util::text::strip_bom;
use crate::util::time::{format_utc_iso, now_i64};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_PROFILE_BYTES: usize = 1 << 20;

pub const SCHEMA_VERSION: u32 = 1;
pub const PROVIDERS: &[&str] = &["claude", "codex", "grok", "antigravity"];
pub const PROFILES_DIR: &str = "profiles";
pub const ATTESTATIONS_DIR: &str = "attestations";
pub const BOARD_PROFILES_FILE: &str = "profiles.json";
pub const TEMPLATE_STRICT_READONLY: &str = "strict-readonly";
pub const TEMPLATE_STANDARD_DEV: &str = "standard-dev";
pub const TEMPLATE_RESEARCH_ONLY: &str = "research-only";
pub const TEMPLATE_ORCHESTRATOR_DELEGABLE: &str = "orchestrator-delegable";

fn utc_now_iso() -> String { format_utc_iso(now_i64()) }
fn default_schema_version() -> u32 { SCHEMA_VERSION }
fn short_digest(d: &str) -> &str { &d[..d.len().min(12)] }
fn is_sha256_hex(s: &str) -> bool { s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileScope { Personal, Board, Template }

impl ProfileScope {
    pub fn as_str(self) -> &'static str {
        match self { Self::Personal => "personal", Self::Board => "board", Self::Template => "template" }
    }
    pub fn parse_writable(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "personal" | "user" | "home" => Ok(Self::Personal),
            "board" | "workspace" | "project" => Ok(Self::Board),
            other => bail!("Unknown profile scope {other:?}. Use personal or board."),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapabilities {
    #[serde(default)] pub mcp_allow: Vec<String>,
    #[serde(default)] pub mcp_deny: Vec<String>,
    #[serde(default)] pub skills_allow: Vec<String>,
    #[serde(default)] pub skills_deny: Vec<String>,
    #[serde(default)] pub plugins_allow: Vec<String>,
    #[serde(default)] pub plugins_deny: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub credentials: Vec<String>,
}

impl ProviderCapabilities {
    fn kinds(&self) -> [(&'static str, &[String], &[String]); 3] {
        [("mcp", &self.mcp_allow, &self.mcp_deny), ("skills", &self.skills_allow, &self.skills_deny), ("plugins", &self.plugins_allow, &self.plugins_deny)]
    }
    fn kinds_mut(&mut self) -> [&mut Vec<String>; 7] {
        [&mut self.mcp_allow, &mut self.mcp_deny, &mut self.skills_allow, &mut self.skills_deny, &mut self.plugins_allow, &mut self.plugins_deny, &mut self.credentials]
    }
    fn normalize(&mut self) {
        for list in self.kinds_mut() {
            for item in list.iter_mut() { let t = item.trim(); if t.len() != item.len() { *item = t.to_owned(); } }
            list.sort();
            list.dedup();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityProfile {
    #[serde(default = "default_schema_version")] pub schema_version: u32,
    pub name: String,
    #[serde(default)] pub description: String,
    #[serde(default)] pub strict: bool,
    #[serde(default)] pub providers: BTreeMap<String, ProviderCapabilities>,
    #[serde(default)] pub notes: String,
    #[serde(default)] pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProfile { pub scope: ProfileScope, pub profile: CapabilityProfile }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    #[serde(default = "default_schema_version")] pub schema_version: u32,
    pub profile: String, pub provider: String, pub digest: String, pub verified_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cli_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub platform: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttestationFile {
    #[serde(default = "default_schema_version")] schema_version: u32,
    #[serde(default)] providers: BTreeMap<String, Attestation>,
}
impl Default for AttestationFile {
    fn default() -> Self { Self { schema_version: SCHEMA_VERSION, providers: BTreeMap::new() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskProfileAssignment {
    pub profile: String, pub scope: ProfileScope, pub strict: bool,
    pub digest: String, pub applied_at: String, pub snapshot: CapabilityProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardProfilesFile {
    #[serde(default = "default_schema_version")] pub schema_version: u32,
    #[serde(default)] pub overrides: BTreeMap<String, CapabilityProfile>,
    #[serde(default)] pub task_profiles: BTreeMap<u32, TaskProfileAssignment>,
}
impl Default for BoardProfilesFile {
    fn default() -> Self { Self { schema_version: SCHEMA_VERSION, overrides: BTreeMap::new(), task_profiles: BTreeMap::new() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum StartCheck { AllowedNonStrict { digest: String }, VerifiedStrict { digest: String, attestation: Attestation } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileSummary {
    pub name: String, pub scope: ProfileScope, pub strict: bool, pub description: String,
    pub digest: String, pub providers: Vec<String>, pub verified_providers: Vec<String>,
    pub stale_providers: Vec<String>, pub updated_at: String, pub overrides_personal: bool,
}

// --- Validation, normalization, and canonical digests ---

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty(), "Capability profile name is empty.");
    ensure!(name.len() <= 64, "Capability profile name {name:?} exceeds 64 characters.");
    ensure!(!name.contains('/') && !name.contains('\\') && !name.contains("..") && !name.contains(':'),
        "Capability profile name {name:?} contains forbidden path characters.");
    let b = name.as_bytes();
    ensure!(b[0].is_ascii_alphanumeric(), "Capability profile name {name:?} must start with an ASCII letter or digit.");
    ensure!(b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')),
        "Capability profile name {name:?} may contain only ASCII letters, digits, '.', '_' and '-'.");
    ensure!(!is_windows_reserved_name(name), "Capability profile name {name:?} uses a reserved Windows device name.");
    Ok(())
}

pub fn validate_provider(provider: &str) -> Result<()> {
    ensure!(PROVIDERS.contains(&provider), "Unknown provider {provider:?}. Supported providers: {}.", PROVIDERS.join(", "));
    Ok(())
}

fn looks_like_secret(text: &str) -> bool {
    if text.contains("-----BEGIN ") || redact_text(text) != text { return true; }
    const PREFIXES: &[&str] = &[
        "sk-", "xai-", "glpat-", "gsk_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_",
        "github_pat_", "xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-", "AKIA", "AIza", "eyJ",
    ];
    let bytes = text.as_bytes();
    PREFIXES.iter().any(|p| {
        let mut off = 0;
        while let Some(rel) = text[off..].find(p) {
            let start = off + rel;
            if text[..start].chars().next_back().is_none_or(|c| !c.is_alphanumeric())
                && bytes[start + p.len()..].iter().take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')).count() >= 10 { return true; }
            off = start + p.len();
        }
        false
    })
}

fn has_long_token_run(text: &str) -> bool {
    let mut run = 0usize;
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' { run += 1; if run >= 32 { return true; } } else { run = 0; }
    }
    false
}

fn validate_capability_id(id: &str, strict: bool, is_allow: bool, field: &str) -> Result<()> {
    ensure!(!id.is_empty(), "{field} contains an empty capability id.");
    ensure!(id.len() <= 200, "{field} entry exceeds 200 characters.");
    ensure!(!id.bytes().any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace()), "{field} entry {id:?} contains whitespace or control characters.");
    ensure!(!looks_like_secret(id), "{field} must contain capability identifiers, never secret-shaped values.");
    if id == "*" {
        ensure!(!(strict && is_allow), "{field} cannot use wildcard '*' when strict mode is enabled; list exact capabilities.");
        return Ok(());
    }
    ensure!(id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b':' | b'/' | b'-')),
        "{field} entry {id:?} is not a valid capability identifier.");
    Ok(())
}

fn validate_credential_ref(cred: &str, ctx: &str) -> Result<()> {
    ensure!(!looks_like_secret(cred), "{ctx}.credentials must use opaque references (account:<name> or env:<VAR>), never secrets.");
    if let Some(var) = cred.strip_prefix("env:") {
        let b = var.as_bytes();
        ensure!(!b.is_empty() && b.len() <= 128 && (b[0].is_ascii_uppercase() || b[0] == b'_')
            && b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_'),
            "{ctx}.credentials env reference must look like env:MY_VAR.");
        return Ok(());
    }
    if let Some(acct) = cred.strip_prefix("account:") {
        ensure!(!acct.is_empty() && acct.len() <= 128 && !acct.bytes().any(|b| b < 0x20 || b == 0x7f) && !has_long_token_run(acct),
            "{ctx}.credentials account reference is invalid or looks like a secret token.");
        return Ok(());
    }
    bail!("{ctx}.credentials entries must begin with account: or env: (never raw secrets).");
}

fn validate_kind_pair(allow: &[String], deny: &[String], strict: bool, provider: &str, kind: &str) -> Result<()> {
    let (af, df) = (format!("providers.{provider}.{kind}_allow"), format!("providers.{provider}.{kind}_deny"));
    let (mut allow_set, mut deny_set) = (BTreeSet::new(), BTreeSet::new());
    for id in allow { validate_capability_id(id, strict, true, &af)?; ensure!(allow_set.insert(id.as_str()), "{af} lists {id:?} more than once."); }
    for id in deny {
        validate_capability_id(id, strict, false, &df)?;
        ensure!(deny_set.insert(id.as_str()), "{df} lists {id:?} more than once.");
        ensure!(id == "*" || !allow_set.contains(id.as_str()), "providers.{provider}.{kind} lists {id:?} in both allow and deny.");
    }
    Ok(())
}

pub fn normalize_profile(profile: &mut CapabilityProfile) {
    profile.name = profile.name.trim().to_owned();
    profile.description = profile.description.trim().to_owned();
    profile.notes = profile.notes.trim().to_owned();
    for caps in profile.providers.values_mut() { caps.normalize(); }
}

pub fn validate_profile(profile: &CapabilityProfile) -> Result<()> {
    ensure!(profile.schema_version == SCHEMA_VERSION, "Unsupported capability profile schema_version {} (expected {SCHEMA_VERSION}).", profile.schema_version);
    validate_name(&profile.name)?;
    ensure!(!profile.description.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f), "Profile description contains control characters.");
    ensure!(!profile.notes.bytes().any(|b| (b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t')) || b == 0x7f), "Profile notes contain control characters.");
    ensure!(!looks_like_secret(&profile.description) && !looks_like_secret(&profile.notes), "Profile description and notes must never contain secret tokens.");
    for (provider, caps) in &profile.providers {
        validate_provider(provider)?;
        for (kind, allow, deny) in caps.kinds() { validate_kind_pair(allow, deny, profile.strict, provider, kind)?; }
        let ctx = format!("providers.{provider}");
        for cred in &caps.credentials { validate_credential_ref(cred, &ctx)?; }
    }
    Ok(())
}

#[derive(Serialize)]
struct CanonicalProfile<'a> {
    schema_version: u32, name: &'a str, description: &'a str, strict: bool,
    notes: &'a str, providers: &'a BTreeMap<String, ProviderCapabilities>,
}

fn serialize_canonical(p: &CapabilityProfile) -> Result<String> {
    serde_json::to_string(&CanonicalProfile {
        schema_version: p.schema_version, name: &p.name, description: &p.description,
        strict: p.strict, notes: &p.notes, providers: &p.providers,
    }).context("serializing canonical capability profile")
}

pub fn canonical_json(profile: &CapabilityProfile) -> Result<String> {
    let mut normalized = profile.clone();
    normalize_profile(&mut normalized);
    validate_profile(&normalized)?;
    serialize_canonical(&normalized)
}

fn digest_of_json(json: &str, hash_fn: fn(&[u8]) -> String) -> Result<String> {
    let d = hash_fn(json.as_bytes());
    ensure!(is_sha256_hex(&d), "Hash function did not return a 64-character lowercase hex SHA-256 digest.");
    Ok(d)
}

fn digest_validated(profile: &CapabilityProfile, hash_fn: fn(&[u8]) -> String) -> Result<String> {
    let mut n = profile.clone();
    normalize_profile(&mut n);
    digest_of_json(&serialize_canonical(&n)?, hash_fn)
}

pub fn canonical_digest(profile: &CapabilityProfile, hash_fn: fn(&[u8]) -> String) -> Result<String> {
    digest_of_json(&canonical_json(profile)?, hash_fn)
}

pub fn verify_assignment_digest(task_id: u32, a: &TaskProfileAssignment, hash_fn: fn(&[u8]) -> String) -> Result<String> {
    ensure!(task_id > 0, "task_profiles contains invalid task id 0.");
    ensure!(a.profile == a.snapshot.name, "Task #{task_id} profile {:?} does not match snapshot name {:?}.", a.profile, a.snapshot.name);
    ensure!(a.strict == a.snapshot.strict, "Task #{task_id} strict={} does not match snapshot strict={}.", a.strict, a.snapshot.strict);
    validate_profile(&a.snapshot).with_context(|| format!("validating task #{task_id} profile snapshot"))?;
    ensure!(is_sha256_hex(&a.digest), "Task #{task_id} has invalid digest {:?} (expected 64 lowercase hex characters).", a.digest);
    let computed = digest_validated(&a.snapshot, hash_fn)?;
    ensure!(a.digest == computed, "Task #{task_id} profile snapshot digest mismatch (recorded {}, computed {}).", short_digest(&a.digest), short_digest(&computed));
    Ok(computed)
}

// --- Built-in templates ---

type TemplateSpec = (&'static str, bool, &'static [&'static str], &'static [&'static str], &'static [&'static str], &'static str, &'static str);

const TEMPLATES: &[TemplateSpec] = &[
    (TEMPLATE_STRICT_READONLY, true, &[], &["claude-in-chrome"], &[],
     "Strict read-only profile with zero MCP servers, skills, or plugins enabled.",
     "Requires explicit user verification before start. Empty strict allowlists permit nothing."),
    (TEMPLATE_STANDARD_DEV, false, &[], &[], &[],
     "Standard development baseline inheriting provider defaults.",
     "Non-strict baseline for interactive coding tasks."),
    (TEMPLATE_RESEARCH_ONLY, true, &["docs", "fetch"], &["claude-in-chrome"], &["research"],
     "Strict research profile allowing only read-only docs/fetch MCP servers and research skills.",
     "Verify explicitly before starting a strict research run. Subset of orchestrator-delegable."),
    (TEMPLATE_ORCHESTRATOR_DELEGABLE, true, &["docs", "fetch"], &["claude-in-chrome"], &["research", "review"],
     "Strict parent profile suitable for delegated child tasks (narrowable to research-only or strict-readonly).",
     "Child tasks delegated under this profile must keep strict=true and a subset of these capabilities."),
];

fn build_template(&(name, strict, mcp_a, mcp_d, sk_a, desc, notes): &TemplateSpec) -> CapabilityProfile {
    let caps = ProviderCapabilities {
        mcp_allow: mcp_a.iter().map(|x| (*x).to_owned()).collect(),
        mcp_deny: mcp_d.iter().map(|x| (*x).to_owned()).collect(),
        skills_allow: sk_a.iter().map(|x| (*x).to_owned()).collect(),
        ..ProviderCapabilities::default()
    };
    CapabilityProfile {
        schema_version: SCHEMA_VERSION, name: name.to_owned(), description: desc.to_owned(), strict,
        providers: PROVIDERS.iter().map(|&p| (p.to_owned(), caps.clone())).collect(),
        notes: notes.to_owned(), updated_at: String::new(),
    }
}

pub fn builtin_templates() -> Vec<CapabilityProfile> { TEMPLATES.iter().map(build_template).collect() }
pub fn builtin_template(name: &str) -> Option<CapabilityProfile> { TEMPLATES.iter().find(|t| t.0 == name).map(build_template) }

// --- Delegable subset check ---

enum CapSet<'a> { Explicit(BTreeSet<&'a str>), Open(BTreeSet<&'a str>) }

fn effective_set<'a>(strict: bool, allow: &'a [String], deny: &'a [String]) -> CapSet<'a> {
    let deny_set: BTreeSet<&str> = deny.iter().map(String::as_str).collect();
    if deny_set.contains("*") { return CapSet::Explicit(BTreeSet::new()); }
    if strict || (!allow.is_empty() && !allow.iter().any(|x| x == "*")) {
        CapSet::Explicit(allow.iter().map(String::as_str).filter(|x| !deny_set.contains(x)).collect())
    } else { CapSet::Open(deny_set) }
}

fn check_subset_validated(parent: &CapabilityProfile, child: &CapabilityProfile) -> Result<()> {
    let mut problems = Vec::new();
    if parent.strict && !child.strict {
        problems.push(format!("child profile {:?} has strict=false, which is weaker than parent {:?} (strict=true)", child.name, parent.name));
    }
    let empty = ProviderCapabilities::default();
    let providers: BTreeSet<&str> = parent.providers.keys().chain(child.providers.keys()).map(String::as_str).collect();
    for provider in providers {
        let (pe, ce) = (parent.providers.get(provider), child.providers.get(provider));
        match (pe, ce) {
            (None, Some(_)) if parent.strict => { problems.push(format!("providers.{provider}: parent {:?} is strict and does not enable provider {provider:?}", parent.name)); continue; }
            (Some(_), None) if child.strict => continue,
            _ => {}
        }
        let (pc, cc) = (pe.unwrap_or(&empty), ce.unwrap_or(&empty));
        for ((kind, pa, pd), (_, ca, cd)) in pc.kinds().into_iter().zip(cc.kinds()) {
            match (effective_set(parent.strict, pa, pd), effective_set(child.strict, ca, cd)) {
                (CapSet::Explicit(_), CapSet::Open(_)) => problems.push(format!("providers.{provider}.{kind}: child inherits unrestricted defaults, broader than parent's allowlist")),
                (CapSet::Explicit(p), CapSet::Explicit(c)) => for x in c.difference(&p) { problems.push(format!("providers.{provider}.{kind}: child allows {x:?}, which parent does not allow")); },
                (CapSet::Open(p), CapSet::Explicit(c)) => for x in c.intersection(&p) { problems.push(format!("providers.{provider}.{kind}: child allows {x:?}, which parent denies")); },
                (CapSet::Open(p), CapSet::Open(c)) => for x in p.difference(&c) { problems.push(format!("providers.{provider}.{kind}: child omits parent's deny of {x:?}")); },
            }
        }
        if parent.strict || !pc.credentials.is_empty() {
            let p_creds: BTreeSet<&str> = pc.credentials.iter().map(String::as_str).collect();
            for cred in cc.credentials.iter().filter(|c| !p_creds.contains(c.as_str())) {
                problems.push(format!("providers.{provider}.credentials: child requests {cred:?}, which parent does not grant"));
            }
        }
    }
    ensure!(problems.is_empty(), "Capability profile {:?} is not a delegable subset of {:?}: {}", child.name, parent.name, problems.join("; "));
    Ok(())
}

pub fn check_subset(parent: &CapabilityProfile, child: &CapabilityProfile) -> Result<()> {
    validate_profile(parent).context("invalid parent capability profile")?;
    validate_profile(child).context("invalid child capability profile")?;
    check_subset_validated(parent, child)
}
pub fn is_subset_of(parent: &CapabilityProfile, child: &CapabilityProfile) -> bool { check_subset(parent, child).is_ok() }

// --- On-disk storage ---

fn personal_dir(home: &Path) -> PathBuf { home.join(PROFILES_DIR) }
fn board_profiles_path(project: &Path) -> PathBuf { project.join(".entomatica").join(BOARD_PROFILES_FILE) }

fn profile_json_path(dir: PathBuf, kind: &str, name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    let file = format!("{name}.json");
    let path = dir.join(&file);
    ensure!(path.file_name() == Some(OsStr::new(&file)), "Refusing unsafe {kind} path for {name:?}.");
    Ok(path)
}
fn personal_profile_path(home: &Path, name: &str) -> Result<PathBuf> { profile_json_path(personal_dir(home), "profile", name) }
fn attestation_file_path(home: &Path, name: &str) -> Result<PathBuf> { profile_json_path(personal_dir(home).join(ATTESTATIONS_DIR), "attestation", name) }

fn ensure_not_symlink(path: &Path) -> Result<()> {
    ensure!(!is_symlink_or_reparse(path), "Refusing symlink or reparse point at {}.", path.display());
    Ok(())
}

fn read_profile_text_capped(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    ensure_not_symlink(path)?;
    ensure!(meta.is_file(), "Expected a regular file at {}.", path.display());
    ensure!(meta.len() <= MAX_PROFILE_BYTES as u64, "{} exceeds {} bytes.", path.display(), MAX_PROFILE_BYTES);
    let bytes = read_capped(path, MAX_PROFILE_BYTES + 1)?;
    ensure!(bytes.len() <= MAX_PROFILE_BYTES, "{} exceeds {} bytes.", path.display(), MAX_PROFILE_BYTES);
    let text = String::from_utf8(bytes).with_context(|| format!("{} is not valid UTF-8", path.display()))?;
    Ok(strip_bom(&text).to_owned())
}

fn write_json<T: Serialize>(path: &Path, value: &T, private: bool) -> Result<()> {
    let parent = path.parent().context("profile path has no parent directory")?;
    ensure_not_symlink(path)?;
    if parent.exists() { ensure_not_symlink(parent)?; }
    if private {
        ensure_private_dir(parent)?;
    } else if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    ensure_not_symlink(parent)?;
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    if private {
        atomic_write_private(path, &bytes)
    } else {
        atomic_write(path, &bytes)
    }
}

/// Held from reading a file that several commands change until it is written back, so none of them
/// drops what another one added.
fn lock_beside(path: &Path, private: bool) -> Result<File> {
    let parent = path.parent().context("profile path has no parent directory")?;
    if parent.exists() { ensure_not_symlink(parent)?; }
    if private { ensure_private_dir(parent)?; } else { fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?; }
    ensure_not_symlink(parent)?;
    let lock = path.with_extension("lock");
    ensure_not_symlink(&lock)?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let file = opts.open(&lock).with_context(|| format!("opening {}", lock.display()))?;
    file.lock().with_context(|| format!("locking {}", lock.display()))?;
    Ok(file)
}

fn read_opt_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        Ok(_) => {}
    }
    let raw = read_profile_text_capped(path)?;
    Ok(Some(serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?))
}

fn load_board_profiles_inner(project: &Path, verify_tasks: bool) -> Result<BoardProfilesFile> {
    let path = board_profiles_path(project);
    let Some(file) = read_opt_json::<BoardProfilesFile>(&path)? else { return Ok(BoardProfilesFile::default()); };
    ensure!(file.schema_version == SCHEMA_VERSION, "{} has unsupported schema_version {}", path.display(), file.schema_version);
    for (key, profile) in &file.overrides {
        ensure!(key == &profile.name, "{}: override key {key:?} does not match profile name {:?}", path.display(), profile.name);
        validate_profile(profile).with_context(|| format!("validating board override {key:?}"))?;
    }
    if verify_tasks {
        for (&task_id, assignment) in &file.task_profiles {
            verify_assignment_digest(task_id, assignment, sha256_hex).with_context(|| format!("{}: invalid task_profiles entry", path.display()))?;
        }
    }
    Ok(file)
}
pub fn load_board_profiles(project: &Path) -> Result<BoardProfilesFile> { load_board_profiles_inner(project, true) }

fn load_personal_profile(home: &Path, name: &str) -> Result<Option<CapabilityProfile>> {
    let path = personal_profile_path(home, name)?;
    let Some(profile) = read_opt_json::<CapabilityProfile>(&path)? else { return Ok(None); };
    ensure!(profile.name == name, "{}: file name {name:?} does not match profile name {:?}", path.display(), profile.name);
    validate_profile(&profile)?;
    Ok(Some(profile))
}

fn load_attestation_file(home: &Path, name: &str) -> Result<AttestationFile> {
    let path = attestation_file_path(home, name)?;
    let Some(file) = read_opt_json::<AttestationFile>(&path)? else { return Ok(AttestationFile::default()); };
    ensure!(file.schema_version == SCHEMA_VERSION, "{} has unsupported schema_version {}", path.display(), file.schema_version);
    Ok(file)
}

fn resolve_from_board(home: &Path, board: Option<&BoardProfilesFile>, name: &str) -> Result<Option<ResolvedProfile>> {
    if let Some(p) = board.and_then(|b| b.overrides.get(name)) { return Ok(Some(ResolvedProfile { scope: ProfileScope::Board, profile: p.clone() })); }
    if let Some(profile) = load_personal_profile(home, name)? { return Ok(Some(ResolvedProfile { scope: ProfileScope::Personal, profile })); }
    Ok(builtin_template(name).map(|profile| ResolvedProfile { scope: ProfileScope::Template, profile }))
}

pub fn load_profile(home: &Path, project: Option<&Path>, name: &str) -> Result<Option<ResolvedProfile>> {
    validate_name(name)?;
    let board = project.map(|p| load_board_profiles_inner(p, false)).transpose()?;
    resolve_from_board(home, board.as_ref(), name)
}

pub fn save_profile(home: &Path, project: Option<&Path>, scope: ProfileScope, profile: &CapabilityProfile) -> Result<CapabilityProfile> {
    ensure!(scope != ProfileScope::Template, "Built-in templates cannot be overwritten; save under personal or board scope.");
    let mut cleaned = profile.clone();
    if cleaned.schema_version == 0 { cleaned.schema_version = SCHEMA_VERSION; }
    normalize_profile(&mut cleaned);
    if cleaned.updated_at.trim().is_empty() { cleaned.updated_at = utc_now_iso(); }
    validate_profile(&cleaned)?;
    match scope {
        ProfileScope::Personal => write_json(&personal_profile_path(home, &cleaned.name)?, &cleaned, true)?,
        ProfileScope::Board => {
            let proj = project.context("Saving a board override requires --project.")?;
            let _lock = lock_beside(&board_profiles_path(proj), false)?;
            let mut board = load_board_profiles_inner(proj, false)?;
            board.overrides.insert(cleaned.name.clone(), cleaned.clone());
            write_json(&board_profiles_path(proj), &board, false)?;
        }
        ProfileScope::Template => unreachable!(),
    }
    Ok(cleaned)
}

pub fn delete_profile(home: &Path, project: Option<&Path>, scope: ProfileScope, name: &str) -> Result<()> {
    validate_name(name)?;
    ensure!(scope != ProfileScope::Template, "Built-in templates cannot be deleted.");
    match scope {
        ProfileScope::Personal => {
            let path = personal_profile_path(home, name)?;
            ensure_not_symlink(&path)?;
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => bail!("No personal capability profile named {name:?}."),
                Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
            }
            remove_if_exists(&attestation_file_path(home, name)?)?;
        }
        ProfileScope::Board => {
            let proj = project.context("Deleting a board override requires --project.")?;
            let _lock = lock_beside(&board_profiles_path(proj), false)?;
            let mut board = load_board_profiles_inner(proj, false)?;
            ensure!(board.overrides.remove(name).is_some(), "No board override capability profile named {name:?}.");
            write_json(&board_profiles_path(proj), &board, false)?;
        }
        ProfileScope::Template => unreachable!(),
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileFull {
    #[serde(flatten)]
    pub summary: ProfileSummary,
    pub profile: CapabilityProfile,
}

fn collect_profiles(home: &Path, project: Option<&Path>, hash_fn: fn(&[u8]) -> String) -> Result<Vec<(ProfileSummary, CapabilityProfile)>> {
    let (mut personal, dir) = (BTreeMap::<String, CapabilityProfile>::new(), personal_dir(home));
    if dir.is_dir() && !is_symlink_or_reparse(&dir) {
        for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let path = entry?.path();
            if is_symlink_or_reparse(&path) || !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) { continue; }
            let Some(stem) = path.file_name().and_then(|s| s.to_str()).filter(|n| !n.starts_with('.')).and_then(|n| n.strip_suffix(".json")) else { continue };
            if validate_name(stem).is_err() {
                eprintln!("Warning: skipping profile with invalid filename {}", path.display());
                continue;
            }
            match load_personal_profile(home, stem) {
                Ok(Some(p)) => { personal.insert(p.name.clone(), p); }
                Ok(None) => {}
                Err(err) => { eprintln!("Warning: skipping corrupt profile {}: {err:#}", path.display()); }
            }
        }
    }
    let board_overrides = project.map(|p| load_board_profiles_inner(p, false)).transpose()?.map_or_else(BTreeMap::new, |b| b.overrides);
    let names: BTreeSet<String> = personal.keys().chain(board_overrides.keys()).cloned().collect();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let (scope, profile, overrides_personal) = match board_overrides.get(&name) {
            Some(p) => (ProfileScope::Board, p, personal.contains_key(&name)),
            None => (ProfileScope::Personal, &personal[&name], false),
        };
        let digest = digest_validated(profile, hash_fn)?;
        let att_file = load_attestation_file(home, &name).unwrap_or_else(|err| {
            eprintln!("Warning: ignoring corrupt attestation for {name:?}: {err:#}");
            AttestationFile::default()
        });
        let (mut verified_providers, mut stale_providers) = (Vec::new(), Vec::new());
        for provider in profile.providers.keys() {
            if let Some(att) = att_file.providers.get(provider) {
                if att.profile == profile.name && att.provider == *provider && att.digest == digest { verified_providers.push(provider.clone()); }
                else { stale_providers.push(provider.clone()); }
            }
        }
        let summary = ProfileSummary {
            name: profile.name.clone(), scope, strict: profile.strict, description: profile.description.clone(),
            digest, providers: profile.providers.keys().cloned().collect(), verified_providers, stale_providers,
            updated_at: profile.updated_at.clone(), overrides_personal,
        };
        out.push((summary, profile.clone()));
    }
    Ok(out)
}

pub fn list_profiles(home: &Path, project: Option<&Path>, hash_fn: fn(&[u8]) -> String) -> Result<Vec<ProfileSummary>> {
    Ok(collect_profiles(home, project, hash_fn)?.into_iter().map(|(s, _)| s).collect())
}

/// Lists all visible capability profiles with their full [`CapabilityProfile`] bodies inline.
pub fn list_full(home: &Path, project: Option<&Path>, hash_fn: fn(&[u8]) -> String) -> Result<Vec<ProfileFull>> {
    Ok(collect_profiles(home, project, hash_fn)?
        .into_iter()
        .map(|(summary, profile)| ProfileFull { summary, profile })
        .collect())
}

// --- Attestations, start gate & task application ---

fn build_attestations(home: &Path, profile: &CapabilityProfile, providers: &[&str], note: &str, cli_version: Option<&str>, hash_fn: fn(&[u8]) -> String) -> Result<Vec<Attestation>> {
    validate_profile(profile)?;
    ensure!(!looks_like_secret(note), "Verification note must not contain secret values.");
    for &p in providers {
        validate_provider(p)?;
        ensure!(profile.providers.contains_key(p), "Capability profile {:?} has no {p:?} provider section to verify.", profile.name);
    }
    let (digest, now, trimmed_note) = (digest_validated(profile, hash_fn)?, utc_now_iso(), note.trim().to_owned());
    let (ver, platform) = (cli_version.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned), Some(std::env::consts::OS.to_owned()));
    let path = attestation_file_path(home, &profile.name)?;
    let _lock = lock_beside(&path, true)?;
    let mut store = load_attestation_file(home, &profile.name)?;
    let mut recorded = Vec::with_capacity(providers.len());
    for &p in providers {
        let att = Attestation { schema_version: SCHEMA_VERSION, profile: profile.name.clone(), provider: p.to_owned(), digest: digest.clone(), verified_at: now.clone(), note: trimmed_note.clone(), cli_version: ver.clone(), platform: platform.clone() };
        store.providers.insert(p.to_owned(), att.clone());
        recorded.push(att);
    }
    write_json(&path, &store, true)?;
    Ok(recorded)
}

pub fn record_attestation(home: &Path, profile: &CapabilityProfile, provider: &str, note: &str, cli_version: Option<&str>, hash_fn: fn(&[u8]) -> String) -> Result<Attestation> {
    Ok(build_attestations(home, profile, &[provider], note, cli_version, hash_fn)?.pop().unwrap())
}

fn verify_attestation_with_digest(home: &Path, profile: &CapabilityProfile, provider: &str, current_digest: &str) -> Result<Attestation> {
    let store = load_attestation_file(home, &profile.name)?;
    let Some(att) = store.providers.get(provider) else {
        bail!("Strict capability profile {:?} is not verified for provider {provider:?}. Inspect it and verify explicitly with: entomatica profiles verify {} --provider {provider}", profile.name, profile.name);
    };
    ensure!(att.schema_version == SCHEMA_VERSION, "Attestation for {:?} ({provider}) has unsupported schema_version {}. Re-verify explicitly.", profile.name, att.schema_version);
    ensure!(att.profile == profile.name && att.provider == provider, "Attestation target mismatch for {:?} ({provider}): recorded for {:?} ({}). Re-verify explicitly.", profile.name, att.profile, att.provider);
    ensure!(att.digest == current_digest, "Strict capability profile {:?} changed since verification for {provider:?} (attested digest {}, current digest {}). Re-verify explicitly with: entomatica profiles verify {} --provider {provider}",
        profile.name, short_digest(&att.digest), short_digest(current_digest), profile.name);
    Ok(att.clone())
}

pub fn verify_attestation(home: &Path, profile: &CapabilityProfile, provider: &str, hash_fn: fn(&[u8]) -> String) -> Result<Attestation> {
    validate_profile(profile)?;
    validate_provider(provider)?;
    let digest = digest_validated(profile, hash_fn)?;
    verify_attestation_with_digest(home, profile, provider, &digest)
}

pub fn check_start(home: &Path, profile: &CapabilityProfile, provider: &str, hash_fn: fn(&[u8]) -> String) -> Result<StartCheck> {
    validate_profile(profile)?;
    validate_provider(provider)?;
    let digest = digest_validated(profile, hash_fn)?;
    if !profile.strict { return Ok(StartCheck::AllowedNonStrict { digest }); }
    ensure!(profile.providers.contains_key(provider), "Strict capability profile {:?} has no {provider:?} provider variant; refusing start (strict profiles never fall back to provider defaults).", profile.name);
    let attestation = verify_attestation_with_digest(home, profile, provider, &digest)?;
    Ok(StartCheck::VerifiedStrict { digest, attestation })
}

pub fn apply_to_task(home: &Path, project: &Path, task_id: u32, profile_name: &str, parent_task_id: Option<u32>, caller: Option<u32>, hash_fn: fn(&[u8]) -> String) -> Result<TaskProfileAssignment> {
    ensure!(task_id > 0, "Task id must be a positive integer.");
    if let Some(from) = caller { ensure!(from != task_id, "Refusing profile apply: session #{from} cannot change its own capability profile."); }
    validate_name(profile_name)?;
    let _lock = lock_beside(&board_profiles_path(project), false)?;
    let mut board = load_board_profiles_inner(project, false)?;
    let resolved = resolve_from_board(home, Some(&board), profile_name)?.with_context(|| format!("No capability profile or template named {profile_name:?}."))?;
    let check_parent = |board: &BoardProfilesFile, id: u32, role: &str| -> Result<()> {
        if let Some(assigned) = board.task_profiles.get(&id) {
            verify_assignment_digest(id, assigned, hash_fn)?;
            check_subset_validated(&assigned.snapshot, &resolved.profile).with_context(|| {
                format!("Task #{task_id} cannot use profile {:?} under {role} task #{id} (profile {:?})", resolved.profile.name, assigned.profile)
            })?;
        }
        Ok(())
    };
    if let Some(from) = caller { check_parent(&board, from, "caller")?; }
    if let Some(pid) = parent_task_id { if caller != Some(pid) { check_parent(&board, pid, "parent")?; } }
    let board_db = match project.canonicalize() {
        Ok(canon) if canon.join(".entomatica").join("board.sqlite3").is_file() => Some(
            crate::board::Board::current(&canon)
                .context("Could not open board database to verify task state and ownership.")?
                .context("Board database is unreadable; refusing profile apply.")?,
        ),
        _ => None,
    };
    if let Some(from) = caller {
        ensure!(board.task_profiles.contains_key(&from), "Refusing profile apply: session #{from} has no assigned capability profile to delegate to task #{task_id}.");
        if let Some(existing) = board.task_profiles.get(&task_id) {
            verify_assignment_digest(task_id, existing, hash_fn)?;
            check_subset_validated(&existing.snapshot, &resolved.profile).with_context(|| {
                format!("Task #{task_id} cannot widen existing profile {:?} to {:?}", existing.profile, resolved.profile.name)
            })?;
        }
        let mut verified_descendant = false;
        let mut effective_parent = parent_task_id;
        if let Some(mut db) = board_db {
            let task = db.task(task_id)
                .with_context(|| format!("Refusing profile apply: task #{task_id} was not found on this board."))?;
            ensure!(
                task.state == "queued",
                "Refusing profile apply: task #{task_id} is {} (agent sessions may only apply profiles to queued tasks).",
                task.state
            );
            if let Some(pid) = parent_task_id {
                ensure!(
                    task.parent == Some(pid),
                    "Refusing profile apply: --parent {pid} does not match board parent {:?} of task #{task_id}.",
                    task.parent
                );
            }
            effective_parent = task.parent;
            let mut cur = task.parent;
            let mut seen = BTreeSet::new();
            while let Some(anc) = cur {
                if anc == from {
                    verified_descendant = true;
                    break;
                }
                if !seen.insert(anc) || seen.len() > 64 { break; }
                check_parent(&board, anc, "ancestor")?;
                cur = db.task(anc).ok().and_then(|t| t.parent);
            }
        }
        if !verified_descendant {
            let Some(pid) = effective_parent else {
                bail!("Refusing profile apply: session #{from} cannot modify root task #{task_id} (task has no parent).");
            };
            ensure!(pid == from, "Refusing profile apply: session #{from} is not the parent of task #{task_id} (parent #{pid}).");
        }
    } else if let Some(mut db) = board_db {
        if let Ok(task) = db.task(task_id) {
            ensure!(
                !matches!(task.state.as_str(), "running" | "starting" | "done"),
                "Refusing profile apply: task #{task_id} is {} and its capability profile cannot be modified.",
                task.state
            );
        }
    }
    let digest = digest_validated(&resolved.profile, hash_fn)?;
    let assignment = TaskProfileAssignment { profile: resolved.profile.name.clone(), scope: resolved.scope, strict: resolved.profile.strict, digest, applied_at: utc_now_iso(), snapshot: resolved.profile };
    board.task_profiles.insert(task_id, assignment.clone());
    write_json(&board_profiles_path(project), &board, false)?;
    Ok(assignment)
}

// --- CLI ---

fn parse_opts(args: &[String], value_opts: &[&str], bool_opts: &[&str]) -> Result<CliArgs> {
    let parsed = CliArgs::parse(args, value_opts)?;
    let allowed: Vec<&str> = value_opts.iter().chain(bool_opts).copied().collect();
    parsed.reject_unknown(&allowed)?;
    for k in parsed.values.keys() { ensure!(value_opts.contains(&k.as_str()), "Unknown option {k}."); }
    Ok(parsed)
}
fn fmt_out<T: Serialize>(as_json: bool, val: &T, text: impl FnOnce() -> String) -> Result<String> {
    if as_json { Ok(serde_json::to_string_pretty(val)?) } else { Ok(text()) }
}
fn refuse_from_session(caller: Option<u32>, verb: &str) -> Result<()> {
    ensure!(caller.is_none(), "Refusing `profiles {verb}` from agent session (task #{}): only the user may modify, delete, or verify capability profiles.", caller.unwrap_or(0));
    Ok(())
}
fn load_profile_req(home: &Path, project: Option<&Path>, name: &str) -> Result<ResolvedProfile> {
    load_profile(home, project, name)?.with_context(|| format!("No capability profile or template named {name:?}."))
}

pub fn cli(home: &Path, project: Option<&Path>, caller: Option<u32>, args: &[String], hash_fn: fn(&[u8]) -> String) -> Result<String> {
    let Some((verb, rest)) = args.split_first() else {
        bail!("Usage: entomatica profiles <list|show|save|delete|verify|templates|apply|check> [OPTIONS]");
    };
    match verb.as_str() {
        "list" => {
            let a = parse_opts(rest, &[], &["--json", "--full"])?;
            ensure!(a.positional.is_empty(), "Usage: profiles list [--full] [--json]");
            let fmt_item = |i: &ProfileSummary| {
                let tag = if !i.strict { String::new() } else if i.verified_providers.is_empty() { " [unverified]".to_owned() } else { format!(" [verified: {}]", i.verified_providers.join(",")) };
                format!("{} ({}, {}, {}){tag}", i.name, i.scope.as_str(), if i.strict { "strict" } else { "standard" }, short_digest(&i.digest))
            };
            const EMPTY: &str = "No saved capability profiles. Run `entomatica profiles templates` to inspect built-in presets.";
            if a.has("--full") {
                let items = list_full(home, project, hash_fn)?;
                fmt_out(a.has("--json"), &items, || if items.is_empty() { EMPTY.to_owned() } else { items.iter().map(|f| fmt_item(&f.summary)).collect::<Vec<_>>().join("\n") })
            } else {
                let items = list_profiles(home, project, hash_fn)?;
                fmt_out(a.has("--json"), &items, || if items.is_empty() { EMPTY.to_owned() } else { items.iter().map(fmt_item).collect::<Vec<_>>().join("\n") })
            }
        }
        "templates" => {
            let a = parse_opts(rest, &[], &["--json"])?;
            ensure!(a.positional.is_empty(), "Usage: profiles templates [--json]");
            let templates = builtin_templates();
            if a.has("--json") {
                let rows: Vec<Value> = templates.iter().map(|t| Ok(json!({ "name": &t.name, "scope": "template", "strict": t.strict, "description": &t.description, "digest": digest_validated(t, hash_fn)?, "profile": t }))).collect::<Result<_>>()?;
                return Ok(serde_json::to_string_pretty(&rows)?);
            }
            Ok(templates.iter().map(|t| format!("{} ({}): {}", t.name, if t.strict { "strict" } else { "standard" }, t.description)).collect::<Vec<_>>().join("\n"))
        }
        "show" => {
            let a = parse_opts(rest, &[], &["--json"])?;
            ensure!(a.positional.len() == 1, "Usage: profiles show NAME [--json]");
            let resolved = load_profile_req(home, project, &a.positional[0])?;
            let (digest, att_file) = (digest_validated(&resolved.profile, hash_fn)?, load_attestation_file(home, &resolved.profile.name)?);
            let mut attestations = serde_json::Map::new();
            for provider in resolved.profile.providers.keys() {
                if let Some(att) = att_file.providers.get(provider) {
                    let ok = att.profile == resolved.profile.name && att.provider == *provider && att.digest == digest;
                    attestations.insert(provider.clone(), json!({ "verified": ok, "stale": !ok, "digest": &att.digest, "verified_at": &att.verified_at, "note": &att.note }));
                }
            }
            if a.has("--json") {
                return Ok(serde_json::to_string_pretty(&json!({ "scope": resolved.scope, "digest": &digest, "profile": &resolved.profile, "attestations": Value::Object(attestations) }))?);
            }
            let p = &resolved.profile;
            let mut out = format!("{} ({}, {}, digest {})", p.name, resolved.scope.as_str(), if p.strict { "strict" } else { "standard" }, short_digest(&digest));
            if !p.description.is_empty() { out.push_str(&format!("\n{}", p.description)); }
            if !p.notes.is_empty() { out.push_str(&format!("\nNotes: {}", p.notes)); }
            for (provider, caps) in &p.providers {
                let tag = match attestations.get(provider).and_then(|v| v["verified"].as_bool()) { Some(true) => " [verified]", Some(false) => " [stale]", None if p.strict => " [unverified]", None => "" };
                let counts = caps.kinds().map(|(k, al, dn)| format!("{k}(+{}/-{})", al.len(), dn.len())).join(" ");
                out.push_str(&format!("\n  {provider}{tag}: {counts}"));
            }
            Ok(out)
        }
        "save" => {
            refuse_from_session(caller, "save")?;
            let a = parse_opts(rest, &["--file", "--data", "--data-file", "--scope"], &["--json"])?;
            let scope = a.opt("--scope").map(ProfileScope::parse_writable).transpose()?.unwrap_or(ProfileScope::Personal);
            let sources = usize::from(a.opt("--file").is_some()) + usize::from(a.opt("--data-file").is_some()) + usize::from(a.opt("--data").is_some()) + usize::from(!a.positional.is_empty());
            ensure!(sources <= 1, "Pass only one of --file, --data-file, --data, or inline JSON.");
            let raw_json = if let Some(file) = a.opt("--file").or_else(|| a.opt("--data-file")) { read_profile_text_capped(Path::new(file)).with_context(|| format!("reading profile file {file}"))? }
            else if let Some(data) = a.opt("--data") { data.to_owned() }
            else if a.positional.len() == 1 { a.positional[0].clone() }
            else { bail!("Usage: profiles save (--file FILE | --data-file FILE | --data JSON | JSON) [--scope personal|board] [--json]"); };
            let saved = save_profile(home, project, scope, &serde_json::from_str::<CapabilityProfile>(&raw_json).context("parsing capability profile JSON")?)?;
            let digest = digest_validated(&saved, hash_fn)?;
            fmt_out(a.has("--json"), &json!({ "saved": true, "scope": scope, "digest": &digest, "profile": &saved }), || {
                format!("Saved {} profile {:?} (digest {}).{}", scope.as_str(), saved.name, short_digest(&digest), if saved.strict { " Strict profile requires explicit verification before start." } else { "" })
            })
        }
        "delete" => {
            refuse_from_session(caller, "delete")?;
            let a = parse_opts(rest, &["--scope"], &["--json"])?;
            ensure!(a.positional.len() == 1, "Usage: profiles delete NAME [--scope personal|board] [--json]");
            let scope = a.opt("--scope").map(ProfileScope::parse_writable).transpose()?.unwrap_or(ProfileScope::Personal);
            delete_profile(home, project, scope, &a.positional[0])?;
            fmt_out(a.has("--json"), &json!({ "deleted": true, "scope": scope, "name": &a.positional[0] }), || format!("Deleted {} profile {:?}.", scope.as_str(), a.positional[0]))
        }
        "verify" => {
            refuse_from_session(caller, "verify")?;
            let a = parse_opts(rest, &["--provider", "--note", "--cli-version"], &["--json"])?;
            ensure!(a.positional.len() == 1, "Usage: profiles verify NAME [--provider P] [--note TEXT] [--cli-version V] [--json]");
            let resolved = load_profile_req(home, project, &a.positional[0])?;
            let targets: Vec<&str> = match a.opt("--provider") {
                Some(p) => vec![p],
                None => { ensure!(!resolved.profile.providers.is_empty(), "Profile {:?} has no providers configured to verify.", resolved.profile.name); resolved.profile.providers.keys().map(String::as_str).collect() }
            };
            let recorded = build_attestations(home, &resolved.profile, &targets, a.opt("--note").unwrap_or(""), a.opt("--cli-version"), hash_fn)?;
            fmt_out(a.has("--json"), &json!({ "verified": true, "profile": &resolved.profile.name, "attestations": &recorded }), || {
                format!("Verified {:?} for {} (digest {}).", resolved.profile.name, targets.join(", "), recorded.first().map_or("", |x| short_digest(&x.digest)))
            })
        }
        "apply" => {
            let a = parse_opts(rest, &["--parent"], &["--json"])?;
            ensure!(a.positional.len() == 2, "Usage: profiles apply TASK_ID PROFILE_NAME [--parent PARENT_ID] [--json]");
            let proj = project.context("Applying a capability profile to a task requires --project.")?;
            let task_id: u32 = a.positional[0].parse().with_context(|| format!("Invalid task id {:?}.", a.positional[0]))?;
            let parent_id = a.opt("--parent").map(|r| r.parse::<u32>().with_context(|| format!("Invalid parent task id {r:?}."))).transpose()?;
            let assigned = apply_to_task(home, proj, task_id, &a.positional[1], parent_id, caller, hash_fn)?;
            fmt_out(a.has("--json"), &json!({ "applied": true, "task_id": task_id, "assignment": &assigned }), || {
                format!("Applied {} profile {:?} to task #{task_id} (digest {}).", assigned.scope.as_str(), assigned.profile, short_digest(&assigned.digest))
            })
        }
        "check" => {
            let a = parse_opts(rest, &["--provider"], &["--json"])?;
            ensure!(a.positional.len() == 1, "Usage: profiles check NAME --provider P [--json]");
            let provider = a.opt("--provider").context("profiles check requires --provider claude|codex|grok|antigravity.")?;
            let resolved = load_profile_req(home, project, &a.positional[0])?;
            let result = check_start(home, &resolved.profile, provider, hash_fn)?;
            fmt_out(a.has("--json"), &result, || match &result {
                StartCheck::AllowedNonStrict { digest } => format!("Profile {:?} ({provider}) allowed (non-strict, digest {}).", resolved.profile.name, short_digest(digest)),
                StartCheck::VerifiedStrict { digest, .. } => format!("Profile {:?} ({provider}) verified for strict start (digest {}).", resolved.profile.name, short_digest(digest)),
            })
        }
        other => bail!("Unknown profiles verb {other:?}. Use list, show, save, delete, verify, templates, apply, or check."),
    }
}
