//! Capability profiles (F110): per-provider MCP server, skill, and plugin allow/deny policies,
//! built-in templates, strict-mode verification attestations, delegable subset enforcement, and
//! CLI entry helpers.
//!
//! SOURCE: Adapted in behaviour from `src/profiles.ts`,
//! `src/strict-attest.ts`, `src/strict-claude.ts`, and
//! `src/profile-editor.ts` (r-spring/entomatical, branch
//! `development/entomatica`, revision `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL version
//! 3 by its LICENSE file).
//!
//! What is kept:
//! - Strict key validation (`deny_unknown_fields`): profiles carry only capability identifiers and
//!   opaque credential references (`account:<name>` / `env:<VAR>`), never commands, headers, or
//!   secret values.
//! - Deterministic canonical JSON SHA-256 digests so any edit invalidates prior strict attestations.
//! - Fail-closed strict semantics: a `strict: true` profile refuses start without a matching
//!   explicit user-recorded attestation for the exact canonical digest and provider, and empty
//!   strict allowlists allow nothing (never falling back to provider defaults).
//! - Pinned task snapshots so later profile edits never silently broaden a task's capabilities.
//!
//! What differs in this new Rust implementation:
//! - Stores personal profiles as individual JSON files under `<home>/profiles/<name>.json`,
//!   per-board overrides and task assignments in `<project>/.entomatica/profiles.json`, and
//!   user-recorded strict attestations solely under `<home>/profiles/attestations/<name>.json`
//!   (outside any repository so agent sessions cannot forge attestations).
//! - Adds explicit per-provider allow/deny lists for MCP servers, skills, and plugins, four
//!   built-in templates (`strict-readonly`, `standard-dev`, `research-only`,
//!   `orchestrator-delegable`), delegable subset checking (`is_subset_of` / `check_subset`), and a
//!   self-contained `cli()` helper that refuses profile mutations from agent sessions (`caller`).
//! - Never reads or writes provider configuration folders (`~/.claude`, `~/.codex`, `~/.gemini`,
//!   `~/.grok`) and accepts a caller-supplied SHA-256 function (`crate::vault::sha256_hex`) to
//!   avoid duplicate crypto or extra dependencies.

use crate::context_store::{is_windows_reserved_name, utc_now_iso};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Current on-disk schema version for capability profile, board override, and attestation JSON.
pub const SCHEMA_VERSION: u32 = 1;
/// Supported agent providers.
pub const PROVIDERS: &[&str] = &["claude", "codex", "grok", "antigravity"];
/// Directory under Entomatica's home holding personal capability profile JSON files.
pub const PROFILES_DIR: &str = "profiles";
/// Subdirectory under `<home>/profiles/` holding user-recorded strict verification attestations.
pub const ATTESTATIONS_DIR: &str = "attestations";
/// Per-board override and task-assignment JSON file inside `<project>/.entomatica/`.
pub const BOARD_PROFILES_FILE: &str = "profiles.json";

/// Built-in template names.
pub const TEMPLATE_STRICT_READONLY: &str = "strict-readonly";
pub const TEMPLATE_STANDARD_DEV: &str = "standard-dev";
pub const TEMPLATE_RESEARCH_ONLY: &str = "research-only";
pub const TEMPLATE_ORCHESTRATOR_DELEGABLE: &str = "orchestrator-delegable";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Where a capability profile lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileScope {
    Personal,
    Board,
    Template,
}

impl ProfileScope {
    pub fn as_str(self) -> &'static str {
        match self {
            ProfileScope::Personal => "personal",
            ProfileScope::Board => "board",
            ProfileScope::Template => "template",
        }
    }

    pub fn parse_writable(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "personal" | "user" | "home" => Ok(ProfileScope::Personal),
            "board" | "workspace" | "project" => Ok(ProfileScope::Board),
            other => bail!("Unknown profile scope {other:?}. Use personal or board."),
        }
    }
}

/// Per-provider capability allow/deny policy for MCP servers, skills, and plugins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapabilities {
    #[serde(default)]
    pub mcp_allow: Vec<String>,
    #[serde(default)]
    pub mcp_deny: Vec<String>,
    #[serde(default)]
    pub skills_allow: Vec<String>,
    #[serde(default)]
    pub skills_deny: Vec<String>,
    #[serde(default)]
    pub plugins_allow: Vec<String>,
    #[serde(default)]
    pub plugins_deny: Vec<String>,
    /// Opaque credential references (`account:<name>` or `env:<VARIABLE>`), never raw secrets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
}

impl ProviderCapabilities {
    fn normalize(&mut self) {
        sort_dedup(&mut self.mcp_allow);
        sort_dedup(&mut self.mcp_deny);
        sort_dedup(&mut self.skills_allow);
        sort_dedup(&mut self.skills_deny);
        sort_dedup(&mut self.plugins_allow);
        sort_dedup(&mut self.plugins_deny);
        sort_dedup(&mut self.credentials);
    }
}

/// A structured capability profile stored as JSON (or serialized into SQLite prefs/facts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityProfile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub strict: bool,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderCapabilities>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub updated_at: String,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// A resolved profile together with the scope it was loaded from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProfile {
    pub scope: ProfileScope,
    pub profile: CapabilityProfile,
}

/// Explicit user-recorded verification attestation binding a strict profile's canonical digest to
/// one provider. Stored only under `<home>/profiles/attestations/`, never inside a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub profile: String,
    pub provider: String,
    pub digest: String,
    pub verified_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttestationFile {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    #[serde(default)]
    providers: BTreeMap<String, Attestation>,
}

impl Default for AttestationFile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            providers: BTreeMap::new(),
        }
    }
}

/// Frozen capability profile assignment recorded for a specific task ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskProfileAssignment {
    pub profile: String,
    pub scope: ProfileScope,
    pub strict: bool,
    pub digest: String,
    pub applied_at: String,
    pub snapshot: CapabilityProfile,
}

/// Per-board JSON store (`<project>/.entomatica/profiles.json`) holding workspace overrides and
/// task profile assignments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardProfilesFile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub overrides: BTreeMap<String, CapabilityProfile>,
    #[serde(default)]
    pub task_profiles: BTreeMap<u32, TaskProfileAssignment>,
}

impl Default for BoardProfilesFile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            overrides: BTreeMap::new(),
            task_profiles: BTreeMap::new(),
        }
    }
}

/// Outcome of `check_start` when a profile is permitted to launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum StartCheck {
    AllowedNonStrict {
        digest: String,
    },
    VerifiedStrict {
        digest: String,
        attestation: Attestation,
    },
}

/// Summary row returned by `list_profiles` for CLI and UI consumers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileSummary {
    pub name: String,
    pub scope: ProfileScope,
    pub strict: bool,
    pub description: String,
    pub digest: String,
    pub providers: Vec<String>,
    pub verified_providers: Vec<String>,
    pub stale_providers: Vec<String>,
    pub updated_at: String,
    pub overrides_personal: bool,
}

// =================================================================================================
// Validation, normalization, and canonical digests
// =================================================================================================

fn sort_dedup(items: &mut Vec<String>) {
    for item in items.iter_mut() {
        let trimmed = item.trim();
        if trimmed.len() != item.len() {
            *item = trimmed.to_owned();
        }
    }
    items.sort();
    items.dedup();
}

