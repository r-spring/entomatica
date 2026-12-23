//! The user's own terminal, switched to pass every key through untouched while attached to a
//! session, and put back exactly as it was afterwards.
use anyhow::{ensure, Result};
use std::io;

#[cfg(windows)]
mod os {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    const LINE_INPUT: u32 = 0x2;
    const ECHO_INPUT: u32 = 0x4;
    const PROCESSED_INPUT: u32 = 0x1;
    const VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
    const PROCESSED_OUTPUT: u32 = 0x1;
    const VIRTUAL_TERMINAL_PROCESSING: u32 = 0x4;
    const DISABLE_NEWLINE_AUTO_RETURN: u32 = 0x8;

    #[repr(C)]
    #[derive(Default)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i16,
        top: i16,
        right: i16,
        bottom: i16,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ScreenInfo {
        size: Coord,
        cursor: Coord,
        attributes: u16,
        window: Rect,
        largest: Coord,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleMode(handle: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut c_void, mode: u32) -> i32;
        fn GetConsoleScreenBufferInfo(handle: *mut c_void, info: *mut ScreenInfo) -> i32;
        fn ReadConsoleW(
            handle: *mut c_void,
            buffer: *mut u16,
            count: u32,
            read: *mut u32,
            control: *const c_void,
        ) -> i32;
    }

    fn input() -> *mut c_void {
        io::stdin().as_raw_handle().cast()
    }

    fn output() -> *mut c_void {
        io::stdout().as_raw_handle().cast()
    }

    fn mode(handle: *mut c_void) -> Result<u32> {
        let mut mode = 0;
        // SAFETY: the handle is this process's own console handle and `mode` outlives the call.
        ensure!(
            unsafe { GetConsoleMode(handle, &mut mode) } != 0,
            "This is not an interactive terminal"
        );
        Ok(mode)
    }

    pub struct Raw {
        input: u32,
        output: u32,
    }

    impl Raw {
        pub fn enter() -> Result<Self> {
            let saved = Self {
                input: mode(input())?,
                output: mode(output())?,
            };
            let keys = (saved.input & !(LINE_INPUT | ECHO_INPUT | PROCESSED_INPUT))
                | VIRTUAL_TERMINAL_INPUT;
            let screen = saved.output
                | PROCESSED_OUTPUT
                | VIRTUAL_TERMINAL_PROCESSING
                | DISABLE_NEWLINE_AUTO_RETURN;
            // SAFETY: both handles are this process's own console handles.
            unsafe {
                ensure!(
                    SetConsoleMode(input(), keys) != 0,
                    "This terminal cannot pass keys through. Use Windows Terminal or the editor's terminal"
                );
                if SetConsoleMode(output(), screen) == 0 {
                    SetConsoleMode(input(), saved.input);
                    anyhow::bail!("This terminal cannot show a session. Use Windows Terminal or the editor's terminal");
                }
            }
            Ok(saved)
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            // SAFETY: both handles are this process's own console handles.
            unsafe {
                SetConsoleMode(input(), self.input);
                SetConsoleMode(output(), self.output);
            }
        }
    }

    /// How the terminal is set now, for putting back after a program that set it otherwise was
    /// ended before it could.
    pub struct Kept {
        input: u32,
        output: u32,
    }

    impl Kept {
        pub fn now() -> Option<Self> {
            Some(Self {
                input: mode(input()).ok()?,
                output: mode(output()).ok()?,
            })
        }

        pub fn restore(self) {
            use std::io::Write;
            // SAFETY: both handles are this process's own console handles.
            unsafe {
                SetConsoleMode(input(), self.input);
                // The screen the program may have left: its own screen, a hidden cursor,
                // colours. Said in the terminal's own words, which it reads only with virtual
                // terminal processing on.
                SetConsoleMode(output(), self.output | PROCESSED_OUTPUT | VIRTUAL_TERMINAL_PROCESSING);
                let mut out = io::stdout().lock();
                let _ = out.write_all(b"\x1b[?1049l\x1b[0m\x1b[?25h\r\n");
                let _ = out.flush();
                SetConsoleMode(output(), self.output);
            }
        }
    }

    pub fn size() -> Option<(u16, u16)> {
        let mut info = ScreenInfo::default();
        // SAFETY: `info` is a correctly laid out CONSOLE_SCREEN_BUFFER_INFO that outlives the call.
        if unsafe { GetConsoleScreenBufferInfo(output(), &mut info) } == 0 {
            return None;
        }
        let cols = info.window.right - info.window.left + 1;
        let rows = info.window.bottom - info.window.top + 1;
        (cols > 0 && rows > 0).then_some((cols as u16, rows as u16))
    }

