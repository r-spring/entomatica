//! Windows <-> WSL path translation, WSL Codex invocation helpers, and Linux memory limits.
//!
//! Covers:
//! - F61 (Windows <-> WSL path translation `/mnt/c/...` <-> `C:\...`, `\\wsl.localhost\<distro>\...`,
//!   WSL Codex command builder, `WSLENV` merging, and cross-runtime resume guard)
//! - F186 (WSL Codex `[attached image/file: ...]` path translation inside prompt text)
//! - F138 (Linux memory limit parsing `6G` / `512M` / `auto` and `#[cfg(target_os = "linux")]`
//!   `setrlimit(RLIMIT_AS)` MB cap wrapper, clean no-op on non-Linux platforms)
//!
//! Attribution: path rules, systemd scope script, attachment line translation, and memory-spec
//! formula are adapted from `r-spring/entomatical` (`r-spring/entomatical`, branch
//! `development/entomatica` at revision `1a7e7f0`, licensed under GNU GPL version 3 per
//! `LICENSE`):
//! - `src/wsl.ts` (`toWsl`, `fromWsl`, `WSL_CODEX_SCRIPT`, `wslCommand`, `wslEnv`)
//! - `src/attachments.ts` (`translateAttachmentText`, `ATTACHED_LINE`)
//! - `src/codex.ts` (`checkResumable`)
//! - `src/memory.ts` (`memoryLimit`)
//!
//! Summary of changes: clean standalone Rust implementation; applies `CREATE_NO_WINDOW`
//! (`0x0800_0000`) on Windows when constructing `Command` instances for `wsl.exe`, and adds a
//! safe `setrlimit(RLIMIT_AS)` wrapper gated under `#[cfg(target_os = "linux")]` with an explicit
//! no-op outcome elsewhere.

use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const WSL_PREFIX: &str = "wsl:";
const CODEX_SLICE: &str = "entomatica-codex.slice";
const CODEX_SCOPE_ARGS: &str = "--user --scope --quiet --collect --slice=entomatica-codex.slice -p MemoryMax=33% -p MemorySwapMax=2G -p OOMPolicy=continue";

/// Login-shell script starting Codex inside a memory-capped systemd user scope when available.
pub fn wsl_codex_script() -> String {
    format!(
        "if [ -S \"${{XDG_RUNTIME_DIR:-/nonexistent}}/systemd/private\" ] && command -v systemd-run >/dev/null 2>&1 \
         && systemd-run {CODEX_SCOPE_ARGS} -- true >/dev/null 2>&1; then \
         systemctl --user set-property --runtime {CODEX_SLICE} MemoryMax=85% >/dev/null 2>&1; \
         exec systemd-run {CODEX_SCOPE_ARGS} -- codex \"$@\"; fi; exec codex \"$@\""
    )
}

/// Map a Windows path into WSL (`C:\a\b` -> `/mnt/c/a/b`, `\\wsl.localhost\<distro>\x` -> `/x`).
pub fn to_wsl(path: &str, distro: Option<&str>) -> Result<String> {
    let distro = distro.filter(|d| !d.trim().is_empty());
    if let Some((unc_distro, rest)) = parse_wsl_unc(path) {
        if let Some(expected) = distro {
            ensure!(
                unc_distro.eq_ignore_ascii_case(expected),
                "Path belongs to WSL distro {unc_distro}, but Codex runs in {expected}."
            );
        }
        let mapped = rest.replace('\\', "/");
        if mapped.is_empty() {
            return Ok("/".to_owned());
        }
        return Ok(mapped);
    }

    if let Some((drive, rest)) = parse_windows_drive(path) {
        let mut out = format!("/mnt/{}", drive.to_ascii_lowercase());
        let tail = rest.replace('\\', "/");
        let tail = tail.trim_start_matches('/');
        if !tail.is_empty() {
            out.push('/');
            out.push_str(tail);
        }
        while out.len() > 1 && out.ends_with('/') {
            out.pop();
        }
        return Ok(out);
    }

    if path.starts_with(r"\\.\") || path.starts_with(r"\\?\") {
        bail!("Windows device or extended path cannot be mapped into WSL: {path}");
    }
    if path.starts_with(r"\\") {
        bail!("Non-WSL UNC path cannot be mapped into WSL: {path}");
    }
    Ok(path.to_owned())
}

