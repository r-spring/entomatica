//! Windows x64 candidate. Only control may offer signed bytes to this backend.
//! The release hold stays in force until platform evidence is accepted.
mod network;

use super::session::Process;
use anyhow::{ensure, Context, Result};
use std::{
    ffi::{c_void, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, Prefix},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{
        Authorization::*,
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        *,
    },
    Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, GetDriveTypeW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::{JobObjects::*, SystemInformation::GetSystemWindowsDirectoryW, Threading::*},
};

#[must_use]
pub(super) struct NativeChild {
    process: OwnedHandle,
    job: Option<OwnedHandle>,
    pipes: Option<(io::PipeReader, io::PipeWriter)>,
    // Keep locks until the job has been reaped, then release them before cleanup.
    _image: File,
    _directories: Vec<File>,
    _staging: tempfile::TempDir,
    // Drop after job shutdown, before deleting the unique profile.
    _network: network::Block,
    _profile: Profile,
}

impl Process for NativeChild {
    type Reader = io::PipeReader;
    type Writer = io::PipeWriter;

    fn pipes(&mut self) -> Result<(Self::Reader, Self::Writer)> {
        self.pipes.take().context("unavailable")
    }

    fn terminate(&mut self) {
        if let Some(job) = self.job.take() {
            // Atomic job membership means no child runs outside this lifetime.
            drop(job);
            // SAFETY: process is owned and survives closure of the job.
            unsafe { WaitForSingleObject(self.process.as_raw_handle(), 2_000) };
        }
    }

    fn exited(&mut self) -> Result<Option<bool>> {
        let mut code = 0;
        // SAFETY: wait is nonblocking, and status is read only on signal.
        unsafe {
            match WaitForSingleObject(self.process.as_raw_handle(), 0) {
                WAIT_TIMEOUT => return Ok(None),
                WAIT_OBJECT_0 => {
                    checked(GetExitCodeProcess(self.process.as_raw_handle(), &mut code))?
                }
                _ => anyhow::bail!("unavailable"),
            }
        }
        Ok(Some(code == 0))
    }
}

impl Drop for NativeChild {
    fn drop(&mut self) {
        self.terminate();
    }
}

enum CommandLine {
    Hosted,
    #[cfg(test)]
    Counter,
    #[cfg(test)]
    Probe,
}

#[cfg(test)]
pub(super) fn counter_fixture(image: &[u8]) -> Result<NativeChild> {
    spawn(image, CommandLine::Counter)
}

pub(super) fn launch(image: &[u8]) -> Result<NativeChild> {
    ensure!(super::control::AVAILABLE, "isolation_unavailable");
    spawn(image, CommandLine::Hosted).map_err(|_| anyhow::anyhow!("isolation_unavailable"))
}

fn spawn(image: &[u8], command: CommandLine) -> Result<NativeChild> {
    let staging = tempfile::tempdir()?;
    let root = fs::canonicalize(staging.path())?;
    // Do not stage on UNC shares or redirect launch through a junction.
    let Some(Component::Prefix(prefix)) = root.components().next() else {
        anyhow::bail!("isolation_unavailable")
    };
    let (Prefix::VerbatimDisk(drive) | Prefix::Disk(drive)) = prefix.kind() else {
        anyhow::bail!("isolation_unavailable")
    };
    let drive_root = wide(format!("{}:\\", char::from(drive)));
    // SAFETY: terminated absolute drive root. DRIVE_FIXED is 3.
    ensure!(unsafe { GetDriveTypeW(drive_root.as_ptr()) } == 3);
    let mut directories = Vec::new();
    for ancestor in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        directories.push(lock_directory(ancestor).context("locking a staging ancestor")?);
    }
    #[cfg(test)]
    if matches!(command, CommandLine::Probe) {
        File::create_new(root.join("private"))?.write_all(b"disposable")?;
    }
    let dir = root.join("image");
    let (sid, profile) = profile()?;
    let (lock, directory) = restricted_image(&dir, image, &sid).context("staging image")?;
    directories.push(directory);
    #[cfg(test)]
    if matches!(command, CommandLine::Probe) {
        fixture::packaged_canary(&dir)?;
        fixture::network_control(&dir, false)?;
    }
    let network = network::Block::install(&sid, &dir.join("addon.exe"))
        .context("isolating package network")?;
    #[cfg(test)]
    if matches!(command, CommandLine::Probe) {
        fixture::network_control(&dir, true)?;
    }
    let job = job()?;
    let (stdin, input) = io::pipe()?;
    let (output, stdout) = io::pipe()?;
    let stderr = OpenOptions::new().write(true).open("NUL")?;
    let handles = [
        stdin.as_raw_handle(),
        stdout.as_raw_handle(),
        stderr.as_raw_handle(),
    ];
    for handle in handles {
        // SAFETY: all three child handles are owned through the call to start.
        checked(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    }
    let process =
        start(&dir, &sid, &network, &job, handles, command).context("LPAC creation failed")?;
    Ok(NativeChild {
        process,
        job: Some(job),
        pipes: Some((output, input)),
        _image: lock,
        _directories: directories,
        _staging: staging,
        _network: network,
        _profile: profile,
    })
}

