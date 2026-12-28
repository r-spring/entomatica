//! The user's own terminal, switched to pass every key through untouched while attached to a
//! session, and put back exactly as it was afterwards.
use anyhow::{ensure, Result};
use std::io::{self, Write};

const RESTORE_SEQ: &[u8] = b"\x1b[?1049l\x1b[0m\x1b[?25h\r\n";

#[cfg(windows)]
mod os {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    const RAW_IN_CLEAR: u32 = 0x1 | 0x2 | 0x4; // PROCESSED_INPUT | LINE_INPUT | ECHO_INPUT
    const VT_IN: u32 = 0x200;
    const VT_OUT: u32 = 0x1 | 0x4; // PROCESSED_OUTPUT | VIRTUAL_TERMINAL_PROCESSING
    const NO_AUTO_RETURN: u32 = 0x8;

    #[repr(C)] #[derive(Default)] struct Coord { x: i16, y: i16 }
    #[repr(C)] #[derive(Default)] struct Rect { left: i16, top: i16, right: i16, bottom: i16 }
    #[repr(C)] #[derive(Default)] struct ScreenInfo { size: Coord, cursor: Coord, attr: u16, win: Rect, max: Coord }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleMode(h: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut c_void, mode: u32) -> i32;
        fn GetConsoleScreenBufferInfo(h: *mut c_void, info: *mut ScreenInfo) -> i32;
        fn ReadConsoleW(h: *mut c_void, buf: *mut u16, n: u32, read: *mut u32, ctrl: *const c_void) -> i32;
    }

    fn stdin_h() -> *mut c_void { io::stdin().as_raw_handle().cast() }
    fn stdout_h() -> *mut c_void { io::stdout().as_raw_handle().cast() }

    fn mode(h: *mut c_void) -> Result<u32> {
        let mut m = 0;
        // SAFETY: process's own console handle and `m` outlives the call.
        ensure!(unsafe { GetConsoleMode(h, &mut m) } != 0, "This is not an interactive terminal");
        Ok(m)
    }

    /// Saved terminal mode for restoring after an ended child program.
    pub struct Kept { input: u32, output: u32 }

    impl Kept {
        pub fn now() -> Option<Self> { Some(Self { input: mode(stdin_h()).ok()?, output: mode(stdout_h()).ok()? }) }
        fn restore_modes(&self) {
            // SAFETY: process's own console handles.
            unsafe { SetConsoleMode(stdin_h(), self.input); SetConsoleMode(stdout_h(), self.output); }
        }
        pub fn restore(self) {
            // SAFETY: process's own console handles; VT output enabled briefly to emit reset.
            unsafe {
                SetConsoleMode(stdin_h(), self.input);
                SetConsoleMode(stdout_h(), self.output | VT_OUT);
                let mut out = io::stdout().lock();
                let _ = out.write_all(RESTORE_SEQ);
                let _ = out.flush();
                SetConsoleMode(stdout_h(), self.output);
            }
        }
    }

    pub struct Raw(Kept);

    impl Raw {
        pub fn enter() -> Result<Self> {
            let kept = Kept { input: mode(stdin_h())?, output: mode(stdout_h())? };
            // SAFETY: process's own console handles.
            unsafe {
                ensure!(
                    SetConsoleMode(stdin_h(), (kept.input & !RAW_IN_CLEAR) | VT_IN) != 0,
                    "This terminal cannot pass keys through. Use Windows Terminal or the editor's terminal"
                );
                if SetConsoleMode(stdout_h(), kept.output | VT_OUT | NO_AUTO_RETURN) == 0 {
                    SetConsoleMode(stdin_h(), kept.input);
                    anyhow::bail!("This terminal cannot show a session. Use Windows Terminal or the editor's terminal");
                }
            }
            Ok(Self(kept))
        }
    }

    impl Drop for Raw { fn drop(&mut self) { self.0.restore_modes(); } }

    pub fn size() -> Option<(u16, u16)> {
        let mut info = ScreenInfo::default();
        // SAFETY: `info` matches CONSOLE_SCREEN_BUFFER_INFO and outlives the call.
        if unsafe { GetConsoleScreenBufferInfo(stdout_h(), &mut info) } == 0 { return None; }
        let (cols, rows) = (info.win.right - info.win.left + 1, info.win.bottom - info.win.top + 1);
        (cols > 0 && rows > 0).then_some((cols as u16, rows as u16))
    }

    pub struct Keys { half: Option<u16> }

    impl Keys {
        pub fn new() -> Self { Self { half: None } }

        pub fn read(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
            let mut buf = [0u16; 1025];
            let prefix = match self.half.take() { Some(h) => { buf[0] = h; 1 } None => 0 };
            let mut count = 0u32;
            // SAFETY: `buf[prefix..]` holds at least 1024 code units and `count` outlives the call.
            if unsafe { ReadConsoleW(stdin_h(), buf.as_mut_ptr().add(prefix), 1024, &mut count, std::ptr::null()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let mut len = prefix + count as usize;
            if len > 0 && (0xD800..0xDC00).contains(&buf[len - 1]) {
                self.half = Some(buf[len - 1]);
                len -= 1;
            }
            for c in char::decode_utf16(buf[..len].iter().copied()) {
                out.extend_from_slice(c.unwrap_or(char::REPLACEMENT_CHARACTER).encode_utf8(&mut [0; 4]).as_bytes());
            }
            Ok(())
        }
    }

    pub struct Screen { carry: Vec<u8> }

    impl Screen {
        pub fn new() -> Self { Self { carry: Vec::new() } }

        pub fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
            self.carry.extend_from_slice(chunk);
            let mut text = String::with_capacity(self.carry.len());
            let mut keep: &[u8] = &[];
            let mut chunks = self.carry.utf8_chunks().peekable();
            while let Some(c) = chunks.next() {
                text.push_str(c.valid());
                let inv = c.invalid();
                if !inv.is_empty() {
                    if chunks.peek().is_none() && std::str::from_utf8(inv).is_err_and(|e| e.error_len().is_none()) {
                        keep = inv;
                    } else {
                        text.push(char::REPLACEMENT_CHARACTER);
                    }
                }
            }
            self.carry = keep.to_vec();
            let mut out = io::stdout().lock();
            out.write_all(text.as_bytes())?;
            out.flush()
        }
    }
}