/// Map a WSL path back to Windows (`/mnt/c/a` -> `C:\a`, `/home/user` -> `\\wsl.localhost\<distro>\home\user`).
pub fn from_wsl(path: &str, distro: &str) -> String {
    if let Some(after_mnt) = path.strip_prefix("/mnt/") {
        let bytes = after_mnt.as_bytes();
        if !bytes.is_empty() && bytes[0].is_ascii_alphabetic() {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            if bytes.len() == 1 {
                return format!("{drive}:\\");
            }
            if bytes[1] == b'/' {
                let tail = after_mnt[2..].replace('/', "\\");
                return format!("{drive}:\\{tail}");
            }
        }
    }
    if path.starts_with('/') {
        return format!("\\\\wsl.localhost\\{distro}{}", path.replace('/', "\\"));
    }
    path.to_owned()
}

/// Reject resuming a WSL-recorded Codex transcript on native Windows Codex (F61).
pub fn check_wsl_resumable(transcript: Option<&str>, running_in_wsl: bool) -> Result<()> {
    if running_in_wsl {
        return Ok(());
    }
    if let Some((recorded_distro, _)) = transcript.and_then(parse_wsl_unc) {
        bail!(
            "This Codex session was recorded in WSL ({recorded_distro}), but Codex now runs on Windows, which cannot open it."
        );
    }
    Ok(())
}

/// Command specification built for invoking Codex inside a WSL distro (F61).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WslCommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl WslCommandSpec {
    /// Convert this specification into a `std::process::Command` (applying `CREATE_NO_WINDOW` on Windows).
    pub fn to_command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }
}

/// Build the `wsl.exe` invocation for running Codex in `distro`, validating `cwd` against `distro`.
pub fn wsl_codex_command(
    distro: &str,
    codex_args: &[String],
    cwd: Option<&str>,
    wsl_exe: Option<&Path>,
) -> Result<WslCommandSpec> {
    let distro = distro.trim();
    ensure!(
        !distro.is_empty()
            && !distro.starts_with('-')
            && !distro.chars().any(char::is_control),
        "Specify a valid WSL distribution name"
    );
    if let Some(dir) = cwd {
        to_wsl(dir, Some(distro))?;
    }
    let mut args = vec!["-d".to_owned(), distro.to_owned()];
    if let Some(dir) = cwd {
        args.push("--cd".to_owned());
        args.push(dir.to_owned());
    }
    args.extend([
        "--exec".to_owned(),
        "/bin/bash".to_owned(),
        "-lc".to_owned(),
        wsl_codex_script(),
        "codex".to_owned(),
    ]);
    args.extend(codex_args.iter().cloned());

    let program = wsl_exe
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("wsl.exe"));
    Ok(WslCommandSpec { program, args })
}

/// Merge `WSLENV` entries so path variables cross with `/p` and plain variables cross as-is (F61).
pub fn wsl_env(
    existing_wslenv: Option<&str>,
    present_env_keys: &HashSet<String>,
    path_vars: &[&str],
    plain_vars: &[&str],
) -> String {
    let managed: HashSet<&str> = path_vars
        .iter()
        .chain(plain_vars.iter())
        .copied()
        .collect();
    let mut out: Vec<String> = existing_wslenv
        .unwrap_or_default()
        .split(':')
        .filter(|entry| !entry.is_empty())
        .filter(|entry| {
            let name = entry.split('/').next().unwrap_or_default();
            !managed.contains(name)
        })
        .map(str::to_owned)
        .collect();
    for &name in path_vars {
        if present_env_keys.contains(name) {
            out.push(format!("{name}/p"));
        }
    }
    for &name in plain_vars {
        if present_env_keys.contains(name) {
            out.push(name.to_owned());
        }
    }
    out.join(":")
}

