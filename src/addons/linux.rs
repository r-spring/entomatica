//! Linux x86-64 only. Accept an already verified, immutable byte snapshot.
//! The Child handle represents a trusted waiter. Its only child is PID 1
//! in a fresh namespace, with no syscall for creating another process.
//! The launching thread must own the session for its entire lifetime.

use anyhow::{ensure, Result};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::ptr;

// Never let the kernel select a script interpreter, a dynamic linker, or
// another architecture's loader. The kernel still validates the actual ELF.
pub(super) fn static_image(image: &[u8]) -> bool {
    let Some(header) = image.get(..64) else {
        return false;
    };
    if &header[..7] != b"\x7fELF\x02\x01\x01"
        || !matches!(header[16], 2 | 3)
        || header[17..24] != [0, 62, 0, 1, 0, 0, 0]
        || header[52..56] != [64, 0, 56, 0]
    {
        return false;
    }
    let Ok(offset) = <[u8; 8]>::try_from(&header[32..40]) else {
        return false;
    };
    let count = usize::from(u16::from_le_bytes([header[56], header[57]]));
    let Some(table) = image
        .get(usize::from_le_bytes(offset)..)
        .and_then(|rest| rest.get(..count * 56))
    else {
        return false;
    };
    let mut loadable = false;
    for entry in table.chunks_exact(56) {
        match &entry[..4] {
            [3, 0, 0, 0] => return false, // PT_INTERP
            [1, 0, 0, 0] => loadable = true,
            _ => {}
        }
    }
    loadable
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(65)]
fn single_segment_requires_loadable_elf() {
    let mut image = [0u8; 120];
    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    image[16] = 2;
    image[18] = 62;
    image[20] = 1;
    image[32] = 64;
    image[52] = 64;
    image[54] = 56;
    image[56] = 1;
    let segment: u32 = kani::any();
    image[64..68].copy_from_slice(&segment.to_le_bytes());
    let length: u8 = kani::any();
    let end = usize::from(length).min(image.len());
    assert_eq!(
        static_image(&image[..end]),
        end == image.len() && segment == 1
    );
}

