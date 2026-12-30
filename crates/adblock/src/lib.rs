//! Ad and tracker blocker for RabbitHole: Adblock Plus / EasyList filter
//! syntax, a token-indexed network matcher and cosmetic (element hiding)
//! filters. Pure Rust, no regular expressions at match time.
//!
//! * [`Engine::from_lists`] parses filter lists; [`Engine::check`] decides
//!   about one request; [`Engine::hidden_selectors`] lists the selectors to
//!   hide on a page.
//! * The process-wide engine ([`engine`], [`ensure_ready`],
//!   [`update_from_text`], [`load_user_lists`]) starts from the bundled
//!   EasyList and EasyPrivacy snapshots (see `docs/adblock.md`).
//!
//! Supported: `||`, `|`, `*`, `^`, plain substrings, `@@`, the type options
//! (`script`, `image`, `stylesheet`, `xmlhttprequest`, `subdocument`, `font`,
//! `media`, `websocket`, `ping`, `object`, `other` and their `~` negations),
//! `third-party` / `first-party`, `domain=`, `match-case`, `important`, the
//! site-wide `@@||host^$document|elemhide|generichide`, `##` and `#@#`
//! cosmetic filters. Skipped and counted: regular-expression filters,
//! `redirect`, `csp`, `removeparam`, `rewrite`, `popup`, procedural and
//! scriptlet cosmetic filters, HTML filters.

mod cosmetic;
mod network;
pub mod overlay;
mod table;

pub use cosmetic::{selector_key, DocKeys, INCLUDE_UNKEYED_GENERIC, MAX_UNKEYED_GENERIC};
pub use network::{RequestType, Skip};

use cosmetic::{CosmeticBuilder, CosmeticParse, Cosmetics};
use network::{Ctx, Index, IndexBuilder, Parsed, SITE_ELEMHIDE, SITE_GENERICHIDE};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// A request to decide about.
#[derive(Clone, Copy, Debug)]
pub struct RequestInfo<'a> {
    /// Absolute URL of the request.
    pub url: &'a str,
    /// Host of `url` (lower case).
    pub url_host: &'a str,
    /// Host of the page that makes the request.
    pub source_host: &'a str,
    pub request_type: RequestType,
    /// The request is cross-site relative to the page.
    pub third_party: bool,
}

/// Identifies the filter that decided (for `Engine::describe`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilterId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub blocked: bool,
    /// The blocking filter, or the exception that allowed the request.
    pub matched: Option<FilterId>,
    /// `matched` is an `@@` exception.
    pub exception: bool,
    /// The blocking filter carries `$important`.
    pub important: bool,
}

impl Decision {
    const ALLOW: Decision = Decision {
        blocked: false,
        matched: None,
        exception: false,
        important: false,
    };
}

/// What was read from one list.
#[derive(Clone, Debug, Default)]
pub struct ListStats {
    pub title: String,
    /// `! Version:` header.
    pub version: String,
    pub lines: usize,
    /// Network blocking filters (including `$important` ones).
    pub block: usize,
    pub important: usize,
    pub exceptions: usize,
    /// `@@||host^$document|elemhide|generichide`.
    pub site_exceptions: usize,
    pub cosmetic_hide: usize,
    pub cosmetic_exceptions: usize,
    /// Skipped lines by reason.
    pub unsupported: BTreeMap<&'static str, usize>,
}

impl ListStats {
    pub fn supported(&self) -> usize {
        self.block
            + self.exceptions
            + self.site_exceptions
            + self.cosmetic_hide
            + self.cosmetic_exceptions
    }
    pub fn unsupported_total(&self) -> usize {
        self.unsupported.values().sum()
    }
}

#[derive(Clone, Debug, Default)]
pub struct EngineStats {
    pub lists: Vec<ListStats>,
    pub network_filters: usize,
    pub host_keyed: usize,
    pub token_keyed: usize,
    /// Filters without a safe token, scanned for every request.
    pub fallback: usize,
    pub generic_cosmetic: usize,
    pub specific_cosmetic: usize,
    pub unkeyed_generic: usize,
    /// Estimated heap use of the engine, in bytes.
    pub memory_estimate: usize,
}