/// Translate `[attached image: ...]` and `[attached file: ...]` paths for WSL Codex prompts (F186).
/// Preserves original line endings and leaves untranslatable lines unchanged.
pub fn translate_attachment_text(text: &str, distro: &str) -> String {
    let expected = (!distro.trim().is_empty()).then_some(distro);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let (line, sep, next) = match rest.find('\n') {
            Some(idx) => {
                if idx > 0 && rest.as_bytes()[idx - 1] == b'\r' {
                    (&rest[..idx - 1], "\r\n", &rest[idx + 1..])
                } else {
                    (&rest[..idx], "\n", &rest[idx + 1..])
                }
            }
            None => (rest, "", ""),
        };
        if let Some((prefix, raw_path)) = parse_attached_line(line) {
            if let Ok(mapped) = to_wsl(raw_path, expected) {
                if !mapped.is_empty() {
                    out.push_str(prefix);
                    out.push_str(&mapped);
                    out.push(']');
                } else {
                    out.push_str(line);
                }
            } else {
                out.push_str(line);
            }
        } else {
            out.push_str(line);
        }
        out.push_str(sep);
        rest = next;
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Linux memory limit helper (F138)

/// Outcome of requesting a process virtual-memory (`RLIMIT_AS`) cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryLimitOutcome {
    /// Applied on Linux with the effective byte limit.
    Applied { bytes: u64 },
    /// Clean no-op on Windows, macOS, and other non-Linux platforms.
    UnsupportedPlatform,
}

/// Parse a per-provider memory limit spec (`"6G"`, `"512M"`, or `"auto"`) into MiB (F138).
/// `"auto"` uses `MemAvailable` from `/proc/meminfo` minus 2 GiB with a 4096 MiB floor.
pub fn parse_memory_limit_mb(spec: &str, meminfo_text: Option<&str>) -> Option<u64> {
    let s = spec.trim();
    if s == "auto" {
        let meminfo = meminfo_text?;
        let avail_kb = meminfo.lines().find_map(|line| {
            let rest = line.strip_prefix("MemAvailable:")?.trim();
            let digits = rest.split_whitespace().next()?;
            let unit = rest.split_whitespace().nth(1)?;
            (unit == "kB").then(|| digits.parse::<u64>().ok()).flatten()
        })?;
        let avail_mb = avail_kb / 1024;
        return Some(avail_mb.saturating_sub(2048).max(4096));
    }
    if s.len() < 2 {
        return None;
    }
    let (digits, unit) = s.split_at(s.len() - 1);
    if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let count: u64 = digits.parse().ok()?;
    match unit {
        "M" => Some(count),
        "G" => count.checked_mul(1024),
        _ => None,
    }
}

/// Resolve a provider's configured memory limit from a JSON map (e.g. `{"claude": "6G", "codex": "auto"}`).
pub fn resolve_provider_memory_limit_mb(
    setting: &Value,
    provider: &str,
    meminfo_text: Option<&str>,
) -> Option<u64> {
    let spec = setting.as_object()?.get(provider)?.as_str()?;
    parse_memory_limit_mb(spec, meminfo_text)
}

/// Apply an `RLIMIT_AS` memory cap (in MiB) to the current process on Linux.
/// On non-Linux platforms this is a clean no-op returning `Ok(MemoryLimitOutcome::UnsupportedPlatform)`.
///
/// For `CommandExt::pre_exec` hooks after `fork()`, call [`apply_memory_limit_mb_io`] instead so
/// errors never allocate `anyhow::Error`.
pub fn apply_memory_limit_mb(limit_mb: u64) -> Result<MemoryLimitOutcome> {
    ensure!(limit_mb > 0, "Memory limit must be at least 1 MiB");
    let bytes = limit_mb
        .checked_mul(1024 * 1024)
        .ok_or_else(|| anyhow::anyhow!("Memory limit {limit_mb} MiB overflows 64-bit byte count"))?;
    apply_memory_limit_bytes_io(bytes).map_err(Into::into)
}

/// Non-allocating `std::io::Result` variant of [`apply_memory_limit_mb`] for use inside
/// `CommandExt::pre_exec` after `fork()`. Returns `ErrorKind::InvalidInput` for zero or
/// overflowing limits and raw OS errno on `getrlimit`/`setrlimit` failure.
pub fn apply_memory_limit_mb_io(limit_mb: u64) -> std::io::Result<MemoryLimitOutcome> {
    if limit_mb == 0 {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    let Some(bytes) = limit_mb.checked_mul(1024 * 1024) else {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    };
    apply_memory_limit_bytes_io(bytes)
}

#[cfg(target_os = "linux")]
fn apply_memory_limit_bytes_io(bytes: u64) -> std::io::Result<MemoryLimitOutcome> {
    let mut current = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes into a valid `libc::rlimit` struct for `RLIMIT_AS`.
    if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut current) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let requested = libc::rlim_t::try_from(bytes).unwrap_or(libc::RLIM_INFINITY);
    let effective = if current.rlim_max != libc::RLIM_INFINITY && requested > current.rlim_max {
        current.rlim_max
    } else {
        requested
    };
    let updated = libc::rlimit {
        rlim_cur: effective,
        rlim_max: current.rlim_max,
    };
    // SAFETY: `updated.rlim_cur <= updated.rlim_max`; valid `setrlimit` call.
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &updated) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(MemoryLimitOutcome::Applied {
        bytes: effective as u64,
    })
}

