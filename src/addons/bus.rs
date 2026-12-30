//! Per-user Add-on Bus v2 IPC server reusing `crate::wire` ACLs and framing.
//!
//! Zero idle polling: `procs`, `agents`, and `measurement` are only read on demand (or when
//! explicitly published), never on a background timer when no subscriber asks for them.

use super::actions;
use super::codec;
use super::grants::{self, BoardScope, GrantRecord};
use super::inspect;
use super::manifest::{self, Capability, Manifest, PROTOCOL};
use super::projection::{self, ScopeMapper};
use super::registry;
use super::router::{Router, StreamEvent};
use crate::agents;
use crate::board::{Board, Endpoint};
use crate::home;
use crate::measurement;
use crate::procs;
use crate::util::{fsx, hash, path};
use crate::vault::redact_display;
use crate::wire::{self, Link, Pipe};
use anyhow::{anyhow, ensure, Context, Result};
use interprocess::local_socket::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs::TryLockError;
#[cfg(unix)]
use std::io::BufRead;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const CONTROL_ID: &str = "entomatica.control";
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_OUTBOX_FRAMES: usize = 256;
const MAX_OUTBOX_BYTES: usize = 4 * 1024 * 1024;
const HEALTH_TICK: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct BusInfo {
    pub(crate) v: u8,
    pub(crate) endpoint: String,
    pub(crate) pid: u32,
    #[serde(default)]
    pub(crate) process_start: Option<u64>,
    pub(crate) token: String,
}

pub(crate) fn bus_file() -> Result<PathBuf> {
    Ok(registry::addons_dir()?.join("bus.json"))
}

fn acquire_bus_lock() -> Result<std::fs::File> {
    let lock_path = registry::addons_dir()?.join("bus.lock");
    ensure!(
        !path::is_symlink_or_reparse(&lock_path),
        "Refusing to use symlinked bus.lock"
    );
    let file = fsx::open_private_options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            anyhow::bail!("Another Entomatica Add-on Bus instance is already running")
        }
        Err(TryLockError::Error(err)) => Err(err).context("locking bus.lock"),
    }
}

pub(crate) fn read_bus_file() -> Result<Option<BusInfo>> {
    let f = bus_file()?;
    if !f.exists() {
        return Ok(None);
    }
    ensure!(!path::is_symlink_or_reparse(&f), "Refusing to read symlinked bus.json");
    let info: BusInfo = match fsx::read_json_or_default(&f) {
        Ok(i) => i,
        Err(_) => return Ok(None),
    };
    if info.v != PROTOCOL || info.pid <= 1 || info.endpoint.is_empty() || info.token.is_empty() {
        return Ok(None);
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        let Some(actual_start) = crate::program::process_start(info.pid) else {
            return Ok(None);
        };
        if let Some(expected_start) = info.process_start {
            if actual_start != expected_start {
                return Ok(None);
            }
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let Ok(p) = libc::pid_t::try_from(info.pid) else {
            return Ok(None);
        };
        // SAFETY: signal 0 probes existence only.
        let alive = unsafe {
            libc::kill(p, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        };
        if !alive {
            return Ok(None);
        }
    }
    #[cfg(unix)]
    if info.endpoint.starts_with('/') && !std::path::Path::new(&info.endpoint).exists() {
        return Ok(None);
    }
    Ok(Some(info))
}

fn write_bus_file(info: &BusInfo) -> Result<()> {
    let f = bus_file()?;
    ensure!(!path::is_symlink_or_reparse(&f), "Refusing to overwrite symlinked bus.json");
    fsx::write_json_atomic_private(&f, info, true)
}

fn remove_bus_file(expected_pid: u32) {
    let Ok(f) = bus_file() else {
        return;
    };
    if !f.exists() || path::is_symlink_or_reparse(&f) {
        return;
    }
    // Read bus.json directly rather than via read_bus_file() so cleanup still deletes the file
    // even if the Unix socket file was already unlinked by server.shutdown().
    if let Ok(cur) = fsx::read_json_or_default::<BusInfo>(&f) {
        if cur.pid == expected_pid {
            let _ = fsx::remove_if_exists(&f);
        }
    }
}

pub(crate) fn make_endpoint() -> Result<Endpoint> {
    let token = hash::random_hex(32)?;
    #[cfg(all(unix, not(test)))]
    {
        let tag = wire::secret()?;
        let file_name = format!("bus-{}.sock", &tag[..16]);
        let dir = wire::private_socket_dir(registry::addons_dir().ok(), &file_name)?;
        wire::sweep_stale_sockets(&dir, "bus-");
        Ok(Endpoint {
            name: dir.join(file_name).to_string_lossy().into_owned(),
            token,
        })
    }
    #[cfg(any(windows, all(unix, test)))]
    {
        Ok(Endpoint {
            name: format!("entomatica-bus-{}.sock", wire::secret()?),
            token,
        })
    }
}

#[derive(Default)]
struct OutboxState {
    queue: VecDeque<Vec<u8>>,
    bytes: usize,
    closing: bool,
}

struct ClientSession {
    addon_id: String,
    manifest: Manifest,
    grant: Mutex<GrantRecord>,
    router: Mutex<Router>,
    send: Mutex<Pipe>,
    #[cfg_attr(not(unix), allow(dead_code))]
    pipe: Pipe,
    outbox: (Mutex<OutboxState>, Condvar),
    salts: Mutex<HashMap<String, [u8; 16]>>,
    accepted: AtomicU64,
    last_error: Mutex<Option<String>>,
    closed: AtomicBool,
}

impl ClientSession {
    fn write_frame_direct(&self, bytes: &[u8]) -> Result<()> {
        let mut guard = self.send.lock().map_err(|_| anyhow!("unavailable"))?;
        guard.write_all(bytes).map_err(|_| anyhow!("unavailable"))?;
        guard.flush().map_err(|_| anyhow!("unavailable"))?;
        Ok(())
    }

    fn send_frame(&self, frame: Vec<u8>) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(anyhow!("unavailable"));
        }
        let overflow = {
            let mut q = self.outbox.0.lock().map_err(|_| anyhow!("unavailable"))?;
            if q.closing {
                return Err(anyhow!("unavailable"));
            }
            if q.queue.len() >= MAX_OUTBOX_FRAMES
                || q.bytes.saturating_add(frame.len()) > MAX_OUTBOX_BYTES
            {
                q.queue.clear();
                q.bytes = 0;
                q.closing = true;
                true
            } else {
                q.bytes = q.bytes.saturating_add(frame.len());
                q.queue.push_back(frame);
                false
            }
        };
        if overflow {
            self.close();
            return Err(anyhow!("unavailable"));
        }
        self.outbox.1.notify_one();
        Ok(())
    }

    fn close_with_json(&self, val: &Value) {
        let Ok(frame) = codec::encode(val) else {
            self.close();
            return;
        };
        let immediate_close = {
            let Ok(mut q) = self.outbox.0.lock() else {
                self.close();
                return;
            };
            if self.closed.load(Ordering::Acquire) || q.closing {
                true
            } else {
                q.closing = true;
                // Only enqueue the final frame when the client is not already backlogged.
                // A stalled client with pending queued frames is closed immediately so
                // shutdown/revocation never waits behind a full socket buffer.
                if q.queue.is_empty() && frame.len() <= MAX_OUTBOX_BYTES {
                    q.bytes = q.bytes.saturating_add(frame.len());
                    q.queue.push_back(frame);
                    false
                } else {
                    q.queue.clear();
                    q.bytes = 0;
                    true
                }
            }
        };
        self.outbox.1.notify_all();
        if immediate_close {
            self.close();
        }
    }

    #[cfg(unix)]
    fn run_writer(self: Arc<Self>) {
        loop {
            let next = {
                let Ok(mut q) = self.outbox.0.lock() else {
                    break;
                };
                loop {
                    if let Some(frame) = q.queue.pop_front() {
                        q.bytes = q.bytes.saturating_sub(frame.len());
                        break Some(frame);
                    }
                    if q.closing || self.closed.load(Ordering::Acquire) {
                        break None;
                    }
                    let Ok(guard) = self.outbox.1.wait(q) else {
                        return;
                    };
                    q = guard;
                }
            };
            let Some(frame) = next else {
                break;
            };
            if self.write_frame_direct(&frame).is_err() {
                break;
            }
        }
        self.close();
    }

    #[cfg(windows)]
    fn drain_outbox(&self) -> Result<()> {
        let (pending, closing) = {
            let mut q = self.outbox.0.lock().map_err(|_| anyhow!("unavailable"))?;
            let items = std::mem::take(&mut q.queue);
            q.bytes = 0;
            (items, q.closing)
        };
        for frame in pending {
            self.write_frame_direct(&frame)?;
        }
        if closing {
            self.close();
        }
        Ok(())
    }

    fn send_json(&self, val: &Value) -> Result<()> {
        let frame = codec::encode(val)?;
        self.send_frame(frame)
    }

    fn flush_outbound(&self) -> Result<()> {
        loop {
            let next = self
                .router
                .lock()
                .map_err(|_| anyhow!("unavailable"))?
                .poll_outbound();
            match next {
                Some(frame) => self.send_frame(frame)?,
                None => break,
            }
        }
        Ok(())
    }

    fn refresh_grant(&self) -> GrantRecord {
        if let Ok((_, _, fresh)) = registry::load_installed(&self.addon_id) {
            if let Ok(mut g) = self.grant.lock() {
                *g = fresh.clone();
            }
            return fresh;
        }
        self.grant
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| GrantRecord {
                addon_id: self.addon_id.clone(),
                manifest_digest: String::new(),
                publisher_key: None,
                grant_epoch: 0,
                enabled: false,
                auto_start: false,
                granted: Vec::new(),
                board_scope: BoardScope::Specific(Vec::new()),
                retention: "volatile".to_owned(),
            })
    }

    fn salt_for(&self, board_id: &str) -> [u8; 16] {
        if let Ok(mut map) = self.salts.lock() {
            if let Some(&s) = map.get(board_id) {
                return s;
            }
            let mut salt = [0u8; 16];
            let _ = getrandom::fill(&mut salt);
            map.insert(board_id.to_owned(), salt);
            return salt;
        }
        [0u8; 16]
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        if let Ok(mut q) = self.outbox.0.lock() {
            q.closing = true;
            q.queue.clear();
            q.bytes = 0;
        }
        self.outbox.1.notify_all();
        #[cfg(unix)]
        wire::shutdown_pipe(&self.pipe);
    }
}

