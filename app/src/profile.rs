//! The user profile directory: cookies, history, bookmarks, session and
//! per-host zoom live here as small text files.

use rabbithole_engine::net::{cors::referrer_for, CookieJar, Initiator, Request, Url};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// How the previous run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviousRun {
    /// No marker: closed cleanly.
    Clean,
    /// Android: the app went to the background and may have been killed
    /// there (not a crash while in use).
    Background,
    /// The marker still holds a pid: it died while in use.
    Unclean,
}

/// Locations of the profile files.
#[derive(Debug, Clone)]
pub struct Profile {
    pub dir: PathBuf,
}

impl Profile {
    /// `$XDG_CONFIG_HOME/rabbithole` (or the platform equivalent), falling
    /// back to `~/.rabbithole`. `RABBITHOLE_PROFILE` overrides.
    pub fn locate() -> Profile {
        let dir = std::env::var_os("RABBITHOLE_PROFILE")
            .map(PathBuf::from)
            .or_else(|| dirs::config_dir().map(|d| d.join("rabbithole")))
            .or_else(|| dirs::home_dir().map(|h| h.join(".rabbithole")))
            .unwrap_or_else(|| PathBuf::from(".rabbithole"));
        Profile::at(&dir)
    }

    pub fn at(dir: &Path) -> Profile {
        let _ = std::fs::create_dir_all(dir);
        Profile { dir: dir.to_path_buf() }
    }

    pub fn cookies_path(&self) -> PathBuf {
        self.dir.join("cookies.txt")
    }
    /// Hosts that asked for HTTPS only.
    pub fn hsts_path(&self) -> PathBuf {
        self.dir.join("hsts.txt")
    }
    pub fn history_path(&self) -> PathBuf {
        self.dir.join("history.txt")
    }
    pub fn bookmarks_path(&self) -> PathBuf {
        self.dir.join("bookmarks.txt")
    }
    /// The persisted list of finished and failed downloads.
    pub fn downloads_path(&self) -> PathBuf {
        self.dir.join("downloads.txt")
    }
    pub fn session_path(&self) -> PathBuf {
        self.dir.join("session.txt")
    }
    pub fn zoom_path(&self) -> PathBuf {
        self.dir.join("zoom.txt")
    }
    /// Sites where ads and trackers are allowed (one registrable site per line).
    pub fn adblock_sites_path(&self) -> PathBuf {
        self.dir.join("adblock_sites.txt")
    }
    /// Sites where video may autoplay (one registrable site per line).
    pub fn autoplay_sites_path(&self) -> PathBuf {
        self.dir.join("autoplay_sites.txt")
    }
    /// Sites whose overlays are removed without being asked (the same).
    pub fn overlay_sites_path(&self) -> PathBuf {
        self.dir.join("overlay_sites.txt")
    }
    /// The user's rules for them (`rabbithole_engine::overlays::rules`).
    pub fn overlay_rules_path(&self) -> PathBuf {
        self.dir.join("overlays.txt")
    }
    pub fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.txt")
    }
    /// Log of automatically handled cookie dialogs.
    pub fn autocookies_path(&self) -> PathBuf {
        self.dir.join("autocookies.txt")
    }
    /// Per-site rules for cookie dialogs.
    pub fn autocookies_sites_path(&self) -> PathBuf {
        self.dir.join("autocookies-sites.txt")
    }
    pub fn local_storage_path(&self) -> PathBuf {
        self.dir.join("localstorage.txt")
    }

    /// Load the web storage owned by this profile. A locked or unavailable
    /// IndexedDB directory leaves the engine's isolated memory store intact.
    pub fn configure_web_storage(&self, engine: &mut rabbithole_engine::Engine) {
        engine.set_local_storage_path(self.local_storage_path());
        let segmented = cfg!(unix)
            && std::env::var("RH_IDB_SEGMENTS_TEST").as_deref() == Ok("1")
            && self.dir.is_absolute()
            && std::env::var_os("RABBITHOLE_PROFILE").as_deref() == Some(self.dir.as_os_str());
        if let Err(error) = self.configure_indexed_db(engine, segmented) {
            eprintln!("RabbitHole IndexedDB profile storage: {error}");
        }
        let cache = rabbithole_engine::script::CacheStorage::open(self.dir.join("cache-storage.bin"));
        if let Err(error) = cache.and_then(|cache| {
            engine.service_workers.configure_cache_storage(cache).map_err(std::io::Error::other)
        }) {
            eprintln!("RabbitHole Cache Storage profile: {error}");
        }
    }

    fn configure_indexed_db(&self, engine: &mut rabbithole_engine::Engine, segmented: bool) -> std::io::Result<()> {
        // Keep experimental files in a separate directory even if an existing
        // profile is explicitly selected. Private windows never match it.
        #[cfg(not(unix))]
        let _ = segmented;
        #[cfg(unix)]
        if segmented {
            let path = self.dir.join("indexed-db-segment-test");
            std::fs::create_dir_all(&path)?;
            if !std::fs::symlink_metadata(&path)?.is_dir() {
                return Err(std::io::Error::other("expected an isolated IndexedDB test directory"));
            }
            engine.indexed_db = rabbithole_engine::script::IndexedDbRegistry::open_segmented(path)?;
            return Ok(());
        }
        engine.set_indexed_db_storage_path(self.dir.join("indexed-db"))
    }

    /// Load the persisted cookie jar (empty when missing).
    pub fn load_cookies(&self) -> Arc<Mutex<CookieJar>> {
        let jar = CookieJar::load(&self.cookies_path()).unwrap_or_default();
        Arc::new(Mutex::new(jar))
    }

    /// Persist the jar when it changed, merging what other windows (other
    /// processes on this profile) wrote meanwhile instead of overwriting it.
    pub fn save_cookies(&self, jar: &Arc<Mutex<CookieJar>>) {
        if let Ok(mut jar) = jar.lock() {
            let _ = jar.sync(&self.cookies_path());
        }
    }

    /// Marker present while the browser runs: found at startup, it means
    /// the last run crashed.
    pub fn running_marker(&self) -> PathBuf {
        self.dir.join("running.lock")
    }

    /// How the previous run ended, from the text of `running.lock`.
    pub fn previous_run(marker_text: Option<&str>) -> PreviousRun {
        match marker_text.map(str::trim) {
            None => PreviousRun::Clean,
            Some("background") => PreviousRun::Background,
            Some(_) => PreviousRun::Unclean,
        }
    }

    /// The downloads directory (`~/Downloads` or the platform default).
    pub fn downloads_dir(&self) -> PathBuf {
        let dir = dirs::download_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
            .unwrap_or_else(|| PathBuf::from("."));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
}

