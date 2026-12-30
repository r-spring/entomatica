//! Shared low-level utilities for time, text, paths, atomic file I/O, hashing, secret redaction,
//! subprocess execution, SQLite WAL setup, and lightweight CLI argument parsing.

/// UTC timestamps, strict ISO-8601 parsing, and compact human durations.
pub mod time {
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn now_u64() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }
    pub fn now_i64() -> i64 { now_u64() as i64 }

    fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
        let z = days_since_epoch + 719_468;
        let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        (yoe + era * 400 + i64::from(month <= 2), month as u32, day as u32)
    }

    pub fn format_utc_iso(secs: i64) -> String {
        let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
        let sod = secs.rem_euclid(86_400);
        format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", sod / 3600, (sod % 3600) / 60, sod % 60)
    }

    pub fn format_utc_day(secs: i64) -> String {
        let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
        format!("{y:04}-{m:02}-{d:02}")
    }

    fn max_day_in_month(year: i64, month: u32) -> Option<u32> {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
            4 | 6 | 9 | 11 => Some(30),
            2 => Some(if leap { 29 } else { 28 }),
            _ => None,
        }
    }

    fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
        let y = if month <= 2 { year - 1 } else { year };
        let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
        let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + i64::from(doy) - 719_468
    }

    fn parse_digits<T: std::str::FromStr>(t: &str, a: usize, z: usize) -> Option<T> {
        t.get(a..z).filter(|p| p.bytes().all(|c| c.is_ascii_digit()))?.parse().ok()
    }

    /// Parses ISO-8601 into Unix seconds, validating real calendar days, leap years, time, and offset.
    pub fn parse_iso8601_secs(s: &str) -> Option<i64> {
        let t = s.trim();
        let b = t.as_bytes();
        if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' { return None; }
        let (year, month_u, day_u): (i64, u32, u32) = (parse_digits(t, 0, 4)?, parse_digits(t, 5, 7)?, parse_digits(t, 8, 10)?);
        let (hour, min, sec): (i64, i64, i64) = (parse_digits(t, 11, 13)?, parse_digits(t, 14, 16)?, parse_digits(t, 17, 19)?);
        if !(1..=max_day_in_month(year, month_u)?).contains(&day_u) || hour > 23 || min > 59 || sec > 59 { return None; }
        let mut rest = &t[19..];
        if let Some(frac) = rest.strip_prefix('.') {
            let after = frac.trim_start_matches(|c: char| c.is_ascii_digit());
            if after.len() == frac.len() { return None; }
            rest = after;
        }
        let offset = match rest {
            "" | "Z" | "z" => 0i64,
            _ => {
                let sign = match *rest.as_bytes().first()? { b'+' => 1, b'-' => -1, _ => return None };
                let tz = &rest[1..];
                let (oh, om) = match tz.as_bytes() {
                    [a, b] if a.is_ascii_digit() && b.is_ascii_digit() => (tz.parse::<i64>().ok()?, 0),
                    [_, _, _, _] if tz.bytes().all(|c| c.is_ascii_digit()) => (tz[..2].parse().ok()?, tz[2..].parse().ok()?),
                    [a, b, b':', c, d] if [a, b, c, d].iter().all(|x| x.is_ascii_digit()) => (tz[..2].parse().ok()?, tz[3..].parse().ok()?),
                    _ => return None,
                };
                if oh > 23 || om > 59 { return None; }
                sign * (oh * 3600 + om * 60)
            }
        };
        Some(days_from_civil(year, month_u, day_u) * 86_400 + hour * 3600 + min * 60 + sec - offset)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct LocalTime { pub year: i32, pub month: u32, pub day: u32, pub hour: u32, pub min: u32, pub sec: u32 }

    #[cfg(windows)]
    mod win_tz {
        #[repr(C)] #[derive(Default)] pub struct FileTime { pub low: u32, pub high: u32 }
        #[repr(C)] #[derive(Default)] pub struct SysTime { pub y: u16, pub mo: u16, pub dow: u16, pub d: u16, pub h: u16, pub mi: u16, pub s: u16, pub ms: u16 }
        #[link(name = "kernel32")]
        extern "system" {
            pub fn FileTimeToSystemTime(ft: *const FileTime, st: *mut SysTime) -> i32;
            pub fn SystemTimeToFileTime(st: *const SysTime, ft: *mut FileTime) -> i32;
            pub fn SystemTimeToTzSpecificLocalTime(tz: *const std::ffi::c_void, utc: *const SysTime, loc: *mut SysTime) -> i32;
            pub fn TzSpecificLocalTimeToSystemTime(tz: *const std::ffi::c_void, loc: *const SysTime, utc: *mut SysTime) -> i32;
        }
        pub const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
    }

    pub fn local_parts(secs: i64) -> Option<LocalTime> {
        #[cfg(unix)] {
            let t = libc::time_t::try_from(secs).ok()?;
            // SAFETY: localtime_r writes to a stack-allocated libc::tm and is thread-safe.
            unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                if libc::localtime_r(&t, &mut tm).is_null() { return None; }
                Some(LocalTime { year: tm.tm_year + 1900, month: (tm.tm_mon + 1) as u32, day: tm.tm_mday as u32, hour: tm.tm_hour as u32, min: tm.tm_min as u32, sec: tm.tm_sec as u32 })
            }
        }
        #[cfg(windows)] {
            let ticks = u64::try_from(secs.checked_add(win_tz::EPOCH_DIFF_SECS)?).ok()?.checked_mul(10_000_000)?;
            let (ft, mut utc, mut loc) = (win_tz::FileTime { low: ticks as u32, high: (ticks >> 32) as u32 }, win_tz::SysTime::default(), win_tz::SysTime::default());
            // SAFETY: plain stack structs matching FILETIME and SYSTEMTIME.
            unsafe { if win_tz::FileTimeToSystemTime(&ft, &mut utc) == 0 || win_tz::SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut loc) == 0 { return None; } }
            Some(LocalTime { year: i32::from(loc.y), month: u32::from(loc.mo), day: u32::from(loc.d), hour: u32::from(loc.h), min: u32::from(loc.mi), sec: u32::from(loc.s) })
        }
    }

    pub fn local_to_unix(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> Option<i64> {
        if !(1..=max_day_in_month(i64::from(year), month)?).contains(&day) || hour > 23 || min > 59 || sec > 59 { return None; }
        #[cfg(unix)] {
            // SAFETY: mktime reads and normalizes a stack-allocated libc::tm.
            unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec, tm.tm_isdst) = (year.checked_sub(1900)?, (month - 1) as libc::c_int, day as libc::c_int, hour as libc::c_int, min as libc::c_int, sec as libc::c_int, -1);
                let t = libc::mktime(&mut tm);
                (t != -1).then_some(t as i64)
            }
        }
        #[cfg(windows)] {
            if !(1601..=9999).contains(&year) { return None; }
            let loc = win_tz::SysTime { y: year as u16, mo: month as u16, dow: 0, d: day as u16, h: hour as u16, mi: min as u16, s: sec as u16, ms: 0 };
            let (mut utc, mut ft) = (win_tz::SysTime::default(), win_tz::FileTime::default());
            // SAFETY: plain stack structs matching SYSTEMTIME and FILETIME.
            unsafe { if win_tz::TzSpecificLocalTimeToSystemTime(std::ptr::null(), &loc, &mut utc) == 0 || win_tz::SystemTimeToFileTime(&utc, &mut ft) == 0 { return None; } }
            Some((((u64::from(ft.high) << 32) | u64::from(ft.low)) / 10_000_000) as i64 - win_tz::EPOCH_DIFF_SECS)
        }
    }

    pub fn local_hhmm(secs: i64) -> String { local_parts(secs).map_or_else(|| "00:00".to_owned(), |p| format!("{:02}:{:02}", p.hour, p.min)) }
    pub fn local_day(secs: i64) -> String { local_parts(secs).map_or_else(|| format_utc_day(secs), |p| format!("{:04}-{:02}-{:02}", p.year, p.month, p.day)) }

    pub fn format_local(secs: i64, fmt: &str) -> String {
        use std::fmt::Write as _;
        let Some(p) = local_parts(secs) else { return String::new() };
        let (mut out, mut chars) = (String::with_capacity(fmt.len() + 8), fmt.chars());
        while let Some(c) = chars.next() {
            if c != '%' { out.push(c); continue; }
            match chars.next() {
                Some('Y') => { let _ = write!(out, "{:04}", p.year); }
                Some('m') => { let _ = write!(out, "{:02}", p.month); }
                Some('d') => { let _ = write!(out, "{:02}", p.day); }
                Some('H') => { let _ = write!(out, "{:02}", p.hour); }
                Some('M') => { let _ = write!(out, "{:02}", p.min); }
                Some('S') => { let _ = write!(out, "{:02}", p.sec); }
                Some('%') | None => out.push('%'),
                Some(other) => { out.push('%'); out.push(other); }
            }
        }
        out
    }

    /// Parses a local date (`YYYY-MM-DD`) or date-time (`YYYY-MM-DD[ T]HH:MM[:SS[.frac]]`) to Unix seconds.
    pub fn parse_local_secs(written: &str) -> Option<i64> {
        let t = written.trim();
        let b = t.as_bytes();
        if b.len() < 10 || b[4] != b'-' || b[7] != b'-' { return None; }
        let (year, month, day): (i32, u32, u32) = (parse_digits(t, 0, 4)?, parse_digits(t, 5, 7)?, parse_digits(t, 8, 10)?);
        let (hour, min, sec) = if b.len() == 10 { (0, 0, 0) } else {
            if !matches!(b[10], b' ' | b'T' | b't') || b.len() < 16 || b[13] != b':' { return None; }
            let (h, m): (u32, u32) = (parse_digits(t, 11, 13)?, parse_digits(t, 14, 16)?);
            let (s, mut rest) = if b.len() == 16 { (0, "") } else { if b.len() < 19 || b[16] != b':' { return None; } (parse_digits(t, 17, 19)?, &t[19..]) };
            if let Some(frac) = rest.strip_prefix('.') {
                let after = frac.trim_start_matches(|c: char| c.is_ascii_digit());
                if after.len() == frac.len() { return None; }
                rest = after;
            }
            if !rest.is_empty() { return None; }
            (h, m, s)
        };
        local_to_unix(year, month, day, hour, min, sec)
    }

    /// Returns `(start_secs, next_day_start_secs, "YYYY-MM-DD")` in local time.
    pub fn local_day_bounds(secs: i64) -> (i64, i64, String) {
        if let Some(p) = local_parts(secs) {
            if let Some(start) = local_to_unix(p.year, p.month, p.day, 0, 0, 0) {
                let (ny, nm, nd) = civil_from_days(days_from_civil(i64::from(p.year), p.month, p.day) + 1);
                let end = local_to_unix(ny as i32, nm, nd, 0, 0, 0).unwrap_or(start + 86_400);
                return (start, end, format!("{:04}-{:02}-{:02}", p.year, p.month, p.day));
            }
        }
        let s = secs.div_euclid(86_400) * 86_400;
        (s, s + 86_400, format_utc_day(secs))
    }

    pub fn format_relative_age(delta_secs: i64) -> String {
        match delta_secs {
            ..=0 => "just now".to_owned(),
            1..=59 => format!("{delta_secs}s ago"),
            60..=3_599 => format!("{}m ago", delta_secs / 60),
            3_600..=86_399 => format!("{}h ago", delta_secs / 3_600),
            _ => format!("{}d ago", delta_secs / 86_400),
        }
    }

    pub fn format_compact_duration(secs: u64) -> String {
        let pair = |a, u1, b, u2| if b == 0 { format!("{a}{u1}") } else { format!("{a}{u1} {b}{u2}") };
        match secs {
            0..=59 => format!("{secs}s"),
            60..=3_599 => pair(secs / 60, "m", secs % 60, "s"),
            3_600..=86_399 => pair(secs / 3_600, "h", (secs % 3_600) / 60, "m"),
            _ => pair(secs / 86_400, "d", (secs % 86_400) / 3_600, "h"),
        }
    }
}

