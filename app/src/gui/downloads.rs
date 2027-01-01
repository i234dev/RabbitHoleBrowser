//! Download bookkeeping on the UI thread.

use crate::gui::loader::DownloadControl;
use crate::gui::pages::DownloadRow;
use crate::profile::EntrySource;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadState {
    InProgress,
    Paused,
    /// Android: the finished temp file is being copied into the public
    /// Downloads folder.
    Saving,
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub id: u64,
    pub url: String,
    pub filename: String,
    pub path: PathBuf,
    pub done: u64,
    pub total: Option<u64>,
    pub state: DownloadState,
    pub control: DownloadControl,
    pub resumable: bool,
    /// (time, bytes) of the last speed sample, and the smoothed speed.
    pub sample: Option<(Instant, u64)>,
    pub speed: Option<u64>,
    /// Android: content URI of the file published in the public Downloads
    /// folder (opened with ACTION_VIEW).
    pub uri: Option<String>,
    /// Where the finished file ended up, in words ("Downloads folder",
    /// or the fallback folder when storage access was refused). Empty =
    /// show `path`.
    pub location: String,
    /// Who asked for it, kept for retry and resume.
    pub source: EntrySource,
}

impl DownloadItem {
    pub fn new(id: u64, url: String, filename: String, path: PathBuf, total: Option<u64>, resumable: bool, control: DownloadControl) -> DownloadItem {
        DownloadItem { id, url, filename, path, done: 0, total, state: DownloadState::InProgress, control, resumable, sample: None, speed: None, uri: None, location: String::new(), source: EntrySource::default() }
    }

    /// Record progress and update the speed estimate.
    pub fn progress(&mut self, done: u64, now: Instant) {
        if let Some((t, b)) = self.sample {
            let dt = now.duration_since(t).as_secs_f64();
            if dt >= 0.25 {
                let inst = (done.saturating_sub(b)) as f64 / dt;
                let s = match self.speed {
                    Some(old) => old as f64 * 0.6 + inst * 0.4,
                    None => inst,
                };
                self.speed = Some(s as u64);
                self.sample = Some((now, done));
            }
        } else {
            self.sample = Some((now, done));
        }
        self.done = done;
    }
}

#[derive(Debug, Default)]
pub struct Downloads {
    pub items: Vec<DownloadItem>,
}

impl Downloads {
    pub fn get_mut(&mut self, id: u64) -> Option<&mut DownloadItem> {
        self.items.iter_mut().find(|d| d.id == id)
    }

    pub fn get(&self, id: u64) -> Option<&DownloadItem> {
        self.items.iter().find(|d| d.id == id)
    }

    pub fn active(&self) -> impl Iterator<Item = &DownloadItem> {
        self.items.iter().filter(|d| d.state == DownloadState::InProgress)
    }

    pub fn cancel(&mut self, id: u64) {
        if let Some(d) = self.get_mut(id) {
            d.control.cancel.store(true, Ordering::SeqCst);
            if d.state == DownloadState::Paused {
                let _ = std::fs::remove_file(&d.path);
                d.state = DownloadState::Cancelled;
            }
        }
    }

