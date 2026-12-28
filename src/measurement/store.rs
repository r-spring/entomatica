//! Kept records, only after the user chose for how long. One file per measurement and day, whose
//! name says when it expires. A folder that cannot be made private keeps nothing.

use super::record::Record;
use crate::util::{path, time::format_utc_day};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

const DAY: i64 = 86_400;
/// Far more than any record needs.
const LINE_LIMIT: u64 = 1 << 16;

pub(super) struct Store {
    folder: PathBuf,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub(super) struct Stored {
    pub(super) days: usize,
    pub(super) bytes: u64,
    pub(super) oldest: Option<String>,
}

struct Kept {
    path: PathBuf,
    day: i64,
    keep_days: i64,
}

impl Store {
    pub(super) fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    /// Makes the folder private and reads back that it is.
    pub(super) fn protect(&self) -> Result<()> {
        path::ensure_private_dir(&self.folder)?;
        private::protect(&self.folder)
    }

    pub(super) fn append(&self, name: &str, keep_days: u32, records: &[Record], now: i64) -> Result<()> {
        ensure!(keep_days > 0, "Nothing may be kept");
        let file = self.folder.join(format!("{name}-{}-{keep_days}.jsonl", now.div_euclid(DAY)));
        ensure!(!path::is_symlink_or_reparse(&file), "Refusing to write through a link");
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut lines = Vec::new();
        for record in records {
            serde_json::to_writer(&mut lines, record)?;
            lines.push(b'\n');
        }
        options.open(&file)?.write_all(&lines).context("Keeping the measurement")
    }

    fn files(&self) -> Result<Vec<Kept>> {
        let mut files = Vec::new();
        if !self.folder.is_dir() {
            return Ok(files);
        }
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(parts) = name.to_str().and_then(|name| name.strip_suffix(".jsonl")) else { continue };
            let mut parts = parts.split('-').skip(1).map(str::parse::<i64>);
            if let (Some(Ok(day)), Some(Ok(keep_days)), None, true) =
                (parts.next(), parts.next(), parts.next(), entry.file_type()?.is_file())
            {
                files.push(Kept { path: entry.path(), day, keep_days });
            }
        }
        files.sort_by(|one, other| (one.day, &one.path).cmp(&(other.day, &other.path)));
        Ok(files)
    }

    pub(super) fn prune(&self, now: i64) -> Result<()> {
        let today = now.div_euclid(DAY);
        for file in self.files()? {
            if today - file.day >= file.keep_days {
                fs::remove_file(&file.path)?;
            }
        }
        Ok(())
    }

    pub(super) fn delete(&self) -> Result<()> {
        for file in self.files()? {
            fs::remove_file(&file.path)?;
        }
        Ok(())
    }

    pub(super) fn stored(&self) -> Result<Stored> {
        let files = self.files()?;
        let mut days: Vec<i64> = files.iter().map(|file| file.day).collect();
        days.dedup();
        let bytes = files.iter().filter_map(|file| fs::metadata(&file.path).ok()).map(|meta| meta.len()).sum();
        Ok(Stored { days: days.len(), bytes, oldest: days.first().map(|day| format_utc_day(day * DAY)) })
    }

    /// Every sound record, oldest first, and how many lines were not one.
    pub(super) fn read(&self) -> Result<(Vec<Record>, u64)> {
        let (mut records, mut refused) = (Vec::new(), 0);
        for file in self.files()? {
            let mut lines = BufReader::new(File::open(&file.path)?);
            let mut line = Vec::new();
            loop {
                line.clear();
                if lines.by_ref().take(LINE_LIMIT).read_until(b'\n', &mut line)? == 0 {
                    break;
                }
                match serde_json::from_slice::<Record>(&line).ok().filter(Record::is_sound) {
                    Some(record) => records.push(record),
                    None => refused += 1,
                }
            }
        }
        Ok((records, refused))
    }
}

#[cfg(unix)]
mod private {
    use super::*;

    pub(super) fn protect(folder: &Path) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(folder)?;
        // SAFETY: geteuid takes nothing and cannot fail.
        let user = unsafe { libc::geteuid() };
        ensure!(meta.is_dir() && meta.mode() & 0o077 == 0 && meta.uid() == user, "This folder cannot be made private");
        Ok(())
    }
}

#[cfg(windows)]
mod private {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        SetFileSecurityW, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };

    /// Full access for this user, for everything made inside too, and nothing inherited.
    pub(super) fn protect(folder: &Path) -> Result<()> {
        let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let sddl: Vec<u16> =
            format!("D:P(A;OICI;FA;;;{})", crate::wire::current_user_sid()?).encode_utf16().chain([0]).collect();
        let mut wanted = Descriptor(null_mut());
        // SAFETY: the text ends in zero, and the result is freed when dropped.
        let is_read = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut wanted.0, null_mut())
        };
        ensure!(is_read != 0, "This folder cannot be made private");
        // Windows can write a user in another way than it was given, so both are compared as it writes them.
        let only = wanted.written()?;
        let is_private = || -> Result<bool> { Ok(entries(&current(&wide)?.written()?) == entries(&only)) };
        if is_private()? {
            return Ok(());
        }
        // SAFETY: the path ends in zero, and the descriptor is alive.
        let is_set = unsafe {
            SetFileSecurityW(wide.as_ptr(), DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, wanted.0)
        };
        ensure!(is_set != 0 && is_private()?, "This folder cannot be made private");
        Ok(())
    }

    /// The entries of a list that inherits nothing, or none if it does.
    fn entries(sddl: &str) -> Option<&str> {
        let (flags, _) = sddl.strip_prefix("D:")?.split_once('(')?;
        flags.starts_with('P').then(|| &sddl[2 + flags.len()..])
    }

    struct Descriptor(PSECURITY_DESCRIPTOR);

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: Windows allocated it for its caller to free, or it is null.
            unsafe { LocalFree(self.0.cast()) };
        }
    }

    impl Descriptor {
        fn written(&self) -> Result<String> {
            let (mut text, mut length) = (null_mut(), 0);
            // SAFETY: the descriptor is alive, the length bounds the text, and the text is freed.
            unsafe {
                let is_text = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    self.0, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, &mut length,
                );
                ensure!(is_text != 0 && !text.is_null(), "This folder's protection cannot be read");
                let sddl = String::from_utf16_lossy(std::slice::from_raw_parts(text, length as usize));
                LocalFree(text.cast());
                Ok(sddl.trim_end_matches('\0').to_owned())
            }
        }
    }

    fn current(folder: &[u16]) -> Result<Descriptor> {
        let mut descriptor = Descriptor(null_mut());
        // SAFETY: the path ends in zero, and the result is freed when dropped.
        let code = unsafe {
            GetNamedSecurityInfoW(
                folder.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), null_mut(), null_mut(),
                &mut descriptor.0,
            )
        };
        ensure!(code == 0, "This folder's protection cannot be read");
        Ok(descriptor)
    }
}
