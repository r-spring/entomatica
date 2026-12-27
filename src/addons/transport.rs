//! One host per approved installation, workspace and grant epoch. Drop the
//! entire host on trust loss. No durable cursor, board handle or package I/O.

use super::{
    codec::{decode, encode, MAX_COUNT},
    LIFECYCLE, TOPICS,
};
use anyhow::{anyhow, bail, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const INVALID: &str = "invalid_request";
const EXPIRED: &str = "cursor_expired";
const OVERFLOW: &str = "overflow";
const FIVE_SECONDS: Duration = Duration::from_secs(5);
const MAX_CALLS: usize = 16;
const MAX_STREAMS: usize = 5;
const MAX_PENDING: usize = 256;
// Reject an oversized board as a whole, matching the projector's limit.
const MAX_TASKS: usize = 4096;
const PAGE: usize = 50;

// Two cuts (current + frozen), five replay windows and all queued replies
// plus one outbound host call. Token alphabet/length bounds below keep each
// row under 512 wire bytes, so every 50-row page fits without splitting.
const _: () = assert!(PAGE * 512 + 512 < super::MAX_BYTES);
const _: () = assert!(
    2 * MAX_TASKS * 512 + MAX_STREAMS * MAX_PENDING * 1024 + (MAX_CALLS + 1) * super::MAX_BYTES
        <= 16 * 1024 * 1024
);

type Wire<T> = Result<T, &'static str>;

fn random_token() -> Wire<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| "unavailable")?;
    Ok(format!("{:032x}", u128::from_le_bytes(bytes)))
}

fn token(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn key(value: &Value) -> Wire<&str> {
    value.as_str().filter(|s| token(s)).ok_or(INVALID)
}

fn fields(value: &Value, names: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|m| m.len() == names.len() && names.iter().all(|name| m.contains_key(*name)))
}

fn optional<'a>(params: &'a Value, required: &str, opt: &str) -> Wire<Option<&'a str>> {
    if fields(params, &[required]) {
        Ok(None)
    } else if fields(params, &[required, opt]) {
        key(&params[opt]).map(Some)
    } else {
        Err(INVALID)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    task_id: String,
    event_id: String,
    revision: u64,
    state: String,
    elapsed_ms: u64,
}

impl Record {
    fn parse(value: Value) -> Result<Self> {
        ensure!(value.is_object(), INVALID);
        let row: Self = serde_json::from_value(value).map_err(|_| anyhow!(INVALID))?;
        ensure!(
            token(&row.task_id)
                && token(&row.event_id)
                && (1..=MAX_COUNT).contains(&row.revision)
                && row.elapsed_ms <= MAX_COUNT
                && matches!(
                    row.state.as_str(),
                    "queued" | "starting" | "running" | "review" | "failed" | "done"
                ),
            INVALID
        );
        Ok(row)
    }
}

struct Stream {
    id: String,
    cursor: String,
    live: bool,
    ack: u64,
    // The first sent entries have been handed to the writer. ACK removes
    // entries from the front. Reconnecting rewinds sent, never the sequence.
    sent: usize,
    pending: VecDeque<Vec<u8>>,
}

impl Stream {
    fn push(&mut self, record: &Record) -> Result<()> {
        let seq = self.ack + self.pending.len() as u64 + 1;
        ensure!(
            seq <= MAX_COUNT && self.pending.len() < MAX_PENDING,
            OVERFLOW
        );
        let bytes = encode(&json!({"method":"event","params":{
            "stream":self.id, "seq":seq, "topic":LIFECYCLE, "record":record
        }}))?;
        ensure!(bytes.len() <= 1024, OVERFLOW);
        self.pending.push_back(bytes);
        Ok(())
    }

    fn acknowledge(&mut self, seq: u64) -> Wire<Value> {
        let advance = ack_advance(self.ack, self.sent, seq).ok_or(INVALID)?;
        if advance > 0 {
            self.cursor = random_token()?;
            self.pending.drain(..advance);
            self.sent -= advance;
            self.ack = seq;
        }
        Ok(json!({"cursor":self.cursor}))
    }
}

