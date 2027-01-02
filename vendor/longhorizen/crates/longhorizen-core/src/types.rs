//! Canonical enums, validated newtypes, exact numeric types, and compile-time assertions.

use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::longhorizen_core::error::CoreError;
use crate::longhorizen_core::util::{encode_lower_hex, format_scaled_decimal, parse_lower_hex, parse_scaled_decimal};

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

macro_rules! str_enum {
    ($(#[$meta:meta])* pub enum $name:ident { $($variant:ident => $str:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name {
            $( #[doc = concat!("Canonical `", $str, "` variant.")] $variant, )+
        }
        impl $name {
            /// Returns the canonical lowercase string label.
            pub const fn as_str(self) -> &'static str {
                match self { $( Self::$variant => $str, )+ }
            }
            /// Parses a canonical lowercase string label.
            pub fn parse_str(raw: &str) -> Option<Self> {
                match raw { $( $str => Some(Self::$variant), )+ _ => None }
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
        }
        impl FromStr for $name {
            type Err = CoreError;
            fn from_str(s: &str) -> Result<Self, CoreError> {
                Self::parse_str(s)
                    .ok_or_else(|| CoreError::invalid_field(stringify!($name), format!("unknown '{s}'")))
            }
        }
    };
}

macro_rules! newtype {
    ($(#[$meta:meta])* pub struct $name:ident($inner:ty); default) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
        pub struct $name($inner);
        impl $name {
            /// Wraps a raw value.
            pub const fn new(value: $inner) -> Self { Self(value) }
            /// Returns the raw inner value.
            pub const fn get(self) -> $inner { self.0 }
        }
    };
    ($(#[$meta:meta])* pub struct $name:ident($inner:ty); checked |$v:ident| $cond:expr => $err:expr) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub struct $name($inner);
        impl $name {
            /// Constructs a validated value.
            pub fn new($v: $inner) -> Result<Self, CoreError> {
                if $cond { Ok(Self($v)) } else { Err($err) }
            }
            /// Returns the raw inner value.
            pub const fn get(self) -> $inner { self.0 }
        }
    };
}

macro_rules! hex_hash {
    ($(#[$meta:meta])* pub struct $name:ident([u8; $n:literal]);) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name([u8; $n]);
        impl $name {
            /// Parses a strictly lowercase hexadecimal string of exact length.
            pub fn parse_hex(raw: &str) -> Result<Self, CoreError> {
                parse_lower_hex::<$n>(raw).map(Self)
            }
            /// Encodes as a lowercase hexadecimal string.
            pub fn to_hex(self) -> String { encode_lower_hex(&self.0) }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.to_hex()) }
        }
    };
}

str_enum!(
    /// Task family classification.
    pub enum Family {
        Mesh => "mesh", Texture => "texture", Motion => "motion", Validation => "validation",
        Browser => "browser", Reporting => "reporting", Build => "build", Launcher => "launcher",
        Import => "import", Research => "research", Design => "design", General => "general",
    }
);
str_enum!(
    /// Canonical operation kind performed on a task.
    pub enum Operation {
        Validate => "validate", Transform => "transform", Generate => "generate", Test => "test",
        Diagnose => "diagnose", Synthesize => "synthesize", Critique => "critique",
    }
);
str_enum!(
    /// Canonical effort tier.
    pub enum Effort {
        Low => "low", Medium => "medium", High => "high", Xhigh => "xhigh",
        Max => "max", Ultra => "ultra", Persistent => "persistent",
    }
);
str_enum!(
    /// Worker execution role.
    pub enum Role { Coordinator => "coordinator", Delegated => "delegated", Standalone => "standalone", Unknown => "unknown" }
);
str_enum!(
    /// Source multiplicity for a task.
    pub enum Sources { Single => "single", Join => "join", Unknown => "unknown" }
);
str_enum!(
    /// Risk level for routing decisions.
    pub enum Risk { Low => "low", High => "high", Unknown => "unknown" }
);
str_enum!(
    /// Independent review verdict.
    pub enum Verdict { Pass => "pass", Fail => "fail", Insufficient => "insufficient", Environment => "environment" }
);
str_enum!(
    /// Terminal disposition of a board card/task.
    pub enum Resolution { Finished => "finished", Merged => "merged", Done => "done", Cancelled => "cancelled", Discarded => "discarded" }
);
str_enum!(
    /// Evidence cohort label.
    pub enum Cohort { Live => "live", Research => "research", Production => "production", Matched => "matched", Eligible => "eligible", Historical => "historical" }
);
str_enum!(
    /// Attempt stage within a task history.
    pub enum Stage { Start => "start", Retry => "retry", Comparison => "comparison", Environment => "environment" }
);
str_enum!(
    /// Lifecycle state of an attempt.
    pub enum AttemptState { Working => "working", Pending => "pending", Reviewed => "reviewed" }
);
str_enum!(
    /// Supported agent providers.
    pub enum Provider { Claude => "claude", Codex => "codex", Grok => "grok", Antigravity => "antigravity", Unknown => "unknown" }
);
str_enum!(
    /// Supported card outcome receipt producers.
    pub enum OutcomeSource { Entomatical => "entomatical", Entomatica => "entomatica" }
);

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
        match self { Self::Known(e) => e.as_str(), Self::Unknown => "unknown" }
    }
    /// Parses an effort string, mapping `"unknown"` or empty text to [`EffortOpt::Unknown`].
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw { "" | "unknown" => Some(Self::Unknown), other => Effort::parse_str(other).map(Self::Known) }
    }
}

