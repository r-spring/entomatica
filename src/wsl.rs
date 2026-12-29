//! Windows <-> WSL path translation (F61), attachment translation (F186), and Linux `RLIMIT_AS`
//! memory limits (F138).
//!
//! Attribution: adapted from `r-spring/entomatical` (`development/entomatica` at `1a7e7f0`, GNU
//! GPL version 3 per `LICENSE`): `src/wsl.ts`, `src/attachments.ts`, `src/codex.ts`,
//! `src/memory.ts`. Changes: standalone Rust implementation using `program::windowless` on Windows
//! and a Linux `setrlimit(RLIMIT_AS)` wrapper with an explicit `UnsupportedPlatform` no-op.

use crate::program;
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, path::{Path, PathBuf}, process::Command};

pub const WSL_PREFIX: &str = "wsl:";
pub const MEMORY_LIMITS_PREF: &str = "ui.memory_limits";
const CODEX_SLICE: &str = "entomatica-codex.slice";
const CODEX_SCOPE_ARGS: &str = "--user --scope --quiet --collect --slice=entomatica-codex.slice -p MemoryMax=33% -p MemorySwapMax=2G -p OOMPolicy=continue";

fn is_valid_env_var(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else { return false };
    (first.is_ascii_alphabetic() || first == b'_') && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn wsl_codex_script() -> String { wsl_codex_script_with_unset(&[]) }

pub fn wsl_codex_script_with_unset(unset_vars: &[&str]) -> String {
    let valid: Vec<&str> = unset_vars.iter().copied().filter(|v| is_valid_env_var(v)).collect();
    let scrub = if valid.is_empty() { String::new() } else { format!("unset {}; ", valid.join(" ")) };
    format!(
        "{scrub}if [ -S \"${{XDG_RUNTIME_DIR:-/nonexistent}}/systemd/private\" ] && command -v systemd-run >/dev/null 2>&1 \
         && systemd-run {CODEX_SCOPE_ARGS} -- true >/dev/null 2>&1; then \
         systemctl --user set-property --runtime {CODEX_SLICE} MemoryMax=85% >/dev/null 2>&1; \
         exec systemd-run {CODEX_SCOPE_ARGS} -- codex \"$@\"; fi; exec codex \"$@\""
    )
}

pub fn to_wsl(path: &str, distro: Option<&str>) -> Result<String> {
    let distro = distro.filter(|d| !d.trim().is_empty());
    if let Some((unc_distro, rest)) = parse_wsl_unc(path) {
        if let Some(expected) = distro { ensure!(unc_distro.eq_ignore_ascii_case(expected), "Path belongs to WSL distro {unc_distro}, but Codex runs in {expected}."); }
        let mapped = rest.replace('\\', "/");
        return Ok(if mapped.is_empty() { "/".into() } else { mapped });
    }
    if let Some((drive, rest)) = parse_windows_drive(path) {
        let (tail_raw, d) = (rest.replace('\\', "/"), drive.to_ascii_lowercase());
        let tail = tail_raw.trim_matches('/');
        return Ok(if tail.is_empty() { format!("/mnt/{d}") } else { format!("/mnt/{d}/{tail}") });
    }
    ensure!(
        !path.starts_with(r"\\.\") && !path.starts_with(r"\\?\") && !path.starts_with("//./") && !path.starts_with("//?/"),
        "Windows device or extended path cannot be mapped into WSL: {path}"
    );
    ensure!(!path.starts_with(r"\\") && !path.starts_with("//"), "Non-WSL UNC path cannot be mapped into WSL: {path}");
    Ok(path.to_owned())
}

pub fn from_wsl(path: &str, distro: &str) -> String {
    if let Some(after) = path.strip_prefix("/mnt/") {
        let b = after.as_bytes();
        if !b.is_empty() && b[0].is_ascii_alphabetic() {
            let d = (b[0] as char).to_ascii_uppercase();
            if b.len() == 1 { return format!("{d}:\\"); }
            if b[1] == b'/' { return format!("{d}:\\{}", after[2..].replace('/', "\\")); }
        }
    }
    if path.starts_with('/') { format!("\\\\wsl.localhost\\{distro}{}", path.replace('/', "\\")) } else { path.to_owned() }
}

pub fn check_wsl_resumable(transcript: Option<&str>, running_in_wsl: bool) -> Result<()> {
    if !running_in_wsl {
        if let Some(raw) = transcript.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((distro, _)) = parse_wsl_unc(raw) {
                bail!("This Codex session was recorded in WSL ({distro}), but Codex now runs on Windows, which cannot open it.");
            }
            if cfg!(windows) && raw.starts_with('/') && !raw.starts_with("//") {
                bail!("This Codex session was recorded in WSL ({raw}), but Codex now runs on Windows, which cannot open it.");
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WslCommandSpec { pub program: PathBuf, pub args: Vec<String> }

impl WslCommandSpec {
    pub fn to_command(&self) -> Command { let mut c = Command::new(&self.program); program::windowless(&mut c).args(&self.args); c }
}

pub fn wsl_codex_command(distro: &str, codex_args: &[String], cwd: Option<&str>, wsl_exe: Option<&Path>) -> Result<WslCommandSpec> {
    wsl_codex_command_unsetting(distro, codex_args, cwd, wsl_exe, &[])
}

pub fn wsl_codex_command_unsetting(
    distro: &str, codex_args: &[String], cwd: Option<&str>, wsl_exe: Option<&Path>, unset_vars: &[&str],
) -> Result<WslCommandSpec> {
    let distro = distro.trim();
    ensure!(!distro.is_empty() && !distro.starts_with('-') && !distro.chars().any(char::is_control), "Specify a valid WSL distribution name");
    let mut args = vec!["-d".into(), distro.to_owned()];
    if let Some(dir) = cwd { to_wsl(dir, Some(distro))?; args.extend(["--cd".into(), dir.to_owned()]); }
    args.extend(["--exec", "/bin/bash", "-lc", &wsl_codex_script_with_unset(unset_vars), "codex"].into_iter().map(str::to_owned));
    args.extend(codex_args.iter().cloned());
    Ok(WslCommandSpec { program: wsl_exe.map_or_else(|| PathBuf::from("wsl.exe"), Path::to_path_buf), args })
}

pub fn wsl_env(existing_wslenv: Option<&str>, present_env_keys: &HashSet<String>, path_vars: &[&str], plain_vars: &[&str]) -> String {
    let managed: HashSet<&str> = path_vars.iter().chain(plain_vars).copied().collect();
    let mut out: Vec<String> = existing_wslenv.unwrap_or_default().split(':')
        .filter(|e| !e.is_empty() && !managed.contains(e.split('/').next().unwrap_or_default())).map(str::to_owned).collect();
    out.extend(path_vars.iter().filter(|&&n| present_env_keys.contains(n)).map(|n| format!("{n}/p")));
    out.extend(plain_vars.iter().filter(|&&n| present_env_keys.contains(n)).map(|&n| n.to_owned()));
    out.join(":")
}

pub fn translate_attachment_text(text: &str, distro: &str) -> String {
    let expected = (!distro.trim().is_empty()).then_some(distro);
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while !rest.is_empty() {
        let (line, sep, next) = match rest.find('\n') {
            Some(i) if i > 0 && rest.as_bytes()[i - 1] == b'\r' => (&rest[..i - 1], "\r\n", &rest[i + 1..]),
            Some(i) => (&rest[..i], "\n", &rest[i + 1..]),
            None => (rest, "", ""),
        };
        match parse_attached_line(line).and_then(|(p, r)| to_wsl(r, expected).ok().filter(|m| !m.is_empty()).map(|m| (p, m))) {
            Some((p, m)) => { out.push_str(p); out.push_str(&m); out.push(']'); }
            None => out.push_str(line),
        }
        out.push_str(sep); rest = next;
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryLimitOutcome { Applied { bytes: u64 }, UnsupportedPlatform }

pub fn parse_memory_limit_mb(spec: &str, meminfo_text: Option<&str>) -> Option<u64> {
    let s = spec.trim();
    if s == "auto" {
        let kb = meminfo_text?.lines().find_map(|l| {
            let mut p = l.strip_prefix("MemAvailable:")?.split_whitespace();
            let d = p.next()?; (p.next()? == "kB").then(|| d.parse::<u64>().ok()).flatten()
        })?;
        return Some((kb / 1024).saturating_sub(2048).max(4096.min(kb / 1024)));
    }
    let (digits, unit) = s.len().checked_sub(1).filter(|&n| n > 0).map(|n| s.split_at(n))?;
    if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let count: u64 = digits.parse().ok()?;
    match unit { "M" => Some(count), "G" => count.checked_mul(1024), _ => None }
}

pub fn resolve_provider_memory_limit_mb(setting: &Value, provider: &str, meminfo_text: Option<&str>) -> Option<u64> {
    parse_memory_limit_mb(setting.as_object()?.get(provider)?.as_str()?, meminfo_text)
}

pub fn apply_memory_limit_mb(limit_mb: u64) -> Result<MemoryLimitOutcome> {
    ensure!(limit_mb > 0, "Memory limit must be at least 1 MiB");
    let bytes = limit_mb.checked_mul(1024 * 1024).ok_or_else(|| anyhow::anyhow!("Memory limit {limit_mb} MiB overflows 64-bit byte count"))?;
    apply_memory_limit_bytes_io(bytes).map_err(Into::into)
}

pub fn apply_memory_limit_mb_io(limit_mb: u64) -> std::io::Result<MemoryLimitOutcome> {
    let bytes = limit_mb.checked_mul(1024 * 1024).filter(|&b| b > 0).ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    apply_memory_limit_bytes_io(bytes)
}

#[cfg(target_os = "linux")]
fn apply_memory_limit_bytes_io(bytes: u64) -> std::io::Result<MemoryLimitOutcome> {
    let mut cur = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut cur) } != 0 { return Err(std::io::Error::last_os_error()); } // SAFETY: valid pointer.
    let req = libc::rlim_t::try_from(bytes).unwrap_or(libc::RLIM_INFINITY);
    let eff = if cur.rlim_max != libc::RLIM_INFINITY && req > cur.rlim_max { cur.rlim_max } else { req };
    let next = libc::rlimit { rlim_cur: eff, rlim_max: cur.rlim_max };
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &next) } != 0 { return Err(std::io::Error::last_os_error()); } // SAFETY: eff <= rlim_max.
    #[allow(clippy::useless_conversion)]
    Ok(MemoryLimitOutcome::Applied { bytes: u64::from(eff) })
}
#[cfg(not(target_os = "linux"))]
fn apply_memory_limit_bytes_io(_bytes: u64) -> std::io::Result<MemoryLimitOutcome> { Ok(MemoryLimitOutcome::UnsupportedPlatform) }

pub fn read_linux_meminfo() -> Option<String> {
    #[cfg(target_os = "linux")] { std::fs::read_to_string("/proc/meminfo").ok() }
    #[cfg(not(target_os = "linux"))] { None }
}

/// Resolve a board `ui.memory_limits` JSON preference for `provider` (in MiB), reading `/proc/meminfo`
/// only when needed.
pub fn resolve_board_memory_limit_mb(pref: Option<&str>, provider: &str) -> Option<u64> {
    let raw = pref?.trim();
    if raw.is_empty() || provider.is_empty() { return None; }
    let setting: Value = serde_json::from_str(raw).ok()?;
    let needs_meminfo = setting.as_object()?.get(provider)?.as_str()?.trim() == "auto";
    let meminfo = if needs_meminfo { read_linux_meminfo() } else { None };
    resolve_provider_memory_limit_mb(&setting, provider, meminfo.as_deref())
}

/// Wrap a Linux command in a user cgroup v2 memory scope (`systemd-run --user --scope -p MemoryMax=...`)
/// so RSS is bounded without setting `RLIMIT_AS` (which crashes V8/Node/Electron virtual-memory cages).
pub fn systemd_memory_wrap(prog: &Path, args: &[String], limit_mb: u64) -> Option<(PathBuf, Vec<String>)> {
    #[cfg(target_os = "linux")]
    {
        if limit_mb == 0 { return None; }
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
        if !Path::new(&runtime_dir).join("systemd").join("private").exists() { return None; }
        let sd = program::find(std::ffi::OsStr::new("systemd-run")).ok()?;
        static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let ok = *OK.get_or_init(|| {
            Command::new(&sd)
                .args([
                    "--user", "--scope", "--quiet", "--collect",
                    "-p", "MemoryMax=64M",
                    "-p", "OOMPolicy=continue",
                    "--", "true",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        });
        if !ok { return None; }
        let prog_str = prog.to_str()?.to_owned();
        let mut wrapped = vec![
            "--user".into(), "--scope".into(), "--quiet".into(), "--collect".into(),
            "-p".into(), format!("MemoryMax={limit_mb}M"),
            "-p".into(), "OOMPolicy=continue".into(),
            "--".into(), prog_str,
        ];
        wrapped.extend(args.iter().cloned());
        Some((sd, wrapped))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (prog, args, limit_mb);
        None
    }
}

fn strip_ci<'a>(s: &'a str, pfx: &str) -> Option<&'a str> { s.get(..pfx.len()).filter(|h| h.eq_ignore_ascii_case(pfx)).map(|_| &s[pfx.len()..]) }
fn parse_wsl_unc(path: &str) -> Option<(&str, &str)> {
    let rest = strip_ci(path, r"\\?\UNC\")
        .or_else(|| strip_ci(path, "//?/UNC/"))
        .or_else(|| path.strip_prefix(r"\\"))
        .or_else(|| path.strip_prefix("//"))?;
    let after = strip_ci(rest, r"wsl.localhost\")
        .or_else(|| strip_ci(rest, "wsl.localhost/"))
        .or_else(|| strip_ci(rest, r"wsl$\"))
        .or_else(|| strip_ci(rest, "wsl$/"))?;
    let (distro, tail) = after.find(['\\', '/']).map_or((after, ""), |i| (&after[..i], &after[i..]));
    (!distro.is_empty()).then_some((distro, tail))
}
fn parse_windows_drive(path: &str) -> Option<(char, &str)> {
    let s = path.strip_prefix(r"\\?\").unwrap_or(path);
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (s.len() == 2 || s[2..].starts_with(['\\', '/']))).then(|| (b[0] as char, &s[2..]))
}
fn parse_attached_line(line: &str) -> Option<(&str, &str)> {
    ["[attached image: ", "[attached file: "].into_iter()
        .find_map(|p| line.strip_prefix(p)?.strip_suffix(']').filter(|x| !x.is_empty()).map(|x| (p, x)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_script_uses_entomatica_slice() {
        let s = wsl_codex_script();
        assert!(s.contains("--slice=entomatica-codex.slice") && s.contains("set-property --runtime entomatica-codex.slice") && !s.contains("entomatical-codex.slice"));
    }

    #[test]
    fn empty_distro_disables_unc_filter_in_to_wsl_and_attachments() {
        assert_eq!(to_wsl(r"\\wsl.localhost\Ubuntu\home\dev\app", Some("")).unwrap(), "/home/dev/app");
        assert_eq!(to_wsl(r"\\wsl.localhost\Debian\tmp\a.png", Some("   ")).unwrap(), "/tmp/a.png");
        assert!(to_wsl(r"\\wsl.localhost\Debian\tmp\a.png", Some("Ubuntu")).is_err());
        let p = "[attached image: \\\\wsl.localhost\\Ubuntu\\tmp\\shot.png]\n[attached file: \\\\wsl.localhost\\Debian\\home\\dev\\notes.md]";
        assert_eq!(translate_attachment_text(p, ""), "[attached image: /tmp/shot.png]\n[attached file: /home/dev/notes.md]");
        assert_eq!(translate_attachment_text(p, "Ubuntu"), "[attached image: /tmp/shot.png]\n[attached file: \\\\wsl.localhost\\Debian\\home\\dev\\notes.md]");
    }

    #[test]
    fn wsl_codex_command_rejects_leading_dash_distro() {
        assert!(wsl_codex_command("--exec", &[], None, None).is_err());
        assert!(wsl_codex_command("-d", &[], None, None).is_err());
        assert!(wsl_codex_command("Ubuntu", &[], None, None).is_ok());
    }

    #[test]
    fn apply_memory_limit_mb_io_validates_without_anyhow() {
        assert_eq!(apply_memory_limit_mb_io(0).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(apply_memory_limit_mb_io(u64::MAX).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(apply_memory_limit_mb_io(512).unwrap(), MemoryLimitOutcome::UnsupportedPlatform);
    }

    #[test]
    fn wsl_codex_command_unsets_valid_vars_and_to_wsl_rejects_forward_unc() {
        let spec = wsl_codex_command_unsetting("Ubuntu", &[], None, None, &["OPENAI_API_KEY", "CODEX_API_KEY", "BAD;rm"]).unwrap();
        let script = &spec.args[5];
        assert!(script.starts_with("unset OPENAI_API_KEY CODEX_API_KEY; "), "{script}");
        assert!(!script.contains("BAD;rm"), "{script}");
        assert_eq!(to_wsl("//wsl.localhost/Ubuntu/home/dev/app", Some("Ubuntu")).unwrap(), "/home/dev/app");
        assert!(to_wsl("//server/share/entomatica.exe", Some("Ubuntu")).is_err());
        assert!(to_wsl("//?/C:/work", Some("Ubuntu")).is_err());
        #[cfg(windows)]
        assert!(check_wsl_resumable(Some("/home/dev/.codex/sessions/rollout.jsonl"), false).is_err());
    }
}