#[cfg(unix)]
mod os {
    use super::*;
    use std::io::Read;

    /// Saved terminal mode for restoring after an ended child program.
    pub struct Kept { saved: libc::termios }

    impl Kept {
        pub fn now() -> Option<Self> {
            // SAFETY: termios is plain data; fd 0 is this process's stdin.
            unsafe {
                let mut saved: libc::termios = std::mem::zeroed();
                (libc::tcgetattr(0, &mut saved) == 0).then_some(Self { saved })
            }
        }
        fn restore_modes(&self) {
            // SAFETY: restores settings read from fd 0.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.saved); }
        }
        pub fn restore(self) {
            self.restore_modes();
            let mut out = io::stdout().lock();
            let _ = out.write_all(RESTORE_SEQ);
            let _ = out.flush();
        }
    }

    pub struct Raw(Kept);

    impl Raw {
        pub fn enter() -> Result<Self> {
            let kept = Kept::now().ok_or_else(|| anyhow::anyhow!("This is not an interactive terminal"))?;
            // SAFETY: termios is plain data; fd 0 is this process's stdin.
            unsafe {
                let mut now = kept.saved;
                libc::cfmakeraw(&mut now);
                ensure!(libc::tcsetattr(0, libc::TCSANOW, &now) == 0, "This terminal cannot pass keys through");
            }
            Ok(Self(kept))
        }
    }

    impl Drop for Raw { fn drop(&mut self) { self.0.restore_modes(); } }

    pub fn size() -> Option<(u16, u16)> {
        // SAFETY: winsize is plain data that outlives the call.
        unsafe {
            for fd in [1, 0, 2] {
                let mut s: libc::winsize = std::mem::zeroed();
                if libc::ioctl(fd, libc::TIOCGWINSZ, &mut s) == 0 && s.ws_col > 0 && s.ws_row > 0 {
                    return Some((s.ws_col, s.ws_row));
                }
            }
            None
        }
    }

    pub struct Keys;
    impl Keys {
        pub fn new() -> Self { Self }
        pub fn read(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
            let mut buf = [0u8; 4096];
            let n = loop {
                match io::stdin().lock().read(&mut buf) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            };
            if n == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
            out.extend_from_slice(&buf[..n]);
            Ok(())
        }
    }

    pub struct Screen;
    impl Screen {
        pub fn new() -> Self { Self }
        pub fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
            let mut out = io::stdout().lock();
            out.write_all(chunk)?;
            out.flush()
        }
    }
}

pub use os::{size, Kept, Keys, Raw, Screen};