impl fmt::Display for EffortOpt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl Verdict {
    /// True if this verdict scores the model's answer (excludes `environment`).
    pub const fn is_scored(self) -> bool { !matches!(self, Self::Environment) }
}

impl OutcomeSource {
    /// Returns the title-case display name used in method labels.
    pub const fn display_name(self) -> &'static str {
        match self { Self::Entomatical => "Entomatical", Self::Entomatica => "Entomatica" }
    }
}

/// Canonical task families (12 total).
pub const FAMILIES: [Family; 12] = [
    Family::Mesh, Family::Texture, Family::Motion, Family::Validation,
    Family::Browser, Family::Reporting, Family::Build, Family::Launcher,
    Family::Import, Family::Research, Family::Design, Family::General,
];
/// Canonical task operations (7 total).
pub const OPERATIONS: [Operation; 7] = [
    Operation::Validate, Operation::Transform, Operation::Generate, Operation::Test,
    Operation::Diagnose, Operation::Synthesize, Operation::Critique,
];
/// Canonical effort tiers (7 total).
pub const EFFORTS: [Effort; 7] = [
    Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh,
    Effort::Max, Effort::Ultra, Effort::Persistent,
];
/// Canonical worker role values (4 total).
pub const ROLES: [Role; 4] = [Role::Coordinator, Role::Delegated, Role::Standalone, Role::Unknown];
/// Canonical source multiplicity values (3 total).
pub const SOURCES: [Sources; 3] = [Sources::Single, Sources::Join, Sources::Unknown];
/// Canonical review verdict values (4 total).
pub const VERDICTS: [Verdict; 4] = [Verdict::Pass, Verdict::Fail, Verdict::Insufficient, Verdict::Environment];

const _: () = {
    assert!(FAMILIES.len() == 12 && OPERATIONS.len() == 7 && EFFORTS.len() == 7);
    assert!(ROLES.len() == 4 && SOURCES.len() == 3 && VERDICTS.len() == 4);
    assert!(MIN_STARTS == 5 && MIN_PASS_BPS == 7_000 && MAX_AGE_SECS == 30 * 86_400);
    assert!(MAX_EVIDENCE_CHARS == 400 && MAX_QUESTION_CHARS == 600 && MAX_LOCAL_MAGNITUDE == 1_000_000);
};

newtype!(
    /// Monotonic SQLite event sequence receipt identifier (`>= 1`).
    pub struct EventSeq(i64);
    checked |v| v >= 1 => CoreError::invalid_field("seq", "expected positive sequence >= 1")
);
newtype!(
    /// Non-negative token count with checked integer arithmetic.
    pub struct Tokens(u64); default
);
newtype!(
    /// Duration stored in integer milliseconds (zero floating-point math).
    pub struct MilliSeconds(u64); default
);
newtype!(
    /// Quota percentage delta in basis points (hundredths of a percent; `1.2%` = `120`).
    pub struct QuotaBps(i32); default
);
newtype!(
    /// Complexity or difficulty score strictly bounded to `1..=5`.
    pub struct Score(u8);
    checked |v| (1..=5).contains(&v) => CoreError::InvalidScore(v)
);
newtype!(
    /// Ratio strictly bounded to `0..=10_000` basis points (`0.00%..=100.00%`).
    pub struct BasisPoints(u32);
    checked |v| v <= 10_000 => CoreError::invalid_field("basis_points", "must be <= 10000")
);

impl Tokens {
    /// Checked addition returning [`CoreError::Overflow`] on overflow.
    pub fn checked_add(self, rhs: Self) -> Result<Self, CoreError> {
        self.0.checked_add(rhs.0).map(Self).ok_or(CoreError::Overflow("Tokens::checked_add"))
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
        if let Some(f) = fresh.filter(|f| f.get() > total.get()) {
            return Err(CoreError::InvalidTokenUsage(format!(
                "fresh tokens ({}) exceed total tokens ({})", f.get(), total.get()
            )));
        }
        Ok(Self { total, fresh })
    }
}