fn ack_advance(last: u64, sent: usize, seq: u64) -> Option<usize> {
    let count = usize::try_from(seq.checked_sub(last)?).ok()?;
    (seq > 0 && seq <= MAX_COUNT && count <= sent).then_some(count)
}

struct Cut {
    rows: VecDeque<Record>,
    page: Option<String>,
}

#[derive(PartialEq)]
enum Phase {
    Hello,
    Active,
    Stopping,
    Stopped,
}

struct Call {
    id: String,
    deadline: Instant,
    unsent: Option<Vec<u8>>,
}

impl Call {
    fn new(method: &str, params: Value, deadline: Instant) -> Result<Self> {
        let id = random_token().map_err(|e| anyhow!(e))?;
        let frame = encode(&json!({"id":id,"method":method,"params":params}))?;
        Ok(Self {
            id,
            deadline,
            unsent: Some(frame),
        })
    }
}

pub(super) struct Host {
    id: String,
    nonce: String,
    phase: Phase,
    call: Option<Call>,
    next_health: Instant,
    stale: bool,
    gaps: u64,
    replies: VecDeque<(String, Vec<u8>)>,
    current: BTreeMap<String, Record>,
    cut: Option<Cut>,
    streams: VecDeque<Stream>,
    expired: VecDeque<String>,
}

impl Host {
    pub(super) fn new(id: &str, now: Instant) -> Result<Self> {
        ensure!(super::valid_id(id), INVALID);
        let nonce = random_token().map_err(|e| anyhow!(e))?;
        let call = Call::new(
            "hello",
            json!({
                "protocol":1, "nonce":nonce, "grants":[LIFECYCLE]
            }),
            now + FIVE_SECONDS,
        )?;
        Ok(Self {
            id: id.into(),
            nonce,
            phase: Phase::Hello,
            call: Some(call),
            next_health: now + FIVE_SECONDS,
            stale: false,
            gaps: 0,
            replies: VecDeque::new(),
            current: BTreeMap::new(),
            cut: None,
            streams: VecDeque::new(),
            expired: VecDeque::new(),
        })
    }

    pub(super) fn active(&self) -> bool {
        self.phase == Phase::Active
    }
    pub(super) fn stopped(&self) -> bool {
        self.phase == Phase::Stopped
    }
    pub(super) fn stale(&self) -> bool {
        self.stale
    }
    pub(super) fn gaps(&self) -> u64 {
        self.gaps
    }
    pub(super) fn subscriptions(&self) -> usize {
        self.streams.iter().filter(|s| s.live).count()
    }
    pub(super) fn lag(&self) -> usize {
        self.streams.iter().map(|s| s.pending.len()).sum()
    }

    pub(super) fn tick(&mut self, now: Instant) -> Result<()> {
        if self.call.as_ref().is_some_and(|c| now >= c.deadline) {
            self.stale = true;
            bail!("unavailable");
        }
        if self.active() && self.call.is_none() && now >= self.next_health {
            self.call = Some(Call::new("health", json!({}), now + FIVE_SECONDS)?);
        }
        Ok(())
    }

    pub(super) fn shutdown(&mut self, now: Instant) -> Result<()> {
        if self.phase == Phase::Stopping || self.stopped() {
            return Ok(());
        }
        self.replies.clear();
        self.current.clear();
        self.cut = None;
        self.streams.clear();
        self.expired.clear();
        self.call = None;
        if self.active() {
            self.phase = Phase::Stopping;
            self.call = Some(Call::new(
                "shutdown",
                json!({"reason":"stop"}),
                now + Duration::from_secs(2),
            )?);
        } else {
            self.phase = Phase::Stopped;
        }
        Ok(())
    }