struct BusState {
    running: AtomicBool,
    endpoint: Endpoint,
    clients: Mutex<Vec<Arc<ClientSession>>>,
}

impl BusState {
    fn wake_accept(&self) {
        let _ = wire::connect(&self.endpoint);
    }

    fn stop_all(&self) {
        self.running.store(false, Ordering::Release);
        // Drain client list before any outbound signaling so `self.clients` is never held across I/O.
        let snapshot: Vec<Arc<ClientSession>> = self
            .clients
            .lock()
            .map(|mut list| list.drain(..).collect())
            .unwrap_or_default();
        let shutdown = json!({
            "method": "shutdown",
            "params": { "reason": "host_exit" }
        });
        for c in snapshot {
            c.close_with_json(&shutdown);
        }
        self.wake_accept();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn publish_event(&self, ev: &StreamEvent) {
        // Hard Tier-1 zero-leakage gate: never push any Tier-2 field on a Tier-1 topic.
        if ev.topic.tier() == 1 && !projection::is_tier1_safe_record(ev.topic, &ev.record) {
            return;
        }
        let snapshot: Vec<Arc<ClientSession>> = self
            .clients
            .lock()
            .map(|list| list.iter().filter(|c| !c.closed.load(Ordering::Acquire)).cloned().collect())
            .unwrap_or_default();

        for client in snapshot {
            let grant = client.refresh_grant();
            let epoch = client
                .router
                .lock()
                .map(|r| r.grant_epoch())
                .unwrap_or(0);
            if !grants::check_grant(&grant, &client.manifest, epoch, ev.topic, Some(&ev.board_id), true) {
                continue;
            }
            let pushed = {
                let Ok(mut router) = client.router.lock() else {
                    continue;
                };
                let interested = router.subscribed_topics().into_iter().any(|(b, t)| {
                    t == ev.topic && (b == "*" || b == ev.board_id)
                });
                if !interested {
                    continue;
                }
                router.push_event(ev).is_ok()
            };
            if pushed && client.flush_outbound().is_err() {
                client.close();
            }
        }
    }

    fn notify_grants_changed(&self, addon_id: &str, new_epoch: u64, reason: &str) {
        let targets: Vec<Arc<ClientSession>> = self
            .clients
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|c| c.addon_id == addon_id && !c.closed.load(Ordering::Acquire))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let fresh_opt = registry::load_installed(addon_id).ok().map(|(_, _, g)| g);
        for client in targets {
            if let Ok(mut router) = client.router.lock() {
                router.bump_epoch(new_epoch);
            }
            if let Ok(mut salts) = client.salts.lock() {
                salts.clear();
            }
            let (effective, scope) = match &fresh_opt {
                Some(g) if reason != "revoked" && g.enabled => {
                    if let Ok(mut cur) = client.grant.lock() {
                        *cur = g.clone();
                    }
                    (effective_grants(&client.manifest, g), g.board_scope.clone())
                }
                _ => (Vec::new(), BoardScope::Specific(Vec::new())),
            };
            let notice = json!({
                "method": "grants.changed",
                "params": {
                    "grant_epoch": new_epoch,
                    "effective_grants": effective,
                    "board_scope": scope,
                    "reason": reason
                }
            });
            if reason == "revoked" || reason == "disabled" {
                client.close_with_json(&notice);
            } else if client.send_json(&notice).is_err() {
                client.close();
            }
        }
    }

    fn remove_client(&self, target: &Arc<ClientSession>) {
        if let Ok(mut list) = self.clients.lock() {
            list.retain(|c| !Arc::ptr_eq(c, target));
        }
    }
}