pub(super) fn launch(image: &[u8]) -> Result<Child> {
    ensure!(static_image(image), diagnostic("static ELF", libc::ENOEXEC));
    // SAFETY: the name is a constant C string. The new descriptor has a
    // single owner until it is closed automatically on exec.
    let fd = unsafe {
        libc::memfd_create(
            c"addon".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    ensure!(fd >= 0, diagnostic("memfd_create", errno()));
    // SAFETY: memfd_create succeeded and transferred ownership.
    let mut file = unsafe { File::from_raw_fd(fd) };
    ensure!(file.as_raw_fd() >= 3, diagnostic("image fd", libc::EBADF));
    file.write_all(image)
        .map_err(|e| diagnostic("image write", e.raw_os_error().unwrap_or(0)))?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: file owns fd and there are no writable mappings.
    ensure!(
        unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } == 0,
        diagnostic("image sealing", errno())
    );
    let owner = std::process::id();
    let mut command = Command::new("/"); // no executable fallback
    command
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: setup uses only direct syscalls and async-signal-safe functions
    // before exec. No unwinding, allocation, user callbacks or mutexes.
    unsafe {
        command.pre_exec(move || setup(owner, fd));
    }
    command.spawn().map_err(|e| {
        let code = e.raw_os_error().unwrap_or(0);
        #[cfg(test)]
        if let Some(stage) = STAGES.get((code >> 16) as usize) {
            return diagnostic(stage, code & 0xffff);
        }
        diagnostic("spawn", code)
    })
}

fn diagnostic(_stage: &str, _errno: i32) -> anyhow::Error {
    #[cfg(test)]
    return anyhow::anyhow!("isolation_unavailable: stage={} errno={}", _stage, _errno);
    #[cfg(not(test))]
    anyhow::anyhow!("isolation_unavailable")
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

// Rust conveys a pre_exec failure back to the owning thread as a raw OS
// error. In tests only, use the high bits to identify the failed control.
// Never format messages, allocate or touch a log in the post-fork child.
macro_rules! stages {
    ($($stage:ident),+) => {
        #[repr(i32)]
        enum Stage { $($stage),+ }
        #[cfg(test)]
        const STAGES: &[&str] = &["spawn", $(stringify!($stage)),+];
    };
}
stages!(
    OwnerDeathSignal,
    OwnerChanged,
    NoNewPrivileges,
    Dumpable,
    Session,
    ParentFd,
    Namespaces,
    WaiterDeathSignal,
    WaiterGone,
    Descriptors,
    PrivatePropagation,
    EmptyRoot,
    Chroot,
    Chdir,
    Capabilities,
    Limits,
    LandlockQuery,
    LandlockAbi,
    LandlockCreate,
    LandlockRestrict,
    Seccomp,
    ExecImage
);

fn failed(_stage: Stage, _errno: i32) -> io::Error {
    #[cfg(test)]
    return io::Error::from_raw_os_error(((_stage as i32 + 1) << 16) | (_errno & 0xffff));
    #[cfg(not(test))]
    denied()
}

fn denied() -> io::Error {
    io::Error::from_raw_os_error(libc::EPERM)
}

fn setup(owner: u32, fd: RawFd) -> io::Result<()> {
    // SAFETY: this is the single-threaded, post-fork copy. clone without
    // CLONE_VM uses the normal fork-style stack and copies the descriptors.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
            return Err(failed(Stage::OwnerDeathSignal, errno()));
        }
        if libc::getppid() as u32 != owner {
            return Err(failed(Stage::OwnerChanged, libc::ESRCH));
        }
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(failed(Stage::NoNewPrivileges, errno()));
        }
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
            return Err(failed(Stage::Dumpable, errno()));
        }
        if libc::setsid() < 0 {
            return Err(failed(Stage::Session, errno()));
        }
        // getppid() is always zero inside the nested PID namespace. Use a
        // pidfd instead to catch parent death during the clone-to-prctl gap.
        let waiter = libc::syscall(libc::SYS_pidfd_open, libc::getpid(), 0);
        if waiter < 0 {
            return Err(failed(Stage::ParentFd, errno()));
        }
        let flags = libc::CLONE_NEWUSER
            | libc::CLONE_NEWNS
            | libc::CLONE_NEWPID
            | libc::CLONE_NEWIPC
            | libc::CLONE_NEWNET
            | libc::CLONE_NEWUTS
            | libc::SIGCHLD;
        let pid = libc::syscall(libc::SYS_clone, flags, 0, 0, 0, 0);
        if pid < 0 {
            return Err(failed(Stage::Namespaces, errno()));
        }
        if pid > 0 {
            // Do not hold either end of a data pipe or Rust's exec-status channel.
            if libc::syscall(libc::SYS_close_range, 0u32, u32::MAX, 0) != 0 {
                libc::_exit(125);
            }
            let mut status = 0;
            loop {
                let done = libc::waitpid(pid as i32, &mut status, 0);
                if done >= 0 || *libc::__errno_location() != libc::EINTR {
                    libc::_exit(if done > 0 && libc::WIFEXITED(status) {
                        libc::WEXITSTATUS(status)
                    } else {
                        125
                    });
                }
            }
        }
        let mut check = libc::pollfd {
            fd: waiter as RawFd,
            events: libc::POLLIN,
            revents: 0,
        };
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
            return Err(failed(Stage::WaiterDeathSignal, errno()));
        }
        let alive = libc::poll(&mut check, 1, 0);
        if alive != 0 {
            return Err(failed(
                Stage::WaiterGone,
                if alive < 0 { errno() } else { libc::ESRCH },
            ));
        }
        if libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        ) != 0
        {
            return Err(failed(Stage::Descriptors, errno()));
        }
        // An empty read-only root. Scratch is anonymous memory only. Make
        // propagation private before mounting so nothing reaches the host.
        if libc::mount(
            ptr::null(),
            c"/".as_ptr(),
            ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            ptr::null(),
        ) != 0
        {
            return Err(failed(Stage::PrivatePropagation, errno()));
        }
        if libc::mount(
            c"tmpfs".as_ptr(),
            c"/tmp".as_ptr(),
            c"tmpfs".as_ptr(),
            libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            c"size=8m,mode=0555".as_ptr().cast(),
        ) != 0
        {
            return Err(failed(Stage::EmptyRoot, errno()));
        }
        if libc::chroot(c"/tmp".as_ptr()) != 0 {
            return Err(failed(Stage::Chroot, errno()));
        }
        if libc::chdir(c"/".as_ptr()) != 0 {
            return Err(failed(Stage::Chdir, errno()));
        }
        // Linux capability ABI v3, two all-zero data records. No uid/gid
        // mappings, no capabilities, no set-ID transitions.
        let header = [0x20080522u32, 0];
        let empty = [0u32; 6];
        if libc::syscall(libc::SYS_capset, header.as_ptr(), empty.as_ptr()) != 0 {
            return Err(failed(Stage::Capabilities, errno()));
        }
        for (resource, bound) in [
            (libc::RLIMIT_AS, 128 * 1024 * 1024),
            (libc::RLIMIT_CORE, 0),
            (libc::RLIMIT_FSIZE, 0),
            (libc::RLIMIT_CPU, 30),
            (libc::RLIMIT_MEMLOCK, 0),
        ] {
            let limit = libc::rlimit {
                rlim_cur: bound,
                rlim_max: bound,
            };
            if libc::setrlimit(resource, &limit) != 0 {
                return Err(failed(Stage::Limits, errno()));
            }
        }
        restrict_files()?;
        restrict_syscalls(fd)?;
        let args = [c"addon".as_ptr(), ptr::null()];
        let env = [ptr::null::<libc::c_char>()];
        libc::syscall(
            libc::SYS_execveat,
            fd,
            c"".as_ptr(),
            args.as_ptr(),
            env.as_ptr(),
            libc::AT_EMPTY_PATH,
        );
        Err(failed(Stage::ExecImage, errno()))
    }
}

