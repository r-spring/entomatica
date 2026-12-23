//! Python-compatible canonical JSON serialization matching `json.dumps(v, sort_keys=True, allow_nan=False)`.
//!
//! Python emits `", "` and `": "` separators, sorts object keys by Unicode code-point order,
//! escapes non-ASCII code points with lowercase `\uXXXX` (and UTF-16 surrogate pairs above `U+FFFF`),
//! and rejects `NaN`/`Infinity`. Matching this byte-for-byte preserves existing SHA-256 request
//! keys and archive pin digests in `research.sqlite3`.

use serde_json::Value;

use crate::error::CoreError;
use crate::types::Sha256Hex;

/// Serializes `value` into canonical Python-compatible ASCII JSON.
pub fn canonical_py_json(value: &Value) -> Result<String, CoreError> {
    let mut out = String::new();
    write_value(value, &mut out)?;
    Ok(out)
}

/// Computes the SHA-256 digest of [`canonical_py_json`] over `value`.
pub fn digest_value(value: &Value) -> Result<Sha256Hex, CoreError> {
    let encoded = canonical_py_json(value)?;
    Ok(Sha256Hex::hash_bytes(encoded.as_bytes()))
}

fn write_value(value: &Value, out: &mut String) -> Result<(), CoreError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = num.as_u64() {
                out.push_str(&u.to_string());
            } else {
                let text = num.to_string();
                if text == "NaN" || text == "Infinity" || text == "-Infinity" {
                    return Err(CoreError::InvalidJson("non-finite number".to_string()));
                }
                out.push_str(&text);
            }
        }
        Value::String(s) => write_ascii_escaped_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_ascii_escaped_string(key, out);
                out.push_str(": ");
                if let Some(val) = map.get(*key) {
                    write_value(val, out)?;
                }
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_ascii_escaped_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let code = c as u32;
                out.push_str(&format!("\\u{code:04x}"));
            }
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}
