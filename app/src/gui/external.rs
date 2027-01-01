//! Sending a page or link to the system's default browser.
//!
//! Only `http` and `https` addresses are ever handed to another program, and
//! the address is always exactly one argument of a directly spawned process
//! (never parsed by a shell). The pure parts are unit tested.

use std::ffi::OsString;
use std::path::Path;

use rabbithole_engine::net::Url;

/// The address to hand to another browser: `Some` only for `http`/`https`
/// URLs with a host. Everything else (internal pages, `file:`, `data:`,
/// `javascript:`, ...) is refused.
pub fn external_url(url: &str) -> Option<String> {
    let u = Url::parse(url)?;
    if !u.is_http() || !u.has_host || u.host.is_empty() {
        return None;
    }
    let s = u.to_string();
    // Defence in depth: the serializer percent-encodes these already.
    if s.chars().any(|c| c.is_ascii_control() || c == ' ' || c == '"') {
        return None;
    }
    Some(s)
}

/// The platforms with a different way to open an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
    Windows,
}

impl Os {
    /// The platform this binary runs on.
    pub fn current() -> Os {
        if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        }
    }
}

/// The program and arguments that open `url` in the default browser. The URL
/// is a single argument. On Windows this is `rundll32 url.dll,FileProtocolHandler`
/// rather than `cmd /c start`, because `cmd` would re-parse `&`, `|` and `^`
/// in the address; the Rust runtime quotes the argument for `rundll32`, which
/// hands it to the shell association without any further parsing.
/// The program of Windows is named by its full path in the system directory.
pub fn opener_command(os: Os, url: &str) -> Result<(OsString, Vec<OsString>), String> {
    Ok(match os {
        Os::Linux => ("xdg-open".into(), vec![url.into()]),
        Os::MacOs => ("open".into(), vec![url.into()]),
        Os::Windows => {
            let program = crate::system_paths::system_program("rundll32.exe").map_err(|e| format!("Could not find rundll32: {e}"))?;
            (program.into(), vec!["url.dll,FileProtocolHandler".into(), url.into()])
        }
    })
}

/// Spawn `program` with `args` (no shell) and reap it on a detached thread.
pub fn launch(program: &OsString, args: &[OsString]) -> Result<(), String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {}: {e}", program.to_string_lossy()))?;
    let _ = std::thread::Builder::new().name("opener-wait".into()).spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Open `url` (already checked with [`external_url`]) in the default browser.
pub fn open_in_default_browser(url: &str) -> Result<(), String> {
    let (program, args) = opener_command(Os::current(), url)?;
    launch(&program, &args)
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The first token of a command line, quotes stripped.
fn first_token(cmd: &str) -> String {
    let cmd = cmd.trim_start();
    if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next().unwrap_or("").to_string()
    } else {
        cmd.split_whitespace().next().unwrap_or("").to_string()
    }
}

/// Whether the program path `prog` is this executable (same path or same file name).
fn is_our_program(prog: &str, exe: &Path) -> bool {
    if prog.is_empty() {
        return false;
    }
    let p = Path::new(prog);
    if p == exe {
        return true;
    }
    // Windows paths use both separators and are case-insensitive.
    let name = prog.rsplit(['/', '\\']).next().unwrap_or("");
    match exe.file_name().and_then(|n| n.to_str()) {
        Some(ours) => !name.is_empty() && name.eq_ignore_ascii_case(ours),
        None => false,
    }
}

/// Whether a `.desktop` entry named `desktop_id` with these `contents` starts
/// this program: its id mentions RabbitHole, or its `Exec=` program is our
/// executable (same path or same file name).
pub fn desktop_entry_is_us(contents: &str, desktop_id: &str, exe: &Path) -> bool {
    if desktop_id.to_ascii_lowercase().contains("rabbithole") {
        return true;
    }
    for line in contents.lines() {
        if let Some(exec) = line.trim().strip_prefix("Exec=") {
            return is_our_program(&first_token(exec), exe);
        }
    }
    false
}