pub struct Engine {
    important: Index,
    block: Index,
    exceptions: Index,
    sites: HashMap<Box<str>, u8>,
    cosmetics: Cosmetics,
    stats: EngineStats,
}

const KIND_IMPORTANT: u32 = 0;
const KIND_BLOCK: u32 = 1 << 30;
const KIND_EXCEPTION: u32 = 2 << 30;
const KIND_MASK: u32 = 3 << 30;

#[derive(Default)]
struct Builder {
    important: IndexBuilder,
    block: IndexBuilder,
    exceptions: IndexBuilder,
    sites: HashMap<Box<str>, u8>,
    cosmetics: CosmeticBuilder,
    lists: Vec<ListStats>,
}

impl Builder {
    fn add_list(&mut self, text: &str) {
        let mut st = ListStats::default();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            st.lines += 1;
            if line.starts_with('!') {
                if n < 30 {
                    if let Some(v) = line.strip_prefix("! Version:") {
                        st.version = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("! Title:") {
                        st.title = v.trim().to_string();
                    }
                }
                st.lines -= 1;
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                st.lines -= 1;
                continue;
            }
            match cosmetic::parse_line(line) {
                CosmeticParse::Line(l) => {
                    let exception = l.exception;
                    match self.cosmetics.add(&l) {
                        Ok(()) if exception => st.cosmetic_exceptions += 1,
                        Ok(()) => st.cosmetic_hide += 1,
                        Err(()) => {
                            *st.unsupported.entry("cosmetic-domain-entity").or_default() += 1
                        }
                    }
                    continue;
                }
                CosmeticParse::Unsupported => {
                    *st.unsupported.entry("cosmetic-procedural").or_default() += 1;
                    continue;
                }
                CosmeticParse::No => {}
            }
            if line.contains("$$") {
                *st.unsupported.entry("html-filter").or_default() += 1;
                continue;
            }
            match network::parse(line) {
                Ok(Parsed::Filter {
                    exception: true,
                    filter,
                }) => {
                    st.exceptions += 1;
                    self.exceptions.push(filter);
                }
                Ok(Parsed::Filter {
                    exception: false,
                    filter,
                }) => {
                    st.block += 1;
                    if filter.important() {
                        st.important += 1;
                        self.important.push(filter);
                    } else {
                        self.block.push(filter);
                    }
                }
                Ok(Parsed::Site { host, flags }) => {
                    st.site_exceptions += 1;
                    *self.sites.entry(host.into()).or_default() |= flags;
                }
                Err(skip) => *st.unsupported.entry(skip.name()).or_default() += 1,
            }
        }
        self.lists.push(st);
    }

    fn finish(self) -> Engine {
        let important = self.important.finish();
        let block = self.block.finish();
        let exceptions = self.exceptions.finish();
        let cosmetics = self.cosmetics.finish();
        let mut stats = EngineStats {
            lists: self.lists,
            ..Default::default()
        };
        let mut mem = 0;
        for i in [&important, &block, &exceptions] {
            let s = i.stats();
            stats.network_filters += s.filters;
            stats.host_keyed += s.host_keyed;
            stats.token_keyed += s.token_keyed;
            stats.fallback += s.fallback;
            mem += s.memory;
        }
        stats.generic_cosmetic = cosmetics.generic_count;
        stats.specific_cosmetic = cosmetics.specific_count;
        stats.unkeyed_generic = cosmetics.unkeyed_count();
        stats.memory_estimate =
            mem + cosmetics.memory() + self.sites.iter().map(|(k, _)| k.len() + 32).sum::<usize>();
        Engine {
            important,
            block,
            exceptions,
            sites: self.sites,
            cosmetics,
            stats,
        }
    }
}

