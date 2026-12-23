//! Canonical enums, validated newtypes, exact numeric types, and compile-time assertions.

use core::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::CoreError;

/// Active routing policy identifier.
pub const POLICY: &str = "shadow-3";
/// Minimum independent grouped starts required before recommending a setting.
pub const MIN_STARTS: u64 = 5;
/// Minimum Laplace pass estimate in basis points (`7_000` = `0.70`).
pub const MIN_PASS_BPS: u32 = 7_000;
/// Maximum age in seconds for recent evidence (30 days).
pub const MAX_AGE_SECS: i64 = 30 * 86_400;
/// Maximum allowed character length for concise review evidence.
pub const MAX_EVIDENCE_CHARS: usize = 400;
/// Maximum allowed character length for a queued research question.
pub const MAX_QUESTION_CHARS: usize = 600;
/// Maximum magnitude allowed for local numeric check inputs.
pub const MAX_LOCAL_MAGNITUDE: i64 = 1_000_000;

/// Canonical task families (12 total).
pub const FAMILIES: [Family; 12] = [
    Family::Mesh,
    Family::Texture,
    Family::Motion,
    Family::Validation,
    Family::Browser,
    Family::Reporting,
    Family::Build,
    Family::Launcher,
    Family::Import,
    Family::Research,
    Family::Design,
    Family::General,
];

/// Canonical task operations (7 total).
pub const OPERATIONS: [Operation; 7] = [
    Operation::Validate,
    Operation::Transform,
    Operation::Generate,
    Operation::Test,
    Operation::Diagnose,
    Operation::Synthesize,
    Operation::Critique,
];

/// Canonical effort tiers (7 total).
pub const EFFORTS: [Effort; 7] = [
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::Xhigh,
    Effort::Max,
    Effort::Ultra,
    Effort::Persistent,
];

/// Canonical worker role values (4 total).
pub const ROLES: [Role; 4] = [
    Role::Coordinator,
    Role::Delegated,
    Role::Standalone,
    Role::Unknown,
];

/// Canonical source multiplicity values (3 total).
pub const SOURCES: [Sources; 3] = [Sources::Single, Sources::Join, Sources::Unknown];

/// Canonical review verdict values (4 total).
pub const VERDICTS: [Verdict; 4] = [
    Verdict::Pass,
    Verdict::Fail,
    Verdict::Insufficient,
    Verdict::Environment,
];

const _: () = assert!(FAMILIES.len() == 12);
const _: () = assert!(OPERATIONS.len() == 7);
const _: () = assert!(EFFORTS.len() == 7);
const _: () = assert!(ROLES.len() == 4);
const _: () = assert!(SOURCES.len() == 3);
const _: () = assert!(VERDICTS.len() == 4);
const _: () = assert!(MIN_STARTS == 5);
const _: () = assert!(MIN_PASS_BPS == 7_000);
const _: () = assert!(MAX_AGE_SECS == 30 * 86_400);
const _: () = assert!(MAX_EVIDENCE_CHARS == 400);
const _: () = assert!(MAX_QUESTION_CHARS == 600);
const _: () = assert!(MAX_LOCAL_MAGNITUDE == 1_000_000);

/// Task family classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    /// 3D meshes, topology, geometry, CAD, and game scenes.
    Mesh,
    /// Textures, PBR maps, shaders, and UV assets.
    Texture,
    /// Animation, motion, physics, clocks, video, and storyboards.
    Motion,
    /// Validation, auditing, parsing, schemas, and reviews.
    Validation,
    /// Browser, webview, UI, layout, and frontend interactions.
    Browser,
    /// Reporting, analytics, statistics, and dashboards.
    Reporting,
    /// Software engineering, refactoring, builds, CI, and tooling.
    Build,
    /// Launcher or startup orchestration tasks.
    Launcher,
    /// Data import, migration, sync, and hosting transfer tasks.
    Import,
    /// Research, investigation, synthesis of external sources, and pricing.
    Research,
    /// Design, creative direction, drafting, and critique.
    Design,
    /// Catch-all family when no specific rule matches.
    General,
}

