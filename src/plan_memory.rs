//! Admission runs under the board write lock. No process is killed or paused.
use crate::plans::MemoryBudget;
use anyhow::{ensure, Context, Result};

fn required(next: MemoryBudget, active: &[MemoryBudget]) -> u64 {
    let floor = active
        .iter()
        .fold(next.reserve_mib, |r, m| r.max(m.reserve_mib));
    active
        .iter()
        .fold(u64::from(floor) + u64::from(next.per_task_mib), |n, m| {
            n.saturating_add(u64::from(m.per_task_mib))
        })
}

pub(crate) fn admit(next: MemoryBudget, active: &[MemoryBudget]) -> Result<()> {
    let need = required(next, active);
    let free = available().context("Plan held: cannot measure available memory")?;
    ensure!(free >= need, "Plan held: {free} MiB available, {need} MiB required including active reservations. Try again when memory is free.");
    Ok(())
}

#[cfg(windows)]
fn available() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).ok()?,
        ..Default::default()
    };
    // SAFETY: status is a correctly sized, initialized, writable buffer for this call.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some(status.ullAvailPhys.min(status.ullAvailPageFile) >> 20)
}

#[cfg(target_os = "linux")]
fn available() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib = |name: &str| {
        info.lines()
            .find_map(|line| line.strip_prefix(name))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    };
    let mut free = kib("MemAvailable:")? / 1024;
    if std::fs::read_to_string("/proc/sys/vm/overcommit_memory")
        .ok()?
        .trim()
        == "2"
    {
        free = free.min(kib("CommitLimit:")?.saturating_sub(kib("Committed_AS:")?) / 1024);
    }
    let groups = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    if let Some(group) = groups.lines().find_map(|line| line.strip_prefix("0::/")) {
        let root = std::path::Path::new("/sys/fs/cgroup");
        let path = root.join(group).canonicalize().ok()?;
        if !path.starts_with(root) {
            return None;
        }
        for dir in path.ancestors().take_while(|p| p.starts_with(root)) {
            let limit = dir.join("memory.max");
            if !limit.try_exists().ok()? {
                continue;
            }
            let max = std::fs::read_to_string(limit).ok()?;
            if max.trim() != "max" {
                let used = std::fs::read_to_string(dir.join("memory.current")).ok()?;
                let remaining = max
                    .trim()
                    .parse::<u64>()
                    .ok()?
                    .saturating_sub(used.trim().parse().ok()?);
                free = free.min(remaining >> 20);
            }
        }
    }
    Some(free)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn available() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reserve_active_starts_and_keep_largest_floor() {
        let next = MemoryBudget {
            reserve_mib: 4096,
            per_task_mib: 2048,
        };
        let other = MemoryBudget {
            reserve_mib: 8192,
            per_task_mib: 1024,
        };
        assert_eq!(required(next, &[]), 6144);
        assert_eq!(required(next, &[next, other]), 13312);
    }
}