/// Rejects path traversal, slashes, control characters, and Windows reserved device names.
pub fn validate_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty(), "Capability profile name is empty.");
    ensure!(
        name.len() <= 64,
        "Capability profile name {:?} exceeds 64 characters.",
        name
    );
    ensure!(
        !name.contains('/') && !name.contains('\\') && !name.contains("..") && !name.contains(':'),
        "Capability profile name {:?} contains forbidden path characters.",
        name
    );
    let bytes = name.as_bytes();
    ensure!(
        bytes[0].is_ascii_alphanumeric(),
        "Capability profile name {:?} must start with an ASCII letter or digit.",
        name
    );
    ensure!(
        bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-')),
        "Capability profile name {:?} may contain only ASCII letters, digits, '.', '_' and '-'.",
        name
    );
    ensure!(
        !is_windows_reserved_name(name),
        "Capability profile name {:?} uses a reserved Windows device name.",
        name
    );
    Ok(())
}

/// Validates that `provider` is one of the supported agent providers.
pub fn validate_provider(provider: &str) -> Result<()> {
    ensure!(
        PROVIDERS.contains(&provider),
        "Unknown provider {:?}. Supported providers: {}.",
        provider,
        PROVIDERS.join(", ")
    );
    Ok(())
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

fn has_prefixed_secret(text: &str, prefix: &str, min_suffix: usize) -> bool {
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(rel) = text[offset..].find(prefix) {
        let start = offset + rel;
        let boundary_ok = text[..start]
            .chars()
            .next_back()
            .map_or(true, |c| !c.is_alphanumeric());
        if boundary_ok {
            let after = start + prefix.len();
            let suffix_len = bytes[after..]
                .iter()
                .take_while(|&&b| is_token_char(b))
                .count();
            if suffix_len >= min_suffix {
                return true;
            }
        }
        offset = start + prefix.len();
    }
    false
}

fn looks_like_secret(text: &str) -> bool {
    if text.contains("-----BEGIN ") {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "AKIA",
        "AIza",
        "eyJ",
    ];
    PREFIXES.iter().any(|p| has_prefixed_secret(text, p, 10))
}

fn has_long_token_run(text: &str) -> bool {
    let mut run = 0usize;
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            run += 1;
            if run >= 32 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

fn validate_capability_id(id: &str, strict: bool, is_allow: bool, field: &str) -> Result<()> {
    ensure!(!id.is_empty(), "{field} contains an empty capability id.");
    ensure!(
        id.len() <= 200,
        "{field} entry exceeds 200 characters."
    );
    ensure!(
        !id.bytes().any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace()),
        "{field} entry {:?} contains whitespace or control characters.",
        id
    );
    ensure!(
        !looks_like_secret(id),
        "{field} must contain capability identifiers, never secret-shaped values."
    );
    if id == "*" {
        ensure!(
            !(strict && is_allow),
            "{field} cannot use wildcard '*' when strict mode is enabled; list exact capabilities."
        );
        return Ok(());
    }
    ensure!(
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b':' | b'/' | b'-')),
        "{field} entry {:?} is not a valid capability identifier.",
        id
    );
    Ok(())
}

fn validate_credential_ref(cred: &str, where_ctx: &str) -> Result<()> {
    ensure!(
        !looks_like_secret(cred),
        "{where_ctx}.credentials must use opaque references (account:<name> or env:<VAR>), never secrets."
    );
    if let Some(var) = cred.strip_prefix("env:") {
        let bytes = var.as_bytes();
        ensure!(
            !bytes.is_empty()
                && bytes.len() <= 128
                && (bytes[0].is_ascii_uppercase() || bytes[0] == b'_')
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_'),
            "{where_ctx}.credentials env reference must look like env:MY_VAR."
        );
        return Ok(());
    }
    if let Some(acct) = cred.strip_prefix("account:") {
        ensure!(
            !acct.is_empty()
                && acct.len() <= 128
                && !acct.bytes().any(|b| b < 0x20 || b == 0x7f)
                && !has_long_token_run(acct),
            "{where_ctx}.credentials account reference is invalid or looks like a secret token."
        );
        return Ok(());
    }
    bail!(
        "{where_ctx}.credentials entries must begin with account: or env: (never raw secrets)."
    );
}

fn validate_kind_pair(
    allow: &[String],
    deny: &[String],
    strict: bool,
    provider: &str,
    kind: &str,
) -> Result<()> {
    let allow_field = format!("providers.{provider}.{kind}_allow");
    let deny_field = format!("providers.{provider}.{kind}_deny");
    let mut allow_set = BTreeSet::new();
    for id in allow {
        validate_capability_id(id, strict, true, &allow_field)?;
        ensure!(
            allow_set.insert(id.as_str()),
            "{allow_field} lists {:?} more than once.",
            id
        );
    }
    let mut deny_set = BTreeSet::new();
    for id in deny {
        validate_capability_id(id, strict, false, &deny_field)?;
        ensure!(
            deny_set.insert(id.as_str()),
            "{deny_field} lists {:?} more than once.",
            id
        );
        ensure!(
            id == "*" || !allow_set.contains(id.as_str()),
            "providers.{provider}.{kind} lists {:?} in both allow and deny.",
            id
        );
    }
    Ok(())
}

/// Normalizes capability lists (trim, sort, dedup) in place.
pub fn normalize_profile(profile: &mut CapabilityProfile) {
    profile.name = profile.name.trim().to_owned();
    profile.description = profile.description.trim().to_owned();
    profile.notes = profile.notes.trim().to_owned();
    for caps in profile.providers.values_mut() {
        caps.normalize();
    }
}