impl MilliSeconds {
    /// Converts whole seconds into milliseconds with checked multiplication.
    pub fn from_secs(secs: u64) -> Result<Self, CoreError> {
        secs.checked_mul(1_000).map(Self).ok_or(CoreError::Overflow("MilliSeconds::from_secs"))
    }
    /// Parses a non-negative decimal seconds string (e.g., `"42.5"`) without float arithmetic.
    pub fn from_seconds_str(raw: &str) -> Result<Self, CoreError> {
        let s = raw.trim();
        if s.is_empty() || s.starts_with('-') {
            return Err(CoreError::invalid_field("seconds", "must be non-negative"));
        }
        u64::try_from(parse_scaled_decimal(s, 3)?)
            .map(Self)
            .map_err(|_| CoreError::Overflow("MilliSeconds::from_seconds_str"))
    }
    /// Formats milliseconds as a canonical decimal seconds string (`42500` -> `"42.5"`, `30000` -> `"30"`).
    pub fn to_seconds_decimal_string(self) -> String {
        if let Ok(v) = i64::try_from(self.0) {
            return format_scaled_decimal(v, 3, true);
        }
        let (whole, rem) = (self.0 / 1_000, self.0 % 1_000);
        if rem == 0 { return whole.to_string(); }
        let mut frac = format!("{rem:03}");
        while frac.ends_with('0') { frac.pop(); }
        format!("{whole}.{frac}")
    }
}

impl Score {
    /// Clamps any byte into the valid range `1..=5` without panicking.
    pub const fn clamped(value: u8) -> Self {
        if value < 1 { Self(1) } else if value > 5 { Self(5) } else { Self(value) }
    }
}

hex_hash!(
    /// Lowercase hex-encoded SHA-256 digest (32 bytes).
    pub struct Sha256Hex([u8; 32]);
);
hex_hash!(
    /// 16-hex-character SHA-256 prefix identifying a resolved project path (8 bytes).
    pub struct ProjectHash([u8; 8]);
);

impl Sha256Hex {
    /// Wraps raw digest bytes.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self { Self(bytes) }
    /// Computes SHA-256 over arbitrary input bytes.
    pub fn hash_bytes(bytes: &[u8]) -> Self {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&Sha256::digest(bytes));
        Self(arr)
    }
    /// Returns the raw 32-byte digest.
    pub const fn as_bytes(&self) -> &[u8; 32] { &self.0 }
}

impl ProjectHash {
    /// Computes the project hash prefix from a resolved repository path string.
    pub fn from_str_hash(resolved_path: &str) -> Self {
        let mut out = [0u8; 8];
        out.copy_from_slice(&Sha256Hex::hash_bytes(resolved_path.as_bytes()).as_bytes()[..8]);
        Self(out)
    }
}

/// Fixed-point non-negative decimal with exactly 3 fractional digits (thousandths).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FixedDecimal3(u32);

impl FixedDecimal3 {
    /// Constructs from scaled thousandths (e.g., `778` -> `0.778`).
    pub const fn from_thousandths(val: u32) -> Self { Self(val) }
    /// Returns the scaled integer thousandths value.
    pub const fn thousandths(self) -> u32 { self.0 }
    /// Formats as a decimal string with 3 fractional digits (e.g., `"0.778"`).
    pub fn to_decimal_string(self) -> String { format_scaled_decimal(i64::from(self.0), 3, false) }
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
    /// Constructs an integer rational `n / 1`.
    pub const fn from_int(n: i128) -> Self { Self { num: n, den: 1 } }
    /// Numerator of the reduced fraction.
    pub const fn num(self) -> i128 { self.num }
    /// Positive denominator of the reduced fraction.
    pub const fn den(self) -> i128 { self.den }

    /// Constructs a reduced rational number, rejecting zero denominator.
    pub fn new(num: i128, den: i128) -> Result<Self, CoreError> {
        if den == 0 {
            return Err(CoreError::Overflow("Rational128 zero denominator"));
        }
        let (n, d) = if den < 0 {
            (
                num.checked_neg().ok_or(CoreError::Overflow("Rational128 neg"))?,
                den.checked_neg().ok_or(CoreError::Overflow("Rational128 neg"))?,
            )
        } else {
            (num, den)
        };
        let g = i128::try_from(gcd_u128(n.unsigned_abs(), d.unsigned_abs()))
            .map_err(|_| CoreError::Overflow("Rational128 gcd"))?;
        Ok(Self { num: n / g, den: d / g })
    }