pub(crate) struct BusServer {
    state: Arc<BusState>,
    accept_thread: Option<JoinHandle<()>>,
}

impl BusServer {
    pub(crate) fn start(endpoint: Endpoint) -> Result<Self> {
        let listener = wire::listen(&endpoint)?;
        let state = Arc::new(BusState {
            running: AtomicBool::new(true),
            endpoint,
            clients: Mutex::new(Vec::new()),
        });
        let accept_state = Arc::clone(&state);
        let accept_thread = thread::spawn(move || {
            for incoming in listener.incoming() {
                if !accept_state.running.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = incoming else {
                    continue;
                };
                if wire::verify_peer(&stream).is_err() {
                    continue;
                }
                let st = Arc::clone(&accept_state);
                thread::spawn(move || {
                    let _ = handle_connection(st, stream);
                });
            }
        });
        Ok(Self {
            state,
            accept_thread: Some(accept_thread),
        })
    }

    #[cfg(test)]
    pub(crate) fn endpoint(&self) -> &Endpoint {
        &self.state.endpoint
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn publish_event(&self, ev: &StreamEvent) {
        self.state.publish_event(ev);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn notify_grants_changed(&self, addon_id: &str, new_epoch: u64, reason: &str) {
        self.state.notify_grants_changed(addon_id, new_epoch, reason);
    }

    #[cfg(test)]
    pub(crate) fn active_clients(&self) -> usize {
        self.state.clients.lock().map(|l| l.len()).unwrap_or(0)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn has_subscribers(&self) -> bool {
        self.state.clients.lock().is_ok_and(|list| {
            list.iter().any(|c| {
                c.router
                    .lock()
                    .is_ok_and(|r| r.active_streams() > 0)
            })
        })
    }

    pub(crate) fn is_running(&self) -> bool {
        self.state.running.load(Ordering::Acquire)
    }

    pub(crate) fn shutdown(&mut self) {
        self.state.stop_all();
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
        wire::cleanup_endpoint(&self.state.endpoint);
    }
}

impl Drop for BusServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn reply_ok(id: &Value, result: Value) -> Value {
    json!({ "id": id, "result": result })
}

fn reply_err(id: &Value, code: &str, retryable: bool, detail: &str) -> Value {
    json!({
        "id": id,
        "error": {
            "code": code,
            "retryable": retryable,
            "detail": detail
        }
    })
}

fn write_link_json(link: &mut Link, val: &Value) -> Result<()> {
    let frame = codec::encode(val)?;
    link.send.write_all(&frame)?;
    link.send.flush()?;
    Ok(())
}

fn effective_grants(manifest: &Manifest, grant: &GrantRecord) -> Vec<Capability> {
    if !grant.enabled {
        return Vec::new();
    }
    grant
        .granted
        .iter()
        .copied()
        .filter(|c| manifest.requires.contains(c) || manifest.optional.contains(c))
        .collect()
}

fn visible_boards(manifest: &Manifest, grant: &GrantRecord, epoch: u64) -> Result<Vec<(String, PathBuf)>> {
    let trusted = home::list_trusted_boards()?;
    let multi = grants::check_grant(grant, manifest, epoch, Capability::BoardMulti, None, true)
        && matches!(grant.board_scope, BoardScope::All);
    if multi {
        return Ok(trusted);
    }
    Ok(trusted
        .into_iter()
        .filter(|(bid, _)| match &grant.board_scope {
            BoardScope::All => false,
            BoardScope::Specific(ids) => ids.iter().any(|x| x == bid),
        })
        .collect())
}

fn board_summaries(manifest: &Manifest, grant: &GrantRecord, epoch: u64) -> Result<Vec<Value>> {
    let list = visible_boards(manifest, grant, epoch)?;
    let mut out = Vec::with_capacity(list.len());
    for (board_id, project_path) in list {
        let name = project_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("board")
            .to_owned();
        let task_count = Board::open_readonly(&project_path)
            .ok()
            .and_then(|b| {
                b.conn()
                    .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, u64>(0))
                    .ok()
            })
            .unwrap_or(0);
        out.push(json!({
            "board_id": board_id,
            "name": name,
            "path_label": name,
            "active": true,
            "trusted": true,
            "task_count": task_count
        }));
    }
    Ok(out)
}

fn trusted_board_path(board_id: &str) -> Result<PathBuf> {
    home::list_trusted_boards()?
        .into_iter()
        .find(|(id, _)| id == board_id)
        .map(|(_, p)| p)
        .with_context(|| format!("Board {board_id} is not trusted or not found"))
}

fn read_hello_frame(stream: &interprocess::local_socket::Stream) -> Result<Vec<u8>> {
    let mut reader = stream;
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        if buf.len() >= codec::MAX_FRAME_BYTES {
            anyhow::bail!("overflow");
        }
        let n = reader.read(&mut byte).map_err(|_| anyhow!("unavailable"))?;
        if n == 0 {
            anyhow::bail!("unavailable");
        }
        buf.push(byte[0]);
        if byte[0] == b'\n' {
            return Ok(buf);
        }
    }
}

fn write_stream_json(mut stream: &interprocess::local_socket::Stream, val: &Value) -> Result<()> {
    let frame = codec::encode(val)?;
    stream.write_all(&frame)?;
    stream.flush()?;
    Ok(())
}

#[cfg(unix)]
enum FrameRead {
    Frame(Vec<u8>),
    Overflow,
    Eof,
}

#[cfg(unix)]
fn read_client_frame(reader: &mut impl BufRead) -> FrameRead {
    let mut frame = Vec::new();
    let limit = (codec::MAX_FRAME_BYTES + 1) as u64;
    match reader.take(limit).read_until(b'\n', &mut frame) {
        Ok(0) => FrameRead::Eof,
        Ok(_) => {
            if frame.len() > codec::MAX_FRAME_BYTES
                || (frame.len() == codec::MAX_FRAME_BYTES && frame.last() != Some(&b'\n'))
            {
                FrameRead::Overflow
            } else if frame.last() != Some(&b'\n') {
                FrameRead::Eof
            } else {
                FrameRead::Frame(frame)
            }
        }
        Err(_) => FrameRead::Eof,
    }
}

fn handle_connection(state: Arc<BusState>, stream: interprocess::local_socket::Stream) -> Result<()> {
    let _ = stream.set_recv_timeout(Some(HELLO_TIMEOUT));
    let _ = stream.set_send_timeout(Some(HELLO_TIMEOUT));

    let first_raw = match read_hello_frame(&stream) {
        Ok(b) => b,
        Err(e) => {
            if e.to_string().contains("overflow") {
                let _ = write_stream_json(
                    &stream,
                    &reply_err(&Value::Null, "overflow", false, "Frame exceeds 256 KiB"),
                );
            }
            return Ok(());
        }
    };
    let hello = match codec::decode(&first_raw) {
        Ok(v) => v,
        Err(_) => {
            let _ = write_stream_json(&stream, &reply_err(&Value::Null, "invalid_request", false, "Invalid hello frame"));
            return Ok(());
        }
    };
    let req_id = hello.get("id").cloned().unwrap_or(Value::Null);
    if hello.get("method").and_then(Value::as_str) != Some("hello") {
        let _ = write_stream_json(&stream, &reply_err(&req_id, "invalid_request", false, "Expected hello first"));
        return Ok(());
    }
    let params = hello.get("params").unwrap_or(&Value::Null);
    let proto = params.get("protocol").and_then(Value::as_u64).unwrap_or(0);
    if proto != u64::from(PROTOCOL) {
        let _ = write_stream_json(&stream, &reply_err(&req_id, "unsupported_version", false, "Protocol version 2 required"));
        return Ok(());
    }
    let token = params.get("token").and_then(Value::as_str).unwrap_or("");
    if !wire::ct_eq(token.as_bytes(), state.endpoint.token.as_bytes()) {
        let _ = write_stream_json(&stream, &reply_err(&req_id, "unauthorized", false, "Invalid bus token"));
        return Ok(());
    }
    let addon_id = params.get("addon_id").and_then(Value::as_str).unwrap_or("");
    let nonce = params.get("nonce").cloned().unwrap_or(Value::Null);

    // Control channel for clean `stop` and live `grants.changed` reload notifications.
    if addon_id == CONTROL_ID {
        write_stream_json(
            &stream,
            &reply_ok(
                &req_id,
                json!({
                    "protocol": PROTOCOL,
                    "nonce": nonce,
                    "host_version": env!("CARGO_PKG_VERSION"),
                    "control": true
                }),
            ),
        )?;
        let _ = stream.set_recv_timeout(None);
        let _ = stream.set_send_timeout(Some(HELLO_TIMEOUT));
        let mut link = Link::new(stream);
        handle_control_loop(&state, &mut link);
        return Ok(());
    }

    if !manifest::valid_id(addon_id) {
        let _ = write_stream_json(&stream, &reply_err(&req_id, "invalid_request", false, "Invalid addon_id"));
        return Ok(());
    }
    let (entry, manifest, grant) = match registry::load_installed(addon_id) {
        Ok(triple) => triple,
        Err(_) => {
            let _ = write_stream_json(&stream, &reply_err(&req_id, "not_found", false, "Add-on not installed"));
            return Ok(());
        }
    };
    if !entry.enabled || !grant.enabled {
        let _ = write_stream_json(&stream, &reply_err(&req_id, "revoked", false, "Add-on is disabled or revoked"));
        return Ok(());
    }

    let data_dir = home::addons_data_dir(addon_id)?;
    let epoch = grant.grant_epoch;
    let eff = effective_grants(&manifest, &grant);
    let boards = board_summaries(&manifest, &grant, epoch).unwrap_or_default();

    let board_scope = grant.board_scope.clone();
    let retention = grant.retention.clone();
    let hello_reply = reply_ok(
        &req_id,
        json!({
            "protocol": PROTOCOL,
            "nonce": nonce,
            "host_version": env!("CARGO_PKG_VERSION"),
            "grant_epoch": epoch,
            "effective_grants": eff,
            "board_scope": board_scope,
            "data_dir": data_dir.to_string_lossy(),
            "retention": retention,
            "boards": boards,
            "ui_host": "vscode"
        }),
    );

    let _ = stream.set_recv_timeout(None);
    #[cfg(unix)]
    let _ = stream.set_send_timeout(Some(WRITE_TIMEOUT));
    #[cfg(windows)]
    let _ = stream.set_send_timeout(None);

    #[cfg(unix)]
    let mut link = Link::new(stream);
    #[cfg(windows)]
    let link = Link::new(stream);
    let pipe = link.send.clone();
    let client = Arc::new(ClientSession {
        addon_id: addon_id.to_owned(),
        manifest,
        grant: Mutex::new(grant),
        router: Mutex::new(Router::new(epoch)),
        send: Mutex::new(link.send),
        pipe,
        outbox: (Mutex::new(OutboxState::default()), Condvar::new()),
        salts: Mutex::new(HashMap::new()),
        accepted: AtomicU64::new(0),
        last_error: Mutex::new(None),
        closed: AtomicBool::new(false),
    });
    // Pre-enqueue hello_reply before registering so it is guaranteed to be the first outbound
    // frame (ahead of any concurrent grants.changed) and never reaches the peer before `client`
    // is registered in `state.clients`.
    client.send_json(&hello_reply)?;

    let registered = match state.clients.lock() {
        Ok(mut list) if state.running.load(Ordering::Acquire) => {
            list.push(Arc::clone(&client));
            true
        }
        _ => false,
    };
    if !registered {
        client.close();
        return Ok(());
    }
    struct ClientRegistration<'a> {
        state: &'a BusState,
        client: &'a Arc<ClientSession>,
    }
    impl Drop for ClientRegistration<'_> {
        fn drop(&mut self) {
            self.state.remove_client(self.client);
        }
    }
    let _registration = ClientRegistration {
        state: &state,
        client: &client,
    };

    // Main request loop: reads frames until EOF, shutdown, or revoke.
    #[cfg(unix)]
    {
        let writer_client = Arc::clone(&client);
        let writer_thread = thread::spawn(move || writer_client.run_writer());
        let mut graceful_close = false;
        while state.running.load(Ordering::Acquire) && !client.closed.load(Ordering::Acquire) {
            match read_client_frame(&mut link.recv) {
                FrameRead::Frame(raw) => {
                    if !handle_client_frame(&state, &client, &raw) {
                        break;
                    }
                }
                FrameRead::Overflow => {
                    client.close_with_json(&reply_err(
                        &Value::Null,
                        "overflow",
                        false,
                        "Frame exceeds 256 KiB",
                    ));
                    graceful_close = true;
                    break;
                }
                FrameRead::Eof => break,
            }
        }
        state.remove_client(&client);
        if !graceful_close {
            let already_closing = client
                .outbox
                .0
                .lock()
                .map(|q| q.closing && !q.queue.is_empty())
                .unwrap_or(false);
            if !already_closing {
                client.close();
            }
        }
        let _ = writer_thread.join();
        Ok(())
    }

    // Windows synchronous named pipes serialize concurrent ReadFile + WriteFile in the kernel.
    // Multiplex peeks and outbound writes on this single thread so pushes never deadlock readers.
    #[cfg(windows)]
    {
        let mut read_buf: Vec<u8> = Vec::with_capacity(4096);
        let mut recv_pipe = link.recv.into_inner();
        loop {
            if client.drain_outbox().is_err() {
                break;
            }
            if !state.running.load(Ordering::Acquire) || client.closed.load(Ordering::Acquire) {
                break;
            }
            if let Some(nl) = read_buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = read_buf.drain(..=nl).collect();
                if !handle_client_frame(&state, &client, &raw) {
                    break;
                }
                continue;
            }
            if read_buf.len() >= codec::MAX_FRAME_BYTES {
                let _ = client.send_json(&reply_err(&Value::Null, "overflow", false, "Frame exceeds 256 KiB"));
                let _ = client.drain_outbox();
                break;
            }
            match wire::pipe_peek_available(&client.pipe) {
                Ok(avail) if avail > 0 => {
                    let cap = (codec::MAX_FRAME_BYTES + 1).saturating_sub(read_buf.len());
                    let want = avail.min(cap).max(1);
                    let mut tmp = vec![0u8; want];
                    match recv_pipe.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => read_buf.extend_from_slice(&tmp[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                Ok(_) => {
                    let Ok(guard) = client.outbox.0.lock() else {
                        break;
                    };
                    if guard.queue.is_empty()
                        && !guard.closing
                        && state.running.load(Ordering::Acquire)
                        && !client.closed.load(Ordering::Acquire)
                    {
                        let _ = client.outbox.1.wait_timeout(guard, Duration::from_millis(5));
                    }
                }
                Err(_) => break,
            }
        }
        let _ = client.drain_outbox();
        client.close();
        state.remove_client(&client);
        Ok(())
    }
}

fn handle_client_frame(state: &Arc<BusState>, client: &Arc<ClientSession>, raw: &[u8]) -> bool {
    let msg = match codec::decode(raw) {
        Ok(v) => v,
        Err(e) => {
            let code = if e.to_string().contains("overflow") {
                "overflow"
            } else {
                "invalid_request"
            };
            return client
                .send_json(&reply_err(&Value::Null, code, false, "Invalid request frame"))
                .is_ok();
        }
    };
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").unwrap_or(&Value::Null);

    let reply = dispatch_rpc(state, client, &id, method, params);
    if let Some(r) = reply {
        if client.send_json(&r).is_err() {
            return false;
        }
    }
    client.flush_outbound().is_ok()
}

fn handle_control_loop(state: &Arc<BusState>, link: &mut Link) {
    while let Ok(raw) = codec::read_frame(&mut link.recv) {
        let Ok(msg) = codec::decode(&raw) else {
            break;
        };
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").unwrap_or(&Value::Null);
        match method {
            "shutdown" => {
                let _ = write_link_json(link, &reply_ok(&id, json!({})));
                state.stop_all();
                break;
            }
            "control.reload_grants" => {
                let addon_id = params.get("addon_id").and_then(Value::as_str).unwrap_or("");
                let reason = params.get("reason").and_then(Value::as_str).unwrap_or("updated");
                if manifest::valid_id(addon_id) {
                    let epoch = registry::load_installed(addon_id)
                        .ok()
                        .map_or(0, |(_, _, g)| g.grant_epoch);
                    state.notify_grants_changed(addon_id, epoch, reason);
                    let _ = write_link_json(link, &reply_ok(&id, json!({ "reloaded": true })));
                } else {
                    let _ = write_link_json(link, &reply_err(&id, "invalid_request", false, "Invalid addon_id"));
                }
            }
            _ => {
                let _ = write_link_json(link, &reply_err(&id, "denied", false, "Control channel rejected method"));
            }
        }
    }
}

fn dispatch_rpc(
    state: &Arc<BusState>,
    client: &Arc<ClientSession>,
    id: &Value,
    method: &str,
    params: &Value,
) -> Option<Value> {
    let grant = client.refresh_grant();
    let active_epoch = client.router.lock().map(|r| r.grant_epoch()).unwrap_or(0);

    // Clear per-epoch mapper salts whenever the grant epoch moves forward.
    if grant.grant_epoch != active_epoch {
        if let Ok(mut salts) = client.salts.lock() {
            salts.clear();
        }
        state.notify_grants_changed(
            &client.addon_id,
            grant.grant_epoch,
            if grant.enabled { "updated" } else { "revoked" },
        );
        return Some(reply_err(id, "revoked", false, "Grant epoch changed"));
    }

    match method {
        "health" => {
            let (lag, dropped) = client
                .router
                .lock()
                .map(|r| (r.lag(), r.dropped()))
                .unwrap_or((0, 0));
            let last_error = client.last_error.lock().ok().and_then(|e| e.clone());
            Some(reply_ok(
                id,
                json!({
                    "state": if grant.enabled { "active" } else { "paused" },
                    "lag": lag,
                    "accepted": client.accepted.load(Ordering::Relaxed),
                    "dropped": dropped,
                    "last_error": last_error
                }),
            ))
        }
        "shutdown" => {
            client.close();
            Some(reply_ok(id, json!({})))
        }
        "boards.list" => match board_summaries(&client.manifest, &grant, active_epoch) {
            Ok(boards) => Some(reply_ok(id, json!({ "boards": boards }))),
            Err(e) => Some(reply_err(id, "unavailable", true, &e.to_string())),
        },
        "subscribe" => {
            let board_id = match params.get("board_id").and_then(Value::as_str) {
                Some(b) if !b.is_empty() => b.to_owned(),
                _ => return Some(reply_err(id, "invalid_request", false, "Missing board_id")),
            };
            let raw_topics = match params.get("topics").and_then(Value::as_array) {
                Some(arr) if !arr.is_empty() => arr,
                _ => return Some(reply_err(id, "invalid_request", false, "topics must be a non-empty array")),
            };
            if board_id == "*" {
                if !grants::check_grant(
                    &grant,
                    &client.manifest,
                    active_epoch,
                    Capability::BoardMulti,
                    None,
                    true,
                ) || !matches!(grant.board_scope, BoardScope::All)
                {
                    return Some(reply_err(id, "denied", false, "Wildcard subscription requires board.multi and all-boards scope"));
                }
            } else if trusted_board_path(&board_id).is_err() {
                return Some(reply_err(id, "denied", false, "Board is not trusted"));
            }

            let mut topics = Vec::with_capacity(raw_topics.len());
            for item in raw_topics {
                let Some(name) = item.as_str() else {
                    return Some(reply_err(id, "invalid_request", false, "Topic name must be a string"));
                };
                let Some(cap) = Capability::parse(name) else {
                    return Some(reply_err(id, "invalid_request", false, "Unknown topic"));
                };
                if !cap.is_stream_topic() {
                    return Some(reply_err(id, "invalid_request", false, "Capability is not a stream topic"));
                }
                let board_arg = if board_id == "*" { None } else { Some(board_id.as_str()) };
                if !grants::check_grant(&grant, &client.manifest, active_epoch, cap, board_arg, true) {
                    return Some(reply_err(id, "denied", false, "Topic or board not granted"));
                }
                topics.push(cap);
            }
            let cursor = params.get("cursor").and_then(Value::as_str);
            let res = client
                .router
                .lock()
                .map_err(|_| "unavailable")
                .and_then(|mut r| r.subscribe(board_id, topics, cursor));
            match res {
                Ok(val) => Some(reply_ok(id, val)),
                Err(code) => Some(reply_err(id, code, false, code)),
            }
        }
        "unsubscribe" => {
            let Some(stream_id) = params.get("stream").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing stream"));
            };
            let res = client
                .router
                .lock()
                .map_err(|_| "unavailable")
                .and_then(|mut r| r.unsubscribe(stream_id));
            match res {
                Ok(()) => Some(reply_ok(id, json!({}))),
                Err(code) => Some(reply_err(id, code, false, code)),
            }
        }
        "snapshot" => {
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(50, |n| (n as usize).clamp(1, super::router::MAX_PAGE));
            if let Some(page) = params.get("page").and_then(Value::as_str) {
                let res = client
                    .router
                    .lock()
                    .map_err(|_| "unavailable")
                    .and_then(|mut r| r.next_snapshot_page(page, limit));
                return match res {
                    Ok(val) => Some(reply_ok(id, val)),
                    Err(code) => Some(reply_err(id, code, false, code)),
                };
            }
            let Some(board_id) = params.get("board_id").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing board_id"));
            };
            let Some(topic_str) = params.get("topic").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing topic"));
            };
            let Some(topic) = Capability::parse(topic_str) else {
                return Some(reply_err(id, "invalid_request", false, "Unknown topic"));
            };
            if !topic.is_stream_topic() {
                return Some(reply_err(id, "invalid_request", false, "Topic does not support snapshots"));
            }
            let Ok(project_path) = trusted_board_path(board_id) else {
                return Some(reply_err(id, "denied", false, "Board is not trusted"));
            };
            if !grants::check_grant(&grant, &client.manifest, active_epoch, topic, Some(board_id), true) {
                return Some(reply_err(id, "denied", false, "Topic or board not granted"));
            }
            let mapper = ScopeMapper::new(client.salt_for(board_id));
            let rows = match collect_snapshot_rows(&project_path, topic, &mapper) {
                Ok(r) => r,
                Err(e) => return Some(reply_err(id, "unavailable", true, &e.to_string())),
            };
            let res = client
                .router
                .lock()
                .map_err(|_| "unavailable")
                .and_then(|mut r| r.start_snapshot(board_id.to_owned(), topic, rows, limit));
            match res {
                Ok(val) => Some(reply_ok(id, val)),
                Err(code) => Some(reply_err(id, code, false, code)),
            }
        }
        "ack" => {
            let Some(stream_id) = params.get("stream").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing stream"));
            };
            let Some(seq) = params.get("seq").and_then(Value::as_u64) else {
                return Some(reply_err(id, "invalid_request", false, "Missing seq"));
            };
            let res = client
                .router
                .lock()
                .map_err(|_| "unavailable")
                .and_then(|mut r| r.ack(stream_id, seq));
            match res {
                Ok(val) => {
                    client.accepted.fetch_add(1, Ordering::Relaxed);
                    Some(reply_ok(id, val))
                }
                Err(code) => Some(reply_err(id, code, false, code)),
            }
        }
        "inspect.conversation" | "inspect.terminal" | "inspect.tool" | "inspect.file_diff" => {
            let Some(board_id) = params.get("board_id").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing board_id"));
            };
            let Ok(project_path) = trusted_board_path(board_id) else {
                return Some(reply_err(id, "denied", false, "Board is not trusted"));
            };
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::InspectOndemand,
                Some(board_id),
                true,
            ) {
                return Some(reply_err(id, "denied", false, "inspect.ondemand not granted"));
            }
            let board = match Board::open_readonly(&project_path) {
                Ok(b) => b,
                Err(e) => return Some(reply_err(id, "unavailable", true, &e.to_string())),
            };
            let res = match method {
                "inspect.conversation" => inspect::conversation(&board, params),
                "inspect.terminal" => inspect::terminal(&board, params),
                "inspect.tool" => inspect::tool(&board, params),
                _ => inspect::file_diff(&board, params),
            };
            match res {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => {
                    let msg = e.to_string();
                    let code = if msg == "not_found" { "not_found" } else { "invalid_request" };
                    Some(reply_err(id, code, false, &msg))
                }
            }
        }
        "focus.session" | "focus.file" => {
            let Some(board_id) = params.get("board_id").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing board_id"));
            };
            let Ok(project_path) = trusted_board_path(board_id) else {
                return Some(reply_err(id, "denied", false, "Board is not trusted"));
            };
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::ActionFocus,
                Some(board_id),
                true,
            ) {
                return Some(reply_err(id, "denied", false, "action.focus not granted"));
            }
            let board = match Board::open_readonly(&project_path) {
                Ok(b) => b,
                Err(e) => return Some(reply_err(id, "unavailable", true, &e.to_string())),
            };
            let res = if method == "focus.session" {
                actions::focus_session(&client.addon_id, &board, board_id, params)
            } else {
                actions::focus_file(&client.addon_id, &board, board_id, params)
            };
            match res {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "advice.publish" => {
            let board_id = params.get("board_id").and_then(Value::as_str);
            let board_trusted = board_id.is_some_and(|b| trusted_board_path(b).is_ok());
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::ActionAdvise,
                board_id,
                board_trusted,
            ) {
                return Some(reply_err(id, "denied", false, "action.advise not granted"));
            }
            match actions::advice_publish(&client.addon_id, params) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "plan.propose" => {
            let board_id = params.get("board_id").and_then(Value::as_str);
            let board_trusted = board_id.is_some_and(|b| trusted_board_path(b).is_ok());
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::ActionProposePlan,
                board_id,
                board_trusted,
            ) {
                return Some(reply_err(id, "denied", false, "action.propose_plan not granted"));
            }
            match actions::plan_propose(&client.addon_id, params) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "verdict.record" => {
            let Some(board_id) = params.get("board_id").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing board_id"));
            };
            let Ok(project_path) = trusted_board_path(board_id) else {
                return Some(reply_err(id, "denied", false, "Board is not trusted"));
            };
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::ActionRecordVerdict,
                Some(board_id),
                true,
            ) {
                return Some(reply_err(id, "denied", false, "action.record_verdict not granted"));
            }
            let mut board = match Board::open(&project_path) {
                Ok(b) => b,
                Err(e) => return Some(reply_err(id, "unavailable", true, &e.to_string())),
            };
            match actions::verdict_record(&client.addon_id, &mut board, params) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "ui.slot.update" => {
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::UiSlots,
                None,
                true,
            ) {
                return Some(reply_err(id, "denied", false, "ui.slots not granted"));
            }
            match actions::ui_slot_update(&client.addon_id, &client.manifest, params) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "ui.panel.post" => {
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::UiPanel,
                None,
                true,
            ) {
                return Some(reply_err(id, "denied", false, "ui.panel not granted"));
            }
            match actions::ui_panel_post(&client.addon_id, &client.manifest, params) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        _ => Some(reply_err(id, "unknown_method", false, "Unknown RPC method")),
    }
}

