//! Shared zero-float, zero-panic helpers for JSON extraction, hex codecs, and exact scaling.

use serde_json::{Map, Value};

use crate::longhorizen_core::error::CoreError;

/// Ergonomic zero-panic field accessors for JSON objects and values.
pub trait JsonExt {
    /// Returns the raw field value for `key`, if present.
    fn field(&self, key: &str) -> Option<&Value>;
    /// Returns a string field or `""` when absent or non-string.
    fn str(&self, key: &str) -> &str { self.opt_str(key).unwrap_or("") }
    /// Returns a string field when present and string-typed.
    fn opt_str(&self, key: &str) -> Option<&str> { self.field(key).and_then(Value::as_str) }
    /// Returns a non-negative `u64` field (accepting non-negative `i64` JSON numbers).
    fn u64(&self, key: &str) -> Option<u64> {
        self.field(key).and_then(|v| v.as_u64().or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok())))
    }
    /// Returns a signed `i64` field.
    fn i64(&self, key: &str) -> Option<i64> { self.field(key).and_then(Value::as_i64) }
    /// Returns a boolean field, defaulting to `false` when absent or non-bool.
    fn bool(&self, key: &str) -> bool { self.field(key).and_then(Value::as_bool).unwrap_or(false) }
    /// Returns a `Vec<String>` extracted from a JSON string array, or empty when absent.
    fn str_vec(&self, key: &str) -> Vec<String> {
        self.field(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    }
}

impl JsonExt for Map<String, Value> {
    fn field(&self, key: &str) -> Option<&Value> { self.get(key) }
}
impl JsonExt for Value {
    fn field(&self, key: &str) -> Option<&Value> { self.as_object().and_then(|m| m.get(key)) }
}

fn decode_nibble(b: u8) -> Result<u8, CoreError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err(CoreError::invalid_field("hex", "expected lowercase hex digit")),
    }
}

/// Parses a strictly `2 * N`-character lowercase hexadecimal string into `[u8; N]`.
pub fn parse_lower_hex<const N: usize>(raw: &str) -> Result<[u8; N], CoreError> {
    let (bytes, expected) = (raw.as_bytes(), N.saturating_mul(2));
    if bytes.len() != expected {
        return Err(CoreError::invalid_field("hex", format!("expected {expected} lowercase hex chars")));
    }
    let mut out = [0u8; N];
    for (slot, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *slot = (decode_nibble(pair[0])? << 4) | decode_nibble(pair[1])?;
    }
    Ok(out)
}

/// Encodes raw bytes as a lowercase hexadecimal string.
pub fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

/// Formats a scaled signed integer `val / 10^decimals` without floating-point arithmetic.
pub fn format_scaled_decimal(val: i64, decimals: u32, trim_zeros: bool) -> String {
    let (abs, sign) = (u128::from(val.unsigned_abs()), if val < 0 { "-" } else { "" });
    if decimals == 0 { return format!("{sign}{abs}"); }
    let scale = 10u128.saturating_pow(decimals);
    let (whole, rem) = (abs / scale, abs % scale);
    if trim_zeros && rem == 0 { return format!("{sign}{whole}"); }
    let width = usize::try_from(decimals).unwrap_or(0);
    let mut frac = format!("{rem:0width$}");
    if trim_zeros { while frac.ends_with('0') { frac.pop(); } }
    format!("{sign}{whole}.{frac}")
}

/// Parses a signed decimal string into an integer scaled by `10^decimals` (half-up rounded).
pub fn parse_scaled_decimal(raw: &str, decimals: u32) -> Result<i64, CoreError> {
    let ovf = || CoreError::Overflow("parse_scaled_decimal");
    let s = raw.trim();
    if s.is_empty() { return Err(CoreError::invalid_field("decimal", "empty number")); }
    let (neg, rest) = match s.as_bytes()[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (int_p, frac_p) = rest.split_once('.').unwrap_or((rest, ""));
    if (int_p.is_empty() && frac_p.is_empty())
        || !int_p.bytes().all(|b| b.is_ascii_digit())
        || !frac_p.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(CoreError::invalid_field("decimal", "non-digit characters"));
    }
    let scale = 10u128.checked_pow(decimals).ok_or_else(ovf)?;
    let whole: u128 = if int_p.is_empty() { 0 } else { int_p.parse().map_err(|_| ovf())? };
    let d = usize::try_from(decimals).map_err(|_| ovf())?;
    let (mut frac, mut step) = (0u128, scale);
    for b in frac_p.bytes().take(d) {
        step /= 10;
        frac = frac.saturating_add(u128::from(b - b'0').saturating_mul(step));
    }
    if frac_p.as_bytes().get(d).is_some_and(|&b| b >= b'5') { frac = frac.saturating_add(1); }
    let mag = whole.checked_mul(scale).and_then(|v| v.checked_add(frac)).ok_or_else(ovf)?;
    if neg {
        if mag == u128::from(i64::MIN.unsigned_abs()) { return Ok(i64::MIN); }
        i64::try_from(mag).ok().and_then(i64::checked_neg).ok_or_else(ovf)
    } else {
        i64::try_from(mag).map_err(|_| ovf())
    }
}

/// Exact overflow-safe half-up integer division `round(num / den)` (`0` when `den == 0`).
pub const fn div_round_u64(num: u128, den: u128) -> u64 {
    if den == 0 { return 0; }
    let (q, r) = (num / den, num % den);
    let rounded = if r >= den - r { q.saturating_add(1) } else { q };
    if rounded > u64::MAX as u128 { u64::MAX } else { rounded as u64 }
}