/// The GUI holds this owner until the private window and its profile
/// users have shut down. Cloning a Profile never transfers cleanup rights.
pub(crate) struct PrivateProfile {
    dir: PathBuf,
}

impl PrivateProfile {
    pub(crate) fn new() -> std::io::Result<Self> {
        #[cfg(target_os = "android")]
        {
            // Use the activity's internal files only. Neither TMPDIR nor a
            // fallback shared with another app is a safe place to sweep.
            let data = crate::gui::android::app().and_then(|app| app.internal_data_path())
                .ok_or_else(|| std::io::Error::other("no internal data directory"))?;
            return Self::create_in(&Self::android_root(&data, true)?, rabbithole_engine::scripting::fill_random);
        }
        #[cfg(not(target_os = "android"))]
        Self::create_in(&std::env::temp_dir(), rabbithole_sandbox::random_bytes)
    }

    /// One browser activity owns this namespace. Renderers and the GPU
    /// service never open it. Never follow a link at the cleanup boundary.
    #[cfg(any(target_os = "android", test))]
    fn android_root(data: &Path, create: bool) -> std::io::Result<PathBuf> {
        use std::{fs, io};
        if !data.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected internal app storage"));
        }
        let root = data.join("private-windows");
        match fs::symlink_metadata(&root) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(io::Error::other("expected a private window directory")),
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => fs::create_dir(&root)?,
            Err(e) => return Err(e),
        }
        Ok(root)
    }

    /// Android can terminate the process without running Drop. Called
    /// before session restore, never when resuming an existing surface.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn clean_android_windows(data: &Path) -> std::io::Result<()> {
        let root = match Self::android_root(data, false) {
            Ok(root) => root,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with("rabbithole-private-") {
                continue;
            }
            if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
            } else {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    fn create_in(root: &Path, mut random: impl FnMut(&mut [u8]) -> std::io::Result<()>) -> std::io::Result<Self> {
        use std::{fs::DirBuilder, io};
        if !root.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected an absolute temporary directory"));
        }
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for _ in 0..8 {
            let mut nonce = [0; 16];
            random(&mut nonce)?;
            let dir = root.join(format!("rabbithole-private-{}-{:032x}", std::process::id(), u128::from_be_bytes(nonce)));
            // A non-recursive create must succeed before we can use or
            // remove this directory. Never adopt an existing profile.
            match builder.create(&dir) {
                Ok(()) => return Ok(Self { dir }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not reserve a private profile"))
    }

    pub(crate) fn profile(&self) -> Profile {
        Profile { dir: self.dir.clone() }
    }
}

impl Drop for PrivateProfile {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("rabbithole: private profile cleanup failed ({:?})", e.kind());
            }
        }
    }
}

