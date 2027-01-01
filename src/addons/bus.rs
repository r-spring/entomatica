//! Per-user Add-on Bus v2 IPC server reusing `crate::wire` ACLs and framing.
//!
//! Runs a live multi-board event pump ONLY for boards and topics with active subscribers
//! (zero idle polling when unsubscribed), supervises managed add-ons with crash-recovery
//! backoff, and bridges live UI dispatch + user events with connected `entomatica.ui_host`
//! clients (such as the VS Code extension).

use super::actions;
use super::codec;
use super::grants::{self, BoardScope, GrantRecord};
use super::inspect;
use super::manifest::{self, Capability, Manifest, PROTOCOL};
use super::projection::{self, Op, ScopeMapper, TaskEnrichment};
use super::registry;
use super::router::{Router, StreamEvent};
use super::shell_paths;
use super::supervisor::{self, DaemonSupervisor, LiveAddonMetrics};
use crate::activity::{self, ContextSummary};
use crate::agents;
use crate::board::{Board, Endpoint, Event as BoardEvent, Task};
use crate::conflicts;
use crate::home;
use crate::measurement;
use crate::procs;
use crate::session;
use crate::transcripts::{ProviderKind, TranscriptCursor};
use crate::util::{fsx, hash, path, time};
use crate::vault::redact_display;
use crate::wire::{self, Link, Pipe};
use anyhow::{anyhow, ensure, Context, Result};
use interprocess::local_socket::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::TryLockError;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

