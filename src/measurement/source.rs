//! One file of one measured session: where to begin in it, and its new lines since.

use super::antigravity::{self, Antigravity};
use super::claude::{self, Claude};
use super::codex::{self, Codex};
use super::fact::{mentions, text, Dropped, Fact};
use super::grok::{self, Grok};
use super::time::written_ms;
use super::Provider;
use anyhow::Result;
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const LINE_LIMIT: usize = 16 << 20;
/// How far one look reads, so that a pause never waits for a long file.
const LOOK_LIMIT: u64 = 64 << 20;
/// How far into an unknown file its first dated line is looked for.
const HEAD_LIMIT: u64 = 1 << 20;
/// How far back a session that goes on is read, to find the line where measuring begins.
const BACK_LIMIT: u64 = 4 << 20;
/// Prefix length fingerprinted to detect atomic or in-place file replacement.
const HEAD_SIG_BYTES: usize = 256;

pub(super) enum Adapter {
    Codex(Codex),
    Claude(Claude),
    Antigravity(Antigravity),
    Grok(Grok),
}

impl Adapter {
    /// `is_whole` says that the session began under measurement.
    pub(super) fn new(provider: Provider, session: Option<String>, is_whole: bool, is_child: bool) -> Self {
        match provider {
            Provider::Codex => Self::Codex(Codex::new(session, is_whole)),
            Provider::Claude => Self::Claude(Claude::new(is_child)),
            Provider::Antigravity => Self::Antigravity(Antigravity::default()),
            Provider::Grok => Self::Grok(Grok::new(is_whole)),
        }
    }

    pub(super) fn rebase(&mut self) {
        match self {
            Self::Codex(it) => it.rebase(),
            Self::Claude(it) => it.rebase(),
            Self::Antigravity(it) => it.rebase(),
            Self::Grok(it) => it.rebase(),
        }
    }

    const fn words(&self) -> &'static [&'static str] {
        match self {
            Self::Codex(_) => codex::WORDS,
            Self::Claude(_) => claude::WORDS,
            Self::Antigravity(_) => antigravity::WORDS,
            Self::Grok(_) => grok::WORDS,
        }
    }

    pub(super) fn line(&mut self, line: &Value, out: &mut Vec<Fact>) {
        match self {
            Self::Codex(it) => it.line(line, out),
            Self::Claude(it) => it.line(line, out),
            Self::Antigravity(it) => it.line(line, out),
            Self::Grok(it) => it.line(line, out),
        }
    }

    /// Only Grok has a file of totals.
    pub(super) fn usage(&mut self, file: &Value, out: &mut Vec<Fact>) {
        if let Self::Grok(it) = self {
            it.usage(file, out);
        }
    }
}

fn dated(line: &Value) -> Option<u64> {
    ["timestamp", "created_at", "ts"].iter().find_map(|name| text(line, name)).and_then(written_ms)
}

/// How a file begins.
pub(super) struct Head {
    /// The first line with a time was written after `since`.
    pub(super) is_whole: bool,
    /// The first line, which can state the version for the whole file.
    first: Option<Value>,
}

/// None while the file has nothing to tell it by yet.
pub(super) fn head(path: &Path, since: u64) -> Result<Option<Head>> {
    let mut lines = BufReader::new(File::open(path)?.take(HEAD_LIMIT));
    let (mut line, mut first, mut read) = (Vec::new(), None, 0);
    loop {
        line.clear();
        read += lines.read_until(b'\n', &mut line)? as u64;
        if line.last() != Some(&b'\n') {
            let is_cut = read >= HEAD_LIMIT;
            return Ok(is_cut.then_some(Head { is_whole: false, first }));
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else { continue };
        let at = dated(&value);
        if first.is_none() {
            first = Some(value);
        }
        if let Some(at) = at {
            return Ok(Some(Head { is_whole: at >= since, first }));
        }
    }
}

fn read_head_sig(file: &mut File) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut buf = vec![0u8; HEAD_SIG_BYTES];
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}

/// The new lines of a file that grows.
pub(super) struct Tail {
    path: PathBuf,
    offset: u64,
    #[cfg(unix)]
    identity: (u64, u64),
    head_sig: Vec<u8>,
    mtime: Option<SystemTime>,
    partial: Vec<u8>,
    is_skipping: bool,
    since: u64,
    has_begun: bool,
}