// ------------------------------------------------------------------ session

/// One tab of a saved session: its back/forward list and flags.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionTab {
    pub history: Vec<String>,
    /// Current entry in `history`.
    pub index: usize,
    pub pinned: bool,
    pub title: String,
    /// Who asked for each entry of `history`; a missing one is the browser's.
    pub sources: Vec<EntrySource>,
}

/// Who asked for a history entry and the referrer that was sent, kept for
/// back, forward, reload and restore.
#[derive(Debug, Clone, PartialEq)]
pub struct EntrySource {
    pub client: Initiator,
    pub referrer: Option<Url>,
}

impl Default for EntrySource {
    fn default() -> EntrySource {
        EntrySource { client: Initiator::Browser, referrer: None }
    }
}

impl EntrySource {
    pub fn of(request: &Request) -> EntrySource {
        let referrer = request.referer.as_ref()
            .and_then(|from| referrer_for(from, &request.url, request.referrer_policy))
            .and_then(|sent| Url::parse_absolute(&sent));
        EntrySource { client: request.client().clone(), referrer }
    }

    /// The request that loads `url` again.
    pub fn request(&self, url: Url) -> Request {
        let mut request = Request::get(url);
        if let Some(referrer) = &self.referrer {
            request = request.with_referer(referrer.clone());
        }
        request.from_client(self.client.clone())
    }

    pub(crate) fn save(&self) -> String {
        let (kind, url) = match &self.client {
            Initiator::Browser => ("b", None),
            Initiator::Page(url) => ("p", Some(url)),
            Initiator::Opaque(url) => ("o", url.as_ref()),
        };
        let field = |url: Option<&Url>| url.map(|u| clean_field(&u.to_string())).unwrap_or_default();
        format!("from\t{kind}\t{}\t{}\n", field(url), field(self.referrer.as_ref()))
    }

    /// Parse the fields of a `from` line; anything unreadable is opaque.
    pub(crate) fn load(fields: &str) -> EntrySource {
        let mut f = fields.split('\t');
        let (kind, url, referrer) = (f.next(), f.next().and_then(Url::parse_absolute), f.next().and_then(Url::parse_absolute));
        let client = match (kind, url) {
            (Some("b"), _) => Initiator::Browser,
            (Some("p"), Some(url)) => Initiator::of(&url),
            (Some("o"), url) => Initiator::Opaque(url),
            _ => Initiator::default(),
        };
        EntrySource { client, referrer }
    }
}

#[cfg(test)]
impl SessionTab {
    pub fn url(&self) -> Option<&str> {
        self.history.get(self.index).or(self.history.last()).map(String::as_str)
    }
}

/// Open tabs at the end of the last run (saved continuously, so a crash
/// loses at most the last few seconds).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Session {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
}