    /// Parses a finite decimal string (e.g., `"-3.25"`, `"42"`, `"1e-2"`) without floats.
    pub fn parse_decimal_str(raw: &str) -> Result<Self, CoreError> {
        let s = raw.trim();
        if s.is_empty() { return Err(CoreError::invalid_field("decimal", "empty string")); }
        let (neg, rest) = match s.as_bytes()[0] {
            b'-' => (true, &s[1..]),
            b'+' => (false, &s[1..]),
            _ => (false, s),
        };
        let (mantissa, exp10): (&str, i32) = match rest.find(['e', 'E']) {
            Some(pos) => (
                &rest[..pos],
                rest[pos + 1..].parse().map_err(|_| CoreError::invalid_field("decimal", "invalid exponent"))?,
            ),
            None => (rest, 0),
        };
        let (int_p, frac_p) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if (int_p.is_empty() && frac_p.is_empty())
            || !int_p.bytes().all(|b| b.is_ascii_digit())
            || !frac_p.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(CoreError::invalid_field("decimal", "invalid digits"));
        }
        let mut num = 0i128;
        for b in int_p.bytes().chain(frac_p.bytes()) {
            num = num
                .checked_mul(10)
                .and_then(|v| v.checked_add(i128::from(b - b'0')))
                .ok_or(CoreError::Overflow("Rational128 mantissa"))?;
        }
        let frac_len = i32::try_from(frac_p.len()).map_err(|_| CoreError::Overflow("Rational128 frac_len"))?;
        let net_exp = exp10.checked_sub(frac_len).ok_or(CoreError::Overflow("Rational128 exponent"))?;
        if net_exp.unsigned_abs() > 30 {
            return Err(CoreError::Overflow("Rational128 exponent out of range"));
        }
        if neg { num = num.checked_neg().ok_or(CoreError::Overflow("Rational128 neg"))?; }
        let pow = 10i128.checked_pow(net_exp.unsigned_abs()).ok_or(CoreError::Overflow("pow10_i128"))?;
        if net_exp >= 0 {
            Self::new(num.checked_mul(pow).ok_or(CoreError::Overflow("Rational128 mul"))?, 1)
        } else {
            Self::new(num, pow)
        }
    }

    /// Checked addition.
    pub fn checked_add(self, rhs: Self) -> Result<Self, CoreError> {
        let e = || CoreError::Overflow("Rational128::checked_add");
        let num = self.num.checked_mul(rhs.den).ok_or_else(e)?
            .checked_add(rhs.num.checked_mul(self.den).ok_or_else(e)?).ok_or_else(e)?;
        Self::new(num, self.den.checked_mul(rhs.den).ok_or_else(e)?)
    }
    /// Checked subtraction.
    pub fn checked_sub(self, rhs: Self) -> Result<Self, CoreError> {
        let neg_num = rhs.num.checked_neg().ok_or(CoreError::Overflow("Rational128::checked_sub"))?;
        self.checked_add(Self { num: neg_num, den: rhs.den })
    }
    /// Checked multiplication.
    pub fn checked_mul(self, rhs: Self) -> Result<Self, CoreError> {
        let e = || CoreError::Overflow("Rational128::checked_mul");
        Self::new(self.num.checked_mul(rhs.num).ok_or_else(e)?, self.den.checked_mul(rhs.den).ok_or_else(e)?)
    }
    /// Checked division.
    pub fn checked_div(self, rhs: Self) -> Result<Self, CoreError> {
        if rhs.num == 0 { return Err(CoreError::Overflow("Rational128 division by zero")); }
        let e = || CoreError::Overflow("Rational128::checked_div");
        Self::new(self.num.checked_mul(rhs.den).ok_or_else(e)?, self.den.checked_mul(rhs.num).ok_or_else(e)?)
    }
}

impl PartialOrd for Rational128 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

impl Ord for Rational128 {
    fn cmp(&self, other: &Self) -> Ordering {
        if let (Some(l), Some(r)) = (self.num.checked_mul(other.den), other.num.checked_mul(self.den)) {
            return l.cmp(&r);
        }
        let (mut a, mut b, mut c, mut d) = (self.num, self.den, other.num, other.den);
        loop {
            match a.div_euclid(b).cmp(&c.div_euclid(d)) {
                Ordering::Equal => match (a.rem_euclid(b), c.rem_euclid(d)) {
                    (0, 0) => return Ordering::Equal,
                    (0, _) => return Ordering::Less,
                    (_, 0) => return Ordering::Greater,
                    (ra, rc) => (a, b, c, d) = (d, rc, b, ra),
                },
                ord => return ord,
            }
        }
    }
}

impl fmt::Display for Rational128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 { write!(f, "{}", self.num) } else { write!(f, "{}/{}", self.num, self.den) }
    }
}

/// Capability token proving a research batch pin digest was verified.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedPin(Sha256Hex);

impl VerifiedPin {
    /// Wraps a verified pin digest.
    pub const fn new(digest: Sha256Hex) -> Self { Self(digest) }
    /// Returns the verified digest.
    pub const fn digest(self) -> Sha256Hex { self.0 }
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

const fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 { (a, b) = (b, a % b); }
    if a == 0 { 1 } else { a }
}
