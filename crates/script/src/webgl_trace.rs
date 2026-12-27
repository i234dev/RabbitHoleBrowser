//! Writes what WebGL pages draw to trace files, to run it again elsewhere
//! (`rabbithole_webgl::trace`). Off unless a directory is named, by the
//! `RH_WEBGL_TRACE` variable or [`set_webgl_trace_dir`]. A trace holds page
//! content: it is a developer's tool, not a setting.

use rabbithole_webgl::trace::{Create, Recorder};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

/// Trace files one process may create: a page that keeps making contexts
/// must not fill the disk.
const MAX_FILES: u32 = 64;

fn directory() -> &'static Mutex<Option<PathBuf>> {
    static DIRECTORY: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
    DIRECTORY.get_or_init(|| Mutex::new(std::env::var_os("RH_WEBGL_TRACE").filter(|v| !v.is_empty()).map(PathBuf::from)))
}

/// Records contexts made from now on into `dir`, or stops doing so. For
/// platforms where the variable cannot be set from outside (Android).
pub fn set_webgl_trace_dir(dir: Option<PathBuf>) {
    *directory().lock().unwrap_or_else(|e| e.into_inner()) = dir;
}

/// The recorders of the live contexts, by surface id.
#[derive(Default)]
pub(crate) struct Traces(HashMap<u32, Recorder<BufWriter<File>>>);

impl Traces {
    /// Starts the file of a new context. Without a directory, or if the file
    /// cannot be made, the context is not recorded.
    pub(crate) fn start(&mut self, id: u32, create: &Create) {
        self.0.remove(&id);
        let Some(dir) = directory().lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        static FILES: AtomicU32 = AtomicU32::new(0);
        let number = FILES.fetch_add(1, Ordering::Relaxed);
        if number >= MAX_FILES {
            return;
        }
        let mut options = OpenOptions::new();
        // Never over an existing file or through a link.
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let path = dir.join(format!("webgl-{since}-{}-{number}.rhgl", std::process::id()));
        if let Ok(file) = options.open(path) {
            self.0.insert(id, Recorder::new(BufWriter::new(file), create));
        }
    }

    pub(crate) fn get(&mut self, id: u32) -> Option<&mut Recorder<BufWriter<File>>> {
        self.0.get_mut(&id)
    }

    /// The context is gone: its file is complete.
    pub(crate) fn end(&mut self, id: u32) {
        self.0.remove(&id);
    }
}
