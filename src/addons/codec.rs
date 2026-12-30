//! Protocol 2 JSON Lines framing and strict duplicate-key-rejecting parser.
//! Never include parser input or diagnostics in an error returned across the IPC boundary.

use anyhow::{anyhow, ensure, Result};
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;
use std::io::{BufRead, Read};

pub(crate) const MAX_FRAME_BYTES: usize = 262_144;
pub(crate) const MAX_DEPTH: u8 = 24;
pub(crate) const MAX_COUNT: u64 = (1u64 << 53) - 1;
const MIN_SIGNED: i64 = -(MAX_COUNT as i64);
const MAX_SIGNED: i64 = MAX_COUNT as i64;
const INVALID: &str = "invalid_request";

#[must_use]
const fn is_valid_u64(n: u64) -> bool {
    n <= MAX_COUNT
}

#[must_use]
const fn is_valid_i64(n: i64) -> bool {
    n >= MIN_SIGNED && n <= MAX_SIGNED
}

/// Reads a single `\n`-terminated frame bounded to `MAX_FRAME_BYTES`.
pub(crate) fn read_frame(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut frame = Vec::new();
    reader
        .take(MAX_FRAME_BYTES as u64)
        .read_until(b'\n', &mut frame)
        .map_err(|_| anyhow!("unavailable"))?;
    ensure!(!frame.is_empty(), "unavailable");
    ensure!(frame.last() == Some(&b'\n'), INVALID);
    Ok(frame)
}

/// Encodes a JSON value as a single `\n`-terminated frame within `MAX_FRAME_BYTES`.
pub(crate) fn encode(value: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| anyhow!(INVALID))?;
    ensure!(bytes.len() < MAX_FRAME_BYTES, "overflow");
    bytes.push(b'\n');
    Ok(bytes)
}

/// Strictly decodes a JSON object from raw bytes, rejecting duplicate keys at every depth
/// (including escaped Unicode aliases), non-finite floats, out-of-range integers, deep nesting,
/// and trailing tokens.
pub(crate) fn decode_object_no_dups(bytes: &[u8]) -> Result<Value> {
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    let value = Depth(MAX_DEPTH)
        .deserialize(&mut parser)
        .map_err(|_| anyhow!(INVALID))?;
    ensure!(value.is_object() && parser.end().is_ok(), INVALID);
    Ok(value)
}

/// Decodes a single newline-terminated protocol frame within all Protocol 2 wire limits.
pub(crate) fn decode(frame: &[u8]) -> Result<Value> {
    ensure!(frame.len() <= MAX_FRAME_BYTES, INVALID);
    let bytes = frame.strip_suffix(b"\n").ok_or_else(|| anyhow!(INVALID))?;
    ensure!(!bytes.contains(&b'\n'), INVALID);
    decode_object_no_dups(bytes)
}

struct Depth(u8);

impl<'de> DeserializeSeed<'de> for Depth {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, parser: D) -> Result<Value, D::Error> {
        parser.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Depth {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a protocol value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let next = self
            .0
            .checked_sub(1)
            .ok_or_else(|| A::Error::custom(INVALID))?;
        let mut values = Map::new();
        while let Some(key) = input.next_key::<String>()? {
            if values.contains_key(&key) {
                return Err(A::Error::custom(INVALID));
            }
            values.insert(key, input.next_value_seed(Depth(next))?);
        }
        Ok(Value::Object(values))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let next = self
            .0
            .checked_sub(1)
            .ok_or_else(|| A::Error::custom(INVALID))?;
        let mut values = Vec::new();
        while let Some(item) = input.next_element_seed(Depth(next))? {
            values.push(item);
        }
        Ok(Value::Array(values))
    }

    fn visit_u64<E: Error>(self, n: u64) -> Result<Value, E> {
        if !is_valid_u64(n) {
            return Err(E::custom(INVALID));
        }
        Ok(Value::from(n))
    }