/// UTF-8-safe clipping, JSON field accessors, percent encoding, and shell quoting.
pub mod text {
    use serde_json::Value;

    pub fn clip_chars(s: &str, max: usize) -> String { truncate_chars(s, max, "") }

    pub fn truncate_chars(s: &str, max: usize, suffix: &str) -> String {
        match s.char_indices().nth(max) { Some((i, _)) => format!("{}{suffix}", &s[..i]), None => s.to_owned() }
    }

    pub fn first_line(s: &str) -> &str {
        s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
    }

    pub fn one_line(s: &str, max: usize) -> String {
        clip_chars(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
    }

    pub fn json_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
        v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    }
    pub fn json_str_any<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
        keys.iter().find_map(|k| json_str(v, k))
    }
    pub fn json_u64(v: &Value, key: &str) -> Option<u64> { v.get(key).and_then(Value::as_u64) }
    pub fn json_bool(v: &Value, key: &str) -> Option<bool> { v.get(key).and_then(Value::as_bool) }

    pub fn percent_encode(s: &str) -> String {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                out.extend(['%', HEX[(b >> 4) as usize] as char, HEX[(b & 0x0f) as usize] as char]);
            }
        }
        out
    }

    pub fn percent_decode(s: &str) -> String {
        let bytes = s.as_bytes();
        let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit()
            {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
    }

    /// Display-only quoting of an argument string (not for shell execution).
    pub fn quote_arg(s: &str) -> String {
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"@+=:,./\\-_".contains(&b)) {
            return s.to_owned();
        }
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in s.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    for _ in 0..backslashes * 2 + 1 { out.push('\\'); }
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    for _ in 0..backslashes { out.push('\\'); }
                    backslashes = 0;
                    if matches!(ch, '$' | '`') { out.push('\\'); }
                    out.push(ch);
                }
            }
        }
        for _ in 0..backslashes * 2 { out.push('\\'); }
        out.push('"');
        out
    }

    pub fn posix_single_quote(s: &str) -> String {
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:=@+".contains(&b)) {
            s.to_owned()
        } else {
            format!("'{}'", s.replace('\'', "'\"'\"'"))
        }
    }

    pub fn parse_bool_pref(s: &str) -> Option<bool> {
        match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Some(true),
            "0" | "false" | "off" | "no" => Some(false),
            _ => None,
        }
    }

    pub fn strip_bom(s: &str) -> &str { s.strip_prefix('\u{feff}').unwrap_or(s) }
}