fn clean_field(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

#[cfg(test)]
impl Session {
    /// A session of plain URLs (one entry each).
    pub fn from_urls(urls: &[&str], active: usize) -> Session {
        Session { tabs: urls.iter().map(|u| SessionTab { history: vec![u.to_string()], index: 0, pinned: false, title: String::new(), ..Default::default() }).collect(), active }
    }

    /// The current URL of every tab.
    pub fn urls(&self) -> Vec<String> {
        self.tabs.iter().filter_map(|t| t.url().map(str::to_string)).collect()
    }
}

impl Session {
    /// Format: `active<TAB>n`, then per tab a `tab<TAB>index<TAB>pinned<TAB>title`
    /// line followed by its `url<TAB>...` entries. Version 1 files (`tab<TAB>url`
    /// lines) still load.
    pub fn serialize(&self) -> String {
        let mut out = format!("session\t2\nactive\t{}\n", self.active);
        for t in &self.tabs {
            out.push_str(&format!("tab\t{}\t{}\t{}\n", t.index, t.pinned as u8, clean_field(&t.title)));
            for (i, u) in t.history.iter().enumerate() {
                out.push_str("url\t");
                out.push_str(&clean_field(u));
                out.push('\n');
                if let Some(source) = t.sources.get(i).filter(|s| **s != EntrySource::default()) {
                    out.push_str(&source.save());
                }
            }
        }
        out
    }

    pub fn parse(text: &str) -> Session {
        let mut s = Session::default();
        let v2 = text.lines().next().map(|l| l.starts_with("session\t")).unwrap_or(false);
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("active\t") {
                s.active = v.trim().parse().unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("tab\t") {
                if v2 {
                    let mut f = rest.splitn(3, '\t');
                    let index = f.next().and_then(|x| x.trim().parse().ok()).unwrap_or(0);
                    let pinned = f.next().map(|x| x.trim() == "1").unwrap_or(false);
                    let title = f.next().unwrap_or("").trim().to_string();
                    s.tabs.push(SessionTab { history: Vec::new(), index, pinned, title, sources: Vec::new() });
                } else if !rest.trim().is_empty() {
                    s.tabs.push(SessionTab { history: vec![rest.trim().to_string()], ..Default::default() });
                }
            } else if let Some(fields) = line.strip_prefix("from\t") {
                // Of the `url` line before it.
                if let Some(t) = s.tabs.last_mut().filter(|t| !t.history.is_empty()) {
                    t.sources.resize(t.history.len(), EntrySource::default());
                    t.sources[t.history.len() - 1] = EntrySource::load(fields);
                }
            } else if let Some(u) = line.strip_prefix("url\t") {
                if let Some(t) = s.tabs.last_mut() {
                    if !u.trim().is_empty() {
                        t.history.push(u.trim().to_string());
                    }
                }
            }
        }
        s.tabs.retain(|t| !t.history.is_empty());
        for t in &mut s.tabs {
            if t.index >= t.history.len() {
                t.index = t.history.len() - 1;
            }
        }
        if s.active >= s.tabs.len() {
            s.active = 0;
        }
        s
    }

    pub fn load(path: &Path) -> Session {
        std::fs::read_to_string(path).map(|t| Session::parse(&t)).unwrap_or_default()
    }

    /// Write atomically (temp file + rename) so a crash never leaves a
    /// half-written session.
    pub fn save(&self, path: &Path) {
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, self.serialize()).is_ok() && std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::write(path, self.serialize());
        }
    }
}

// --------------------------------------------------------------- zoom levels

/// Zoom factors per host.
#[derive(Debug, Clone, Default)]
pub struct ZoomLevels {
    pub levels: HashMap<String, f32>,
}

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 5.0;

/// Clamp and round a zoom factor to a tenth.
pub fn clamp_zoom(z: f32) -> f32 {
    ((z * 10.0).round() / 10.0).clamp(MIN_ZOOM, MAX_ZOOM)
}

impl ZoomLevels {
    #[cfg(test)]
    pub fn get(&self, host: &str) -> f32 {
        self.levels.get(host).copied().unwrap_or(1.0)
    }

    #[cfg(test)]
    pub fn set(&mut self, host: &str, zoom: f32) {
        if (zoom - 1.0).abs() < 0.01 {
            self.levels.remove(host);
        } else {
            self.levels.insert(host.to_string(), clamp_zoom(zoom));
        }
    }

