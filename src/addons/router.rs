//! Pure in-memory stream router with bounded queues, coalescing, watermarks, and epoch bumps.

use super::codec;
use super::manifest::Capability;
use super::projection::Op;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(crate) const MAX_PENDING: usize = 1024;
pub(crate) const MAX_QUEUE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_STREAMS: usize = 16;
pub(crate) const MAX_PAGE: usize = 200;
const MAX_SNAPSHOTS: usize = 64;
/// Byte budget per snapshot page so the full JSON-RPC reply always stays well below
/// `codec::MAX_FRAME_BYTES` (256 KiB) even when callers pass `limit: 200`.
const MAX_SNAPSHOT_PAGE_BYTES: usize = 180 * 1024;
const MAX_REPLAY: usize = 512;
const MAX_CURSOR_MAP: usize = 256;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StreamEvent {
    pub(crate) board_id: String,
    pub(crate) topic: Capability,
    pub(crate) op: Op,
    pub(crate) revision: u64,
    pub(crate) coalesce_key: Option<String>,
    pub(crate) record: Value,
}

struct QueuedEvent {
    seq: u64,
    replay_seq: u64,
    bytes: Vec<u8>,
    coalesce_key: Option<(String, Capability, String)>,
}

struct ReplayEntry {
    seq: u64,
    event: StreamEvent,
}

struct StreamState {
    id: String,
    board_id: String,
    topics: Vec<Capability>,
    next_seq: u64,
    last_sent_seq: u64,
    ack_seq: u64,
    ack_replay_seq: u64,
    sent_replay_seqs: VecDeque<(u64, u64)>,
    cursor: String,
    queue: VecDeque<QueuedEvent>,
    queued_bytes: usize,
    gaps: VecDeque<Vec<u8>>,
}

struct SnapshotState {
    cut_cursor: String,
    remaining: Vec<Value>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ParsedCursor {
    Cut { epoch: u64, replay_seq: u64 },
    Stream { epoch: u64, stream_id: String, seq: u64 },
}

fn parse_cursor(cursor: &str) -> Option<ParsedCursor> {
    let rest = cursor.strip_prefix('e')?;
    if let Some((ep_s, seq_s)) = rest.split_once(":cut:") {
        let epoch = ep_s.parse::<u64>().ok()?;
        let replay_seq = seq_s.parse::<u64>().ok()?;
        return Some(ParsedCursor::Cut { epoch, replay_seq });
    }
    let (ep_s, tail) = rest.split_once(":s")?;
    let (stream_tail, seq_s) = tail.split_once(":q")?;
    if stream_tail.is_empty() {
        return None;
    }
    let epoch = ep_s.parse::<u64>().ok()?;
    let seq = seq_s.parse::<u64>().ok()?;
    // Tolerate legacy double-s cursors (`e1:ss1:q0`) by normalizing stream_id to `s<num>`.
    let normalized_tail = stream_tail.strip_prefix('s').unwrap_or(stream_tail);
    if normalized_tail.is_empty() || !normalized_tail.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(ParsedCursor::Stream {
        epoch,
        stream_id: format!("s{normalized_tail}"),
        seq,
    })
}

#[must_use]
const fn can_ack(ack_seq: u64, sent_seq: u64, candidate: u64) -> Option<u64> {
    if candidate > sent_seq {
        None
    } else if candidate <= ack_seq {
        Some(ack_seq)
    } else {
        Some(candidate)
    }
}

#[must_use]
const fn would_overflow(len: usize, bytes: usize, add_bytes: usize) -> bool {
    len >= MAX_PENDING || bytes.saturating_add(add_bytes) > MAX_QUEUE_BYTES
}

fn encode_event_frame(
    stream_id: &str,
    seq: u64,
    grant_epoch: u64,
    ev: &StreamEvent,
) -> Result<Vec<u8>, &'static str> {
    let msg = json!({
        "method": "event",
        "params": {
            "stream": stream_id,
            "seq": seq,
            "board_id": ev.board_id,
            "topic": ev.topic.as_str(),
            "op": ev.op,
            "revision": ev.revision,
            "grant_epoch": grant_epoch,
            "record": ev.record,
        }
    });
    codec::encode(&msg).map_err(|_| "overflow")
}