fn restrict_files() -> io::Result<()> {
    // SAFETY: ABI query has no attr. ABI v3 supports all 15 filesystem
    // rights through TRUNCATE. No path rules means no grants.
    unsafe {
        let abi = libc::syscall(libc::SYS_landlock_create_ruleset, 0, 0, 1);
        if abi < 0 {
            return Err(failed(Stage::LandlockQuery, errno()));
        }
        if abi < 3 {
            return Err(failed(Stage::LandlockAbi, libc::EOPNOTSUPP));
        }
        let handled = (1u64 << 15) - 1;
        let rules = libc::syscall(libc::SYS_landlock_create_ruleset, &handled, 8, 0);
        if rules < 0 {
            return Err(failed(Stage::LandlockCreate, errno()));
        }
        if libc::syscall(libc::SYS_landlock_restrict_self, rules, 0) != 0 {
            return Err(failed(Stage::LandlockRestrict, errno()));
        }
        libc::close(rules as RawFd);
    }
    Ok(())
}

fn restrict_syscalls(fd: RawFd) -> io::Result<()> {
    // Classic BPF, seccomp_data offsets: nr=0, arch=4, args[0]=16.
    const fn op(code: u16, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
        libc::sock_filter { code, k, jt, jf }
    }
    let allow = op(0x06, libc::SECCOMP_RET_ALLOW, 0, 0);
    let deny = op(0x06, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32, 0, 0);
    let mut filters = [
        op(0x20, 4, 0, 0),
        op(0x15, 0xc000003e, 1, 0), // AUDIT_ARCH_X86_64
        op(0x06, libc::SECCOMP_RET_KILL_PROCESS, 0, 0),
        op(0x20, 0, 0, 0),
        // The only executable is the sealed fd. It disappears on exec and
        // the payload has neither path access nor a descriptor allocator.
        op(0x15, libc::SYS_execveat as u32, 0, 4),
        op(0x20, 16, 0, 0),
        op(0x15, fd as u32, 0, 1),
        allow,
        deny,
        op(0x15, libc::SYS_read as u32, 0, 1),
        allow,
        op(0x15, libc::SYS_write as u32, 0, 1),
        allow,
        op(0x15, libc::SYS_exit as u32, 0, 1),
        allow,
        op(0x15, libc::SYS_exit_group as u32, 0, 1),
        allow,
        op(0x15, libc::SYS_brk as u32, 0, 1),
        allow,
        op(0x15, libc::SYS_mmap as u32, 0, 1),
        allow,
        op(0x15, libc::SYS_munmap as u32, 0, 1),
        allow,
        op(0x15, libc::SYS_clock_gettime as u32, 0, 1),
        allow,
        // Rattle's runtime makes this call before main and stops if refused.
        // It reaches nothing outside the thread and cannot hold back SIGKILL.
        op(0x15, libc::SYS_rt_sigprocmask as u32, 0, 1),
        allow,
        deny,
    ];
    let program = libc::sock_fprog {
        len: filters.len() as u16,
        filter: filters.as_mut_ptr(),
    };
    // SAFETY: kernel copies the live filter slice and verifies its jumps.
    if unsafe { libc::syscall(libc::SYS_seccomp, 1, 0, &program) } != 0 {
        return Err(failed(Stage::Seccomp, errno()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn ready(image: &[u8]) -> Result<Child> {
        let mut child = launch(image)?;
        let output = child.stdout.as_mut().ok_or_else(denied)?;
        let mut marker = [0];
        if output.read_exact(&mut marker).is_err() {
            anyhow::bail!("Linux probe failed before readiness: {}", child.wait()?);
        }
        ensure!(marker == [b'1']);
        Ok(child)
    }

    // The dedicated Linux containment job supplies a disposable static ELF
    // and has a wall-time limit. Unsupported runners must fail that job.
    #[test]
    #[ignore = "requires an isolation-capable kernel and the static probe"]
    fn isolated_probe() -> Result<()> {
        let image = std::fs::read(std::env::var_os("ENTOMATICA_LINUX_PROBE").ok_or_else(denied)?)?;
        let sentinel = File::open("/dev/null")?;
        // SAFETY: a fresh read-only descriptor, intentionally without CLOEXEC.
        let fd = unsafe { libc::fcntl(sentinel.as_raw_fd(), libc::F_DUPFD, 3) };
        ensure!(fd >= 3);
        // SAFETY: the duplicated descriptor has exactly one owner.
        let _inherited = unsafe { File::from_raw_fd(fd) };
        ensure!(fd < 256, "sentinel outside probe range");
        let mut normal = ready(&image)?;
        normal.stdin.as_mut().ok_or_else(denied)?.write_all(b"2")?;
        ensure!(normal.wait()?.success());

        // Keep stdin open in this thread so only death of the owner thread
        // can stop the blocked child. No surviving process may hold stdout.
        let mut orphan = std::thread::spawn(move || ready(&image))
            .join()
            .map_err(|_| denied())??;
        let _input = orphan.stdin.take().ok_or_else(denied)?;
        let mut output = orphan.stdout.take().ok_or_else(denied)?;
        ensure!(!orphan.wait()?.success());
        ensure!(output.read(&mut [0u8; 1])? == 0);
        Ok(())
    }
}