impl Family {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mesh => "mesh",
            Self::Texture => "texture",
            Self::Motion => "motion",
            Self::Validation => "validation",
            Self::Browser => "browser",
            Self::Reporting => "reporting",
            Self::Build => "build",
            Self::Launcher => "launcher",
            Self::Import => "import",
            Self::Research => "research",
            Self::Design => "design",
            Self::General => "general",
        }
    }

    /// Parses a canonical lowercase family name.
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "mesh" => Some(Self::Mesh),
            "texture" => Some(Self::Texture),
            "motion" => Some(Self::Motion),
            "validation" => Some(Self::Validation),
            "browser" => Some(Self::Browser),
            "reporting" => Some(Self::Reporting),
            "build" => Some(Self::Build),
            "launcher" => Some(Self::Launcher),
            "import" => Some(Self::Import),
            "research" => Some(Self::Research),
            "design" => Some(Self::Design),
            "general" => Some(Self::General),
            _ => None,
        }
    }
}

/// Canonical operation kind performed on a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Operation {
    /// Validate against a schema, reference, or audit checklist.
    Validate,
    /// Transform, refactor, migrate, or edit an existing artifact.
    Transform,
    /// Generate a new artifact from scratch.
    Generate,
    /// Write or run tests.
    Test,
    /// Diagnose or debug a failure or root cause.
    Diagnose,
    /// Synthesize information from one or more sources.
    Synthesize,
    /// Critique or review quality and defects.
    Critique,
}

impl Operation {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Validate => "validate",
            Self::Transform => "transform",
            Self::Generate => "generate",
            Self::Test => "test",
            Self::Diagnose => "diagnose",
            Self::Synthesize => "synthesize",
            Self::Critique => "critique",
        }
    }

    /// Parses a canonical lowercase operation name.
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "validate" => Some(Self::Validate),
            "transform" => Some(Self::Transform),
            "generate" => Some(Self::Generate),
            "test" => Some(Self::Test),
            "diagnose" => Some(Self::Diagnose),
            "synthesize" => Some(Self::Synthesize),
            "critique" => Some(Self::Critique),
            _ => None,
        }
    }
}

/// Canonical effort tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    /// Low reasoning effort.
    Low,
    /// Medium reasoning effort.
    Medium,
    /// High reasoning effort.
    High,
    /// Extra-high reasoning effort.
    Xhigh,
    /// Maximum reasoning effort.
    Max,
    /// Ultra reasoning effort.
    Ultra,
    /// Persistent multi-step effort tier.
    Persistent,
}

impl Effort {
    /// Returns the canonical lowercase effort string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
            Self::Persistent => "persistent",
        }
    }

    /// Parses a canonical lowercase effort string.
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            "ultra" => Some(Self::Ultra),
            "persistent" => Some(Self::Persistent),
            _ => None,
        }
    }
}

/// Optional effort value representing either a known [`Effort`] or `"unknown"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EffortOpt {
    /// A recognized effort level.
    Known(Effort),
    /// Unknown or unrecorded effort level.
    Unknown,
}

impl EffortOpt {
    /// Returns the canonical string form (`"unknown"` when unset).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Known(e) => e.as_str(),
            Self::Unknown => "unknown",
        }
    }

    /// Parses an effort string, mapping `"unknown"` or empty text to [`EffortOpt::Unknown`].
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "" | "unknown" => Some(Self::Unknown),
            other => Effort::parse_str(other).map(Self::Known),
        }
    }
}

/// Worker execution role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Coordinates subagents, workers, or a swarm.
    Coordinator,
    /// Executed as a delegated child task.
    Delegated,
    /// Executed independently without children or parent delegation.
    Standalone,
    /// Role not recorded.
    Unknown,
}

impl Role {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Delegated => "delegated",
            Self::Standalone => "standalone",
            Self::Unknown => "unknown",
        }
    }

    /// Parses a canonical lowercase role label.
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "coordinator" => Some(Self::Coordinator),
            "delegated" => Some(Self::Delegated),
            "standalone" => Some(Self::Standalone),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Source multiplicity for a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sources {
    /// Operates on a single self-contained source.
    Single,
    /// Reconciles or joins two or more sources or files.
    Join,
    /// Source multiplicity not recorded.
    Unknown,
}

impl Sources {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Join => "join",
            Self::Unknown => "unknown",
        }
    }

    /// Parses a canonical lowercase sources label.
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "single" => Some(Self::Single),
            "join" => Some(Self::Join),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Risk level for routing decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    /// Reversible, low-risk task eligible for automated routing advice.
    Low,
    /// Consequential or irreversible task requiring manual decision.
    High,
    /// Risk not recorded.
    Unknown,
}

