//! Synthetic client contract. Never invoke an installed package here.
#[path = "../../tests/addons/counter_example/counter.rs"]
mod counter;

use super::{codec, projection::Projector, session, transport::Host};
use anyhow::{ensure, Context, Result};
use counter::Counter;
use serde_json::{json, Value};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn task(revision: u64, state: &str) -> Value {
    json!({"task_id":"t1","event_id":"e1","revision":revision,"state":state,"elapsed_ms":42})
}

fn send(host: &mut Host, frame: &Value, now: Instant) -> Result<()> {
    host.receive(&codec::encode(frame)?, now)
}

fn next(host: &mut Host) -> Result<Value> {
    let line = host.poll().context("missing host frame")?;
    codec::decode(&line)
}

fn exchange(host: &mut Host, client: &mut Counter, now: Instant) -> Result<Value> {
    let frame = next(host)?;
    for reply in client.receive(&frame)? {
        send(host, &reply, now)?;
    }
    Ok(frame)
}

#[test]
fn host_contract() -> Result<()> {
    let now = Instant::now();
    let mut host = Host::new("example.counter", now)?;
    let mut client = Counter::default();
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE tasks(id INTEGER PRIMARY KEY, state TEXT, title TEXT, prompt TEXT)",
    )?;
    let mut projector = Projector::new();
    host.update(projector.synthetic(&db, now)?)?;
    exchange(&mut host, &mut client, now)?; // hello
    exchange(&mut host, &mut client, now)?; // snapshot
    let subscription = exchange(&mut host, &mut client, now)?;
    let stream = &subscription["result"]["stream"];
    assert!(stream.is_string());
    send(
        &mut host,
        &json!({"id":"mixed","method":"subscribe",
        "params":{"topics":["task.lifecycle","turn.usage"]}}),
        now,
    )?;
    assert_eq!(
        next(&mut host)?,
        json!({"id":"mixed","error":{"code":"denied","retryable":false}})
    );
    assert_eq!(host.subscriptions(), 1);

    db.execute_batch("INSERT INTO tasks VALUES(42,'running','private title','hidden prompt')")?;
    host.update(projector.synthetic(&db, now)?)?;
    let event = exchange(&mut host, &mut client, now)?;
    let record = &event["params"]["record"];
    assert_ne!(record["task_id"], "42");
    assert_eq!(
        event,
        json!({"method":"event","params":{"stream":stream,"seq":1,
        "topic":"task.lifecycle","record":{"task_id":record["task_id"],"event_id":record["event_id"],
        "revision":1,"state":"running","elapsed_ms":0}}})
    );
    assert_eq!(client.counts(), [0, 0, 1, 0, 0, 0]);
    let ack = exchange(&mut host, &mut client, now)?;
    db.execute_batch("UPDATE tasks SET state='done'")?;
    host.update(projector.synthetic(&db, now)?)?;
    let second = next(&mut host)?;
    let pending = client.receive(&second)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(host.lag(), 1);

    // Resume before the second ACK reaches the host. The same revision must
    // advance neither accepted counts nor task totals on replay.
    send(
        &mut host,
        &json!({"id":"sub","method":"subscribe","params":{
        "topics":["task.lifecycle"],"cursor":ack["result"]["cursor"]}}),
        now,
    )?;
    let resumed = exchange(&mut host, &mut client, now)?;
    assert_eq!(&resumed["result"]["stream"], stream);
    assert_eq!(exchange(&mut host, &mut client, now)?, second);
    send(&mut host, &pending[0], now)?;
    exchange(&mut host, &mut client, now)?;
    assert_eq!(host.lag(), 0);
    assert_eq!(client.counts(), [0, 0, 0, 0, 0, 1]);

    let later = now + Duration::from_secs(6);
    host.tick(later)?;
    let health = next(&mut host)?;
    assert_eq!(health["method"], "health");
    let replies = client.receive(&health)?;
    assert_eq!(
        replies[0]["result"],
        json!({"state":"active","accepted":2,"dropped":0})
    );
    send(&mut host, &replies[0], later)?;
    host.shutdown(later)?;
    exchange(&mut host, &mut client, later)?;
    assert!(host.stopped() && client.stopped);
    Ok(())
}

#[test]
#[ignore = "requires the remote CI addon-counter example build"]
fn session_with_counter() -> Result<()> {
    let fixture = std::env::var_os("ENTOMATICA_TEST_COUNTER")
        .context("CI must supply Cargo's addon-counter artifact path")?;
    ensure!(
        std::path::Path::new(&fixture).is_absolute() && std::path::Path::new(&fixture).is_file(),
        "missing counter fixture"
    );
    let dir = tempfile::tempdir()?;
    let mut command = Command::new(fixture);
    command
        .arg("--expect-done")
        .current_dir(dir.path())
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    exercise_counter(command.spawn()?)
}

#[cfg(any(
    all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    ),
    all(windows, target_arch = "x86_64")
))]
#[test]
#[ignore = "requires the platform isolation job and a disposable counter image"]
fn isolated_counter() -> Result<()> {
    #[cfg(target_os = "linux")]
    let path = std::env::var_os("ENTOMATICA_LINUX_COUNTER");
    #[cfg(windows)]
    let path = std::env::var_os("ENTOMATICA_TEST_COUNTER");
    let path = std::path::PathBuf::from(path.context("missing isolated counter path")?);
    ensure!(
        path.is_absolute() && path.is_file(),
        "missing counter image"
    );
    let image = super::package::fixture_image(&std::fs::read(path)?)?;
    #[cfg(target_os = "linux")]
    let child = super::linux::launch(&image)?;
    #[cfg(windows)]
    let child = super::windows::counter_fixture(&image)?;
    exercise_counter(child)
}

fn exercise_counter(child: impl session::Process) -> Result<()> {
    let mut updated = false;
    let start = Instant::now();
    session::run(
        child,
        "example.counter",
        |status| {
            ensure!(
                start.elapsed() < Duration::from_secs(15),
                "counter timed out"
            );
            ensure!(status.gaps == 0 && !status.stale, "unexpected loss");
            if updated && status.lag == 0 {
                return Ok(None);
            }
            if status.subscriptions == 1 {
                updated = true;
                Ok(Some(session::Batch::Snapshot(vec![task(2, "done")])))
            } else {
                Ok(Some(session::Batch::Snapshot(vec![task(1, "running")])))
            }
        },
        || session::Access::Active,
    )?;
    assert!(updated);
    Ok(())
}
