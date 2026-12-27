//! Waits on a session child in a foreground terminal (`session::run`) or Claude panel (`wrap`),
//! polling the board for `stop ID` requests and watching for terminal close.
use crate::{board::{Board, Claim}, program};
use std::{io, process::Child, thread, time::{Duration, Instant}};

const LOOK: Duration = Duration::from_millis(500);
const TICK: Duration = Duration::from_millis(100);
pub(crate) const STOPPED: &str = "Stopped: you asked with  entomatica stop. Its program and what it started were ended";
pub(crate) const CLOSED: &str = "Its terminal was closed, so its program and what it started were ended";

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(crate) enum End { Exited, Asked, Closed }

fn patience(_end: End) -> Duration {
    if cfg!(windows) { Duration::from_secs(1) } else { Duration::from_secs(2) }
}

pub(crate) fn wait(db: &Board, claim: &Claim, child: &mut Child, terminal: bool, mut each: impl FnMut(&Board)) -> io::Result<(Option<i32>, End)> {
    let mut looked: Option<Instant> = None;
    loop {
        if let Some(status) = child.try_wait()? {
            if terminal && !status.success() {
                thread::sleep(Duration::from_millis(200));
                if closing::closed() { return Ok((status.code(), End::Closed)); }
            }
            return Ok((status.code(), End::Exited));
        }
        if terminal && closing::closed() { return Ok((program::end_patiently(child, patience(End::Closed)), End::Closed)); }
        if looked.is_none_or(|at| at.elapsed() >= LOOK) {
            looked = Some(Instant::now());
            if db.stop_asked(claim.id, claim.attempt).unwrap_or(false) {
                return Ok((program::end_patiently(child, patience(End::Asked)), End::Asked));
            }
            each(db);
        }
        thread::sleep(TICK);
    }
}

pub(crate) mod closing {
    pub(crate) struct Watch;
    impl Drop for Watch { fn drop(&mut self) { os::done(); } }
    pub(crate) fn watch() -> Watch { os::watch(); Watch }
    pub(crate) fn closed() -> bool { os::closed() }

    #[cfg(windows)]
    mod os {
        use std::sync::{atomic::{AtomicBool, Ordering}, Condvar, Mutex};
        use std::time::Duration;
        static CLOSED: AtomicBool = AtomicBool::new(false);
        static DONE: Mutex<bool> = Mutex::new(false);
        static TOLD: Condvar = Condvar::new();
        #[link(name = "kernel32")]
        extern "system" { fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32; }
        unsafe extern "system" fn handler(event: u32) -> i32 {
            if !matches!(event, 2 | 5 | 6) { return 0; }
            CLOSED.store(true, Ordering::SeqCst);
            if let Ok(done) = DONE.lock() { let _ = TOLD.wait_timeout_while(done, Duration::from_millis(4500), |d| !*d); }
            1
        }
        pub(super) fn watch() {
            CLOSED.store(false, Ordering::SeqCst);
            if let Ok(mut d) = DONE.lock() { *d = false; }
            unsafe { SetConsoleCtrlHandler(Some(handler), 1); }
        }
        pub(super) fn closed() -> bool { CLOSED.load(Ordering::SeqCst) }
        pub(super) fn done() {
            if let Ok(mut d) = DONE.lock() { *d = true; }
            TOLD.notify_all();
            unsafe { SetConsoleCtrlHandler(Some(handler), 0); }
        }
    }

    #[cfg(unix)]
    mod os {
        use std::sync::atomic::{AtomicBool, Ordering};
        static HUNG: AtomicBool = AtomicBool::new(false);
        extern "C" fn on_hangup(_: libc::c_int) { HUNG.store(true, Ordering::SeqCst); }
        pub(super) fn watch() {
            HUNG.store(false, Ordering::SeqCst);
            unsafe {
                let mut was: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut was) != 0 || was.sa_sigaction == libc::SIG_IGN { return; }
                let mut now: libc::sigaction = std::mem::zeroed();
                now.sa_sigaction = on_hangup as extern "C" fn(libc::c_int) as libc::sighandler_t;
                now.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut now.sa_mask);
                libc::sigaction(libc::SIGHUP, &now, std::ptr::null_mut());
            }
        }
        pub(super) fn closed() -> bool {
            if HUNG.load(Ordering::SeqCst) { return true; }
            let mut pfd = libc::pollfd { fd: 0, events: 0, revents: 0 };
            unsafe { libc::poll(&mut pfd, 1, 0) == 1 && (pfd.revents & libc::POLLHUP) != 0 }
        }
        pub(super) fn done() {}
    }
}