/// Whether the registered https handler (ProgId and its open command) is us.
pub fn reg_handler_is_us(prog_id: &str, command: &str, exe: &Path) -> bool {
    prog_id.to_ascii_lowercase().contains("rabbithole") || is_our_program(&first_token(command), exe)
}

/// Whether RabbitHole is the system's default web browser; `None` when that
/// cannot be told. macOS always answers `None`: RabbitHole ships no app bundle
/// declaring `http` URL types, so it cannot be registered as the handler.
pub fn rabbithole_is_default() -> Option<bool> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(target_os = "windows")]
    {
        windows_is_default(&exe)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = exe;
        None
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        linux_is_default(&exe)
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn linux_is_default(exe: &Path) -> Option<bool> {
    let out = std::process::Command::new("xdg-settings").args(["get", "default-web-browser"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if id.is_empty() {
        return None;
    }
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(h) => dirs.push(std::path::PathBuf::from(h)),
        None => {
            if let Some(h) = dirs::home_dir() {
                dirs.push(h.join(".local/share"));
            }
        }
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(data_dirs.split(':').filter(|d| !d.is_empty()).map(std::path::PathBuf::from));
    for d in dirs {
        if let Ok(contents) = std::fs::read_to_string(d.join("applications").join(&id)) {
            return Some(desktop_entry_is_us(&contents, &id, exe));
        }
    }
    // The entry could not be found: judge by its id alone.
    Some(desktop_entry_is_us("", &id, exe))
}

#[cfg(target_os = "windows")]
fn windows_is_default(exe: &Path) -> Option<bool> {
    use windows_sys::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER};
    let prog_id = registry_text(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice", "ProgId")?;
    let command = registry_text(HKEY_CLASSES_ROOT, &format!(r"{prog_id}\shell\open\command"), "").unwrap_or_default();
    Some(reg_handler_is_us(&prog_id, &command, exe))
}

/// A text value of the registry (the key's default value for an empty
/// `name`), with its environment variables expanded; `None` without one.
#[cfg(target_os = "windows")]
fn registry_text(root: windows_sys::Win32::System::Registry::HKEY, key: &str, name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (key, name) = (wide(key), wide(name));
    let mut data = vec![0u16; 32768];
    let mut size = (data.len() * 2) as u32;
    // SAFETY: terminated names and a writable buffer of `size` bytes.
    let status = unsafe { RegGetValueW(root, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut size) };
    if status != 0 {
        return None;
    }
    let text = &data[..data.iter().position(|c| *c == 0)?];
    (!text.is_empty()).then(|| String::from_utf16_lossy(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_http_and_https() {
        assert_eq!(external_url("http://example.com/").as_deref(), Some("http://example.com/"));
        assert_eq!(external_url("https://example.com:8443/a/b?x=1&y=2#frag").as_deref(), Some("https://example.com:8443/a/b?x=1&y=2#frag"));
        assert_eq!(external_url("https://user:pw@example.com/").as_deref(), Some("https://user:pw@example.com/"));
        let idn = external_url("https://bücher.example/").unwrap();
        assert!(idn.starts_with("https://xn--"), "{idn}");
        assert_eq!(external_url("https://example.com/a b").as_deref(), Some("https://example.com/a%20b"));
    }

    #[test]
    fn rejects_everything_else() {
        for bad in [
            "about:blank",
            "about:home",
            "rabbithole://settings",
            "file:///etc/passwd",
            "data:text/html,x",
            "javascript:alert(1)",
            "blob:https://example.com/uuid",
            "view-source:http://example.com/",
            "mailto:a@example.com",
            "",
            "not a url",
            "http://",
        ] {
            assert_eq!(external_url(bad), None, "{bad}");
        }
    }

    const NASTY: &str = "http://127.0.0.1/a?x=1;touch%20PWNED&y=$(id)|`id`'z";

    #[test]
    fn opener_commands() {
        let url = external_url(NASTY).unwrap();
        assert_eq!(opener_command(Os::Linux, &url).unwrap(), ("xdg-open".into(), vec![url.clone().into()]));
        assert_eq!(opener_command(Os::MacOs, &url).unwrap(), ("open".into(), vec![url.clone().into()]));
        #[cfg(windows)]
        {
            let (program, args) = opener_command(Os::Windows, &url).unwrap();
            assert_eq!(args, ["url.dll,FileProtocolHandler".into(), OsString::from(&url)]);
            assert_eq!(Path::new(&program), crate::system_paths::system_program("rundll32.exe").unwrap());
            assert!(Path::new(&program).is_absolute());
        }
        // Metacharacters survive serialization untouched, as one argument.
        for c in [";", "&", "|", "$(id)", "`id`"] {
            assert!(url.contains(c), "{c} in {url}");
        }
    }

    #[test]
    fn desktop_entries() {
        let exe = Path::new("/opt/rh/rabbithole");
        assert!(desktop_entry_is_us("[Desktop Entry]\nExec=other %u\n", "rabbithole.desktop", exe));
        assert!(desktop_entry_is_us("[Desktop Entry]\nExec=\"/opt/rh/rabbithole\" %u\n", "x.desktop", exe));
        assert!(desktop_entry_is_us("[Desktop Entry]\nExec=/usr/bin/rabbithole --new %U\n", "x.desktop", exe));
        assert!(!desktop_entry_is_us("[Desktop Entry]\nExec=/usr/bin/other-browser %U\n", "other.desktop", exe));
        assert!(!desktop_entry_is_us("garbage", "other.desktop", exe));
        assert!(!desktop_entry_is_us("", "other.desktop", exe));
    }

    #[test]
    fn registered_handlers() {
        let data = "\"C:\\Program Files\\Other Browser\\other.exe\" -- \"%1\"";
        let exe = Path::new("C:\\Apps\\rabbithole.exe");
        assert!(reg_handler_is_us("RabbitHoleURL", "", exe));
        assert!(reg_handler_is_us("X", "\"C:\\Apps\\rabbithole.exe\" \"%1\"", exe));
        assert!(!reg_handler_is_us("ChromeHTML", data, exe));
        assert!(!reg_handler_is_us("ChromeHTML", "", exe));
    }

    #[cfg(windows)]
    #[test]
    fn registry_text_reads_named_and_default_values() {
        use windows_sys::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE};
        let version = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let root = registry_text(HKEY_LOCAL_MACHINE, version, "SystemRoot").unwrap();
        assert!(Path::new(&root).is_dir(), "{root}");
        assert!(registry_text(HKEY_CLASSES_ROOT, r"exefile\shell\open\command", "").unwrap().starts_with("\"%1\""));
        assert_eq!(registry_text(HKEY_LOCAL_MACHINE, version, "No such value"), None);
        assert_eq!(registry_text(HKEY_LOCAL_MACHINE, r"SOFTWARE\No such key", ""), None);
    }

    #[cfg(unix)]
    #[test]
    fn launch_passes_one_argument_without_a_shell() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rh-external-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-opener.sh");
        let log = dir.join("args.txt");
        let body = format!("#!/bin/sh\nprintf '%s\\n' \"$#\" > '{0}.tmp'\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{0}.tmp'; done\nmv '{0}.tmp' '{0}'\n", log.display());
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let url = external_url(&format!("http://127.0.0.1/a?x=1;touch%20{}/PWNED&y=$(id)", dir.display())).unwrap();
        launch(&script.clone().into_os_string(), &[OsString::from(&url)]).unwrap();
        let mut got = None;
        for _ in 0..200 {
            if let Ok(s) = std::fs::read_to_string(&log) {
                got = Some(s);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let got = got.expect("the fake opener ran");
        assert_eq!(got, format!("1\n{url}\n"));
        assert!(!dir.join("PWNED").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