    pub(super) fn receive(&mut self, frame: &[u8], now: Instant) -> Result<()> {
        self.tick(now)?;
        let input = decode(frame)?;
        let id = key(&input["id"]).map_err(|e| anyhow!(e))?;
        if input.get("method").is_none() {
            let call = self.call.as_ref().ok_or_else(|| anyhow!(INVALID))?;
            ensure!(
                call.unsent.is_none() && id == call.id && fields(&input, &["id", "result"]),
                INVALID
            );
            let result = &input["result"];
            match self.phase {
                Phase::Hello => {
                    ensure!(result["protocol"] == 1, "unsupported_version");
                    ensure!(
                        result == &json!({"id":self.id,"nonce":self.nonce,"protocol":1}),
                        INVALID
                    );
                    self.phase = Phase::Active;
                }
                Phase::Active => {
                    ensure!(
                        fields(result, &["state", "accepted", "dropped"])
                            && matches!(result["state"].as_str(), Some("active" | "stale"))
                            && result["accepted"].is_u64()
                            && result["dropped"].is_u64(),
                        INVALID
                    );
                    self.stale = result["state"] == "stale";
                }
                Phase::Stopping => {
                    ensure!(fields(result, &[]), INVALID);
                    self.phase = Phase::Stopped;
                }
                Phase::Stopped => bail!(INVALID),
            }
            self.call = None;
            self.next_health = now + FIVE_SECONDS;
            return Ok(());
        }
        ensure!(self.active(), INVALID);
        ensure!(self.replies.len() < MAX_CALLS, OVERFLOW);
        ensure!(
            !self.replies.iter().any(|(pending, _)| pending == id),
            INVALID
        );
        let reply = match self.request(&input) {
            Ok(result) => json!({"id":id, "result":result}),
            Err(code) => json!({"id":id, "error":{"code":code, "retryable":code=="unavailable"}}),
        };
        self.replies.push_back((id.to_owned(), encode(&reply)?));
        Ok(())
    }

    fn request(&mut self, input: &Value) -> Wire<Value> {
        let p = &input["params"];
        if !fields(input, &["id", "method", "params"]) || !p.is_object() {
            return Err(INVALID);
        }
        match input["method"].as_str().ok_or(INVALID)? {
            "subscribe" => {
                let cursor = optional(p, "topics", "cursor")?;
                let topics = p["topics"].as_array().ok_or(INVALID)?;
                let mut seen = HashSet::new();
                if topics.is_empty()
                    || topics.len() > TOPICS.len()
                    || topics.iter().any(|v| {
                        !v.as_str()
                            .is_some_and(|s| TOPICS.contains(&s) && seen.insert(s))
                    })
                {
                    return Err(INVALID);
                }
                if topics.len() != 1 || topics[0] != LIFECYCLE {
                    return Err("denied");
                }
                self.subscribe(cursor)
            }
            "snapshot" => {
                let page = optional(p, "topic", "page")?;
                let topic = p["topic"].as_str().ok_or(INVALID)?;
                if !TOPICS.contains(&topic) {
                    return Err(INVALID);
                }
                if topic != LIFECYCLE {
                    return Err("denied");
                }
                self.snapshot(page)
            }
            "ack" if fields(p, &["seq", "stream"]) => {
                let id = key(&p["stream"])?;
                let seq = p["seq"].as_u64().ok_or(INVALID)?;
                if self.expired.iter().any(|s| s == id) {
                    return Err(OVERFLOW);
                }
                self.streams
                    .iter_mut()
                    .find(|s| s.live && s.id == id)
                    .ok_or(INVALID)?
                    .acknowledge(seq)
            }
            "ack" | "hello" | "shutdown" | "health" | "event" => Err(INVALID),
            _ => Err("unknown_method"),
        }
    }

    fn reserve(&mut self, live: bool) -> Wire<()> {
        if self.streams.len() >= MAX_STREAMS {
            return Err(OVERFLOW);
        }
        self.streams.push_back(Stream {
            id: random_token()?,
            cursor: random_token()?,
            live,
            ack: 0,
            sent: 0,
            pending: VecDeque::new(),
        });
        Ok(())
    }

