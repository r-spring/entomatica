//! Local-pipe IPC between clients and session holders: JSON handshake line then binary frames.
use crate::{board::Endpoint, util::{hash::random_hex, redact::zeroize_string}};
use anyhow::{bail, ensure, Context, Result};
#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
use interprocess::local_socket::{prelude::*, ConnectOptions, GenericNamespaced, Listener, ListenerOptions, Stream};
#[cfg(windows)]
use interprocess::ConnectWaitMode;
use serde::{Deserialize, Serialize};
use std::{io::{self, BufRead, BufReader, Read, Write}, mem::ManuallyDrop, sync::Arc, time::Duration};

pub const INPUT: u8 = b'I';
pub const RESIZE: u8 = b'R';
pub const OUTPUT: u8 = b'O';
pub const EXIT: u8 = b'X';
pub const SIZE: u8 = b'S';
pub const HISTORY: u8 = b'H';
pub const LARGEST: usize = 8 << 20;
pub const CHUNK: usize = 1 << 20;

#[derive(Serialize, Deserialize, Default)]
pub struct Request {
    pub token: String, pub op: String,
    #[serde(default)] pub text: String, #[serde(default)] pub keys: Vec<String>,
    #[serde(default)] pub enter: bool, #[serde(default)] pub delay: u64,
    #[serde(default)] pub cols: u16, #[serde(default)] pub rows: u16,
    #[serde(default)] pub frames: bool, #[serde(default)] pub history: u32,
}

impl Drop for Request {
    fn drop(&mut self) { zeroize_string(&mut self.token); }
}

#[derive(Serialize, Deserialize, Default)]
pub struct Reply {
    pub ok: bool,
    #[serde(default)] pub error: String, #[serde(default)] pub text: String,
    #[serde(default)] pub cols: u16, #[serde(default)] pub rows: u16,
}

pub fn size_bytes(cols: u16, rows: u16) -> [u8; 4] {
    let ([c0, c1], [r0, r1]) = (cols.to_le_bytes(), rows.to_le_bytes());
    [c0, c1, r0, r1]
}
pub fn secret() -> Result<String> { random_hex(16) }

/// Constant-time byte-slice comparison for session IPC tokens.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = (a.len() ^ b.len()) as u8;
    if a.len() != b.len() { diff |= 1; }
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

#[cfg(unix)]
const STALE_SOCKET_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(unix)]
fn socket_owner_pid(name: &str, prefix: &str) -> Option<u32> {
    let rest = name.strip_prefix(prefix)?.strip_prefix('p')?;
    let (digits, _) = rest.split_once('-')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    digits.parse::<u32>().ok().filter(|&p| p > 0)
}

#[cfg(unix)]
pub(crate) fn sweep_stale_sockets(dir: &std::path::Path, prefix: &str) {
    sweep_stale_sockets_older_than(dir, prefix, STALE_SOCKET_GRACE);
}