#[cfg(not(target_os = "linux"))]
fn apply_memory_limit_bytes_io(_bytes: u64) -> std::io::Result<MemoryLimitOutcome> {
    Ok(MemoryLimitOutcome::UnsupportedPlatform)
}

/// Read `/proc/meminfo` on Linux; returns `None` on non-Linux platforms.
pub fn read_linux_meminfo() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo").ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Internal parsers

fn parse_wsl_unc(path: &str) -> Option<(&str, &str)> {
    let rest = if let Some(s) = strip_prefix_ascii_ci(path, r"\\?\UNC\") {
        s
    } else if let Some(s) = path.strip_prefix(r"\\") {
        s
    } else {
        return None;
    };
    let after_host = strip_prefix_ascii_ci(rest, r"wsl.localhost\")
        .or_else(|| strip_prefix_ascii_ci(rest, r"wsl$\"))?;
    let (distro, tail) = match after_host.find('\\') {
        Some(idx) => (&after_host[..idx], &after_host[idx..]),
        None => (after_host, ""),
    };
    (!distro.is_empty()).then_some((distro, tail))
}

fn parse_windows_drive(path: &str) -> Option<(char, &str)> {
    let s = path.strip_prefix(r"\\?\").unwrap_or(path);
    let b = s.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let after = &s[2..];
        if after.is_empty() || after.starts_with('\\') || after.starts_with('/') {
            return Some((b[0] as char, after));
        }
    }
    None
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() || !s.is_char_boundary(prefix.len()) {
        return None;
    }
    s[..prefix.len()]
        .eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn parse_attached_line(line: &str) -> Option<(&str, &str)> {
    for prefix in ["[attached image: ", "[attached file: "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            if let Some(path) = rest.strip_suffix(']') {
                if !path.is_empty() {
                    return Some((prefix, path));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_script_uses_entomatica_slice() {
        let script = wsl_codex_script();
        assert!(script.contains("--slice=entomatica-codex.slice"));
        assert!(script.contains("set-property --runtime entomatica-codex.slice"));
        assert!(!script.contains("entomatical-codex.slice"));
    }

    #[test]
    fn empty_distro_disables_unc_filter_in_to_wsl_and_attachments() {
        assert_eq!(
            to_wsl(r"\\wsl.localhost\Ubuntu\home\dev\app", Some("")).unwrap(),
            "/home/dev/app"
        );
        assert_eq!(
            to_wsl(r"\\wsl.localhost\Debian\tmp\a.png", Some("   ")).unwrap(),
            "/tmp/a.png"
        );
        assert!(to_wsl(r"\\wsl.localhost\Debian\tmp\a.png", Some("Ubuntu")).is_err());

        let prompt = "[attached image: \\\\wsl.localhost\\Ubuntu\\tmp\\shot.png]\n[attached file: \\\\wsl.localhost\\Debian\\home\\dev\\notes.md]";
        assert_eq!(
            translate_attachment_text(prompt, ""),
            "[attached image: /tmp/shot.png]\n[attached file: /home/dev/notes.md]"
        );
        assert_eq!(
            translate_attachment_text(prompt, "Ubuntu"),
            "[attached image: /tmp/shot.png]\n[attached file: \\\\wsl.localhost\\Debian\\home\\dev\\notes.md]"
        );
    }

    #[test]
    fn wsl_codex_command_rejects_leading_dash_distro() {
        assert!(wsl_codex_command("--exec", &[], None, None).is_err());
        assert!(wsl_codex_command("-d", &[], None, None).is_err());
        assert!(wsl_codex_command("Ubuntu", &[], None, None).is_ok());
    }

    #[test]
    fn apply_memory_limit_mb_io_validates_without_anyhow() {
        let err = apply_memory_limit_mb_io(0).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        let overflow = apply_memory_limit_mb_io(u64::MAX).unwrap_err();
        assert_eq!(overflow.kind(), std::io::ErrorKind::InvalidInput);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(
            apply_memory_limit_mb_io(512).unwrap(),
            MemoryLimitOutcome::UnsupportedPlatform
        );
    }
}
