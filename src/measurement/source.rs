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
use std::path::{Path, PathBuf};

const LINE_LIMIT: usize = 16 << 20;
/// How far one look reads, so that a pause never waits for a long file.
const LOOK_LIMIT: u64 = 64 << 20;
/// How far into an unknown file its first dated line is looked for.
const HEAD_LIMIT: u64 = 1 << 20;
/// How far back a session that goes on is read, to find the line where measuring begins.
const BACK_LIMIT: u64 = 4 << 20;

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

/// The new lines of a file that grows.
pub(super) struct Tail {
    path: PathBuf,
    offset: u64,
    partial: Vec<u8>,
    is_skipping: bool,
    since: u64,
    has_begun: bool,
}

impl Tail {
    pub(super) fn new(path: PathBuf, head: &Head, since: u64) -> Result<Self> {
        let length = File::open(&path)?.metadata()?.len();
        let offset = if head.is_whole { 0 } else { length.saturating_sub(BACK_LIMIT) };
        Ok(Self { path, offset, partial: Vec::new(), is_skipping: offset > 0, since, has_begun: head.is_whole })
    }

    /// The version line of a file that is not read from its first line.
    pub(super) fn begin(&self, head: Head, adapter: &mut Adapter, out: &mut Vec<Fact>) {
        if matches!(adapter, Adapter::Codex(_)) && !self.has_begun {
            if let Some(first) = head.first {
                adapter.line(&first, out);
            }
        }
    }

    /// False if the file got shorter, so that nothing connects it to what was read.
    pub(super) fn read(&mut self, adapter: &mut Adapter, out: &mut Vec<Fact>) -> Result<bool> {
        let len = std::fs::metadata(&self.path)?.len();
        if len < self.offset {
            return Ok(false);
        }
        if len == self.offset {
            return Ok(true);
        }
        let mut file = File::open(&self.path)?;
        if file.metadata()?.len() < self.offset {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut file = file.take(LOOK_LIMIT);
        let cap = usize::try_from((len - self.offset).min(LOOK_LIMIT)).unwrap_or(1 << 16).min(1 << 16);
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
