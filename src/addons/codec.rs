//! Protocol 1 framing. Never include parser input or diagnostics in a host error.

use super::MAX_BYTES;
use anyhow::{anyhow, ensure, Result};
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;
use std::io::{BufRead, Read};

pub(super) const MAX_COUNT: u64 = (1 << 53) - 1;
const INVALID: &str = "invalid_request";

/// Bound the read itself, even if the peer never sends a delimiter.
pub(super) fn read_frame(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut frame = Vec::new();
    reader
        .take(MAX_BYTES as u64)
        .read_until(b'\n', &mut frame)
        .map_err(|_| anyhow!("unavailable"))?;
    ensure!(!frame.is_empty(), "unavailable");
    ensure!(frame.last() == Some(&b'\n'), INVALID);
    Ok(frame)
}

pub(super) fn encode(value: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| anyhow!(INVALID))?;
    ensure!(bytes.len() < MAX_BYTES, "overflow");
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) fn decode(frame: &[u8]) -> Result<Value> {
    let bytes = frame.strip_suffix(b"\n").ok_or_else(|| anyhow!(INVALID))?;
    ensure!(bytes.len() < MAX_BYTES && !bytes.contains(&b'\n'), INVALID);
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    let value = Depth(16)
        .deserialize(&mut parser)
        .map_err(|_| anyhow!(INVALID))?;
    ensure!(value.is_object() && parser.end().is_ok(), INVALID);
    Ok(value)
}

// Decoding directly to serde_json::Value overwrites repeated keys. Reject
// them before materializing a map, including escaped aliases at any depth.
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
        if n > MAX_COUNT {
            return Err(E::custom(INVALID));
        }
        Ok(Value::from(n))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_wire_limits() -> Result<()> {
        let mut full = vec![b' '; MAX_BYTES - 3];
        full.extend_from_slice(b"{}\n");
        assert_eq!(
            decode(&read_frame(&mut full.as_slice())?)?,
            serde_json::json!({})
        );
        full.insert(0, b' ');
        assert!(read_frame(&mut full.as_slice()).is_err());
        assert!(decode(&full).is_err());
        for invalid in [
            b"{}".as_slice(),
            b"[]\n",
            b"{}\n{}\n",
            b"{\"n\":1.0}\n",
            b"{\"n\":-1}\n",
            b"{\"n\":9007199254740992}\n",
            b"{\"k\":\"\xff\"}\n",
            b"{\"items\":[{\"x\":1,\"\\u0078\":2}]}\n",
        ] {
            assert!(decode(invalid).is_err());
        }
        for depth in [15, 16] {
            let frame = format!("{{\"k\":{}0{}}}\n", "[".repeat(depth), "]".repeat(depth));
            assert_eq!(decode(frame.as_bytes()).is_ok(), depth == 15);
        }
        Ok(())
    }
}
