//! A renderer is created in its own empty LPAC, with a filtered primary
//! token and a one-process job. The only inherited handle is the IPC pipe.
//! Check the kernel's state before resuming the process and again at Hello.

use super::transport::Channel;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Cryptography::*, Isolation::*, *},
    System::{
        JobObjects::*,
        Pipes::*,
        SystemInformation::GetSystemWindowsDirectoryW,
        Threading::*,
        WindowsProgramming::{PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT, PROCESS_CREATION_CHILD_PROCESS_RESTRICTED},
    },
};

fn checked(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "renderer sandbox requirements not met")
}

// The profile name is unique even across browser restarts. Never reuse or
// remove a pre-existing profile. Windows may leave a profile after a crash.
struct Profile(Vec<u16>);
struct Sid(PSID);

impl Profile {
    fn create() -> io::Result<(Self, Sid)> {
        let mut nonce = [0u8; 16];
        // SAFETY: the RNG fills exactly nonce.len() bytes.
        if unsafe { BCryptGenRandom(null_mut(), nonce.as_mut_ptr(), nonce.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) } != 0 {
            return Err(io::Error::other("renderer profile RNG failed"));
        }
        let name: Vec<_> = format!("RabbitHole.Renderer.{:032x}\0", u128::from_le_bytes(nonce)).encode_utf16().collect();
        let mut sid = null_mut();
        // SAFETY: all names are terminated, no capabilities, valid SID output.
        let hr = unsafe { CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut sid) };
        if hr < 0 {
            return Err(io::Error::other(format!("CreateAppContainerProfile failed ({hr:#x})")));
        }
        Ok((Self(name), Sid(sid)))
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: unique allocation returned by CreateAppContainerProfile.
        unsafe {
            FreeSid(self.0);
        }
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        // SAFETY: the name belongs to the profile we successfully created.
        let hr = unsafe { DeleteAppContainerProfile(self.0.as_ptr()) };
        if hr < 0 {
            eprintln!("rabbithole: DeleteAppContainerProfile failed ({hr:#x})");
        }
    }
}