impl Risk {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::High => "high",
            Self::Unknown => "unknown",
        }
    }

    /// Parses a canonical lowercase risk label.
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "low" => Some(Self::Low),
            "high" => Some(Self::High),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Independent review verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// Answer met acceptance criteria.
    Pass,
    /// Answer missed acceptance criteria.
    Fail,
    /// Answer was incomplete or lacked required evidence.
    Insufficient,
    /// Failure caused by environment/tooling/interruption rather than model answer.
    Environment,
}

impl Verdict {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Insufficient => "insufficient",
            Self::Environment => "environment",
        }
    }

    /// Parses a canonical lowercase verdict string.
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "pass" => Some(Self::Pass),
            "fail" => Some(Self::Fail),
            "insufficient" => Some(Self::Insufficient),
            "environment" => Some(Self::Environment),
            _ => None,
        }
    }

    /// True if this verdict scores the model's answer (excludes `environment`).
    pub const fn is_scored(self) -> bool {
        !matches!(self, Self::Environment)
    }
}

/// Terminal disposition of a board card/task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resolution {
    /// Card completed through Finish.
    Finished,
    /// Card merged via Merge.
    Merged,
    /// Card marked Done directly.
    Done,
    /// Card cancelled without completing.
    Cancelled,
    /// Card worktree discarded.
    Discarded,
}

impl Resolution {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Merged => "merged",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Discarded => "discarded",
        }
    }
}

/// Evidence cohort label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cohort {
    /// Live session logged via hub or card outcome.
    Live,
    /// Compact research queue invocation.
    Research,
    /// Legacy production trial import.
    Production,
    /// Legacy matched game comparison.
    Matched,
    /// Legacy eligible low-fit cohort.
    Eligible,
    /// Legacy historical Luna comparison.
    Historical,
}

impl Cohort {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Research => "research",
            Self::Production => "production",
            Self::Matched => "matched",
            Self::Eligible => "eligible",
            Self::Historical => "historical",
        }
    }

    /// Parses a canonical cohort label.
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "live" => Some(Self::Live),
            "research" => Some(Self::Research),
            "production" => Some(Self::Production),
            "matched" => Some(Self::Matched),
            "eligible" => Some(Self::Eligible),
            "historical" => Some(Self::Historical),
            _ => None,
        }
    }
}

/// Attempt stage within a task history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// First non-environment attempt.
    Start,
    /// Follow-up attempt after a prior scored verdict.
    Retry,
    /// Side-by-side comparison cohort entry.
    Comparison,
    /// Environment/interruption attempt excluded from scoring.
    Environment,
}

impl Stage {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Retry => "retry",
            Self::Comparison => "comparison",
            Self::Environment => "environment",
        }
    }
}

/// Lifecycle state of an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptState {
    /// Attempt opened and awaiting submission.
    Working,
    /// Answer submitted and awaiting review.
    Pending,
    /// Independent review recorded.
    Reviewed,
}

impl AttemptState {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Pending => "pending",
            Self::Reviewed => "reviewed",
        }
    }
}

/// Supported agent providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Anthropic Claude Code.
    Claude,
    /// OpenAI Codex.
    Codex,
    /// xAI Grok CLI / panel.
    Grok,
    /// Google Antigravity (`agy`).
    Antigravity,
    /// Provider not specified.
    Unknown,
}

impl Provider {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::Antigravity => "antigravity",
            Self::Unknown => "unknown",
        }
    }
}

/// Supported card outcome receipt producers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutcomeSource {
    /// Entomatical VS Code extension.
    Entomatical,
    /// Entomatica Rust CLI/TUI/extension.
    Entomatica,
}

impl OutcomeSource {
    /// Returns the canonical lowercase string label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entomatical => "entomatical",
            Self::Entomatica => "entomatica",
        }
    }

    /// Returns the title-case display name used in method labels.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Entomatical => "Entomatical",
            Self::Entomatica => "Entomatica",
        }
    }
}

/// Monotonic SQLite event sequence receipt identifier (`>= 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EventSeq(i64);

impl EventSeq {
    /// Constructs a validated positive sequence ID.
    pub fn new(value: i64) -> Result<Self, CoreError> {
        if value >= 1 {
            Ok(Self(value))
        } else {
            Err(CoreError::invalid_field(
                "seq",
                "expected positive sequence >= 1",
            ))
        }
    }