fn collect_snapshot_rows(project_path: &std::path::Path, topic: Capability, mapper: &ScopeMapper) -> Result<Vec<Value>> {
    let board = Board::open_readonly(project_path)?;
    match topic {
        Capability::TelemetryLifecycle
        | Capability::TelemetryShape
        | Capability::TelemetryModel
        | Capability::TelemetryUsage
        | Capability::TelemetryOutcome => {
            let mut rows = Vec::new();
            for raw in measurement::export_board_records(&board)? {
                if let Some((cap, rec)) = projection::project_measurement_record(mapper, &raw)? {
                    if cap == topic && projection::is_tier1_safe_record(topic, &rec) {
                        rows.push(rec);
                    }
                }
            }
            if rows.is_empty() && topic == Capability::TelemetryLifecycle {
                let snap = board.snapshot_readonly()?;
                for t in &snap.tasks {
                    let elapsed_ms = t
                        .began
                        .map(|b| u64::try_from(t.updated.saturating_sub(b).max(0)).unwrap_or(0).saturating_mul(1_000))
                        .unwrap_or(0);
                    if let Ok(rec) = projection::project_lifecycle(mapper, t.id, &t.state, elapsed_ms, 1) {
                        if projection::is_tier1_safe_record(topic, &rec) {
                            rows.push(rec);
                        }
                    }
                }
            }
            Ok(rows)
        }
        Capability::BoardTasks => {
            let snap = board.snapshot_readonly()?;
            let mut rows = Vec::with_capacity(snap.tasks.len());
            for t in &snap.tasks {
                let (wt_rel, branch) = if t.isolated {
                    (format!(".entomatica/worktrees/{}", t.id), format!("entomatica/{}", t.id))
                } else {
                    (String::new(), String::new())
                };
                rows.push(projection::project_task_view(t, &wt_rel, &branch));
            }
            Ok(rows)
        }
        Capability::BoardProcesses => {
            let snap = board.snapshot_readonly()?;
            let mut rows = Vec::new();
            for t in &snap.tasks {
                let proc_path = board.processes(t.id);
                if !proc_path.is_file() {
                    continue;
                }
                let mut reader = procs::Reader::default();
                let _ = reader.advance(&proc_path);
                for p in reader.all.values() {
                    let mut safe = p.clone();
                    safe.command = redact_display(&safe.command);
                    rows.push(projection::project_proc_event(
                        t.id,
                        t.attempt,
                        reader.watched,
                        reader.shared,
                        &safe,
                    ));
                }
            }
            Ok(rows)
        }
        Capability::BoardActivity => {
            let snap = board.snapshot_readonly()?;
            let mut rows = Vec::new();
            for t in &snap.tasks {
                let live = matches!(t.state.as_str(), "starting" | "running" | "interrupted");
                for a in agents::list(&board, t.id, live) {
                    rows.push(projection::project_activity_agent(t.id, &a));
                }
            }
            Ok(rows)
        }
        _ => Ok(Vec::new()),
    }
}

