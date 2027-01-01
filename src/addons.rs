//! Entomatica native Add-on System v2 facade.
//!
//! Protocol 2 replaces the sandboxed v1 counter host with a per-user local Add-on Bus,
//! explicit persistent per-capability grants, typed per-tier projections, and managed
//! native companion processes.

mod actions;
mod bus;
mod codec;
mod grants;
mod inspect;
mod manifest;
mod projection;
mod registry;
mod router;
mod shell_paths;
mod supervisor;

use anyhow::Result;
use serde_json::{json, Value};
use std::io::Read;
use std::path::Path;

pub(crate) const PROTOCOL: u8 = manifest::PROTOCOL;

pub(crate) fn describe() -> Value {
    let caps: Vec<Value> = manifest::Capability::ALL
        .iter()
        .map(|c| {
            json!({
                "id": c.as_str(),
                "tier": c.tier(),
                "stream": c.is_stream_topic(),
                "summary": c.summary()
            })
        })
        .collect();
    json!({
        "protocol": PROTOCOL,
        "stage": "native-v2",
        "manifest_max_bytes": manifest::MANIFEST_MAX_BYTES,
        "max_frame_bytes": codec::MAX_FRAME_BYTES,
        "platform_target": supervisor::platform_target(),
        "capabilities": caps,
        "operations": [
            "describe", "inspect", "list", "install", "link", "enable", "disable",
            "start", "stop", "grants", "status", "revoke", "purge-data",
            "uninstall", "bus"
        ]
    })
}