    pub fn pause(&mut self, id: u64) {
        if let Some(d) = self.get_mut(id) {
            if d.state == DownloadState::InProgress && d.resumable {
                d.control.pause.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Remove finished, failed and cancelled entries.
    pub fn clear_finished(&mut self) {
        self.items.retain(|d| matches!(d.state, DownloadState::InProgress | DownloadState::Paused | DownloadState::Saving));
    }

    pub fn remove(&mut self, id: u64) {
        self.items.retain(|d| d.id != id || matches!(d.state, DownloadState::InProgress | DownloadState::Paused | DownloadState::Saving));
    }

    pub fn rows(&self) -> Vec<DownloadRow> {
        self.items
            .iter()
            .map(|d| DownloadRow {
                id: d.id,
                url: d.url.clone(),
                filename: d.filename.clone(),
                path: if d.location.is_empty() { d.path.display().to_string() } else { d.location.clone() },
                done: d.done,
                total: d.total,
                state: match &d.state {
                    DownloadState::InProgress => "Downloading".into(),
                    DownloadState::Paused => "Paused".into(),
                    DownloadState::Saving => "Saving to Downloads".into(),
                    DownloadState::Done => "Completed".into(),
                    DownloadState::Failed(e) => format!("Failed: {e}"),
                    DownloadState::Cancelled => "Cancelled".into(),
                },
                active: d.state == DownloadState::InProgress,
                paused: d.state == DownloadState::Paused,
                resumable: d.resumable,
                finished: d.state == DownloadState::Done,
                failed: matches!(d.state, DownloadState::Failed(_) | DownloadState::Cancelled),
                speed: d.speed,
            })
            .collect()
    }

    /// Status-bar summary of active downloads.
    pub fn status_text(&self) -> Option<String> {
        let active: Vec<&DownloadItem> = self.active().collect();
        let first = active.first()?;
        let progress = match first.total {
            Some(t) if t > 0 => format!("{:.0}%", first.done as f64 / t as f64 * 100.0),
            _ => crate::gui::pages::human_size(first.done),
        };
        let more = if active.len() > 1 { format!(" (+{} more)", active.len() - 1) } else { String::new() };
        Some(format!("Downloading {} — {}{}", first.filename, progress, more))
    }

    /// What a desktop window shows of the active downloads: the lit
    /// pieces of the ring and the text of the status bar.
    pub fn shown(&self) -> (Option<u32>, Option<String>) {
        (self.overall_progress().map(super::chrome::ring_lit), self.status_text())
    }

    /// Overall progress (0..1) of active downloads with a known size.
    pub fn overall_progress(&self) -> Option<f32> {
        let (mut done, mut total) = (0u64, 0u64);
        for d in self.active() {
            if let Some(t) = d.total.filter(|t| *t > 0) {
                done += d.done.min(t);
                total += t;
            }
        }
        (total > 0).then(|| done as f32 / total as f32)
    }
}

// -------------------------------------------------------------- persistence

/// Entries kept in the persisted list.
pub const MAX_PERSISTED: usize = 200;

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

impl Downloads {
    /// One line per finished, failed or cancelled download (oldest first):
    /// `id TAB state TAB done TAB total TAB filename TAB path TAB url TAB
    /// uri TAB location TAB error TAB client TAB client url TAB referrer`. Downloads still running when the
    /// browser stops are saved as interrupted (the partial file cannot be
    /// resumed across runs), so "retry" is offered for them.
    pub fn serialize(&self) -> String {
        let finished: Vec<&DownloadItem> = self.items.iter().collect();
        let skip = finished.len().saturating_sub(MAX_PERSISTED);
        let mut out = String::new();
        for d in finished.into_iter().skip(skip) {
            let (state, error) = match &d.state {
                DownloadState::Done => ("done", String::new()),
                DownloadState::Cancelled => ("cancelled", String::new()),
                DownloadState::Failed(e) => ("failed", e.clone()),
                DownloadState::InProgress | DownloadState::Paused | DownloadState::Saving => ("failed", "interrupted".to_string()),
            };
            let source = d.source.save();
            let source = source.trim_end_matches('\n').strip_prefix("from\t").unwrap_or_default();
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{source}\n",
                d.id,
                state,
                d.done,
                d.total.map(|t| t.to_string()).unwrap_or_default(),
                clean(&d.filename),
                clean(&d.path.display().to_string()),
                clean(&d.url),
                clean(d.uri.as_deref().unwrap_or("")),
                clean(&d.location),
                clean(&error)
            ));
        }
        out
    }

    pub fn parse(text: &str) -> Downloads {
        let mut items = Vec::new();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 7 {
                continue;
            }
            let (Ok(id), Ok(done)) = (f[0].trim().parse::<u64>(), f[2].trim().parse::<u64>()) else { continue };
            let state = match f[1] {
                "done" => DownloadState::Done,
                "cancelled" => DownloadState::Cancelled,
                "failed" => DownloadState::Failed(f.get(9).map(|e| e.to_string()).filter(|e| !e.is_empty()).unwrap_or_else(|| "failed".into())),
                _ => continue,
            };
            let mut d = DownloadItem::new(id, f[6].to_string(), f[4].to_string(), PathBuf::from(f[5]), f[3].trim().parse().ok(), false, DownloadControl::default());
            d.done = done;
            d.state = state;
            d.uri = f.get(7).map(|u| u.to_string()).filter(|u| !u.is_empty());
            d.location = f.get(8).map(|l| l.to_string()).unwrap_or_default();
            // An entry written without it is the user's, as in the session file.
            if f.len() > 10 {
                d.source = EntrySource::load(&f[10..].join("\t"));
            }
            items.push(d);
        }
        if items.len() > MAX_PERSISTED {
            items.drain(..items.len() - MAX_PERSISTED);
        }
        Downloads { items }
    }