    /// Returns the raw sequence integer.
    pub const fn get(self) -> i64 {
        self.0
    }
}

/// Non-negative token count with checked integer arithmetic.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Tokens(u64);

impl Tokens {
    /// Wraps a raw token count.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the raw integer count.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Checked addition returning [`CoreError::Overflow`] on overflow.
    pub fn checked_add(self, rhs: Self) -> Result<Self, CoreError> {
        self.0
            .checked_add(rhs.0)
            .map(Self)
            .ok_or(CoreError::Overflow("Tokens::checked_add"))
    }
}

/// Validated token measurement guaranteeing `fresh <= total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Total tokens (input + cached + output).
    pub total: Tokens,
    /// Uncached fresh tokens (subset of `total`), when measured.
    pub fresh: Option<Tokens>,
}

impl TokenUsage {
    /// Constructs a validated [`TokenUsage`], rejecting `fresh > total`.
    pub fn new(total: Tokens, fresh: Option<Tokens>) -> Result<Self, CoreError> {
        if let Some(f) = fresh
            && f.get() > total.get()
        {
            return Err(CoreError::InvalidTokenUsage(format!(
                "fresh tokens ({}) exceed total tokens ({})",
                f.get(),
                total.get()
            )));
        }
        Ok(Self { total, fresh })
    }
}

/// Duration stored in integer milliseconds (zero floating-point math).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct MilliSeconds(u64);

impl MilliSeconds {
    /// Wraps an integer millisecond value.
    pub const fn new(ms: u64) -> Self {
        Self(ms)
    }

    /// Returns the raw millisecond count.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Converts whole seconds into milliseconds with checked multiplication.
    pub fn from_secs(secs: u64) -> Result<Self, CoreError> {
        secs.checked_mul(1_000)
            .map(Self)
            .ok_or(CoreError::Overflow("MilliSeconds::from_secs"))
    }

    /// Parses a non-negative decimal seconds string (e.g., `"42.5"`) without float arithmetic.
    pub fn from_seconds_str(raw: &str) -> Result<Self, CoreError> {
        let s = raw.trim();
        if s.is_empty() || s.starts_with('-') {
            return Err(CoreError::invalid_field("seconds", "must be non-negative"));
        }
        let s = s.strip_prefix('+').unwrap_or(s);
        let (int_part, frac_part) = match s.split_once('.') {
            Some((a, b)) => (a, b),
            None => (s, ""),
        };
        if int_part.is_empty() && frac_part.is_empty() {
            return Err(CoreError::invalid_field("seconds", "empty number"));
        }
        if !int_part.bytes().all(|b| b.is_ascii_digit())
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(CoreError::invalid_field("seconds", "non-digit characters"));
        }
        let whole: u64 = if int_part.is_empty() {
            0
        } else {
            int_part
                .parse()
                .map_err(|_| CoreError::Overflow("MilliSeconds::from_seconds_str"))?
        };
        let mut frac_ms: u64 = 0;
        let mut scale: u64 = 100;
        for b in frac_part.bytes().take(3) {
            frac_ms = frac_ms.saturating_add(u64::from(b - b'0') * scale);
            scale /= 10;
        }
        if let Some(&next_digit) = frac_part.as_bytes().get(3)
            && next_digit >= b'5'
        {
            frac_ms = frac_ms.saturating_add(1);
        }
        whole
            .checked_mul(1_000)
            .and_then(|v| v.checked_add(frac_ms))
            .map(Self)
            .ok_or(CoreError::Overflow("MilliSeconds::from_seconds_str"))
    }

    /// Formats milliseconds as a canonical decimal seconds string (e.g., `42500` -> `"42.5"`, `30000` -> `"30"`).
    pub fn to_seconds_decimal_string(self) -> String {
        let whole = self.0 / 1_000;
        let rem = self.0 % 1_000;
        if rem == 0 {
            return whole.to_string();
        }
        let mut frac = format!("{rem:03}");
        while frac.ends_with('0') {
            frac.pop();
        }
        format!("{whole}.{frac}")
    }
}

/// Quota percentage delta in basis points (hundredths of a percent; `1.2%` = `120`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct QuotaBps(i32);