pub(crate) fn inspect_manifest(reader: impl Read) -> Result<Value> {
    let mut bytes = Vec::new();
    reader
        .take((manifest::MANIFEST_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    let m = manifest::parse_manifest(&bytes)?;
    Ok(serde_json::to_value(m)?)
}

pub(crate) fn list() -> Result<Value> {
    registry::list()
}

pub(crate) fn install(dir: &Path) -> Result<Value> {
    let out = registry::install(dir)?;
    if let Some(id) = out.get("id").and_then(Value::as_str) {
        let _ = bus::notify_reload_via_control(id, "updated");
    }
    Ok(out)
}

pub(crate) fn link(dir: &Path) -> Result<Value> {
    let out = registry::link(dir)?;
    if let Some(id) = out.get("id").and_then(Value::as_str) {
        let _ = bus::notify_reload_via_control(id, "updated");
    }
    Ok(out)
}

pub(crate) fn enable(
    id: &str,
    caps: &[String],
    all_boards: bool,
    board_id: Option<&str>,
    auto_start: bool,
    retention: Option<&str>,
) -> Result<Value> {
    let out = registry::enable(id, caps, all_boards, board_id, auto_start, retention)?;
    let _ = bus::notify_reload_via_control(id, "updated");
    Ok(out)
}

pub(crate) fn disable(id: &str) -> Result<Value> {
    let out = registry::disable(id)?;
    let _ = bus::notify_reload_via_control(id, "disabled");
    let _ = supervisor::stop_managed(id);
    Ok(out)
}

pub(crate) fn start(id: &str) -> Result<Value> {
    supervisor::start_managed(id)
}

pub(crate) fn stop(id: &str) -> Result<Value> {
    let _ = bus::notify_reload_via_control(id, "stop");
    supervisor::stop_managed(id)
}

pub(crate) fn grants(id: Option<&str>) -> Result<Value> {
    registry::grants(id)
}

pub(crate) fn status(id: Option<&str>) -> Result<Value> {
    supervisor::status(id)
}

pub(crate) fn revoke(id: &str) -> Result<Value> {
    let out = registry::revoke(id)?;
    let _ = bus::notify_reload_via_control(id, "revoked");
    let _ = supervisor::stop_managed(id);
    Ok(out)
}

pub(crate) fn purge_data(id: &str) -> Result<Value> {
    registry::purge_data(id)
}

pub(crate) fn uninstall(id: &str, delete_data: bool) -> Result<Value> {
    let _ = bus::notify_reload_via_control(id, "revoked");
    let _ = supervisor::stop_managed(id);
    registry::uninstall(id, delete_data)
}

pub(crate) fn serve_bus() -> Result<Value> {
    bus::serve_bus()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::projection::Op;
    use crate::addons::router::StreamEvent;
    use crate::board::{Board, Endpoint};
    use crate::home;
    use crate::wire::{self, Link};
    use interprocess::local_socket::prelude::*;
    use std::io::Write;
    use std::time::Duration;

    fn send_rpc(link: &mut Link, req: &Value) -> Result<Value> {
        let frame = codec::encode(req)?;
        link.send.write_all(&frame)?;
        link.send.flush()?;
        let raw = codec::read_frame(&mut link.recv)?;
        codec::decode(&raw)
    }

    fn read_next(link: &mut Link) -> Result<Value> {
        let raw = codec::read_frame(&mut link.recv)?;
        codec::decode(&raw)
    }

    #[test]
    fn bus_v2_end_to_end_auth_stream_tier1_isolation_and_revoke() -> Result<()> {
        let _guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        let prev_task = std::env::var_os("ENTOMATICA_TASK");
        let tmp_home = tempfile::tempdir()?;
        let tmp_proj = tempfile::tempdir()?;
        let home_dir = tmp_home.path().canonicalize()?;
        let proj_dir = tmp_proj.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home_dir);
        std::env::remove_var("ENTOMATICA_TASK");

        let result = (|| -> Result<()> {
            // No bus.json present -> stop_via_control returns Ok(false).
            assert!(!bus::stop_via_control()?);

            // Create and trust a disposable board with one task.
            Board::init(&proj_dir, 2)?;
            let board = Board::open(&proj_dir)?;
            home::trust(&board)?;
            let board_id = board.pref("board")?.expect("board id");
            board.conn().execute(
                "INSERT INTO tasks(title, prompt, state, provider, model, attempt, isolated, place, attention, line, created, updated, needs, reports) \
                 VALUES ('Secret title', 'Secret prompt', 'running', 'claude', 'opus', 1, 0, 'panel', 'working', 'private', unixepoch(), unixepoch(), '', 0)",
                [],
            )?;

            // Install a Tier-1-only test add-on bundle.
            let bundle = tempfile::tempdir()?;
            let manifest_json = json!({
                "schema": 2,
                "id": "example.telemetry-probe",
                "name": "Telemetry Probe",
                "version": "0.1.0",
                "description": "End-to-end bus test add-on",
                "publisher": { "name": "Test Publisher", "ed25519": null },
                "mode": "companion",
                "requires": ["telemetry.lifecycle"],
                "optional": ["board.tasks"],
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            });
            std::fs::write(
                bundle.path().join("manifest.json"),
                serde_json::to_vec_pretty(&manifest_json)?,
            )?;

            let installed = install(bundle.path())?;
            assert_eq!(installed["enabled"], false);
            assert_eq!(installed["unsigned"], true);

            // Grant ONLY Tier-1 telemetry.lifecycle on this single trusted board (NOT board.tasks).
            let enabled = enable(
                "example.telemetry-probe",
                &["telemetry.lifecycle".to_owned()],
                false,
                Some(&board_id),
                false,
                Some("volatile"),
            )?;
            assert_eq!(enabled["enabled"], true);
            let epoch = enabled["grant_epoch"].as_u64().expect("epoch");

            let ep = Endpoint {
                name: format!("entomatica-bus-test-{}.sock", wire::secret()?),
                token: crate::util::hash::random_hex(32)?,
            };
            let mut server = bus::BusServer::start(Endpoint {
                name: ep.name.clone(),
                token: ep.token.clone(),
            })?;
            assert_eq!(server.endpoint().name, ep.name);
            assert!(!server.has_subscribers());

            // 1. Reject protocol 1 with unsupported_version.
            {
                let s = wire::connect(&ep)?;
                let _ = s.set_recv_timeout(Some(Duration::from_secs(5)));
                let mut l = Link::new(s);
                let resp = send_rpc(
                    &mut l,
                    &json!({
                        "id": "h1",
                        "method": "hello",
                        "params": { "protocol": 1, "token": ep.token, "addon_id": "example.telemetry-probe", "version": "0.1.0", "mode": "companion", "nonce": "n1" }
                    }),
                )?;
                assert_eq!(resp["error"]["code"], "unsupported_version");
            }

            // 2. Reject bad token with unauthorized.
            {
                let s = wire::connect(&ep)?;
                let _ = s.set_recv_timeout(Some(Duration::from_secs(5)));
                let mut l = Link::new(s);
                let resp = send_rpc(
                    &mut l,
                    &json!({
                        "id": "h2",
                        "method": "hello",
                        "params": { "protocol": 2, "token": "wrong", "addon_id": "example.telemetry-probe", "version": "0.1.0", "mode": "companion", "nonce": "n2" }
                    }),
                )?;
                assert_eq!(resp["error"]["code"], "unauthorized");
            }

            // 3. Valid hello handshake.
            let stream = wire::connect(&ep)?;
            let _ = stream.set_recv_timeout(Some(Duration::from_secs(5)));
            let mut link = Link::new(stream);
            let hello_ok = send_rpc(
                &mut link,
                &json!({
                    "id": "h3",
                    "method": "hello",
                    "params": { "protocol": 2, "token": ep.token, "addon_id": "example.telemetry-probe", "version": "0.1.0", "mode": "companion", "nonce": "n3" }
                }),
            )?;
            assert_eq!(hello_ok["result"]["protocol"], 2);
            assert_eq!(hello_ok["result"]["nonce"], "n3");
            assert_eq!(hello_ok["result"]["grant_epoch"], epoch);
            assert_eq!(server.active_clients(), 1);

            // 4. boards.list returns only the scoped trusted board.
            let boards = send_rpc(&mut link, &json!({ "id": "b1", "method": "boards.list", "params": {} }))?;
            assert_eq!(boards["result"]["boards"].as_array().map(Vec::len), Some(1));
            assert_eq!(boards["result"]["boards"][0]["board_id"], board_id);

            // `active` is true only while a window holds the board or a task is really running on it.
            let mut active = || -> Result<Value> {
                let r = send_rpc(&mut link, &json!({ "id": "b2", "method": "boards.list", "params": {} }))?;
                Ok(r["result"]["boards"][0]["active"].clone())
            };
            assert_eq!(active()?, false, "a running row whose program is gone is not work");
            let (one, two) = (board.hold_window()?, board.hold_window()?);
            assert_eq!(active()?, true);
            drop(one);
            assert_eq!(active()?, true, "a second window still shows it");
            drop(two);
            assert_eq!(active()?, false);
            let session = std::fs::File::create(proj_dir.join(".entomatica").join("task-1.lock"))?;
            session.lock()?;
            assert_eq!(active()?, true, "a session runs on without a window");
            drop(session);
            board.conn().execute("UPDATE tasks SET provider='antigravity' WHERE id=1", [])?;
            assert_eq!(board.snapshot_readonly()?.occupied, 1);
            assert_eq!(active()?, false, "an interrupted task keeps its slot, and nothing runs");
            board.conn().execute("UPDATE tasks SET provider='claude' WHERE id=1", [])?;
            let format: i64 = board.conn().query_row("PRAGMA user_version", [], |r| r.get(0))?;
            board.conn().execute_batch("PRAGMA user_version=1")?;
            assert_eq!(active()?, false, "a closed board in an older format is still closed");
            let window = board.hold_window()?;
            assert_eq!(active()?, true);
            drop(window);
            board.conn().execute_batch(&format!("PRAGMA user_version={format}"))?;

            // 5. Subscribe rejects ungranted Tier-2 topic, accepts Tier-1 topic.
            let denied = send_rpc(
                &mut link,
                &json!({
                    "id": "s0",
                    "method": "subscribe",
                    "params": { "board_id": board_id, "topics": ["board.tasks"] }
                }),
            )?;
            assert_eq!(denied["error"]["code"], "denied");

            let sub = send_rpc(
                &mut link,
                &json!({
                    "id": "s1",
                    "method": "subscribe",
                    "params": { "board_id": board_id, "topics": ["telemetry.lifecycle"] }
                }),
            )?;
            let stream_id = sub["result"]["stream"].as_str().expect("stream id").to_owned();
            assert!(server.has_subscribers());

            // 6. Snapshot returns safe Tier-1 record with zero secret text.
            let snap = send_rpc(
                &mut link,
                &json!({
                    "id": "sn1",
                    "method": "snapshot",
                    "params": { "board_id": board_id, "topic": "telemetry.lifecycle", "limit": 50 }
                }),
            )?;
            let snap_text = snap.to_string();
            assert!(!snap_text.contains("Secret title"));
            assert!(!snap_text.contains("Secret prompt"));
            assert_eq!(snap["result"]["records"].as_array().map(Vec::len), Some(1));

            // 7. Poisoned Tier-2 event pushed to Tier-1 topic MUST be blocked.
            server.publish_event(&StreamEvent {
                board_id: board_id.clone(),
                topic: manifest::Capability::TelemetryLifecycle,
                op: Op::Upsert,
                revision: 2,
                coalesce_key: None,
                record: json!({
                    "task_id": "t_bad",
                    "title": "MUST NOT LEAK",
                    "prompt": "TOP SECRET"
                }),
            });

            // 8. Valid upsert + delete events are delivered in order.
            server.publish_event(&StreamEvent {
                board_id: board_id.clone(),
                topic: manifest::Capability::TelemetryLifecycle,
                op: Op::Upsert,
                revision: 2,
                coalesce_key: None,
                record: json!({
                    "task_id": "t_ok",
                    "event_id": "e_1",
                    "revision": 2,
                    "state": "done",
                    "elapsed_ms": 120
                }),
            });
            server.publish_event(&StreamEvent {
                board_id: board_id.clone(),
                topic: manifest::Capability::TelemetryLifecycle,
                op: Op::Delete,
                revision: 3,
                coalesce_key: None,
                record: json!({
                    "task_id": "t_ok",
                    "event_id": "e_1",
                    "revision": 3
                }),
            });

            let ev1 = read_next(&mut link)?;
            assert_eq!(ev1["method"], "event");
            assert_eq!(ev1["params"]["op"], "upsert");
            assert_eq!(ev1["params"]["seq"], 1);
            assert!(!ev1.to_string().contains("MUST NOT LEAK"));

            let ev2 = read_next(&mut link)?;
            assert_eq!(ev2["method"], "event");
            assert_eq!(ev2["params"]["op"], "delete");
            assert_eq!(ev2["params"]["seq"], 2);

            // 9. ack advances contiguous cursor.
            let ack = send_rpc(
                &mut link,
                &json!({ "id": "a1", "method": "ack", "params": { "stream": stream_id, "seq": 2 } }),
            )?;
            assert!(ack["result"]["cursor"].is_string());

            // 10. Revoke bumps epoch and sends grants.changed notification.
            let revoked = registry::revoke("example.telemetry-probe")?;
            let new_epoch = revoked["grant_epoch"].as_u64().expect("new epoch");
            assert!(new_epoch > epoch);
            server.notify_grants_changed("example.telemetry-probe", new_epoch, "revoked");
            let changed = read_next(&mut link)?;
            assert_eq!(changed["method"], "grants.changed");
            assert_eq!(changed["params"]["reason"], "revoked");
            assert_eq!(changed["params"]["grant_epoch"], new_epoch);

            // 11. Control shutdown stops bus cleanly.
            assert!(server.is_running());
            server.shutdown();
            assert!(!server.is_running());
            Ok(())
        })();

        match prev_home {
            Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
            None => std::env::remove_var("ENTOMATICA_HOME"),
        }
        match prev_task {
            Some(v) => std::env::set_var("ENTOMATICA_TASK", v),
            None => std::env::remove_var("ENTOMATICA_TASK"),
        }
        result
    }
}
