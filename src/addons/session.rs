//! One visible, already-isolated child. Only the supervisor touches the board.
//! A blocked pipe must never prevent a deadline, trust check or process kill.
use super::{codec, transport::Host};
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::Value;
use std::{
    io::{BufReader, Read, Write},
    process::Child,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

const SAMPLE: Duration = Duration::from_millis(50);
const CHECK: Duration = Duration::from_millis(10);
const WRITE_LIMIT: Duration = Duration::from_secs(5);
const EXIT_LIMIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
pub(super) struct Status {
    pub(super) active: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) subscriptions: usize,
    pub(super) lag: usize,
    pub(super) gaps: u64,
    pub(super) stale: bool,
}

impl From<&Host> for Status {
    fn from(host: &Host) -> Self {
        Self {
            active: host.active(),
            subscriptions: host.subscriptions(),
            lag: host.lag(),
            gaps: host.gaps(),
            stale: host.stale(),
        }
    }
}

// The platform launcher must already have forbidden descendants and additional
// inherited handles. Killing this owner then releases both blocking pipe calls.
pub(super) trait Process {
    type Reader: Read + Send;
    type Writer: Write + Send;
    fn pipes(&mut self) -> Result<(Self::Reader, Self::Writer)>;
    fn terminate(&mut self);
    fn exited(&mut self) -> Result<Option<bool>>;
}

impl Process for Child {
    type Reader = std::process::ChildStdout;
    type Writer = std::process::ChildStdin;
    fn pipes(&mut self) -> Result<(Self::Reader, Self::Writer)> {
        Ok((
            self.stdout.take().ok_or_else(|| anyhow!("unavailable"))?,
            self.stdin.take().ok_or_else(|| anyhow!("unavailable"))?,
        ))
    }
    fn terminate(&mut self) {
        let _ = self.kill();
        let _ = self.wait();
    }
    fn exited(&mut self) -> Result<Option<bool>> {
        Ok(self.try_wait()?.map(|s| s.success()))
    }
}

#[must_use]
struct Running<P: Process>(P);

impl<P: Process> Drop for Running<P> {
    fn drop(&mut self) {
        self.0.terminate();
    }
}

enum Notice {
    Incoming(Vec<u8>),
    ReadClosed(anyhow::Error),
    Written,
    Failed,
    Revoked,
}

struct Output {
    bytes: Vec<u8>,
    shutdown: bool,
}

