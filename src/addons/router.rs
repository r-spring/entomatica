//! Pure in-memory stream router with bounded queues, coalescing, watermarks, and epoch bumps.

use super::codec;
use super::manifest::Capability;
use super::projection::Op;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const MAX_PENDING: usize = 1024;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const MAX_QUEUE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_STREAMS: usize = 16;
pub(crate) const MAX_PAGE: usize = 200;
const MAX_SNAPSHOTS: usize = 64;

#[cfg_attr(not(test), allow(dead_code))]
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
    bytes: Vec<u8>,
    #[cfg_attr(not(test), allow(dead_code))]
    coalesce_key: Option<(String, Capability, String)>,
}

struct StreamState {
    id: String,
    #[cfg_attr(not(test), allow(dead_code))]
    board_id: String,
    #[cfg_attr(not(test), allow(dead_code))]
    topics: Vec<Capability>,
    #[cfg_attr(not(test), allow(dead_code))]
    next_seq: u64,
    last_sent_seq: u64,
    ack_seq: u64,
    cursor: String,
    queue: VecDeque<QueuedEvent>,
    queued_bytes: usize,
    gaps: VecDeque<Vec<u8>>,
}

struct SnapshotState {
    cut_cursor: String,
    remaining: Vec<Value>,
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

#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
const fn would_overflow(len: usize, bytes: usize, add_bytes: usize) -> bool {
    len >= MAX_PENDING || bytes.saturating_add(add_bytes) > MAX_QUEUE_BYTES
}

#[cfg_attr(not(test), allow(dead_code))]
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

#[cfg_attr(not(test), allow(dead_code))]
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

fn cursor_matches_epoch(cursor: &str, epoch: u64) -> bool {
    let Some(rest) = cursor.strip_prefix('e') else {
        return false;
    };
    let Some((ep_s, tail)) = rest.split_once(":s") else {
        return false;
    };
    let Some((_stream_s, seq_s)) = tail.split_once(":q") else {
        return false;
    };
    ep_s.parse::<u64>().ok() == Some(epoch) && seq_s.parse::<u64>().is_ok()
}

/// Per-subscriber stream multiplexer managing subscriptions, snapshots, coalescing, and acks.
pub(crate) struct Router {
    grant_epoch: u64,
    next_stream_id: u64,
    next_cut_id: u64,
    next_page_id: u64,
    poll_cursor: usize,
    dropped: u64,
    streams: Vec<StreamState>,
    snapshots: BTreeMap<String, SnapshotState>,
}

impl Router {
    #[must_use]
    pub(crate) fn new(grant_epoch: u64) -> Self {
        Self {
            grant_epoch,
            next_stream_id: 1,
            next_cut_id: 1,
            next_page_id: 1,
            poll_cursor: 0,
            dropped: 0,
            streams: Vec::new(),
            snapshots: BTreeMap::new(),
        }
    }

    #[must_use]
    pub(crate) fn grant_epoch(&self) -> u64 {
        self.grant_epoch
    }