    /// Keys typed since the last call, as the bytes a terminal program expects. The console hands
    /// over UTF-16, and a character outside the basic plane can be split across two reads.
    pub struct Keys {
        half: Option<u16>,
    }

    impl Keys {
        pub fn new() -> Self {
            Self { half: None }
        }

        pub fn read(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
            let mut units = [0u16; 1024];
            let mut count = 0u32;
            // SAFETY: the buffer holds `units.len()` code units and `count` outlives the call.
            let ok = unsafe {
                ReadConsoleW(
                    input(),
                    units.as_mut_ptr(),
                    units.len() as u32,
                    &mut count,
                    std::ptr::null(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut all: Vec<u16> = self.half.take().into_iter().collect();
            all.extend_from_slice(&units[..count as usize]);
            if all.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
                self.half = all.pop();
            }
            for c in char::decode_utf16(all) {
                let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
            Ok(())
        }
    }

    // The console accepts text only, so bytes that are not UTF-8 are shown as the replacement
    // character, and a character split across two chunks waits for its other half.
    pub struct Screen {
        carry: Vec<u8>,
    }

    impl Screen {
        pub fn new() -> Self {
            Self { carry: Vec::new() }
        }

        pub fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
            use io::Write;
            self.carry.extend_from_slice(chunk);
            let mut text = String::new();
            let mut rest: &[u8] = &self.carry;
            loop {
                match std::str::from_utf8(rest) {
                    Ok(valid) => {
                        text.push_str(valid);
                        rest = &[];
                        break;
                    }
                    Err(e) => {
                        let (valid, after) = rest.split_at(e.valid_up_to());
                        text.push_str(std::str::from_utf8(valid).unwrap_or_default());
                        match e.error_len() {
                            Some(bad) => {
                                text.push(char::REPLACEMENT_CHARACTER);
                                rest = &after[bad..];
                            }
                            None => {
                                rest = after;
                                break;
                            }
                        }
                    }
                }
            }
            let keep = rest.to_vec();
            self.carry = keep;
            let mut out = io::stdout().lock();
            out.write_all(text.as_bytes())?;
            out.flush()
        }
    }
}

#[cfg(unix)]
mod os {
    use super::*;
    use std::io::{Read, Write};

    pub struct Raw {
        saved: libc::termios,
    }

    impl Raw {
        pub fn enter() -> Result<Self> {
            // SAFETY: termios is plain data, and descriptor 0 is this process's own input.
            unsafe {
                let mut now: libc::termios = std::mem::zeroed();
                ensure!(
                    libc::tcgetattr(0, &mut now) == 0,
                    "This is not an interactive terminal"
                );
                let saved = now;
                libc::cfmakeraw(&mut now);
                ensure!(
                    libc::tcsetattr(0, libc::TCSANOW, &now) == 0,
                    "This terminal cannot pass keys through"
                );
                Ok(Self { saved })
            }
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            // SAFETY: restores the settings read from the same descriptor.
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &self.saved);
            }
        }
    }

    /// How the terminal is set now, for putting back after a program that set it otherwise was
    /// ended before it could.
    pub struct Kept {
        saved: libc::termios,
    }

    impl Kept {
        pub fn now() -> Option<Self> {
            // SAFETY: termios is plain data, and descriptor 0 is this process's own input.
            unsafe {
                let mut saved: libc::termios = std::mem::zeroed();
                (libc::tcgetattr(0, &mut saved) == 0).then_some(Self { saved })
            }
        }

        pub fn restore(self) {
            // SAFETY: restores the settings read from the same descriptor.
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &self.saved);
            }
            // The screen the program may have left: its own screen, a hidden cursor, colours.
            let mut out = io::stdout().lock();
            let _ = out.write_all(b"\x1b[?1049l\x1b[0m\x1b[?25h\r\n");
            let _ = out.flush();
        }
    }

    pub fn size() -> Option<(u16, u16)> {
        // SAFETY: winsize is plain data that outlives the call.
        unsafe {
            let mut size: libc::winsize = std::mem::zeroed();
            if libc::ioctl(1, libc::TIOCGWINSZ, &mut size) != 0 {
                return None;
            }
            (size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col, size.ws_row))
        }
    }

    pub struct Keys;

    impl Keys {
        pub fn new() -> Self {
            Self
        }

        pub fn read(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
            let mut buffer = [0u8; 4096];
            let n = io::stdin().lock().read(&mut buffer)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            out.extend_from_slice(&buffer[..n]);
            Ok(())
        }
    }

    pub struct Screen;

    impl Screen {
        pub fn new() -> Self {
            Self
        }

        pub fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
            let mut out = io::stdout().lock();
            out.write_all(chunk)?;
            out.flush()
        }
    }
}

pub use os::{size, Kept, Keys, Raw, Screen};