    fn subscribe(&mut self, cursor: Option<&str>) -> Wire<Value> {
        let stream: &Stream = if let Some(cursor) = cursor {
            let stream = self
                .streams
                .iter_mut()
                .find(|s| s.cursor == cursor)
                .ok_or(EXPIRED)?;
            if !stream.live {
                if !self.cut.as_ref().is_some_and(|cut| cut.page.is_none()) {
                    return Err(EXPIRED);
                }
                self.cut = None;
                stream.live = true;
            }
            stream.sent = 0;
            stream
        } else {
            self.reserve(true)?;
            self.streams.back().ok_or(OVERFLOW)?
        };
        Ok(json!({"stream":stream.id,"topics":[LIFECYCLE]}))
    }

    fn snapshot(&mut self, page: Option<&str>) -> Wire<Value> {
        if page.is_none() {
            // Reserve replay capacity at the cut, before handing out any page.
            self.streams.retain(|s| s.live);
            self.cut = None;
            self.reserve(false)?;
            self.cut = Some(Cut {
                rows: self.current.values().cloned().collect(),
                page: None,
            });
        }
        let stream = self.streams.iter().find(|s| !s.live).ok_or(EXPIRED)?;
        let cut = self.cut.as_mut().ok_or(EXPIRED)?;
        if page != cut.page.as_deref() {
            return Err(EXPIRED);
        }
        let n = cut.rows.len().min(PAGE);
        cut.page = if cut.rows.len() > n {
            Some(random_token()?)
        } else {
            None
        };
        let records: Vec<_> = cut.rows.drain(..n).collect();
        Ok(json!({"records":records, "next":cut.page, "cursor":stream.cursor}))
    }

    /// Replace an entire projected cut. There is no database reader on the
    /// transport and no path back to the transaction that produced this cut.
    pub(super) fn update(&mut self, records: Vec<Value>) -> Result<()> {
        ensure!(self.active() || self.phase == Phase::Hello, "revoked");
        ensure!(records.len() <= MAX_TASKS, OVERFLOW);
        let mut next = BTreeMap::new();
        let mut ids = HashSet::new();
        let mut changes = Vec::new();
        for value in records {
            let row = Record::parse(value)?;
            ensure!(ids.insert(row.event_id.clone()), INVALID);
            if let Some(old) = self.current.get(&row.task_id) {
                ensure!(
                    old == &row || (old.event_id == row.event_id && old.revision < row.revision),
                    INVALID
                );
            }
            if self.current.get(&row.task_id) != Some(&row) {
                changes.push(row.clone());
            }
            ensure!(next.insert(row.task_id.clone(), row).is_none(), INVALID);
        }
        let removed = self
            .current
            .keys()
            .filter(|id| !next.contains_key(*id))
            .count();
        self.current = next;
        self.distribute(&changes, removed)
    }

    /// Preserve every committed revision, even when a single task changes
    /// more than once between supervisor ticks.
    pub(super) fn apply(&mut self, changes: Vec<super::projection::Change>) -> Result<()> {
        use super::projection::Change;
        ensure!(self.active() || self.phase == Phase::Hello, "revoked");
        let mut records = Vec::with_capacity(changes.len());
        let mut removed = 0;
        for change in changes {
            match change {
                Change::Upsert(value) => {
                    let row = Record::parse(value)?;
                    if let Some(previous) = self.current.get(&row.task_id) {
                        ensure!(
                            previous.event_id == row.event_id
                                && previous.revision + 1 == row.revision,
                            INVALID
                        );
                    } else {
                        ensure!(row.revision == 1 && self.current.len() < MAX_TASKS, INVALID);
                    }
                    self.current.insert(row.task_id.clone(), row.clone());
                    records.push(row);
                }
                Change::Removed(id) => {
                    ensure!(self.current.remove(&id).is_some(), INVALID);
                    removed += 1;
                }
            }
        }
        self.distribute(&records, removed)
    }

