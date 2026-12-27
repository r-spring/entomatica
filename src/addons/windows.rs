//! Native Windows release hold. The containment exercise accepts only the
//! current test executable, never bytes or a path from a package.
use anyhow::{bail, Result};
use std::process::Child;

pub(super) fn launch(_image: &[u8]) -> Result<Child> {
    // LPAC still has access to some OS resources. Neither the test below
    // nor the presence of these APIs certifies the host's ACLs or stores.
    bail!("isolation_unavailable")
}

#[cfg(all(test, target_arch = "x86_64"))]
#[test]
#[ignore = "disposable Windows x64 acceptance runner only"]
fn isolated_fixture() -> Result<()> {
    fixture::run()
}

#[cfg(all(test, target_arch = "x86_64"))]
mod fixture {
    use anyhow::{ensure, Context, Result};
    use std::{
        ffi::{c_void, OsStr},
        fs::{self, File, OpenOptions},
        io::{self, BufRead, BufReader, Read, Write},
        mem::{size_of, size_of_val},
        net::{TcpListener, TcpStream},
        os::windows::{
            ffi::OsStrExt,
            fs::OpenOptionsExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        path::Path,
        process::{self, Command},
        ptr::{null, null_mut},
        time::Duration,
    };
    use windows_sys::Win32::{
        Foundation::*,
        Security::{Authorization::*, Isolation::DeriveAppContainerSidFromAppContainerName, *},
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_SHARE_READ, PIPE_ACCESS_DUPLEX},
        System::{JobObjects::*, Pipes::*, Threading::*},
    };

    fn checked(ok: i32) -> io::Result<()> {
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
        value.as_ref().encode_wide().chain(Some(0)).collect()
    }

    struct Sid(PSID);
    impl Drop for Sid {
        fn drop(&mut self) {
            // SAFETY: only a successfully derived SID is wrapped.
            unsafe { FreeSid(self.0) };
        }
    }

    struct Local(*mut c_void);
    impl Drop for Local {
        fn drop(&mut self) {
            // SAFETY: both conversion functions return LocalAlloc buffers.
            unsafe { LocalFree(self.0) };
        }
    }

