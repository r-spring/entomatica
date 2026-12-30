//! Linux tells an ordinary user of no process but its own children, so the session's tree is looked
//! at: four times a second while it changes, and every two seconds once it does not. Only the
//! processes already known are asked for their children, never every process on the computer.
use super::{norm, Recorder, Word, LOOKS};
use crate::program;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_millis(250);
const LATER: Duration = Duration::from_secs(2);

pub(super) struct Kept { pid: u32, start: u64 }

impl Kept {
    pub fn open(pid: u32) -> Option<Self> { Some(Self { pid, start: program::process_start(pid)? }) }
    pub fn start(&self) -> u64 { self.start }
    pub fn started_ms(&self) -> u64 {
        // SAFETY: reads a constant of the system.
        let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|t| *t > 0).unwrap_or(100);
        static BOOT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let boot = *BOOT.get_or_init(|| std::fs::read_to_string("/proc/stat").ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())).unwrap_or(0));
        boot * 1000 + self.start * 1000 / ticks
    }
    pub fn gone(&self) -> bool { program::process_start(self.pid) != Some(self.start) }
    /// Only a parent is told how its child ended.
    pub fn exit(&self) -> Option<i32> { None }
    pub fn parent(&self) -> Option<u32> {
        let text = std::fs::read_to_string(format!("/proc/{}/stat", self.pid)).ok()?;
        text[text.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok().filter(|p| *p > 0)
    }
    pub fn facts(&self) -> (String, String) {
        let raw = std::fs::read(format!("/proc/{}/cmdline", self.pid)).unwrap_or_default();
        let words: Vec<String> = raw.split(|b| *b == 0).filter(|w| !w.is_empty()).map(|w| String::from_utf8_lossy(w).into_owned()).collect();
        let path = std::fs::read_link(format!("/proc/{}/exe", self.pid)).map(|p| p.to_string_lossy().trim_end_matches(" (deleted)").to_owned()).ok()
            .or_else(|| words.first().cloned()).unwrap_or_default();
        let path = resolve_exe_path(path, words.first().map(String::as_str));
        let line = format_cmdline(&words);
        (path, line)
    }
}

/// One program can stand for many: `sh` is dash (or bash on Fedora/Arch/RHEL/openSUSE), and `ls`
/// may be coreutils. The name it was run by says which.
pub(super) fn resolve_exe_path(exe_path: String, argv0: Option<&str>) -> String {
    let exe_base = exe_path.rsplit('/').next();
    let argv0 = argv0.map(|w| w.trim_start_matches('-')).filter(|w| !w.is_empty());
    let argv0_base = argv0.and_then(|w| w.rsplit('/').next());
    let many = exe_base.is_some_and(|n| {
        matches!(n, "dash" | "busybox" | "toybox" | "coreutils")
            || (n == "bash" && argv0_base == Some("sh"))
    });
    argv0.filter(|_| many).map(str::to_owned).unwrap_or(exe_path)
}

/// Quote argv words as a shell would so words can be split back apart without mangling ASCII
/// single quotes inside shell scripts (such as Claude Code's `eval '...'` wrapper).
pub(super) fn format_cmdline(words: &[String]) -> String {
    words.iter().map(|w| {
        if !w.is_empty() && !w.contains(char::is_whitespace) {
            w.clone()
        } else if w.contains('\'') && !w.contains('"') {
            format!("\"{w}\"")
        } else {
            format!("'{}'", w.replace('\'', "\u{2019}"))
        }
    }).collect::<Vec<_>>().join(" ")
}

pub(super) struct Teller(Sender<Word>);
impl Teller { pub fn send(&self, word: Word) { let _ = self.0.send(word); } }
pub(super) type Ear = Receiver<Word>;
pub(super) fn channel() -> Option<(Teller, Ear)> { let (tell, ear) = mpsc::channel(); Some((Teller(tell), ear)) }

pub(super) fn children(pid: u32) -> Vec<u32> {
    let Ok(threads) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return Vec::new() };
    threads.flatten().filter_map(|t| std::fs::read_to_string(t.path().join("children")).ok())
        .flat_map(|t| t.split_whitespace().filter_map(|p| p.parse().ok()).collect::<Vec<u32>>()).collect()
}

/// Takes up what is new below `from`. True when anything was.
fn look(r: &mut Recorder, from: Vec<u32>, shared: bool) -> bool {
    let (mut open, mut any) = (from, false);
    while let Some(at) = open.pop() {
        for pid in children(at) {
            if (r.live.contains_key(&pid) && (shared || !r.is_shared(pid))) || r.apart.contains_key(&pid) { continue; }
            if r.begin(pid, Some(at), shared) { any = true; open.push(pid); }
        }
    }
    any
}

pub(super) fn run(mut r: Recorder, ear: Ear, ready: mpsc::SyncSender<()>) {
    let (root, shared) = (r.root, r.shared);
    r.begin(root, None, shared);
    look(&mut r, vec![root], shared);
    let _ = ready.send(());
    let mut wanted: Vec<(String, Instant, usize)> = Vec::new();
    let mut every = SOON;
    loop {
        // A panel's server is looked at only while a command of the task's own is awaited or runs.
        let own = r.live.values().any(|row| row.line["shared"] != true);
        let wait = if !wanted.is_empty() { Duration::from_millis(LOOKS[0]) } else if shared && !own { Duration::from_secs(3600) } else { every };
        match ear.recv_timeout(wait) {
            Ok(Word::Stop) | Err(RecvTimeoutError::Disconnected) => { r.sweep(); r.say(&serde_json::json!({ "e": "over", "at": super::now_ms() })); return; }
            Ok(Word::Asked(command)) => { if shared && wanted.len() < 64 { wanted.push((norm(&command), Instant::now(), 0)); } }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let (before, now) = (r.live.len(), Instant::now());
        r.sweep();
        r.apart.retain(|pid, start| program::process_start(*pid) == Some(*start));
        r.renew();
        let mut changed = r.live.len() != before;
        if wanted.iter().any(|(_, at, n)| LOOKS.get(*n).is_some_and(|ms| now >= *at + Duration::from_millis(*ms))) {
            let mut open = vec![root];
            while let Some(at) = open.pop() {
                for pid in children(at) {
                    if r.live.contains_key(&pid) && !r.is_shared(pid) { continue; }
                    open.push(pid);
                    let line = Kept::open(pid).map(|k| norm(&k.facts().1)).unwrap_or_default();
                    if let Some(n) = wanted.iter().position(|(w, ..)| line.contains(w.as_str())) { wanted.swap_remove(n); r.begin(pid, Some(at), false); open.pop(); changed = true; }
                }
            }
            for w in &mut wanted { while LOOKS.get(w.2).is_some_and(|ms| now >= w.1 + Duration::from_millis(*ms)) { w.2 += 1; } }
            wanted.retain(|w| w.2 < LOOKS.len());
        }
        let from: Vec<u32> = r.live.iter().filter(|(_, row)| row.line["shared"] != true).map(|(p, _)| *p).collect();
        changed |= look(&mut r, from, false);
        every = if changed { SOON } else { (every * 3 / 2).min(LATER) };
    }
}