fn encode_gap_frame(stream_id: &str, topic: Capability, reason: &str, lost: u64) -> Vec<u8> {
    let msg = json!({
        "method": "gap",
        "params": {
            "stream": stream_id,
            "topic": topic.as_str(),
            "reason": reason,
            "lost_estimate": lost,
        }
    });
    codec::encode(&msg).unwrap_or_default()
}

fn split_snapshot_page(rows: Vec<Value>, page_limit: usize) -> (Vec<Value>, Vec<Value>) {
    let mut page = Vec::with_capacity(rows.len().min(page_limit));
    let mut rest = Vec::new();
    let mut page_bytes = 0usize;
    let mut iter = rows.into_iter();
    while let Some(row) = iter.next() {
        let row_bytes = serde_json::to_vec(&row).map_or(MAX_SNAPSHOT_PAGE_BYTES + 1, |b| b.len() + 1);
        if row_bytes > MAX_SNAPSHOT_PAGE_BYTES {
            // Skip an individual record that cannot fit in a single protocol frame rather than
            // poisoning the entire snapshot or stalling pagination.
            continue;
        }
        if !page.is_empty()
            && (page.len() >= page_limit || page_bytes.saturating_add(row_bytes) > MAX_SNAPSHOT_PAGE_BYTES)
        {
            rest.push(row);
            rest.extend(iter);
            break;
        }
        page_bytes = page_bytes.saturating_add(row_bytes);
        page.push(row);
    }
    (page, rest)
}

/// Per-subscriber stream multiplexer managing subscriptions, snapshots, coalescing, replay, and acks.
pub(crate) struct Router {
    grant_epoch: u64,
    next_stream_id: u64,
    next_page_id: u64,
    next_replay_seq: u64,
    evicted_through: u64,
    poll_cursor: usize,
    dropped: u64,
    streams: Vec<StreamState>,
    snapshots: BTreeMap<String, SnapshotState>,
    replay: VecDeque<ReplayEntry>,
    cursor_replay: BTreeMap<(String, u64), u64>,
}

impl Router {
    #[must_use]
    pub(crate) fn new(grant_epoch: u64) -> Self {
        Self {
            grant_epoch,
            next_stream_id: 1,
            next_page_id: 1,
            next_replay_seq: 1,
            evicted_through: 0,
            poll_cursor: 0,
            dropped: 0,
            streams: Vec::new(),
            snapshots: BTreeMap::new(),
            replay: VecDeque::new(),
            cursor_replay: BTreeMap::new(),
        }
    }

    #[must_use]
    pub(crate) fn grant_epoch(&self) -> u64 {
        self.grant_epoch
    }

    #[must_use]
    pub(crate) fn current_replay_seq(&self) -> u64 {
        self.next_replay_seq.saturating_sub(1)
    }

    fn enqueue_into_stream(
        stream: &mut StreamState,
        grant_epoch: u64,
        replay_seq: u64,
        ev: &StreamEvent,
        dropped: &mut u64,
    ) -> Result<(), &'static str> {
        let coalesce = ev
            .coalesce_key
            .as_ref()
            .map(|k| (ev.board_id.clone(), ev.topic, k.clone()));

        if let Some(ref ckey) = coalesce {
            if let Some(idx) = stream
                .queue
                .iter()
                .position(|item| item.coalesce_key.as_ref() == Some(ckey))
            {
                let seq = stream.queue[idx].seq;
                let bytes = encode_event_frame(&stream.id, seq, grant_epoch, ev)?;
                let old_len = stream.queue[idx].bytes.len();
                let next_bytes = stream
                    .queued_bytes
                    .saturating_sub(old_len)
                    .saturating_add(bytes.len());
                if next_bytes > MAX_QUEUE_BYTES {
                    let lost = stream.queue.len() as u64;
                    stream.queue.clear();
                    stream.queued_bytes = 0;
                    *dropped = dropped.saturating_add(lost);
                    let gap = encode_gap_frame(&stream.id, ev.topic, "overflow", lost);
                    if !gap.is_empty() && stream.gaps.len() < 16 {
                        stream.gaps.push_back(gap);
                    }
                } else {
                    stream.queued_bytes = next_bytes;
                    stream.queue[idx].bytes = bytes;
                    stream.queue[idx].replay_seq = replay_seq;
                }
                return Ok(());
            }
        }