impl QuotaBps {
    /// Wraps an integer basis-points quota delta.
    pub const fn new(bps: i32) -> Self {
        Self(bps)
    }

    /// Returns the raw basis-points value.
    pub const fn get(self) -> i32 {
        self.0
    }
}

/// Complexity or difficulty score strictly bounded to `1..=5`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Score(u8);

impl Score {
    /// Constructs a validated score in `1..=5`.
    pub fn new(value: u8) -> Result<Self, CoreError> {
        if (1..=5).contains(&value) {
            Ok(Self(value))
        } else {
            Err(CoreError::InvalidScore(value))
        }
    }

    /// Clamps any byte into the valid range `1..=5` without panicking.
    pub const fn clamped(value: u8) -> Self {
        if value < 1 {
            Self(1)
        } else if value > 5 {
            Self(5)
        } else {
            Self(value)
        }
    }

    /// Returns the raw integer score (`1..=5`).
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// Lowercase hex-encoded SHA-256 digest (32 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sha256Hex([u8; 32]);

impl Sha256Hex {
    /// Wraps raw digest bytes.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Computes SHA-256 over arbitrary input bytes.
    pub fn hash_bytes(bytes: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let out = hasher.finalize();
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&out);
        Self(arr)
    }

    /// Parses a strictly 64-character lowercase hexadecimal string.
    pub fn parse_hex(raw: &str) -> Result<Self, CoreError> {
        let bytes = raw.as_bytes();
        if bytes.len() != 64 {
            return Err(CoreError::invalid_field(
                "sha256",
                "expected 64 lowercase hex chars",
            ));
        }
        let mut out = [0u8; 32];
        let mut i = 0;
        while i < 32 {
            let hi = decode_lower_hex(bytes[i * 2])?;
            let lo = decode_lower_hex(bytes[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
            i += 1;
        }
        Ok(Self(out))
    }

    /// Returns the raw 32-byte digest.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encodes as a 64-character lowercase hex string.
    pub fn to_hex(&self) -> String {
        encode_lower_hex(&self.0)
    }
}

impl fmt::Display for Sha256Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// 16-hex-character SHA-256 prefix identifying a resolved project path (8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectHash([u8; 8]);

impl ProjectHash {
    /// Parses a strictly 16-character lowercase hexadecimal string.
    pub fn parse_hex(raw: &str) -> Result<Self, CoreError> {
        let bytes = raw.as_bytes();
        if bytes.len() != 16 {
            return Err(CoreError::invalid_field(
                "project_hash",
                "expected 16 lowercase hex chars",
            ));
        }
        let mut out = [0u8; 8];
        let mut i = 0;
        while i < 8 {
            let hi = decode_lower_hex(bytes[i * 2])?;
            let lo = decode_lower_hex(bytes[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
            i += 1;
        }
        Ok(Self(out))
    }

    /// Computes the project hash prefix from a resolved repository path string.
    pub fn from_str_hash(resolved_path: &str) -> Self {
        let full = Sha256Hex::hash_bytes(resolved_path.as_bytes());
        let mut out = [0u8; 8];
        out.copy_from_slice(&full.as_bytes()[..8]);
        Self(out)
    }

    /// Encodes as a 16-character lowercase hex string.
    pub fn to_hex(&self) -> String {
        encode_lower_hex(&self.0)
    }
}

impl fmt::Display for ProjectHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Ratio strictly bounded to `0..=10_000` basis points (`0.00%..=100.00%`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BasisPoints(u32);

impl BasisPoints {
    /// Constructs validated basis points in `0..=10_000`.
    pub fn new(bps: u32) -> Result<Self, CoreError> {
        if bps <= 10_000 {
            Ok(Self(bps))
        } else {
            Err(CoreError::invalid_field("basis_points", "must be <= 10000"))
        }
    }

    /// Returns the raw integer basis points.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Fixed-point non-negative decimal with exactly 3 fractional digits (thousandths).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FixedDecimal3(u32);

impl FixedDecimal3 {
    /// Constructs from scaled thousandths (e.g., `778` -> `0.778`).
    pub const fn from_thousandths(val: u32) -> Self {
        Self(val)
    }

    /// Returns the scaled integer thousandths value.
    pub const fn thousandths(self) -> u32 {
        self.0
    }

    /// Formats as a decimal string with 3 fractional digits (e.g., `"0.778"`).
    pub fn to_decimal_string(self) -> String {
        format!("{}.{:03}", self.0 / 1_000, self.0 % 1_000)
    }
}

impl fmt::Display for FixedDecimal3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:03}", self.0 / 1_000, self.0 % 1_000)
    }
}

/// Reduced signed rational number (`den > 0`) for exact zero-float calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rational128 {
    num: i128,
    den: i128,
}

impl Rational128 {
    /// Zero rational (`0 / 1`).
    pub const ZERO: Self = Self { num: 0, den: 1 };

    /// Constructs a reduced rational number, rejecting zero denominator.
    pub fn new(num: i128, den: i128) -> Result<Self, CoreError> {
        if den == 0 {
            return Err(CoreError::Overflow("Rational128 zero denominator"));
        }
        let (n, d) = if den < 0 {
            (
                num.checked_neg()
                    .ok_or(CoreError::Overflow("Rational128 neg"))?,
                den.checked_neg()
                    .ok_or(CoreError::Overflow("Rational128 neg"))?,
            )
        } else {
            (num, den)
        };
        let g = gcd_u128(n.unsigned_abs(), d.unsigned_abs());
        let g_i128 = i128::try_from(g).map_err(|_| CoreError::Overflow("Rational128 gcd"))?;
        Ok(Self {
            num: n / g_i128,
            den: d / g_i128,
        })
    }

    /// Constructs an integer rational `n / 1`.
    pub const fn from_int(n: i128) -> Self {
        Self { num: n, den: 1 }
    }

    /// Numerator of the reduced fraction.
    pub const fn num(self) -> i128 {
        self.num
    }

    /// Positive denominator of the reduced fraction.
    pub const fn den(self) -> i128 {
        self.den
    }

    /// Parses a finite decimal string (e.g., `"-3.25"`, `"42"`, `"1e-2"`) without floats.
    pub fn parse_decimal_str(raw: &str) -> Result<Self, CoreError> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(CoreError::invalid_field("decimal", "empty string"));
        }
        let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = s.strip_prefix('+') {
            (false, r)
        } else {
            (false, s)
        };
        let (mantissa, exp10): (&str, i32) = match rest.find(['e', 'E']) {
            Some(pos) => {
                let exp: i32 = rest[pos + 1..]
                    .parse()
                    .map_err(|_| CoreError::invalid_field("decimal", "invalid exponent"))?;
                (&rest[..pos], exp)
            }
            None => (rest, 0),
        };
        let (int_part, frac_part) = match mantissa.split_once('.') {
            Some((a, b)) => (a, b),
            None => (mantissa, ""),
        };
        if (int_part.is_empty() && frac_part.is_empty())
            || !int_part.bytes().all(|b| b.is_ascii_digit())
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(CoreError::invalid_field("decimal", "invalid digits"));
        }
        let mut digits = String::with_capacity(int_part.len() + frac_part.len());
        digits.push_str(int_part);
        digits.push_str(frac_part);
        let frac_len = i32::try_from(frac_part.len())
            .map_err(|_| CoreError::Overflow("Rational128 frac_len"))?;
        let net_exp = exp10
            .checked_sub(frac_len)
            .ok_or(CoreError::Overflow("Rational128 exponent"))?;
        if net_exp.unsigned_abs() > 30 {
            return Err(CoreError::Overflow("Rational128 exponent out of range"));
        }
        let mut num: i128 = digits
            .parse()
            .map_err(|_| CoreError::Overflow("Rational128 mantissa"))?;
        if neg {
            num = num
                .checked_neg()
                .ok_or(CoreError::Overflow("Rational128 neg"))?;
        }
        if net_exp >= 0 {
            let mul = pow10_i128(net_exp.unsigned_abs())?;
            Self::new(
                num.checked_mul(mul)
                    .ok_or(CoreError::Overflow("Rational128 mul"))?,
                1,
            )
        } else {
            let den = pow10_i128(net_exp.unsigned_abs())?;
            Self::new(num, den)
        }
    }

    /// Checked addition.
    pub fn checked_add(self, rhs: Self) -> Result<Self, CoreError> {
        let a = self
            .num
            .checked_mul(rhs.den)
            .ok_or(CoreError::Overflow("Rational128::checked_add"))?;
        let b = rhs
            .num
            .checked_mul(self.den)
            .ok_or(CoreError::Overflow("Rational128::checked_add"))?;
        let num = a
            .checked_add(b)
            .ok_or(CoreError::Overflow("Rational128::checked_add"))?;
        let den = self
            .den
            .checked_mul(rhs.den)
            .ok_or(CoreError::Overflow("Rational128::checked_add"))?;
        Self::new(num, den)
    }

    /// Checked subtraction.
    pub fn checked_sub(self, rhs: Self) -> Result<Self, CoreError> {
        let neg_rhs = Self {
            num: rhs
                .num
                .checked_neg()
                .ok_or(CoreError::Overflow("Rational128::checked_sub"))?,
            den: rhs.den,
        };
        self.checked_add(neg_rhs)
    }

    /// Checked multiplication.
    pub fn checked_mul(self, rhs: Self) -> Result<Self, CoreError> {
        let num = self
            .num
            .checked_mul(rhs.num)
            .ok_or(CoreError::Overflow("Rational128::checked_mul"))?;
        let den = self
            .den
            .checked_mul(rhs.den)
            .ok_or(CoreError::Overflow("Rational128::checked_mul"))?;
        Self::new(num, den)
    }

    /// Checked division.
    pub fn checked_div(self, rhs: Self) -> Result<Self, CoreError> {
        if rhs.num == 0 {
            return Err(CoreError::Overflow("Rational128 division by zero"));
        }
        let num = self
            .num
            .checked_mul(rhs.den)
            .ok_or(CoreError::Overflow("Rational128::checked_div"))?;
        let den = self
            .den
            .checked_mul(rhs.num)
            .ok_or(CoreError::Overflow("Rational128::checked_div"))?;
        Self::new(num, den)
    }
}