const CONTROL_ID: &str = "entomatica.control";
const UI_HOST_ID: &str = "entomatica.ui_host";
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_OUTBOX_FRAMES: usize = 256;
const MAX_OUTBOX_BYTES: usize = 4 * 1024 * 1024;
const MAX_BUS_REPLAY: usize = 1024;
const GRANT_CACHE_TTL: Duration = Duration::from_millis(250);
const BOARD_CACHE_TTL: Duration = Duration::from_millis(500);
const PUMP_TICK: Duration = Duration::from_millis(250);
const AGENTS_POLL_INTERVAL: Duration = Duration::from_secs(2);
const RADAR_INTERVAL: Duration = Duration::from_secs(5);
const LIVE_WRITE_WINDOW_SECS: u64 = 60;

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
    if info.endpoint.starts_with('/') && !Path::new(&info.endpoint).exists() {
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

struct PeerTransport {
    send: Mutex<Pipe>,
    #[cfg_attr(not(unix), allow(dead_code))]
    pipe: Pipe,
    outbox: (Mutex<OutboxState>, Condvar),
    closed: AtomicBool,
}

impl PeerTransport {
    fn new(send: Pipe, pipe: Pipe) -> Self {
        Self {
            send: Mutex::new(send),
            pipe,
            outbox: (Mutex::new(OutboxState::default()), Condvar::new()),
            closed: AtomicBool::new(false),
        }
    }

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

    fn send_json(&self, val: &Value) -> Result<()> {
        let frame = codec::encode(val)?;
        self.send_frame(frame)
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

    fn flush_and_write_final(&self, val: &Value) {
        let Ok(final_frame) = codec::encode(val) else {
            self.close();
            return;
        };
        let pending: Vec<Vec<u8>> = {
            let Ok(mut q) = self.outbox.0.lock() else {
                self.close();
                return;
            };
            q.closing = true;
            q.bytes = 0;
            std::mem::take(&mut q.queue).into_iter().collect()
        };
        self.outbox.1.notify_all();
        if let Ok(mut guard) = self.send.lock() {
            for f in pending {
                if guard.write_all(&f).is_err() {
                    return;
                }
            }
            let _ = guard.write_all(&final_frame);
            let _ = guard.flush();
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

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

struct CachedGrant {
    grant: GrantRecord,
    stamp: Option<(Option<SystemTime>, Option<SystemTime>)>,
    checked_at: Instant,
}

struct ClientSession {
    addon_id: String,
    manifest: Manifest,
    grant: Mutex<CachedGrant>,
    router: Mutex<Router>,
    transport: Arc<PeerTransport>,
    web_url: Mutex<Option<String>>,
    accepted: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl ClientSession {
    fn send_frame(&self, frame: Vec<u8>) -> Result<()> {
        self.transport.send_frame(frame)
    }

    fn send_json(&self, val: &Value) -> Result<()> {
        self.transport.send_json(val)
    }

    fn close_with_json(&self, val: &Value) {
        self.transport.close_with_json(val);
    }

    fn close(&self) {
        self.transport.close();
    }

    fn is_closed(&self) -> bool {
        self.transport.is_closed()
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
        let now = Instant::now();
        {
            let Ok(guard) = self.grant.lock() else {
                return GrantRecord {
                    addon_id: self.addon_id.clone(),
                    manifest_digest: String::new(),
                    publisher_key: None,
                    grant_epoch: 0,
                    enabled: false,
                    auto_start: false,
                    granted: Vec::new(),
                    board_scope: BoardScope::Specific(Vec::new()),
                    retention: "volatile".to_owned(),
                };
            };
            if now.duration_since(guard.checked_at) < GRANT_CACHE_TTL {
                return guard.grant.clone();
            }
            let current_stamp = registry::grant_stamp(&self.addon_id);
            if current_stamp.is_some() && current_stamp == guard.stamp {
                return guard.grant.clone();
            }
        }

        let current_stamp = registry::grant_stamp(&self.addon_id);
        if let Ok((_, _, fresh)) = registry::load_installed(&self.addon_id) {
            if let Ok(mut g) = self.grant.lock() {
                g.grant = fresh.clone();
                g.stamp = current_stamp;
                g.checked_at = now;
            }
            return fresh;
        }
        self.grant
            .lock()
            .map(|mut g| {
                g.checked_at = now;
                g.grant.clone()
            })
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

    fn set_cached_grant(&self, fresh: GrantRecord) {
        if let Ok(mut g) = self.grant.lock() {
            g.grant = fresh;
            g.stamp = registry::grant_stamp(&self.addon_id);
            g.checked_at = Instant::now();
        }
    }
}

struct UiHostSession {
    transport: Arc<PeerTransport>,
}

impl UiHostSession {
    fn send_json(&self, val: &Value) -> Result<()> {
        self.transport.send_json(val)
    }

    fn close_with_json(&self, val: &Value) {
        self.transport.close_with_json(val);
    }

    fn close(&self) {
        self.transport.close();
    }

    fn is_closed(&self) -> bool {
        self.transport.is_closed()
    }
}

struct TrustedBoardsCache {
    boards: Vec<(String, PathBuf)>,
    boards_dir_mtime: Option<SystemTime>,
    checked_at: Instant,
}

impl Default for TrustedBoardsCache {
    fn default() -> Self {
        Self {
            boards: Vec::new(),
            boards_dir_mtime: None,
            checked_at: Instant::now() - Duration::from_secs(60),
        }
    }
}

struct BusReplayRing {
    next_seq: u64,
    evicted_through: u64,
    items: VecDeque<(u64, StreamEvent)>,
}

impl Default for BusReplayRing {
    fn default() -> Self {
        Self {
            next_seq: 1,
            evicted_through: 0,
            items: VecDeque::new(),
        }
    }
}

type SlotCacheKey = (String, String, Option<String>, Option<u64>);

struct BusState {
    running: AtomicBool,
    endpoint: Endpoint,
    clients: Mutex<Vec<Arc<ClientSession>>>,
    ui_hosts: Mutex<Vec<Arc<UiHostSession>>>,
    slot_cache: Mutex<HashMap<SlotCacheKey, Value>>,
    cached_clashes: Mutex<HashMap<String, Vec<Value>>>,
    board_cache: Mutex<TrustedBoardsCache>,
    replay: Mutex<BusReplayRing>,
    salts: Mutex<HashMap<String, [u8; 16]>>,
    supervisor: DaemonSupervisor,
}

impl BusState {
    /// One salt per board, so that a record has the same identity in a snapshot and in live events.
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

    fn wake_accept(&self) {
        let _ = wire::connect(&self.endpoint);
    }

    fn stop_all(&self) {
        let first = self.running.swap(false, Ordering::AcqRel);
        let client_snapshot: Vec<Arc<ClientSession>> = self
            .clients
            .lock()
            .map(|mut list| list.drain(..).collect())
            .unwrap_or_default();
        let ui_snapshot: Vec<Arc<UiHostSession>> = self
            .ui_hosts
            .lock()
            .map(|mut list| list.drain(..).collect())
            .unwrap_or_default();
        let shutdown = json!({
            "method": "shutdown",
            "params": { "reason": "host_exit" }
        });
        for c in client_snapshot {
            c.close_with_json(&shutdown);
        }
        for u in ui_snapshot {
            u.close_with_json(&shutdown);
        }
        self.supervisor.stop_all();
        // One wake ends the accept loop. After that there is no listener to connect to.
        if first {
            self.wake_accept();
        }
    }

    fn trusted_boards(&self) -> Result<Vec<(String, PathBuf)>> {
        let now = Instant::now();
        let dir_mtime = home::dir()
            .ok()
            .and_then(|d| std::fs::metadata(d.join("boards")).ok())
            .and_then(|m| m.modified().ok());
        if let Ok(cache) = self.board_cache.lock() {
            if now.duration_since(cache.checked_at) < BOARD_CACHE_TTL
                && cache.boards_dir_mtime == dir_mtime
                && !cache.boards.is_empty()
            {
                return Ok(cache.boards.clone());
            }
        }
        let fresh = home::list_trusted_boards()?;
        if let Ok(mut cache) = self.board_cache.lock() {
            cache.boards = fresh.clone();
            cache.boards_dir_mtime = dir_mtime;
            cache.checked_at = now;
        }
        Ok(fresh)
    }

    fn trusted_board_path(&self, board_id: &str) -> Result<PathBuf> {
        let cached = self.trusted_boards()?;
        if let Some((_, p)) = cached.into_iter().find(|(id, _)| id == board_id) {
            return Ok(p);
        }
        // Cache miss: re-read directly in case a board was just trusted.
        let fresh = home::list_trusted_boards()?;
        if let Ok(mut cache) = self.board_cache.lock() {
            cache.boards = fresh.clone();
            cache.checked_at = Instant::now();
        }
        fresh
            .into_iter()
            .find(|(id, _)| id == board_id)
            .map(|(_, p)| p)
            .with_context(|| format!("Board {board_id} is not trusted or not found"))
    }

    fn visible_boards(&self, manifest: &Manifest, grant: &GrantRecord, epoch: u64) -> Result<Vec<(String, PathBuf)>> {
        let trusted = self.trusted_boards()?;
        let multi = grants::check_grant(grant, manifest, epoch, Capability::BoardMulti, None, true)
            && matches!(grant.board_scope, BoardScope::All);
        if multi {
            return Ok(trusted);
        }
        Ok(trusted
            .into_iter()
            .filter(|(bid, _)| match &grant.board_scope {
                BoardScope::All => true,
                BoardScope::Specific(ids) => ids.iter().any(|x| x == bid),
            })
            .collect())
    }

    fn board_summaries(&self, manifest: &Manifest, grant: &GrantRecord, epoch: u64) -> Result<Vec<Value>> {
        let list = self.visible_boards(manifest, grant, epoch)?;
        let mut out = Vec::with_capacity(list.len());
        for (board_id, project_path) in list {
            let name = project_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("board")
                .to_owned();
            let board = Board::open_readonly(&project_path).ok();
            // A failed look shows the board rather than hiding it. One that cannot be opened has no work this version knows of.
            let active = Board::window_open(&project_path).unwrap_or(true) || board.as_ref().is_some_and(|b| b.working().unwrap_or(true));
            let task_count = board
                .and_then(|b| {
                    b.conn()
                        .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, u64>(0))
                        .ok()
                })
                .unwrap_or(0);
            out.push(json!({
                "board_id": board_id,
                "name": name,
                "path": project_path.to_string_lossy(),
                "path_label": name,
                "active": active,
                "trusted": true,
                "task_count": task_count
            }));
        }
        Ok(out)
    }

    fn current_replay_seq(&self) -> u64 {
        self.replay
            .lock()
            .map(|r| r.next_seq.saturating_sub(1))
            .unwrap_or(0)
    }

    fn replay_snapshot(&self) -> (u64, Vec<(u64, StreamEvent)>) {
        self.replay
            .lock()
            .map(|r| (r.evicted_through, r.items.iter().cloned().collect()))
            .unwrap_or((0, Vec::new()))
    }

    fn active_subscriptions(&self) -> HashSet<(String, Capability)> {
        let mut set = HashSet::new();
        let Ok(list) = self.clients.lock() else {
            return set;
        };
        for c in list.iter().filter(|c| !c.is_closed()) {
            if let Ok(r) = c.router.lock() {
                for pair in r.subscribed_topics() {
                    set.insert(pair);
                }
            }
        }
        set
    }

    fn publish_event(&self, ev: &StreamEvent) {
        // Hard Tier-1 zero-leakage gate: never push any Tier-2 field on a Tier-1 topic.
        if ev.topic.tier() == 1 && !projection::is_tier1_safe_record(ev.topic, &ev.record) {
            return;
        }

        let bus_seq = {
            let Ok(mut ring) = self.replay.lock() else {
                return;
            };
            let seq = ring.next_seq;
            ring.next_seq = ring.next_seq.saturating_add(1);
            ring.items.push_back((seq, ev.clone()));
            while ring.items.len() > MAX_BUS_REPLAY {
                if let Some((old_seq, _)) = ring.items.pop_front() {
                    ring.evicted_through = ring.evicted_through.max(old_seq);
                }
            }
            seq
        };

        let snapshot: Vec<Arc<ClientSession>> = self
            .clients
            .lock()
            .map(|list| list.iter().filter(|c| !c.is_closed()).cloned().collect())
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
                router.push_event_with_seq(ev, bus_seq).is_ok()
            };
            if pushed && client.flush_outbound().is_err() {
                client.close();
            }
        }
    }

    fn dispatch_ui(&self, payload: &Value) -> usize {
        let mut params = payload.clone();
        if let Some(map) = params.as_object_mut() {
            if !map.contains_key("op") {
                if let Some(t) = map.get("type").cloned() {
                    map.insert("op".into(), t);
                }
            }
        }
        if params.get("op").and_then(Value::as_str) == Some("ui.slot.update") {
            if let (Some(addon_id), Some(slot_id)) = (
                params.get("addon_id").and_then(Value::as_str),
                params.get("slot_id").and_then(Value::as_str),
            ) {
                let board_id = params
                    .get("board_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let task_id = params.get("task_id").and_then(Value::as_u64);
                let key: SlotCacheKey = (addon_id.to_owned(), slot_id.to_owned(), board_id, task_id);
                if let Ok(mut cache) = self.slot_cache.lock() {
                    if params.get("descriptor").is_some_and(Value::is_null) {
                        cache.remove(&key);
                    } else {
                        cache.insert(key, params.clone());
                    }
                }
            }
        }

        let notice = json!({
            "method": "ui_dispatch",
            "params": params
        });
        let hosts: Vec<Arc<UiHostSession>> = self
            .ui_hosts
            .lock()
            .map(|list| list.iter().filter(|h| !h.is_closed()).cloned().collect())
            .unwrap_or_default();
        let mut delivered = 0usize;
        for host in hosts {
            if host.send_json(&notice).is_ok() {
                delivered += 1;
            } else {
                host.close();
            }
        }
        delivered
    }

    fn clear_addon_slots(&self, addon_id: &str) {
        let removed: Vec<(SlotCacheKey, Option<Value>)> = {
            let Ok(mut cache) = self.slot_cache.lock() else {
                return;
            };
            let keys: Vec<SlotCacheKey> = cache
                .keys()
                .filter(|(a, _, _, _)| a == addon_id)
                .cloned()
                .collect();
            keys.into_iter()
                .map(|k| {
                    let prev = cache.remove(&k);
                    (k, prev.and_then(|v| v.get("mount").cloned()))
                })
                .collect()
        };
        for ((_, slot_id, board_id, task_id), mount) in removed {
            let mut ev = json!({
                "op": "ui.slot.update",
                "type": "ui.slot.update",
                "addon_id": addon_id,
                "slot_id": slot_id,
                "mount": mount,
                "descriptor": Value::Null,
                "at": time::now_u64()
            });
            if let Some(map) = ev.as_object_mut() {
                if let Some(bid) = board_id {
                    map.insert("board_id".into(), Value::String(bid));
                }
                if let Some(tid) = task_id {
                    map.insert("task_id".into(), Value::from(tid));
                }
            }
            let _ = self.dispatch_ui(&ev);
        }
    }

    fn deliver_ui_event(&self, addon_id: &str, event_params: &Value) -> usize {
        let targets: Vec<Arc<ClientSession>> = self
            .clients
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|c| c.addon_id == addon_id && !c.is_closed())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let msg = json!({
            "method": "ui.event",
            "params": event_params
        });
        let mut delivered = 0usize;
        for client in targets {
            if client.send_json(&msg).is_ok() {
                delivered += 1;
            } else {
                client.close();
            }
        }
        delivered
    }

    fn broadcast_addon_status(&self, addon_id: &str) {
        if let Ok(st) = self.collect_status(Some(addon_id)) {
            let _ = self.dispatch_ui(&json!({
                "op": "addon.status",
                "type": "addon.status",
                "addon_id": addon_id,
                "status": st,
                "at": time::now_u64()
            }));
        }
    }

    fn collect_live_metrics(&self) -> HashMap<String, LiveAddonMetrics> {
        let mut map: HashMap<String, LiveAddonMetrics> = HashMap::new();
        for sid in self.supervisor.supervised_ids() {
            map.entry(sid).or_default().supervised = true;
        }
        let Ok(list) = self.clients.lock() else {
            return map;
        };
        for c in list.iter().filter(|c| !c.is_closed()) {
            let (lag, dropped) = c
                .router
                .lock()
                .map(|r| (r.lag(), r.dropped()))
                .unwrap_or((0, 0));
            let accepted = c.accepted.load(Ordering::Relaxed);
            let web_url = c.web_url.lock().ok().and_then(|u| u.clone());
            let last_error = c.last_error.lock().ok().and_then(|e| e.clone());
            let entry = map.entry(c.addon_id.clone()).or_default();
            entry.connected = true;
            entry.lag = entry.lag.saturating_add(lag);
            entry.accepted = entry.accepted.saturating_add(accepted);
            entry.dropped = entry.dropped.saturating_add(dropped);
            if web_url.is_some() {
                entry.web_url = web_url;
            }
            if last_error.is_some() {
                entry.last_error = last_error;
            }
        }
        map
    }

    fn collect_status(&self, id: Option<&str>) -> Result<Value> {
        // Reap any freshly exited managed add-ons before reporting status so callers never
        // observe stale "running" state during the 250ms pump interval.
        let _ = self.supervisor.tick();
        let metrics = self.collect_live_metrics();
        if let Some(addon_id) = id {
            let mut s = supervisor::status_one_enriched(addon_id, metrics.get(addon_id))?;
            s["bus_running"] = json!(true);
            s["bus_pid"] = json!(std::process::id());
            return Ok(s);
        }
        supervisor::status_all_with_metrics(Some(std::process::id()), &metrics)
    }

    fn notify_grants_changed(&self, addon_id: &str, new_epoch: u64, reason: &str) {
        let targets: Vec<Arc<ClientSession>> = self
            .clients
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|c| c.addon_id == addon_id && !c.is_closed())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let fresh_opt = registry::load_installed(addon_id).ok().map(|(_, _, g)| g);
        for client in targets {
            if let Ok(mut router) = client.router.lock() {
                router.bump_epoch(new_epoch);
            }
            let (effective, scope) = match &fresh_opt {
                Some(g) if reason != "revoked" && g.enabled => {
                    client.set_cached_grant(g.clone());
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
        if matches!(reason, "revoked" | "disabled" | "stop") {
            self.clear_addon_slots(addon_id);
        }
    }

    fn remove_client(&self, target: &Arc<ClientSession>) {
        if let Ok(mut list) = self.clients.lock() {
            list.retain(|c| !Arc::ptr_eq(c, target));
        }
        let still_connected = self
            .clients
            .lock()
            .is_ok_and(|list| list.iter().any(|c| c.addon_id == target.addon_id && !c.is_closed()));
        if !still_connected {
            supervisor::set_web_url(&target.addon_id, None);
            self.clear_addon_slots(&target.addon_id);
            self.broadcast_addon_status(&target.addon_id);
        }
    }

    fn remove_ui_host(&self, target: &Arc<UiHostSession>) {
        if let Ok(mut list) = self.ui_hosts.lock() {
            list.retain(|h| !Arc::ptr_eq(h, target));
        }
    }

    fn set_board_clashes(&self, board_id: &str, clashes: Vec<Value>) {
        if let Ok(mut map) = self.cached_clashes.lock() {
            if clashes.is_empty() {
                map.remove(board_id);
            } else {
                map.insert(board_id.to_owned(), clashes);
            }
        }
    }

    fn board_clashes(&self, board_id: &str) -> Vec<Value> {
        self.cached_clashes
            .lock()
            .ok()
            .and_then(|map| map.get(board_id).cloned())
            .unwrap_or_default()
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
            ui_hosts: Mutex::new(Vec::new()),
            slot_cache: Mutex::new(HashMap::new()),
            cached_clashes: Mutex::new(HashMap::new()),
            board_cache: Mutex::new(TrustedBoardsCache::default()),
            replay: Mutex::new(BusReplayRing::default()),
            salts: Mutex::new(HashMap::new()),
            supervisor: DaemonSupervisor::new(),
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
        !self.state.active_subscriptions().is_empty()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.state.running.load(Ordering::Acquire)
    }

    pub(crate) fn auto_start_enabled(&self) {
        for id in self.state.supervisor.auto_start_enabled() {
            self.state.broadcast_addon_status(&id);
        }
    }

    pub(crate) fn tick_supervisor(&self) {
        for id in self.state.supervisor.tick() {
            self.state.broadcast_addon_status(&id);
        }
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

fn valid_loopback_web_url(url: &str) -> bool {
    if url.is_empty() || url.len() > 512 {
        return false;
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let rest = url
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| url.strip_prefix("http://localhost:"))
        .or_else(|| url.strip_prefix("http://[::1]:"));
    let Some(rest) = rest else {
        return false;
    };
    let port_str = rest.split(['/', '?', '#']).next().unwrap_or("");
    port_str.parse::<u16>().is_ok_and(|p| p > 0)
}

enum FrameRead {
    Frame(Vec<u8>),
    Overflow,
    Eof,
}

fn read_buffered_frame(reader: &mut impl BufRead) -> FrameRead {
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

fn write_stream_json(mut stream: &interprocess::local_socket::Stream, val: &Value) -> Result<()> {
    let frame = codec::encode(val)?;
    stream.write_all(&frame)?;
    stream.flush()?;
    Ok(())
}

fn handle_connection(state: Arc<BusState>, stream: interprocess::local_socket::Stream) -> Result<()> {
    let _ = stream.set_recv_timeout(Some(HELLO_TIMEOUT));
    let _ = stream.set_send_timeout(Some(HELLO_TIMEOUT));

    let (first_raw, leftover) = {
        let mut hello_reader = std::io::BufReader::with_capacity(4096, &stream);
        match read_buffered_frame(&mut hello_reader) {
            FrameRead::Frame(b) => (b, hello_reader.buffer().to_vec()),
            FrameRead::Overflow => {
                let _ = write_stream_json(
                    &stream,
                    &reply_err(&Value::Null, "overflow", false, "Frame exceeds 256 KiB"),
                );
                return Ok(());
            }
            FrameRead::Eof => return Ok(()),
        }
    };
    let hello = match codec::decode(&first_raw) {
        Ok(v) => v,
        Err(_) => {
            let _ = write_stream_json(
                &stream,
                &reply_err(&Value::Null, "invalid_request", false, "Invalid hello frame"),
            );
            return Ok(());
        }
    };
    let req_id = hello.get("id").cloned().unwrap_or(Value::Null);
    if hello.get("method").and_then(Value::as_str) != Some("hello") {
        let _ = write_stream_json(
            &stream,
            &reply_err(&req_id, "invalid_request", false, "Expected hello first"),
        );
        return Ok(());
    }
    let params = hello.get("params").unwrap_or(&Value::Null);
    let proto = params.get("protocol").and_then(Value::as_u64).unwrap_or(0);
    if proto != u64::from(PROTOCOL) {
        let _ = write_stream_json(
            &stream,
            &reply_err(&req_id, "unsupported_version", false, "Protocol version 2 required"),
        );
        return Ok(());
    }
    let token = params.get("token").and_then(Value::as_str).unwrap_or("");
    if !wire::ct_eq(token.as_bytes(), state.endpoint.token.as_bytes()) {
        let _ = write_stream_json(
            &stream,
            &reply_err(&req_id, "unauthorized", false, "Invalid bus token"),
        );
        return Ok(());
    }
    let addon_id = params
        .get("addon_id")
        .and_then(Value::as_str)
        .or_else(|| params.get("id").and_then(Value::as_str))
        .unwrap_or("");
    let role = params.get("role").and_then(Value::as_str).unwrap_or("");
    let nonce = params.get("nonce").cloned().unwrap_or(Value::Null);

    // Control channel for clean `stop`, `status`, `start_addon`, `stop_addon`, and live `grants.changed`.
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
        handle_control_loop(&state, &mut link, leftover);
        return Ok(());
    }

    // Bidirectional UI Host channel (e.g. Entomatica VS Code extension).
    if addon_id == UI_HOST_ID || role == "ui_host" {
        if addon_id != UI_HOST_ID {
            let _ = write_stream_json(
                &stream,
                &reply_err(&req_id, "invalid_request", false, "ui_host requires addon_id 'entomatica.ui_host'"),
            );
            return Ok(());
        }
        let hello_reply = reply_ok(
            &req_id,
            json!({
                "protocol": PROTOCOL,
                "nonce": nonce,
                "host_version": env!("CARGO_PKG_VERSION"),
                "role": "ui_host",
                "ui_host": true
            }),
        );
        let _ = stream.set_recv_timeout(None);
        #[cfg(unix)]
        let _ = stream.set_send_timeout(Some(WRITE_TIMEOUT));
        #[cfg(windows)]
        let _ = stream.set_send_timeout(None);

        let link = Link::new(stream);
        let pipe = link.send.clone();
        let transport = Arc::new(PeerTransport::new(link.send, pipe));
        let host = Arc::new(UiHostSession {
            transport: Arc::clone(&transport),
        });
        host.send_json(&hello_reply)?;

        // Replay cached slot descriptors so UI host immediately displays live slots.
        let cached_slots: Vec<Value> = state
            .slot_cache
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        for slot in cached_slots {
            let _ = host.send_json(&json!({
                "method": "ui_dispatch",
                "params": slot
            }));
        }

        let registered = match state.ui_hosts.lock() {
            Ok(mut list) if state.running.load(Ordering::Acquire) => {
                list.push(Arc::clone(&host));
                true
            }
            _ => false,
        };
        if !registered {
            host.close();
            return Ok(());
        }
        struct UiHostRegistration<'a> {
            state: &'a BusState,
            host: &'a Arc<UiHostSession>,
        }
        impl Drop for UiHostRegistration<'_> {
            fn drop(&mut self) {
                self.state.remove_ui_host(self.host);
            }
        }
        let _reg = UiHostRegistration {
            state: &state,
            host: &host,
        };

        run_peer_loop(&state, &transport, link.recv, leftover, |raw| {
            handle_ui_host_frame(&state, &host, raw)
        });
        state.remove_ui_host(&host);
        return Ok(());
    }

    if !manifest::valid_id(addon_id) {
        let _ = write_stream_json(
            &stream,
            &reply_err(&req_id, "invalid_request", false, "Invalid addon_id"),
        );
        return Ok(());
    }
    let (entry, manifest, grant) = match registry::load_installed(addon_id) {
        Ok(triple) => triple,
        Err(_) => {
            let _ = write_stream_json(
                &stream,
                &reply_err(&req_id, "not_found", false, "Add-on not installed"),
            );
            return Ok(());
        }
    };
    if !entry.enabled || !grant.enabled {
        let _ = write_stream_json(
            &stream,
            &reply_err(&req_id, "revoked", false, "Add-on is disabled or revoked"),
        );
        return Ok(());
    }

    let data_dir = home::addons_data_dir(addon_id)?;
    let epoch = grant.grant_epoch;
    let eff = effective_grants(&manifest, &grant);
    let boards = state.board_summaries(&manifest, &grant, epoch).unwrap_or_default();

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

    let link = Link::new(stream);
    let pipe = link.send.clone();
    let transport = Arc::new(PeerTransport::new(link.send, pipe));
    let client = Arc::new(ClientSession {
        addon_id: addon_id.to_owned(),
        manifest,
        grant: Mutex::new(CachedGrant {
            grant,
            stamp: registry::grant_stamp(addon_id),
            checked_at: Instant::now(),
        }),
        router: Mutex::new(Router::new(epoch)),
        transport: Arc::clone(&transport),
        web_url: Mutex::new(None),
        accepted: AtomicU64::new(0),
        last_error: Mutex::new(None),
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
    state.broadcast_addon_status(&client.addon_id);

    run_peer_loop(&state, &transport, link.recv, leftover, |raw| {
        handle_client_frame(&state, &client, raw)
    });
    state.remove_client(&client);
    Ok(())
}

fn run_peer_loop(
    state: &Arc<BusState>,
    transport: &Arc<PeerTransport>,
    #[cfg(unix)] recv: std::io::BufReader<Pipe>,
    #[cfg(windows)] recv: std::io::BufReader<Pipe>,
    leftover: Vec<u8>,
    mut on_frame: impl FnMut(&[u8]) -> bool,
) {
    #[cfg(unix)]
    {
        struct CloseOnDrop<'a> {
            transport: &'a PeerTransport,
            writer: Option<JoinHandle<()>>,
        }
        impl Drop for CloseOnDrop<'_> {
            fn drop(&mut self) {
                let already_closing = self
                    .transport
                    .outbox
                    .0
                    .lock()
                    .map(|q| q.closing && !q.queue.is_empty())
                    .unwrap_or(false);
                if !already_closing {
                    self.transport.close();
                }
                if let Some(t) = self.writer.take() {
                    let _ = t.join();
                }
            }
        }

        let writer_t = Arc::clone(transport);
        let guard = CloseOnDrop {
            transport,
            writer: Some(thread::spawn(move || writer_t.run_writer())),
        };
        let mut chained = std::io::BufReader::new(std::io::Cursor::new(leftover).chain(recv));
        while state.running.load(Ordering::Acquire) && !transport.is_closed() {
            match read_buffered_frame(&mut chained) {
                FrameRead::Frame(raw) => {
                    if !on_frame(&raw) {
                        break;
                    }
                }
                FrameRead::Overflow => {
                    transport.close_with_json(&reply_err(
                        &Value::Null,
                        "overflow",
                        false,
                        "Frame exceeds 256 KiB",
                    ));
                    break;
                }
                FrameRead::Eof => break,
            }
        }
        drop(guard);
    }

    // Windows synchronous named pipes serialize concurrent ReadFile + WriteFile in the kernel.
    // Multiplex peeks and outbound writes on this single thread so pushes never deadlock readers.
    #[cfg(windows)]
    {
        let mut read_buf: Vec<u8> = leftover;
        read_buf.extend_from_slice(recv.buffer());
        let mut recv_pipe = recv.into_inner();
        loop {
            if transport.drain_outbox().is_err() {
                break;
            }
            if !state.running.load(Ordering::Acquire) || transport.is_closed() {
                break;
            }
            if let Some(nl) = read_buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = read_buf.drain(..=nl).collect();
                if !on_frame(&raw) {
                    break;
                }
                continue;
            }
            if read_buf.len() >= codec::MAX_FRAME_BYTES {
                let _ = transport.send_json(&reply_err(&Value::Null, "overflow", false, "Frame exceeds 256 KiB"));
                let _ = transport.drain_outbox();
                break;
            }
            match wire::pipe_peek_available(&transport.pipe) {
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
                    let Ok(guard) = transport.outbox.0.lock() else {
                        break;
                    };
                    if guard.queue.is_empty()
                        && !guard.closing
                        && state.running.load(Ordering::Acquire)
                        && !transport.is_closed()
                    {
                        let _ = transport.outbox.1.wait_timeout(guard, Duration::from_millis(5));
                    }
                }
                Err(_) => break,
            }
        }
        let _ = transport.drain_outbox();
        transport.close();
    }
}

fn dispatch_control_method(state: &Arc<BusState>, id: &Value, method: &str, params: &Value) -> (Value, bool) {
    match method {
        "shutdown" => (reply_ok(id, json!({})), true),
        "control.reload_grants" => {
            let addon_id = params.get("addon_id").and_then(Value::as_str).unwrap_or("");
            let reason = params.get("reason").and_then(Value::as_str).unwrap_or("updated");
            if manifest::valid_id(addon_id) {
                let epoch = registry::load_installed(addon_id)
                    .ok()
                    .map_or(0, |(_, _, g)| g.grant_epoch);
                state.notify_grants_changed(addon_id, epoch, reason);
                (reply_ok(id, json!({ "reloaded": true })), false)
            } else {
                (reply_err(id, "invalid_request", false, "Invalid addon_id"), false)
            }
        }
        "control.start_addon" => {
            let addon_id = params.get("addon_id").and_then(Value::as_str).unwrap_or("");
            if !manifest::valid_id(addon_id) {
                return (reply_err(id, "invalid_request", false, "Invalid addon_id"), false);
            }
            match state.supervisor.start_addon(addon_id) {
                Ok(val) => {
                    state.broadcast_addon_status(addon_id);
                    (reply_ok(id, val), false)
                }
                Err(e) => (reply_err(id, "invalid_request", false, &e.to_string()), false),
            }
        }
        "control.stop_addon" => {
            let addon_id = params.get("addon_id").and_then(Value::as_str).unwrap_or("");
            if !manifest::valid_id(addon_id) {
                return (reply_err(id, "invalid_request", false, "Invalid addon_id"), false);
            }
            state.notify_grants_changed(addon_id, 0, "stop");
            match state.supervisor.stop_addon(addon_id) {
                Ok(val) => {
                    // Its process is gone, but each connection's thread notices that a little later, and
                    // status counts an open connection as running.
                    if val["was_running"] == true {
                        if let Ok(list) = state.clients.lock() {
                            list.iter().filter(|c| c.addon_id == addon_id).for_each(|c| c.close());
                        }
                    }
                    state.clear_addon_slots(addon_id);
                    state.broadcast_addon_status(addon_id);
                    (reply_ok(id, val), false)
                }
                Err(e) => (reply_err(id, "invalid_request", false, &e.to_string()), false),
            }
        }
        "control.status" => {
            let addon_id = params.get("addon_id").and_then(Value::as_str).filter(|s| !s.is_empty());
            match state.collect_status(addon_id) {
                Ok(val) => (reply_ok(id, val), false),
                Err(e) => (reply_err(id, "unavailable", true, &e.to_string()), false),
            }
        }
        _ => (reply_err(id, "denied", false, "Control channel rejected method"), false),
    }
}

fn handle_control_loop(state: &Arc<BusState>, link: &mut Link, leftover: Vec<u8>) {
    let mut chained = std::io::BufReader::new(std::io::Cursor::new(leftover).chain(&mut link.recv));
    while let FrameRead::Frame(raw) = read_buffered_frame(&mut chained) {
        let Ok(msg) = codec::decode(&raw) else {
            break;
        };
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").unwrap_or(&Value::Null);
        let (reply, should_stop) = dispatch_control_method(state, &id, method, params);
        if let Ok(frame) = codec::encode(&reply) {
            let _ = link.send.write_all(&frame);
            let _ = link.send.flush();
        }
        if should_stop {
            state.stop_all();
            break;
        }
    }
}

fn handle_ui_host_frame(state: &Arc<BusState>, host: &Arc<UiHostSession>, raw: &[u8]) -> bool {
    let msg = match codec::decode(raw) {
        Ok(v) => v,
        Err(e) => {
            let code = if e.to_string().contains("overflow") {
                "overflow"
            } else {
                "invalid_request"
            };
            return host
                .send_json(&reply_err(&Value::Null, code, false, "Invalid request frame"))
                .is_ok();
        }
    };
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").unwrap_or(&Value::Null);

    if method == "ui.host_event" {
        let Some(addon_id) = params.get("addon_id").and_then(Value::as_str) else {
            return host
                .send_json(&reply_err(&id, "invalid_request", false, "Missing addon_id"))
                .is_ok();
        };
        if !manifest::valid_id(addon_id) {
            return host
                .send_json(&reply_err(&id, "invalid_request", false, "Invalid addon_id"))
                .is_ok();
        }
        let source = params.get("source").and_then(Value::as_str).unwrap_or("");
        if !matches!(source, "panel" | "slot") {
            return host
                .send_json(&reply_err(&id, "invalid_request", false, "source must be 'panel' or 'slot'"))
                .is_ok();
        }
        let Some(event_name) = params.get("event").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            return host
                .send_json(&reply_err(&id, "invalid_request", false, "Missing event"))
                .is_ok();
        };
        let forwarded = json!({
            "source": source,
            "panel_id": params.get("panel_id").cloned().unwrap_or(Value::Null),
            "slot_id": params.get("slot_id").cloned().unwrap_or(Value::Null),
            "event": event_name,
            "payload": params.get("payload").cloned().unwrap_or_else(|| json!({})),
        });
        let recipients = state.deliver_ui_event(addon_id, &forwarded);
        return host
            .send_json(&reply_ok(
                &id,
                json!({ "delivered": recipients > 0, "recipients": recipients }),
            ))
            .is_ok();
    }

    let (reply, should_stop) = dispatch_control_method(state, &id, method, params);
    if should_stop {
        host.transport.flush_and_write_final(&reply);
        state.stop_all();
        return false;
    }
    host.send_json(&reply).is_ok()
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

    let reply = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch_rpc(state, client, &id, method, params)
    })) {
        Ok(r) => r,
        Err(_) => {
            if let Ok(mut err) = client.last_error.lock() {
                *err = Some(format!("Internal error handling {method}"));
            }
            Some(reply_err(&id, "unavailable", true, "Internal handler error"))
        }
    };
    if let Some(r) = reply {
        if let Err(err) = client.send_json(&r) {
            if err.to_string().contains("overflow") {
                if client
                    .send_json(&reply_err(
                        &id,
                        "overflow",
                        false,
                        "Response frame exceeded 256 KiB",
                    ))
                    .is_err()
                {
                    return false;
                }
            } else {
                return false;
            }
        }
    }
    client.flush_outbound().is_ok()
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

    if grant.grant_epoch != active_epoch {
        state.notify_grants_changed(
            &client.addon_id,
            grant.grant_epoch,
            if grant.enabled { "updated" } else { "revoked" },
        );
        return Some(reply_err(id, "revoked", false, "Grant epoch changed"));
    }

    let ui_sink = |ev: &Value| state.dispatch_ui(ev);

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
        "control.announce_surface" => {
            let url_opt = match params.get("web_url") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if valid_loopback_web_url(s) => Some(s.clone()),
                _ => {
                    return Some(reply_err(
                        id,
                        "invalid_request",
                        false,
                        "web_url must be null or a valid loopback http://127.0.0.1:<port>/... URL",
                    ));
                }
            };
            if let Ok(mut w) = client.web_url.lock() {
                *w = url_opt.clone();
            }
            supervisor::set_web_url(&client.addon_id, url_opt.as_deref());
            state.broadcast_addon_status(&client.addon_id);
            Some(reply_ok(
                id,
                json!({ "announced": true, "web_url": url_opt }),
            ))
        }
        "boards.list" => match state.board_summaries(&client.manifest, &grant, active_epoch) {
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
            } else if state.trusted_board_path(&board_id).is_err() {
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
            let (ext_evicted, ext_raw) = state.replay_snapshot();
            let ext_allowed: Vec<(u64, StreamEvent)> = if cursor.is_some() {
                ext_raw
                    .into_iter()
                    .filter(|(_, ev)| {
                        grants::check_grant(
                            &grant,
                            &client.manifest,
                            active_epoch,
                            ev.topic,
                            Some(&ev.board_id),
                            true,
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let ext_arg = cursor.map(|_| (ext_evicted, ext_allowed.as_slice()));
            let res = client
                .router
                .lock()
                .map_err(|_| "unavailable")
                .and_then(|mut r| r.subscribe_with_external_replay(board_id, topics, cursor, ext_arg));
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

            // Capture replay cut sequence BEFORE collecting rows so concurrent events are never lost.
            let cut_seq = state.current_replay_seq();

            let rows = if board_id == "*" {
                if !grants::check_grant(
                    &grant,
                    &client.manifest,
                    active_epoch,
                    Capability::BoardMulti,
                    None,
                    true,
                ) || !matches!(grant.board_scope, BoardScope::All)
                    || !grants::check_grant(&grant, &client.manifest, active_epoch, topic, None, true)
                {
                    return Some(reply_err(id, "denied", false, "Wildcard snapshot requires board.multi and all-boards scope"));
                }
                let boards = match state.visible_boards(&client.manifest, &grant, active_epoch) {
                    Ok(b) => b,
                    Err(e) => return Some(reply_err(id, "unavailable", true, &e.to_string())),
                };
                let mut all_rows = Vec::new();
                for (bid, project_path) in boards {
                    let mapper = ScopeMapper::new(state.salt_for(&bid));
                    let cached_clashes = state.board_clashes(&bid);
                    if let Ok(mut b_rows) = collect_snapshot_rows(&bid, &project_path, topic, &mapper, &cached_clashes) {
                        all_rows.append(&mut b_rows);
                    }
                }
                all_rows
            } else {
                let Ok(project_path) = state.trusted_board_path(board_id) else {
                    return Some(reply_err(id, "denied", false, "Board is not trusted"));
                };
                if !grants::check_grant(&grant, &client.manifest, active_epoch, topic, Some(board_id), true) {
                    return Some(reply_err(id, "denied", false, "Topic or board not granted"));
                }
                let mapper = ScopeMapper::new(state.salt_for(board_id));
                let cached_clashes = state.board_clashes(board_id);
                match collect_snapshot_rows(board_id, &project_path, topic, &mapper, &cached_clashes) {
                    Ok(r) => r,
                    Err(e) => return Some(reply_err(id, "unavailable", true, &e.to_string())),
                }
            };

            let res = client
                .router
                .lock()
                .map_err(|_| "unavailable")
                .and_then(|mut r| r.start_snapshot_at(board_id.to_owned(), topic, rows, limit, cut_seq));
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
        "inspect.conversation"
        | "inspect.terminal"
        | "inspect.tool"
        | "inspect.file_diff"
        | "inspect.file_history"
        | "inspect.activity_replay" => {
            let Some(board_id) = params.get("board_id").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing board_id"));
            };
            let Ok(project_path) = state.trusted_board_path(board_id) else {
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
                "inspect.file_diff" => inspect::file_diff(&board, params),
                "inspect.file_history" => inspect::file_history(&board, params),
                _ => inspect::activity_replay(&board, params),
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
            let outside = method == "focus.file"
                && params.get("outside_worktree").and_then(Value::as_bool) == Some(true);
            let resolved_board = match params.get("board_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                Some(bid) => state
                    .trusted_board_path(bid)
                    .ok()
                    .map(|p| (bid.to_owned(), p)),
                None if outside => state
                    .visible_boards(&client.manifest, &grant, active_epoch)
                    .ok()
                    .and_then(|v| v.into_iter().next()),
                None => return Some(reply_err(id, "invalid_request", false, "Missing board_id")),
            };
            let Some((board_id, project_path)) = resolved_board else {
                return Some(reply_err(id, "denied", false, "Board is not trusted"));
            };
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::ActionFocus,
                Some(&board_id),
                true,
            ) {
                return Some(reply_err(id, "denied", false, "action.focus not granted"));
            }
            let board = match Board::open_readonly(&project_path) {
                Ok(b) => b,
                Err(e) => return Some(reply_err(id, "unavailable", true, &e.to_string())),
            };
            let res = if method == "focus.session" {
                actions::focus_session(&client.addon_id, &board, &board_id, params, Some(&ui_sink))
            } else {
                actions::focus_file(&client.addon_id, &board, &board_id, params, Some(&ui_sink))
            };
            match res {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "open.url" => {
            let board_id = params.get("board_id").and_then(Value::as_str).filter(|s| !s.is_empty());
            let board_trusted = board_id.is_none_or(|b| state.trusted_board_path(b).is_ok());
            if !grants::check_grant(
                &grant,
                &client.manifest,
                active_epoch,
                Capability::ActionFocus,
                board_id,
                board_trusted,
            ) {
                return Some(reply_err(id, "denied", false, "action.focus not granted"));
            }
            match actions::open_url(&client.addon_id, params, Some(&ui_sink)) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "advice.publish" => {
            let board_id = params.get("board_id").and_then(Value::as_str);
            let board_trusted = board_id.is_some_and(|b| state.trusted_board_path(b).is_ok());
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
            match actions::advice_publish(&client.addon_id, params, Some(&ui_sink)) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "plan.propose" => {
            let board_id = params.get("board_id").and_then(Value::as_str);
            let board_trusted = board_id.is_some_and(|b| state.trusted_board_path(b).is_ok());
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
            match actions::plan_propose(&client.addon_id, params, Some(&ui_sink)) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        "verdict.record" => {
            let Some(board_id) = params.get("board_id").and_then(Value::as_str) else {
                return Some(reply_err(id, "invalid_request", false, "Missing board_id"));
            };
            let Ok(project_path) = state.trusted_board_path(board_id) else {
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
            match actions::ui_slot_update(&client.addon_id, &client.manifest, params, Some(&ui_sink)) {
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
            match actions::ui_panel_post(&client.addon_id, &client.manifest, params, Some(&ui_sink)) {
                Ok(val) => Some(reply_ok(id, val)),
                Err(e) => Some(reply_err(id, "invalid_request", false, &e.to_string())),
            }
        }
        _ => Some(reply_err(id, "unknown_method", false, "Unknown RPC method")),
    }
}

// ---------------------------------------------------------------------------
// Activity classification, context enrichment, and snapshot collection
// ---------------------------------------------------------------------------

fn classify_tool(tool: &str) -> (&'static str, Option<String>, Option<String>) {
    if let Some(rest) = tool.strip_prefix("mcp__") {
        if let Some((server, name)) = rest.split_once("__") {
            return ("mcp", Some(server.to_owned()), Some(name.to_owned()));
        }
        return ("mcp", Some(rest.to_owned()), None);
    }
    let class = match tool {
        "Bash" | "bash" | "run_command" | "shell" | "exec_command" | "Terminal" => "shell",
        "Read" | "read_file" | "view_file" | "view_file_outline" | "view_code_item" => "read",
        "Edit"
        | "Write"
        | "MultiEdit"
        | "NotebookEdit"
        | "edit_file"
        | "write_file"
        | "write_to_file"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "apply_patch" => "edit",
        "Grep" | "Glob" | "grep_search" | "find_by_name" | "list_dir" => "search",
        "WebFetch" | "WebSearch" | "read_url_content" | "search_web" => "web",
        "Agent" | "Task" | "swarm" | "invoke_subagent" => "agent",
        _ => "tool",
    };
    (class, None, None)
}

fn task_root_dir(board: &Board, task: &Task) -> PathBuf {
    let wt = session::folder(&board.project, task.id);
    if task.isolated && wt.is_dir() {
        wt
    } else {
        board.project.clone()
    }
}

fn task_cwd_label(board: &Board, task: &Task) -> String {
    if task.isolated {
        format!(".entomatica/worktrees/{}", task.id)
    } else {
        board
            .project
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace")
            .to_owned()
    }
}

fn derive_wait_info(task: &Task, latest_hook: Option<&Value>) -> (Option<String>, Option<String>) {
    if task.attention == "asked" {
        let tool = latest_hook
            .and_then(|h| h.get("tool"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let ev = latest_hook
            .and_then(|h| h.get("event"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let why = match tool.as_deref() {
            Some("AskUserQuestion") => "question",
            Some("ExitPlanMode") => "plan",
            _ if matches!(ev, "PreToolUse" | "PermissionRequest")
                || task.line.to_ascii_lowercase().contains("permission")
                || task.line.starts_with("Wants to use ") =>
            {
                "permission"
            }
            _ => "question",
        };
        return (Some(why.to_owned()), tool);
    }
    match task.flag.as_str() {
        "limited" => (Some("rate_limit".to_owned()), None),
        "billing" => (Some("billing".to_owned()), None),
        "paused_repeating" => (Some("repeating".to_owned()), None),
        _ => (None, None),
    }
}

fn read_task_context(board: &Board, task_id: u32) -> Option<(ContextSummary, bool)> {
    // Prefer persisted transcript.cursor state if already populated by the engine.
    if let Ok(Some(raw)) = board.fact(task_id, "transcript.cursor") {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(ctx) = val.get("state").and_then(|s| s.get("context")) {
                if let Some(tokens) = ctx.get("tokens").and_then(Value::as_u64) {
                    let limit = ctx.get("limit").and_then(Value::as_u64);
                    let summary = activity::context_summary(tokens, limit);
                    let handoff = ctx
                        .get("handoff_suggested")
                        .and_then(Value::as_bool)
                        .unwrap_or(matches!(summary.cue.as_str(), "warm" | "hot"));
                    return Some((summary, handoff));
                }
            }
        }
    }
    // Fall back to the `context` fact when present.
    if let Ok(Some(raw)) = board.fact(task_id, "context") {
        if let Ok(ctx) = serde_json::from_str::<Value>(&raw) {
            let tokens = ctx
                .get("used_tokens")
                .or_else(|| ctx.get("tokens"))
                .and_then(Value::as_u64);
            if let Some(tokens) = tokens {
                let limit = ctx
                    .get("limit_tokens")
                    .or_else(|| ctx.get("limit"))
                    .and_then(Value::as_u64);
                let summary = activity::context_summary(tokens, limit);
                let handoff = matches!(summary.cue.as_str(), "warm" | "hot");
                return Some((summary, handoff));
            }
        }
    }
    None
}

fn main_task_agent_value(task: &Task) -> Value {
    let state = match task.state.as_str() {
        "running" | "starting" => "running",
        "done" => "completed",
        "failed" => "failed",
        "interrupted" => "interrupted",
        "review" => "quiet",
        other => other,
    };
    json!({
        "id": format!("task:{}", task.id),
        "parent": task.parent.map(|p| format!("task:{p}")),
        "provider": task.provider,
        "role": if task.swarm_mode { "coordinator" } else { "main" },
        "title": task.title,
        "model": if task.model.is_empty() { Value::Null } else { json!(task.model) },
        "effort": if task.effort.is_empty() { Value::Null } else { json!(task.effort) },
        "state": state,
        "doing": task.line,
        "steps": Value::Null,
        "started": task.began,
        "updated": task.updated,
        "ended": if task.state == "done" { Some(task.updated) } else { None::<i64> },
        "cli": false,
        "depth": 0,
        "swarm_phase": task.swarm.as_ref().map(|s| s.state.clone()),
        "swarm_role": if task.swarm_mode { Some("coordinator") } else { None },
        "swarm_task": task.swarm.as_ref().and_then(|s| s.goal.clone()),
        "wake_mode": Value::Null
    })
}

fn project_hook_event_activity(
    board_id: &str,
    board: &Board,
    task: Option<&Task>,
    ev: &BoardEvent,
) -> (Option<Value>, Vec<Value>, Vec<String>) {
    let Ok(note) = serde_json::from_str::<Value>(&ev.data) else {
        return (None, Vec::new(), Vec::new());
    };
    let hook_ev = note.get("event").and_then(Value::as_str).unwrap_or("");
    let tool = note.get("tool").and_then(Value::as_str).unwrap_or("");
    if tool.is_empty() {
        return (None, Vec::new(), Vec::new());
    }
    let state = match hook_ev {
        "PreToolUse" | "PermissionRequest" => "start",
        "PostToolUse" | "PostToolUseFailure" => "end",
        _ => return (None, Vec::new(), Vec::new()),
    };
    let ok = hook_ev != "PostToolUseFailure";
    let (class, mcp_server, mcp_tool) = classify_tool(tool);
    let agent_id = note
        .get("agent")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let call_id = format!("ev-{}", ev.id);
    let at = u64::try_from(ev.at.max(0)).unwrap_or(0);
    let error = if !ok {
        note.get("about")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let call_rec = projection::project_activity_call(
        board_id,
        ev.task,
        agent_id,
        &call_id,
        tool,
        class,
        mcp_server.as_deref(),
        mcp_tool.as_deref(),
        state,
        ok,
        error,
        None,
        agent_id.is_some(),
        None,
        at,
    );

    let mut resources = Vec::new();
    let mut written_paths = Vec::new();
    let root = task
        .map(|t| task_root_dir(board, t))
        .unwrap_or_else(|| board.project.clone());
    let about = note.get("about").and_then(Value::as_str).unwrap_or("");

    if class == "shell" && !about.is_empty() {
        for touch in shell_paths::extract_shell_touches_in(about, Some(&root), Some(&root), None) {
            let is_write = touch.op == "write";
            let (path_opt, url_opt) = if touch.kind == "url" {
                (None, Some(touch.target.as_str()))
            } else {
                (Some(touch.target.as_str()), None)
            };
            if is_write && touch.kind == "file" && !touch.outside_workspace {
                written_paths.push(touch.target.clone());
            }
            resources.push(projection::project_activity_resource(
                board_id,
                ev.task,
                agent_id,
                Some(&call_id),
                touch.kind,
                touch.op,
                path_opt,
                url_opt,
                touch.outside_workspace,
                touch.server.as_deref(),
                at,
            ));
        }
    } else if !about.is_empty() {
        let synthetic_input = match class {
            "edit" | "read" => json!({ "file_path": about }),
            "web" => json!({ "url": about }),
            "search" => json!({ "pattern": about }),
            _ => json!({ "path": about }),
        };
        for touch in shell_paths::extract_arg_touches_in(
            tool,
            &synthetic_input,
            Some(&root),
            Some(&root),
            mcp_server.as_deref(),
        ) {
            let is_write = touch.op == "write";
            let (path_opt, url_opt) = if touch.kind == "url" {
                (None, Some(touch.target.as_str()))
            } else {
                (Some(touch.target.as_str()), None)
            };
            if is_write && touch.kind == "file" && !touch.outside_workspace {
                written_paths.push(touch.target.clone());
            }
            resources.push(projection::project_activity_resource(
                board_id,
                ev.task,
                agent_id,
                Some(&call_id),
                touch.kind,
                touch.op,
                path_opt,
                url_opt,
                touch.outside_workspace,
                touch.server.as_deref(),
                at,
            ));
        }
    }

    (Some(call_rec), resources, written_paths)
}

fn collect_git_clashes(board_id: &str, project_path: &Path, has_isolated_open: bool) -> Vec<(String, Value)> {
    if !has_isolated_open {
        return Vec::new();
    }
    let Ok(mut rw_board) = Board::open(project_path) else {
        return Vec::new();
    };
    let Ok(radar) = conflicts::radar(&mut rw_board) else {
        return Vec::new();
    };
    let now = time::now_u64();
    let mut out = Vec::new();
    for tr in &radar.tasks {
        for path in &tr.conflicts_with_main {
            let key = format!("git:{}:main:{path}", tr.id);
            out.push((
                key,
                projection::project_activity_clash(board_id, tr.id, None, path, "git", now),
            ));
        }
        for pair in &tr.conflicts_with {
            for path in &pair.files {
                let key = format!("git:{}:{}:{path}", tr.id, pair.id);
                out.push((
                    key,
                    projection::project_activity_clash(board_id, tr.id, Some(pair.id), path, "git", now),
                ));
            }
        }
    }
    out
}

fn collect_snapshot_rows(
    board_id: &str,
    project_path: &Path,
    topic: Capability,
    mapper: &ScopeMapper,
    cached_clashes: &[Value],
) -> Result<Vec<Value>> {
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
                let latest_hook = if t.attention == "asked" {
                    board
                        .newest(t.id, "hook")
                        .ok()
                        .flatten()
                        .and_then(|e| serde_json::from_str::<Value>(&e.data).ok())
                } else {
                    None
                };
                let (wait_why, wait_tool) = derive_wait_info(t, latest_hook.as_ref());
                let ctx = read_task_context(&board, t.id);
                let cwd_label = task_cwd_label(&board, t);
                let extra = TaskEnrichment {
                    board_id: Some(board_id),
                    cwd_label: Some(&cwd_label),
                    wait_why: wait_why.as_deref(),
                    wait_tool: wait_tool.as_deref(),
                    context_tokens: ctx.as_ref().map(|(c, _)| c.used_tokens),
                    context_limit: ctx.as_ref().and_then(|(c, _)| c.limit_tokens),
                    context_percent: ctx.as_ref().and_then(|(c, _)| c.percent),
                };
                rows.push(projection::project_task_view_enriched(t, &wt_rel, &branch, &extra));
            }
            Ok(rows)
        }
        Capability::BoardProcesses => {
            let snap = board.snapshot_readonly()?;
            let mut rows = Vec::new();
            for t in &snap.tasks {
                if t.state == "done" {
                    continue;
                }
                let proc_path = board.processes(t.id);
                if !proc_path.is_file() {
                    continue;
                }
                let mut reader = procs::Reader::default();
                let _ = reader.advance(&proc_path);
                for p in reader.all.values() {
                    let mut safe = p.clone();
                    safe.command = redact_display(&safe.command);
                    rows.push(projection::project_proc_event_for_board(
                        Some(board_id),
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
            let task_map: HashMap<u32, &Task> = snap.tasks.iter().map(|t| (t.id, t)).collect();

            for t in &snap.tasks {
                let is_done = t.state == "done";
                let live = matches!(t.state.as_str(), "starting" | "running" | "interrupted");

                // 1. Main task agent ("agent") for all tasks; scan subagents/transcripts only for
                //    open (non-done) tasks so multi-board snapshots stay fast (<50ms).
                rows.push(projection::project_activity_agent(
                    board_id,
                    t.id,
                    &main_task_agent_value(t),
                ));
                if is_done {
                    continue;
                }
                for a in agents::list(&board, t.id, live) {
                    rows.push(projection::project_activity_agent(board_id, t.id, &a));
                }

                // 2. Context summary ("context").
                let latest_hook = if t.attention == "asked" {
                    board
                        .newest(t.id, "hook")
                        .ok()
                        .flatten()
                        .and_then(|e| serde_json::from_str::<Value>(&e.data).ok())
                } else {
                    None
                };
                let (wait_why, wait_tool) = derive_wait_info(t, latest_hook.as_ref());
                if let Some((ctx, handoff)) = read_task_context(&board, t.id) {
                    rows.push(projection::project_activity_context(
                        board_id,
                        t.id,
                        &format!("task:{}", t.id),
                        &ctx,
                        handoff,
                        wait_why.as_deref(),
                        wait_tool.as_deref(),
                        (!t.model.is_empty()).then_some(t.model.as_str()),
                        (!t.effort.is_empty()).then_some(t.effort.as_str()),
                    ));
                }

                // 3. Loaded instruction files & recorded written files ("resource").
                if let Ok(Some(tp)) = board.fact(t.id, "transcript.path") {
                    let tp_path = PathBuf::from(&tp);
                    if tp_path.is_file() {
                        let at = u64::try_from(t.updated.max(0)).unwrap_or(0);
                        for inst in shell_paths::extract_instruction_files(&tp_path) {
                            rows.push(projection::project_activity_resource(
                                board_id,
                                t.id,
                                None,
                                None,
                                "instruction",
                                "read",
                                Some(&inst),
                                None,
                                inst.starts_with("~/"),
                                None,
                                at,
                            ));
                        }
                    }
                }
                if let Ok(Some(act_raw)) = board.fact(t.id, "activity") {
                    if let Ok(act) = serde_json::from_str::<Value>(&act_raw) {
                        if let Some(files) = act.get("files").and_then(Value::as_array) {
                            let at = u64::try_from(t.updated.max(0)).unwrap_or(0);
                            for f in files.iter().filter_map(Value::as_str).take(50) {
                                rows.push(projection::project_activity_resource(
                                    board_id,
                                    t.id,
                                    None,
                                    None,
                                    "file",
                                    "write",
                                    Some(f),
                                    None,
                                    f.starts_with("~/"),
                                    None,
                                    at,
                                ));
                            }
                        }
                    }
                }
            }

            // 4. Recent hook calls & tool resource touches ("call" + "resource").
            if let Ok(recent) = board.latest(100) {
                for ev in recent {
                    if ev.kind != "hook" {
                        continue;
                    }
                    let task_opt = task_map.get(&ev.task).copied();
                    if task_opt.is_some_and(|t| t.state == "done") {
                        continue;
                    }
                    let (call_opt, mut res_list, _) = project_hook_event_activity(
                        board_id,
                        &board,
                        task_opt,
                        &ev,
                    );
                    if let Some(c) = call_opt {
                        rows.push(c);
                    }
                    rows.append(&mut res_list);
                }
            }

            // 5. Latest cached git conflict clashes ("clash") computed asynchronously by LivePump.
            rows.extend(cached_clashes.iter().cloned());

            Ok(rows)
        }
        _ => Ok(Vec::new()),
    }
}

// ---------------------------------------------------------------------------
// Live Multi-Board Event Pump (Zero-idle-polling when unsubscribed)
// ---------------------------------------------------------------------------

fn file_fingerprint(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), mtime))
}

fn bump_rev(revision: &mut u64) -> u64 {
    *revision = revision.saturating_add(1);
    *revision
}

struct BoardPumpState {
    board: Option<Board>,
    cached_snap: Option<crate::board::Snapshot>,
    has_live_tasks: bool,
    has_open_tasks: bool,
    has_isolated_open: bool,
    synced_topics: HashSet<Capability>,
    revision: u64,
    initialized: bool,
    last_data_version: i64,
    last_event_id: i64,
    task_views: HashMap<u32, Value>,
    db_contexts: HashMap<u32, (ContextSummary, bool)>,
    transcript_paths: HashMap<u32, PathBuf>,
    proc_readers: HashMap<(u32, u32), procs::Reader>,
    proc_views: HashMap<(u32, String), Value>,
    agent_views: HashMap<String, Value>,
    agent_readers: HashMap<u32, agents::Kept>,
    context_views: HashMap<u32, Value>,
    transcript_cursors: HashMap<u32, TranscriptCursor>,
    instruction_files_seen: HashMap<u32, HashSet<String>>,
    instruction_file_meta: HashMap<u32, (PathBuf, u64, u128)>,
    live_writers: HashMap<String, Vec<(u32, u64)>>,
    git_clashes: HashMap<String, Value>,
    last_agents_at: Option<Instant>,
    last_radar_at: Option<Instant>,
    telemetry_seen: HashSet<String>,
}

impl Default for BoardPumpState {
    fn default() -> Self {
        Self {
            board: None,
            cached_snap: None,
            has_live_tasks: false,
            has_open_tasks: false,
            has_isolated_open: false,
            synced_topics: HashSet::new(),
            revision: 0,
            initialized: false,
            last_data_version: -1,
            last_event_id: 0,
            task_views: HashMap::new(),
            db_contexts: HashMap::new(),
            transcript_paths: HashMap::new(),
            proc_readers: HashMap::new(),
            proc_views: HashMap::new(),
            agent_views: HashMap::new(),
            agent_readers: HashMap::new(),
            context_views: HashMap::new(),
            transcript_cursors: HashMap::new(),
            instruction_files_seen: HashMap::new(),
            instruction_file_meta: HashMap::new(),
            live_writers: HashMap::new(),
            git_clashes: HashMap::new(),
            last_agents_at: None,
            last_radar_at: None,
            telemetry_seen: HashSet::new(),
        }
    }
}

#[derive(Default)]
pub(crate) struct LivePump {
    boards: HashMap<String, BoardPumpState>,
}

impl LivePump {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Runs one change-diffed poll cycle across ONLY boards & topics with active subscribers.
    /// Does zero disk/SQLite I/O when no add-on holds an active subscription.
    pub(crate) fn tick(&mut self, server: &BusServer) {
        let subs = server.state.active_subscriptions();
        if subs.is_empty() {
            self.boards.clear();
            return;
        }
        let Ok(trusted) = server.state.trusted_boards() else {
            return;
        };

        let mut board_topics: HashMap<String, (PathBuf, HashSet<Capability>)> = HashMap::new();
        for (sub_board, cap) in subs {
            if sub_board == "*" {
                for (bid, path) in &trusted {
                    board_topics
                        .entry(bid.clone())
                        .or_insert_with(|| (path.clone(), HashSet::new()))
                        .1
                        .insert(cap);
                }
            } else if let Some((_, path)) = trusted.iter().find(|(id, _)| id == &sub_board) {
                board_topics
                    .entry(sub_board)
                    .or_insert_with(|| (path.clone(), HashSet::new()))
                    .1
                    .insert(cap);
            }
        }

        // Prune pump state (and close readonly SQLite handles) for boards no longer subscribed.
        self.boards.retain(|bid, _| board_topics.contains_key(bid));

        for (board_id, (project_path, topics)) in board_topics {
            let st = self.boards.entry(board_id.clone()).or_default();
            Self::poll_board(server, &board_id, &project_path, &topics, st);
        }
    }

    fn poll_board(
        server: &BusServer,
        board_id: &str,
        project_path: &Path,
        topics: &HashSet<Capability>,
        st: &mut BoardPumpState,
    ) {
        if st.board.as_ref().is_none_or(|b| b.project != project_path) {
            st.board = Board::open_readonly(project_path).ok();
            st.cached_snap = None;
            st.last_data_version = -1;
        }
        let Some(board_ref) = st.board.as_ref() else {
            return;
        };
        let Ok(data_ver) = board_ref
            .conn()
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
        else {
            st.board = None;
            st.cached_snap = None;
            return;
        };

        let want_tasks = topics.contains(&Capability::BoardTasks);
        let want_procs = topics.contains(&Capability::BoardProcesses);
        let want_activity = topics.contains(&Capability::BoardActivity);
        let want_telemetry = topics.iter().any(|t| t.tier() == 1);

        let new_topic = topics.iter().any(|t| !st.synced_topics.contains(t));
        let db_changed = !st.initialized
            || new_topic
            || st.cached_snap.is_none()
            || data_ver != st.last_data_version;

        let agents_due = !st.initialized
            || new_topic
            || st
                .last_agents_at
                .is_none_or(|t| t.elapsed() >= AGENTS_POLL_INTERVAL);
        let radar_due = want_activity
            && (st.has_isolated_open || !st.git_clashes.is_empty())
            && st
                .last_radar_at
                .is_none_or(|t| t.elapsed() >= RADAR_INTERVAL);

        // Dormant board fast path: 1 PRAGMA data_version (~2us), zero snapshot/table/fs scans.
        if !db_changed
            && !st.has_live_tasks
            && !radar_due
            && !(want_procs && st.has_open_tasks)
        {
            return;
        }

        let mut max_ev_id = st.last_event_id;
        if db_changed {
            let Ok(snap) = board_ref.snapshot_readonly() else {
                st.board = None;
                st.cached_snap = None;
                return;
            };
            max_ev_id = board_ref.last_event().unwrap_or(st.last_event_id);
            st.has_live_tasks = snap
                .tasks
                .iter()
                .any(|t| matches!(t.state.as_str(), "starting" | "running" | "interrupted"));
            st.has_open_tasks = snap.tasks.iter().any(|t| t.state != "done");
            st.has_isolated_open = snap.tasks.iter().any(|t| t.isolated && t.state != "done");

            // Refresh DB-backed context facts & transcript paths only for open (non-done) tasks.
            st.db_contexts.clear();
            st.transcript_paths.clear();
            for t in &snap.tasks {
                if t.state == "done" {
                    continue;
                }
                if let Some(ctx) = read_task_context(board_ref, t.id) {
                    st.db_contexts.insert(t.id, ctx);
                }
                if let Ok(Some(tp)) = board_ref.fact(t.id, "transcript.path") {
                    if !tp.is_empty() {
                        st.transcript_paths.insert(t.id, PathBuf::from(tp));
                    }
                }
            }
            st.cached_snap = Some(snap);
        }

        let (Some(board), Some(snap)) = (st.board.as_ref(), st.cached_snap.as_ref()) else {
            return;
        };

        let task_map: HashMap<u32, &Task> = snap.tasks.iter().map(|t| (t.id, t)).collect();
        let now = time::now_u64();

        // Advance incremental TranscriptCursor for live tasks without a DB context fact
        // (stat-short-circuited on transcript file length & mtime).
        let mut live_contexts: HashMap<u32, (ContextSummary, bool)> = st.db_contexts.clone();
        if want_tasks || want_activity {
            for t in &snap.tasks {
                let live = matches!(t.state.as_str(), "starting" | "running" | "interrupted");
                if !live || live_contexts.contains_key(&t.id) {
                    continue;
                }
                if let Some(tp_path) = st.transcript_paths.get(&t.id) {
                    if let Some(pk) = ProviderKind::of(&t.provider) {
                        let cursor = st
                            .transcript_cursors
                            .entry(t.id)
                            .or_insert_with(|| TranscriptCursor::new(tp_path, pk));
                        if &cursor.path != tp_path {
                            *cursor = TranscriptCursor::new(tp_path, pk);
                        }
                        let _ = cursor.advance();
                        if let Some(ref u) = cursor.state.context {
                            let sum = activity::context_summary(u.tokens, u.limit);
                            live_contexts.insert(t.id, (sum, u.handoff_suggested));
                        }
                    }
                }
            }
            st.transcript_cursors.retain(|id, _| task_map.contains_key(id));
        }

        // 1. board.tasks diffing (only when DB changed)
        if want_tasks && db_changed {
            let mut seen_ids = HashSet::with_capacity(snap.tasks.len());
            for t in &snap.tasks {
                seen_ids.insert(t.id);
                let (wt_rel, branch) = if t.isolated {
                    (format!(".entomatica/worktrees/{}", t.id), format!("entomatica/{}", t.id))
                } else {
                    (String::new(), String::new())
                };
                let latest_hook = if t.attention == "asked" {
                    board
                        .newest(t.id, "hook")
                        .ok()
                        .flatten()
                        .and_then(|e| serde_json::from_str::<Value>(&e.data).ok())
                } else {
                    None
                };
                let (wait_why, wait_tool) = derive_wait_info(t, latest_hook.as_ref());
                let ctx = live_contexts.get(&t.id);
                let cwd_label = task_cwd_label(board, t);
                let extra = TaskEnrichment {
                    board_id: Some(board_id),
                    cwd_label: Some(&cwd_label),
                    wait_why: wait_why.as_deref(),
                    wait_tool: wait_tool.as_deref(),
                    context_tokens: ctx.map(|(c, _)| c.used_tokens),
                    context_limit: ctx.and_then(|(c, _)| c.limit_tokens),
                    context_percent: ctx.and_then(|(c, _)| c.percent),
                };
                let view = projection::project_task_view_enriched(t, &wt_rel, &branch, &extra);
                if st.task_views.get(&t.id) != Some(&view) {
                    st.task_views.insert(t.id, view.clone());
                    let rev = bump_rev(&mut st.revision);
                    server.publish_event(&StreamEvent {
                        board_id: board_id.to_owned(),
                        topic: Capability::BoardTasks,
                        op: Op::Upsert,
                        revision: rev,
                        coalesce_key: Some(format!("task:{}", t.id)),
                        record: view,
                    });
                }
            }
            let removed: Vec<u32> = st
                .task_views
                .keys()
                .copied()
                .filter(|id| !seen_ids.contains(id))
                .collect();
            for id in removed {
                st.task_views.remove(&id);
                let rev = bump_rev(&mut st.revision);
                server.publish_event(&StreamEvent {
                    board_id: board_id.to_owned(),
                    topic: Capability::BoardTasks,
                    op: Op::Delete,
                    revision: rev,
                    coalesce_key: Some(format!("task:{id}")),
                    record: json!({ "board_id": board_id, "id": id }),
                });
            }
        }

        // 2. board.processes incremental JSONL deltas (open tasks + one final flush on done)
        if want_procs {
            for t in &snap.tasks {
                let had_reader = st.proc_readers.contains_key(&(t.id, t.attempt));
                if t.state == "done" && !had_reader {
                    continue;
                }
                let proc_path = board.processes(t.id);
                if !proc_path.is_file() {
                    if t.state == "done" {
                        st.proc_readers.remove(&(t.id, t.attempt));
                    }
                    continue;
                }
                let reader = st.proc_readers.entry((t.id, t.attempt)).or_default();
                let _ = reader.advance(&proc_path);
                let watched = reader.watched;
                let shared = reader.shared;
                let procs_snapshot: Vec<_> = reader.all.values().cloned().collect();
                for mut p in procs_snapshot {
                    p.command = redact_display(&p.command);
                    let view = projection::project_proc_event_for_board(
                        Some(board_id),
                        t.id,
                        t.attempt,
                        watched,
                        shared,
                        &p,
                    );
                    let key = (t.id, p.id.clone());
                    if st.proc_views.get(&key) != Some(&view) {
                        st.proc_views.insert(key, view.clone());
                        let rev = bump_rev(&mut st.revision);
                        server.publish_event(&StreamEvent {
                            board_id: board_id.to_owned(),
                            topic: Capability::BoardProcesses,
                            op: Op::Upsert,
                            revision: rev,
                            coalesce_key: Some(format!("proc:{}:{}", t.id, p.id)),
                            record: view,
                        });
                    }
                }
                if t.state == "done" {
                    st.proc_readers.remove(&(t.id, t.attempt));
                }
            }
            st.proc_readers.retain(|(tid, _), _| task_map.contains_key(tid));
            st.proc_views.retain(|(tid, _), _| task_map.contains_key(tid));
        }

        // 3. board.activity (all 5 variants: agent, call, resource, clash, context)
        if want_activity {
            let mut seen_agents = HashSet::new();
            let scan_subagents = agents_due;
            if scan_subagents {
                st.last_agents_at = Some(Instant::now());
            }

            for t in &snap.tasks {
                let live = matches!(t.state.as_str(), "starting" | "running" | "interrupted");

                // 3a. "agent": main task agent (only re-diffed on db_changed) + throttled subagents
                let main_key = format!("{}:task:{}", t.id, t.id);
                seen_agents.insert(main_key.clone());
                if db_changed {
                    let main_val = projection::project_activity_agent(
                        board_id,
                        t.id,
                        &main_task_agent_value(t),
                    );
                    if st.agent_views.get(&main_key) != Some(&main_val) {
                        st.agent_views.insert(main_key.clone(), main_val.clone());
                        let rev = bump_rev(&mut st.revision);
                        server.publish_event(&StreamEvent {
                            board_id: board_id.to_owned(),
                            topic: Capability::BoardActivity,
                            op: Op::Upsert,
                            revision: rev,
                            coalesce_key: Some(format!("agent:{main_key}")),
                            record: main_val,
                        });
                    }
                }

                if t.state != "done" && scan_subagents && (live || db_changed || !st.initialized) {
                    for a in st.agent_readers.entry(t.id).or_default().list(board, t.id, live) {
                        let aid = a.get("id").and_then(Value::as_str).unwrap_or("");
                        if aid.is_empty() {
                            continue;
                        }
                        let akey = format!("{}:{aid}", t.id);
                        seen_agents.insert(akey.clone());
                        let aval = projection::project_activity_agent(board_id, t.id, &a);
                        if st.agent_views.get(&akey) != Some(&aval) {
                            st.agent_views.insert(akey.clone(), aval.clone());
                            let rev = bump_rev(&mut st.revision);
                            server.publish_event(&StreamEvent {
                                board_id: board_id.to_owned(),
                                topic: Capability::BoardActivity,
                                op: Op::Upsert,
                                revision: rev,
                                coalesce_key: Some(format!("agent:{akey}")),
                                record: aval,
                            });
                        }
                    }
                } else {
                    let prefix = format!("{}:", t.id);
                    for k in st.agent_views.keys() {
                        if k.starts_with(&prefix) {
                            seen_agents.insert(k.clone());
                        }
                    }
                }

                // 3b. "context": context usage + wait state (open tasks only)
                if t.state != "done" {
                    if let Some((ctx, handoff)) = live_contexts.get(&t.id) {
                        let latest_hook = if t.attention == "asked" {
                            board
                                .newest(t.id, "hook")
                                .ok()
                                .flatten()
                                .and_then(|e| serde_json::from_str::<Value>(&e.data).ok())
                        } else {
                            None
                        };
                        let (wait_why, wait_tool) = derive_wait_info(t, latest_hook.as_ref());
                        let cval = projection::project_activity_context(
                            board_id,
                            t.id,
                            &format!("task:{}", t.id),
                            ctx,
                            *handoff,
                            wait_why.as_deref(),
                            wait_tool.as_deref(),
                            (!t.model.is_empty()).then_some(t.model.as_str()),
                            (!t.effort.is_empty()).then_some(t.effort.as_str()),
                        );
                        if st.context_views.get(&t.id) != Some(&cval) {
                            st.context_views.insert(t.id, cval.clone());
                            let rev = bump_rev(&mut st.revision);
                            server.publish_event(&StreamEvent {
                                board_id: board_id.to_owned(),
                                topic: Capability::BoardActivity,
                                op: Op::Upsert,
                                revision: rev,
                                coalesce_key: Some(format!("context:{}", t.id)),
                                record: cval,
                            });
                        }
                    }
                }

                // 3c. "resource" (instruction files from transcript, stat-fingerprinted + throttled)
                if t.state != "done" && scan_subagents {
                    if let Some(tp_path) = st.transcript_paths.get(&t.id) {
                        if let Some((len, mtime)) = file_fingerprint(tp_path) {
                            let unchanged = st.instruction_file_meta.get(&t.id).is_some_and(
                                |(p, l, m)| p == tp_path && *l == len && *m == mtime,
                            );
                            if !unchanged {
                                st.instruction_file_meta
                                    .insert(t.id, (tp_path.clone(), len, mtime));
                                let newly_seen: Vec<String> = {
                                    let seen_set =
                                        st.instruction_files_seen.entry(t.id).or_default();
                                    shell_paths::extract_instruction_files(tp_path)
                                        .into_iter()
                                        .filter(|inst| seen_set.insert(inst.clone()))
                                        .collect()
                                };
                                for inst in newly_seen {
                                    let rec = projection::project_activity_resource(
                                        board_id,
                                        t.id,
                                        None,
                                        None,
                                        "instruction",
                                        "read",
                                        Some(&inst),
                                        None,
                                        inst.starts_with("~/"),
                                        None,
                                        now,
                                    );
                                    let rev = bump_rev(&mut st.revision);
                                    server.publish_event(&StreamEvent {
                                        board_id: board_id.to_owned(),
                                        topic: Capability::BoardActivity,
                                        op: Op::Upsert,
                                        revision: rev,
                                        coalesce_key: None,
                                        record: rec,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            st.instruction_file_meta.retain(|id, _| task_map.contains_key(id));
            st.agent_readers.retain(|id, _| task_map.get(id).is_some_and(|t| t.state != "done"));

            // Emit Delete tombstones for removed agents.
            let removed_agents: Vec<String> = st
                .agent_views
                .keys()
                .filter(|k| !seen_agents.contains(*k))
                .cloned()
                .collect();
            for k in removed_agents {
                if let Some(prev) = st.agent_views.remove(&k) {
                    let rev = bump_rev(&mut st.revision);
                    server.publish_event(&StreamEvent {
                        board_id: board_id.to_owned(),
                        topic: Capability::BoardActivity,
                        op: Op::Delete,
                        revision: rev,
                        coalesce_key: Some(format!("agent:{k}")),
                        record: json!({
                            "type": "agent",
                            "board_id": board_id,
                            "task_id": prev.get("task_id"),
                            "id": prev.get("id")
                        }),
                    });
                }
            }

            // 3d. "call", "resource", and live_write "clash" from new board events.
            if db_changed && max_ev_id > st.last_event_id {
                let start_after = if st.initialized {
                    st.last_event_id
                } else {
                    max_ev_id.saturating_sub(50)
                };
                if let Ok(events) = board.events(None, start_after, 200) {
                    for ev in events {
                        if ev.id > st.last_event_id {
                            st.last_event_id = ev.id;
                        }
                        if ev.kind != "hook" {
                            continue;
                        }
                        let (call_opt, resources, written_paths) = project_hook_event_activity(
                            board_id,
                            board,
                            task_map.get(&ev.task).copied(),
                            &ev,
                        );
                        if let Some(call_rec) = call_opt {
                            let rev = bump_rev(&mut st.revision);
                            server.publish_event(&StreamEvent {
                                board_id: board_id.to_owned(),
                                topic: Capability::BoardActivity,
                                op: Op::Upsert,
                                revision: rev,
                                coalesce_key: None,
                                record: call_rec,
                            });
                        }
                        for res_rec in resources {
                            let rev = bump_rev(&mut st.revision);
                            server.publish_event(&StreamEvent {
                                board_id: board_id.to_owned(),
                                topic: Capability::BoardActivity,
                                op: Op::Upsert,
                                revision: rev,
                                coalesce_key: None,
                                record: res_rec,
                            });
                        }
                        for wpath in written_paths {
                            let ev_at = u64::try_from(ev.at.max(0)).unwrap_or(now);
                            let writers = st.live_writers.entry(wpath.clone()).or_default();
                            writers.retain(|(_, ts)| ev_at.saturating_sub(*ts) <= LIVE_WRITE_WINDOW_SECS);
                            let other_task = writers
                                .iter()
                                .rev()
                                .find(|(tid, _)| *tid != ev.task)
                                .map(|(tid, _)| *tid);
                            if !writers.iter().any(|(tid, _)| *tid == ev.task) {
                                writers.push((ev.task, ev_at));
                            }
                            if let Some(other) = other_task {
                                let clash_rec = projection::project_activity_clash(
                                    board_id,
                                    ev.task,
                                    Some(other),
                                    &wpath,
                                    "live_write",
                                    ev_at,
                                );
                                let rev = bump_rev(&mut st.revision);
                                server.publish_event(&StreamEvent {
                                    board_id: board_id.to_owned(),
                                    topic: Capability::BoardActivity,
                                    op: Op::Upsert,
                                    revision: rev,
                                    coalesce_key: Some(format!("live_clash:{}:{other}:{wpath}", ev.task)),
                                    record: clash_rec,
                                });
                            }
                        }
                    }
                }
            }

            // 3e. Git "clash" via Conflict Radar (throttled to every 5s, only when isolated tasks exist).
            let radar_now_due = (st.has_isolated_open || !st.git_clashes.is_empty())
                && st
                    .last_radar_at
                    .is_none_or(|t| t.elapsed() >= RADAR_INTERVAL);
            if radar_now_due {
                st.last_radar_at = Some(Instant::now());
                let fresh_clashes =
                    collect_git_clashes(board_id, project_path, st.has_isolated_open);
                server.state.set_board_clashes(
                    board_id,
                    fresh_clashes.iter().map(|(_, v)| v.clone()).collect(),
                );
                let mut seen_clashes = HashSet::with_capacity(fresh_clashes.len());
                for (ckey, crec) in fresh_clashes {
                    seen_clashes.insert(ckey.clone());
                    // Key encodes (board, task, other_task, path); don't re-emit merely because `at` moved.
                    if !st.git_clashes.contains_key(&ckey) {
                        st.git_clashes.insert(ckey.clone(), crec.clone());
                        let rev = bump_rev(&mut st.revision);
                        server.publish_event(&StreamEvent {
                            board_id: board_id.to_owned(),
                            topic: Capability::BoardActivity,
                            op: Op::Upsert,
                            revision: rev,
                            coalesce_key: Some(ckey),
                            record: crec,
                        });
                    }
                }
                let cleared: Vec<String> = st
                    .git_clashes
                    .keys()
                    .filter(|k| !seen_clashes.contains(*k))
                    .cloned()
                    .collect();
                for ckey in cleared {
                    if let Some(prev) = st.git_clashes.remove(&ckey) {
                        let rev = bump_rev(&mut st.revision);
                        server.publish_event(&StreamEvent {
                            board_id: board_id.to_owned(),
                            topic: Capability::BoardActivity,
                            op: Op::Delete,
                            revision: rev,
                            coalesce_key: Some(ckey),
                            record: prev,
                        });
                    }
                }
            }
        }

        // 4. Tier-1 telemetry.{lifecycle,shape,model,usage,outcome} (only when DB changed)
        if want_telemetry && db_changed {
            let mapper = ScopeMapper::new(server.state.salt_for(board_id));
            if let Ok(records) = measurement::export_board_records(board) {
                for raw in records {
                    if let Ok(Some((cap, rec))) =
                        projection::project_measurement_record(&mapper, &raw)
                    {
                        if !topics.contains(&cap) || !projection::is_tier1_safe_record(cap, &rec) {
                            continue;
                        }
                        let key = format!(
                            "{}:{}:{}",
                            cap.as_str(),
                            rec.get("event_id").and_then(Value::as_str).unwrap_or(""),
                            rec.get("revision").and_then(Value::as_u64).unwrap_or(0)
                        );
                        if st.telemetry_seen.insert(key) {
                            let rev = bump_rev(&mut st.revision);
                            server.publish_event(&StreamEvent {
                                board_id: board_id.to_owned(),
                                topic: cap,
                                op: Op::Upsert,
                                revision: rev,
                                coalesce_key: None,
                                record: rec,
                            });
                        }
                    }
                }
            }
        }

        st.last_data_version = data_ver;
        if db_changed && max_ev_id > st.last_event_id {
            st.last_event_id = max_ev_id;
        }
        st.synced_topics.extend(topics.iter().copied());
        st.initialized = true;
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

    // Auto-start all enabled + auto_start managed add-ons.
    server.auto_start_enabled();

    let mut pump = LivePump::new();
    while server.is_running() {
        // Exit cleanly if our bus.json (or ENTOMATICA_HOME) was removed or superseded.
        let still_owner = bus_file()
            .ok()
            .and_then(|p| fsx::read_json_or_default::<BusInfo>(&p).ok())
            .is_some_and(|cur| cur.pid == pid);
        if !still_owner {
            break;
        }
        server.tick_supervisor();
        pump.tick(&server);
        thread::sleep(PUMP_TICK);
    }

    // Shut down children/listener/socket before removing bus.json so callers waiting for
    // bus.json removal do not race with bus.lock still held during shutdown.
    server.shutdown();
    remove_bus_file(pid);
    Ok(json!({
        "v": PROTOCOL,
        "stopped": true,
        "pid": pid
    }))
}

fn control_call_response(method: &str, params: Value) -> Result<Option<Value>> {
    let Some(info) = read_bus_file()? else {
        return Ok(None);
    };
    let ep = Endpoint {
        name: info.endpoint,
        token: info.token,
    };
    let Ok(stream) = wire::connect(&ep) else {
        return Ok(None);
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
    let raw = codec::read_frame(&mut link.recv)?;
    let resp = codec::decode(&raw)?;
    if let Some(err) = resp.get("error") {
        let detail = err
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("Control RPC failed");
        anyhow::bail!("{detail}");
    }
    Ok(resp.get("result").cloned())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn stop_via_control() -> Result<bool> {
    Ok(control_call_response("shutdown", json!({ "reason": "stop" }))?.is_some())
}

pub(crate) fn notify_reload_via_control(addon_id: &str, reason: &str) -> Result<bool> {
    Ok(control_call_response(
        "control.reload_grants",
        json!({ "addon_id": addon_id, "reason": reason }),
    )?
    .is_some())
}

pub(crate) fn control_start_addon(addon_id: &str) -> Result<Option<Value>> {
    control_call_response("control.start_addon", json!({ "addon_id": addon_id }))
}

pub(crate) fn control_stop_addon(addon_id: &str) -> Result<Option<Value>> {
    control_call_response("control.stop_addon", json!({ "addon_id": addon_id }))
}

pub(crate) fn control_status(addon_id: Option<&str>) -> Result<Option<Value>> {
    let params = match addon_id {
        Some(id) => json!({ "addon_id": id }),
        None => json!({}),
    };
    control_call_response("control.status", params)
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

    fn send_rpc(link: &mut Link, req: &Value) -> Result<Value> {
        let frame = codec::encode(req)?;
        link.send.write_all(&frame)?;
        link.send.flush()?;
        let raw = codec::read_frame(&mut link.recv)?;
        codec::decode(&raw)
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

        let stalled_stream = wire::connect(&ep)?;
        let _ = stalled_stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut stalled = Link::new(stalled_stream);
        let hello = json!({
            "id": "h1",
            "method": "hello",
            "params": { "protocol": 2, "token": ep.token, "addon_id": "example.stalled-probe", "version": "0.1.0", "mode": "companion", "nonce": "n1" }
        });
        let _ = send_rpc(&mut stalled, &hello)?;
        let sub = json!({
            "id": "s1",
            "method": "subscribe",
            "params": { "board_id": board_id, "topics": ["telemetry.lifecycle"] }
        });
        let _ = send_rpc(&mut stalled, &sub)?;

        let healthy_stream = wire::connect(&ep)?;
        let _ = healthy_stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut healthy = Link::new(healthy_stream);
        let _ = send_rpc(&mut healthy, &hello)?;
        let _ = send_rpc(&mut healthy, &sub)?;

        let payload = "x".repeat(32 * 1024);
        let t0 = Instant::now();
        for rev in 1..=64u64 {
            server.publish_event(&StreamEvent {
                board_id: board_id.clone(),
                topic: Capability::TelemetryLifecycle,
                op: Op::Upsert,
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

        let ev = codec::decode(&codec::read_frame(&mut healthy.recv)?)?;
        assert_eq!(ev["method"], "event");

        let t1 = Instant::now();
        server.notify_grants_changed("example.stalled-probe", 99, "revoked");
        server.shutdown();
        assert!(t1.elapsed() < Duration::from_secs(2), "revoke/shutdown deadlocked on stalled client");
        drop(stalled);
        drop(healthy);
        Ok(())
    }

    #[test]
    fn a_stopped_addon_is_not_running_while_its_connection_lingers() -> Result<()> {
        if crate::program::find(std::ffi::OsStr::new("node")).is_err() {
            return Ok(());
        }
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let root = crate::util::path::plain_path(&tmp.path().canonicalize()?);
        let home = root.join("home");
        std::fs::create_dir_all(&home)?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        let id = "example.stop-probe";
        let addon_dir = root.join("addon");
        std::fs::create_dir_all(&addon_dir)?;
        std::fs::write(addon_dir.join("addon.js"), "setInterval(() => {}, 1000);\n")?;
        std::fs::write(
            addon_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": id,
                "name": "Stop Probe",
                "version": "0.1.0",
                "description": "Stop test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "hybrid",
                "entry": { "node": "addon.js" },
                "requires": ["board.tasks"],
                "optional": [],
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        registry::link(&addon_dir)?;
        registry::enable(id, &["board.tasks".into()], false, None, false, Some("volatile"))?;

        let ep = make_endpoint()?;
        let mut server = BusServer::start(Endpoint { name: ep.name.clone(), token: ep.token.clone() })?;
        let call = |method: &str| dispatch_control_method(&server.state, &json!("c"), method, &json!({ "addon_id": id })).0;
        assert_eq!(call("control.start_addon")["result"]["state"], "running");
        // The test holds the add-on's connection, so it outlives the process that the stop ends.
        let stream = wire::connect(&ep)?;
        let _ = stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut held = Link::new(stream);
        send_rpc(&mut held, &json!({
            "id": "h1", "method": "hello",
            "params": { "protocol": 2, "token": ep.token, "addon_id": id, "version": "0.1.0", "mode": "hybrid", "nonce": "n1" }
        }))?;
        assert_eq!(call("control.status")["result"]["connected"], true);

        assert_eq!(call("control.stop_addon")["result"]["was_running"], true);
        let after = call("control.status");
        assert_eq!(after["result"]["running"], false);
        assert_eq!(after["result"]["state"], "stopped");
        server.shutdown();
        Ok(())
    }

    #[test]
    fn a_record_has_one_identity_live_and_in_snapshots() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        let proj = tempfile::tempdir()?;
        let proj_dir = proj.path().canonicalize()?;
        Board::init(&proj_dir, 2)?;
        let board = Board::open(&proj_dir)?;
        home::trust(&board)?;
        let board_id = board.pref("board")?.expect("board id");
        let kept = home.join("measurement").join(&board_id).join("kept");
        std::fs::create_dir_all(&kept)?;
        let record = json!({
            "task_id": "task-1", "event_id": "event-1", "revision": 1, "root_id": "task-1", "worker_id": "worker-1",
            "source": "example", "body": { "topic": "task.lifecycle", "record": { "state": "running", "elapsed_ms": 5 } }
        });
        std::fs::write(kept.join(format!("m-{}-30.jsonl", time::now_u64() / 86_400)), format!("{record}\n"))?;

        let bundle = tempfile::tempdir()?;
        std::fs::write(
            bundle.path().join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.identity-probe",
                "name": "Identity Probe",
                "version": "0.1.0",
                "description": "Stable identity test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "companion",
                "requires": ["telemetry.lifecycle"],
                "optional": [],
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        registry::install(bundle.path())?;
        let topic = "telemetry.lifecycle";
        registry::enable("example.identity-probe", &[topic.to_owned()], false, Some(&board_id), false, Some("volatile"))?;

        let ep = make_endpoint()?;
        let mut server = BusServer::start(Endpoint { name: ep.name.clone(), token: ep.token.clone() })?;
        let stream = wire::connect(&ep)?;
        let _ = stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut probe = Link::new(stream);
        send_rpc(&mut probe, &json!({
            "id": "h1", "method": "hello",
            "params": { "protocol": 2, "token": ep.token, "addon_id": "example.identity-probe", "version": "0.1.0", "mode": "companion", "nonce": "n1" }
        }))?;
        let ask = json!({ "id": "p1", "method": "snapshot", "params": { "board_id": board_id, "topic": topic } });
        let snapshot = send_rpc(&mut probe, &ask)?;
        let cut = snapshot["result"]["cut_cursor"].clone();
        send_rpc(&mut probe, &json!({
            "id": "s1", "method": "subscribe", "params": { "board_id": board_id, "topics": [topic], "cursor": cut }
        }))?;
        LivePump::new().tick(&server);
        let live = codec::decode(&codec::read_frame(&mut probe.recv)?)?;

        assert_eq!(live["method"], "event");
        assert!(live["params"]["record"]["event_id"].is_string());
        assert_eq!(live["params"]["record"], snapshot["result"]["records"][0]);
        server.shutdown();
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
        let _ = send_rpc(
            &mut link,
            &json!({
                "id": "h1",
                "method": "hello",
                "params": { "protocol": 2, "token": ep.token, "addon_id": "example.overflow-probe", "version": "0.1.0", "mode": "companion", "nonce": "n1" }
            }),
        )?;

        let mut huge = vec![b'a'; codec::MAX_FRAME_BYTES + 128];
        huge.push(b'\n');
        let _ = link.send.write_all(&huge);
        let _ = link.send.flush();

        let resp = codec::decode(&codec::read_frame(&mut link.recv)?)?;
        assert_eq!(resp["error"]["code"], "overflow");
        server.shutdown();
        Ok(())
    }

    #[test]
    fn valid_loopback_web_url_rejects_remote_and_malformed() {
        assert!(valid_loopback_web_url("http://127.0.0.1:43210/?token=abc"));
        assert!(valid_loopback_web_url("http://localhost:8080/panel"));
        assert!(valid_loopback_web_url("http://[::1]:9000/"));
        assert!(!valid_loopback_web_url("https://evil.example.com/"));
        assert!(!valid_loopback_web_url("http://127.0.0.1:0/"));
        assert!(!valid_loopback_web_url("http://127.0.0.1:8080/bad\nline"));
        assert!(!valid_loopback_web_url("javascript:alert(1)"));
    }

    /// A Windows connect waits for a pipe that has open ends but no listener, and a client that
    /// never reads keeps its end open. Every caller of `shutdown` must still return.
    #[test]
    fn a_second_shutdown_returns_while_a_client_holds_its_pipe() -> Result<()> {
        let ep = make_endpoint()?;
        let mut server = BusServer::start(Endpoint { name: ep.name.clone(), token: ep.token.clone() })?;
        let mut ui = Link::new(wire::connect(&ep)?);
        let hello = send_rpc(
            &mut ui,
            &json!({
                "id": "h1",
                "method": "hello",
                "params": { "protocol": 2, "token": ep.token, "addon_id": UI_HOST_ID, "role": "ui_host", "version": "1", "nonce": "n1" }
            }),
        )?;
        assert_eq!(hello["result"]["ui_host"], true);
        let (done, finished) = std::sync::mpsc::channel();
        thread::spawn(move || {
            server.shutdown();
            server.shutdown();
            let _ = done.send(());
        });
        let returned = finished.recv_timeout(Duration::from_secs(20));
        drop(ui);
        assert!(returned.is_ok(), "the second shutdown waited for a listener that had gone");
        Ok(())
    }

    #[test]
    fn ui_host_bidirectional_dispatch_wildcard_snapshot_and_live_pump() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        // Create two trusted boards.
        let p1 = tmp.path().join("proj-a");
        let p2 = tmp.path().join("proj-b");
        std::fs::create_dir_all(&p1)?;
        std::fs::create_dir_all(&p2)?;
        let p1 = p1.canonicalize()?;
        let p2 = p2.canonicalize()?;
        Board::init(&p1, 2)?;
        Board::init(&p2, 2)?;
        let b1 = Board::open(&p1)?;
        let b2 = Board::open(&p2)?;
        home::trust(&b1)?;
        home::trust(&b2)?;
        let bid1 = b1.pref("board")?.expect("bid1");
        let bid2 = b2.pref("board")?.expect("bid2");
        b1.conn().execute(
            "INSERT INTO tasks(title, prompt, state, provider, model, attempt, isolated, place, attention, line, created, updated, needs, reports) \
             VALUES ('Task A', 'prompt A', 'running', 'claude', 'opus', 1, 0, 'panel', 'working', 'editing', unixepoch(), unixepoch(), '', 0)",
            [],
        )?;
        b2.conn().execute(
            "INSERT INTO tasks(title, prompt, state, provider, model, attempt, isolated, place, attention, line, created, updated, needs, reports) \
             VALUES ('Task B', 'prompt B', 'queued', 'codex', 'gpt-5', 1, 0, 'panel', 'idle', '', unixepoch(), unixepoch(), '', 0)",
            [],
        )?;

        // Link a dev add-on with multi-board + UI capabilities.
        let addon_dir = tmp.path().join("monitor-dev");
        std::fs::create_dir_all(addon_dir.join("ui"))?;
        std::fs::write(addon_dir.join("ui/page.html"), "<html></html>")?;
        std::fs::write(addon_dir.join("addon.js"), "process.exit(0);\n")?;
        std::fs::write(
            addon_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.monitor-test",
                "name": "Monitor Test",
                "version": "2.0.0",
                "description": "Integration probe",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "hybrid",
                "entry": { "node": "addon.js" },
                "requires": ["board.tasks", "board.activity", "board.multi", "ui.slots", "ui.panel", "action.focus"],
                "optional": [],
                "ui": {
                    "panels": [{ "id": "monitor", "title": "Monitor", "entry": "ui/page.html", "placements": ["floating", "tab"], "default_placement": "floating" }],
                    "slots": [{ "id": "pill", "mount": "bar.pill" }]
                },
                "storage": { "requested": true, "retention_options": ["volatile", "30d"], "default_retention": "30d" }
            }))?,
        )?;
        let linked = registry::link(&addon_dir)?;
        assert_eq!(linked["linked"], true);

        // Enable WITHOUT --board or --all-boards -> defaults cleanly to BoardScope::All!
        let en = registry::enable(
            "example.monitor-test",
            &[
                "board.tasks".into(),
                "board.activity".into(),
                "board.multi".into(),
                "ui.slots".into(),
                "ui.panel".into(),
                "action.focus".into(),
            ],
            false,
            None,
            false,
            Some("30d"),
        )?;
        assert_eq!(en["board_scope"]["kind"], "all");

        let ep = make_endpoint()?;
        let mut server = BusServer::start(Endpoint {
            name: ep.name.clone(),
            token: ep.token.clone(),
        })?;

        // 1. Connect UI host.
        let ui_stream = wire::connect(&ep)?;
        let _ = ui_stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut ui = Link::new(ui_stream);
        let ui_hello = send_rpc(
            &mut ui,
            &json!({
                "id": "uh1",
                "method": "hello",
                "params": { "protocol": 2, "token": ep.token, "addon_id": UI_HOST_ID, "role": "ui_host", "version": "1", "nonce": "un1" }
            }),
        )?;
        assert_eq!(ui_hello["result"]["ui_host"], true);

        // 2. Connect add-on.
        let addon_stream = wire::connect(&ep)?;
        let _ = addon_stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut addon = Link::new(addon_stream);
        let a_hello = send_rpc(
            &mut addon,
            &json!({
                "id": "ah1",
                "method": "hello",
                "params": { "protocol": 2, "token": ep.token, "addon_id": "example.monitor-test", "version": "2.0.0", "mode": "hybrid", "nonce": "an1" }
            }),
        )?;
        assert_eq!(a_hello["result"]["boards"].as_array().map(Vec::len), Some(2));
        // Drain addon.status push on ui_host from addon connect.
        let _ = codec::decode(&codec::read_frame(&mut ui.recv)?)?;

        // 3. Wildcard board_id="*" snapshot returns tasks from BOTH boards, and cut_cursor works in subscribe!
        let snap = send_rpc(
            &mut addon,
            &json!({ "id": "sn1", "method": "snapshot", "params": { "board_id": "*", "topic": "board.tasks", "limit": 50 } }),
        )?;
        let recs = snap["result"]["records"].as_array().expect("records");
        assert_eq!(recs.len(), 2);
        let cut = snap["result"]["cut_cursor"].as_str().expect("cut_cursor").to_owned();
        let sub = send_rpc(
            &mut addon,
            &json!({ "id": "sub1", "method": "subscribe", "params": { "board_id": "*", "topics": ["board.tasks", "board.activity"], "cursor": cut } }),
        )?;
        assert!(sub["result"]["stream"].is_string());

        // 4. Add-on calls announce_surface -> reflected in ui_host control.status!
        let ann = send_rpc(
            &mut addon,
            &json!({ "id": "ann1", "method": "control.announce_surface", "params": { "web_url": "http://127.0.0.1:45123/" } }),
        )?;
        assert_eq!(ann["result"]["announced"], true);
        let status_push = codec::decode(&codec::read_frame(&mut ui.recv)?)?;
        assert_eq!(status_push["method"], "ui_dispatch");
        assert_eq!(status_push["params"]["op"], "addon.status");

        let ctrl_status = send_rpc(
            &mut ui,
            &json!({ "id": "cs1", "method": "control.status", "params": { "addon_id": "example.monitor-test" } }),
        )?;
        assert_eq!(ctrl_status["result"]["connected"], true);
        assert_eq!(ctrl_status["result"]["web_url"], "http://127.0.0.1:45123/");

        // 5. Add-on calls ui.panel.post -> UI host receives live ui_dispatch immediately!
        let post = send_rpc(
            &mut addon,
            &json!({
                "id": "pp1",
                "method": "ui.panel.post",
                "params": { "panel_id": "monitor", "message": { "v": 1, "type": "hello", "ratio": 0.75 } }
            }),
        )?;
        assert_eq!(post["result"]["posted"], true);
        let disp = codec::decode(&codec::read_frame(&mut ui.recv)?)?;
        assert_eq!(disp["method"], "ui_dispatch");
        assert_eq!(disp["params"]["op"], "ui.panel.post");
        assert_eq!(disp["params"]["message"]["ratio"], 0.75);

        // 6. UI host sends ui.host_event -> Add-on receives live ui.event immediately!
        let uev = send_rpc(
            &mut ui,
            &json!({
                "id": "ue1",
                "method": "ui.host_event",
                "params": {
                    "addon_id": "example.monitor-test",
                    "source": "panel",
                    "panel_id": "monitor",
                    "event": "panel_opened",
                    "payload": { "width": 1200 }
                }
            }),
        )?;
        assert_eq!(uev["result"]["delivered"], true);
        let got_ui_ev = codec::decode(&codec::read_frame(&mut addon.recv)?)?;
        assert_eq!(got_ui_ev["method"], "ui.event");
        assert_eq!(got_ui_ev["params"]["event"], "panel_opened");

        // 7. LivePump ticks and emits live board.tasks + board.activity events when board changes!
        let mut pump = LivePump::new();
        pump.tick(&server);
        // Drain initial upserts from pump.
        let ev_first = codec::decode(&codec::read_frame(&mut addon.recv)?)?;
        assert_eq!(ev_first["method"], "event");
        assert!(matches!(
            ev_first["params"]["board_id"].as_str(),
            Some(b) if b == bid1 || b == bid2
        ));

        // Insert a hook event on board 1 and re-tick pump -> emits live "call" activity!
        b1.conn().execute(
            "INSERT INTO events(task, at, kind, data) VALUES (1, unixepoch(), 'hook', '{\"event\":\"PostToolUse\",\"tool\":\"Edit\",\"about\":\"src/main.rs\"}')",
            [],
        )?;
        pump.tick(&server);
        let mut saw_call = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let Ok(raw) = codec::read_frame(&mut addon.recv) else {
                break;
            };
            let v = codec::decode(&raw)?;
            if v["method"] == "event"
                && v["params"]["topic"] == "board.activity"
                && v["params"]["record"]["type"] == "call"
                && v["params"]["record"]["tool"] == "Edit"
            {
                saw_call = true;
                break;
            }
        }
        assert!(saw_call, "expected LivePump to emit live board.activity 'call' event");

        // 8. Per-task card.badge slots are keyed by (addon_id, slot_id, board_id, task_id) so
        //    multiple task badges coexist, clearing one leaves the other for reconnecting ui_host,
        //    and disconnecting the add-on emits clear dispatches carrying board_id + task_id.
        let _ = server.state.dispatch_ui(&json!({
            "op": "ui.slot.update",
            "addon_id": "example.monitor-test",
            "slot_id": "badge",
            "mount": "card.badge",
            "board_id": bid1,
            "task_id": 1,
            "descriptor": { "kind": "badge", "label": "clash-1", "tone": "warn" }
        }));
        let _ = server.state.dispatch_ui(&json!({
            "op": "ui.slot.update",
            "addon_id": "example.monitor-test",
            "slot_id": "badge",
            "mount": "card.badge",
            "board_id": bid1,
            "task_id": 2,
            "descriptor": { "kind": "badge", "label": "clash-2", "tone": "error" }
        }));
        // Clear task 1's badge; task 2's badge must remain in slot_cache.
        let _ = server.state.dispatch_ui(&json!({
            "op": "ui.slot.update",
            "addon_id": "example.monitor-test",
            "slot_id": "badge",
            "mount": "card.badge",
            "board_id": bid1,
            "task_id": 1,
            "descriptor": Value::Null
        }));
        // Connect a second UI host -> must immediately replay task 2's surviving badge!
        let ui2_stream = wire::connect(&ep)?;
        let _ = ui2_stream.set_recv_timeout(Some(Duration::from_secs(5)));
        let mut ui2 = Link::new(ui2_stream);
        let ui2_hello = send_rpc(
            &mut ui2,
            &json!({
                "id": "uh2",
                "method": "hello",
                "params": { "protocol": 2, "token": ep.token, "addon_id": UI_HOST_ID, "role": "ui_host", "version": "1", "nonce": "un2" }
            }),
        )?;
        assert_eq!(ui2_hello["result"]["ui_host"], true);
        let replayed_slot = codec::decode(&codec::read_frame(&mut ui2.recv)?)?;
        assert_eq!(replayed_slot["method"], "ui_dispatch");
        assert_eq!(replayed_slot["params"]["op"], "ui.slot.update");
        assert_eq!(replayed_slot["params"]["board_id"], bid1);
        assert_eq!(replayed_slot["params"]["task_id"], 2);
        assert_eq!(replayed_slot["params"]["descriptor"]["label"], "clash-2");

        // Clearing addon slots must include board_id + task_id on the clear dispatch.
        server.state.clear_addon_slots("example.monitor-test");
        let cleared = codec::decode(&codec::read_frame(&mut ui2.recv)?)?;
        assert_eq!(cleared["method"], "ui_dispatch");
        assert_eq!(cleared["params"]["op"], "ui.slot.update");
        assert_eq!(cleared["params"]["board_id"], bid1);
        assert_eq!(cleared["params"]["task_id"], 2);
        assert!(cleared["params"]["descriptor"].is_null());

        // 9. ui_host sending `shutdown` must cleanly receive its RPC reply before bus exits!
        let sd = send_rpc(
            &mut ui2,
            &json!({ "id": "sd1", "method": "shutdown", "params": {} }),
        )?;
        assert_eq!(sd["id"], "sd1");
        assert!(sd.get("result").is_some(), "expected clean shutdown result, got: {sd}");
        assert!(sd.get("error").is_none());

        server.shutdown();
        Ok(())
    }
}