        let seq = stream.next_seq;
        let bytes = encode_event_frame(&stream.id, seq, grant_epoch, ev)?;
        if would_overflow(stream.queue.len(), stream.queued_bytes, bytes.len()) {
            let lost = stream.queue.len() as u64 + 1;
            stream.queue.clear();
            stream.queued_bytes = 0;
            *dropped = dropped.saturating_add(lost);
            let gap = encode_gap_frame(&stream.id, ev.topic, "overflow", lost);
            if !gap.is_empty() && stream.gaps.len() < 16 {
                stream.gaps.push_back(gap);
            }
            return Ok(());
        }

        stream.next_seq = stream.next_seq.saturating_add(1);
        stream.queued_bytes = stream.queued_bytes.saturating_add(bytes.len());
        stream.queue.push_back(QueuedEvent {
            seq,
            replay_seq,
            bytes,
            coalesce_key: coalesce,
        });
        Ok(())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn subscribe(
        &mut self,
        board_id: String,
        topics: Vec<Capability>,
        cursor: Option<&str>,
    ) -> Result<Value, &'static str> {
        self.subscribe_with_external_replay(board_id, topics, cursor, None)
    }

    pub(crate) fn subscribe_with_external_replay(
        &mut self,
        board_id: String,
        topics: Vec<Capability>,
        cursor: Option<&str>,
        external_replay: Option<(u64, &[(u64, StreamEvent)])>,
    ) -> Result<Value, &'static str> {
        if board_id.is_empty() || topics.is_empty() {
            return Err("invalid_request");
        }
        if self.streams.len() >= MAX_STREAMS {
            return Err("busy");
        }
        let mut unique = BTreeSet::new();
        for topic in &topics {
            if !topic.is_stream_topic() || !unique.insert(*topic) {
                return Err("invalid_request");
            }
        }

        let replay_after: Option<u64> = if let Some(tok) = cursor {
            let parsed = parse_cursor(tok).ok_or("cursor_expired")?;
            match parsed {
                ParsedCursor::Cut { epoch, replay_seq } => {
                    if epoch != self.grant_epoch {
                        return Err("cursor_expired");
                    }
                    let (evicted, max_known) = match external_replay {
                        Some((ext_evicted, ext_items)) => {
                            let max_ext = ext_items.last().map_or(ext_evicted, |(s, _)| *s);
                            (ext_evicted, max_ext.max(self.current_replay_seq()))
                        }
                        None => (self.evicted_through, self.current_replay_seq()),
                    };
                    if replay_seq < evicted || replay_seq > max_known {
                        return Err("cursor_expired");
                    }
                    Some(replay_seq)
                }
                ParsedCursor::Stream { epoch, stream_id, seq } => {
                    if epoch != self.grant_epoch {
                        return Err("cursor_expired");
                    }
                    if let Some(&rseq) = self.cursor_replay.get(&(stream_id, seq)) {
                        if rseq < self.evicted_through {
                            return Err("cursor_expired");
                        }
                        Some(rseq)
                    } else if seq == 0 && self.evicted_through == 0 {
                        Some(0)
                    } else if external_replay.is_some_and(|(ext_evicted, _)| seq >= ext_evicted) {
                        Some(seq)
                    } else {
                        return Err("cursor_expired");
                    }
                }
            }
        } else {
            None
        };

        let id = format!("s{}", self.next_stream_id);
        self.next_stream_id = self.next_stream_id.saturating_add(1);
        let topic_names: Vec<&str> = topics.iter().map(|t| t.as_str()).collect();
        let initial_cursor = format!("e{}:{id}:q0", self.grant_epoch);
        let mut stream = StreamState {
            id: id.clone(),
            board_id: board_id.clone(),
            topics: topics.clone(),
            next_seq: 1,
            last_sent_seq: 0,
            ack_seq: 0,
            ack_replay_seq: replay_after.unwrap_or_else(|| self.current_replay_seq()),
            sent_replay_seqs: VecDeque::new(),
            cursor: initial_cursor,
            queue: VecDeque::new(),
            queued_bytes: 0,
            gaps: VecDeque::new(),
        };

        if let Some(after) = replay_after {
            if let Some((_, ext_items)) = external_replay {
                for (rseq, ev) in ext_items {
                    if *rseq <= after {
                        continue;
                    }
                    let board_match = board_id == "*" || board_id == ev.board_id;
                    if board_match && topics.contains(&ev.topic) {
                        let _ = Self::enqueue_into_stream(
                            &mut stream,
                            self.grant_epoch,
                            *rseq,
                            ev,
                            &mut self.dropped,
                        );
                    }
                }
            } else {
                for entry in &self.replay {
                    if entry.seq <= after {
                        continue;
                    }
                    let board_match = board_id == "*" || board_id == entry.event.board_id;
                    if board_match && topics.contains(&entry.event.topic) {
                        let _ = Self::enqueue_into_stream(
                            &mut stream,
                            self.grant_epoch,
                            entry.seq,
                            &entry.event,
                            &mut self.dropped,
                        );
                    }
                }
            }
        }

        self.streams.push(stream);

        Ok(json!({
            "stream": id,
            "board_id": board_id,
            "topics": topic_names,
            "grant_epoch": self.grant_epoch,
        }))
    }

    pub(crate) fn unsubscribe(&mut self, stream_id: &str) -> Result<(), &'static str> {
        let Some(pos) = self.streams.iter().position(|s| s.id == stream_id) else {
            return Err("not_found");
        };
        self.streams.remove(pos);
        if self.poll_cursor >= self.streams.len() {
            self.poll_cursor = 0;
        }
        Ok(())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn start_snapshot(
        &mut self,
        board_id: String,
        topic: Capability,
        rows: Vec<Value>,
        limit: usize,
    ) -> Result<Value, &'static str> {
        let cut_seq = self.current_replay_seq();
        self.start_snapshot_at(board_id, topic, rows, limit, cut_seq)
    }

    pub(crate) fn start_snapshot_at(
        &mut self,
        board_id: String,
        topic: Capability,
        rows: Vec<Value>,
        limit: usize,
        cut_seq: u64,
    ) -> Result<Value, &'static str> {
        if board_id.is_empty() || !topic.is_stream_topic() {
            return Err("invalid_request");
        }
        let page_limit = if limit == 0 {
            MAX_PAGE
        } else {
            limit.min(MAX_PAGE)
        };
        let (page, rest) = split_snapshot_page(rows, page_limit);
        let cut_cursor = format!("e{}:cut:{}", self.grant_epoch, cut_seq);

        let next = if rest.is_empty() {
            None
        } else {
            if self.snapshots.len() >= MAX_SNAPSHOTS {
                return Err("busy");
            }
            let tok = format!("e{}:p:{}", self.grant_epoch, self.next_page_id);
            self.next_page_id = self.next_page_id.saturating_add(1);
            self.snapshots.insert(
                tok.clone(),
                SnapshotState {
                    cut_cursor: cut_cursor.clone(),
                    remaining: rest,
                },
            );
            Some(tok)
        };

        Ok(json!({
            "board_id": board_id,
            "topic": topic.as_str(),
            "records": page,
            "next": next,
            "cut_cursor": cut_cursor,
            "grant_epoch": self.grant_epoch,
        }))
    }

    pub(crate) fn next_snapshot_page(
        &mut self,
        page_token: &str,
        limit: usize,
    ) -> Result<Value, &'static str> {
        let state = self.snapshots.remove(page_token).ok_or("cursor_expired")?;
        let page_limit = if limit == 0 {
            MAX_PAGE
        } else {
            limit.min(MAX_PAGE)
        };
        let (page, rest) = split_snapshot_page(state.remaining, page_limit);
        let next = if rest.is_empty() {
            None
        } else {
            let tok = format!("e{}:p:{}", self.grant_epoch, self.next_page_id);
            self.next_page_id = self.next_page_id.saturating_add(1);
            self.snapshots.insert(
                tok.clone(),
                SnapshotState {
                    cut_cursor: state.cut_cursor.clone(),
                    remaining: rest,
                },
            );
            Some(tok)
        };

        Ok(json!({
            "records": page,
            "next": next,
            "cut_cursor": state.cut_cursor,
            "grant_epoch": self.grant_epoch,
        }))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn push_event(&mut self, ev: &StreamEvent) -> Result<(), &'static str> {
        let replay_seq = self.next_replay_seq;
        self.push_event_with_seq(ev, replay_seq)
    }

    pub(crate) fn push_event_with_seq(
        &mut self,
        ev: &StreamEvent,
        replay_seq: u64,
    ) -> Result<(), &'static str> {
        if !ev.topic.is_stream_topic() || ev.revision > codec::MAX_COUNT {
            return Err("invalid_request");
        }
        if replay_seq >= self.next_replay_seq {
            self.next_replay_seq = replay_seq.saturating_add(1);
        }
        self.replay.push_back(ReplayEntry {
            seq: replay_seq,
            event: ev.clone(),
        });
        while self.replay.len() > MAX_REPLAY {
            if let Some(old) = self.replay.pop_front() {
                self.evicted_through = self.evicted_through.max(old.seq);
            }
        }

        for stream in &mut self.streams {
            let board_match = stream.board_id == "*" || stream.board_id == ev.board_id;
            if !board_match || !stream.topics.contains(&ev.topic) {
                continue;
            }
            Self::enqueue_into_stream(stream, self.grant_epoch, replay_seq, ev, &mut self.dropped)?;
        }
        Ok(())
    }

    pub(crate) fn ack(&mut self, stream_id: &str, seq: u64) -> Result<Value, &'static str> {
        let stream = self
            .streams
            .iter_mut()
            .find(|s| s.id == stream_id)
            .ok_or("not_found")?;
        let next = can_ack(stream.ack_seq, stream.last_sent_seq, seq).ok_or("invalid_request")?;
        if next > stream.ack_seq {
            stream.ack_seq = next;
            while let Some(&(s_seq, r_seq)) = stream.sent_replay_seqs.front() {
                if s_seq <= next {
                    stream.ack_replay_seq = stream.ack_replay_seq.max(r_seq);
                    stream.sent_replay_seqs.pop_front();
                } else {
                    break;
                }
            }
            stream.cursor = format!("e{}:{}:q{}", self.grant_epoch, stream.id, stream.ack_seq);
            if self.cursor_replay.len() >= MAX_CURSOR_MAP {
                if let Some(first_key) = self.cursor_replay.keys().next().cloned() {
                    self.cursor_replay.remove(&first_key);
                }
            }
            self.cursor_replay
                .insert((stream.id.clone(), stream.ack_seq), stream.ack_replay_seq);
        }
        Ok(json!({ "cursor": stream.cursor }))
    }

    pub(crate) fn poll_outbound(&mut self) -> Option<Vec<u8>> {
        let count = self.streams.len();
        if count == 0 {
            return None;
        }
        for offset in 0..count {
            let idx = (self.poll_cursor + offset) % count;
            let stream = &mut self.streams[idx];
            if let Some(gap) = stream.gaps.pop_front() {
                self.poll_cursor = (idx + 1) % count;
                return Some(gap);
            }
            if let Some(item) = stream.queue.pop_front() {
                stream.queued_bytes = stream.queued_bytes.saturating_sub(item.bytes.len());
                if item.seq > stream.last_sent_seq {
                    stream.last_sent_seq = item.seq;
                }
                if stream.sent_replay_seqs.len() >= MAX_PENDING {
                    stream.sent_replay_seqs.pop_front();
                }
                stream.sent_replay_seqs.push_back((item.seq, item.replay_seq));
                self.poll_cursor = (idx + 1) % count;
                return Some(item.bytes);
            }
        }
        None
    }

    /// Atomically invalidates all active streams, cursors, snapshots, replay buffer, and pending frames.
    pub(crate) fn bump_epoch(&mut self, new_epoch: u64) {
        self.grant_epoch = new_epoch;
        self.poll_cursor = 0;
        self.next_replay_seq = 1;
        self.evicted_through = 0;
        self.streams.clear();
        self.snapshots.clear();
        self.replay.clear();
        self.cursor_replay.clear();
    }

    #[must_use]
    pub(crate) fn lag(&self) -> usize {
        self.streams
            .iter()
            .map(|s| s.queue.len() + s.gaps.len())
            .sum()
    }

    #[must_use]
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub(crate) fn active_streams(&self) -> usize {
        self.streams.len()
    }

    #[must_use]
    pub(crate) fn subscribed_topics(&self) -> Vec<(String, Capability)> {
        let mut set = BTreeSet::new();
        for stream in &self.streams {
            for &topic in &stream.topics {
                set.insert((stream.board_id.clone(), topic));
            }
        }
        set.into_iter().collect()
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn ack_never_exceeds_sent_and_queue_bounded() {
        let ack_seq: u64 = kani::any();
        let sent_seq: u64 = kani::any();
        let candidate: u64 = kani::any();
        kani::assume(ack_seq <= sent_seq);
        match can_ack(ack_seq, sent_seq, candidate) {
            Some(next) => {
                assert!(next >= ack_seq);
                assert!(next <= sent_seq);
            }
            None => assert!(candidate > sent_seq),
        }

        let len: usize = kani::any();
        let bytes: usize = kani::any();
        let add_bytes: usize = kani::any();
        if !would_overflow(len, bytes, add_bytes) {
            assert!(len < MAX_PENDING);
            assert!(bytes.saturating_add(add_bytes) <= MAX_QUEUE_BYTES);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscribe_coalesce_ack_and_epoch_bump() {
        let mut r = Router::new(2);
        let sub = r
            .subscribe("b1".into(), vec![Capability::BoardTasks], None)
            .unwrap();
        let sid = sub["stream"].as_str().unwrap().to_owned();
        assert_eq!(r.active_streams(), 1);
        assert_eq!(
            r.subscribed_topics(),
            vec![("b1".to_owned(), Capability::BoardTasks)]
        );

        let ev1 = StreamEvent {
            board_id: "b1".into(),
            topic: Capability::BoardTasks,
            op: Op::Upsert,
            revision: 1,
            coalesce_key: Some("task:1".into()),
            record: json!({"id": 1, "state": "queued"}),
        };
        let mut ev2 = ev1.clone();
        ev2.revision = 2;
        ev2.record = json!({"id": 1, "state": "running"});
        r.push_event(&ev1).unwrap();
        r.push_event(&ev2).unwrap();
        assert_eq!(r.lag(), 1);

        let frame = codec::decode(&r.poll_outbound().unwrap()).unwrap();
        assert_eq!(frame["params"]["seq"], 1);
        assert_eq!(frame["params"]["revision"], 2);
        assert_eq!(frame["params"]["record"]["state"], "running");

        // Ack future rejected; valid ack is idempotent.
        assert!(r.ack(&sid, 2).is_err());
        let c1 = r.ack(&sid, 1).unwrap();
        assert_eq!(r.ack(&sid, 1).unwrap(), c1);

        // Delete tombstone delivered as op = "delete".
        let del = StreamEvent {
            board_id: "b1".into(),
            topic: Capability::BoardTasks,
            op: Op::Delete,
            revision: 3,
            coalesce_key: None,
            record: json!({"id": 1}),
        };
        r.push_event(&del).unwrap();
        let del_frame = codec::decode(&r.poll_outbound().unwrap()).unwrap();
        assert_eq!(del_frame["params"]["op"], "delete");

        // Epoch bump drops everything and invalidates old cursors.
        let old_cursor = c1["cursor"].as_str().unwrap().to_owned();
        r.bump_epoch(3);
        assert_eq!(r.grant_epoch(), 3);
        assert_eq!(r.active_streams(), 0);
        assert_eq!(r.lag(), 0);
        assert!(r
            .subscribe("b1".into(), vec![Capability::BoardTasks], Some(&old_cursor))
            .is_err());
    }

    #[test]
    fn overflow_emits_gap_and_snapshot_tokens_are_single_use() {
        let mut r = Router::new(1);
        r.subscribe("b1".into(), vec![Capability::TelemetryLifecycle], None)
            .unwrap();
        for rev in 1..=(MAX_PENDING as u64 + 1) {
            r.push_event(&StreamEvent {
                board_id: "b1".into(),
                topic: Capability::TelemetryLifecycle,
                op: Op::Upsert,
                revision: rev,
                coalesce_key: None,
                record: json!({"revision": rev}),
            })
            .unwrap();
        }
        assert_eq!(r.dropped(), (MAX_PENDING + 1) as u64);
        let gap = codec::decode(&r.poll_outbound().unwrap()).unwrap();
        assert_eq!(gap["method"], "gap");
        assert_eq!(gap["params"]["reason"], "overflow");

        let rows: Vec<Value> = (0..5).map(|i| json!({"i": i})).collect();
        let p1 = r
            .start_snapshot("b1".into(), Capability::TelemetryLifecycle, rows, 2)
            .unwrap();
        assert_eq!(p1["records"].as_array().unwrap().len(), 2);
        let tok1 = p1["next"].as_str().unwrap().to_owned();

        let p2 = r.next_snapshot_page(&tok1, 2).unwrap();
        assert_eq!(p2["records"].as_array().unwrap().len(), 2);
        assert!(r.next_snapshot_page(&tok1, 2).is_err());

        let tok2 = p2["next"].as_str().unwrap().to_owned();
        let p3 = r.next_snapshot_page(&tok2, 2).unwrap();
        assert_eq!(p3["records"].as_array().unwrap().len(), 1);
        assert!(p3["next"].is_null());
    }

    #[test]
    fn cut_cursor_and_ack_cursor_replay_missed_events_and_fix_double_s() {
        let mut r = Router::new(5);
        // Take a snapshot before any events -> cut_cursor = e5:cut:0.
        let snap = r
            .start_snapshot("b1".into(), Capability::BoardTasks, vec![json!({"id": 1})], 50)
            .unwrap();
        let cut_cursor = snap["cut_cursor"].as_str().unwrap().to_owned();
        assert_eq!(cut_cursor, "e5:cut:0");

        // Events arrive while client is still processing the snapshot (no stream subscribed yet).
        for rev in 1..=3u64 {
            r.push_event(&StreamEvent {
                board_id: "b1".into(),
                topic: Capability::BoardTasks,
                op: Op::Upsert,
                revision: rev,
                coalesce_key: None,
                record: json!({"id": rev}),
            })
            .unwrap();
        }
        // Unrelated board event should not replay into b1 stream.
        r.push_event(&StreamEvent {
            board_id: "b2".into(),
            topic: Capability::BoardTasks,
            op: Op::Upsert,
            revision: 99,
            coalesce_key: None,
            record: json!({"id": 99}),
        })
        .unwrap();

        // Subscribing with cut_cursor succeeds and replays all 3 missed b1 events!
        let sub = r
            .subscribe("b1".into(), vec![Capability::BoardTasks], Some(&cut_cursor))
            .unwrap();
        let sid = sub["stream"].as_str().unwrap().to_owned();
        assert_eq!(sid, "s1");

        let mut replayed = Vec::new();
        while let Some(raw) = r.poll_outbound() {
            replayed.push(codec::decode(&raw).unwrap());
        }
        assert_eq!(replayed.len(), 3);
        assert_eq!(replayed[0]["params"]["record"]["id"], 1);
        assert_eq!(replayed[2]["params"]["record"]["id"], 3);

        // Ack produces single-s cursor `e5:s1:q2` (NOT `e5:ss1:q2`).
        let ack = r.ack(&sid, 2).unwrap();
        let ack_cursor = ack["cursor"].as_str().unwrap().to_owned();
        assert_eq!(ack_cursor, "e5:s1:q2");

        // Unsubscribe and resubscribe from ack_cursor replays only event 3 (after seq 2).
        r.unsubscribe(&sid).unwrap();
        r.subscribe("b1".into(), vec![Capability::BoardTasks], Some(&ack_cursor))
            .unwrap();
        let mut after_ack = Vec::new();
        while let Some(raw) = r.poll_outbound() {
            after_ack.push(codec::decode(&raw).unwrap());
        }
        assert_eq!(after_ack.len(), 1);
        assert_eq!(after_ack[0]["params"]["record"]["id"], 3);

        // Wrong epoch cut_cursor is rejected with cursor_expired.
        assert_eq!(
            r.subscribe("b1".into(), vec![Capability::BoardTasks], Some("e4:cut:0")),
            Err("cursor_expired")
        );
    }

    #[test]
    fn snapshot_splits_large_payloads_under_frame_byte_budget() {
        let mut r = Router::new(1);
        let big_str = "x".repeat(4_000);
        // 120 rows * ~4 KiB = ~480 KiB (far over 256 KiB MAX_FRAME_BYTES even though <= MAX_PAGE=200).
        let rows: Vec<Value> = (0..120)
            .map(|i| json!({ "id": i, "pad": big_str }))
            .collect();
        let mut collected = 0usize;
        let mut pages = 0usize;
        let mut cur = r
            .start_snapshot("b1".into(), Capability::BoardProcesses, rows, MAX_PAGE)
            .unwrap();
        loop {
            pages += 1;
            let encoded = codec::encode(&json!({ "id": "sn", "result": cur })).unwrap();
            assert!(
                encoded.len() <= codec::MAX_FRAME_BYTES,
                "snapshot page {pages} exceeded MAX_FRAME_BYTES ({} bytes)",
                encoded.len()
            );
            collected += cur["records"].as_array().unwrap().len();
            match cur["next"].as_str() {
                Some(tok) => cur = r.next_snapshot_page(tok, MAX_PAGE).unwrap(),
                None => break,
            }
        }
        assert_eq!(collected, 120);
        assert!(pages >= 3, "expected byte budget to split into >= 3 pages, got {pages}");
    }
}
