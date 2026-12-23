//! Error types returned by pure core validation, parsing, and calculation functions.

use core::fmt;

/// Typed error returned by `longhorizen-core` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    /// A required field was missing, empty, or malformed.
    InvalidField {
        /// Field name or context.
        field: &'static str,
        /// Human-readable reason.
        reason: String,
    },
    /// A complexity or difficulty score was outside `1..=5`.
    InvalidScore(u8),
    /// Token usage violated `fresh <= total` or was otherwise invalid.
    InvalidTokenUsage(String),
    /// Checked integer or rational arithmetic overflowed or divided by zero.
    Overflow(&'static str),
    /// JSON input or canonical serialization rejected an invalid value (e.g., NaN/Inf).
    InvalidJson(String),
    /// An RFC 3339 timestamp was missing a timezone offset or malformed.
    InvalidTimestamp(String),
    /// A review or correction violated reviewer separation rules.
    UnauthorizedReview(String),
    /// A ledger event sequence violated state-machine invariants.
    InvalidState(String),
    /// A deterministic local check received invalid inputs.
    InvalidCheck(String),
    /// An outcome receipt failed version, source, or schema checks.
    UnsupportedReceipt(String),
    /// A model or family identifier was not accepted under strict validation.
    InvalidModel(String),
}

impl CoreError {
    /// Constructs an [`CoreError::InvalidField`] error.
    pub fn invalid_field(field: &'static str, reason: impl Into<String>) -> Self {
        Self::InvalidField {
            field,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField { field, reason } => write!(f, "invalid {field}: {reason}"),
            Self::InvalidScore(s) => write!(f, "score {s} out of range 1..=5"),
            Self::InvalidTokenUsage(msg) => write!(f, "invalid token usage: {msg}"),
            Self::Overflow(ctx) => write!(f, "arithmetic overflow or division by zero in {ctx}"),
            Self::InvalidJson(msg) => write!(f, "invalid JSON: {msg}"),
            Self::InvalidTimestamp(msg) => write!(f, "invalid timestamp: {msg}"),
            Self::UnauthorizedReview(msg) => write!(f, "unauthorized review: {msg}"),
            Self::InvalidState(msg) => write!(f, "invalid ledger state: {msg}"),
            Self::InvalidCheck(msg) => write!(f, "invalid check: {msg}"),
            Self::UnsupportedReceipt(msg) => write!(f, "unsupported receipt: {msg}"),
            Self::InvalidModel(msg) => write!(f, "invalid model or family: {msg}"),
        }
    }
}

impl std::error::Error for CoreError {}