#[cfg(unix)]
fn sweep_stale_sockets_older_than(dir: &std::path::Path, prefix: &str, min_age: std::time::Duration) {
    use std::os::unix::fs::FileTypeExt;
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_s) = name.to_str() else { continue };
        if !name_s.starts_with(prefix) || !name_s.ends_with(".sock") { continue; }
        let p = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() || !meta.file_type().is_socket() { continue; }
        if let Some(pid) = socket_owner_pid(name_s, prefix) {
            // Never probe or unlink a socket owned by a live process (avoids mid-bind race and spurious connects).
            if crate::program::process_start(pid).is_some() { continue; }
        } else {
            // Unnamed sockets (e.g. relay/bus sockets) require an age grace window so concurrent bind->listen cannot be unlinked.
            let old_enough = min_age.is_zero()
                || meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age >= min_age);
            if !old_enough { continue; }
        }
        if let Err(err) = std::os::unix::net::UnixStream::connect(&p) {
            if err.kind() == io::ErrorKind::ConnectionRefused {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn private_socket_dir(preferred: Option<std::path::PathBuf>, file_name: &str) -> Result<std::path::PathBuf> {
    let fits = |d: &std::path::Path| d.is_absolute() && d.join(file_name).as_os_str().len() < 100;
    if let Some(d) = preferred {
        if fits(&d) && crate::util::path::ensure_private_dir(&d).is_ok() {
            return Ok(d);
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let xdg_path = std::path::PathBuf::from(xdg);
        if xdg_path.is_absolute() {
            let d = xdg_path.join("entomatica");
            if fits(&d) && crate::util::path::ensure_private_dir(&d).is_ok() {
                return Ok(d);
            }
        }
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let tmp = std::env::temp_dir().join(format!("entomatica-{uid}"));
    if fits(&tmp) && crate::util::path::ensure_private_dir(&tmp).is_ok() {
        return Ok(tmp);
    }
    let fallback = std::path::PathBuf::from(format!("/tmp/entomatica-{uid}"));
    crate::util::path::ensure_private_dir(&fallback)?;
    Ok(fallback)
}

#[cfg(all(unix, not(test)))]
pub fn endpoint() -> Result<Endpoint> {
    let tag = secret()?;
    let file_name = format!("h-p{}-{}.sock", std::process::id(), &tag[..16]);
    let dir = private_socket_dir(crate::home::folder("s").ok(), &file_name)?;
    sweep_stale_sockets(&dir, "h-");
    Ok(Endpoint { name: dir.join(file_name).to_string_lossy().into_owned(), token: secret()? })
}

#[cfg(any(windows, all(unix, test)))]
pub fn endpoint() -> Result<Endpoint> {
    Ok(Endpoint { name: format!("entomatica-{}.sock", secret()?), token: secret()? })
}

/// The security identifier of the user that this process runs as, in its written form.
#[cfg(windows)]
pub(crate) fn current_user_sid() -> Result<String> {
    use std::ffi::c_void;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER: u32 = 1;
    #[repr(C)]
    struct SidAndAttributes { sid: *mut c_void, attributes: u32 }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(proc_h: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn GetTokenInformation(token: *mut c_void, class: u32, info: *mut c_void, len: u32, ret_len: *mut u32) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> i32;
    }
    // SAFETY: Win32 handles and LocalAlloc pointers are checked and freed before returning.
    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        ensure!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0, "OpenProcessToken failed");
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TOKEN_USER, std::ptr::null_mut(), 0, &mut needed);
        if (needed as usize) < std::mem::size_of::<SidAndAttributes>() {
            CloseHandle(token);
            bail!("GetTokenInformation returned invalid buffer length");
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(token, TOKEN_USER, buf.as_mut_ptr().cast(), needed, &mut needed);
        CloseHandle(token);
        ensure!(ok != 0, "GetTokenInformation failed");
        let sid_attr = std::ptr::read_unaligned(buf.as_ptr().cast::<SidAndAttributes>());
        ensure!(!sid_attr.sid.is_null(), "Current user SID is null");
        let mut sid_wide: *mut u16 = std::ptr::null_mut();
        ensure!(ConvertSidToStringSidW(sid_attr.sid, &mut sid_wide) != 0 && !sid_wide.is_null(), "ConvertSidToStringSidW failed");
        let mut len = 0usize;
        while *sid_wide.add(len) != 0 { len += 1; }
        let sid_str = String::from_utf16_lossy(std::slice::from_raw_parts(sid_wide, len));
        LocalFree(sid_wide.cast());
        Ok(sid_str)
    }
}

#[cfg(windows)]
fn owner_security_descriptor() -> Result<interprocess::os::windows::security_descriptor::SecurityDescriptor> {
    use interprocess::os::windows::security_descriptor::{AsSecurityDescriptorExt, BorrowedSecurityDescriptor};
    use std::ffi::c_void;
    const SDDL_REVISION_1: u32 = 1;
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16, rev: u32, sd: *mut *mut c_void, sd_size: *mut u32,
        ) -> i32;
    }
    let sddl = format!("D:P(A;;GA;;;{})", current_user_sid()?);
    let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the text ends in zero, and the LocalAlloc pointer is checked, copied and freed.
    unsafe {
        let mut raw_sd: *mut c_void = std::ptr::null_mut();
        ensure!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(wide.as_ptr(), SDDL_REVISION_1, &mut raw_sd, std::ptr::null_mut()) != 0
                && !raw_sd.is_null(),
            "ConvertStringSecurityDescriptorToSecurityDescriptorW failed"
        );
        let owned = BorrowedSecurityDescriptor::from_ptr(raw_sd).to_owned_sd();
        LocalFree(raw_sd);
        owned.context("Cloning named-pipe security descriptor")
    }
}