/// Cross-platform path normalization, containment, symlink/reparse checks, and private directories.
pub mod path {
    use anyhow::{Context, Result};
    use std::path::{Component, Path, PathBuf};
    use std::{env, fs};

    pub fn user_home() -> Option<PathBuf> {
        let keys = if cfg!(windows) { ["USERPROFILE", "HOME"] } else { ["HOME", "USERPROFILE"] };
        if let Some(p) = keys.into_iter().filter_map(env::var_os).filter(|v| !v.is_empty()).map(PathBuf::from).find(|p| p.is_absolute()) {
            return Some(p);
        }
        #[cfg(unix)]
        {
            use std::ffi::CStr;
            use std::os::unix::ffi::OsStrExt;
            let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let mut buf = vec![0u8; 4096];
            // SAFETY: getpwuid_r writes into pwd/buf; buf is grown on ERANGE.
            unsafe {
                let uid = libc::geteuid();
                loop {
                    let rc = libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr().cast(), buf.len(), &mut result);
                    if rc == libc::ERANGE && buf.len() < 1 << 20 {
                        buf.resize(buf.len() * 2, 0);
                        continue;
                    }
                    if rc == 0 && !result.is_null() && !pwd.pw_dir.is_null() {
                        let bytes = CStr::from_ptr(pwd.pw_dir).to_bytes();
                        let p = PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
                        if p.is_absolute() { return Some(p); }
                    }
                    break;
                }
            }
        }
        None
    }

    pub fn is_executable_file(path: &Path) -> bool {
        let Ok(meta) = fs::metadata(path) else { return false };
        if !meta.is_file() { return false; }
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else { return false };
            // SAFETY: c_path is a valid NUL-terminated path string.
            unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
        }
        #[cfg(not(unix))]
        {
            true
        }
    }

    pub fn strip_verbatim(p: &Path) -> PathBuf {
        let raw = p.to_string_lossy();
        if raw.get(..8).is_some_and(|s| s.eq_ignore_ascii_case(r"\\?\unc\")) {
            PathBuf::from(format!(r"\\{}", &raw[8..]))
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            PathBuf::from(rest)
        } else {
            p.to_path_buf()
        }
    }

    pub fn plain_path(p: &Path) -> PathBuf {
        #[cfg(windows)]
        if let Some(rest) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            let b = rest.as_bytes();
            if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' && rest.len() < 248 {
                let short = PathBuf::from(rest);
                if short.canonicalize().is_ok_and(|same| same == p) { return short; }
            }
        }
        p.to_path_buf()
    }

    pub fn forward(p: &Path) -> String { p.to_string_lossy().replace('\\', "/") }

    pub fn normalize_lexical(p: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for comp in p.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => match out.components().next_back() {
                    Some(Component::Normal(_)) => { out.pop(); }
                    Some(Component::RootDir | Component::Prefix(_)) => {}
                    _ => out.push(comp.as_os_str()),
                },
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    /// Returns `true` if `p` is a UNC/remote network path (`\\server\...`, `//server/...`,
    /// `\\?\UNC\...`, or non-drive verbatim device path). Allows verbatim local drive paths (`\\?\C:\...`).
    pub fn is_unc_path(p: &Path) -> bool {
        let raw = p.to_string_lossy();
        if raw.get(..8).is_some_and(|s| s.eq_ignore_ascii_case(r"\\?\unc\") || s.eq_ignore_ascii_case("//?/unc/")) {
            return true;
        }
        if raw.starts_with(r"\\?\") || raw.starts_with("//?/") {
            let b = raw[4..].as_bytes();
            return !(b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':');
        }
        raw.starts_with(r"\\") || raw.starts_with("//")
    }

    pub fn norm_key(p: &Path) -> String {
        let resolved = fs::canonicalize(p).unwrap_or_else(|_| normalize_lexical(p));
        let fwd = forward(&strip_verbatim(&resolved));
        let trimmed = if fwd.len() > 1 { fwd.trim_end_matches('/') } else { fwd.as_str() };
        if cfg!(any(windows, target_os = "macos")) { trimmed.to_ascii_lowercase() } else { trimmed.to_owned() }
    }

    pub fn path_inside(child: &Path, parent: &Path) -> bool {
        let (p, c) = (norm_key(parent), norm_key(child));
        if p.is_empty() { return false; }
        if p == "/" { return c.starts_with('/'); }
        c == p || c.strip_prefix(&p).is_some_and(|rest| rest.starts_with('/'))
    }

    fn eq_ascii3(a: &[u8], b: &[u8; 3]) -> bool {
        a.len() == 3
            && a[0].to_ascii_uppercase() == b[0]
            && a[1].to_ascii_uppercase() == b[1]
            && a[2].to_ascii_uppercase() == b[2]
    }

    pub fn is_windows_reserved_bytes(bytes: &[u8]) -> bool {
        let mut end = 0;
        while end < bytes.len() && bytes[end] != b'.' {
            end += 1;
        }
        while end > 0 && bytes[end - 1] == b' ' {
            end -= 1;
        }
        let head = &bytes[..end];
        match head.len() {
            3 => {
                eq_ascii3(head, b"CON")
                    || eq_ascii3(head, b"PRN")
                    || eq_ascii3(head, b"AUX")
                    || eq_ascii3(head, b"NUL")
            }
            4 => {
                let d = head[3];
                (b'1'..=b'9').contains(&d)
                    && (eq_ascii3(&head[..3], b"COM") || eq_ascii3(&head[..3], b"LPT"))
            }
            _ => false,
        }
    }

    pub fn is_windows_reserved_name(name: &str) -> bool {
        is_windows_reserved_bytes(name.as_bytes())
    }

    pub fn is_symlink_or_reparse(p: &Path) -> bool {
        let Ok(meta) = fs::symlink_metadata(p) else { return false };
        let is_link = meta.file_type().is_symlink();
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            is_link || (meta.file_attributes() & 0x0400 != 0)
        }
        #[cfg(not(windows))]
        { is_link }
    }

    pub fn ensure_private_dir(dir: &Path) -> Result<()> {
        anyhow::ensure!(!is_symlink_or_reparse(dir), "Refusing to use symlinked private directory {}", dir.display());
        if dir.is_dir() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                let meta = fs::symlink_metadata(dir).with_context(|| format!("inspecting {}", dir.display()))?;
                // SAFETY: geteuid has no preconditions.
                let me = unsafe { libc::geteuid() };
                anyhow::ensure!(meta.uid() == me, "Refusing to use private directory {} owned by another user", dir.display());
                if meta.permissions().mode() & 0o077 != 0 {
                    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                        .with_context(|| format!("restricting permissions on {}", dir.display()))?;
                }
            }
            return Ok(());
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir).with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let meta = fs::symlink_metadata(dir).with_context(|| format!("inspecting {}", dir.display()))?;
            // SAFETY: geteuid has no preconditions.
            let me = unsafe { libc::geteuid() };
            anyhow::ensure!(meta.uid() == me, "Refusing to use private directory {} owned by another user", dir.display());
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }
}