impl PartialOrd for Rational128 {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rational128 {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        // Exact comparison using saturating-free cross multiplication fallback.
        if let (Some(lhs), Some(rhs)) = (
            self.num.checked_mul(other.den),
            other.num.checked_mul(self.den),
        ) {
            return lhs.cmp(&rhs);
        }
        // Fallback via continued-fraction / quotient-remainder step (both den > 0).
        let (mut a, mut b) = (self.num, self.den);
        let (mut c, mut d) = (other.num, other.den);
        loop {
            let qa = a.div_euclid(b);
            let qc = c.div_euclid(d);
            match qa.cmp(&qc) {
                core::cmp::Ordering::Equal => {
                    let ra = a.rem_euclid(b);
                    let rc = c.rem_euclid(d);
                    match (ra == 0, rc == 0) {
                        (true, true) => return core::cmp::Ordering::Equal,
                        (true, false) => return core::cmp::Ordering::Less,
                        (false, true) => return core::cmp::Ordering::Greater,
                        (false, false) => {
                            // Compare b/ra vs d/rc (order reversed).
                            a = d;
                            let next_b = rc;
                            c = b;
                            d = ra;
                            b = next_b;
                        }
                    }
                }
                ord => return ord,
            }
        }
    }
}

impl fmt::Display for Rational128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{}/{}", self.num, self.den)
        }
    }
}