impl Engine {
    /// An engine that blocks nothing.
    pub fn empty() -> Engine {
        Builder::default().finish()
    }

    /// Parse filter lists (one text per list).
    pub fn from_lists(lists: &[&str]) -> Engine {
        let mut b = Builder::default();
        for l in lists {
            b.add_list(l);
        }
        b.finish()
    }

    pub fn stats(&self) -> &EngineStats {
        &self.stats
    }

    /// `SITE_*` flags of exceptions that apply to pages of `host`.
    fn page_flags(&self, host: &str) -> u8 {
        if self.sites.is_empty() {
            return 0;
        }
        let mut flags = 0;
        let mut h = host;
        loop {
            flags |= self.sites.get(h).copied().unwrap_or(0);
            match h.find('.') {
                Some(i) => h = &h[i + 1..],
                None => return flags,
            }
        }
    }

    /// Decide about a request. `@@` exceptions beat blocking filters unless
    /// the blocking filter is `$important`.
    pub fn check(&self, r: &RequestInfo) -> Decision {
        if self.page_flags(r.source_host) & network::SITE_DOCUMENT != 0 {
            return Decision::ALLOW;
        }
        let lower;
        let url: &str = if r.url.bytes().any(|b| b.is_ascii_uppercase()) {
            lower = r.url.to_ascii_lowercase();
            &lower
        } else {
            r.url
        };
        let b = url.as_bytes();
        let mut hs = url.find("://").map_or(0, |i| i + 3);
        let auth_end = url[hs..]
            .find(['/', '?', '#'])
            .map_or(url.len(), |i| hs + i);
        if let Some(at) = url[hs..auth_end].rfind('@') {
            hs += at + 1;
        }
        let ctx = Ctx {
            url: b,
            orig: r.url.as_bytes(),
            host_start: hs,
            host_end: auth_end,
            source_host: r.source_host,
            third_party: r.third_party,
            ty: r.request_type.bit(),
        };
        if let Some(id) = self.important.find(&ctx, r.url_host) {
            return Decision {
                blocked: true,
                matched: Some(FilterId(id | KIND_IMPORTANT)),
                exception: false,
                important: true,
            };
        }
        let Some(id) = self.block.find(&ctx, r.url_host) else {
            return Decision::ALLOW;
        };
        if let Some(e) = self.exceptions.find(&ctx, r.url_host) {
            return Decision {
                blocked: false,
                matched: Some(FilterId(e | KIND_EXCEPTION)),
                exception: true,
                important: false,
            };
        }
        Decision {
            blocked: true,
            matched: Some(FilterId(id | KIND_BLOCK)),
            exception: false,
            important: false,
        }
    }

    /// A readable form of a filter that decided (without its options).
    pub fn describe(&self, id: FilterId) -> Option<String> {
        let n = id.0 & !KIND_MASK;
        let f = match id.0 & KIND_MASK {
            KIND_IMPORTANT => self.important.describe(n),
            KIND_BLOCK => self.block.describe(n),
            _ => self.exceptions.describe(n),
        }?;
        Some(format!(
            "{}{}",
            if id.0 & KIND_MASK == KIND_EXCEPTION {
                "@@"
            } else {
                ""
            },
            f
        ))
    }

    /// Could any cosmetic selector apply to a page of `host`? (`false`:
    /// skip collecting the document's classes and ids.)
    pub fn cosmetics_possible(&self, host: &str) -> bool {
        self.page_flags(host) & (network::SITE_DOCUMENT | SITE_ELEMHIDE) == 0
            && self.cosmetics.possible(host)
    }

    /// Selectors to hide on a page of `host`, given the class names and ids
    /// that occur in it (see [`DocKeys`]).
    pub fn hidden_selectors(&self, host: &str, keys: &DocKeys) -> Vec<String> {
        let flags = self.page_flags(host);
        if flags & (network::SITE_DOCUMENT | SITE_ELEMHIDE) != 0 {
            return Vec::new();
        }
        self.cosmetics
            .select(host, keys, flags & SITE_GENERICHIDE == 0)
    }
}