    fn distribute(&mut self, changes: &[Record], removed: usize) -> Result<()> {
        for _ in 0..self.streams.len() {
            let Some(mut stream) = self.streams.pop_front() else {
                break;
            };
            let pending = stream.pending.len();
            // Protocol 1 has no tombstones. Force a fresh cut on removal,
            // instead of leaving a counter with an invisible stale task.
            if removed > 0
                || pending + changes.len() > MAX_PENDING
                || stream.ack + (pending + changes.len()) as u64 > MAX_COUNT
            {
                self.gaps = self
                    .gaps
                    .saturating_add((pending + changes.len() + removed) as u64);
                if !stream.live {
                    self.cut = None;
                }
                if self.expired.len() == MAX_STREAMS {
                    self.expired.pop_front();
                }
                self.expired.push_back(stream.id);
                continue;
            }
            for row in changes {
                stream.push(row)?;
            }
            self.streams.push_back(stream);
        }
        Ok(())
    }

    /// Pull one frame only when the grant has been rechecked and the writer
    /// can take it. Rotate event streams to avoid starving later subscribers.
    pub(super) fn poll(&mut self) -> Option<Vec<u8>> {
        if let Some(bytes) = self.call.as_mut().and_then(|call| call.unsent.take()) {
            return Some(bytes);
        }
        if let Some((_, reply)) = self.replies.pop_front() {
            return Some(reply);
        }
        for _ in 0..self.streams.len() {
            self.streams.rotate_left(1);
            let stream = self.streams.back_mut()?;
            if stream.live {
                if let Some(bytes) = stream.pending.get(stream.sent) {
                    stream.sent += 1;
                    return Some(bytes.clone());
                }
            }
        }
        None
    }
}