pub(crate) fn serve_bus() -> Result<Value> {
    let _bus_lock = acquire_bus_lock()?;
    let endpoint = make_endpoint()?;
    let pid = std::process::id();
    let info = BusInfo {
        v: PROTOCOL,
        endpoint: endpoint.name.clone(),
        pid,
        process_start: crate::program::process_start(pid),
        token: endpoint.token.clone(),
    };
    let mut server = BusServer::start(endpoint)?;
    write_bus_file(&info)?;

    struct BusFileGuard(u32);
    impl Drop for BusFileGuard {
        fn drop(&mut self) {
            remove_bus_file(self.0);
        }
    }
    let _file_guard = BusFileGuard(pid);

    let stop_state = Arc::clone(&server.state);
    let _ = ctrlc::set_handler(move || {
        stop_state.stop_all();
    });

    // Lightweight idle loop: zero polling of procs/agents/measurement when unsubscribed.
    while server.is_running() {
        thread::sleep(Duration::from_millis(250).min(HEALTH_TICK));
    }

    // Remove bus.json before unlinking the socket and shutting down the listener.
    remove_bus_file(pid);
    server.shutdown();
    Ok(json!({
        "v": PROTOCOL,
        "stopped": true,
        "pid": pid
    }))
}

fn control_call(method: &str, params: Value) -> Result<bool> {
    let Some(info) = read_bus_file()? else {
        return Ok(false);
    };
    let ep = Endpoint {
        name: info.endpoint,
        token: info.token,
    };
    let Ok(stream) = wire::connect(&ep) else {
        return Ok(false);
    };
    let _ = stream.set_recv_timeout(Some(HELLO_TIMEOUT));
    let _ = stream.set_send_timeout(Some(HELLO_TIMEOUT));
    let mut link = Link::new(stream);
    let hello = json!({
        "id": "ctrl-hello",
        "method": "hello",
        "params": {
            "protocol": PROTOCOL,
            "token": ep.token,
            "addon_id": CONTROL_ID,
            "version": env!("CARGO_PKG_VERSION"),
            "mode": "companion",
            "nonce": "ctrl"
        }
    });
    write_link_json(&mut link, &hello)?;
    let _ = codec::read_frame(&mut link.recv)?;
    let req = json!({
        "id": "ctrl-1",
        "method": method,
        "params": params
    });
    write_link_json(&mut link, &req)?;
    let _ = codec::read_frame(&mut link.recv)?;
    Ok(true)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn stop_via_control() -> Result<bool> {
    control_call("shutdown", json!({ "reason": "stop" }))
}

pub(crate) fn notify_reload_via_control(addon_id: &str, reason: &str) -> Result<bool> {
    control_call(
        "control.reload_grants",
        json!({ "addon_id": addon_id, "reason": reason }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RestoreHome(Option<std::ffi::OsString>);
    impl Drop for RestoreHome {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
                None => std::env::remove_var("ENTOMATICA_HOME"),
            }
        }
    }

    struct RestoreTask(Option<std::ffi::OsString>);
    impl Drop for RestoreTask {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("ENTOMATICA_TASK", v),
                None => std::env::remove_var("ENTOMATICA_TASK"),
            }
        }
    }

    #[test]
    fn read_bus_file_rejects_dead_pid_and_missing_unix_socket() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        // PID 1 is rejected outright.
        write_bus_file(&BusInfo {
            v: PROTOCOL,
            endpoint: home.join("missing.sock").to_string_lossy().into_owned(),
            pid: 1,
            process_start: None,
            token: "tok".to_owned(),
        })?;
        assert!(read_bus_file()?.is_none());

        // Missing Unix socket is rejected even for a live PID.
        #[cfg(unix)]
        {
            let sock = home.join("missing.sock");
            let pid = std::process::id();
            let start = crate::program::process_start(pid);
            write_bus_file(&BusInfo {
                v: PROTOCOL,
                endpoint: sock.to_string_lossy().into_owned(),
                pid,
                process_start: start,
                token: "tok".to_owned(),
            })?;
            assert!(read_bus_file()?.is_none());

            std::fs::write(&sock, b"")?;
            assert!(read_bus_file()?.is_some());

            // Mismatched process_start rejects PID reuse even when socket exists.
            if let Some(s) = start {
                write_bus_file(&BusInfo {
                    v: PROTOCOL,
                    endpoint: sock.to_string_lossy().into_owned(),
                    pid,
                    process_start: Some(s.wrapping_add(1)),
                    token: "tok".to_owned(),
                })?;
                assert!(read_bus_file()?.is_none());
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unix_filesystem_socket_shutdown_removes_both_bus_json_and_sock() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        let sock_dir = wire::private_socket_dir(Some(home.join("addons")), "bus-test.sock")?;
        let sock_path = sock_dir.join(format!("bus-fs-{}.sock", &wire::secret()?[..12]));
        let ep = Endpoint {
            name: sock_path.to_string_lossy().into_owned(),
            token: hash::random_hex(32)?,
        };
        let pid = std::process::id();
        let mut server = BusServer::start(Endpoint {
            name: ep.name.clone(),
            token: ep.token.clone(),
        })?;
        assert!(sock_path.exists());

        write_bus_file(&BusInfo {
            v: PROTOCOL,
            endpoint: ep.name.clone(),
            pid,
            process_start: crate::program::process_start(pid),
            token: ep.token.clone(),
        })?;
        assert!(bus_file()?.exists());
        assert!(read_bus_file()?.is_some());

        // Even if shutdown() unlinks the socket first, remove_bus_file() must still delete bus.json.
        server.shutdown();
        assert!(!sock_path.exists());
        remove_bus_file(pid);
        assert!(!bus_file()?.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn bus_singleton_lock_rejects_second_instance() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        let guard = acquire_bus_lock()?;
        assert!(acquire_bus_lock().is_err());
        drop(guard);
        assert!(acquire_bus_lock().is_ok());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn stalled_unix_client_does_not_deadlock_publish_revoke_or_shutdown() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        // Install + enable a companion add-on with telemetry.lifecycle.
        let proj = tempfile::tempdir()?;
        let proj_dir = proj.path().canonicalize()?;
        Board::init(&proj_dir, 2)?;
        let board = Board::open(&proj_dir)?;
        home::trust(&board)?;
        let board_id = board.pref("board")?.expect("board id");

        let bundle = tempfile::tempdir()?;
        std::fs::write(
            bundle.path().join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.stalled-probe",
                "name": "Stalled Probe",
                "version": "0.1.0",
                "description": "Stalled reader test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "companion",
                "requires": ["telemetry.lifecycle"],
                "optional": [],
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        registry::install(bundle.path())?;
        registry::enable(
            "example.stalled-probe",
            &["telemetry.lifecycle".to_owned()],
            false,
            Some(&board_id),
            false,
            Some("volatile"),
        )?;

        let ep = make_endpoint()?;
        let mut server = BusServer::start(Endpoint {
            name: ep.name.clone(),
            token: ep.token.clone(),
        })?;

        // Client 1: subscribes and then NEVER reads again (stalled reader).
        let stalled_stream = wire::connect(&ep)?;
        let _ = stalled_stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut stalled = Link::new(stalled_stream);
        let hello = codec::encode(&json!({
            "id": "h1",
            "method": "hello",
            "params": { "protocol": 2, "token": ep.token, "addon_id": "example.stalled-probe", "version": "0.1.0", "mode": "companion", "nonce": "n1" }
        }))?;
        stalled.send.write_all(&hello)?;
        stalled.send.flush()?;
        let _ = codec::read_frame(&mut stalled.recv)?;
        let sub = codec::encode(&json!({
            "id": "s1",
            "method": "subscribe",
            "params": { "board_id": board_id, "topics": ["telemetry.lifecycle"] }
        }))?;
        stalled.send.write_all(&sub)?;
        stalled.send.flush()?;
        let _ = codec::read_frame(&mut stalled.recv)?;

        // Client 2: healthy reader that keeps draining events.
        let healthy_stream = wire::connect(&ep)?;
        let _ = healthy_stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut healthy = Link::new(healthy_stream);
        healthy.send.write_all(&hello)?;
        healthy.send.flush()?;
        let _ = codec::read_frame(&mut healthy.recv)?;
        healthy.send.write_all(&sub)?;
        healthy.send.flush()?;
        let _ = codec::read_frame(&mut healthy.recv)?;

        // Flood large events (~32 KiB each * 64 = ~2 MiB, far exceeding the Unix socket buffer)
        // while `stalled` never reads. Publishing, revoking, and shutdown must all stay fast.
        let payload = "x".repeat(32 * 1024);
        let t0 = std::time::Instant::now();
        for rev in 1..=64u64 {
            server.publish_event(&StreamEvent {
                board_id: board_id.clone(),
                topic: manifest::Capability::TelemetryLifecycle,
                op: projection::Op::Upsert,
                revision: rev,
                coalesce_key: None,
                record: json!({
                    "task_id": format!("t_{rev}"),
                    "event_id": format!("e_{rev}"),
                    "revision": rev,
                    "state": "running",
                    "elapsed_ms": rev,
                    "pad": payload
                }),
            });
        }
        assert!(t0.elapsed() < Duration::from_secs(2), "publish_event blocked on stalled client");

        // Healthy client still receives events immediately.
        let ev = codec::decode(&codec::read_frame(&mut healthy.recv)?)?;
        assert_eq!(ev["method"], "event");

        // Revoke + shutdown must complete promptly without deadlocking on `stalled`.
        let t1 = std::time::Instant::now();
        server.notify_grants_changed("example.stalled-probe", 99, "revoked");
        server.shutdown();
        assert!(t1.elapsed() < Duration::from_secs(2), "revoke/shutdown deadlocked on stalled client");
        drop(stalled);
        drop(healthy);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn oversized_unix_frame_returns_overflow_error_frame() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        let bundle = tempfile::tempdir()?;
        std::fs::write(
            bundle.path().join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.overflow-probe",
                "name": "Overflow Probe",
                "version": "0.1.0",
                "description": "Overflow frame test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "companion",
                "requires": ["telemetry.lifecycle"],
                "optional": [],
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        registry::install(bundle.path())?;
        registry::enable(
            "example.overflow-probe",
            &["telemetry.lifecycle".to_owned()],
            false,
            None,
            false,
            Some("volatile"),
        )?;

        let ep = make_endpoint()?;
        let mut server = BusServer::start(Endpoint {
            name: ep.name.clone(),
            token: ep.token.clone(),
        })?;
        let stream = wire::connect(&ep)?;
        let _ = stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut link = Link::new(stream);
        let hello = codec::encode(&json!({
            "id": "h1",
            "method": "hello",
            "params": { "protocol": 2, "token": ep.token, "addon_id": "example.overflow-probe", "version": "0.1.0", "mode": "companion", "nonce": "n1" }
        }))?;
        link.send.write_all(&hello)?;
        link.send.flush()?;
        let _ = codec::read_frame(&mut link.recv)?;

        // Send a frame larger than MAX_FRAME_BYTES (256 KiB).
        let mut huge = vec![b'a'; codec::MAX_FRAME_BYTES + 128];
        huge.push(b'\n');
        let _ = link.send.write_all(&huge);
        let _ = link.send.flush();

        let resp = codec::decode(&codec::read_frame(&mut link.recv)?)?;
        assert_eq!(resp["error"]["code"], "overflow");
        server.shutdown();
        Ok(())
    }
}