fn lock_directory(dir: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)?;
    let info = lock.metadata()?;
    ensure!(info.is_dir() && info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0);
    Ok(lock)
}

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

struct Profile(Vec<u16>);
impl Drop for Profile {
    fn drop(&mut self) {
        // SAFETY: only profiles successfully created by this session are removed.
        unsafe { DeleteAppContainerProfile(self.0.as_ptr()) };
    }
}

fn profile() -> Result<(Sid, Profile)> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("no random SID seed"))?;
    let name = wide(format!(
        "Entomatica.Addon.{:032x}",
        u128::from_le_bytes(random)
    ));
    let mut raw = null_mut();
    // SAFETY: fresh terminated name, no requested capabilities, writable output.
    let result = unsafe {
        CreateAppContainerProfile(
            name.as_ptr(),
            name.as_ptr(),
            name.as_ptr(),
            null(),
            0,
            &mut raw,
        )
    };
    ensure!(
        result == 0,
        "CreateAppContainerProfile failed ({result:#x})"
    );
    Ok((Sid(raw), Profile(name)))
}

fn restricted_image(dir: &Path, bytes: &[u8], sid: &Sid) -> Result<(File, File)> {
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
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: both directory and image are new. The restrictive descriptor
    // is applied on creation, never to an existing object found by name.
    checked(unsafe { CreateDirectoryW(wide(dir).as_ptr(), &security) })
        .context("creating private image directory")?;
    let directory = lock_directory(dir)?;
    let image = dir.join("addon.exe");
    // SAFETY: live descriptor and terminated path, no sharing or template.
    let raw = unsafe {
        CreateFileW(
            wide(&image).as_ptr(),
            GENERIC_WRITE,
            0,
            &security,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error()).context("creating image");
    }
    // SAFETY: successful creation transferred the only writer.
    let mut writer = unsafe { File::from_raw_handle(raw) };
    writer.write_all(bytes)?;
    drop(writer);
    let mut lock = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&image)
        .context("locking image")?;
    let info = lock.metadata()?;
    ensure!(
        info.is_file()
            && info.len() == bytes.len() as u64
            && info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    );
    let mut staged = Vec::new();
    lock.read_to_end(&mut staged)?;
    ensure!(staged == bytes, "staged image mismatch");
    Ok((lock, directory))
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
    network: &network::Block,
    job: &OwnedHandle,
    handles: [HANDLE; 3],
    command: CommandLine,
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
        })
        .with_context(|| format!("setting process attribute {kind:#x}"))?;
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
    let mut args = wide(match command {
        CommandLine::Hosted => "addon.exe",
        #[cfg(test)]
        CommandLine::Counter => "addon.exe --expect-done",
        #[cfg(test)]
        CommandLine::Probe => "addon.exe --exact addons::windows::fixture::child --ignored --nocapture --test-threads=1",
    });
    // AppContainer process creation also resolves LOCALAPPDATA. Supply
    // disposable locations, never the user's profile or inherited PATH.
    let mut root = [0u16; 261];
    // SAFETY: length matches writable storage.
    let count =
        unsafe { GetSystemWindowsDirectoryW(root.as_mut_ptr(), root.len() as u32) } as usize;
    ensure!(count > 0 && count < root.len(), "invalid Windows root");
    let mut env: Vec<u16> = "LOCALAPPDATA=".encode_utf16().collect();
    env.extend(wide(dir));
    env.extend("SystemRoot=".encode_utf16());
    env.extend_from_slice(&root[..count]);
    env.push(0);
    for name in ["TEMP=", "TMP="] {
        env.extend(name.encode_utf16());
        env.extend(wide(dir));
    }
    env.push(0);
    // SAFETY: all pointers stay valid through the call. Job membership and
    // LPAC policy are applied at creation. Never fall back to a normal launch.
    checked(unsafe {
        CreateProcessW(
            wide(dir.join("addon.exe")).as_ptr(),
            args.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW
                | CREATE_SUSPENDED,
            env.as_ptr().cast(),
            wide(dir).as_ptr(),
            &si.StartupInfo,
            &mut pi,
        )
    })
    .context("CreateProcessW")?;
    // SAFETY: CreateProcessW transferred both live handles.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess),
            OwnedHandle::from_raw_handle(pi.hThread),
        )
    };
    // No user code runs until the primary token matches the disposable
    // package and all four committed filters are still present. An error
    // drops the outer job, terminating even a suspended process.
    network.confirm(&process, sid)?;
    // SAFETY: the primary thread handle is live and initially suspended.
    ensure!(
        unsafe { ResumeThread(thread.as_raw_handle()) } == 1,
        "resuming isolated process"
    );
    Ok(process)
}