    pub fn load(path: &Path) -> Downloads {
        std::fs::read_to_string(path).map(|t| Downloads::parse(&t)).unwrap_or_default()
    }

    /// Write the list (atomically enough for a small file: a temp file and a rename).
    pub fn save(&self, path: &Path) {
        let tmp = path.with_extension("txt.tmp");
        if std::fs::write(&tmp, self.serialize()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// The id after the highest one in the list.
    pub fn next_id(&self) -> u64 {
        self.items.iter().map(|d| d.id).max().unwrap_or(0) + 1
    }
}

/// A path in `dir` for `filename` that does not exist yet (` (1)`, ` (2)`
/// suffixes before the extension).
pub fn unique_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match filename.rfind('.') {
        Some(i) if i > 0 => (&filename[..i], &filename[i..]),
        _ => (filename, ""),
    };
    for n in 1..10_000 {
        let p = dir.join(format!("{stem} ({n}){ext}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}-{}{ext}", crate::profile::now_secs()))
}

/// The file manager of Windows, by its full path.
#[cfg(target_os = "windows")]
fn explorer() -> Result<PathBuf, String> {
    crate::system_paths::windows_program("explorer.exe").map_err(|e| format!("could not find the file manager: {e}"))
}

/// Open a file or folder with the system's default application.
pub fn open_with_system(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new(explorer()?);
        c.arg(path);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(path);
        c
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        c
    };
    cmd.spawn().map(|_| ()).map_err(|e| format!("could not open {}: {e}", path.display()))
}

/// Show a file in its folder (selected where the platform supports it).
pub fn show_in_folder(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path.as_os_str());
        return std::process::Command::new(explorer()?).arg(arg).spawn().map(|_| ()).map_err(|e| e.to_string());
    }
    #[cfg(not(target_os = "windows"))]
    {
        open_with_system(path.parent().unwrap_or(Path::new(".")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::net::{Initiator, Url};

    #[cfg(windows)]
    #[test]
    fn the_file_manager_has_a_full_path() {
        let path = explorer().unwrap();
        assert!(path.is_absolute() && path.is_file(), "{path:?}");
        assert_eq!(path, crate::system_paths::windows_program("explorer.exe").unwrap());
    }

    #[test]
    fn unique_names() {
        let dir = std::env::temp_dir().join(format!("rh-dl-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let first = unique_path(&dir, "file.tar.gz");
        assert_eq!(first.file_name().unwrap(), "file.tar.gz");
        std::fs::write(&first, b"x").unwrap();
        let second = unique_path(&dir, "file.tar.gz");
        assert_eq!(second.file_name().unwrap(), "file.tar (1).gz");
        std::fs::write(&second, b"x").unwrap();
        let third = unique_path(&dir, "file.tar.gz");
        assert_eq!(third.file_name().unwrap(), "file.tar (2).gz");
        let noext = unique_path(&dir, "README");
        assert_eq!(noext.file_name().unwrap(), "README");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_and_controls() {
        let mut d = Downloads::default();
        assert!(d.status_text().is_none());
        d.items.push(DownloadItem::new(1, "u".into(), "a.zip".into(), PathBuf::from("/tmp/a.zip"), Some(200), true, DownloadControl::default()));
        let t0 = Instant::now();
        d.items[0].progress(50, t0);
        assert_eq!(d.status_text().unwrap(), "Downloading a.zip — 25%");
        d.items[0].progress(150, t0 + std::time::Duration::from_millis(500));
        assert_eq!(d.items[0].speed, Some(200));
        assert_eq!(d.overall_progress(), Some(0.75));
        d.pause(1);
        assert!(d.items[0].control.pause.load(Ordering::SeqCst));
        d.cancel(1);
        assert!(d.items[0].control.cancel.load(Ordering::SeqCst));
        assert_eq!(d.rows().len(), 1);
        d.remove(1);
        assert_eq!(d.items.len(), 1, "active downloads stay listed");
        d.items[0].state = DownloadState::Done;
        d.clear_finished();
        assert!(d.items.is_empty());
    }

    #[test]
    fn persistence_round_trip() {
        let mut d = Downloads::default();
        let mut a = DownloadItem::new(3, "http://example.com/a.zip".into(), "a.zip".into(), PathBuf::from("/tmp/a.zip"), Some(10), true, DownloadControl::default());
        a.done = 10;
        a.state = DownloadState::Done;
        a.uri = Some("content://media/external/downloads/7".into());
        a.location = "Downloads folder".into();
        let mut b = DownloadItem::new(4, "http://example.com/b\tx.zip".into(), "b.zip".into(), PathBuf::from("/tmp/b.zip"), None, false, DownloadControl::default());
        b.state = DownloadState::Failed("HTTP error 404".into());
        let c = DownloadItem::new(5, "http://example.com/c".into(), "c".into(), PathBuf::from("/tmp/c"), None, false, DownloadControl::default());
        d.items = vec![a, b, c];
        let text = d.serialize();
        let back = Downloads::parse(&text);
        assert_eq!(back.items.len(), 3);
        assert_eq!(back.items[0].state, DownloadState::Done);
        assert_eq!(back.items[0].uri.as_deref(), Some("content://media/external/downloads/7"));
        assert_eq!(back.items[0].location, "Downloads folder");
        assert_eq!(back.items[0].total, Some(10));
        assert_eq!(back.items[1].state, DownloadState::Failed("HTTP error 404".into()));
        assert_eq!(back.items[1].url, "http://example.com/b x.zip");
        assert_eq!(back.items[2].state, DownloadState::Failed("interrupted".into()));
        assert_eq!(back.next_id(), 6);
        assert_eq!(Downloads::parse("garbage\n1\tweird\t0\t\ta\tb\tc\n").items.len(), 0);
    }

    #[test]
    fn persistence_cap_and_file() {
        let dir = std::env::temp_dir().join(format!("rh-dl-persist-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("downloads.txt");
        let mut d = Downloads::default();
        for i in 1..=(MAX_PERSISTED as u64 + 20) {
            let mut it = DownloadItem::new(i, format!("http://example.com/{i}"), format!("f{i}"), PathBuf::from(format!("/tmp/f{i}")), None, false, DownloadControl::default());
            it.state = DownloadState::Done;
            d.items.push(it);
        }
        d.save(&path);
        let mut back = Downloads::load(&path);
        assert_eq!(back.items.len(), MAX_PERSISTED);
        assert_eq!(back.items[0].id, 21);
        back.remove(21);
        back.save(&path);
        assert_eq!(Downloads::load(&path).items.len(), MAX_PERSISTED - 1);
        back.clear_finished();
        back.save(&path);
        assert!(Downloads::load(&path).items.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn who_asked_for_a_download_survives_a_restart() {
        let page = Url::parse("https://a.test/page").unwrap();
        let mut item = DownloadItem::new(1, "https://b.test/f".into(), "f".into(), PathBuf::from("/tmp/f"), None, false, DownloadControl::default());
        item.source = EntrySource { client: Initiator::of(&page), referrer: Some(page) };
        let mut list = Downloads::default();
        list.items.push(item.clone());
        let kept = Downloads::parse(&list.serialize());
        assert_eq!(kept.items[0].source.client, item.source.client);
        assert_eq!(kept.items[0].source.referrer, item.source.referrer);
        // Written before the source was kept: the user's.
        let old = Downloads::parse("1\tdone\t0\t\tf\t/tmp/f\thttps://b.test/f\t\t\t\n");
        assert_eq!(old.items[0].source.client, Initiator::Browser);
    }
}