impl Tail {
    pub(super) fn new(path: PathBuf, head: &Head, since: u64) -> Result<Self> {
        let mut file = File::open(&path)?;
        let meta = file.metadata()?;
        let length = meta.len();
        let offset = if head.is_whole { 0 } else { length.saturating_sub(BACK_LIMIT) };
        let head_sig = read_head_sig(&mut file)?;
        Ok(Self {
            path,
            offset,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino()),
            head_sig,
            mtime: meta.modified().ok(),
            partial: Vec::new(),
            is_skipping: offset > 0,
            since,
            has_begun: head.is_whole,
        })
    }

    /// The version line of a file that is not read from its first line.
    pub(super) fn begin(&self, head: Head, adapter: &mut Adapter, out: &mut Vec<Fact>) {
        if matches!(adapter, Adapter::Codex(_)) && !self.has_begun {
            if let Some(first) = head.first {
                adapter.line(&first, out);
            }
        }
    }

    /// False if the file got shorter or was replaced, so that nothing connects it to what was read.
    pub(super) fn read(&mut self, adapter: &mut Adapter, out: &mut Vec<Fact>) -> Result<bool> {
        let meta = std::fs::metadata(&self.path)?;
        let len = meta.len();
        if len < self.offset {
            return Ok(false);
        }
        #[cfg(unix)]
        if (meta.dev(), meta.ino()) != self.identity {
            return Ok(false);
        }
        let mtime = meta.modified().ok();
        if len == self.offset {
            if mtime.is_some() && mtime == self.mtime {
                return Ok(true);
            }
            let mut file = File::open(&self.path)?;
            let file_meta = file.metadata()?;
            if file_meta.len() < self.offset {
                return Ok(false);
            }
            #[cfg(unix)]
            if (file_meta.dev(), file_meta.ino()) != self.identity {
                return Ok(false);
            }
            if !self.head_sig.is_empty() {
                let sig = read_head_sig(&mut file)?;
                if !sig.starts_with(&self.head_sig) {
                    return Ok(false);
                }
            }
            self.mtime = file_meta.modified().ok();
            return Ok(true);
        }
        let mut file = File::open(&self.path)?;
        let file_meta = file.metadata()?;
        let file_len = file_meta.len();
        if file_len < self.offset {
            return Ok(false);
        }
        #[cfg(unix)]
        if (file_meta.dev(), file_meta.ino()) != self.identity {
            return Ok(false);
        }
        let sig = read_head_sig(&mut file)?;
        if !self.head_sig.is_empty() && !sig.starts_with(&self.head_sig) {
            return Ok(false);
        }
        if sig.len() > self.head_sig.len() {
            self.head_sig = sig;
        }
        self.mtime = file_meta.modified().ok();
        file.seek(SeekFrom::Start(self.offset))?;
        let mut file = file.take(LOOK_LIMIT);
        let cap = usize::try_from((file_len - self.offset).min(LOOK_LIMIT)).unwrap_or(1 << 16).min(1 << 16);
        let mut chunk = vec![0; cap.max(1)];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                return Ok(true);
            }
            self.offset += read as u64;
            for part in chunk[..read].split_inclusive(|byte| *byte == b'\n') {
                self.part(part, adapter, out);
            }
        }
    }

    fn part(&mut self, part: &[u8], adapter: &mut Adapter, out: &mut Vec<Fact>) {
        let is_end = part.last() == Some(&b'\n');
        if !self.is_skipping {
            self.partial.extend_from_slice(part);
            if self.partial.len() > LINE_LIMIT {
                self.is_skipping = true;
                out.push(Fact::Dropped(Dropped::Oversized));
            } else if is_end {
                self.line(adapter, out);
            }
        }
        if is_end || self.is_skipping {
            self.partial.clear();
        }
        self.is_skipping &= !is_end;
    }

    fn line(&mut self, adapter: &mut Adapter, out: &mut Vec<Fact>) {
        if !mentions(&self.partial, adapter.words()) {
            return;
        }
        let Ok(line) = serde_json::from_slice::<Value>(&self.partial) else {
            if self.has_begun {
                out.push(Fact::Dropped(Dropped::Malformed));
            }
            return;
        };
        match dated(&line) {
            Some(at) if at < self.since => return,
            Some(_) => self.has_begun = true,
            None => {}
        }
        if self.has_begun {
            adapter.line(&line, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    #[test]
    fn tail_detects_atomic_replacement_even_with_same_or_larger_size() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.jsonl");
        let line1 = "{\"ts\":\"2026-12-29T10:00:00Z\",\"type\":\"turn_started\",\"session_id\":\"s1\",\"model_id\":\"grok-4\"}\n";
        fs::write(&path, line1)?;

        let h = head(&path, 0)?.expect("head");
        let mut tail = Tail::new(path.clone(), &h, 0)?;
        let mut adapter = Adapter::new(Provider::Grok, None, h.is_whole, false);
        let mut out = Vec::new();
        assert!(tail.read(&mut adapter, &mut out)?);
        assert!(!out.is_empty());

        // Atomically replace with a same-size or larger file via rename (new inode on Unix).
        let replacement = dir.path().join("events.jsonl.new");
        let line2 = "{\"ts\":\"2026-12-29T10:05:00Z\",\"type\":\"turn_started\",\"session_id\":\"s2\",\"model_id\":\"grok-4-fast\"}\n";
        assert!(line2.len() >= line1.len());
        fs::write(&replacement, line2)?;
        fs::rename(&replacement, &path)?;

        out.clear();
        assert!(!tail.read(&mut adapter, &mut out)?, "atomic inode replacement must force rebase");
        Ok(())
    }

    #[test]
    fn tail_detects_inplace_head_overwrite_of_larger_size() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.jsonl");
        let line1 = "{\"ts\":\"2026-12-29T10:00:00Z\",\"type\":\"turn_started\",\"session_id\":\"s1\",\"model_id\":\"grok-4\"}\n";
        fs::write(&path, line1)?;

        let h = head(&path, 0)?.expect("head");
        let mut tail = Tail::new(path.clone(), &h, 0)?;
        let mut adapter = Adapter::new(Provider::Grok, None, h.is_whole, false);
        let mut out = Vec::new();
        assert!(tail.read(&mut adapter, &mut out)?);

        // Overwrite the same inode in place with completely different larger content.
        let line2 = "{\"ts\":\"2026-12-29T10:06:00Z\",\"type\":\"turn_started\",\"session_id\":\"s99\",\"model_id\":\"grok-4-extra-long\"}\n";
        assert!(line2.len() > line1.len());
        fs::write(&path, line2)?;

        out.clear();
        assert!(!tail.read(&mut adapter, &mut out)?, "in-place head overwrite must force rebase");
        Ok(())
    }
}