fn token(process: HANDLE, access: TOKEN_ACCESS_MASK) -> io::Result<OwnedHandle> {
    let mut handle = null_mut();
    // SAFETY: OpenProcessToken returns a fresh handle on success.
    unsafe {
        checked(OpenProcessToken(process, access, &mut handle))?;
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

fn restricted_token() -> io::Result<OwnedHandle> {
    // SAFETY: pseudo-handle for this process. No SID or privilege lists.
    unsafe {
        let source = token(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY)?;
        let mut handle = null_mut();
        checked(CreateRestrictedToken(source.as_raw_handle(), DISABLE_MAX_PRIVILEGE, 0, null(), 0, null(), 0, null(), &mut handle))?;
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

const LIMITS: u32 = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
// Windows disallows UI limits in a nested job (including CI). The
// independently verified process-level Win32k lockdown denies USER/GDI.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Renderer,
    Interpreter,
    ScriptParser,
}

// The syntax check handles a bounded source, runs once and never executes JS.
// Limit committed memory separately from the input cap and IPC deadline.
const PARSER_MEMORY: usize = 512 << 20;

impl Role {
    fn renderer() -> Self {
        let js = std::env::var("RABBITHOLE_JIT").ok();
        let wasm = std::env::var("RH_WASM_JIT").ok();
        Self::for_options(js.as_deref(), wasm.as_deref())
    }

    fn for_options(js: Option<&str>, wasm: Option<&str>) -> Self {
        let js = js.and_then(|v| runtime_option("RABBITHOLE_JIT", v));
        if js.as_deref() == Some("off") && wasm == Some("0") {
            Self::Interpreter
        } else {
            Self::Renderer
        }
    }

    fn limits(self) -> JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.BasicLimitInformation.LimitFlags = LIMITS;
        if self == Self::ScriptParser {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            limits.ProcessMemoryLimit = PARSER_MEMORY;
        }
        limits
    }

    fn accepts_job(self, limits: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION) -> bool {
        let flags = limits.BasicLimitInformation.LimitFlags;
        limits.BasicLimitInformation.ActiveProcessLimit == 1 && flags & LIMITS == LIMITS
            && (self != Self::ScriptParser || (flags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0
                && (1..=PARSER_MEMORY).contains(&limits.ProcessMemoryLimit)))
    }

    fn mitigations(self) -> u64 {
        // WinBase.h PROCESS_CREATION_MITIGATION_POLICY_*_ALWAYS_ON.
        const DISABLE_WIN32K: u64 = 1 << 28;
        const DISABLE_EXTENSION_POINTS: u64 = 1 << 32;
        const PROHIBIT_DYNAMIC_CODE: u64 = 1 << 36;
        const NO_REMOTE_IMAGES: u64 = 1 << 52;
        const NO_LOW_LABEL_IMAGES: u64 = 1 << 56;
        const PREFER_SYSTEM32: u64 = 1 << 60;
        let base = DISABLE_WIN32K | DISABLE_EXTENSION_POINTS
            | NO_REMOTE_IMAGES | NO_LOW_LABEL_IMAGES | PREFER_SYSTEM32;
        match self {
            Self::Renderer => base,
            Self::Interpreter | Self::ScriptParser => base | PROHIBIT_DYNAMIC_CODE,
        }
    }
}

fn restricted_loading(win32k: u32, extensions: u32, images: u32) -> bool {
    // Win32k and legacy extension points must be disabled. Require all
    // three enforcement bits of PROCESS_MITIGATION_IMAGE_LOAD_POLICY.
    // The higher audit bits do not establish that an image is refused.
    win32k & 1 == 1 && extensions & 1 == 1 && images & 0b111 == 0b111
}

fn locked_dynamic_code(policy: u32) -> bool {
    // PROCESS_MITIGATION_DYNAMIC_CODE_POLICY must prohibit dynamic code
    // without allowing thread opt-out or a remote downgrade.
    policy & 0b111 == 1
}

fn create_job(role: Role) -> io::Result<OwnedHandle> {
    // SAFETY: non-inheritable unnamed job. The typed limits live through the call.
    unsafe {
        let handle = CreateJobObjectW(null(), null());
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(handle);
        let limits = role.limits();
        checked(SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        Ok(job)
    }
}

#[path = "lpac.rs"]
mod lpac;

fn verify(process: HANDLE, job: HANDLE, role: Role) -> io::Result<()> {
    let tok = token(process, TOKEN_QUERY)?;
    lpac::verify(tok.as_raw_handle())?;
    let mut count = 0;
    // SAFETY: buffers match the requested token, process and job classes.
    // Reject oversized capability lists on API failure as well as nonempty ones.
    unsafe {
        let mut groups = TOKEN_GROUPS::default();
        checked(GetTokenInformation(
            tok.as_raw_handle(),
            TokenCapabilities,
            (&raw mut groups).cast(),
            size_of_val(&groups) as u32,
            &mut count,
        ))?;
        if count < 4 || groups.GroupCount != 0 {
            return Err(denied());
        }
        let mut win32k = 0u32;
        let mut extensions = 0u32;
        let mut images = 0u32;
        checked(GetProcessMitigationPolicy(process, ProcessSystemCallDisablePolicy, (&raw mut win32k).cast(), 4))?;
        checked(GetProcessMitigationPolicy(process, ProcessExtensionPointDisablePolicy, (&raw mut extensions).cast(), 4))?;
        checked(GetProcessMitigationPolicy(process, ProcessImageLoadPolicy, (&raw mut images).cast(), 4))?;
        let mut in_job = 0;
        checked(IsProcessInJob(process, job, &mut in_job))?;
        if !restricted_loading(win32k, extensions, images) || in_job == 0 {
            return Err(denied());
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        checked(QueryInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of_val(&limits) as u32,
            null_mut(),
        ))?;
        if !role.accepts_job(&limits) {
            return Err(denied());
        }
        if role != Role::Renderer {
            let mut dynamic = 0u32;
            checked(GetProcessMitigationPolicy(process, ProcessDynamicCodePolicy, (&raw mut dynamic).cast(), 4))?;
            if !locked_dynamic_code(dynamic) {
                return Err(denied());
            }
        }
    }
    Ok(())
}

pub(super) const WINDOWS_LAYERS: [&str; 4] = ["restricted token", "LPAC", "job", "Win32k lockdown"];

pub fn check_sandbox() -> io::Result<Vec<String>> {
    // SAFETY: NULL selects our own immediate job for the queries.
    verify(unsafe { GetCurrentProcess() }, null_mut(), Role::renderer())?;
    Ok(WINDOWS_LAYERS.map(String::from).into())
}

pub(super) fn check_parser_sandbox() -> io::Result<()> {
    // SAFETY: the process verifies its own primary job before accepting bytes.
    verify(unsafe { GetCurrentProcess() }, null_mut(), Role::ScriptParser)
}

pub struct Child {
    process: OwnedHandle,
    pid: u32,
    // Drop in this order so the job is closed before profile cleanup.
    _job: OwnedHandle,
    _profile: Profile,
}

impl AsHandle for Child {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.process.as_handle()
    }
}

impl Child {
    pub fn id(&self) -> u32 {
        self.pid
    }

    fn kill(&mut self) -> io::Result<()> {
        // SAFETY: the handle always refers to this renderer, even after exit.
        checked(unsafe { TerminateProcess(self.process.as_raw_handle(), 1) })
    }

    fn poll(&self, ms: u32) -> io::Result<Option<ExitStatus>> {
        // SAFETY: owned process and a valid DWORD output.
        unsafe {
            let handle = self.process.as_raw_handle();
            match WaitForSingleObject(handle, ms) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    checked(GetExitCodeProcess(handle, &mut code))?;
                    Ok(Some(ExitStatus::from_raw(code)))
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    pub fn wait_timeout(&self, timeout: std::time::Duration) -> io::Result<Option<ExitStatus>> {
        self.poll(timeout.as_millis().min(u128::from(INFINITE - 1)) as u32)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // Also covers failures between creation and starting the monitor.
        // TerminateProcess is asynchronous. Let the process release its
        // resources before the job and our own profile are dropped.
        if !matches!(self.poll(0), Ok(Some(_))) {
            let _ = self.kill();
            if !matches!(self.poll(1_000), Ok(Some(_))) {
                eprintln!("rabbithole: renderer {} did not confirm termination", self.pid);
            }
        }
    }
}

pub fn describe_exit(status: ExitStatus) -> String {
    format!("exited with code {:#x}", status.code().unwrap_or(-1) as u32)
}

pub fn renderer_command() -> io::Result<Command> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("--renderer");
    Ok(cmd)
}

struct Attributes(Vec<usize>);

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialized once after the final vector allocation.
        unsafe {
            DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast());
        }
    }
}