// ---------------------------------------------------------------------------
// Bundled lists

static EASYLIST_GZ: &[u8] = include_bytes!("../lists/easylist.txt.gz");
static EASYPRIVACY_GZ: &[u8] = include_bytes!("../lists/easyprivacy.txt.gz");

/// The bundled lists: (file stem, download URL).
pub const LISTS: [(&str, &str); 2] = [
    ("easylist", "https://easylist.to/easylist/easylist.txt"),
    (
        "easyprivacy",
        "https://easylist.to/easylist/easyprivacy.txt",
    ),
];

fn gunzip(data: &[u8]) -> String {
    use std::io::Read;
    let mut s = String::new();
    let mut d = flate2::read::GzDecoder::new(data);
    let mut bytes = Vec::new();
    if d.read_to_end(&mut bytes).is_ok() {
        s = String::from_utf8_lossy(&bytes).into_owned();
    }
    s
}

/// Text of a bundled list (`"easylist"` or `"easyprivacy"`).
pub fn bundled_list(name: &str) -> Option<String> {
    match name {
        "easylist" => Some(gunzip(EASYLIST_GZ)),
        "easyprivacy" => Some(gunzip(EASYPRIVACY_GZ)),
        _ => None,
    }
}

/// The `! Version:` header of list text (`YYYYMMDDHHMM`).
pub fn list_version(text: &str) -> Option<&str> {
    text.lines()
        .take(30)
        .find_map(|l| l.strip_prefix("! Version:"))
        .map(str::trim)
}

fn newer(candidate: &str, than: &str) -> bool {
    match (candidate.parse::<u64>(), than.parse::<u64>()) {
        (Ok(a), Ok(b)) => a > b,
        _ => candidate > than,
    }
}

/// Reject text that cannot be a filter list (a download error page, a
/// truncated file). Returns the list's version.
pub fn validate_list(text: &str) -> Result<String, &'static str> {
    if !text.starts_with("[Adblock") {
        return Err("missing [Adblock Plus ...] header");
    }
    let v = list_version(text).ok_or("missing ! Version header")?;
    if text.lines().count() < 1000 {
        return Err("too few lines for a filter list");
    }
    Ok(v.to_string())
}

// ---------------------------------------------------------------------------
// Process-wide engine

static GLOBAL: RwLock<Option<Arc<Engine>>> = RwLock::new(None);
static BUILD: Mutex<()> = Mutex::new(());
static PROFILE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static BACKGROUND: OnceLock<()> = OnceLock::new();
static OVERRIDES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Directory with user copies of the lists: `<profile>/filters/<name>.txt`.
pub fn filters_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("filters")
}

/// Register the profile directory before building the engine.
pub fn configure_profile(profile_dir: &Path) {
    *PROFILE_DIR.lock().unwrap() = Some(profile_dir.to_path_buf());
}

/// A newer, valid user copy of list `name` in `dir`, if there is one.
fn user_text(name: &str, dir: &Path) -> Option<String> {
    let user = std::fs::read_to_string(dir.join(format!("{name}.txt"))).ok()?;
    let bundled = bundled_list(name).unwrap_or_default();
    match (validate_list(&user), list_version(&bundled)) {
        (Ok(uv), Some(bv)) if newer(&uv, bv) => Some(user),
        _ => None,
    }
}

/// The newer user copies of the lists in `<profile_dir>/filters/` as
/// `(name, text)`: what a process that cannot read the profile (a sandboxed
/// renderer) needs to build the same engine, see [`set_list_overrides`].
pub fn user_list_overrides(profile_dir: &Path) -> Vec<(String, String)> {
    let dir = filters_dir(profile_dir);
    LISTS.iter().filter_map(|(name, _)| user_text(name, &dir).map(|text| (name.to_string(), text))).collect()
}