/// Atomic file writes, bounded reads, regular-file checks, and exact-boundary tail readers.
pub mod fsx {
    use anyhow::{ensure, Context, Result};
    use serde::{de::DeserializeOwned, Serialize};
    use std::fs::{self, File, OpenOptions};
    use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn atomic_write_impl(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
        let parent = path.parent().context("atomic_write path has no parent directory")?;
        if !parent.as_os_str().is_empty() {
            if private {
                super::path::ensure_private_dir(parent)?;
            } else {
                fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            }
        }
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
        let write_res = (|| -> Result<()> {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            if private {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err).with_context(|| format!("writing temp file {}", tmp.display()));
        }
        let mut last_err = None;
        for attempt in 0..5u32 {
            match fs::rename(&tmp, path) {
                Ok(()) => { last_err = None; break; }
                Err(err) if cfg!(windows) && attempt < 4 && (err.kind() == ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32))) => {
                    last_err = Some(err);
                    std::thread::sleep(std::time::Duration::from_millis(20 * u64::from(attempt + 1)));
                }
                Err(err) => { last_err = Some(err); break; }
            }
        }
        if let Some(err) = last_err {
            let _ = fs::remove_file(&tmp);
            return Err(err).with_context(|| format!("replacing {}", path.display()));
        }
        Ok(())
    }

    pub fn open_private_options() -> OpenOptions {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut opts = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        opts
    }

    pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> { atomic_write_impl(path, bytes, false) }

    pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<()> { atomic_write_impl(path, bytes, true) }

    pub fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(crate::util::text::strip_bom(&raw)).with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn write_json_atomic<T: Serialize>(path: &Path, val: &T, pretty: bool) -> Result<()> {
        let mut bytes = if pretty { serde_json::to_vec_pretty(val)? } else { serde_json::to_vec(val)? };
        bytes.push(b'\n');
        atomic_write(path, &bytes)
    }

    pub fn write_json_atomic_private<T: Serialize>(path: &Path, val: &T, pretty: bool) -> Result<()> {
        let mut bytes = if pretty { serde_json::to_vec_pretty(val)? } else { serde_json::to_vec(val)? };
        bytes.push(b'\n');
        atomic_write_private(path, &bytes)
    }

    pub fn read_capped(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        File::open(path).with_context(|| format!("opening {}", path.display()))?
            .take(max_bytes as u64).read_to_end(&mut buf)?;
        Ok(buf)
    }

    pub fn read_regular_utf8_capped(path: &Path, max_bytes: usize, label: &str) -> Result<String> {
        let meta = fs::symlink_metadata(path).with_context(|| format!("reading {label} {}", path.display()))?;
        ensure!(!super::path::is_symlink_or_reparse(path) && meta.is_file(), "{label} {} must be a regular file (not a symlink)", path.display());
        ensure!(meta.len() <= max_bytes as u64, "{label} {} exceeds {max_bytes}-byte limit", path.display());
        let buf = read_capped(path, max_bytes.saturating_add(1)).with_context(|| format!("reading {label} {}", path.display()))?;
        ensure!(buf.len() <= max_bytes, "{label} {} exceeds {max_bytes}-byte limit", path.display());
        String::from_utf8(buf).with_context(|| format!("{label} {} is not valid UTF-8", path.display()))
    }

    pub fn remove_if_exists(path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }

    /// Reads up to `max_bytes` from EOF and returns `(bytes, starts_on_line_boundary)` by checking
    /// the byte at `start - 1` so lines starting right after `\n` are never falsely dropped.
    pub fn read_tail_bytes(path: &Path, max_bytes: usize) -> Result<(Vec<u8>, bool)> {
        let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let len = file.metadata()?.len();
        if max_bytes == 0 || len == 0 { return Ok((Vec::new(), len == 0)); }
        let start = len.saturating_sub(max_bytes as u64);
        let (seek_to, check_prev) = if start > 0 { (start - 1, true) } else { (0, false) };
        file.seek(SeekFrom::Start(seek_to))?;
        let want = (len - seek_to).min((max_bytes as u64).saturating_add(1));
        let mut buf = Vec::with_capacity(want as usize);
        file.take(want).read_to_end(&mut buf)?;
        if check_prev {
            let Some(&prev) = buf.first() else { return Ok((Vec::new(), true)) };
            let n = buf.len();
            buf.copy_within(1..n, 0);
            buf.pop();
            Ok((buf, prev == b'\n'))
        } else {
            Ok((buf, true))
        }
    }

    pub fn read_tail_lines(path: &Path, max_bytes: usize) -> Result<Vec<String>> {
        let (bytes, on_boundary) = read_tail_bytes(path, max_bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        let mut lines = text.lines();
        if !on_boundary { let _ = lines.next(); }
        Ok(lines.map(str::to_owned).collect())
    }
}

