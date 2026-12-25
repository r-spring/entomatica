//! How a process that owns a session and waits on its provider's program ends it: in the
//! foreground of a terminal (`session::run`) and in Claude Code's panel (`wrap`). Neither has a
//! pipe a stop could come through, so a stop the user asks for with `stop ID` is left in the
//! board for the attempt (`Board::ask_stop`), and the owner looks for it while it waits. An owner
//! in a terminal also ends the program when that terminal is closed, inside the time the system
//! gives it, and records why.
use crate::board::{Board, Claim};
use crate::program;
use std::io;
use std::process::Child;
use std::thread;
use std::time::{Duration, Instant};

/// How often the board is looked at for a stop request.
const LOOK: Duration = Duration::from_millis(500);
/// How often the program is looked at.
const TICK: Duration = Duration::from_millis(100);

/// What the timeline says when the user stopped the session.
pub(crate) const STOPPED: &str = "Stopped: you asked with  entomatica stop. Its program and what it started were ended";
/// What the timeline says when the session's terminal was closed.
pub(crate) const CLOSED: &str = "Its terminal was closed, so its program and what it started were ended";

/// Why the wait ended.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(crate) enum End {
    /// The program ended by itself.
    Exited,
    /// The user asked for a stop, and the program was ended.
    Asked,
    /// The terminal it ran in was closed, and the program was ended.
    Closed,
}

/// How long the program is given to end by itself once it has been asked, before it is forced.
/// On Windows a program in a closing console has been asked by the system; one that is stopped
/// cannot be asked, and is ended at once.
fn patience(end: End) -> Duration {
    match (cfg!(windows), end) {
        (true, End::Closed) => Duration::from_secs(1),
        (true, _) => Duration::ZERO,
        (false, _) => Duration::from_secs(2),
    }
}

/// Wait for the program, looking in the board for a stop request for this attempt, and, when
/// `terminal` says it runs in this command's own terminal, for that terminal closing. A request
/// belongs to its attempt, so one left from an earlier attempt is never found, and one that comes
/// at any moment before the program ends is found: the board is looked at again before an end
/// is taken as the program's own. `each` is called on every look that finds no stop, for what
/// else an owner takes from the board. It must not wait: a stop is not noticed while it does.
pub(crate) fn wait(
    db: &Board,
    claim: &Claim,
    child: &mut Child,
    terminal: bool,
    mut each: impl FnMut(&Board),
) -> io::Result<(Option<i32>, End)> {
    let mut looked: Option<Instant> = None;
    let asked = |db: &Board| db.stop_asked(claim.id, claim.attempt).unwrap_or(false);
    loop {
        if let Some(status) = child.try_wait()? {
            // A program that ends because its terminal is closing can end a moment before this
            // command is told.
            if terminal && !status.success() {
                thread::sleep(Duration::from_millis(200));
                if closing::closed() {
                    return Ok((status.code(), End::Closed));
                }
            }
            return Ok((status.code(), End::Exited));
        }
        if terminal && closing::closed() {
            return Ok((program::end_patiently(child, patience(End::Closed)), End::Closed));
        }
        if looked.is_none_or(|at| at.elapsed() >= LOOK) {
            looked = Some(Instant::now());
            if asked(db) {
                return Ok((program::end_patiently(child, patience(End::Asked)), End::Asked));
            }
            each(db);
        }
        thread::sleep(TICK);
    }
}

/// The terminal this command runs in closing. `watch` is called once, before the program starts;
/// the guard it returns says, when it goes, that the end is recorded.
pub(crate) mod closing {
    pub(crate) struct Watch;

    impl Drop for Watch {
        fn drop(&mut self) {
            os::done();
        }
    }

    /// Start noticing that the terminal closes, instead of being ended by it.
    pub(crate) fn watch() -> Watch {
        os::watch();
        Watch
    }

    /// Whether the terminal has closed.
    pub(crate) fn closed() -> bool {
        os::closed()
    }

    // Windows tells every process attached to a console that it is closing on a thread of its
    // own (CTRL_CLOSE_EVENT), and ends the process when the handler returns or after about five
    // seconds. The handler waits here until the end is recorded, for at most 4.5 seconds.
    // Ctrl+C and Ctrl+Break are passed on to the handler set before, which ignores them, as
    // before.
    #[cfg(windows)]
    mod os {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Condvar, Mutex};
        use std::time::Duration;

        static CLOSED: AtomicBool = AtomicBool::new(false);
        static DONE: Mutex<bool> = Mutex::new(false);
        static TOLD: Condvar = Condvar::new();

        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
        }

        const CTRL_CLOSE_EVENT: u32 = 2;

        unsafe extern "system" fn handler(event: u32) -> i32 {
            if event != CTRL_CLOSE_EVENT {
                return 0;
            }
            CLOSED.store(true, Ordering::SeqCst);
            if let Ok(done) = DONE.lock() {
                let _ = TOLD.wait_timeout_while(done, Duration::from_millis(4500), |done| !*done);
            }
            1
        }

        pub(super) fn watch() {
            // SAFETY: the handler is a plain function that lives as long as the process.
            unsafe {
                SetConsoleCtrlHandler(Some(handler), 1);
            }
        }

        pub(super) fn closed() -> bool {
            CLOSED.load(Ordering::SeqCst)
        }

        pub(super) fn done() {
            if let Ok(mut done) = DONE.lock() {
                *done = true;
            }
            TOLD.notify_all();
        }
    }

    // Elsewhere a closing terminal hangs up: the processes in its foreground and the one that
    // leads its session are sent SIGHUP, and the terminal reads as hung up from then on. A
    // command started with SIGHUP ignored keeps it ignored, and then the hang-up is read from
    // the terminal alone. Nothing limits the time.
    #[cfg(unix)]
    mod os {
        use std::sync::atomic::{AtomicBool, Ordering};

        static HUNG: AtomicBool = AtomicBool::new(false);

        extern "C" fn on_hangup(_: libc::c_int) {
            HUNG.store(true, Ordering::SeqCst);
        }

        pub(super) fn watch() {
            // SAFETY: sigaction is given a zeroed structure filled with a handler that only
            // stores to an atomic, which is async-signal-safe. A program started afterwards
            // has SIGHUP back as it was, since a handler is not kept across exec.
            unsafe {
                let mut was: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut was) != 0
                    || was.sa_sigaction == libc::SIG_IGN
                {
                    return;
                }
                let mut now: libc::sigaction = std::mem::zeroed();
                now.sa_sigaction = on_hangup as extern "C" fn(libc::c_int) as libc::sighandler_t;
                now.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut now.sa_mask);
                libc::sigaction(libc::SIGHUP, &now, std::ptr::null_mut());
            }
        }

        pub(super) fn closed() -> bool {
            if HUNG.load(Ordering::SeqCst) {
                return true;
            }
            let mut terminal = libc::pollfd {
                fd: 0,
                events: 0,
                revents: 0,
            };
            // SAFETY: one pollfd that outlives the call, and no wait.
            unsafe { libc::poll(&mut terminal, 1, 0) == 1 && (terminal.revents & libc::POLLHUP) != 0 }
        }

        pub(super) fn done() {}
    }
}
