//! Where the browser finds the libraries and programs of the operating
//! system. On Windows both come from the system's own directories, whatever
//! the folder of the executable, the current directory or `PATH` hold.

#[cfg(windows)]
pub use windows::*;

/// The full path of a program of the Windows system directory.
#[cfg(not(windows))]
pub fn system_program(_name: &str) -> std::io::Result<std::path::PathBuf> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use windows_sys::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW};

    /// Load libraries named without a path from the system directory only.
    /// Called first in `main`: the delay-loaded GUI libraries, the ones the
    /// windowing code asks for by name and what those load in turn follow it.
    /// The image's own imports have the same rule from the linker (`build.rs`).
    pub fn load_libraries_from_the_system_only() -> io::Result<()> {
        // SAFETY: changes only the default search flags of this process.
        if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Say in a message box why the program does not start. The rule above is
    /// not in force, so the system shows the box (a service notification) and
    /// this process loads no library to draw it.
    pub fn show_start_failure(text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_SERVICE_NOTIFICATION};
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        // SAFETY: terminated texts, and no owner window.
        unsafe { MessageBoxW(std::ptr::null_mut(), wide(text).as_ptr(), wide("RabbitHole").as_ptr(), MB_ICONERROR | MB_SERVICE_NOTIFICATION) };
    }

    fn directory(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> io::Result<PathBuf> {
        let mut path = vec![0u16; 32768];
        // SAFETY: writable buffer of the stated length.
        let len = unsafe { get(path.as_mut_ptr(), path.len() as u32) } as usize;
        if len == 0 || len >= path.len() {
            return Err(io::Error::last_os_error());
        }
        Ok(OsString::from_wide(&path[..len]).into())
    }

    /// The full path of a program of the system directory (`rundll32.exe`).
    pub fn system_program(name: &str) -> io::Result<PathBuf> {
        Ok(directory(GetSystemDirectoryW)?.join(name))
    }

    /// The full path of a program of the Windows directory (`explorer.exe`).
    pub fn windows_program(name: &str) -> io::Result<PathBuf> {
        Ok(directory(GetSystemWindowsDirectoryW)?.join(name))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::windows::ffi::OsStrExt;
        use std::path::Path;
        use windows_sys::Win32::Foundation::HMODULE;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, LoadLibraryW, SetDllDirectoryW};

        const CHILD: &str = "RH_TEST_LIBRARY_DIRECTORY";

        fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
            s.as_ref().encode_wide().chain(Some(0)).collect()
        }

        fn load(name: &str) -> HMODULE {
            // SAFETY: a terminated name; the modules stay loaded.
            unsafe { LoadLibraryW(wide(name).as_ptr()) }
        }

        fn below_the_system(path: &Path) -> bool {
            let lower = |p: &Path| p.to_string_lossy().to_lowercase();
            lower(path).starts_with(&format!("{}\\", lower(&directory(GetSystemDirectoryW).unwrap())))
        }

        #[test]
        fn programs_have_full_paths_in_the_windows_directory() {
            for path in [system_program("rundll32.exe").unwrap(), windows_program("explorer.exe").unwrap()] {
                assert!(path.is_absolute() && path.is_file(), "{path:?}");
                assert!(path.starts_with(directory(GetSystemWindowsDirectoryW).unwrap()), "{path:?}");
            }
        }

        /// The rule holds for the whole process, so a copy of this test
        /// program applies it: a directory added to the search serves a
        /// library before the rule and not after it.
        #[test]
        fn libraries_named_without_a_path_come_from_the_system_directory() {
            if let Some(extra) = std::env::var_os(CHILD) {
                // SAFETY: a terminated path, before any other thread loads libraries.
                assert_ne!(unsafe { SetDllDirectoryW(wide(extra).as_ptr()) }, 0);
                assert!(!load("rh-library-one.dll").is_null(), "{}", io::Error::last_os_error());
                load_libraries_from_the_system_only().unwrap();
                assert!(load("rh-library-two.dll").is_null());
                let module = load("version.dll");
                assert!(!module.is_null(), "{}", io::Error::last_os_error());
                let mut path = vec![0u16; 32768];
                // SAFETY: a loaded module and a writable buffer of the stated length.
                let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
                let path = PathBuf::from(OsString::from_wide(&path[..len]));
                assert!(below_the_system(&path), "{path:?}");
                println!("library rule checked");
                return;
            }
            let dir = std::env::temp_dir().join(format!("rh-libraries-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            for name in ["rh-library-one.dll", "rh-library-two.dll"] {
                std::fs::copy(system_program("version.dll").unwrap(), dir.join(name)).unwrap();
            }
            let name = format!("{}::libraries_named_without_a_path_come_from_the_system_directory", module_path!().split_once("::").unwrap().1);
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture", "--test-threads=1"]).env(CHILD, &dir).output().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("library rule checked"), "{text}\n{}", String::from_utf8_lossy(&out.stderr));
        }
    }
}