pub(super) enum Batch {
    Snapshot(Vec<Value>),
    Ordered(Vec<super::projection::Change>),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Access {
    Active,
    Stopping,
    Revoked,
}

/// `poll` supplies a scoped snapshot or ordered changes, None to stop, or an error
/// to revoke. `authorized` must check the current trust and generation, even
/// between polls. Both callbacks must be bounded and independent of child I/O.
pub(super) fn run(
    child: impl Process,
    addon_id: &str,
    mut poll: impl FnMut(Status) -> Result<Option<Batch>>,
    authorized: impl Fn() -> Access + Sync,
) -> Result<()> {
    let mut running = Running(child);
    let (stdout, mut stdin) = running.0.pipes()?;
    let mut host = Host::new(addon_id, Instant::now())?;
    let stopping = AtomicBool::new(false);
    let stopping = &stopping;
    let authorized = &authorized;

    thread::scope(|scope| {
        // Drop this guard *inside* the scope before joining either I/O thread,
        // including on a spawn error, callback error or unwinding.
        let mut guard = running;
        let (tx, notices) = mpsc::sync_channel(2);
        let (output, pending) = mpsc::sync_channel::<Output>(1);
        let reader = tx.clone();
        thread::Builder::new()
            .name("addon-read".into())
            .spawn_scoped(scope, move || {
                let mut input = BufReader::new(stdout);
                loop {
                    match codec::read_frame(&mut input) {
                        Ok(frame) => {
                            if reader.send(Notice::Incoming(frame)).is_err() {
                                return;
                            }
                        }
                        Err(code) => {
                            let _ = reader.send(Notice::ReadClosed(code));
                            return;
                        }
                    }
                }
            })
            .map_err(|_| anyhow!("unavailable"))?;
        thread::Builder::new()
            .name("addon-write".into())
            .spawn_scoped(scope, move || {
                while let Ok(frame) = pending.recv() {
                    let mut bytes = frame.bytes.as_slice();
                    while !bytes.is_empty() {
                        let access = authorized();
                        if access == Access::Revoked {
                            let _ = tx.send(Notice::Revoked);
                            return;
                        }
                        if !frame.shutdown
                            && (access == Access::Stopping || stopping.load(Ordering::Acquire))
                        {
                            if bytes.len() == frame.bytes.len() {
                                break;
                            }
                            // A partial frame cannot be followed by shutdown.
                            let _ = tx.send(Notice::Failed);
                            return;
                        }
                        match stdin.write(bytes) {
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Ok(0) | Err(_) => {
                                let _ = tx.send(Notice::Failed);
                                return;
                            }
                            Ok(written) => bytes = &bytes[written..],
                        }
                    }
                    if tx.send(Notice::Written).is_err() {
                        return;
                    }
                }
            })
            .map_err(|_| anyhow!("unavailable"))?;

        let result = supervise(
            &mut guard.0,
            &mut host,
            &mut poll,
            authorized,
            stopping,
            output,
            notices,
        );
        stopping.store(true, Ordering::Release);
        result
    })
}

fn supervise(
    child: &mut impl Process,
    host: &mut Host,
    poll: &mut impl FnMut(Status) -> Result<Option<Batch>>,
    authorized: &impl Fn() -> Access,
    stopping: &AtomicBool,
    output: SyncSender<Output>,
    notices: mpsc::Receiver<Notice>,
) -> Result<()> {
    let mut sample_at = Instant::now();
    let mut exit_by = None;
    let mut write_by = None;
    loop {
        let access = authorized();
        ensure!(access != Access::Revoked, "revoked");
        let now = Instant::now();
        if let Some(deadline) = exit_by {
            ensure!(now < deadline, "unavailable");
            if host.stopped() {
                if let Some(success) = child.exited().map_err(|_| anyhow!("unavailable"))? {
                    ensure!(success, "unavailable");
                    return Ok(());
                }
                thread::sleep(CHECK);
                continue;
            }
        } else if access == Access::Stopping || now >= sample_at {
            sample_at = now + SAMPLE;
            match poll(Status::from(&*host))? {
                Some(records) => {
                    if authorized() != Access::Active {
                        continue;
                    }
                    match records {
                        Batch::Snapshot(rows) => host.update(rows)?,
                        Batch::Ordered(changes) => host.apply(changes)?,
                    }
                }
                None => {
                    stopping.store(true, Ordering::Release);
                    exit_by = Some(Instant::now() + EXIT_LIMIT);
                    host.shutdown(Instant::now())?;
                    if host.stopped() {
                        // No successful handshake, so no shutdown RPC is legal.
                        return Ok(());
                    }
                }
            }
        }
        let now = Instant::now();
        if let Err(error) = host.tick(now) {
            if host.stale() && exit_by.is_none() && authorized() == Access::Active {
                let _ = poll(Status::from(&*host));
            }
            return Err(error);
        }
        if let Some(deadline) = write_by {
            ensure!(now < deadline, "unavailable");
        } else {
            let access = authorized();
            ensure!(access != Access::Revoked, "revoked");
            if access == Access::Stopping && exit_by.is_none() {
                continue;
            }
            if let Some(bytes) = host.poll() {
                output
                    .try_send(Output {
                        bytes,
                        shutdown: exit_by.is_some(),
                    })
                    .map_err(|_| anyhow!("unavailable"))?;
                write_by = Some(now + WRITE_LIMIT);
            }
        }
        match notices.recv_timeout(CHECK) {
            Ok(Notice::Incoming(bytes)) => {
                ensure!(authorized() != Access::Revoked, "revoked");
                host.receive(&bytes, Instant::now())?;
            }
            Ok(Notice::Written) => write_by = None,
            Ok(Notice::ReadClosed(code)) => return Err(code),
            Ok(Notice::Revoked) => bail!("revoked"),
            Err(RecvTimeoutError::Timeout) => {}
            _ => bail!("unavailable"),
        }
    }
}