    pub fn serialize(&self) -> String {
        let mut entries: Vec<_> = self.levels.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        entries.iter().map(|(h, z)| format!("{h}\t{z:.2}\n")).collect()
    }

    pub fn parse(text: &str) -> ZoomLevels {
        let mut z = ZoomLevels::default();
        for line in text.lines() {
            if let Some((h, v)) = line.split_once('\t') {
                if let Ok(f) = v.trim().parse::<f32>() {
                    z.levels.insert(h.trim().to_string(), clamp_zoom(f));
                }
            }
        }
        z
    }

    pub fn load(path: &Path) -> ZoomLevels {
        std::fs::read_to_string(path).map(|t| ZoomLevels::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        let _ = std::fs::write(path, self.serialize());
    }
}

// ------------------------------------------------------ ad blocking per site

/// Sites (registrable domains, see `rabbithole_net::site_of`) where the
/// ad and tracker blocker is switched off.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdblockSites {
    pub sites: std::collections::BTreeSet<String>,
}

impl AdblockSites {
    pub fn parse(text: &str) -> AdblockSites {
        let sites = text.lines().map(|l| l.trim().to_ascii_lowercase()).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        AdblockSites { sites }
    }

    pub fn serialize(&self) -> String {
        self.sites.iter().map(|s| format!("{s}\n")).collect()
    }

    pub fn load(path: &Path) -> AdblockSites {
        std::fs::read_to_string(path).map(|t| AdblockSites::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        let _ = std::fs::write(path, self.serialize());
    }

    pub fn contains_host(&self, host: &str) -> bool {
        !self.sites.is_empty() && self.sites.contains(&rabbithole_net::site_of(host))
    }
}

/// Should the fetcher block ads and trackers for a top-level page at `url`?
/// Off globally means off everywhere; otherwise only web pages of an
/// allowed site are exempt (internal pages never reach the blocker anyway).
pub fn blocking_for(global: bool, allowed: &std::collections::BTreeSet<String>, url: &rabbithole_net::Url) -> bool {
    if !global {
        return false;
    }
    !(url.is_http() && !allowed.is_empty() && allowed.contains(&rabbithole_net::site_of(&url.host)))
}

/// Seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_profiles_reserve_their_own_directory_before_cleanup() {
        let root = PrivateProfile::new().unwrap();
        let other = PrivateProfile::create_in(&root.dir, |_| Ok(())).unwrap();
        let marker = other.dir.join("marker");
        std::fs::write(&marker, b"keep").unwrap();
        let mut attempts = 0;
        let fresh = PrivateProfile::create_in(&root.dir, |nonce| {
            nonce.fill(attempts);
            attempts += 1;
            Ok(())
        }).unwrap();
        assert_eq!(attempts, 2);
        let copy = fresh.profile();
        let path = copy.dir.clone();
        assert!(path.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        std::fs::write(copy.cookies_path(), b"private").unwrap();
        drop(copy);
        assert!(path.exists());
        drop(fresh);
        assert!(!path.exists());
        assert_eq!(std::fs::read(marker).unwrap(), b"keep");
    }