/// Validates schema version, profile name, provider keys, capability identifiers, and secret hygiene.
///
/// Rejects duplicate entries in raw allow/deny lists; callers that accept unnormalized user input
/// (such as [`save_profile`]) call [`normalize_profile`] first to trim, sort, and deduplicate.
pub fn validate_profile(profile: &CapabilityProfile) -> Result<()> {
    ensure!(
        profile.schema_version == SCHEMA_VERSION,
        "Unsupported capability profile schema_version {} (expected {SCHEMA_VERSION}).",
        profile.schema_version
    );
    validate_name(&profile.name)?;
    ensure!(
        !profile.description.bytes().any(|b| b < 0x20 && b != b'\t'),
        "Profile description contains control characters."
    );
    ensure!(
        !profile
            .notes
            .bytes()
            .any(|b| b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t')),
        "Profile notes contain control characters."
    );
    ensure!(
        !looks_like_secret(&profile.description) && !looks_like_secret(&profile.notes),
        "Profile description and notes must never contain secret tokens."
    );
    for (provider, caps) in &profile.providers {
        validate_provider(provider)?;
        validate_kind_pair(&caps.mcp_allow, &caps.mcp_deny, profile.strict, provider, "mcp")?;
        validate_kind_pair(
            &caps.skills_allow,
            &caps.skills_deny,
            profile.strict,
            provider,
            "skills",
        )?;
        validate_kind_pair(
            &caps.plugins_allow,
            &caps.plugins_deny,
            profile.strict,
            provider,
            "plugins",
        )?;
        let where_ctx = format!("providers.{provider}");
        for cred in &caps.credentials {
            validate_credential_ref(cred, &where_ctx)?;
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct CanonicalProfile<'a> {
    schema_version: u32,
    name: &'a str,
    description: &'a str,
    strict: bool,
    notes: &'a str,
    providers: BTreeMap<&'a str, ProviderCapabilities>,
}

/// Deterministic compact JSON representation of a profile's substantive fields (excludes
/// `updated_at` so timestamps do not alter content digests).
pub fn canonical_json(profile: &CapabilityProfile) -> Result<String> {
    let mut normalized = profile.clone();
    normalize_profile(&mut normalized);
    validate_profile(&normalized)?;
    let providers: BTreeMap<&str, ProviderCapabilities> = normalized
        .providers
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    let view = CanonicalProfile {
        schema_version: normalized.schema_version,
        name: &normalized.name,
        description: &normalized.description,
        strict: normalized.strict,
        notes: &normalized.notes,
        providers,
    };
    serde_json::to_string(&view).context("serializing canonical capability profile")
}

fn is_sha256_hex(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Computes the 64-char hex digest of a profile using the caller-provided SHA-256 function
/// (e.g. `crate::vault::sha256_hex`).
pub fn canonical_digest(
    profile: &CapabilityProfile,
    hash_fn: fn(&[u8]) -> String,
) -> Result<String> {
    let json = canonical_json(profile)?;
    let digest = hash_fn(json.as_bytes());
    ensure!(
        is_sha256_hex(&digest),
        "Hash function did not return a 64-character lowercase hex SHA-256 digest."
    );
    Ok(digest)
}

/// Verifies a pinned `TaskProfileAssignment`'s task id, metadata consistency, snapshot schema,
/// and canonical SHA-256 digest.
pub fn verify_assignment_digest(
    task_id: u32,
    assignment: &TaskProfileAssignment,
    hash_fn: fn(&[u8]) -> String,
) -> Result<String> {
    ensure!(task_id > 0, "task_profiles contains invalid task id 0.");
    ensure!(
        assignment.profile == assignment.snapshot.name,
        "Task #{task_id} profile {:?} does not match snapshot name {:?}.",
        assignment.profile,
        assignment.snapshot.name
    );
    ensure!(
        assignment.strict == assignment.snapshot.strict,
        "Task #{task_id} strict={} does not match snapshot strict={}.",
        assignment.strict,
        assignment.snapshot.strict
    );
    validate_profile(&assignment.snapshot)
        .with_context(|| format!("validating task #{task_id} profile snapshot"))?;
    ensure!(
        is_sha256_hex(&assignment.digest),
        "Task #{task_id} has invalid digest {:?} (expected 64 lowercase hex characters).",
        assignment.digest
    );
    let computed = canonical_digest(&assignment.snapshot, hash_fn)?;
    ensure!(
        assignment.digest == computed,
        "Task #{task_id} profile snapshot digest mismatch (recorded {}, computed {}).",
        short_digest(&assignment.digest),
        short_digest(&computed)
    );
    Ok(computed)
}

// =================================================================================================
// Built-in templates
// =================================================================================================

fn all_providers_map(build: impl Fn(&str) -> ProviderCapabilities) -> BTreeMap<String, ProviderCapabilities> {
    PROVIDERS
        .iter()
        .map(|&p| (p.to_owned(), build(p)))
        .collect()
}

/// Returns the four built-in capability profile templates:
/// `strict-readonly`, `standard-dev`, `research-only`, and `orchestrator-delegable`.
pub fn builtin_templates() -> Vec<CapabilityProfile> {
    vec![
        CapabilityProfile {
            schema_version: SCHEMA_VERSION,
            name: TEMPLATE_STRICT_READONLY.to_owned(),
            description: "Strict read-only profile with zero MCP servers, skills, or plugins enabled."
                .to_owned(),
            strict: true,
            providers: all_providers_map(|_| ProviderCapabilities {
                mcp_deny: vec!["claude-in-chrome".to_owned()],
                ..ProviderCapabilities::default()
            }),
            notes: "Requires explicit user verification before start. Empty strict allowlists permit nothing."
                .to_owned(),
            updated_at: String::new(),
        },
        CapabilityProfile {
            schema_version: SCHEMA_VERSION,
            name: TEMPLATE_STANDARD_DEV.to_owned(),
            description: "Standard development baseline inheriting provider defaults.".to_owned(),
            strict: false,
            providers: all_providers_map(|_| ProviderCapabilities::default()),
            notes: "Non-strict baseline for interactive coding tasks.".to_owned(),
            updated_at: String::new(),
        },
        CapabilityProfile {
            schema_version: SCHEMA_VERSION,
            name: TEMPLATE_RESEARCH_ONLY.to_owned(),
            description: "Strict research profile allowing only read-only docs/fetch MCP servers and research skills."
                .to_owned(),
            strict: true,
            providers: all_providers_map(|_| ProviderCapabilities {
                mcp_allow: vec!["docs".to_owned(), "fetch".to_owned()],
                mcp_deny: vec!["claude-in-chrome".to_owned()],
                skills_allow: vec!["research".to_owned()],
                skills_deny: Vec::new(),
                plugins_allow: Vec::new(),
                plugins_deny: Vec::new(),
                credentials: Vec::new(),
            }),
            notes: "Verify explicitly before starting a strict research run. Subset of orchestrator-delegable."
                .to_owned(),
            updated_at: String::new(),
        },
        CapabilityProfile {
            schema_version: SCHEMA_VERSION,
            name: TEMPLATE_ORCHESTRATOR_DELEGABLE.to_owned(),
            description: "Strict parent profile suitable for delegated child tasks (narrowable to research-only or strict-readonly)."
                .to_owned(),
            strict: true,
            providers: all_providers_map(|_| ProviderCapabilities {
                mcp_allow: vec!["docs".to_owned(), "fetch".to_owned()],
                mcp_deny: vec!["claude-in-chrome".to_owned()],
                skills_allow: vec!["research".to_owned(), "review".to_owned()],
                skills_deny: Vec::new(),
                plugins_allow: Vec::new(),
                plugins_deny: Vec::new(),
                credentials: Vec::new(),
            }),
            notes: "Child tasks delegated under this profile must keep strict=true and a subset of these capabilities."
                .to_owned(),
            updated_at: String::new(),
        },
    ]
}

/// Finds a built-in template by exact name.
pub fn builtin_template(name: &str) -> Option<CapabilityProfile> {
    builtin_templates().into_iter().find(|t| t.name == name)
}

// =================================================================================================
// Delegable subset check
// =================================================================================================

enum CapabilitySet<'a> {
    /// Explicitly allowlisted finite set (`allow \ deny`).
    Explicit(BTreeSet<&'a str>),
    /// Open/inherited set (`Universe \ deny`).
    Open(BTreeSet<&'a str>),
}

fn effective_set<'a>(strict: bool, allow: &'a [String], deny: &'a [String]) -> CapabilitySet<'a> {
    let deny_set: BTreeSet<&str> = deny.iter().map(String::as_str).collect();
    if deny_set.contains("*") {
        return CapabilitySet::Explicit(BTreeSet::new());
    }
    let has_wildcard_allow = !strict && allow.iter().any(|x| x == "*");
    if strict || (!allow.is_empty() && !has_wildcard_allow) {
        let mut allowed = BTreeSet::new();
        for item in allow {
            if !deny_set.contains(item.as_str()) {
                allowed.insert(item.as_str());
            }
        }
        CapabilitySet::Explicit(allowed)
    } else {
        CapabilitySet::Open(deny_set)
    }
}

fn check_kind_subset(
    parent_strict: bool,
    parent_allow: &[String],
    parent_deny: &[String],
    child_strict: bool,
    child_allow: &[String],
    child_deny: &[String],
    provider: &str,
    kind: &str,
    problems: &mut Vec<String>,
) {
    match (
        effective_set(parent_strict, parent_allow, parent_deny),
        effective_set(child_strict, child_allow, child_deny),
    ) {
        (CapabilitySet::Explicit(_), CapabilitySet::Open(_)) => {
            problems.push(format!(
                "providers.{provider}.{kind}: child inherits unrestricted defaults, broader than parent's allowlist"
            ));
        }
        (CapabilitySet::Explicit(p_allowed), CapabilitySet::Explicit(c_allowed)) => {
            for item in c_allowed {
                if !p_allowed.contains(item) {
                    problems.push(format!(
                        "providers.{provider}.{kind}: child allows {item:?}, which parent does not allow"
                    ));
                }
            }
        }
        (CapabilitySet::Open(p_denied), CapabilitySet::Explicit(c_allowed)) => {
            for item in c_allowed {
                if p_denied.contains(item) {
                    problems.push(format!(
                        "providers.{provider}.{kind}: child allows {item:?}, which parent denies"
                    ));
                }
            }
        }
        (CapabilitySet::Open(p_denied), CapabilitySet::Open(c_denied)) => {
            for item in p_denied {
                if !c_denied.contains(item) {
                    problems.push(format!(
                        "providers.{provider}.{kind}: child omits parent's deny of {item:?}"
                    ));
                }
            }
        }
    }
}

/// Validates that `child` is a delegable subset of `parent`: never broader MCP servers, skills,
/// plugins, credentials, or weaker `strict` flag. Returns an actionable error listing all
/// violations.
pub fn check_subset(parent: &CapabilityProfile, child: &CapabilityProfile) -> Result<()> {
    validate_profile(parent).context("invalid parent capability profile")?;
    validate_profile(child).context("invalid child capability profile")?;

    let mut problems = Vec::new();
    if parent.strict && !child.strict {
        problems.push(format!(
            "child profile {:?} has strict=false, which is weaker than parent {:?} (strict=true)",
            child.name, parent.name
        ));
    }

    let empty_caps = ProviderCapabilities::default();
    let mut providers: BTreeSet<&str> = BTreeSet::new();
    for p in parent.providers.keys() {
        providers.insert(p.as_str());
    }
    for p in child.providers.keys() {
        providers.insert(p.as_str());
    }

    for provider in providers {
        let p_entry = parent.providers.get(provider);
        let c_entry = child.providers.get(provider);
        match (p_entry, c_entry) {
            (None, Some(_)) if parent.strict => {
                problems.push(format!(
                    "providers.{provider}: parent {:?} is strict and does not enable provider {provider:?}",
                    parent.name
                ));
                continue;
            }
            (Some(_), None) if child.strict => {
                // Omitting a provider in a strict child disables that provider (narrower than parent).
                continue;
            }
            _ => {}
        }

        let p_caps = p_entry.unwrap_or(&empty_caps);
        let c_caps = c_entry.unwrap_or(&empty_caps);
        check_kind_subset(
            parent.strict,
            &p_caps.mcp_allow,
            &p_caps.mcp_deny,
            child.strict,
            &c_caps.mcp_allow,
            &c_caps.mcp_deny,
            provider,
            "mcp",
            &mut problems,
        );
        check_kind_subset(
            parent.strict,
            &p_caps.skills_allow,
            &p_caps.skills_deny,
            child.strict,
            &c_caps.skills_allow,
            &c_caps.skills_deny,
            provider,
            "skills",
            &mut problems,
        );
        check_kind_subset(
            parent.strict,
            &p_caps.plugins_allow,
            &p_caps.plugins_deny,
            child.strict,
            &c_caps.plugins_allow,
            &c_caps.plugins_deny,
            provider,
            "plugins",
            &mut problems,
        );

        if parent.strict || !p_caps.credentials.is_empty() {
            let p_creds: BTreeSet<&str> = p_caps.credentials.iter().map(String::as_str).collect();
            for cred in &c_caps.credentials {
                if !p_creds.contains(cred.as_str()) {
                    problems.push(format!(
                        "providers.{provider}.credentials: child requests {cred:?}, which parent does not grant"
                    ));
                }
            }
        }
    }

    if !problems.is_empty() {
        bail!(
            "Capability profile {:?} is not a delegable subset of {:?}: {}",
            child.name,
            parent.name,
            problems.join("; ")
        );
    }
    Ok(())
}

/// Returns `true` iff `child` is a valid delegable subset of `parent`.
pub fn is_subset_of(parent: &CapabilityProfile, child: &CapabilityProfile) -> bool {
    check_subset(parent, child).is_ok()
}

// =================================================================================================
// On-disk storage (personal profiles, per-board overrides, user-recorded attestations)
// =================================================================================================

fn personal_dir(home: &Path) -> PathBuf {
    home.join(PROFILES_DIR)
}

fn attestations_dir(home: &Path) -> PathBuf {
    home.join(PROFILES_DIR).join(ATTESTATIONS_DIR)
}

fn personal_profile_path(home: &Path, name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    let file_name = format!("{name}.json");
    let path = personal_dir(home).join(&file_name);
    ensure!(
        path.file_name() == Some(OsStr::new(&file_name)),
        "Refusing unsafe profile path for {:?}.",
        name
    );
    Ok(path)
}

fn attestation_file_path(home: &Path, name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    let file_name = format!("{name}.json");
    let path = attestations_dir(home).join(&file_name);
    ensure!(
        path.file_name() == Some(OsStr::new(&file_name)),
        "Refusing unsafe attestation path for {:?}.",
        name
    );
    Ok(path)
}

fn board_profiles_path(project: &Path) -> PathBuf {
    project.join(".entomatica").join(BOARD_PROFILES_FILE)
}

fn ensure_dir(dir: &Path, private_mode: bool) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    if private_mode {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    #[cfg(not(unix))]
    let _ = private_mode;
    builder
        .create(dir)
        .with_context(|| format!("creating directory {}", dir.display()))
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T, private_mode: bool) -> Result<()> {
    let parent = path.parent().context("path has no parent directory")?;
    ensure_dir(parent, private_mode)?;
    let mut bytes = serde_json::to_vec_pretty(value).context("serializing JSON")?;
    bytes.push(b'\n');

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("profiles");
    let tmp = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if private_mode {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> Result<()> {
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("creating temp file {}", tmp.display()))?;
        f.write_all(&bytes)
            .with_context(|| format!("writing temp file {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("syncing temp file {}", tmp.display()))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("replacing {}", path.display()));
    }
    Ok(())
}

/// Reads `<project>/.entomatica/profiles.json`, returning an empty store when the file does not
/// exist yet. Malformed JSON or unknown versions fail closed with an error.
pub fn load_board_profiles(project: &Path) -> Result<BoardProfilesFile> {
    let path = board_profiles_path(project);
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BoardProfilesFile::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let file: BoardProfilesFile =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    ensure!(
        file.schema_version == SCHEMA_VERSION,
        "{} has unsupported schema_version {}",
        path.display(),
        file.schema_version
    );
    for (key, profile) in &file.overrides {
        ensure!(
            key == &profile.name,
            "{}: override key {:?} does not match profile name {:?}",
            path.display(),
            key,
            profile.name
        );
        validate_profile(profile)
            .with_context(|| format!("validating board override {:?}", key))?;
    }
    for (&task_id, assignment) in &file.task_profiles {
        verify_assignment_digest(task_id, assignment, crate::vault::sha256_hex)
            .with_context(|| format!("{}: invalid task_profiles entry", path.display()))?;
    }
    Ok(file)
}

fn load_personal_profile(home: &Path, name: &str) -> Result<Option<CapabilityProfile>> {
    let path = personal_profile_path(home, name)?;
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let profile: CapabilityProfile =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    ensure!(
        profile.name == name,
        "{}: file name {:?} does not match profile name {:?}",
        path.display(),
        name,
        profile.name
    );
    validate_profile(&profile)?;
    Ok(Some(profile))
}

fn load_attestation_file(home: &Path, name: &str) -> Result<AttestationFile> {
    let path = attestation_file_path(home, name)?;
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(AttestationFile::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let file: AttestationFile =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    ensure!(
        file.schema_version == SCHEMA_VERSION,
        "{} has unsupported schema_version {}",
        path.display(),
        file.schema_version
    );
    Ok(file)
}

/// Resolves a profile by name: board override (`<project>/.entomatica/profiles.json`) takes
/// precedence over personal (`<home>/profiles/<name>.json`), which takes precedence over built-in
/// templates.
pub fn load_profile(
    home: &Path,
    project: Option<&Path>,
    name: &str,
) -> Result<Option<ResolvedProfile>> {
    validate_name(name)?;
    if let Some(proj) = project {
        let board = load_board_profiles(proj)?;
        if let Some(profile) = board.overrides.get(name) {
            return Ok(Some(ResolvedProfile {
                scope: ProfileScope::Board,
                profile: profile.clone(),
            }));
        }
    }
    if let Some(profile) = load_personal_profile(home, name)? {
        return Ok(Some(ResolvedProfile {
            scope: ProfileScope::Personal,
            profile,
        }));
    }
    if let Some(template) = builtin_template(name) {
        return Ok(Some(ResolvedProfile {
            scope: ProfileScope::Template,
            profile: template,
        }));
    }
    Ok(None)
}

/// Saves a capability profile to `<home>/profiles/<name>.json` (`Personal`) or
/// `<project>/.entomatica/profiles.json` (`Board`). Never creates or modifies attestations.
///
/// Normalizes input via [`normalize_profile`] (trim, sort, deduplicate) before calling
/// [`validate_profile`], whereas direct calls to [`validate_profile`] and loaders reject raw
/// duplicate entries.
pub fn save_profile(
    home: &Path,
    project: Option<&Path>,
    scope: ProfileScope,
    profile: &CapabilityProfile,
) -> Result<CapabilityProfile> {
    ensure!(
        scope != ProfileScope::Template,
        "Built-in templates cannot be overwritten; save under personal or board scope."
    );
    let mut cleaned = profile.clone();
    if cleaned.schema_version == 0 {
        cleaned.schema_version = SCHEMA_VERSION;
    }
    normalize_profile(&mut cleaned);
    if cleaned.updated_at.trim().is_empty() {
        cleaned.updated_at = utc_now_iso();
    }
    validate_profile(&cleaned)?;

    match scope {
        ProfileScope::Personal => {
            let path = personal_profile_path(home, &cleaned.name)?;
            write_json_atomic(&path, &cleaned, true)?;
        }
        ProfileScope::Board => {
            let proj = project.context("Saving a board override requires --project.")?;
            let mut board = load_board_profiles(proj)?;
            board.overrides.insert(cleaned.name.clone(), cleaned.clone());
            write_json_atomic(&board_profiles_path(proj), &board, false)?;
        }
        ProfileScope::Template => unreachable!(),
    }
    Ok(cleaned)
}

/// Deletes a saved profile from personal or board scope and clears any stored attestation file for
/// that profile name (including when deleting a board override, fail-closed) so re-creating it
/// never reuses stale trust.
pub fn delete_profile(
    home: &Path,
    project: Option<&Path>,
    scope: ProfileScope,
    name: &str,
) -> Result<()> {
    validate_name(name)?;
    ensure!(
        scope != ProfileScope::Template,
        "Built-in templates cannot be deleted."
    );
    match scope {
        ProfileScope::Personal => {
            let path = personal_profile_path(home, name)?;
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    bail!("No personal capability profile named {:?}.", name);
                }
                Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
            }
        }
        ProfileScope::Board => {
            let proj = project.context("Deleting a board override requires --project.")?;
            let mut board = load_board_profiles(proj)?;
            if board.overrides.remove(name).is_none() {
                bail!("No board override capability profile named {:?}.", name);
            }
            write_json_atomic(&board_profiles_path(proj), &board, false)?;
        }
        ProfileScope::Template => unreachable!(),
    }
    let att_path = attestation_file_path(home, name)?;
    match fs::remove_file(&att_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("removing attestation {}", att_path.display()));
        }
    }
    Ok(())
}

/// Lists all saved capability profiles (board overrides merged over personal profiles) together
/// with their canonical digest and current per-provider attestation status.
pub fn list_profiles(
    home: &Path,
    project: Option<&Path>,
    hash_fn: fn(&[u8]) -> String,
) -> Result<Vec<ProfileSummary>> {
    let mut personal: BTreeMap<String, CapabilityProfile> = BTreeMap::new();
    let dir = personal_dir(home);
    if dir.is_dir() {
        for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if file_name.starts_with('.') || !file_name.ends_with(".json") {
                continue;
            }
            let stem = &file_name[..file_name.len() - 5];
            validate_name(stem)
                .with_context(|| format!("invalid profile filename {}", path.display()))?;
            if let Some(p) = load_personal_profile(home, stem)? {
                personal.insert(p.name.clone(), p);
            }
        }
    }

    let board_overrides = match project {
        Some(proj) => load_board_profiles(proj)?.overrides,
        None => BTreeMap::new(),
    };

    let mut names: BTreeSet<String> = personal.keys().cloned().collect();
    for k in board_overrides.keys() {
        names.insert(k.clone());
    }

    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let (scope, profile, overrides_personal) = match board_overrides.get(&name) {
            Some(p) => (ProfileScope::Board, p, personal.contains_key(&name)),
            None => (ProfileScope::Personal, &personal[&name], false),
        };
        let digest = canonical_digest(profile, hash_fn)?;
        let att_file = load_attestation_file(home, &name)?;
        let mut verified_providers = Vec::new();
        let mut stale_providers = Vec::new();
        for provider in profile.providers.keys() {
            if let Some(att) = att_file.providers.get(provider) {
                if att.profile == profile.name
                    && att.provider == *provider
                    && att.digest == digest
                {
                    verified_providers.push(provider.clone());
                } else {
                    stale_providers.push(provider.clone());
                }
            }
        }
        out.push(ProfileSummary {
            name: profile.name.clone(),
            scope,
            strict: profile.strict,
            description: profile.description.clone(),
            digest,
            providers: profile.providers.keys().cloned().collect(),
            verified_providers,
            stale_providers,
            updated_at: profile.updated_at.clone(),
            overrides_personal,
        });
    }
    Ok(out)
}

// =================================================================================================
// Strict verification attestation & start gate
// =================================================================================================

/// Explicitly records a user verification attestation for `(profile, provider)` against the
/// profile's current canonical digest. Must only ever be invoked on an explicit user action.
pub fn record_attestation(
    home: &Path,
    profile: &CapabilityProfile,
    provider: &str,
    note: &str,
    cli_version: Option<&str>,
    hash_fn: fn(&[u8]) -> String,
) -> Result<Attestation> {
    validate_profile(profile)?;
    validate_provider(provider)?;
    ensure!(
        profile.providers.contains_key(provider),
        "Capability profile {:?} has no {:?} provider section to verify.",
        profile.name,
        provider
    );
    ensure!(
        !looks_like_secret(note),
        "Verification note must not contain secret values."
    );
    let digest = canonical_digest(profile, hash_fn)?;
    let att = Attestation {
        schema_version: SCHEMA_VERSION,
        profile: profile.name.clone(),
        provider: provider.to_owned(),
        digest,
        verified_at: utc_now_iso(),
        note: note.trim().to_owned(),
        cli_version: cli_version
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        platform: Some(std::env::consts::OS.to_owned()),
    };
    let mut store = load_attestation_file(home, &profile.name)?;
    store.providers.insert(provider.to_owned(), att.clone());
    write_json_atomic(&attestation_file_path(home, &profile.name)?, &store, true)?;
    Ok(att)
}

/// Checks whether a valid user-recorded verification attestation exists for `(profile, provider)`
/// matching the profile's current canonical digest.
pub fn verify_attestation(
    home: &Path,
    profile: &CapabilityProfile,
    provider: &str,
    hash_fn: fn(&[u8]) -> String,
) -> Result<Attestation> {
    validate_profile(profile)?;
    validate_provider(provider)?;
    let current_digest = canonical_digest(profile, hash_fn)?;
    let store = load_attestation_file(home, &profile.name)?;
    let Some(att) = store.providers.get(provider) else {
        bail!(
            "Strict capability profile {:?} is not verified for provider {:?}. \
             Inspect it and verify explicitly with: entomatica profiles verify {} --provider {}",
            profile.name,
            provider,
            profile.name,
            provider
        );
    };
    ensure!(
        att.schema_version == SCHEMA_VERSION,
        "Attestation for {:?} ({}) has unsupported schema_version {}. Re-verify explicitly.",
        profile.name,
        provider,
        att.schema_version
    );
    ensure!(
        att.profile == profile.name && att.provider == provider,
        "Attestation target mismatch for {:?} ({}): recorded for {:?} ({}). Re-verify explicitly.",
        profile.name,
        provider,
        att.profile,
        att.provider
    );
    ensure!(
        att.digest == current_digest,
        "Strict capability profile {:?} changed since verification for {:?} \
         (attested digest {}, current digest {}). Re-verify explicitly with: \
         entomatica profiles verify {} --provider {}",
        profile.name,
        provider,
        short_digest(&att.digest),
        short_digest(&current_digest),
        profile.name,
        provider
    );
    Ok(att.clone())
}

/// Pre-start capability gate. Non-strict profiles pass after validation; strict profiles MUST have
/// a configured variant for `provider` and a matching user-recorded attestation for the current
/// canonical digest.
pub fn check_start(
    home: &Path,
    profile: &CapabilityProfile,
    provider: &str,
    hash_fn: fn(&[u8]) -> String,
) -> Result<StartCheck> {
    validate_profile(profile)?;
    validate_provider(provider)?;
    let digest = canonical_digest(profile, hash_fn)?;
    if !profile.strict {
        return Ok(StartCheck::AllowedNonStrict { digest });
    }
    ensure!(
        profile.providers.contains_key(provider),
        "Strict capability profile {:?} has no {:?} provider variant; refusing start \
         (strict profiles never fall back to provider defaults).",
        profile.name,
        provider
    );
    let attestation = verify_attestation(home, profile, provider, hash_fn)?;
    Ok(StartCheck::VerifiedStrict {
        digest,
        attestation,
    })
}

// =================================================================================================
// Task application
// =================================================================================================

/// Pins a resolved capability profile snapshot onto task `task_id` in
/// `<project>/.entomatica/profiles.json`. When called under a parent task (or delegated session),
/// enforces `check_subset` so a child task can never obtain broader capabilities than its parent.
pub fn apply_to_task(
    home: &Path,
    project: &Path,
    task_id: u32,
    profile_name: &str,
    parent_task_id: Option<u32>,
    caller: Option<u32>,
    hash_fn: fn(&[u8]) -> String,
) -> Result<TaskProfileAssignment> {
    ensure!(task_id > 0, "Task id must be a positive integer.");
    if let Some(from) = caller {
        ensure!(
            from != task_id,
            "Refusing profile apply: session #{from} cannot change its own capability profile."
        );
    }
    let resolved = load_profile(home, Some(project), profile_name)?
        .with_context(|| format!("No capability profile or template named {:?}.", profile_name))?;
    let mut board = load_board_profiles(project)?;
    // Enforce subset checks against BOTH caller and parent_task_id whenever each is present;
    // never let parent_task_id shadow caller.
    if let Some(from) = caller {
        if let Some(caller_assigned) = board.task_profiles.get(&from) {
            verify_assignment_digest(from, caller_assigned, hash_fn)?;
            check_subset(&caller_assigned.snapshot, &resolved.profile).with_context(|| {
                format!(
                    "Task #{task_id} cannot use profile {:?} under caller task #{from} (profile {:?})",
                    resolved.profile.name, caller_assigned.profile
                )
            })?;
        }
    }
    if let Some(pid) = parent_task_id {
        if caller != Some(pid) {
            if let Some(parent_assigned) = board.task_profiles.get(&pid) {
                verify_assignment_digest(pid, parent_assigned, hash_fn)?;
                check_subset(&parent_assigned.snapshot, &resolved.profile).with_context(|| {
                    format!(
                        "Task #{task_id} cannot use profile {:?} under parent task #{pid} (profile {:?})",
                        resolved.profile.name, parent_assigned.profile
                    )
                })?;
            }
        }
    }
    if let Some(from) = caller {
        if let Some(pid) = parent_task_id {
            ensure!(
                pid == from,
                "Refusing profile apply: session #{from} is not the parent of task #{task_id} (parent #{pid})."
            );
        }
        ensure!(
            board.task_profiles.contains_key(&from),
            "Refusing profile apply: session #{from} has no assigned capability profile to delegate to task #{task_id}."
        );
    }
    let digest = canonical_digest(&resolved.profile, hash_fn)?;
    let assignment = TaskProfileAssignment {
        profile: resolved.profile.name.clone(),
        scope: resolved.scope,
        strict: resolved.profile.strict,
        digest,
        applied_at: utc_now_iso(),
        snapshot: resolved.profile,
    };
    board.task_profiles.insert(task_id, assignment.clone());
    write_json_atomic(&board_profiles_path(project), &board, false)?;
    Ok(assignment)
}

// =================================================================================================
// CLI entrypoint
// =================================================================================================

fn refuse_from_session(caller: Option<u32>, verb: &str) -> Result<()> {
    if let Some(task_id) = caller {
        bail!(
            "Refusing `profiles {verb}` from agent session (task #{task_id}): \
             only the user may modify, delete, or verify capability profiles."
        );
    }
    Ok(())
}

struct ParsedArgs {
    positionals: Vec<String>,
    values: BTreeMap<String, String>,
    flags: BTreeSet<String>,
}

fn parse_cli_args(args: &[String], value_opts: &[&str], bool_opts: &[&str]) -> Result<ParsedArgs> {
    let mut positionals = Vec::new();
    let mut values = BTreeMap::new();
    let mut flags = BTreeSet::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(flag) = arg.strip_prefix("--") {
            if let Some((k, v)) = flag.split_once('=') {
                ensure!(value_opts.contains(&k), "Unknown option --{k}.");
                values.insert(k.to_owned(), v.to_owned());
            } else if bool_opts.contains(&flag) {
                flags.insert(flag.to_owned());
            } else if value_opts.contains(&flag) {
                i += 1;
                let val = args
                    .get(i)
                    .with_context(|| format!("Option --{flag} requires a value."))?;
                values.insert(flag.to_owned(), val.clone());
            } else {
                bail!("Unknown option --{flag}.");
            }
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }
    Ok(ParsedArgs {
        positionals,
        values,
        flags,
    })
}

/// CLI entrypoint for `entomatica profiles <subcommand> ...`.
///
/// Supports: `list`, `show NAME`, `save (--file F | --data-file F | --data JSON | JSON)`, `delete NAME`,
/// `verify NAME [--provider P]`, `templates`, `apply ID NAME [--parent P]`, `check NAME --provider P`,
/// plus `--json`. Refuses `save`, `delete`, and `verify` whenever `caller.is_some()`.
pub fn cli(
    home: &Path,
    project: Option<&Path>,
    caller: Option<u32>,
    args: &[String],
    hash_fn: fn(&[u8]) -> String,
) -> Result<String> {
    let Some((verb, rest)) = args.split_first() else {
        bail!(
            "Usage: entomatica profiles <list|show|save|delete|verify|templates|apply|check> [OPTIONS]"
        );
    };
    match verb.as_str() {
        "list" => {
            let parsed = parse_cli_args(rest, &[], &["json"])?;
            ensure!(parsed.positionals.is_empty(), "Usage: profiles list [--json]");
            let items = list_profiles(home, project, hash_fn)?;
            if parsed.flags.contains("json") {
                return Ok(serde_json::to_string_pretty(&items)?);
            }
            if items.is_empty() {
                return Ok("No saved capability profiles. Run `entomatica profiles templates` to inspect built-in presets.".to_owned());
            }
            let mut lines = Vec::with_capacity(items.len());
            for item in items {
                let mode = if item.strict { "strict" } else { "standard" };
                let verified = if !item.strict {
                    String::new()
                } else if item.verified_providers.is_empty() {
                    " [unverified]".to_owned()
                } else {
                    format!(" [verified: {}]", item.verified_providers.join(","))
                };
                lines.push(format!(
                    "{} ({}, {}, {}){}",
                    item.name,
                    item.scope.as_str(),
                    mode,
                    short_digest(&item.digest),
                    verified
                ));
            }
            Ok(lines.join("\n"))
        }
        "templates" => {
            let parsed = parse_cli_args(rest, &[], &["json"])?;
            ensure!(parsed.positionals.is_empty(), "Usage: profiles templates [--json]");
            let templates = builtin_templates();
            if parsed.flags.contains("json") {
                let mut rows = Vec::with_capacity(templates.len());
                for tpl in &templates {
                    let digest = canonical_digest(tpl, hash_fn)?;
                    rows.push(json!({
                        "name": tpl.name,
                        "scope": "template",
                        "strict": tpl.strict,
                        "description": tpl.description,
                        "digest": digest,
                        "profile": tpl,
                    }));
                }
                return Ok(serde_json::to_string_pretty(&rows)?);
            }
            let lines: Vec<String> = templates
                .iter()
                .map(|t| {
                    let mode = if t.strict { "strict" } else { "standard" };
                    format!("{} ({mode}): {}", t.name, t.description)
                })
                .collect();
            Ok(lines.join("\n"))
        }
        "show" => {
            let parsed = parse_cli_args(rest, &[], &["json"])?;
            ensure!(parsed.positionals.len() == 1, "Usage: profiles show NAME [--json]");
            let name = &parsed.positionals[0];
            let resolved = load_profile(home, project, name)?
                .with_context(|| format!("No capability profile or template named {:?}.", name))?;
            let digest = canonical_digest(&resolved.profile, hash_fn)?;
            let att_file = load_attestation_file(home, &resolved.profile.name)?;
            let mut attestations = serde_json::Map::new();
            for provider in resolved.profile.providers.keys() {
                if let Some(att) = att_file.providers.get(provider) {
                    let matches = att.profile == resolved.profile.name
                        && att.provider == *provider
                        && att.digest == digest;
                    attestations.insert(
                        provider.clone(),
                        json!({
                            "verified": matches,
                            "stale": !matches,
                            "digest": att.digest,
                            "verified_at": att.verified_at,
                            "note": att.note,
                        }),
                    );
                }
            }
            if parsed.flags.contains("json") {
                return Ok(serde_json::to_string_pretty(&json!({
                    "scope": resolved.scope,
                    "digest": digest,
                    "profile": resolved.profile,
                    "attestations": Value::Object(attestations),
                }))?);
            }
            let mode = if resolved.profile.strict { "strict" } else { "standard" };
            let mut out = format!(
                "{} ({}, {}, digest {})",
                resolved.profile.name,
                resolved.scope.as_str(),
                mode,
                short_digest(&digest)
            );
            if !resolved.profile.description.is_empty() {
                out.push_str(&format!("\n{}", resolved.profile.description));
            }
            if !resolved.profile.notes.is_empty() {
                out.push_str(&format!("\nNotes: {}", resolved.profile.notes));
            }
            for (provider, caps) in &resolved.profile.providers {
                let verified_tag = match attestations.get(provider).and_then(|v| v["verified"].as_bool()) {
                    Some(true) => " [verified]",
                    Some(false) => " [stale]",
                    None if resolved.profile.strict => " [unverified]",
                    None => "",
                };
                out.push_str(&format!(
                    "\n  {provider}{verified_tag}: mcp(+{}/-{}) skills(+{}/-{}) plugins(+{}/-{})",
                    caps.mcp_allow.len(),
                    caps.mcp_deny.len(),
                    caps.skills_allow.len(),
                    caps.skills_deny.len(),
                    caps.plugins_allow.len(),
                    caps.plugins_deny.len()
                ));
            }
            Ok(out)
        }
        "save" => {
            refuse_from_session(caller, "save")?;
            let parsed = parse_cli_args(rest, &["file", "data", "data-file", "scope"], &["json"])?;
            let scope = match parsed.values.get("scope") {
                Some(raw) => ProfileScope::parse_writable(raw)?,
                None => ProfileScope::Personal,
            };
            let source_count = usize::from(parsed.values.contains_key("file"))
                + usize::from(parsed.values.contains_key("data-file"))
                + usize::from(parsed.values.contains_key("data"))
                + usize::from(!parsed.positionals.is_empty());
            ensure!(
                source_count <= 1,
                "Pass only one of --file, --data-file, --data, or inline JSON."
            );
            let raw_json = if let Some(file) = parsed.values.get("file") {
                fs::read_to_string(file).with_context(|| format!("reading profile file {file}"))?
            } else if let Some(file) = parsed.values.get("data-file") {
                fs::read_to_string(file).with_context(|| format!("reading profile file {file}"))?
            } else if let Some(data) = parsed.values.get("data") {
                data.clone()
            } else if parsed.positionals.len() == 1 {
                parsed.positionals[0].clone()
            } else {
                bail!("Usage: profiles save (--file FILE | --data-file FILE | --data JSON | JSON) [--scope personal|board] [--json]");
            };
            let profile: CapabilityProfile =
                serde_json::from_str(&raw_json).context("parsing capability profile JSON")?;
            let saved = save_profile(home, project, scope, &profile)?;
            let digest = canonical_digest(&saved, hash_fn)?;
            if parsed.flags.contains("json") {
                return Ok(serde_json::to_string_pretty(&json!({
                    "saved": true,
                    "scope": scope,
                    "digest": digest,
                    "profile": saved,
                }))?);
            }
            let strict_note = if saved.strict {
                " Strict profile requires explicit verification before start."
            } else {
                ""
            };
            Ok(format!(
                "Saved {} profile {:?} (digest {}).{strict_note}",
                scope.as_str(),
                saved.name,
                short_digest(&digest)
            ))
        }
        "delete" => {
            refuse_from_session(caller, "delete")?;
            let parsed = parse_cli_args(rest, &["scope"], &["json"])?;
            ensure!(
                parsed.positionals.len() == 1,
                "Usage: profiles delete NAME [--scope personal|board] [--json]"
            );
            let name = &parsed.positionals[0];
            let scope = match parsed.values.get("scope") {
                Some(raw) => ProfileScope::parse_writable(raw)?,
                None => ProfileScope::Personal,
            };
            delete_profile(home, project, scope, name)?;
            if parsed.flags.contains("json") {
                return Ok(serde_json::to_string_pretty(&json!({
                    "deleted": true,
                    "scope": scope,
                    "name": name,
                }))?);
            }
            Ok(format!("Deleted {} profile {:?}.", scope.as_str(), name))
        }
        "verify" => {
            refuse_from_session(caller, "verify")?;
            let parsed =
                parse_cli_args(rest, &["provider", "note", "cli-version"], &["json"])?;
            ensure!(
                parsed.positionals.len() == 1,
                "Usage: profiles verify NAME [--provider P] [--note TEXT] [--cli-version V] [--json]"
            );
            let name = &parsed.positionals[0];
            let resolved = load_profile(home, project, name)?
                .with_context(|| format!("No capability profile or template named {:?}.", name))?;
            let note = parsed.values.get("note").map(String::as_str).unwrap_or("");
            let cli_version = parsed.values.get("cli-version").map(String::as_str);
            let target_providers: Vec<String> = match parsed.values.get("provider") {
                Some(p) => vec![p.clone()],
                None => {
                    ensure!(
                        !resolved.profile.providers.is_empty(),
                        "Profile {:?} has no providers configured to verify.",
                        resolved.profile.name
                    );
                    resolved.profile.providers.keys().cloned().collect()
                }
            };
            let mut recorded = Vec::with_capacity(target_providers.len());
            for provider in &target_providers {
                recorded.push(record_attestation(
                    home,
                    &resolved.profile,
                    provider,
                    note,
                    cli_version,
                    hash_fn,
                )?);
            }
            if parsed.flags.contains("json") {
                return Ok(serde_json::to_string_pretty(&json!({
                    "verified": true,
                    "profile": resolved.profile.name,
                    "attestations": recorded,
                }))?);
            }
            let digest = recorded.first().map(|a| short_digest(&a.digest)).unwrap_or("");
            Ok(format!(
                "Verified {:?} for {} (digest {digest}).",
                resolved.profile.name,
                target_providers.join(", ")
            ))
        }
        "apply" => {
            let parsed = parse_cli_args(rest, &["parent"], &["json"])?;
            ensure!(
                parsed.positionals.len() == 2,
                "Usage: profiles apply TASK_ID PROFILE_NAME [--parent PARENT_ID] [--json]"
            );
            let proj = project.context("Applying a capability profile to a task requires --project.")?;
            let task_id: u32 = parsed.positionals[0]
                .parse()
                .with_context(|| format!("Invalid task id {:?}.", parsed.positionals[0]))?;
            let profile_name = &parsed.positionals[1];
            let parent_id = match parsed.values.get("parent") {
                Some(raw) => Some(
                    raw.parse::<u32>()
                        .with_context(|| format!("Invalid parent task id {:?}.", raw))?,
                ),
                None => None,
            };
            let assigned =
                apply_to_task(home, proj, task_id, profile_name, parent_id, caller, hash_fn)?;
            if parsed.flags.contains("json") {
                return Ok(serde_json::to_string_pretty(&json!({
                    "applied": true,
                    "task_id": task_id,
                    "assignment": assigned,
                }))?);
            }
            Ok(format!(
                "Applied {} profile {:?} to task #{task_id} (digest {}).",
                assigned.scope.as_str(),
                assigned.profile,
                short_digest(&assigned.digest)
            ))
        }
        "check" => {
            let parsed = parse_cli_args(rest, &["provider"], &["json"])?;
            ensure!(
                parsed.positionals.len() == 1,
                "Usage: profiles check NAME --provider P [--json]"
            );
            let name = &parsed.positionals[0];
            let provider = parsed
                .values
                .get("provider")
                .context("profiles check requires --provider claude|codex|grok|antigravity.")?;
            let resolved = load_profile(home, project, name)?
                .with_context(|| format!("No capability profile or template named {:?}.", name))?;
            let result = check_start(home, &resolved.profile, provider, hash_fn)?;
            if parsed.flags.contains("json") {
                return Ok(serde_json::to_string_pretty(&result)?);
            }
            match result {
                StartCheck::AllowedNonStrict { digest } => Ok(format!(
                    "Profile {:?} ({provider}) allowed (non-strict, digest {}).",
                    resolved.profile.name,
                    short_digest(&digest)
                )),
                StartCheck::VerifiedStrict { digest, .. } => Ok(format!(
                    "Profile {:?} ({provider}) verified for strict start (digest {}).",
                    resolved.profile.name,
                    short_digest(&digest)
                )),
            }
        }
        other => bail!(
            "Unknown profiles verb {other:?}. Use list, show, save, delete, verify, templates, apply, or check."
        ),
    }
}

// =================================================================================================
// Small formatting helpers
// =================================================================================================

fn short_digest(digest: &str) -> &str {
    if digest.len() >= 12 {
        &digest[..12]
    } else {
        digest
    }
}