const PIPE_ENV: &str = "RH_RENDERER_PIPE";

// Keep the runtime switches in step with the engine's selectors. A
// recognized name must never pass arbitrary environment text to the child.
fn runtime_option(name: &str, value: &str) -> Option<String> {
    let canonical = match name {
        "RABBITHOLE_JIT" => match value.to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" => "off",
            _ => "on",
        },
        "RABBITHOLE_JIT_THRESHOLD" => return value.parse::<u32>().ok().map(|n| n.to_string()),
        "RH_WASM_JIT" => if value == "0" { "0" } else { "1" },
        "RH_GC_STRESS" => match value {
            "inc" | "incremental" | "2" => "inc",
            _ => "full",
        },
        _ => return None,
    };
    Some(canonical.to_owned())
}

fn environment(cmd: &Command, pipe: HANDLE) -> io::Result<(Vec<u16>, Vec<u16>)> {
    let mut root = vec![0u16; 32768];
    // SAFETY: writable buffer, including space for a terminator.
    let len = unsafe { GetSystemWindowsDirectoryW(root.as_mut_ptr(), root.len() as u32) } as usize;
    if len == 0 || len >= root.len() {
        return Err(io::Error::last_os_error());
    }
    root.truncate(len + 1);
    // Do not leak credentials, proxy settings or browser profile paths to the child.
    let mut vars = std::collections::BTreeMap::new();
    vars.insert(PIPE_ENV.to_owned(), (pipe as usize).to_string());
    for name in ["RABBITHOLE_JIT", "RABBITHOLE_JIT_THRESHOLD", "RH_WASM_JIT", "RH_GC_STRESS"] {
        if let Some(value) = std::env::var(name).ok().and_then(|value| runtime_option(name, &value)) {
            vars.insert(name.to_owned(), value);
        }
    }
    for (name, enabled) in [("RH_AUTOPLAY", "1"), ("RH_VIDEO_CODECS", "all")] {
        if std::env::var(name).as_deref() == Ok(enabled) {
            vars.insert(name.to_owned(), enabled.to_owned());
        }
    }
    // An all-features build alone must not opt sites into the experiment.
    #[cfg(feature = "lab-h264")]
    if std::env::var("RH_H264_LAB").as_deref() == Ok("1") {
        vars.insert("RH_H264_LAB".to_owned(), "1".to_owned());
    }
    if cfg!(test) {
        for (key, value) in cmd.get_envs() {
            if let (Some(key), Some(value)) = (key.to_str(), value.and_then(|v| v.to_str())) {
                if key.starts_with("RH_IPC_TEST_") && !key.contains(['=', '\0']) && !value.contains('\0') {
                    vars.insert(key.to_owned(), value.to_owned());
                }
            }
        }
    }
    // AppContainer startup requires LOCALAPPDATA even for a renderer
    // without file grants. Keep the environment sorted and allowlisted.
    let local = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()).ok_or_else(denied)?;
    let mut block: Vec<u16> = "LOCALAPPDATA=".encode_utf16().collect();
    block.extend(local.encode_wide());
    block.push(0);
    for (name, value) in vars {
        block.extend(format!("{name}={value}\0").encode_utf16());
    }
    block.extend("SystemRoot=".encode_utf16());
    block.extend_from_slice(&root);
    block.push(0);
    Ok((block, root))
}

