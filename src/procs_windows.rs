//! Windows tells of every process of a job as it starts and ends. The job has no limits, and a program
//! may leave it as before (`BREAKAWAY_OK`), so nothing about a session changes. The thread sleeps in
//! between: it wakes for a start, an end, a word from its owner, and once in ten minutes.
use super::{norm, Recorder, Word, LOOKS};
use crate::program;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

#[link(name = "kernel32")]
extern "system" {
    fn CreateIoCompletionPort(file: HANDLE, port: HANDLE, key: usize, threads: u32) -> HANDLE;
    fn GetQueuedCompletionStatus(port: HANDLE, bytes: *mut u32, key: *mut usize, overlapped: *mut usize, wait: u32) -> i32;
    fn PostQueuedCompletionStatus(port: HANDLE, bytes: u32, key: usize, overlapped: usize) -> i32;
}
#[link(name = "ntdll")]
extern "system" { fn NtQueryInformationProcess(process: HANDLE, class: u32, info: *mut std::ffi::c_void, len: u32, ret: *mut u32) -> i32; }

fn cmdline_from_handle(h: HANDLE) -> Option<String> {
    #[repr(C)]
    struct UnicodeString { length: u16, _max_length: u16, buffer: *const u16 }
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = -1_073_741_820;
    const STATUS_BUFFER_TOO_SMALL: i32 = -1_073_741_789;
    const STATUS_BUFFER_OVERFLOW: i32 = -2_147_483_643;
    const MAX_CMDLINE_BYTES: usize = 65_536;
    if h.is_null() { return None; }
    // SAFETY: caller passes a live query-limited handle; buffer is 8-byte aligned and bounds-checked.
    unsafe {
        let mut buf = vec![0u64; 512];
        let mut ret = 0u32;
        let mut byte_cap = buf.len() * size_of::<u64>();
        let mut status = NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr().cast(), byte_cap as u32, &mut ret);
        if matches!(status, STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW)
            && (ret as usize) > byte_cap && (ret as usize) <= MAX_CMDLINE_BYTES
        {
            buf.resize((ret as usize).div_ceil(size_of::<u64>()), 0);
            byte_cap = buf.len() * size_of::<u64>();
            status = NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr().cast(), byte_cap as u32, &mut ret);
        }
        if status != 0 || byte_cap < size_of::<UnicodeString>() { return None; }
        let us = &*(buf.as_ptr().cast::<UnicodeString>());
        if us.length == 0 || us.buffer.is_null() || us.length % 2 != 0 { return None; }
        let base = buf.as_ptr() as usize;
        let ptr = us.buffer as usize;
        let byte_len = usize::from(us.length);
        if ptr < base || !ptr.is_multiple_of(align_of::<u16>()) || ptr.checked_sub(base)?.checked_add(byte_len)? > byte_cap { return None; }
        let words = std::slice::from_raw_parts(us.buffer, byte_len / 2);
        Some(String::from_utf16_lossy(words))
    }
}

const NEW: u32 = 6;
const EXIT: u32 = 7;
const ABNORMAL: u32 = 8;
const OWNER: usize = 1;
const JOB: usize = 2;
/// Word from a job is not promised, so what is known is compared with it this often.
const COMPARE: Duration = Duration::from_secs(600);

struct Owned(HANDLE);
// SAFETY: a kernel handle may be used from any thread.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}
impl Drop for Owned { fn drop(&mut self) { unsafe { CloseHandle(self.0); } } } // SAFETY: owned and closed once.

/// A process held by its handle, so that its number cannot pass to another meanwhile.
pub(super) struct Kept { handle: Owned, start: u64 }

