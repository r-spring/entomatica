//! Add-on host. Preview never launches code. Hosted activation requires a
//! separately accepted isolation backend and fresh interactive consent.
mod codec;
mod control;
#[cfg(test)]
mod counter_test;
mod grants;
mod journal;
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"), target_pointer_width = "64"))]
mod linux;
mod package;
mod projection;
mod session;
mod transport;
#[cfg(all(windows, target_arch = "x86_64"))]
mod windows;

pub(crate) use control::{manage, select};
use crate::{board::Board, home};
use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;

pub(crate) const LIFECYCLE: &str = "task.lifecycle";
const MAX_BYTES: usize = 65_536;
const PROTOCOL: u8 = 1;
const TOPICS: [&str; 5] = [
    LIFECYCLE,
    "task.shape",
    "run.model",
    "turn.usage",
    "task.outcome",
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    id: String,
    version: String,
    protocol: u8,
    requires: Vec<String>,
    optional: Vec<String>,
}

pub(crate) fn describe() -> Value {
    let available = control::available();
    let mut operations = vec!["describe", "inspect", "preview", "verify", "grants", "status", "stop", "revoke", "purge"];
    if available {
        operations.push("start");
    }
    json!({
        "protocol": PROTOCOL, "stage": if available {"lifecycle-host"} else {"local-preview"}, "executes_code": available,
        "manifest_max_bytes": MAX_BYTES, "known_topics": TOPICS,
        "preview_topics": [LIFECYCLE], "persistent_grants": false,
        "operations": operations,
        "start_available": available, "isolation": control::isolation()
    })
}

fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && id.contains('.')
        && id.split('.').all(|part| {
            part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn valid_version(version: &str) -> bool {
    version.split('.').count() == 3
        && version.split('.').all(|n| {
            (n == "0" || !n.starts_with('0'))
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<u32>().is_ok()
        })
}

pub(crate) fn inspect(reader: impl Read) -> Result<Manifest> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, "Manifest exceeds 64 KiB");
    ensure!(
        bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{'),
        "Expected a manifest object"
    );
    let m: Manifest = serde_json::from_slice(&bytes).map_err(|_| {
        anyhow::anyhow!("Invalid manifest JSON or unexpected, missing or duplicate field")
    })?;
    ensure!(m.protocol == PROTOCOL, "Unsupported add-on protocol");
    ensure!(
        valid_id(&m.id) && valid_version(&m.version),
        "Invalid add-on ID or version"
    );
    let mut seen = std::collections::HashSet::new();
    for topic in m.requires.iter().chain(&m.optional) {
        ensure!(
            TOPICS.contains(&topic.as_str()) && seen.insert(topic),
            "Unknown or duplicate topic"
        );
    }
    Ok(m)
}

#[must_use]
const fn allow_preview(trusted: bool, requested: bool, unsupported_required: bool) -> bool {
    trusted && requested && !unsupported_required
}

pub(crate) fn preview(db: &Board, manifest: &Manifest) -> Result<Value> {
    let requested = manifest
        .requires
        .iter()
        .chain(&manifest.optional)
        .any(|t| t == LIFECYCLE);
    let unsupported = manifest.requires.iter().any(|t| t != LIFECYCLE);
    ensure!(
        allow_preview(home::trusted(db)?, requested, unsupported),
        "Preview requires board trust, a task.lifecycle request and no other required topic"
    );
    let counts = lifecycle_counts(db.conn())?;
    ensure!(home::trusted(db)?, "Board trust revoked");
    Ok(json!({
        "protocol": PROTOCOL, "stage": "local-preview", "granted": [LIFECYCLE],
        "persisted": false, "executed": false, "counts": counts
    }))
}

// Only fixed output keys and integer counts cross the boundary. Unknown states
// fail closed rather than disappearing from totals or becoming output keys.
fn lifecycle_counts(conn: &Connection) -> Result<std::collections::BTreeMap<&'static str, u64>> {
    let mut counts = ["queued", "starting", "running", "review", "failed", "done"]
        .map(|s| (s, 0u64))
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut stmt = conn.prepare("SELECT state, count(*) FROM tasks GROUP BY state")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let state: String = row.get(0)?;
        let count = counts
            .get_mut(state.as_str())
            .ok_or_else(|| anyhow::anyhow!("Unsupported task state"))?;
        *count = row.get(1)?;
    }
    Ok(counts)
}

#[cfg(kani)]
#[kani::proof]
fn preview_requires_all_conditions() {
    let (trusted, requested, unsupported) = (kani::any(), kani::any(), kani::any());
    let allowed = allow_preview(trusted, requested, unsupported);
    if !trusted || !requested || unsupported {
        assert!(!allowed);
    } else {
        assert!(allowed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_contract() -> Result<()> {
        let sample = include_str!("../docs/counter.json");
        let manifest = inspect(sample.as_bytes())?;
        assert_eq!(manifest.requires, vec![LIFECYCLE.to_owned()]);
        assert!(allow_preview(true, true, false));
        assert!(!allow_preview(false, true, false));
        assert!(!allow_preview(true, false, false));
        assert!(!allow_preview(true, true, true));
        for invalid in [
            r#"["example.counter","1.0.0",1,["task.lifecycle"],[]]"#.to_owned(),
            sample.replace("task.lifecycle", "account.read"),
            sample.replace("task.lifecycle", "task.lifecycle\",\"task.lifecycle"),
            sample.replacen('{', "{\"protocol\":1,", 1),
            sample.replacen('{', "{\"command\":\"ignored\",", 1),
            sample.replace("example.counter", "../counter"),
            " ".repeat(MAX_BYTES + 1),
        ] {
            assert!(inspect(invalid.as_bytes()).is_err());
        }
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "CREATE TABLE tasks(state TEXT, prompt TEXT);
            INSERT INTO tasks VALUES ('done','private'), ('done','secret'), ('review','hidden');",
        )?;
        assert_eq!(
            json!(lifecycle_counts(&conn)?),
            json!({
                "queued":0,"starting":0,"running":0,"review":1,"failed":0,"done":2
            })
        );
        Ok(())
    }
}