/// Use these list texts instead of reading `<profile>/filters/` (the engine
/// is built from them and the bundled lists). Call before the engine is built.
pub fn set_list_overrides(lists: Vec<(String, String)>) {
    *OVERRIDES.lock().unwrap() = lists;
}

/// Text of one list of the default engine: the bundled copy unless a newer
/// downloaded copy exists (given by [`set_list_overrides`] or in the profile).
fn default_text(name: &str, dir: Option<&Path>) -> String {
    if let Some((_, text)) = OVERRIDES.lock().unwrap().iter().find(|(n, _)| n == name) {
        return text.clone();
    }
    if let Some(user) = dir.and_then(|dir| user_text(name, dir)) {
        return user;
    }
    bundled_list(name).unwrap_or_default()
}

/// Builds the default engine one list at a time: each list's text is freed
/// as soon as it is parsed (the engine keeps no copy of it).
fn build_default() -> Arc<Engine> {
    let dir = PROFILE_DIR.lock().unwrap().clone().map(|p| filters_dir(&p));
    let mut b = Builder::default();
    for (name, _) in LISTS {
        let text = default_text(name, dir.as_deref());
        b.add_list(&text);
    }
    Arc::new(b.finish())
}

/// The process-wide engine if it is built.
pub fn loaded_engine() -> Option<Arc<Engine>> {
    GLOBAL.read().unwrap().clone()
}

/// The process-wide engine if it is built. The first call starts building
/// it on a background thread and returns `None` until it is done (parsing
/// the bundled lists takes a few hundred milliseconds in a release build).
pub fn engine() -> Option<Arc<Engine>> {
    if let Some(e) = loaded_engine() {
        return Some(e);
    }
    start_background_load();
    None
}

/// Start building the process-wide engine on a background thread (once).
pub fn start_background_load() {
    BACKGROUND.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("adblock-init".into())
            .spawn(|| {
                ensure_ready();
            });
    });
}

/// The process-wide engine, built now if needed (waits for a background
/// build in progress). For command-line tools and measurements that must
/// not run with a half-ready blocker.
pub fn ensure_ready() -> Arc<Engine> {
    if let Some(e) = GLOBAL.read().unwrap().as_ref() {
        return e.clone();
    }
    let _g = BUILD.lock().unwrap();
    if let Some(e) = GLOBAL.read().unwrap().as_ref() {
        return e.clone();
    }
    let e = build_default();
    *GLOBAL.write().unwrap() = Some(e.clone());
    e
}

/// Replace the process-wide engine with one built from `lists`.
pub fn update_from_text(lists: &[&str]) -> Arc<Engine> {
    let e = Arc::new(Engine::from_lists(lists));
    *GLOBAL.write().unwrap() = Some(e.clone());
    e
}

/// Use the lists saved in `<profile_dir>/filters/` when they are newer than
/// the bundled ones, and rebuild the process-wide engine from them. Also
/// remembers the directory for later (lazy) builds. Returns the versions of
/// the user lists in use as `(name, version)`.
pub fn load_user_lists(profile_dir: &Path) -> Vec<(String, String)> {
    configure_profile(profile_dir);
    let dir = filters_dir(profile_dir);
    let mut used = Vec::new();
    for (name, _) in LISTS {
        if let Ok(user) = std::fs::read_to_string(dir.join(format!("{name}.txt"))) {
            if let (Ok(uv), Some(b)) = (validate_list(&user), bundled_list(name)) {
                if list_version(&b).is_some_and(|bv| newer(&uv, bv)) {
                    used.push((name.to_string(), uv));
                }
            }
        }
    }
    if !used.is_empty() {
        let _g = BUILD.lock().unwrap();
        let e = build_default();
        *GLOBAL.write().unwrap() = Some(e);
    }
    used
}

