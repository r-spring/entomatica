//! How a client talks to the command that holds a session: one local pipe per session, never a
//! network port. The first line each way is JSON. An attached client then exchanges frames.
use crate::board::Endpoint;
use anyhow::{bail, ensure, Context, Result};
use interprocess::local_socket::{
    prelude::*, GenericNamespaced, Listener, ListenerOptions, Stream,
};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::Arc;

pub const INPUT: u8 = b'I';
pub const RESIZE: u8 = b'R';
pub const OUTPUT: u8 = b'O';
pub const EXIT: u8 = b'X';
/// The session's size, as `R` lays it out: columns then rows, each two bytes little-endian. A
/// client that asked for frames is sent it first and again after every resize, whoever made it.
pub const SIZE: u8 = b'S';
/// Lines that scrolled off the top before a client attached, for its scrollback.
pub const HISTORY: u8 = b'H';
// No message a client sends legitimately is larger than a pasted document.
const LARGEST: usize = 8 << 20;

#[derive(Serialize, Deserialize, Default)]
pub struct Request {
    pub token: String,
    /// attach, type, screen or stop
    pub op: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub enter: bool,
    /// Milliseconds to wait before typing, for a program that has only just said it is starting.
    #[serde(default)]
    pub delay: u64,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
    /// An attach by a program that draws the session itself: it is sent the size first, and the
    /// size is left as it is. A holder from before 0.19.0 ignores this and sends no size.
    #[serde(default)]
    pub frames: bool,
    /// With frames: how many of the lines that scrolled off to send before the picture.
    #[serde(default)]
    pub history: u32,
}

/// The four bytes of an `R` or `S` frame.
pub fn size_bytes(cols: u16, rows: u16) -> [u8; 4] {
    let mut payload = [0u8; 4];
    payload[..2].copy_from_slice(&cols.to_le_bytes());
    payload[2..].copy_from_slice(&rows.to_le_bytes());
    payload
}

#[derive(Serialize, Deserialize, Default)]
pub struct Reply {
    pub ok: bool,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
}

/// 128 unpredictable bits as text, for a pipe name or a token.
pub fn secret() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("No random numbers available: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn endpoint() -> Result<Endpoint> {
    Ok(Endpoint {
        name: format!("entomatica-{}.sock", secret()?),
        token: secret()?,
    })
}

pub fn listen(endpoint: &Endpoint) -> Result<Listener> {
    let name = endpoint
        .name
        .as_str()
        .to_ns_name::<GenericNamespaced>()
        .context("Invalid session pipe name")?;
    ListenerOptions::new()
        .name(name)
        .create_sync()
        .context("Could not open the session pipe")
}

/// One end of a session pipe. Clones share it, so one thread can read while another writes.
#[derive(Clone)]
pub struct Pipe(Arc<Stream>);

impl Read for Pipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buffer)
    }
}

impl Write for Pipe {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        (&*self.0).write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.0).flush()
    }
}

pub struct Link {
    pub recv: BufReader<Pipe>,
    pub send: Pipe,
}

impl Link {
    pub fn new(stream: Stream) -> Self {
        let pipe = Pipe(Arc::new(stream));
        Self {
            recv: BufReader::new(pipe.clone()),
            send: pipe,
        }
    }

    pub fn line<T: for<'a> Deserialize<'a>>(&mut self) -> Result<T> {
        let mut text = String::new();
        let n = (&mut self.recv)
            .take(LARGEST as u64)
            .read_line(&mut text)
            .context("The session pipe closed")?;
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

/// Open a pipe to a held session and make one request.
pub fn ask(endpoint: &Endpoint, mut request: Request) -> Result<(Link, Reply)> {
    let name = endpoint
        .name
        .as_str()
        .to_ns_name::<GenericNamespaced>()
        .context("Invalid session pipe name")?;
    let stream = Stream::connect(name).context(
        "The session is not answering. If its owner has gone, entomatica list shows it as interrupted",
    )?;
    let mut link = Link::new(stream);
    request.token = endpoint.token.clone();
    link.say(&request)?;
    let reply: Reply = link.line()?;
    if !reply.ok {
        bail!("{}", reply.error);
    }
    Ok((link, reply))
}

pub fn frame(to: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    let mut head = [0u8; 5];
    head[0] = tag;
    head[1..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    to.write_all(&head)?;
    to.write_all(payload)?;
    to.flush()
}

/// The next frame, or None when the other side has closed the pipe.
pub fn next(from: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 5];
    match from.read_exact(&mut head) {
        Ok(()) => {}
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
            ) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    }
    let size = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if size > LARGEST {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Oversized session message",
        ));
    }
    let mut payload = vec![0u8; size];
    from.read_exact(&mut payload)?;
    Ok(Some((head[0], payload)))
}

/// The bytes a named key sends to a terminal program.
pub fn key(name: &str) -> Result<&'static [u8]> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => b"\r",
        "esc" | "escape" => b"\x1b",
        "tab" => b"\t",
        "shift-tab" | "backtab" => b"\x1b[Z",
        "space" => b" ",
        "backspace" => b"\x7f",
        "delete" => b"\x1b[3~",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        "home" => b"\x1b[H",
        "end" => b"\x1b[F",
        "pageup" => b"\x1b[5~",
        "pagedown" => b"\x1b[6~",
        "ctrl-c" => b"\x03",
        "ctrl-d" => b"\x04",
        "ctrl-l" => b"\x0c",
        "ctrl-u" => b"\x15",
        "ctrl-z" => b"\x1a",
        other => bail!("Unknown key {other}. Use enter, esc, tab, shift-tab, space, backspace, delete, up, down, left, right, home, end, pageup, pagedown, ctrl-c, ctrl-d, ctrl-l, ctrl-u or ctrl-z"),
    })
}