impl Kept {
    pub fn open(pid: u32) -> Option<Self> {
        // SAFETY: a limited query handle, owned by the value returned.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() { return None; }
        let handle = Owned(handle);
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut made, mut gone, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: the handle is live and every pointer is to a local.
        if unsafe { GetProcessTimes(handle.0, &mut made, &mut gone, &mut kernel, &mut user) } == 0 { return None; }
        Some(Self { handle, start: (u64::from(made.dwHighDateTime) << 32) | u64::from(made.dwLowDateTime) })
    }
    pub fn start(&self) -> u64 { self.start }
    pub fn started_ms(&self) -> u64 { (self.start / 10_000).saturating_sub(11_644_473_600_000) }
    pub fn gone(&self) -> bool { unsafe { WaitForSingleObject(self.handle.0, 0) == 0 } } // SAFETY: live handle.
    pub fn exit(&self) -> Option<i32> {
        let mut code = 0u32;
        // A job tells of an end a moment before the process has its exit code.
        // SAFETY: live handle and a local.
        (unsafe { WaitForSingleObject(self.handle.0, 200) } == 0 && unsafe { GetExitCodeProcess(self.handle.0, &mut code) } != 0).then_some(code as i32)
    }
    pub fn parent(&self) -> Option<u32> {
        let mut info = [0usize; 6];
        // SAFETY: PROCESS_BASIC_INFORMATION is six words, the last of them the parent's number.
        let got = unsafe { NtQueryInformationProcess(self.handle.0, 0, info.as_mut_ptr().cast(), size_of_val(&info) as u32, std::ptr::null_mut()) };
        (got == 0).then_some(info[5] as u32).filter(|p| *p > 0)
    }
    pub fn facts(&self) -> (String, String) {
        let mut name = [0u16; 1024];
        let mut len = name.len() as u32;
        // SAFETY: the length given is the buffer's.
        let path = if unsafe { QueryFullProcessImageNameW(self.handle.0, 0, name.as_mut_ptr(), &mut len) } != 0 { String::from_utf16_lossy(&name[..len as usize]) } else { String::new() };
        let command = cmdline_from_handle(self.handle.0).unwrap_or_else(|| path.clone());
        (path, command)
    }
}

pub(super) struct Teller { port: Arc<Owned>, words: Sender<Word> }
impl Teller {
    pub fn send(&self, word: Word) { if self.words.send(word).is_ok() { unsafe { PostQueuedCompletionStatus(self.port.0, 0, OWNER, 0); } } } // SAFETY: the port lives as long as `self`.
}
pub(super) struct Ear { port: Arc<Owned>, words: Receiver<Word> }

pub(super) fn channel() -> Option<(Teller, Ear)> {
    // SAFETY: makes a port of its own.
    let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1) };
    if port.is_null() { return None; }
    let (port, (tell, words)) = (Arc::new(Owned(port)), mpsc::channel());
    Some((Teller { port: Arc::clone(&port), words: tell }, Ear { port, words }))
}

/// Puts a process, and so all it starts from now on, in a job that reports to `port`.
fn follow(port: &Owned, pid: u32) -> Option<Owned> {
    // SAFETY: structures match their classes; every handle is closed or owned.
    unsafe {
        let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
        if process.is_null() { return None; }
        let process = Owned(process);
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() { return None; }
        let job = Owned(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        let told = JOBOBJECT_ASSOCIATE_COMPLETION_PORT { CompletionKey: JOB as *mut _, CompletionPort: port.0 };
        let ok = SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32) != 0
            && SetInformationJobObject(job.0, JobObjectAssociateCompletionPortInformation, (&raw const told).cast(), size_of_val(&told) as u32) != 0
            && AssignProcessToJobObject(job.0, process.0) != 0;
        ok.then_some(job)
    }
}

pub(super) fn children(pid: u32) -> Vec<u32> { program::everyone().into_iter().filter(|(p, parent)| *parent == pid && *p != 0).map(|(p, _)| p).collect() }

/// Everything below `roots` now, parents first. One look at the whole list of processes.
fn below(roots: &[u32]) -> Vec<(u32, u32)> {
    let mut by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, parent) in program::everyone() {
        if pid != 0 { by_parent.entry(parent).or_default().push(pid); }
    }
    let (mut out, mut open, mut seen) = (Vec::new(), roots.to_vec(), roots.iter().copied().collect::<HashSet<u32>>());
    while let Some(at) = open.pop() {
        if let Some(kids) = by_parent.get(&at) {
            for &pid in kids { if seen.insert(pid) { out.push((pid, at)); open.push(pid); } }
        }
    }
    out
}