/// Validate downloaded list text, save it as `<profile_dir>/filters/<name>.txt`
/// (atomically). If the engine is already loaded, rebuild it with the newer
/// saved lists and the corresponding bundled fallbacks.
/// The network part (fetching [`LISTS`] URLs) lives in `rabbithole_net::blocker`.
pub fn install_downloaded(profile_dir: &Path, name: &str, text: &str) -> Result<String, String> {
    if !LISTS.iter().any(|(n, _)| *n == name) {
        return Err(format!("unknown list {name}"));
    }
    let version = validate_list(text).map_err(str::to_string)?;
    let _build = BUILD.lock().unwrap();
    let dir = filters_dir(profile_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{name}.txt.tmp"));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dir.join(format!("{name}.txt"))).map_err(|e| e.to_string())?;
    configure_profile(profile_dir);
    if loaded_engine().is_some() {
        let engine = build_default();
        *GLOBAL.write().unwrap() = Some(engine);
    }
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eng(lines: &str) -> Engine {
        Engine::from_lists(&[lines])
    }

    fn req<'a>(
        url: &'a str,
        host: &'a str,
        src: &'a str,
        ty: RequestType,
        third: bool,
    ) -> RequestInfo<'a> {
        RequestInfo {
            url,
            url_host: host,
            source_host: src,
            request_type: ty,
            third_party: third,
        }
    }

    #[test]
    fn exception_beats_block_unless_important() {
        let e = eng("||ads.test^\n@@||ads.test^$script\n||bad.test^$important\n@@||bad.test^\n");
        let r = e.check(&req(
            "https://ads.test/x.js",
            "ads.test",
            "p.test",
            RequestType::Script,
            true,
        ));
        assert!(!r.blocked && r.exception);
        assert_eq!(
            e.describe(r.matched.unwrap()).as_deref(),
            Some("@@||ads.test^")
        );
        let r = e.check(&req(
            "https://ads.test/x.png",
            "ads.test",
            "p.test",
            RequestType::Image,
            true,
        ));
        assert!(r.blocked && !r.important);
        let r = e.check(&req(
            "https://bad.test/x.png",
            "bad.test",
            "p.test",
            RequestType::Image,
            true,
        ));
        assert!(r.blocked && r.important);
        assert_eq!(
            e.describe(r.matched.unwrap()).as_deref(),
            Some("||bad.test^")
        );
    }

    #[test]
    fn site_wide_exceptions() {
        let e = eng("||ads.test^\n##.ad\n@@||friendly.test^$document\n@@||nocosm.test^$elemhide\n@@||nogen.test^$generichide\nnocosm.test,nogen.test##.sp\n");
        let k = DocKeys {
            classes: ["ad".to_string()].into(),
            ids: Default::default(),
        };
        let r = e.check(&req(
            "https://ads.test/x.js",
            "ads.test",
            "www.friendly.test",
            RequestType::Script,
            true,
        ));
        assert!(!r.blocked);
        assert!(
            e.check(&req(
                "https://ads.test/x.js",
                "ads.test",
                "other.test",
                RequestType::Script,
                true
            ))
            .blocked
        );
        assert!(e.hidden_selectors("nocosm.test", &k).is_empty());
        assert_eq!(e.hidden_selectors("nogen.test", &k), vec![".sp"]);
        assert_eq!(e.hidden_selectors("plain.test", &k), vec![".ad"]);
    }

    #[test]
    fn stats_count_unsupported() {
        let e = eng("[Adblock Plus 2.0]\n! Version: 1\n! Title: T\n||a.test^\n@@||b.test^\n||c.test^$redirect=x\n/re[0-9]/\n||d.test^$popup\nx.test#?#div:has(a)\n##.ad\ny.test$$script[tag-content=\"x\"]\n");
        let s = &e.stats().lists[0];
        assert_eq!((s.title.as_str(), s.version.as_str()), ("T", "1"));
        assert_eq!((s.block, s.exceptions, s.cosmetic_hide), (1, 1, 1));
        assert_eq!(s.unsupported_total(), 5);
        assert_eq!(s.unsupported["regex"], 1);
        assert_eq!(s.unsupported["html-filter"], 1);
    }

    #[test]
    fn ignores_url_case_and_userinfo() {
        let e = eng("||ads.test^\n/AdBanner$match-case\n");
        assert!(
            e.check(&req(
                "https://user:pw@ads.test/x",
                "ads.test",
                "p.test",
                RequestType::Script,
                true
            ))
            .blocked
        );
        assert!(
            e.check(&req(
                "https://ADS.test/x",
                "ads.test",
                "p.test",
                RequestType::Script,
                true
            ))
            .blocked
        );
        assert!(
            e.check(&req(
                "https://c.test/AdBanner",
                "c.test",
                "p.test",
                RequestType::Image,
                true
            ))
            .blocked
        );
        assert!(
            !e.check(&req(
                "https://c.test/adbanner",
                "c.test",
                "p.test",
                RequestType::Image,
                true
            ))
            .blocked
        );
    }

    #[test]
    fn list_validation_and_versions() {
        assert!(validate_list("<html>error</html>").is_err());
        assert!(validate_list("[Adblock Plus 2.0]\n! Version: 5\n").is_err());
        assert!(newer("202612090942", "202612090941"));
        assert!(!newer("202612090942", "202612090942"));
        assert!(newer("1000", "999"));
        let bundled = bundled_list("easylist").unwrap();
        assert!(validate_list(&bundled).is_ok());
        assert!(list_version(&bundled).is_some());
    }

    #[test]
    fn bundled_lists_block_well_known_trackers() {
        let e = Engine::from_lists(&[
            &bundled_list("easylist").unwrap(),
            &bundled_list("easyprivacy").unwrap(),
        ]);
        let blocked =
            |url: &str, host: &str, ty| e.check(&req(url, host, "news.test", ty, true)).blocked;
        assert!(blocked(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "pagead2.googlesyndication.com",
            RequestType::Script
        ));
        assert!(blocked(
            "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
            "securepubads.g.doubleclick.net",
            RequestType::Script
        ));
        assert!(!blocked(
            "https://www.example.org/index.html",
            "www.example.org",
            RequestType::Script
        ));
        assert!(!blocked(
            "https://cdn.example.org/app.js",
            "cdn.example.org",
            RequestType::Script
        ));
    }

    #[test]
    fn user_lists_prefer_newer_versions() {
        let dir = std::env::temp_dir().join(format!("rh-adblock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut text = String::from("[Adblock Plus 2.0]\n! Version: 999912312359\n! Title: EasyList\n||only-in-user-list.test^\n");
        for i in 0..1200 {
            text.push_str(&format!("||filler{i}.test^\n"));
        }
        assert_eq!(
            install_downloaded(&dir, "easylist", &text).as_deref(),
            Ok("999912312359")
        );
        assert!(install_downloaded(&dir, "bogus", &text).is_err());
        assert!(install_downloaded(&dir, "easylist", "not a list").is_err());
        assert!(loaded_engine().is_none());
        let e = ensure_ready();
        assert!(
            e.check(&req(
                "https://only-in-user-list.test/x",
                "only-in-user-list.test",
                "p.test",
                RequestType::Script,
                true
            ))
            .blocked
        );
        assert_eq!(
            load_user_lists(&dir),
            vec![("easylist".to_string(), "999912312359".to_string())]
        );
        let text = text.replace("999912312359", "999912312360")
            .replace("||only-in-user-list.test^", "page.test##.updated-rule");
        assert_eq!(
            install_downloaded(&dir, "easylist", &text).as_deref(),
            Ok("999912312360")
        );
        let e = loaded_engine().expect("the installed list refreshes the loaded engine");
        assert!(
            !e.check(&req(
                "https://only-in-user-list.test/x",
                "only-in-user-list.test",
                "p.test",
                RequestType::Script,
                true
            ))
            .blocked
        );
        let keys = DocKeys { classes: [String::from("updated-rule")].into(), ..DocKeys::default() };
        assert_eq!(e.hidden_selectors("page.test", &keys), vec![".updated-rule"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
