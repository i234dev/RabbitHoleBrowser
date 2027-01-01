//! The browser process takes its libraries from the system directories.
#![cfg(windows)]

use std::collections::BTreeMap;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::ProcessStatus::{K32EnumProcessModulesEx, K32GetModuleFileNameExW, LIST_MODULES_ALL};

#[path = "support/scratch.rs"]
mod scratch;

struct Browser(Child);

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The paths of the modules a process has loaded, in lower case.
fn modules(process: &Child) -> Vec<String> {
    let process = process.as_raw_handle();
    let mut list = vec![std::ptr::null_mut(); 1024];
    let mut bytes = 0;
    // SAFETY: an open process and a writable list of the stated size.
    if unsafe { K32EnumProcessModulesEx(process, list.as_mut_ptr(), (list.len() * size_of::<usize>()) as u32, &mut bytes, LIST_MODULES_ALL) } == 0 {
        return Vec::new();
    }
    list.truncate(bytes as usize / size_of::<usize>());
    list.into_iter()
        .map(|module| {
            let mut path = vec![0u16; 32768];
            // SAFETY: a module of that process and a writable buffer of the stated length.
            let len = unsafe { K32GetModuleFileNameExW(process, module, path.as_mut_ptr(), path.len() as u32) } as usize;
            String::from_utf16_lossy(&path[..len]).to_lowercase()
        })
        .collect()
}

#[test]
fn a_browser_with_a_window_loads_only_installed_libraries() {
    let dir = scratch::scratch_dir("libraries");
    let browser = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("about:home")
        .current_dir(&dir.0)
        .env("RABBITHOLE_PROFILE", dir.0.join("profile"))
        .env("RH_HOST_RESOLVER_RULES", "MAP * 0.0.0.0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut browser = Browser(browser);
    let deadline = Instant::now() + Duration::from_secs(60);
    let loaded = loop {
        assert!(browser.0.try_wait().unwrap().is_none(), "the browser ended");
        let loaded = modules(&browser.0);
        // Both load on first use, when the window appears.
        if ["uxtheme.dll", "dwmapi.dll"].iter().all(|name| loaded.iter().any(|path| path.ends_with(name))) {
            break loaded;
        }
        assert!(Instant::now() < deadline, "no window libraries in {loaded:#?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    // Security and accessibility products add theirs from `Program Files`.
    let installed: Vec<String> = ["SystemRoot", "ProgramFiles", "ProgramData"].iter().filter_map(|name| std::env::var(name).ok()).map(|dir| dir.to_lowercase() + "\\").collect();
    let other: Vec<_> = loaded.iter().filter(|path| !path.ends_with("\\rabbithole.exe") && !installed.iter().any(|dir| path.starts_with(dir))).collect();
    assert!(other.is_empty(), "{other:#?}");
}

/// The executable, by address once loaded.
struct Image {
    bytes: Vec<u8>,
    sections: BTreeMap<usize, usize>,
    directories: usize,
}

impl Image {
    fn open() -> Image {
        let bytes = std::fs::read(PathBuf::from(env!("CARGO_BIN_EXE_rabbithole"))).unwrap();
        let mut image = Image { bytes, sections: BTreeMap::new(), directories: 0 };
        let header = image.word(60) + 24;
        assert_eq!(image.half(header), 0x20b, "a 64-bit image");
        image.directories = header + 112;
        let sections = header + image.half(header - 4);
        image.sections = (0..image.half(header - 18)).map(|i| sections + i * 40).map(|at| (image.word(at + 12), image.word(at + 20))).collect();
        image
    }

    fn half(&self, at: usize) -> usize {
        u16::from_le_bytes(self.bytes[at..at + 2].try_into().unwrap()) as usize
    }

    fn word(&self, at: usize) -> usize {
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap()) as usize
    }

    /// Where the file holds what is loaded at `address`.
    fn at(&self, address: usize) -> usize {
        let (start, file) = self.sections.range(..=address).next_back().unwrap();
        address - start + file
    }

    fn directory(&self, index: usize) -> usize {
        self.at(self.word(self.directories + index * 8))
    }
}

/// The load configuration of the executable names the system directory for
/// its own imports (`/DEPENDENTLOADFLAG`, `LOAD_LIBRARY_SEARCH_SYSTEM32`).
#[test]
fn the_executable_asks_for_its_imports_from_the_system_directory() {
    let image = Image::open();
    assert_eq!(image.half(image.directory(10) + 0x4e), 0x800);
}

/// Libraries that load others while the program starts wait for `main`.
#[test]
fn libraries_that_load_others_are_not_loaded_before_main() {
    let image = Image::open();
    let names: Vec<String> = (image.directory(1)..).step_by(20).map(|at| image.word(at + 12)).take_while(|name| *name != 0)
        .map(|name| image.bytes[image.at(name)..].iter().take_while(|b| **b != 0).map(|b| b.to_ascii_lowercase() as char).collect()).collect();
    assert!(names.iter().any(|name| name == "kernel32.dll"), "{names:?}");
    for late in ["advapi32.dll", "ncrypt.dll", "user32.dll"] {
        assert!(!names.iter().any(|name| name == late), "{names:?}");
    }
}
