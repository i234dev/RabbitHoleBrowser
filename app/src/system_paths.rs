//! Where the browser finds the programs of the operating system. On Windows
//! they come from the system's own directories, whatever the folder of the
//! executable, the current directory or `PATH` hold.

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

    use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW};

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

        #[test]
        fn programs_have_full_paths_in_the_windows_directory() {
            for path in [system_program("rundll32.exe").unwrap(), windows_program("explorer.exe").unwrap()] {
                assert!(path.is_absolute() && path.is_file(), "{path:?}");
                assert!(path.starts_with(directory(GetSystemWindowsDirectoryW).unwrap()), "{path:?}");
            }
        }
    }
}