    fn restricted_image(dir: &Path) -> Result<(Sid, File)> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("no random SID seed"))?;
        let name = wide(format!(
            "Entomatica.Probe.{:032x}",
            u128::from_le_bytes(random)
        ));
        let mut raw = null_mut();
        // SAFETY: terminated input and writable output. Derivation creates
        // no persistent profile or loopback exemption.
        ensure!(unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut raw) } == 0);
        let sid = Sid(raw);
        let mut text = null_mut();
        // SAFETY: SID is live and the returned wide string is terminated.
        checked(unsafe { ConvertSidToStringSidW(sid.0, &mut text) })?;
        let _text = Local(text.cast());
        let mut len = 0;
        // SAFETY: stay inside the string up to its documented terminator.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: length was counted above and _text remains alive.
        let value = String::from_utf16(unsafe { std::slice::from_raw_parts(text, len) })?;
        let acl = wide(format!("D:P(A;;FA;;;OW)(A;;FRFX;;;{value})"));
        let mut descriptor = null_mut();
        // SAFETY: terminated SDDL from the OS SID and valid output pointer.
        checked(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                acl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        let descriptor = Local(descriptor);
        let image = dir.join("probe.exe");
        let bytes = fs::read(std::env::current_exe()?)?;
        File::create_new(&image)?.write_all(&bytes)?;
        for path in [dir, &image] {
            // SAFETY: both paths are disposable and the descriptor remains live.
            checked(unsafe {
                SetFileSecurityW(
                    wide(path).as_ptr(),
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    descriptor.0,
                )
            })?;
        }
        // No writers or replacement while starting. Compare the locked
        // contents, not an earlier path lookup.
        let mut lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(image)?;
        let mut staged = Vec::new();
        lock.read_to_end(&mut staged)?;
        ensure!(staged == bytes);
        Ok((sid, lock))
    }

    fn job() -> Result<OwnedHandle> {
        // SAFETY: unnamed job with no inherited handle.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: successful creation handed us the single owned handle.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PROCESS_TIME
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.BasicLimitInformation.PerProcessUserTimeLimit = 5 * 10_000_000;
        limits.ProcessMemoryLimit = 128 * 1024 * 1024;
        // SAFETY: type and byte count match the job information class.
        checked(unsafe {
            SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        })?;
        Ok(job)
    }

    struct Attributes(Vec<usize>);
    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: construction requires initialized, aligned storage.
            unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
        }
    }

    fn start(
        dir: &Path,
        sid: &Sid,
        job: &OwnedHandle,
        handles: [HANDLE; 3],
    ) -> Result<OwnedHandle> {
        let caps = SECURITY_CAPABILITIES {
            AppContainerSid: sid.0,
            ..Default::default()
        };
        // PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT.
        let lpac: u32 = 1;
        let jobs = [job.as_raw_handle()];
        let fields: [(u32, *const c_void, usize); 4] = [
            (
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                (&raw const caps).cast(),
                size_of_val(&caps),
            ),
            (
                PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
                (&raw const lpac).cast(),
                size_of_val(&lpac),
            ),
            (
                PROC_THREAD_ATTRIBUTE_JOB_LIST,
                jobs.as_ptr().cast(),
                size_of_val(&jobs),
            ),
            (
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handles.as_ptr().cast(),
                size_of_val(&handles),
            ),
        ];
        let count = fields.len() as u32;
        let mut size = 0;
        // SAFETY: documented size query with no input allocation.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        ensure!(size > 0);
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        // SAFETY: rounded up to the requested size and pointer aligned.
        checked(unsafe { InitializeProcThreadAttributeList(list, count, 0, &mut size) })?;
        let _attributes = Attributes(storage);
        for (kind, data, len) in fields {
            // SAFETY: each field points to its typed storage through launch.
            checked(unsafe {
                UpdateProcThreadAttribute(list, 0, kind as usize, data, len, null_mut(), null())
            })?;
        }
        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        [
            si.StartupInfo.hStdInput,
            si.StartupInfo.hStdOutput,
            si.StartupInfo.hStdError,
        ] = handles;
        si.lpAttributeList = list;
        let mut pi = PROCESS_INFORMATION::default();
        let mut args = wide("probe.exe --exact addons::windows::fixture::child --ignored --nocapture --test-threads=1");
        let env = [0u16; 2];
        // SAFETY: all pointers stay valid through the call. Only the fixed
        // probe can start, atomically assigned to the job. No shell or PATH.
        checked(unsafe {
            CreateProcessW(
                wide(dir.join("probe.exe")).as_ptr(),
                args.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
                env.as_ptr().cast(),
                wide(dir).as_ptr(),
                &si.StartupInfo,
                &mut pi,
            )
        })?;
        // SAFETY: CreateProcessW transferred both live handles.
        unsafe {
            drop(OwnedHandle::from_raw_handle(pi.hThread));
            Ok(OwnedHandle::from_raw_handle(pi.hProcess))
        }
    }

    fn pipe_name(pid: u32) -> String {
        format!(r"\\.\pipe\Entomatica.Probe.{pid}")
    }

    pub(super) fn run() -> Result<()> {
        let base = tempfile::tempdir()?;
        let dir = base.path().join("image");
        fs::create_dir(&dir)?;
        fs::write(base.path().join("private"), b"disposable")?;
        let (sid, _lock) = restricted_image(&dir)?;
        let socket = TcpListener::bind(("127.0.0.1", 0))?;
        let pid = process::id();
        // SAFETY: local disposable pipe, first instance only, default DACL.
        let unrelated = unsafe {
            CreateNamedPipeW(
                wide(pipe_name(pid)).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                512,
                512,
                0,
                null(),
            )
        };
        ensure!(unrelated != INVALID_HANDLE_VALUE);
        // SAFETY: unique newly created server handle.
        let _unrelated = unsafe { OwnedHandle::from_raw_handle(unrelated) };
        let job = job()?;
        let (stdin, mut input) = io::pipe()?;
        let (output, stdout) = io::pipe()?;
        let (mut sentinel, excluded) = io::pipe()?;
        let stderr = OpenOptions::new().write(true).open("NUL")?;
        let handles = [
            stdin.as_raw_handle(),
            stdout.as_raw_handle(),
            stderr.as_raw_handle(),
        ];
        for handle in handles.into_iter().chain([excluded.as_raw_handle()]) {
            // SAFETY: all four handles are owned until launch returns.
            checked(unsafe {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)
            })?;
        }
        writeln!(input, "{pid} {}", socket.local_addr()?.port())?;
        drop(input);
        let process = start(&dir, &sid, &job, handles).context("LPAC creation failed")?;
        drop((stdin, stdout, stderr, excluded));
        // An inherited fourth writer would prevent EOF while the child
        // is alive. Keep both pipe waits under a single wall deadline.
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || -> io::Result<()> {
            if sentinel.read(&mut [0])? == 0 {
                for line in BufReader::new(output).lines() {
                    if line?.contains("lpac-probe-ok") {
                        let _ = tx.send(());
                        break;
                    }
                }
            }
            Ok(())
        });
        rx.recv_timeout(Duration::from_secs(10))
            .context("isolation probe failed")?;
        reader
            .join()
            .map_err(|_| anyhow::anyhow!("reader failed"))??;
        // SAFETY: the process handle remains open across job closure. The
        // child deliberately waits longer than both deadlines combined.
        ensure!(unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_TIMEOUT);
        drop(job);
        ensure!(unsafe { WaitForSingleObject(process.as_raw_handle(), 2_000) } == WAIT_OBJECT_0);
        Ok(())
    }

    #[test]
    #[ignore = "child of isolated_fixture"]
    fn child() -> Result<()> {
        let mut token = null_mut();
        // SAFETY: valid process pseudo-handle and token destination.
        checked(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
        // SAFETY: acquired token is owned by this test.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        for class in [TokenIsAppContainer, TokenIsLessPrivilegedAppContainer] {
            let mut value = 0u32;
            let mut size = 0;
            // SAFETY: both token classes return DWORD values.
            checked(unsafe {
                GetTokenInformation(
                    token.as_raw_handle(),
                    class,
                    (&raw mut value).cast(),
                    4,
                    &mut size,
                )
            })?;
            ensure!(size == 4 && value == 1);
        }
        let mut msg = String::new();
        io::stdin().read_line(&mut msg)?;
        let (pid, port) = msg.trim().split_once(' ').context("missing challenge")?;
        let pid = pid.parse::<u32>()?;
        let port = port.parse::<u16>()?;
        ensure!(std::env::var_os("PATH").is_none());
        ensure!(File::open("../private").is_err());
        ensure!(File::create_new("write-test").is_err());
        ensure!(File::open(pipe_name(pid)).is_err());
        ensure!(
            TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(1))
                .is_err()
        );
        // SAFETY: the only target is the disposable parent, no process data
        // is read. Never request write access or run any external program.
        let parent = unsafe { OpenProcess(PROCESS_VM_READ, 0, pid) };
        ensure!(parent.is_null());
        ensure!(Command::new(std::env::current_exe()?)
            .arg("--list")
            .spawn()
            .is_err());
        writeln!(io::stdout(), "lpac-probe-ok")?;
        io::stdout().flush()?;
        std::thread::sleep(Duration::from_secs(30));
        Ok(())
    }
}