/// FNV-1a, SHA-256 (via `sha2`), lowercase hex encoding, and CSPRNG hex.
pub mod hash {
    use anyhow::{anyhow, Result};
    use sha2::{Digest, Sha256};

    pub fn fnv1a_64(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
    }
    pub fn fnv1a_hex(bytes: &[u8]) -> String { format!("{:016x}", fnv1a_64(bytes)) }

    pub fn encode_lower_hex(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }

    pub fn random_hex(n_bytes: usize) -> Result<String> {
        let mut buf = vec![0u8; n_bytes];
        getrandom::fill(&mut buf).map_err(|e| anyhow!("No random numbers available: {e}"))?;
        Ok(encode_lower_hex(&buf))
    }

    pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
        let digest = Sha256::digest(data);
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        out
    }

    pub fn sha256_hex(data: &[u8]) -> String { encode_lower_hex(&sha256_bytes(data)) }
}

/// Unified credential and secret redaction for free-form text.
pub mod redact {
    const MASK: &[u8] = b"[redacted]";

    /// Best-effort volatile zeroization of a sensitive byte slice without external crates.
    pub fn zeroize_bytes(buf: &mut [u8]) {
        for b in buf.iter_mut() {
            // SAFETY: `b` is a valid, aligned, mutable pointer to a `u8` inside `buf`.
            unsafe { std::ptr::write_volatile(b, 0); }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    /// Best-effort volatile zeroization of a sensitive `String` buffer.
    pub fn zeroize_string(s: &mut String) {
        // SAFETY: writing all-zero bytes to a `String`'s buffer produces valid UTF-8,
        // and we immediately clear the string afterwards.
        unsafe { zeroize_bytes(s.as_bytes_mut()); }
        s.clear();
    }

    fn run(s: &[u8], pred: impl Fn(u8) -> bool) -> usize { s.iter().take_while(|&&b| pred(b)).count() }
    fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> { hay.windows(needle.len()).position(|w| w == needle) }

    fn pem_block_len(s: &[u8]) -> Option<usize> {
        if !s.starts_with(b"-----BEGIN ") { return None; }
        let eol = s.iter().position(|&b| b == b'\n' || b == b'\r').unwrap_or(s.len());
        find_sub(&s[..eol], b"PRIVATE KEY-----")?;
        if let Some(end_rel) = find_sub(&s[eol..], b"-----END ") {
            let tail = &s[eol + end_rel..];
            if let Some(close) = find_sub(tail, b"PRIVATE KEY-----") {
                return Some(eol + end_rel + close + b"PRIVATE KEY-----".len());
            }
        }
        Some(s.len())
    }

    fn prefixed_secret_len(s: &[u8]) -> Option<usize> {
        // Charset tag: 0 = alnum/_/-, 1 = alnum, 2 = alnum/_, 3 = alnum/-, 4 = upper/digit
        const RULES: &[(&str, usize, u8)] = &[
            ("sk-", 16, 0), ("xai-", 20, 0), ("AIza", 35, 0), ("glpat-", 16, 0),
            ("ghp_", 20, 1), ("gho_", 20, 1), ("ghu_", 20, 1), ("ghs_", 20, 1), ("ghr_", 20, 1), ("gsk_", 20, 1),
            ("github_pat_", 20, 2),
            ("xoxa-", 10, 3), ("xoxb-", 10, 3), ("xoxp-", 10, 3), ("xoxr-", 10, 3), ("xoxs-", 10, 3),
            ("AKIA", 16, 4),
        ];
        for &(p, min, kind) in RULES {
            if let Some(rest) = s.strip_prefix(p.as_bytes()) {
                let n = run(rest, |b| match kind {
                    0 => b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
                    1 => b.is_ascii_alphanumeric(),
                    2 => b.is_ascii_alphanumeric() || b == b'_',
                    3 => b.is_ascii_alphanumeric() || b == b'-',
                    _ => b.is_ascii_uppercase() || b.is_ascii_digit(),
                });
                if n >= min { return Some(p.len() + n); }
            }
        }
        if s.starts_with(b"eyJ") {
            let tok = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            let a = run(s, tok);
            if a >= 11 && s.get(a) == Some(&b'.') {
                let b = run(&s[a + 1..], tok);
                if b >= 8 && s.get(a + 1 + b) == Some(&b'.') {
                    let c = run(&s[a + 2 + b..], tok);
                    if c >= 8 { return Some(a + b + c + 2); }
                }
            }
        }
        None
    }

    /// Matches `Bearer <val>` or `Basic <val>`; returns `(prefix_len, total_len, already_masked)`.
    fn auth_scheme_match(s: &[u8]) -> Option<(usize, usize, bool)> {
        for scheme in ["bearer", "basic"] {
            let n = scheme.len();
            if s.len() > n && s[..n].eq_ignore_ascii_case(scheme.as_bytes()) {
                let gap = run(&s[n..], |b| b == b' ' || b == b'\t');
                if gap == 0 { continue; }
                let vs = n + gap;
                if s[vs..].starts_with(MASK) { return Some((vs, vs + MASK.len(), true)); }
                let vl = run(&s[vs..], |b| b.is_ascii_alphanumeric() || b"._~+/-=".contains(&b));
                if vl >= 4 { return Some((vs, vs + vl, false)); }
            }
        }
        None
    }

    fn ends_with_ci(s: &[u8], suffix: &[u8]) -> bool {
        s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    }

    fn is_secret_var_name(name: &[u8]) -> bool {
        if name.is_empty() { return false; }
        let is_upper_secret = name[0].is_ascii_uppercase()
            && name.iter().all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && [b"KEY".as_slice(), b"TOKEN", b"SECRET", b"PASSWORD"].iter().any(|suf| name.ends_with(suf));
        if is_upper_secret { return true; }
        if name.len() < 3 || !name[0].is_ascii_alphabetic() { return false; }
        const EXACT: &[&[u8]] = &[
            b"token", b"secret", b"password", b"passwd", b"pwd", b"apikey", b"api_key",
            b"api-key", b"access_key", b"access_token", b"auth_token", b"refresh_token",
            b"client_secret", b"private_key",
        ];
        const SUFFIXES: &[&[u8]] = &[
            b"_key", b"_token", b"_secret", b"_password",
            b"-key", b"-token", b"-secret", b"-password",
        ];
        EXACT.iter().any(|k| name.eq_ignore_ascii_case(k))
            || SUFFIXES.iter().any(|suf| ends_with_ci(name, suf))
    }

    pub fn redact_text(input: &str) -> String {
        let s = input.as_bytes();
        let (mut out, mut at) = (Vec::with_capacity(s.len()), 0);
        while at < s.len() {
            let b = s[at];
            if b == b'-' {
                if let Some(len) = pem_block_len(&s[at..]) {
                    out.extend_from_slice(MASK);
                    at += len;
                    continue;
                }
            }
            if at == 0 || !(s[at - 1].is_ascii_alphanumeric() || s[at - 1] == b'_') {
                if matches!(b, b's' | b'x' | b'A' | b'g' | b'e') {
                    if let Some(len) = prefixed_secret_len(&s[at..]) {
                        out.extend_from_slice(MASK);
                        at += len;
                        continue;
                    }
                }
                if matches!(b, b'a' | b'A') && s.len() > at + 14 && s[at..at + 14].eq_ignore_ascii_case(b"authorization:") {
                    let vs = at + 14 + run(&s[at + 14..], |c| c == b' ' || c == b'\t');
                    if let Some((pe, te, already)) = auth_scheme_match(&s[vs..]) {
                        out.extend_from_slice(&s[at..vs + if already { te } else { pe }]);
                        if !already { out.extend_from_slice(MASK); }
                        at = vs + te;
                        continue;
                    }
                    if s[vs..].starts_with(MASK) {
                        out.extend_from_slice(&s[at..vs + MASK.len()]);
                        at = vs + MASK.len();
                        continue;
                    }
                    let mut vl = run(&s[vs..], |c| !b"\r\n\"',;".contains(&c));
                    while vl > 0 && matches!(s[vs + vl - 1], b' ' | b'\t') { vl -= 1; }
                    if vl > 0 {
                        out.extend_from_slice(&s[at..vs]);
                        out.extend_from_slice(MASK);
                        at = vs + vl;
                        continue;
                    }
                }
                if matches!(b, b'b' | b'B') {
                    if let Some((pe, te, already)) = auth_scheme_match(&s[at..]) {
                        out.extend_from_slice(&s[at..at + if already { te } else { pe }]);
                        if !already { out.extend_from_slice(MASK); }
                        at += te;
                        continue;
                    }
                }
                if b.is_ascii_alphabetic() {
                    let nl = run(&s[at..], |c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-');
                    let after_name = at + nl;
                    // Check separator (`=` or JSON `":`) before matching the key name to avoid unnecessary work.
                    let (quoted_json, sep_start) = if at > 0 && s[at - 1] == b'"' && s.get(after_name) == Some(&b'"') {
                        (true, after_name + 1 + run(&s[after_name + 1..], |c| c == b' ' || c == b'\t'))
                    } else {
                        (false, after_name + run(&s[after_name..], |c| c == b' ' || c == b'\t'))
                    };
                    let sep = s.get(sep_start).copied();
                    if (sep == Some(b'=') || (quoted_json && sep == Some(b':'))) && is_secret_var_name(&s[at..after_name]) {
                        let next = sep_start + 1 + run(&s[sep_start + 1..], |c| c == b' ' || c == b'\t');
                        if !s[next..].starts_with(MASK) {
                            let vl = match s.get(next) {
                                Some(q @ (b'"' | b'\'')) => s[next + 1..].iter()
                                    .position(|c| c == q || *c == b'\n' || *c == b'\r')
                                    .filter(|&e| s[next + 1 + e] == *q).map(|e| e + 2),
                                _ => Some(run(&s[next..], |c| !c.is_ascii_whitespace() && !b"\"'&;#,)".contains(&c))),
                            };
                            if let Some(len) = vl.filter(|&n| n > 0) {
                                out.extend_from_slice(&s[at..next]);
                                if quoted_json && matches!(s.get(next), Some(b'"')) {
                                    out.push(b'"');
                                    out.extend_from_slice(MASK);
                                    out.push(b'"');
                                } else {
                                    out.extend_from_slice(MASK);
                                }
                                at = next + len;
                                continue;
                            }
                        }
                    }
                }
            }
            if b == b'/' && s.get(at + 1) == Some(&b'/') {
                let u = run(&s[at + 2..], |c| !c.is_ascii_whitespace() && !b"/:@".contains(&c));
                if u > 0 && s.get(at + 2 + u) == Some(&b':') {
                    let p = run(&s[at + 3 + u..], |c| !c.is_ascii_whitespace() && !b"/@".contains(&c));
                    if p > 0 && s.get(at + 3 + u + p) == Some(&b'@') {
                        out.extend_from_slice(b"//");
                        out.extend_from_slice(MASK);
                        at += 3 + u + p;
                        continue;
                    }
                } else if u > 0 && at > 0 && s[at - 1] == b':' && s.get(at + 2 + u) == Some(&b'@') {
                    out.extend_from_slice(b"//");
                    out.extend_from_slice(MASK);
                    at += 2 + u;
                    continue;
                }
            }
            out.push(b);
            at += 1;
        }
        String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
    }
}

/// Windowless subprocess execution, scrubbed git helpers, and leak-free bounded timeouts.
pub mod proc {
    use super::path::plain_path;
    use anyhow::{ensure, Context, Result};
    use std::io::{Read, Write};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RunResult {
        pub exit_code: Option<i32>,
        pub stdout: Vec<u8>,
        pub stderr: Vec<u8>,
        pub stdout_truncated: bool,
        pub stderr_truncated: bool,
        pub timed_out: bool,
    }

    impl RunResult {
        pub fn success(&self) -> bool { !self.timed_out && self.exit_code == Some(0) }
        pub fn stdout_text(&self) -> String { String::from_utf8_lossy(&self.stdout).into_owned() }
        pub fn stderr_text(&self) -> String { String::from_utf8_lossy(&self.stderr).into_owned() }
    }

    pub fn windowless(cmd: &mut Command) -> &mut Command {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd
    }

    fn resolved_git() -> std::path::PathBuf {
        #[cfg(not(test))]
        {
            static GIT_BIN: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
            GIT_BIN
                .get_or_init(|| crate::program::find(std::ffi::OsStr::new("git")).unwrap_or_else(|_| std::path::PathBuf::from("git")))
                .clone()
        }
        #[cfg(test)]
        {
            crate::program::find(std::ffi::OsStr::new("git")).unwrap_or_else(|_| std::path::PathBuf::from("git"))
        }
    }

    pub fn git_cmd(cwd: &Path) -> Command {
        let mut cmd = Command::new(resolved_git());
        windowless(&mut cmd).current_dir(plain_path(cwd));
        for k in [
            "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_EXEC_PATH",
            "GIT_TEMPLATE_DIR", "GIT_EXTERNAL_DIFF", "GIT_SSH_COMMAND",
        ] {
            cmd.env_remove(k);
        }
        cmd
    }

    pub fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String> {
        let out = git_cmd(cwd).args(args).output().with_context(|| format!("running git {args:?} in {}", cwd.display()))?;
        ensure!(out.status.success(), "git {args:?} failed in {}: {}", cwd.display(), String::from_utf8_lossy(&out.stderr).trim());
        Ok(String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_owned())
    }

    pub fn git_opt(cwd: &Path, args: &[&str]) -> Option<String> {
        git_stdout(cwd, args).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }

    pub fn git_ok(cwd: &Path, args: &[&str]) -> bool {
        git_cmd(cwd).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    fn drain_capped(mut reader: impl Read, max_out: usize) -> (Vec<u8>, bool) {
        let mut buf = Vec::new();
        let _ = (&mut reader).take((max_out as u64).saturating_add(1)).read_to_end(&mut buf);
        let truncated = buf.len() > max_out;
        if truncated {
            buf.truncate(max_out);
            let mut sink = [0u8; 4096];
            while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
        }
        (buf, truncated)
    }

    /// Runs `cmd` windowless with optional `stdin`, bounded stdout/stderr, and a hard `timeout`.
    /// Places Unix children in their own process group so timeouts kill grandchildren, zeroizes
    /// the stdin copy on drop, and bounds pipe-drain wait so inherited grandchild pipes never hang.
    pub fn run_with_timeout(cmd: &mut Command, stdin: Option<&[u8]>, timeout: Duration, max_out: usize) -> Result<RunResult> {
        windowless(cmd)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setpgid(0, 0) is async-signal-safe and places the child in its own process group.
            unsafe {
                cmd.pre_exec(|| {
                    libc::setpgid(0, 0);
                    Ok(())
                });
            }
        }
        let mut child = cmd.spawn().context("spawning child process")?;
        let writer_rx = match (child.stdin.take(), stdin) {
            (Some(mut pipe), Some(data)) => {
                let mut owned = data.to_vec();
                let (tx, rx) = std::sync::mpsc::channel::<()>();
                thread::spawn(move || {
                    let _ = pipe.write_all(&owned);
                    let _ = pipe.flush();
                    super::redact::zeroize_bytes(&mut owned);
                    drop(pipe);
                    let _ = tx.send(());
                });
                Some(rx)
            }
            _ => None,
        };
        let out_rx = child.stdout.take().map(|r| {
            let (tx, rx) = std::sync::mpsc::channel();
            thread::spawn(move || { let _ = tx.send(drain_capped(r, max_out)); });
            rx
        });
        let err_rx = child.stderr.take().map(|r| {
            let (tx, rx) = std::sync::mpsc::channel();
            thread::spawn(move || { let _ = tx.send(drain_capped(r, max_out)); });
            rx
        });
        let deadline = Instant::now() + timeout;
        let wait_res: Result<(Option<i32>, bool)> = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok((st.code(), false)),
                Ok(None) if Instant::now() >= deadline => {
                    crate::program::end_tree(&mut child, true);
                    let _ = child.wait();
                    break Ok((None, true));
                }
                Ok(None) => thread::sleep(Duration::from_millis(15)),
                Err(err) => {
                    crate::program::end_tree(&mut child, true);
                    let _ = child.wait();
                    break Err(err.into());
                }
            }
        };
        let timed_out_now = matches!(&wait_res, Ok((_, true)) | Err(_));
        let drain_grace = if timed_out_now { Duration::from_millis(250) } else { Duration::from_secs(2) };
        if let Some(rx) = writer_rx { let _ = rx.recv_timeout(drain_grace); }
        let (stdout, stdout_truncated) = out_rx.and_then(|rx| rx.recv_timeout(drain_grace).ok()).unwrap_or_else(|| (Vec::new(), timed_out_now));
        let (stderr, stderr_truncated) = err_rx.and_then(|rx| rx.recv_timeout(drain_grace).ok()).unwrap_or_else(|| (Vec::new(), timed_out_now));
        let (exit_code, timed_out) = wait_res?;
        Ok(RunResult { exit_code, stdout, stderr, stdout_truncated, stderr_truncated, timed_out })
    }
}

/// SQLite WAL connection setup and schema inspection helpers.
pub mod sql {
    use anyhow::{Context, Result};
    use rusqlite::Connection;
    use std::path::Path;
    use std::time::Duration;