pub fn spawn_with_channel(cmd: Command, child_end: OwnedHandle) -> io::Result<Child> {
    spawn(cmd, child_end, Role::renderer())
}

pub(super) fn spawn_parser(cmd: Command, child_end: OwnedHandle) -> io::Result<Child> {
    spawn(cmd, child_end, Role::ScriptParser)
}

fn spawn(cmd: Command, child_end: OwnedHandle, role: Role) -> io::Result<Child> {
    let image = std::env::current_exe()?;
    if cmd.get_program() != image.as_os_str() {
        return Err(denied());
    }
    let exe: Vec<_> = image.as_os_str().encode_wide().chain([0]).collect();
    let mut line = vec![b'"' as u16];
    line.extend_from_slice(&exe[..exe.len() - 1]);
    line.push(b'"' as u16);
    for arg in cmd.get_args() {
        let arg = arg.to_str().ok_or_else(denied)?;
        if !arg.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_:=".contains(&c)) {
            return Err(denied());
        }
        line.push(b' ' as u16);
        line.extend(arg.encode_utf16());
    }
    line.push(0);

    let token = restricted_token()?;
    let (profile, sid) = Profile::create()?;
    let job = create_job(role)?;
    let job_handle = job.as_raw_handle();
    let caps = SECURITY_CAPABILITIES { AppContainerSid: sid.0, ..Default::default() };
    let mitigation = role.mitigations();
    let lpac = PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT;
    let children = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;

    // SAFETY: DuplicateHandle returns an independent handle. The original
    // remains non-inheritable. Keep the inheritable duplicate only until launch.
    let pipe = unsafe {
        let here = GetCurrentProcess();
        let mut dup = null_mut();
        checked(DuplicateHandle(here, child_end.as_raw_handle(), here, &mut dup, 0, 1, DUPLICATE_SAME_ACCESS))?;
        OwnedHandle::from_raw_handle(dup)
    };
    let pipe_handle = pipe.as_raw_handle();
    let (env, cwd) = environment(&cmd, pipe_handle)?;

    // SAFETY: all six attribute values live at stable addresses until after
    // DeleteProcThreadAttributeList. The buffer is pointer-aligned. The job
    // list assigns the renderer to the job as part of process creation, so a
    // browser crash cannot leave an unattached suspended child behind.
    let (process, thread, pid) = unsafe {
        let mut bytes = 0;
        InitializeProcThreadAttributeList(null_mut(), 6, 0, &mut bytes);
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let ptr = storage.as_mut_ptr().cast();
        checked(InitializeProcThreadAttributeList(ptr, 6, 0, &mut bytes))?;
        let _attributes = Attributes(storage);
        macro_rules! attribute {
            ($key:ident, $value:ident) => {
                checked(UpdateProcThreadAttribute(
                    ptr,
                    0,
                    $key as usize,
                    (&raw const $value).cast(),
                    size_of_val(&$value),
                    null_mut(),
                    null(),
                ))?
            };
        }
        attribute!(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, caps);
        attribute!(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, pipe_handle);
        attribute!(PROC_THREAD_ATTRIBUTE_JOB_LIST, job_handle);
        attribute!(PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, lpac);
        attribute!(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, mitigation);
        attribute!(PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, children);

        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of_val(&startup) as u32;
        startup.lpAttributeList = ptr;
        let mut info = PROCESS_INFORMATION::default();
        // A hidden console still needs console initialization, which fails
        // under the one-process job and Win32k lockdown. IPC uses only the pipe.
        let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT;
        checked(CreateProcessAsUserW(
            token.as_raw_handle(),
            exe.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            flags,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            (&raw const startup).cast(),
            &mut info,
        ))?;
        (OwnedHandle::from_raw_handle(info.hProcess), OwnedHandle::from_raw_handle(info.hThread), info.dwProcessId)
    };
    drop(pipe);
    drop(child_end);
    let child = Child { process, pid, _job: job, _profile: profile };
    verify(child.process.as_raw_handle(), job_handle, role).and_then(|_| {
        // SAFETY: the primary thread was created suspended exactly once.
        match unsafe { ResumeThread(thread.as_raw_handle()) } {
            1 => Ok(()),
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Err(denied()),
        }
    })?;
    Ok(child)
}