pub fn listen(endpoint: &Endpoint) -> Result<Listener> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;
        if endpoint.name.starts_with('/') {
            let p = Path::new(&endpoint.name);
            if let Some(parent) = p.parent() { crate::util::path::ensure_private_dir(parent)?; }
            ensure!(!crate::util::path::is_symlink_or_reparse(p), "Refusing to bind symlinked session socket");
            let _ = std::fs::remove_file(p);
            let name = p.to_fs_name::<GenericFilePath>().context("Invalid session socket path")?;
            let opts = ListenerOptions::new().name(name);
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
            let opts = {
                use interprocess::os::unix::local_socket::ListenerOptionsExt;
                opts.mode(0o600)
            };
            let listener = opts.create_sync().context("Could not open the session socket")?;
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
            return Ok(listener);
        }
        let name = endpoint.name.as_str().to_ns_name::<GenericNamespaced>().context("Invalid session pipe name")?;
        ListenerOptions::new().name(name).create_sync().context("Could not open the session pipe")
    }
    #[cfg(windows)]
    {
        use interprocess::os::windows::local_socket::ListenerOptionsExt;
        let name = endpoint.name.as_str().to_ns_name::<GenericNamespaced>().context("Invalid session pipe name")?;
        let sd = owner_security_descriptor().context("Could not build owner-only session pipe ACL")?;
        ListenerOptions::new().name(name).security_descriptor(sd).create_sync().context("Could not open the session pipe")
    }
}

/// Verifies on Unix that the connecting peer runs under the same effective UID (`SO_PEERCRED`/`getpeereid`).
pub fn verify_peer(stream: &Stream) -> Result<()> {
    #[cfg(unix)]
    {
        let creds = stream.peer_creds().context("Could not verify session peer credentials")?;
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        ensure!(creds.euid() == Some(me), "Refused session pipe connection from another user");
    }
    #[cfg(not(unix))]
    let _ = stream;
    Ok(())
}

/// Removes a Unix filesystem socket file created by [`endpoint`]. No-op on Windows or namespaced sockets.
pub fn cleanup_endpoint(endpoint: &Endpoint) {
    #[cfg(unix)]
    if endpoint.name.starts_with('/') {
        let p = std::path::Path::new(&endpoint.name);
        if !crate::util::path::is_symlink_or_reparse(p) { let _ = std::fs::remove_file(p); }
    }
    #[cfg(not(unix))]
    let _ = endpoint;
}

/// The pipe library closes every pipe on one thread, which waits until the other side has read it
/// all. One client that stops reading would keep every pipe dropped after it open, so here each
/// pipe waits on a thread of its own.
struct Held(ManuallyDrop<Stream>);
impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: this is the only take, and nothing uses the field after drop.
        let stream = unsafe { ManuallyDrop::take(&mut self.0) };
        #[cfg(unix)]
        drop(stream);
        #[cfg(windows)]
        {
            let Stream::NamedPipe(pipe) = stream;
            let pipe = std::fs::File::from(std::os::windows::io::OwnedHandle::from(pipe));
            let _ = std::thread::Builder::new().name("pipe close".into()).spawn(move || { let _ = pipe.sync_all(); });
        }
    }
}