    pub fn open_wal_db(path: &Path, busy_ms: u64) -> Result<Connection> {
        anyhow::ensure!(!super::path::is_symlink_or_reparse(path), "Refusing to open symlinked SQLite database {}", path.display());
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let conn = Connection::open_with_flags(path, flags)
            .with_context(|| format!("opening SQLite database {}", path.display()))?;
        conn.busy_timeout(Duration::from_millis(busy_ms))?;
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=ON;",
        )?;
        Ok(conn)
    }

    pub fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
        conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [name], |r| r.get(0))
    }

    struct TxGuard<'a>(&'a Connection, bool, bool);
    impl Drop for TxGuard<'_> {
        fn drop(&mut self) {
            if !self.2 {
                let _ = self.0.execute_batch(if self.1 {
                    "ROLLBACK TO SAVEPOINT ento_tx; RELEASE SAVEPOINT ento_tx"
                } else {
                    "ROLLBACK"
                });
            }
        }
    }

    /// Runs `f` inside a `BEGIN IMMEDIATE` transaction (or a nested `SAVEPOINT` if already in one).
    pub fn with_immediate_tx<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let nested = !conn.is_autocommit();
        conn.execute_batch(if nested { "SAVEPOINT ento_tx" } else { "BEGIN IMMEDIATE" })?;
        let mut guard = TxGuard(conn, nested, false);
        let out = f(conn)?;
        conn.execute_batch(if nested { "RELEASE SAVEPOINT ento_tx" } else { "COMMIT" })?;
        guard.2 = true;
        Ok(out)
    }
}