pub fn channel_from_inherited_fd() -> io::Result<Channel> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::SeqCst) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    check_sandbox()?;
    let raw = std::env::var(PIPE_ENV).ok().and_then(|s| s.parse::<usize>().ok()).ok_or_else(denied)? as HANDLE;
    // SAFETY: the trusted browser transmitted one inheritable client pipe.
    // Validate its type and flags before taking unique ownership. Only the
    // browser sends handles, using DuplicateHandle into this process.
    unsafe {
        let mut flags = 0;
        checked(GetHandleInformation(raw, &mut flags))?;
        if flags & HANDLE_FLAG_INHERIT == 0 {
            return Err(denied());
        }
        let mut mode = 0;
        checked(GetNamedPipeInfo(raw, &mut mode, null_mut(), null_mut(), null_mut()))?;
        if mode & PIPE_SERVER_END != 0 {
            return Err(denied());
        }
        checked(SetHandleInformation(raw, HANDLE_FLAG_INHERIT, 0))?;
        Channel::from_owned_handle(OwnedHandle::from_raw_handle(raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;
    use windows_sys::Win32::Networking::WinSock::{
        socket, WSACleanup, WSAGetLastError, WSAStartup, AF_INET, INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, WSADATA, WSANOTINITIALISED,
        WSASYSCALLFAILURE,
    };

    // std::net panics if Winsock initialization itself is blocked in
    // the LPAC. Check the same provider outside and inside the sandbox.
    fn winsock_status() -> i32 {
        let mut data = WSADATA::default();
        // SAFETY: writable WSADATA and one cleanup per successful startup.
        unsafe {
            let status = WSAStartup(0x0202, &mut data);
            if status == 0 {
                assert_eq!(WSACleanup(), 0);
            }
            status
        }
    }

    // Use CreateProcessW directly. A failure to duplicate standard streams
    // inside std::process::Command would otherwise look like a sandbox denial.
    fn start_shell(shell: &std::ffi::OsStr) -> io::Result<()> {
        let path: Vec<_> = shell.encode_wide().chain([0]).collect();
        let mut line: Vec<_> = "cmd.exe /d /c exit 0\0".encode_utf16().collect();
        let mut startup = STARTUPINFOW::default();
        startup.cb = size_of_val(&startup) as u32;
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: explicit executable, writable command line, no inherited handles.
        unsafe {
            checked(CreateProcessW(
                path.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_NO_WINDOW,
                null(),
                null(),
                &startup,
                &mut info,
            ))?;
            let process = OwnedHandle::from_raw_handle(info.hProcess);
            let _thread = OwnedHandle::from_raw_handle(info.hThread);
            assert_eq!(WaitForSingleObject(process.as_raw_handle(), 5_000), WAIT_OBJECT_0);
        }
        Ok(())
    }

    #[test]
    fn renderer_loading_requires_enforcement_and_both_off_switches_disable_code_generation() {
        assert!(restricted_loading(1, 1, 7));
        assert!(!restricted_loading(0, 1, 7));
        assert!(!restricted_loading(1, 0, 7));
        for bits in 0..7 {
            assert!(!restricted_loading(1, 1, bits | 0b11000));
        }
        let dynamic = 1u64 << 36;
        for (js, wasm) in [(None, None), (Some("off"), None), (None, Some("0")),
            (Some("off"), Some("1")), (Some("on"), Some("0"))] {
            assert_eq!(Role::for_options(js, wasm).mitigations() & dynamic, 0);
        }
        assert_eq!(Role::for_options(Some("FALSE"), Some("0")).mitigations(), Role::Renderer.mitigations() | dynamic);
        assert_eq!(Role::ScriptParser.mitigations(), Role::Interpreter.mitigations());
    }

    #[test]
    fn parser_job_requires_a_memory_ceiling_and_no_dynamic_code_exceptions() {
        let parser = Role::ScriptParser;
        let mut limits = parser.limits();
        assert!(parser.accepts_job(&limits));
        assert!(!parser.accepts_job(&Role::Renderer.limits()));
        limits.ProcessMemoryLimit += 1;
        assert!(!parser.accepts_job(&limits));
        limits.ProcessMemoryLimit = 0;
        assert!(!parser.accepts_job(&limits));
        limits.ProcessMemoryLimit = PARSER_MEMORY;
        limits.BasicLimitInformation.LimitFlags &= !JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        assert!(!parser.accepts_job(&limits));
        assert!(locked_dynamic_code(1));
        for flag in [0, 3, 5, 7, 8] {
            assert!(!locked_dynamic_code(flag));
        }
    }

    #[test]
    fn renderer_receives_only_canonical_engine_options() {
        for (name, value, expected) in [
            ("RABBITHOLE_JIT", "FALSE", "off"),
            ("RABBITHOLE_JIT", "unrelated text", "on"),
            ("RABBITHOLE_JIT_THRESHOLD", "0004", "4"),
            ("RH_WASM_JIT", "0", "0"),
            ("RH_WASM_JIT", "1", "1"),
            ("RH_WASM_JIT", "unrelated text", "1"),
            ("RH_GC_STRESS", "incremental", "inc"),
            ("RH_GC_STRESS", "unrelated text", "full"),
        ] {
            assert_eq!(runtime_option(name, value).as_deref(), Some(expected));
        }
        assert!(runtime_option("RABBITHOLE_JIT_THRESHOLD", "4294967296").is_none());
        assert!(runtime_option("RABBITHOLE_JIT_THRESHOLD", "4=extra").is_none());
        assert!(runtime_option("RABBITHOLE_PROFILE", "1").is_none());
    }

    #[test]
    fn renderer_environment_is_minimal_and_terminated() {
        let mut cmd = Command::new("unused");
        cmd.env("RABBITHOLE_PROFILE", "not-for-renderers").env("HTTP_PROXY", "not-for-renderers");
        let (block, root) = environment(&cmd, null_mut()).unwrap();
        assert_eq!(&block[block.len() - 2..], &[0, 0]);
        let text = String::from_utf16_lossy(&block);
        let keys: Vec<_> = text.split_terminator('\0').filter(|v| !v.is_empty()).map(|pair| pair.split_once('=').unwrap().0).collect();
        assert_eq!(keys.first().copied(), Some("LOCALAPPDATA"));
        assert_eq!(keys.last().copied(), Some("SystemRoot"));
        assert!(keys.contains(&PIPE_ENV));
        let wasm = std::env::var("RH_WASM_JIT").ok().map(|flag| if flag == "0" { "0" } else { "1" });
        assert_eq!(text.split_terminator('\0').find_map(|s| s.strip_prefix("RH_WASM_JIT=")), wasm);
        let lab = cfg!(feature = "lab-h264") && std::env::var("RH_H264_LAB").as_deref() == Ok("1");
        assert_eq!(keys.contains(&"RH_H264_LAB"), lab);
        assert!(keys.iter().all(|k| matches!(
            *k,
            "LOCALAPPDATA" | "SystemRoot" | PIPE_ENV | "RABBITHOLE_JIT" | "RABBITHOLE_JIT_THRESHOLD" | "RH_GC_STRESS" | "RH_WASM_JIT"
                | "RH_AUTOPLAY" | "RH_VIDEO_CODECS" | "RH_H264_LAB"
        )));
        assert!(!text.contains("not-for-renderers"));
        assert_eq!(root.last(), Some(&0));
    }

    #[test]
    fn stalled_renderer_entry() {
        if std::env::var_os("RH_IPC_TEST_STALL").is_none() {
            return;
        }
        let channel = channel_from_inherited_fd().expect("renderer pipe and sandbox");
        channel.send(1, b"ready", &[]).unwrap();
        loop {
            std::thread::park();
        }
    }

    #[test]
    fn dropping_a_stalled_renderer_waits_for_termination() {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        let (_, module) = module_path!().split_once("::").unwrap();
        let entry = format!("{module}::stalled_renderer_entry");
        cmd.args(["--exact", &entry, "--nocapture", "--test-threads=1"]).env("RH_IPC_TEST_STALL", "1");
        let (channel, end) = Channel::pair_for_child().unwrap();
        let child = spawn_with_channel(cmd, end).unwrap();
        let process = child.as_handle().try_clone_to_owned().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(channel.recv());
        });
        let ready = rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap().unwrap();
        assert_eq!(ready.payload, b"ready");
        assert!(child.wait_timeout(Duration::ZERO).unwrap().is_none());
        drop(child);
        // SAFETY: this is a duplicate of the handle for the child we created.
        assert_eq!(unsafe { WaitForSingleObject(process.as_raw_handle(), 0) }, WAIT_OBJECT_0);
    }

    #[test]
    fn sandbox_entry() {
        let Ok(file) = std::env::var("RH_IPC_TEST_FILE") else { return };
        let _channel = channel_from_inherited_fd().expect("renderer pipe and sandbox");
        assert!(check_parser_sandbox().is_err(), "regular renderer accepted as a syntax checker");
        // Exercise the operating system source after verifying this process's
        // LPAC and job. Boolean assertions never print either sample.
        let mut first = [0u8; 32];
        let mut second = [0u8; 32];
        rabbithole_sandbox::random_bytes(&mut first).expect("renderer random source");
        rabbithole_sandbox::random_bytes(&mut second).expect("second renderer random read");
        assert!(first != [0; 32] && second != [0; 32], "empty random sample");
        assert!(first != second, "repeated random sample");
        let addr = std::env::var("RH_IPC_TEST_ADDR").unwrap().parse().unwrap();
        let cmd = std::env::var("RH_IPC_TEST_CMD").unwrap();
        assert_eq!(File::open(file).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        match winsock_status() {
            0 => assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_err()),
            WSASYSCALLFAILURE => {
                // Initialization failed before connect. Also require that
                // the native API cannot create a usable TCP socket.
                // SAFETY: integer parameters only, and no handle on failure.
                unsafe {
                    let sock = socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP);
                    let err = WSAGetLastError();
                    assert_eq!(sock, INVALID_SOCKET);
                    assert_eq!(err, WSANOTINITIALISED);
                }
            }
            status => panic!("unexpected Winsock initialization error {status}"),
        }
        let code = start_shell(cmd.as_ref()).unwrap_err().raw_os_error().unwrap() as u32;
        assert!(matches!(code, ERROR_ACCESS_DENIED | ERROR_CHILD_PROCESS_BLOCKED | ERROR_ACCESS_DISABLED_BY_POLICY), "Win32 error {code}");
        // Normal libtest success (including no tests matched) is not evidence.
        std::process::exit(73);
    }

    #[test]
    fn renderer_denied_profile_file_network_and_child_process() {
        assert!(check_sandbox().is_err());
        assert_eq!(winsock_status(), 0);
        let addr_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = addr_listener.local_addr().unwrap();
        drop(TcpStream::connect(addr).unwrap());
        drop(addr_listener.accept().unwrap());
        let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        start_shell(shell.as_os_str()).unwrap();
        let path = std::env::temp_dir().join(format!("rh-renderer-private-test-{}", std::process::id()));
        let _probe = File::create_new(&path).unwrap();
        drop(File::open(&path).unwrap());
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        let (_, module) = module_path!().split_once("::").unwrap();
        let entry = format!("{module}::sandbox_entry");
        cmd.args(["--exact", &entry, "--nocapture", "--test-threads=1"])
            .env("RH_IPC_TEST_FILE", &path)
            .env("RH_IPC_TEST_CMD", shell)
            .env("RH_IPC_TEST_ADDR", addr.to_string());
        let (_channel, end) = Channel::pair_for_child().unwrap();
        let status = spawn_with_channel(cmd, end).and_then(|child| child.poll(30_000));
        drop(_probe);
        std::fs::remove_file(path).unwrap();
        assert_eq!(status.unwrap().expect("renderer timed out").code(), Some(73));
        addr_listener.set_nonblocking(true).unwrap();
        assert_eq!(addr_listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
}