    pub(crate) fn subscribe(
        &mut self,
        board_id: String,
        topics: Vec<Capability>,
        cursor: Option<&str>,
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
        if let Some(tok) = cursor {
            if !cursor_matches_epoch(tok, self.grant_epoch) {
                return Err("cursor_expired");
            }
        }

        let id = format!("s{}", self.next_stream_id);
        self.next_stream_id = self.next_stream_id.saturating_add(1);
        let topic_names: Vec<&str> = topics.iter().map(|t| t.as_str()).collect();
        let initial_cursor = format!("e{}:s{id}:q0", self.grant_epoch);
        self.streams.push(StreamState {
            id: id.clone(),
            board_id: board_id.clone(),
            topics,
            next_seq: 1,
            last_sent_seq: 0,
            ack_seq: 0,
            cursor: initial_cursor,
            queue: VecDeque::new(),
            queued_bytes: 0,
            gaps: VecDeque::new(),
        });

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

    pub(crate) fn start_snapshot(
        &mut self,
        board_id: String,
        topic: Capability,
        mut rows: Vec<Value>,
        limit: usize,
    ) -> Result<Value, &'static str> {
        if board_id.is_empty() || !topic.is_stream_topic() {
            return Err("invalid_request");
        }
        let page_limit = if limit == 0 {
            MAX_PAGE
        } else {
            limit.min(MAX_PAGE)
        };
        let split = rows.len().min(page_limit);
        let rest = rows.split_off(split);
        let cut_cursor = format!("e{}:cut:{}", self.grant_epoch, self.next_cut_id);
        self.next_cut_id = self.next_cut_id.saturating_add(1);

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
            "records": rows,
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
        let mut state = self.snapshots.remove(page_token).ok_or("cursor_expired")?;
        let page_limit = if limit == 0 {
            MAX_PAGE
        } else {
            limit.min(MAX_PAGE)
        };
        let split = state.remaining.len().min(page_limit);
        let rest = state.remaining.split_off(split);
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
            "records": state.remaining,
            "next": next,
            "cut_cursor": state.cut_cursor,
            "grant_epoch": self.grant_epoch,
        }))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn push_event(&mut self, ev: &StreamEvent) -> Result<(), &'static str> {
        if !ev.topic.is_stream_topic() || ev.revision > codec::MAX_COUNT {
            return Err("invalid_request");
        }
        let coalesce = ev
            .coalesce_key
            .as_ref()
            .map(|k| (ev.board_id.clone(), ev.topic, k.clone()));

        for stream in &mut self.streams {
            let board_match = stream.board_id == "*" || stream.board_id == ev.board_id;
            if !board_match || !stream.topics.contains(&ev.topic) {
                continue;
            }

            if let Some(ref ckey) = coalesce {
                if let Some(idx) = stream
                    .queue
                    .iter()
                    .position(|item| item.coalesce_key.as_ref() == Some(ckey))
                {
                    let seq = stream.queue[idx].seq;
                    let bytes = encode_event_frame(&stream.id, seq, self.grant_epoch, ev)?;
                    let old_len = stream.queue[idx].bytes.len();
                    let next_bytes = stream
                        .queued_bytes
                        .saturating_sub(old_len)
                        .saturating_add(bytes.len());
                    if next_bytes > MAX_QUEUE_BYTES {
                        let lost = stream.queue.len() as u64;
                        stream.queue.clear();
                        stream.queued_bytes = 0;
                        self.dropped = self.dropped.saturating_add(lost);
                        let gap = encode_gap_frame(&stream.id, ev.topic, "overflow", lost);
                        if !gap.is_empty() && stream.gaps.len() < 16 {
                            stream.gaps.push_back(gap);
                        }
                    } else {
                        stream.queued_bytes = next_bytes;
                        stream.queue[idx].bytes = bytes;
                    }
                    continue;
                }
            }

            let seq = stream.next_seq;
            let bytes = encode_event_frame(&stream.id, seq, self.grant_epoch, ev)?;
            if would_overflow(stream.queue.len(), stream.queued_bytes, bytes.len()) {
                let lost = stream.queue.len() as u64 + 1;
                stream.queue.clear();
                stream.queued_bytes = 0;
                self.dropped = self.dropped.saturating_add(lost);
                let gap = encode_gap_frame(&stream.id, ev.topic, "overflow", lost);
                if !gap.is_empty() && stream.gaps.len() < 16 {
                    stream.gaps.push_back(gap);
                }
                continue;
            }

            stream.next_seq = stream.next_seq.saturating_add(1);
            stream.queued_bytes = stream.queued_bytes.saturating_add(bytes.len());
            stream.queue.push_back(QueuedEvent {
                seq,
                bytes,
                coalesce_key: coalesce.clone(),
            });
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
            stream.cursor = format!("e{}:s{}:q{}", self.grant_epoch, stream.id, stream.ack_seq);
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
                self.poll_cursor = (idx + 1) % count;
                return Some(item.bytes);
            }
        }
        None
    }

    /// Atomically invalidates all active streams, cursors, snapshots, and pending frames.
    pub(crate) fn bump_epoch(&mut self, new_epoch: u64) {
        self.grant_epoch = new_epoch;
        self.poll_cursor = 0;
        self.streams.clear();
        self.snapshots.clear();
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

    #[cfg_attr(not(test), allow(dead_code))]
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
}