/// Lightweight CLI argument parsing and JSON/text output emitter.
pub mod cli {
    use anyhow::{bail, Context, Result};
    use serde::Serialize;
    use std::collections::{BTreeMap, BTreeSet};
    use std::str::FromStr;

    #[derive(Debug, Clone, Default)]
    pub struct CliArgs {
        pub flags: BTreeSet<String>,
        pub values: BTreeMap<String, Vec<String>>,
        pub positional: Vec<String>,
    }

    impl CliArgs {
        pub fn parse(args: &[String], value_flags: &[&str]) -> Result<Self> {
            let (mut out, mut i) = (Self::default(), 0);
            while i < args.len() {
                let raw = &args[i];
                if raw == "--" {
                    out.positional.extend(args[i + 1..].iter().cloned());
                    break;
                }
                if let Some((flag, val)) = raw.split_once('=').filter(|(f, _)| f.len() > 1 && f.starts_with('-')) {
                    out.flags.insert(flag.to_owned());
                    out.values.entry(flag.to_owned()).or_default().push(val.to_owned());
                } else if raw.starts_with('-') && raw.len() > 1 {
                    out.flags.insert(raw.clone());
                    if value_flags.contains(&raw.as_str()) {
                        let val = args.get(i + 1).with_context(|| format!("{raw} requires a value"))?;
                        out.values.entry(raw.clone()).or_default().push(val.clone());
                        i += 1;
                    }
                } else {
                    out.positional.push(raw.clone());
                }
                i += 1;
            }
            Ok(out)
        }