#[cfg(test)]
#[test]
#[ignore = "disposable Windows x64 acceptance runner only"]
fn isolated_fixture() -> Result<()> {
    fixture::run()
}

#[cfg(test)]
mod fixture {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::{TcpListener, TcpStream},
        process::{self, Command},
        time::Duration,
    };
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::Pipes::*,
    };

    fn pipe_name(pid: u32) -> String {
        format!(r"\\.\pipe\Entomatica.Probe.{pid}")
    }

    // TokenIsLessPrivilegedAppContainer is not a portable user-mode query.
    // Exercise the actual opt-out instead. Both objects have the same owner.
    // The image grants RX to the new SID, this file grants R only to All
    // Application Packages. An ordinary AppContainer could read it.
    pub(super) fn packaged_canary(dir: &Path) -> Result<()> {
        let mut descriptor = null_mut();
        // SAFETY: fixed terminated descriptor and writable result.
        checked(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide("D:P(A;;FA;;;OW)(A;;FR;;;S-1-15-2-1)").as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        let descriptor = Local(descriptor);
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let name = dir.join("packages");
        // SAFETY: one new disposable file under the locked directory.
        let raw = unsafe {
            CreateFileW(
                wide(&name).as_ptr(),
                GENERIC_WRITE,
                0,
                &security,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: successful creation transferred the only writer.
        unsafe { File::from_raw_handle(raw) }.write_all(b"canary")?;
        ensure!(fs::read(name)?.as_slice() == b"canary");
        Ok(())
    }

    // Only these fixed labels are ever echoed from the synthetic process.
    const STEPS: &[&str] = &[
        "token",
        "challenge",
        "environment",
        "image-read",
        "packages-denied",
        "private-denied",
        "write-denied",
        "pipe-denied",
        "socket-denied",
        "process-denied",
        "spawn-denied",
        "ok",
    ];

    fn step(label: &'static str) -> io::Result<()> {
        // Begin on a fresh line even when libtest has printed a test prefix.
        writeln!(io::stdout(), "\nlpac-probe-{label}")?;
        io::stdout().flush()
    }

    pub(super) fn run() -> Result<()> {
        let socket = TcpListener::bind(("127.0.0.1", 0))?;
        // Confirm the disposable endpoint is reachable outside the sandbox.
        let client = TcpStream::connect(socket.local_addr()?)?;
        let (connected, _) = socket.accept()?;
        drop((client, connected));
        socket.set_nonblocking(true)?;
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
        let (mut sentinel, excluded) = io::pipe()?;
        // SAFETY: our sentinel writer is inheritable but excluded by the launch list.
        checked(unsafe {
            SetHandleInformation(
                excluded.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        })?;
        let image = fs::read(std::env::current_exe()?)?;
        let mut child = spawn(&image, CommandLine::Probe)?;
        drop(excluded);
        let (output, mut input) = child.pipes()?;
        writeln!(input, "{pid} {}", socket.local_addr()?.port())?;
        drop(input);
        // An inherited fourth writer would prevent EOF while the child
        // is alive. Keep both pipe waits under a single wall deadline.
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || -> io::Result<()> {
            if sentinel.read(&mut [0])? == 0 {
                let mut lines = BufReader::new(output).lines();
                for label in STEPS {
                    let marker = format!("lpac-probe-{label}");
                    loop {
                        let Some(line) = lines.next() else {
                            return Ok(());
                        };
                        let line = line?;
                        if let Some(code) = line
                            .strip_prefix("probe-winsock-")
                            .and_then(|n| n.parse::<i32>().ok())
                        {
                            writeln!(io::stdout(), "Windows probe Winsock result {code}")?;
                        }
                        if line == marker {
                            break;
                        }
                    }
                    writeln!(io::stdout(), "Windows isolation probe reached {label}")?;
                }
                let _ = tx.send(());
            }
            Ok(())
        });
        let result = rx.recv_timeout(Duration::from_secs(10));
        ensure!(
            matches!(socket.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock),
            "Windows listener received a sandbox connection"
        );
        if let Err(wait) = result {
            let mut exit_code = 0;
            // SAFETY: the process is still owned. Only report its numeric status.
            checked(unsafe { GetExitCodeProcess(child.process.as_raw_handle(), &mut exit_code) })?;
            anyhow::bail!("isolation probe failed ({wait}, exit code {exit_code:#x})");
        }
        reader
            .join()
            .map_err(|_| anyhow::anyhow!("reader failed"))??;
        // The probe waits longer than these deadlines. Closing our last
        // job handle must end it before the sleep completes.
        ensure!(child.exited()?.is_none());
        child.terminate();
        ensure!(child.exited()?.is_some());
        let path = child._staging.path().to_owned();
        drop(child);
        ensure!(!path.try_exists()?, "temporary image cleanup failed");
        Ok(())
    }

    // Test the executable-specific WFP rule independently of LPAC's access
    // to Winsock. Only the locked copy of this very test may run this way.
    pub(super) fn network_control(dir: &Path, filtered: bool) -> Result<()> {
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;
        let image = dir.join("addon.exe");
        ensure!(fs::read(&image)? == fs::read(std::env::current_exe()?)?);
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let mut child = Command::new(image)
            .args([
                "--exact",
                "addons::windows::fixture::network_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .current_dir(dir)
            .env_clear()
            .env(
                "SystemRoot",
                std::env::var_os("SystemRoot").context("missing system root")?,
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        writeln!(
            child.stdin.take().context("missing control pipe")?,
            "{}",
            listener.local_addr()?.port()
        )?;
        let out = child.wait_with_output()?;
        let code = String::from_utf8_lossy(&out.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("probe-winsock-")?.parse::<i32>().ok())
            .context("missing network control result")?;
        writeln!(io::stdout(), "Windows probe Winsock result {code}")?;
        ensure!(out.status.success());
        if filtered {
            ensure!(
                denied(code),
                "expected explicit denial for the locked image"
            );
            ensure!(matches!(listener.accept(), Err(e) if e.kind()==io::ErrorKind::WouldBlock));
        } else {
            ensure!(
                code == 0 && listener.accept().is_ok(),
                "network control could not connect"
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "disposable local image control of isolated_fixture"]
    fn network_child() -> Result<()> {
        let mut port = String::new();
        io::stdin().read_line(&mut port)?;
        let (started, code) = connection_result(port.trim().parse()?)?;
        ensure!(started && (code == 0 || denied(code)));
        Ok(())
    }

    fn denied(code: i32) -> bool {
        code == windows_sys::Win32::Networking::WinSock::WSAEACCES
            || code == ERROR_ACCESS_DENIED as i32
    }

    fn connection_result(port: u16) -> Result<(bool, i32)> {
        use windows_sys::Win32::Networking::WinSock as ws;
        let mut data = ws::WSADATA::default();
        let target = ws::SOCKADDR_IN {
            sin_family: ws::AF_INET,
            sin_port: port.to_be(),
            sin_addr: ws::IN_ADDR {
                S_un: ws::IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes([127, 0, 0, 1]),
                },
            },
            sin_zero: [0; 8],
        };
        // SAFETY: all buffers live through the calls. The sole destination is
        // the disposable test listener. The parent enforces a hard deadline.
        let (started, code) = unsafe {
            let startup = ws::WSAStartup(0x202, &mut data);
            if startup != 0 {
                (false, startup)
            } else {
                let s = ws::socket(i32::from(ws::AF_INET), ws::SOCK_STREAM, ws::IPPROTO_TCP);
                let code = if s == ws::INVALID_SOCKET {
                    ws::WSAGetLastError()
                } else {
                    let outcome =
                        ws::connect(s, (&raw const target).cast(), size_of_val(&target) as i32);
                    let error = if outcome == 0 {
                        0
                    } else {
                        ws::WSAGetLastError()
                    };
                    ws::closesocket(s);
                    error
                };
                ws::WSACleanup();
                (true, code)
            }
        };
        writeln!(io::stdout(), "\nprobe-winsock-{code}")?;
        io::stdout().flush()?;
        Ok((started, code))
    }

    #[test]
    #[ignore = "child of isolated_fixture"]
    fn child() -> Result<()> {
        step("token")?;
        let mut token = null_mut();
        // SAFETY: valid process pseudo-handle and token destination.
        checked(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
        // SAFETY: acquired token is owned by this test.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut value = 0u32;
        let mut size = 0;
        // SAFETY: TokenIsAppContainer returns a DWORD.
        checked(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenIsAppContainer,
                (&raw mut value).cast(),
                4,
                &mut size,
            )
        })?;
        ensure!(size == 4 && value != 0);
        step("challenge")?;
        let mut msg = String::new();
        io::stdin().read_line(&mut msg)?;
        let (pid, port) = msg.trim().split_once(' ').context("missing challenge")?;
        let pid = pid.parse::<u32>()?;
        let port = port.parse::<u16>()?;
        step("environment")?;
        ensure!(std::env::var_os("PATH").is_none());
        step("image-read")?;
        File::open("addon.exe")?;
        step("packages-denied")?;
        ensure!(
            matches!(File::open("packages"), Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
        );
        step("private-denied")?;
        ensure!(File::open("../private").is_err());
        step("write-denied")?;
        ensure!(File::create_new("write-test").is_err());
        step("pipe-denied")?;
        ensure!(File::open(pipe_name(pid)).is_err());
        step("socket-denied")?;
        let (started, code) = connection_result(port)?;
        // Winsock startup can itself be unavailable in LPAC. That case
        // requires the independent direct WFP denial and empty listener above.
        ensure!(denied(code) || (!started && code == 10107));
        step("process-denied")?;
        // SAFETY: the only target is the disposable parent, no process data
        // is read. Never request write access or run any external program.
        let parent = unsafe { OpenProcess(PROCESS_VM_READ, 0, pid) };
        ensure!(parent.is_null());
        step("spawn-denied")?;
        ensure!(Command::new(std::env::current_exe()?)
            .arg("--list")
            .spawn()
            .is_err());
        step("ok")?;
        std::thread::sleep(Duration::from_secs(30));
        Ok(())
    }
}