/// Capability token proving a research batch pin digest was verified.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedPin(Sha256Hex);

impl VerifiedPin {
    /// Wraps a verified pin digest.
    pub const fn new(digest: Sha256Hex) -> Self {
        Self(digest)
    }

    /// Returns the verified digest.
    pub const fn digest(self) -> Sha256Hex {
        self.0
    }
}

/// Validated task classification tuple (family, operation, complexity, difficulty, role, sources).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskBucket {
    /// Task family.
    pub family: Family,
    /// Task operation.
    pub operation: Operation,
    /// Complexity score (`1..=5`).
    pub complexity: Score,
    /// Difficulty score (`1..=5`).
    pub difficulty: Score,
    /// Worker role.
    pub role: Role,
    /// Source multiplicity.
    pub sources: Sources,
}

fn decode_lower_hex(b: u8) -> Result<u8, CoreError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err(CoreError::invalid_field(
            "hex",
            "expected lowercase hex digit",
        )),
    }
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

const fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    if a == 0 { 1 } else { a }
}

fn pow10_i128(exp: u32) -> Result<i128, CoreError> {
    let mut acc: i128 = 1;
    let mut i = 0;
    while i < exp {
        acc = acc
            .checked_mul(10)
            .ok_or(CoreError::Overflow("pow10_i128"))?;
        i += 1;
    }
    Ok(acc)
}
