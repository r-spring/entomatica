//! Disposable protocol 1 client for the synthetic host fixture.
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const TOPIC: &str = "task.lifecycle";
const MAX_TASKS: usize = 4096;

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    Queued,
    Starting,
    Running,
    Review,
    Failed,
    Done,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    task_id: String,
    event_id: String,
    revision: u64,
    state: State,
    elapsed_ms: u64,
}

#[derive(Default)]
pub(super) struct Counter {
    tasks: BTreeMap<String, Record>,
    accepted: u64,
    greeted: bool,
    stream: Option<String>,
    seq: u64,
    pending_ack: Option<u64>,
    pub(super) stopped: bool,
}

impl Counter {
    fn observe(&mut self, value: Value) -> Result<()> {
        let record: Record = serde_json::from_value(value)?;
        ensure!(record.revision > 0, "invalid revision");
        if let Some(old) = self.tasks.get(&record.task_id) {
            ensure!(old.event_id == record.event_id, "unstable identity");
            if record.revision <= old.revision {
                ensure!(
                    record.revision != old.revision || old == &record,
                    "conflict"
                );
                return Ok(());
            }
        } else {
            ensure!(self.tasks.len() < MAX_TASKS, "overflow");
        }
        self.accepted = self.accepted.checked_add(1).context("overflow")?;
        self.tasks.insert(record.task_id.clone(), record);
        Ok(())
    }

    pub(super) fn counts(&self) -> [usize; 6] {
        let mut counts = [0; 6];
        for task in self.tasks.values() {
            let index = match task.state {
                State::Queued => 0,
                State::Starting => 1,
                State::Running => 2,
                State::Review => 3,
                State::Failed => 4,
                State::Done => 5,
            };
            counts[index] += 1;
        }
        counts
    }

    fn ack(&mut self) -> Vec<Value> {
        self.pending_ack = Some(self.seq);
        vec![json!({"id":"ack","method":"ack","params":{"stream":self.stream,"seq":self.seq}})]
    }

    pub(super) fn receive(&mut self, frame: &Value) -> Result<Vec<Value>> {
        ensure!(
            !self.stopped && frame.get("error").is_none(),
            "session ended"
        );
        let id = &frame["id"];
        let params = &frame["params"];
        let result = &frame["result"];
        let method = frame["method"].as_str();
        if !self.greeted {
            ensure!(
                method == Some("hello")
                    && params["protocol"] == 1
                    && params["nonce"].is_string()
                    && params["grants"] == json!([TOPIC]),
                "invalid handshake"
            );
            self.greeted = true;
            return Ok(vec![
                json!({"id":id,"result":{"protocol":1,"nonce":params["nonce"],"id":"example.counter"}}),
                json!({"id":"cut","method":"snapshot","params":{"topic":TOPIC}}),
            ]);
        }
        match method {
            Some("health") => Ok(vec![json!({"id":id,"result":{
                "state":"active","accepted":self.accepted,"dropped":0
            }})]),
            Some("shutdown") => {
                self.stopped = true;
                Ok(vec![json!({"id":id,"result":{}})])
            }
            Some("event") => {
                let stream = self.stream.as_deref().context("no stream")?;
                ensure!(
                    params["topic"] == TOPIC && params["stream"] == stream,
                    "wrong topic or stream"
                );
                let seq = params["seq"].as_u64().context("invalid sequence")?;
                ensure!(seq > 0 && seq <= self.seq.saturating_add(1), "gap");
                self.observe(params["record"].clone())?;
                self.seq = self.seq.max(seq);
                // At most one ACK in flight. Coalesce subsequent deliveries.
                Ok(if self.pending_ack.is_some() {
                    vec![]
                } else {
                    self.ack()
                })
            }
            None if id == "cut" => {
                for record in result["records"].as_array().context("invalid snapshot")? {
                    self.observe(record.clone())?;
                }
                if result["next"].is_null() {
                    Ok(vec![json!({"id":"sub","method":"subscribe",
                        "params":{"topics":[TOPIC],"cursor":result["cursor"]}})])
                } else {
                    Ok(vec![json!({"id":"cut","method":"snapshot",
                        "params":{"topic":TOPIC,"page":result["next"]}})])
                }
            }
            None if id == "sub" => {
                ensure!(result["topics"] == json!([TOPIC]), "wrong grant");
                self.stream = Some(
                    result["stream"]
                        .as_str()
                        .context("missing stream")?
                        .to_owned(),
                );
                Ok(vec![])
            }
            None if id == "ack" => {
                let acknowledged = self.pending_ack.take().context("unexpected ack")?;
                ensure!(result["cursor"].is_string(), "missing cursor");
                Ok(if acknowledged < self.seq {
                    self.ack()
                } else {
                    vec![]
                })
            }
            _ => bail!("unexpected frame"),
        }
    }
}