        pub fn has(&self, flag: &str) -> bool { self.flags.contains(flag) }
        pub fn has_any(&self, flags: &[&str]) -> bool { flags.iter().any(|f| self.flags.contains(*f)) }
        pub fn opt(&self, flag: &str) -> Option<&str> { self.values.get(flag).and_then(|v| v.last()).map(String::as_str) }
        pub fn all(&self, flag: &str) -> &[String] { self.values.get(flag).map_or(&[], Vec::as_slice) }

        pub fn opt_parse<T: FromStr>(&self, flag: &str) -> Result<Option<T>> where T::Err: std::error::Error + Send + Sync + 'static {
            self.opt(flag).map(|s| s.trim().parse::<T>().with_context(|| format!("{flag} expects a whole number, not {s:?}"))).transpose()
        }
        pub fn opt_u32(&self, flag: &str) -> Result<Option<u32>> { self.opt_parse(flag) }
        pub fn opt_u64(&self, flag: &str) -> Result<Option<u64>> { self.opt_parse(flag) }
        pub fn opt_usize(&self, flag: &str) -> Result<Option<usize>> { self.opt_parse(flag) }
        pub fn opt_enum<'a>(&self, flag: &str, allowed: &[&'a str]) -> Result<Option<&'a str>> {
            let Some(raw) = self.opt(flag) else { return Ok(None) };
            allowed.iter().find(|a| a.eq_ignore_ascii_case(raw.trim())).copied().map(Some).with_context(|| format!("{flag} must be one of {}, not {raw:?}", allowed.join(", ")))
        }
        pub fn reject_unknown(&self, allowed: &[&str]) -> Result<()> {
            if let Some(f) = self.flags.iter().find(|f| !allowed.contains(&f.as_str())) { bail!("Unknown option {f}"); }
            Ok(())
        }
    }

    pub fn emit<T: Serialize>(as_json: bool, val: &T, text: impl FnOnce() -> String) -> Result<()> {
        if as_json { println!("{}", serde_json::to_string_pretty(val)?); }
        else { let s = text(); if !s.is_empty() { println!("{s}"); } }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::redact::redact_text;

    #[test]
    fn redact_text_masks_secrets_and_preserves_plain_text() {
        let fake_sk = format!("key sk-{}{}", "1234567890", "abcdef1234");
        let fake_gh = format!("tok ghp_{}{}", "1234567890", "abcdefghij");
        let fake_aws = format!("aws AKIA{}", "IOSFODNN7EXAMPLE");
        let fake_pem = format!("-----BEGIN {}-----\nMIIE\n-----END {}-----", "RSA PRIVATE KEY", "RSA PRIVATE KEY");
        let cases = [
            ("plain line token_count=5 foo=bar", "plain line token_count=5 foo=bar"),
            ("MY_PASSWORD_THING=keep api_key_id=42", "MY_PASSWORD_THING=keep api_key_id=42"),
            ("OPENAI_API_KEY=abc123def", "OPENAI_API_KEY=[redacted]"),
            ("Password=\"hunter2\"", "Password=[redacted]"),
            ("api-key=secretvalue", "api-key=[redacted]"),
            ("{\"client_secret\": \"topsecret\"}", "{\"client_secret\": \"[redacted]\"}"),
            ("{\"client_secret\": \"[redacted]\"}", "{\"client_secret\": \"[redacted]\"}"),
            ("Authorization: Bearer eyJhbGciOiJ.abcdefghi.jklmnopq", "Authorization: Bearer [redacted]"),
            ("Authorization: Basic dXNlcjpwYXNz", "Authorization: Basic [redacted]"),
            ("Authorization: [redacted]", "Authorization: [redacted]"),
            ("Authorization: rawtokenvalue, next", "Authorization: [redacted], next"),
            ("bearer abcd1234", "bearer [redacted]"),
            (fake_sk.as_str(), "key [redacted]"),
            (fake_gh.as_str(), "tok [redacted]"),
            (fake_aws.as_str(), "aws [redacted]"),
            ("https://alice:s3cr3t@example.com/repo", "https://[redacted]@example.com/repo"),
            ("https://onlytok@example.com/repo", "https://[redacted]@example.com/repo"),
            (fake_pem.as_str(), "[redacted]"),
        ];
        for (input, expected) in cases {
            assert_eq!(redact_text(input), expected, "input: {input}");
        }
    }
}