#[cfg(kani)]
#[kani::proof]
fn acknowledged_prefix_cannot_exceed_delivered_prefix() {
    let (last, sent, seq): (u64, usize, u64) = (kani::any(), kani::any(), kani::any());
    if let Some(n) = ack_advance(last, sent, seq) {
        assert!(n <= sent && seq > 0 && seq <= MAX_COUNT);
        assert_eq!(last.checked_add(n as u64), Some(seq));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(host: &mut Host) -> Result<Value> {
        decode(&host.poll().ok_or_else(|| anyhow!("missing frame"))?)
    }

    fn active(now: Instant) -> Result<Host> {
        let mut host = Host::new("example.counter", now)?;
        let hello = next(&mut host)?;
        let response = json!({"id":hello["id"],"result":{
            "id":"example.counter", "protocol":1, "nonce":hello["params"]["nonce"]
        }});
        host.receive(&encode(&response)?, now)?;
        Ok(host)
    }

    fn call(host: &mut Host, now: Instant, method: &str, params: Value) -> Result<Value> {
        host.receive(
            &encode(&json!({"id":"a","method":method,"params":params}))?,
            now,
        )?;
        next(host)
    }

    fn rows(n: usize, revision: u64) -> Vec<Value> {
        (0..n)
            .map(|i| {
                json!({
                    "task_id":format!("t{i:03}"), "event_id":format!("e{i:03}"),
                    "revision":revision,"state":"starting","elapsed_ms":0
                })
            })
            .collect()
    }

    #[test]
    fn ordered_changes_preserve_transient_states_and_invalidate_on_delete() -> Result<()> {
        let now = Instant::now();
        let mut host = active(now)?;
        let mut projector = super::super::projection::Projector::new();
        let _ = call(&mut host, now, "subscribe", json!({"topics":[LIFECYCLE]}))?;
        host.apply(projector.project_changes(vec![
            (3, Some("queued".into())),
            (3, Some("starting".into())),
            (3, Some("queued".into())),
        ])?)?;
        for (index, state) in ["queued", "starting", "queued"].into_iter().enumerate() {
            let event = next(&mut host)?;
            assert_eq!(event["params"]["record"]["state"], state);
            assert_eq!(event["params"]["record"]["revision"], index + 1);
        }
        host.apply(projector.project_changes(vec![(3, None)])?)?;
        assert_eq!(host.subscriptions(), 0);
        assert!(host.gaps() > 0);
        Ok(())
    }

    #[test]
    fn snapshot_freezes_cut_and_retains_intervening_changes() -> Result<()> {
        let now = Instant::now();
        let mut host = active(now)?;
        host.update(rows(51, 1))?;
        let first = call(&mut host, now, "snapshot", json!({"topic":LIFECYCLE}))?;
        let cut = &first["result"];
        assert_eq!(cut["records"].as_array().map(Vec::len), Some(PAGE));
        let subscribe = json!({"topics":[LIFECYCLE],"cursor":cut["cursor"]});
        let early = call(&mut host, now, "subscribe", subscribe.clone())?;
        assert_eq!(early["error"]["code"], EXPIRED);
        let mut changed = rows(51, 1);
        changed[50]["revision"] = json!(2);
        host.update(changed)?;
        assert!(host.poll().is_none());
        let last = call(
            &mut host,
            now,
            "snapshot",
            json!({"topic":LIFECYCLE,"page":cut["next"]}),
        )?;
        assert_eq!(last["result"]["cursor"], cut["cursor"]);
        assert!(last["result"]["next"].is_null());
        assert_eq!(last["result"]["records"][0]["revision"], 1);
        let live = call(&mut host, now, "subscribe", subscribe.clone())?;
        let stream = &live["result"]["stream"];
        assert_eq!(next(&mut host)?["params"]["record"]["revision"], 2);
        let future = call(&mut host, now, "ack", json!({"stream":stream,"seq":2}))?;
        assert_eq!(future["error"]["code"], INVALID);
        let ack = json!({"stream":stream,"seq":1});
        let first_ack = call(&mut host, now, "ack", ack.clone())?;
        assert_eq!(call(&mut host, now, "ack", ack)?, first_ack);
        assert_eq!(
            call(&mut host, now, "subscribe", subscribe)?["error"]["code"],
            EXPIRED
        );
        host.update(rows(50, 1))?;
        assert_eq!((host.subscriptions(), host.gaps()), (0, 1));
        Ok(())
    }

    #[test]
    fn overflow_invalidates_only_the_slow_stream() -> Result<()> {
        let now = Instant::now();
        let mut host = active(now)?;
        let topics = json!({"topics":[LIFECYCLE]});
        let slow = call(&mut host, now, "subscribe", topics.clone())?;
        host.update(rows(MAX_PENDING, 1))?;
        assert_eq!(host.lag(), MAX_PENDING);
        let fresh = call(&mut host, now, "subscribe", topics)?;
        host.update(rows(MAX_PENDING + 1, 1))?;
        assert_eq!(host.subscriptions(), 1);
        assert_eq!(host.gaps(), 257);
        assert_eq!(
            next(&mut host)?["params"]["stream"],
            fresh["result"]["stream"]
        );
        let old = json!({"stream":slow["result"]["stream"],"seq":1});
        assert_eq!(call(&mut host, now, "ack", old)?["error"]["code"], OVERFLOW);
        Ok(())
    }

    #[test]
    fn request_boundaries_and_deadlines() -> Result<()> {
        let now = Instant::now();
        let mut host = Host::new("example.counter", now)?;
        let request = |i| {
            encode(&json!({"id":format!("a{i}"),"method":"snapshot","params":{"topic":LIFECYCLE}}))
        };
        assert!(host.receive(&request(0)?, now).is_err());
        assert!(host.tick(now + FIVE_SECONDS).is_err());
        let mut host = active(now)?;
        let extra = call(
            &mut host,
            now,
            "snapshot",
            json!({"topic":LIFECYCLE,"extra":0}),
        )?;
        assert_eq!(extra["error"]["code"], INVALID);
        host.receive(&request(0)?, now)?;
        assert!(host.receive(&request(0)?, now).is_err());
        for i in 1..MAX_CALLS {
            host.receive(&request(i)?, now)?;
        }
        assert!(host.receive(&request(MAX_CALLS)?, now).is_err());
        host.shutdown(now)?;
        assert_eq!(next(&mut host)?["method"], "shutdown");
        assert!(host.poll().is_none());
        assert!(host.tick(now + Duration::from_secs(2)).is_err());
        let mut host = active(now)?;
        host.tick(now + FIVE_SECONDS)?;
        assert_eq!(next(&mut host)?["method"], "health");
        assert!(host.tick(now + FIVE_SECONDS * 2).is_err() && host.stale());
        Ok(())
    }
}