pub(super) fn run(mut r: Recorder, ear: Ear, ready: mpsc::SyncSender<()>) {
    let mut jobs: Vec<Owned> = Vec::new();
    // What a panel's conversation asked for and has not been found yet: when it was, and how often it was looked for.
    let mut wanted: Vec<(String, Instant, usize)> = Vec::new();
    let root = r.root;
    r.begin(root, None, r.shared);
    if !r.shared { jobs.extend(follow(&ear.port, root)); }
    // What had started before the job was there.
    let mut pre = Vec::new();
    for (pid, parent) in below(&[root]) {
        let shared = r.shared;
        if !shared {
            jobs.extend(follow(&ear.port, pid));
            pre.push(pid);
        }
        r.begin(pid, Some(parent), shared);
    }
    if !pre.is_empty() {
        for (pid, parent) in below(&pre) { r.begin(pid, Some(parent), false); }
    }
    let _ = ready.send(());
    let mut compared = Instant::now();
    loop {
        let next = wanted.iter().filter_map(|(_, at, n)| Some(*at + Duration::from_millis(*LOOKS.get(*n)?))).min();
        let wait = next.map_or(COMPARE, |at| at.saturating_duration_since(Instant::now())).as_millis() as u32;
        let (mut what, mut key, mut pid) = (0u32, 0usize, 0usize);
        // SAFETY: the port is live and every pointer is to a local. A job passes the process's number in place of a pointer.
        let got = unsafe { GetQueuedCompletionStatus(ear.port.0, &mut what, &mut key, &mut pid, wait) } != 0;
        match (got, key, what) {
            (true, JOB, NEW) => { r.begin(pid as u32, None, false); }
            (true, JOB, EXIT | ABNORMAL) => { r.end(pid as u32); r.apart.remove(&(pid as u32)); }
            (true, OWNER, _) => for word in ear.words.try_iter().collect::<Vec<_>>() {
                match word {
                    Word::Stop => { r.sweep(); r.say(&serde_json::json!({ "e": "over", "at": super::now_ms() })); return; }
                    Word::Asked(command) if r.shared => { if wanted.len() < 64 { wanted.push((norm(&command), Instant::now(), 0)); } }
                    Word::Asked(_) => {}
                }
            },
            _ => {}
        }
        let now = Instant::now();
        if wanted.iter().any(|(_, at, n)| LOOKS.get(*n).is_some_and(|ms| now >= *at + Duration::from_millis(*ms))) {
            let (mut taken, mut found): (HashSet<u32>, Vec<u32>) = (HashSet::new(), Vec::new());
            for (pid, parent) in below(&[root]) {
                if taken.contains(&parent) { r.begin(pid, Some(parent), false); taken.insert(pid); continue; }
                if r.live.contains_key(&pid) && !r.is_shared(pid) { continue; }
                let Some(line) = program::windows_cmdline(pid).map(|l| norm(&l)) else { continue };
                let Some(at) = wanted.iter().position(|(w, ..)| line.contains(w.as_str())) else { continue };
                wanted.swap_remove(at);
                jobs.extend(follow(&ear.port, pid));
                r.begin(pid, Some(parent), false);
                taken.insert(pid);
                found.push(pid);
            }
            // What it started between that look and its job.
            if !found.is_empty() { for (pid, parent) in below(&found) { r.begin(pid, Some(parent), false); } }
            for w in &mut wanted { while LOOKS.get(w.2).is_some_and(|ms| now >= w.1 + Duration::from_millis(*ms)) { w.2 += 1; } }
            wanted.retain(|w| w.2 < LOOKS.len());
        }
        if compared.elapsed() >= COMPARE { compared = Instant::now(); r.sweep(); }
        // A panel's jobs end with their commands. One with nothing in it is let go.
        if jobs.len() > 1 { jobs.retain(active); }
    }
}

fn active(job: &Owned) -> bool {
    // SAFETY: the structure matches its class.
    unsafe {
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
        QueryInformationJobObject(job.0, JobObjectBasicAccountingInformation, (&raw mut info).cast(), size_of_val(&info) as u32, std::ptr::null_mut()) == 0 || info.ActiveProcesses > 0
    }
}