    #[test]
    fn android_restart_reaps_only_the_private_namespace() {
        let data = PrivateProfile::new().unwrap();
        let normal = Profile::at(&data.dir.join("profile"));
        std::fs::write(normal.session_path(), "normal").unwrap();
        let unrelated = PrivateProfile::create_in(&data.dir, |_| Ok(())).unwrap();
        PrivateProfile::clean_android_windows(&data.dir).unwrap();
        assert!(!data.dir.join("private-windows").exists());
        let root = PrivateProfile::android_root(&data.dir, true).unwrap();
        let lost = PrivateProfile::create_in(&root, |_| Ok(())).unwrap();
        std::fs::write(lost.profile().bookmarks_path(), "temporary").unwrap();
        let stray = root.join("other");
        std::fs::write(&stray, "other").unwrap();
        // Simulate process death: cleanup must work before Drop has run.
        PrivateProfile::clean_android_windows(&data.dir).unwrap();
        PrivateProfile::clean_android_windows(&data.dir).unwrap();
        assert!(!lost.dir.exists());
        assert_eq!(std::fs::read_to_string(normal.session_path()).unwrap(), "normal");
        assert!(unrelated.dir.is_dir() && stray.is_file());
        assert!(PrivateProfile::clean_android_windows(Path::new("relative")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn android_cleanup_does_not_follow_links() {
        use std::os::unix::fs::symlink;
        let data = PrivateProfile::new().unwrap();
        let outside = PrivateProfile::new().unwrap();
        let keep = PrivateProfile::create_in(&outside.dir, |_| Ok(())).unwrap();
        let root = data.dir.join("private-windows");
        symlink(&outside.dir, &root).unwrap();
        assert!(PrivateProfile::clean_android_windows(&data.dir).is_err());
        std::fs::remove_file(&root).unwrap();
        std::fs::create_dir(&root).unwrap();
        symlink(&outside.dir, root.join("rabbithole-private-link")).unwrap();
        PrivateProfile::clean_android_windows(&data.dir).unwrap();
        assert!(keep.dir.exists());
    }

    #[test]
    fn private_profile_creation_fails_on_source_error_or_repeated_collisions() {
        use std::io::{Error, ErrorKind};
        let root = PrivateProfile::new().unwrap();
        let err = PrivateProfile::create_in(&root.dir, |_| Err(Error::other("no random bytes")));
        assert!(matches!(err, Err(e) if e.kind() == ErrorKind::Other));
        assert_eq!(std::fs::read_dir(&root.dir).unwrap().count(), 0);
        let owned = PrivateProfile::create_in(&root.dir, |_| Ok(())).unwrap();
        let err = PrivateProfile::create_in(&root.dir, |_| Ok(()));
        assert!(matches!(err, Err(e) if e.kind() == ErrorKind::AlreadyExists));
        assert!(owned.dir.exists());
        let err = PrivateProfile::create_in(Path::new("relative"), |_| Ok(()));
        assert!(matches!(err, Err(e) if e.kind() == ErrorKind::InvalidInput));
    }

    #[cfg(unix)]
    #[test]
    fn indexed_db_segment_test_profile_is_isolated() {
        use rabbithole_engine::script::IndexedDbRegistry;
        let owner = PrivateProfile::new().unwrap();
        let profile = owner.profile();
        let dir = &profile.dir;
        let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
        profile.configure_indexed_db(&mut engine, true).unwrap();
        let test_dir = dir.join("indexed-db-segment-test");
        assert_eq!(IndexedDbRegistry::open(test_dir.clone()).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert!(!dir.join("indexed-db").exists());
        drop(engine);
        let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
        profile.configure_indexed_db(&mut engine, false).unwrap();
        let _reopened = IndexedDbRegistry::open(test_dir).expect("segmented store should be unlocked");
        let error = IndexedDbRegistry::open(dir.join("indexed-db")).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn previous_run_from_marker_text() {
        assert_eq!(Profile::previous_run(None), PreviousRun::Clean);
        assert_eq!(Profile::previous_run(Some("background")), PreviousRun::Background);
        assert_eq!(Profile::previous_run(Some("background\n")), PreviousRun::Background);
        assert_eq!(Profile::previous_run(Some("1234")), PreviousRun::Unclean);
        assert_eq!(Profile::previous_run(Some("")), PreviousRun::Unclean);
    }

    #[test]
    fn profile_paths() {
        let owner = PrivateProfile::new().unwrap();
        let p = Profile::at(&owner.dir);
        assert!(p.cookies_path().ends_with("cookies.txt"));
        assert!(p.history_path().starts_with(&owner.dir));
        assert!(owner.dir.is_dir());
        let jar = p.load_cookies();
        assert!(jar.lock().unwrap().is_empty());
    }

    #[test]
    fn a_session_keeps_who_asked_for_each_entry() {
        let url = |u: &str| Url::parse_absolute(u).unwrap();
        let page = EntrySource { client: Initiator::of(&url("https://from.example/")), referrer: Some(url("https://from.example/")) };
        let opaque = EntrySource { client: Initiator::default(), referrer: None };
        let mut s = Session::from_urls(&["https://typed.example/"], 0);
        s.tabs[0].history.extend(["https://linked.example/".into(), "https://opaque.example/".into()]);
        s.tabs[0].sources = vec![EntrySource::default(), page.clone(), opaque.clone()];
        let text = s.serialize();
        assert_eq!(text.lines().filter(|l| l.starts_with("from\t")).count(), 2);
        assert_eq!(Session::parse(&text).tabs[0].sources, s.tabs[0].sources);
        // A file from before these lines: every entry was the user's.
        let old: String = text.lines().filter(|l| !l.starts_with("from\t")).map(|l| format!("{l}\n")).collect();
        assert!(Session::parse(&old).tabs[0].sources.iter().all(|s| *s == EntrySource::default()));
        // A damaged line is nobody's.
        for damaged in ["from\tx\t\t", "from\tp\tnot a url\t", "from\t"] {
            let s = Session::parse(&format!("session\t2\ntab\t0\t0\t\nurl\thttps://a.example/\n{damaged}\n"));
            assert_eq!(s.tabs[0].sources, [opaque.clone()], "{damaged:?}");
        }
    }

    #[test]
    fn session_round_trip() {
        let mut s = Session::from_urls(&["https://a/", "about:home"], 1);
        s.tabs[0].history.push("https://a/next".into());
        s.tabs[0].index = 1;
        s.tabs[1].pinned = true;
        s.tabs[1].title = "Home\tpage".into();
        let back = Session::parse(&s.serialize());
        assert_eq!(back.tabs.len(), 2);
        assert_eq!(back.tabs[0].url(), Some("https://a/next"));
        assert!(back.tabs[1].pinned);
        assert_eq!(back.tabs[1].title, "Home page");
        assert_eq!(back.active, 1);
        // Version 1 files.
        let old = Session::parse("active\t9\ntab\thttps://x/\n");
        assert_eq!(old.active, 0);
        assert_eq!(old.urls(), vec!["https://x/".to_string()]);
        let dir = std::env::temp_dir().join(format!("rh-session-test-{}", std::process::id()));
        let p = Profile::at(&dir);
        s.save(&p.session_path());
        assert_eq!(Session::load(&p.session_path()).tabs.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adblock_sites_persist() {
        let dir = std::env::temp_dir().join(format!("rh-adblock-sites-{}", std::process::id()));
        let p = Profile::at(&dir);
        let mut a = AdblockSites::default();
        a.sites.insert("example.com".into());
        a.sites.insert("bbc.co.uk".into());
        a.save(&p.adblock_sites_path());
        let back = AdblockSites::load(&p.adblock_sites_path());
        assert_eq!(back, a);
        assert!(back.contains_host("www.bbc.co.uk"));
        assert!(back.contains_host("EXAMPLE.com"));
        assert!(!back.contains_host("example.org"));
        assert_eq!(AdblockSites::parse("# c\n\n A.com \n").sites.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocking_decision() {
        let allowed = AdblockSites::parse("example.com\n").sites;
        let u = |s: &str| rabbithole_net::Url::parse(s).unwrap();
        assert!(!blocking_for(true, &allowed, &u("https://news.example.com/a")));
        assert!(blocking_for(true, &allowed, &u("https://example.org/")));
        assert!(!blocking_for(false, &allowed, &u("https://example.org/")));
        assert!(blocking_for(true, &Default::default(), &u("https://example.com/")));
        assert!(blocking_for(true, &allowed, &u("about:home")));
    }

    #[test]
    fn zoom_round_trip_and_clamp() {
        assert_eq!(clamp_zoom(0.01), 0.25);
        assert_eq!(clamp_zoom(9.0), 5.0);
        assert_eq!(clamp_zoom(1.26), 1.3);
        let mut z = ZoomLevels::default();
        z.set("example.com", 1.5);
        z.set("one.org", 1.0);
        let back = ZoomLevels::parse(&z.serialize());
        assert_eq!(back.get("example.com"), 1.5);
        assert_eq!(back.get("one.org"), 1.0);
        assert!(!back.levels.contains_key("one.org"));
    }
}