    fn visit_i64<E: Error>(self, n: i64) -> Result<Value, E> {
        if !is_valid_i64(n) {
            return Err(E::custom(INVALID));
        }
        Ok(Value::from(n))
    }

    fn visit_f64<E: Error>(self, n: f64) -> Result<Value, E> {
        if !n.is_finite() {
            return Err(E::custom(INVALID));
        }
        serde_json::Number::from_f64(n)
            .map(Value::Number)
            .ok_or_else(|| E::custom(INVALID))
    }

    fn visit_str<E: Error>(self, s: &str) -> Result<Value, E> {
        Ok(Value::from(s))
    }

    fn visit_bool<E: Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn counter_bounds_safe() {
        let u: u64 = kani::any();
        assert_eq!(is_valid_u64(u), u <= MAX_COUNT);
        let i: i64 = kani::any();
        let max_i = MAX_COUNT as i64;
        assert_eq!(is_valid_i64(i), i >= -max_i && i <= max_i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strict_wire_limits_v2() -> Result<()> {
        let mut full = vec![b' '; MAX_FRAME_BYTES - 3];
        full.extend_from_slice(b"{}\n");
        assert_eq!(decode(&read_frame(&mut full.as_slice())?)?, json!({}));

        full.insert(0, b' ');
        assert!(read_frame(&mut full.as_slice()).is_err());
        assert!(decode(&full).is_err());

        // Signed integers inside JS-safe bounds and finite floats are accepted.
        assert_eq!(decode(b"{\"n\":-1,\"lo\":-9007199254740991,\"hi\":9007199254740991}\n")?, json!({
            "n": -1,
            "lo": -9_007_199_254_740_991i64,
            "hi": 9_007_199_254_740_991u64
        }));
        assert_eq!(
            decode(b"{\"pct\":12.5,\"neg\":-0.25,\"zero\":0.0,\"exp\":1.5e2}\n")?,
            json!({
                "pct": 12.5,
                "neg": -0.25,
                "zero": 0.0,
                "exp": 150.0
            })
        );

        for invalid in [
            b"{}".as_slice(),
            b"[]\n",
            b"{}\n{}\n",
            b"{\"n\":NaN}\n",
            b"{\"n\":Infinity}\n",
            b"{\"n\":-Infinity}\n",
            b"{\"n\":1e309}\n",
            b"{\"n\":-9007199254740992}\n",
            b"{\"n\":9007199254740992}\n",
            b"{\"k\":\"\xff\"}\n",
            b"{\"items\":[{\"x\":1,\"\\u0078\":2}]}\n",
            b"{\"a\":1,\"a\":2}\n",
        ] {
            assert!(decode(invalid).is_err(), "expected error for {invalid:?}");
        }

        // Depth 24 succeeds (1 root object + 23 nested arrays); depth 25 fails.
        for nested in [23usize, 24usize] {
            let frame = format!("{{\"k\":{}0{}}}\n", "[".repeat(nested), "]".repeat(nested));
            assert_eq!(decode(frame.as_bytes()).is_ok(), nested == 23);
        }

        // Trailing whitespace and no newline allowed for manifest objects.
        assert_eq!(decode_object_no_dups(br#"{"schema": 2}  "#)?, json!({"schema": 2}));
        assert!(decode_object_no_dups(br#"{"schema": 2, "\u0073chema": 2}"#).is_err());
        assert!(decode_object_no_dups(br#"[]"#).is_err());
        assert!(decode_object_no_dups(br#"{} {}"#).is_err());
        Ok(())
    }

    #[test]
    fn encode_round_trip_and_limit() -> Result<()> {
        let val = json!({"method": "health", "params": {"ok": true}});
        let frame = encode(&val)?;
        assert_eq!(frame.last(), Some(&b'\n'));
        assert_eq!(decode(&frame)?, val);

        let huge = json!({"pad": "x".repeat(MAX_FRAME_BYTES)});
        assert!(encode(&huge).is_err());
        Ok(())
    }
}