#[derive(Clone)]
pub struct Pipe(Arc<Held>);
impl Read for Pipe { fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> { (&*self.0.0).read(buf) } }
impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> { (&*self.0.0).write(buf) }
    fn flush(&mut self) -> io::Result<()> { (&*self.0.0).flush() }
}

/// Queries how many bytes are waiting to be read from a Windows named pipe without blocking.
/// Calling `PeekNamedPipe` avoids holding the synchronous pipe I/O lock while multiplexing reads and writes.
#[cfg(windows)]
pub fn pipe_peek_available(pipe: &Pipe) -> io::Result<usize> {
    use std::ffi::c_void;
    use std::os::windows::io::{AsHandle, AsRawHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn PeekNamedPipe(
            pipe: *mut c_void,
            buffer: *mut c_void,
            buffer_size: u32,
            bytes_read: *mut u32,
            total_bytes_avail: *mut u32,
            bytes_left: *mut u32,
        ) -> i32;
    }
    match &*pipe.0.0 {
        Stream::NamedPipe(s) => {
            let mut avail: u32 = 0;
            // SAFETY: valid open named pipe handle; null buffer queries available byte count only.
            let ok = unsafe {
                PeekNamedPipe(
                    s.as_handle().as_raw_handle().cast(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut avail,
                    std::ptr::null_mut(),
                )
            };
            if ok != 0 {
                Ok(avail as usize)
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }
}

/// Aborts pending reads/writes on a [`Pipe`] so a kicked/lagging client exits immediately.
pub fn shutdown_pipe(pipe: &Pipe) {
    #[cfg(unix)]
    {
        use std::os::fd::{AsFd, AsRawFd};
        match &*pipe.0.0 {
            Stream::UdSocket(s) => {
                // SAFETY: valid open Unix socket fd; SHUT_RDWR wakes any blocked reader/writer.
                unsafe { libc::shutdown(s.as_fd().as_raw_fd(), libc::SHUT_RDWR); }
            }
        }
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::os::windows::io::{AsHandle, AsRawHandle};
        #[link(name = "kernel32")]
        extern "system" { fn CancelIoEx(file: *mut c_void, overlapped: *const c_void) -> i32; }
        match &*pipe.0.0 {
            Stream::NamedPipe(s) => {
                // SAFETY: valid open named pipe handle; cancels blocked synchronous reads/writes.
                unsafe { CancelIoEx(s.as_handle().as_raw_handle().cast(), std::ptr::null()); }
            }
        }
    }
}

pub struct Link { pub recv: BufReader<Pipe>, pub send: Pipe }
impl Link {
    pub fn new(stream: Stream) -> Self { let pipe = Pipe(Arc::new(Held(ManuallyDrop::new(stream)))); Self { recv: BufReader::new(pipe.clone()), send: pipe } }
    pub fn line<T: for<'a> Deserialize<'a>>(&mut self) -> Result<T> {
        let mut text = String::new();
        let n = (&mut self.recv).take(LARGEST as u64).read_line(&mut text).context("The session pipe closed")?;
        ensure!(n > 0 && text.ends_with('\n'), "The session pipe closed");
        Ok(serde_json::from_str(&text)?)
    }
    pub fn say<T: Serialize>(&mut self, message: &T) -> Result<()> {
        let mut text = serde_json::to_string(message)?;
        text.push('\n');
        self.send.write_all(text.as_bytes())?;
        self.send.flush()?;
        Ok(())
    }
}

pub(crate) fn connect(endpoint: &Endpoint) -> Result<Stream> {
    #[cfg(unix)]
    if endpoint.name.starts_with('/') {
        let name = std::path::Path::new(&endpoint.name).to_fs_name::<GenericFilePath>().context("Invalid session socket path")?;
        return Stream::connect(name).context("The session is not answering. If its owner has gone, entomatica list shows it as interrupted");
    }
    let name = endpoint.name.as_str().to_ns_name::<GenericNamespaced>().context("Invalid session pipe name")?;
    let options = ConnectOptions::new().name(name);
    // Without a limit, Windows waits forever for a pipe that still has open ends but no listener.
    #[cfg(windows)]
    let options = options.wait_mode(ConnectWaitMode::Timeout(Duration::from_secs(5)));
    options.connect_sync().context("The session is not answering. If its owner has gone, entomatica list shows it as interrupted")
}

pub fn ask(endpoint: &Endpoint, mut request: Request) -> Result<(Link, Reply)> {
    let stream = connect(endpoint)?;
    let _ = stream.set_recv_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_send_timeout(Some(Duration::from_secs(5)));
    let mut link = Link::new(stream);
    request.token = endpoint.token.clone();
    link.say(&request)?;
    let reply: Reply = link.line()?;
    let _ = link.send.0.0.set_recv_timeout(None);
    let _ = link.send.0.0.set_send_timeout(None);
    if !reply.ok { bail!("{}", reply.error); }
    Ok((link, reply))
}

pub fn frame(to: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > LARGEST {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Oversized session message"));
    }
    let mut head = [0u8; 5];
    head[0] = tag;
    head[1..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    to.write_all(&head)?;
    to.write_all(payload)?;
    to.flush()
}

pub fn next(from: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 5];
    match from.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe) => return Ok(None),
        Err(e) => return Err(e),
    }
    let size = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if size > LARGEST { return Err(io::Error::new(io::ErrorKind::InvalidData, "Oversized session message")); }
    let mut payload = vec![0u8; size];
    from.read_exact(&mut payload)?;
    Ok(Some((head[0], payload)))
}

const KEYS: &[(&str, &[u8])] = &[
    ("enter", b"\r"), ("return", b"\r"), ("esc", b"\x1b"), ("escape", b"\x1b"), ("tab", b"\t"),
    ("shift-tab", b"\x1b[Z"), ("backtab", b"\x1b[Z"), ("space", b" "), ("backspace", b"\x7f"),
    ("delete", b"\x1b[3~"), ("up", b"\x1b[A"), ("down", b"\x1b[B"), ("right", b"\x1b[C"),
    ("left", b"\x1b[D"), ("home", b"\x1b[H"), ("end", b"\x1b[F"), ("pageup", b"\x1b[5~"),
    ("pagedown", b"\x1b[6~"), ("ctrl-c", b"\x03"), ("ctrl-d", b"\x04"), ("ctrl-l", b"\x0c"),
    ("ctrl-u", b"\x15"), ("ctrl-z", b"\x1a"),
];

pub fn key(name: &str) -> Result<&'static [u8]> {
    let low = name.to_ascii_lowercase();
    KEYS.iter().find_map(|&(k, v)| (k == low).then_some(v)).with_context(|| {
        format!("Unknown key {low}. Use enter, esc, tab, shift-tab, space, backspace, delete, up, down, left, right, home, end, pageup, pagedown, ctrl-c, ctrl-d, ctrl-l, ctrl-u or ctrl-z")
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn unix_fs_socket_listen_mode_verify_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("h-test.sock");
        let ep = Endpoint { name: sock_path.to_string_lossy().into_owned(), token: secret().unwrap() };
        let listener = listen(&ep).unwrap();
        let mode = std::fs::symlink_metadata(&sock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let client_ep = Endpoint { name: ep.name.clone(), token: ep.token.clone() };
        let handle = std::thread::spawn(move || connect(&client_ep).unwrap());
        let server_stream = listener.accept().unwrap();
        verify_peer(&server_stream).unwrap();
        let _client = handle.join().unwrap();
        drop(server_stream);
        drop(listener);

        // Simulate crashed/SIGKILLed sockets left on disk (std::os::unix::net::UnixListener does not unlink on Drop).
        let stale_path = dir.path().join("h-stale.sock");
        let stale_l = std::os::unix::net::UnixListener::bind(&stale_path).unwrap();
        drop(stale_l);
        assert!(stale_path.exists());
        // Fresh unnamed socket is protected by grace window against concurrent bind->listen races.
        sweep_stale_sockets(dir.path(), "h-");
        assert!(stale_path.exists(), "fresh unnamed socket must be protected by grace window");
        // Once past grace window, dead socket is swept.
        sweep_stale_sockets_older_than(dir.path(), "h-", std::time::Duration::ZERO);
        assert!(!stale_path.exists(), "aged dead socket must be swept");

        // PID-tagged socket with live owner PID is never swept even if not listening; dead PID is swept immediately.
        let live_sock = dir.path().join(format!("h-p{}-live.sock", std::process::id()));
        let live_l = std::os::unix::net::UnixListener::bind(&live_sock).unwrap();
        drop(live_l);
        sweep_stale_sockets(dir.path(), "h-");
        assert!(live_sock.exists(), "live owner PID socket must not be swept");
        let _ = std::fs::remove_file(&live_sock);

        let dead_sock = dir.path().join(format!("h-p{}-dead.sock", u32::MAX / 2));
        let dead_l = std::os::unix::net::UnixListener::bind(&dead_sock).unwrap();
        drop(dead_l);
        sweep_stale_sockets(dir.path(), "h-");
        assert!(!dead_sock.exists(), "dead owner PID socket should be swept immediately");

        // cleanup_endpoint removes non-symlink socket path left behind on disk.
        let leftover = dir.path().join("h-cleanup.sock");
        let left_l = std::os::unix::net::UnixListener::bind(&leftover).unwrap();
        drop(left_l);
        assert!(leftover.exists());
        cleanup_endpoint(&Endpoint { name: leftover.to_string_lossy().into_owned(), token: secret().unwrap() });
        assert!(!leftover.exists());
    }

    #[test]
    fn private_socket_dir_falls_back_when_preferred_is_too_long_or_relative() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let long = std::path::PathBuf::from("/".to_owned() + &"a/".repeat(60));
        let chosen = private_socket_dir(Some(long), "h-0123456789abcdef01234567.sock").unwrap();
        assert!(chosen.is_absolute());
        assert!(chosen.join("h-0123456789abcdef01234567.sock").as_os_str().len() < 100);

        let prev_xdg = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", "relative/runtime");
        let rel = private_socket_dir(Some(std::path::PathBuf::from("relative/preferred")), "h-0123456789abcdef.sock").unwrap();
        match prev_xdg { Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v), None => std::env::remove_var("XDG_RUNTIME_DIR") }
        assert!(rel.is_absolute(), "socket dir must always be absolute: {}", rel.display());
    }
}

#[cfg(test)]
mod close_tests {
    use crate::panel::mock_pair;
    use std::{io::BufRead, sync::mpsc, thread, time::Duration};

    #[test]
    fn a_closed_pipe_ends_for_its_reader_while_another_client_reads_nothing() {
        let (idle, mut unread) = mock_pair();
        unread.say(&"never read").unwrap();
        drop(unread);
        let (mut reader, mut closing) = mock_pair();
        closing.say(&"read").unwrap();
        assert_eq!(reader.line::<String>().unwrap(), "read");
        drop(closing);
        let (done, ended) = mpsc::channel();
        thread::spawn(move || { let _ = done.send(reader.recv.read_line(&mut String::new()).unwrap_or(0)); });
        let end = ended.recv_timeout(Duration::from_secs(10));
        drop(idle);
        assert_eq!(end, Ok(0), "the closed pipe stayed open behind the one that nobody reads");
    }
}
