//! OpenType shaping of text runs with rustybuzz (a pure-Rust HarfBuzz
//! port): GSUB substitutions (ligatures — including the icon ligatures of
//! Material Icons / Symbols —, contextual forms of Arabic, conjuncts of
//! Indic scripts) and GPOS positioning (kerning, mark attachment).
//!
//! Results are cached per (face, text, features) in font units, so they
//! serve every font size.

use crate::facebytes::FaceBytes;
use crate::font::{FontContext, FontId};
use std::cell::RefCell;
use crate::fxhash::FxHashMap as HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// A font's decoration line metrics in px: (position upwards from the
/// baseline, thickness).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DecorationMetrics {
    pub underline: Option<(f32, f32)>,
    pub strikeout: Option<(f32, f32)>,
}

/// One shaped glyph in font units.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnitGlyph {
    pub glyph: u16,
    /// Byte offset of the cluster's first char in the run.
    pub cluster: u32,
    pub x_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
}

/// A shaped run (glyphs in visual order) and the face's units per em.
#[derive(Debug)]
pub(crate) struct UnitRun {
    pub glyphs: Vec<UnitGlyph>,
    pub upem: f32,
}

/// A rustybuzz face over SFNT bytes it keeps alive.
pub(crate) struct ShaperFace {
    // Declared first: dropped before the bytes it borrows.
    face: rustybuzz::Face<'static>,
    _data: FaceBytes,
}

impl ShaperFace {
    fn new(data: FaceBytes) -> Option<ShaperFace> {
        // SAFETY: the face borrows the heap buffer or file mapping of
        // `data`, which is never mutated, does not move when the `Rc` moves,
        // and lives as long as this struct (the face field is dropped first).
        let bytes: &'static [u8] = unsafe { std::slice::from_raw_parts(data.as_ptr(), data.len()) };
        let face = rustybuzz::Face::from_slice(bytes, data.index)?;
        Some(ShaperFace { face, _data: data })
    }
}

type PlanKey = (usize, rustybuzz::Direction, Option<rustybuzz::Script>, Option<rustybuzz::Language>, Vec<(u32, u32)>);

impl ShapingState {
    /// Drop the SFNT bytes held for shaping, the parsed shaper faces and
    /// plans and the shaped runs; all of it is rebuilt on demand.
    pub(crate) fn trim(&self) {
        self.cache.borrow_mut().clear();
        self.cache_len.set(0);
        self.plans.borrow_mut().clear();
        self.faces.borrow_mut().clear();
        self.data.borrow_mut().clear();
    }

    /// Sizes of the shaping state, for [`crate::font::FontMemory`]. `seen`
    /// collects the heap SFNT buffers (by address) so a buffer several holders
    /// share is counted once by the caller; `mapped` collects the mapped
    /// system font files (address -> length).
    pub(crate) fn detail(&self, seen: &mut std::collections::HashMap<usize, (usize, usize)>, mapped: &mut std::collections::HashMap<usize, usize>) -> ShapingDetail {
        let mut d = ShapingDetail::default();
        for (b, _, _) in self.data.borrow().values().flatten() {
            let (is_mapped, id, len) = b.identity();
            if is_mapped {
                mapped.insert(id, len);
            } else {
                seen.entry(id).or_insert((len, 0)).1 += 1;
            }
            d.data_entries += 1;
        }
        for runs in self.cache.borrow().values() {
            for (text, run) in runs {
                d.run_count += 1;
                d.run_bytes += text.len() + std::mem::size_of::<UnitRun>() + run.glyphs.capacity() * std::mem::size_of::<UnitGlyph>() + 48;
            }
        }
        d.shaper_faces = self.faces.borrow().len();
        d.plans = self.plans.borrow().len();
        d
    }

    /// (faces with loaded SFNT data, distinct heap bytes of that data). Bytes
    /// of mapped system font files are not heap: see [`Self::mapped_report`].
    pub(crate) fn data_report(&self) -> (usize, usize) {
        let (n, heap, _) = self.buffers();
        (n, heap)
    }

    /// (distinct mapped font files held, their mapped bytes; of which only the
    /// touched pages are resident, as reclaimable file cache).
    pub(crate) fn mapped_report(&self) -> (usize, usize) {
        let (_, _, (n, bytes)) = self.buffers();
        (n, bytes)
    }

    fn buffers(&self) -> (usize, usize, (usize, usize)) {
        let data = self.data.borrow();
        let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let (mut n, mut heap, mut mn, mut mbytes) = (0, 0, 0, 0);
        for (b, _, _) in data.values().flatten() {
            let (mapped, id, len) = b.identity();
            if seen.insert(id) {
                if mapped {
                    mn += 1;
                    mbytes += len;
                } else {
                    n += 1;
                    heap += len;
                }
            }
        }
        (n, heap, (mn, mbytes))
    }
}

/// Opens font file `path` of the installed catalog (see
/// [`install_system_font_catalog`]); the process may not be able to open paths.
#[cfg(any(unix, windows))]
type FontOpener = Box<dyn Fn(&std::path::Path) -> Option<Arc<std::fs::File>> + Send + Sync>;

#[cfg(any(unix, windows))]
static FONT_OPENER: std::sync::OnceLock<FontOpener> = std::sync::OnceLock::new();

/// Install the system font catalog of a process that cannot scan or open
/// font files itself (a sandboxed renderer): `faces` are what
/// [`FontContext::load_system_fonts`](crate::font::FontContext::load_system_fonts)
/// registers instead of scanning the directories, and `open` returns the
/// file of a face's `path` (opaque to this crate: whatever the catalog uses to
/// name the file) when its data is first needed. The caller bounds and
/// reopens descriptors as it sees fit; the data is read on demand with
/// positional reads, only for the faces pages use. Must run before the first scan;
/// returns false (and changes nothing) when a catalog is already installed.
#[cfg(any(unix, windows))]
pub fn install_system_font_catalog(faces: Vec<crate::font_ext::sysfonts::SystemFace>, open: FontOpener) -> bool {
    if FONT_OPENER.set(open).is_err() {
        return false;
    }
    crate::font_ext::sysfonts::install_catalog(faces)
}

/// Face bytes of a catalog file. Each call supplies an explicit file offset.
#[cfg(any(unix, windows))]
fn opened_face_bytes(path: &std::path::Path, index: u32) -> Option<Vec<u8>> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    let file = FONT_OPENER.get()?(path)?;
    // No `metadata()`: it uses `statx`, which a seccomp filter may refuse
    // (EPERM, not handled by std). Read with `pread` until the end instead.
    let mut data = Vec::new();
    let mut chunk = vec![0u8; 1 << 20];
    loop {
        #[cfg(unix)]
        let n = file.read_at(&mut chunk, data.len() as u64).ok()?;
        #[cfg(windows)]
        let n = file.seek_read(&mut chunk, data.len() as u64).ok()?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        if data.len() > 512 * 1024 * 1024 {
            return None;
        }
    }
    crate::font_ext::sfnt::extract_face(&data, index)
}

/// Unicode coverage of a system face as sorted inclusive code point ranges,
/// read from its `cmap` table alone (a few KiB) and kept for the process:
/// fallback searches test candidate faces with it instead of loading each
/// candidate's whole file. `None`: the coverage cannot be read (the caller
/// loads the face instead).
#[cfg(any(unix, windows))]
fn system_face_ranges(path: &std::path::Path, index: u32) -> Option<Arc<Vec<(u32, u32)>>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Ranges = Option<Arc<Vec<(u32, u32)>>>;
    static COVER: OnceLock<Mutex<HashMap<(std::path::PathBuf, u32), Ranges>>> = OnceLock::new();
    let cache = COVER.get_or_init(Default::default);
    let key = (path.to_path_buf(), index);
    if let Some(r) = cache.lock().ok().and_then(|c| c.get(&key).cloned()) {
        return r;
    }
    let ranges = read_cmap_ranges(path, index).map(Arc::new);
    if let Ok(mut c) = cache.lock() {
        c.insert(key, ranges.clone());
    }
    ranges
}

#[cfg(any(unix, windows))]
fn read_cmap_ranges(path: &std::path::Path, index: u32) -> Option<Vec<(u32, u32)>> {
    let index = index & 0xffff; // (an instance has the characters of its font)
    use crate::font_ext::sfnt::{face_offset, find_table, rd16, table_directory};
    let file: Arc<std::fs::File> = match FONT_OPENER.get() {
        Some(open) => open(path)?,
        None => Arc::new(std::fs::File::open(path).ok()?),
    };
    let read = |off: u64, len: usize, exact: bool| pread_exact(&file, off, len, exact);
    let head = read(0, 4096, false)?;
    let base = face_offset(&head, index)?;
    let hdr = read(base as u64, 12, true)?;
    let n = rd16(&hdr, 4)? as usize;
    let dir_bytes = read(base as u64, 12 + n * 16, true)?;
    let dir = table_directory(&dir_bytes, 0)?;
    let cmap = find_table(&dir, b"cmap")?;
    let data = read(cmap.offset as u64, cmap.length as usize, true)?;
    let table = rustybuzz::ttf_parser::cmap::Table::parse(&data)?;
    let mut points: Vec<u32> = Vec::new();
    for sub in table.subtables {
        if sub.is_unicode() {
            sub.codepoints(|c| points.push(c));
        }
    }
    points.sort_unstable();
    points.dedup();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for c in points {
        match ranges.last_mut() {
            Some(r) if r.1 + 1 == c => r.1 = c,
            _ => ranges.push((c, c)),
        }
    }
    ranges.shrink_to_fit();
    Some(ranges)
}

/// Does the system font file face `index` map `ch` (by its `cmap` alone)?
/// `None` when that cannot be determined without loading the face.
pub(crate) fn system_face_maps(path: &std::path::Path, index: u32, ch: char) -> Option<bool> {
    #[cfg(any(unix, windows))]
    {
        let r = system_face_ranges(path, index)?;
        let c = ch as u32;
        let i = r.partition_point(|&(_, hi)| hi < c);
        Some(r.get(i).is_some_and(|&(lo, _)| lo <= c))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, index, ch);
        None
    }
}

/// The extent of a font file that holds its tables, from the table
/// directories of its faces (no `stat`: a sandboxed process may not call it).
#[cfg(unix)]
fn sfnt_extent(file: &std::fs::File) -> Option<usize> {
    use crate::font_ext::sfnt::{face_offset, rd16, rd32, table_directory};
    let head = pread_exact(file, 0, 4096, false)?;
    let count = if head.starts_with(b"ttcf") { rd32(&head, 8)?.min(64) } else { 1 };
    let mut end = 0usize;
    for index in 0..count {
        let base = face_offset(&head, index)?;
        let hdr = pread_exact(file, base as u64, 12, true)?;
        let n = rd16(&hdr, 4)? as usize;
        let dir = table_directory(&pread_exact(file, base as u64, 12 + n * 16, true)?, 0)?;
        for t in dir {
            end = end.max((t.offset as usize).checked_add(t.length as usize)?);
        }
    }
    Some(end)
}

#[cfg(any(unix, windows))]
fn pread_exact(file: &std::fs::File, off: u64, len: usize, exact: bool) -> Option<Vec<u8>> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    if len > 32 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; len];
    let mut got = 0;
    while got < len {
        #[cfg(unix)]
        let n = file.read_at(&mut buf[got..], off + got as u64).ok()?;
        #[cfg(windows)]
        let n = file.seek_read(&mut buf[got..], off + got as u64).ok()?;
        if n == 0 {
            break;
        }
        got += n;
    }
    if exact && got < len {
        return None;
    }
    buf.truncate(got);
    Some(buf)
}

/// The file a system face lives in: from the installed catalog's opener or
/// opened directly.
#[cfg(unix)]
fn open_system_file(path: &std::path::Path) -> Option<Arc<std::fs::File>> {
    match FONT_OPENER.get() {
        Some(open) => open(path),
        None => Some(Arc::new(std::fs::File::open(path).ok()?)),
    }
}

/// Read-only mapping of a system font file, shared by every thread of the
/// process (all faces of a collection share one); weak: the mapping goes
/// when the last user drops it.
#[cfg(unix)]
fn shared_mapping(path: &std::path::Path) -> Option<Arc<crate::facebytes::Mapping>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, Weak};
    static MAPS: OnceLock<Mutex<HashMap<std::path::PathBuf, Weak<crate::facebytes::Mapping>>>> = OnceLock::new();
    let cache = MAPS.get_or_init(Default::default);
    if let Some(m) = cache.lock().ok().and_then(|c| c.get(path).and_then(Weak::upgrade)) {
        return Some(m);
    }
    let file = open_system_file(path)?;
    let extent = sfnt_extent(&file)?;
    let map = Arc::new(crate::facebytes::Mapping::new(&file, extent)?);
    if let Ok(mut c) = cache.lock() {
        c.retain(|_, w| w.strong_count() > 0);
        c.insert(path.to_path_buf(), Arc::downgrade(&map));
    }
    Some(map)
}

/// The `index` of a system face that stands for the instance of a variable
/// font at `weight`, in text size: the upper half holds the weight.
pub(crate) fn instance_index(index: u32, weight: u16) -> u32 {
    index & 0xffff | u32::from(weight) << 16
}

fn instance_weight(index: u32) -> Option<f32> {
    Some(index >> 16).filter(|w| *w > 0).map(|w| w as f32)
}

/// Bytes of a system font face: a shared read-only file mapping on unix (the
/// face is parsed in place by its collection index), else a heap copy of
/// the extracted face.
pub(crate) fn shared_face_bytes(path: &std::path::Path, index: u32) -> Option<FaceBytes> {
    #[cfg(unix)]
    if let Some(map) = shared_mapping(path).filter(|_| instance_weight(index).is_none()) {
        let fb = FaceBytes::mapped(map, index);
        // Only a face that parses in place is served from the mapping.
        if rustybuzz::ttf_parser::Face::parse(&fb, index).is_ok() {
            return Some(fb);
        }
    }
    shared_heap_face_bytes(path, index).map(FaceBytes::heap)
}

/// SFNT bytes of a system font face, shared by every thread of the process
/// (each tab's content thread has its own font context; reading the files
/// once per thread multiplied big CJK / emoji faces). Entries are weak: the
/// memory goes when the last user drops it. With a catalog installed
/// ([`install_system_font_catalog`]) files come only from its opener.
fn shared_heap_face_bytes(path: &std::path::Path, index: u32) -> Option<Arc<Vec<u8>>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, Weak};
    static CACHE: OnceLock<Mutex<HashMap<(std::path::PathBuf, u32), Weak<Vec<u8>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = (path.to_path_buf(), index);
    if let Some(b) = cache.lock().ok().and_then(|c| c.get(&key).and_then(Weak::upgrade)) {
        return Some(b);
    }
    // Read outside the lock; a racing thread may read it too, the later
    // insert simply replaces the entry.
    if let Some(weight) = instance_weight(index) {
        let whole = shared_face_bytes(path, index & 0xffff)?;
        // Sizes share the instance: the lowest optical size is the one for
        // running text, and the tracking that of 15 px.
        use crate::font_ext::instance::{instantiate_tracked, tracking};
        let made = instantiate_tracked(&whole, &[(*b"wght", weight), (*b"opsz", 1.0)], tracking(&whole, 15.0));
        let bytes = Arc::new(made.unwrap_or_else(|| whole.to_vec()));
        if let Ok(mut c) = cache.lock() {
            c.insert(key, Arc::downgrade(&bytes));
        }
        return Some(bytes);
    }
    #[cfg(any(unix, windows))]
    let installed = FONT_OPENER.get().is_some();
    #[cfg(not(any(unix, windows)))]
    let installed = false;
    let face = if installed {
        #[cfg(any(unix, windows))]
        {
            opened_face_bytes(path, index)?
        }
        #[cfg(not(any(unix, windows)))]
        {
            return None;
        }
    } else {
        let data = std::fs::read(path).ok()?;
        crate::font_ext::sfnt::extract_face(&data, index)?
    };
    let bytes = Arc::new(face);
    if let Ok(mut c) = cache.lock() {
        c.retain(|_, w| w.strong_count() > 0);
        c.insert(key, Arc::downgrade(&bytes));
    }
    Some(bytes)
}

/// What [`ShapingState::detail`] measures.
#[derive(Default)]
pub(crate) struct ShapingDetail {
    pub data_entries: usize,
    pub run_count: usize,
    /// Estimate: text key + run header + glyphs + hash map entry overhead.
    pub run_bytes: usize,
    pub shaper_faces: usize,
    pub plans: usize,
}

/// Per-face data needed by the shaper.
#[derive(Default)]
pub(crate) struct ShapingState {
    /// Face index → SFNT bytes (None: unavailable) and whether the face
    /// has layout tables worth shaping with (GSUB / GPOS / kern).
    data: RefCell<HashMap<usize, Option<(FaceBytes, bool, bool)>>>,
    /// Shaped runs by (face, features and direction key), then text.
    cache: RefCell<HashMap<(usize, u8), HashMap<Box<str>, Arc<UnitRun>>>>,
    /// Runs in `cache`.
    cache_len: std::cell::Cell<usize>,
    /// Parsed shaper faces (their GSUB/GPOS accelerators are costly to
    /// build), by base face.
    faces: RefCell<HashMap<usize, Rc<ShaperFace>>>,
    /// Shape plans by base face, direction, script, language and features
    /// (building a plan compiles the face's feature lookups).
    plans: RefCell<HashMap<PlanKey, Rc<rustybuzz::ShapePlan>>>,
    /// Faces that are another face shaped with OpenType features (CSS
    /// `font-feature-settings` / `font-variant-*`): face → (base, features).
    pub(crate) variants: RefCell<HashMap<usize, (usize, Rc<[FontFeature]>)>>,
    /// (base face, features, fallback chain) → variant face.
    pub(crate) variant_ids: RefCell<HashMap<(usize, Rc<[FontFeature]>, Option<Rc<[usize]>>), usize>>,
    /// Variant face → the faces of the later families of its `font-family`
    /// list, for characters outside its family's unicode-ranges.
    pub(crate) chains: RefCell<HashMap<usize, Rc<[usize]>>>,
    /// Default features of a face (`@font-face { font-feature-settings }`).
    pub(crate) face_features: RefCell<HashMap<usize, Rc<[FontFeature]>>>,
    /// Face → the printable ASCII characters it renders itself (bit per
    /// code point), for [`FontContext::fallback_faces`].
    pub(crate) ascii_cover: RefCell<HashMap<usize, u128>>,
    /// Has any face metric overrides (`@font-face` descriptors)?
    pub(crate) any_metric_overrides: std::cell::Cell<bool>,
    /// (face, tag) → does the face's GSUB have that feature?
    gsub_features: RefCell<HashMap<(usize, [u8; 4]), bool>>,
}

/// The `ascent-override`, `descent-override` and `line-gap-override`
/// descriptors of an `@font-face` rule (CSS Fonts 4 §4.11), as fractions
/// of the used font size; `None` keeps the font's own metric.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MetricOverrides {
    pub ascent: Option<f32>,
    pub descent: Option<f32>,
    pub line_gap: Option<f32>,
}

impl MetricOverrides {
    pub fn is_empty(&self) -> bool {
        self.ascent.is_none() && self.descent.is_none() && self.line_gap.is_none()
    }
}

/// An OpenType feature setting: tag and value (0 = off, 1 = on, or an
/// alternate index).
pub type FontFeature = ([u8; 4], u32);

/// A pseudo feature carrying an OpenType language system tag (the value,
/// big-endian) for the shaper.
pub const LANGUAGE_TAG: &[u8; 4] = b"\0lng";

/// Font features requested for a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShapeFeatures {
    /// Disable common/contextual ligatures (`letter-spacing` other than 0,
    /// `font-variant-ligatures: none`).
    pub no_ligatures: bool,
    /// Disable kerning (`font-kerning: none`).
    pub no_kerning: bool,
}

impl ShapeFeatures {
    pub(crate) fn key(self) -> u8 {
        (self.no_ligatures as u8) | ((self.no_kerning as u8) << 1)
    }
}

impl FontContext {
    /// The face a feature variant shapes with (the face itself otherwise).
    pub(crate) fn variant_base(&self, idx: usize) -> usize {
        let variants = self.shaping.variants.borrow();
        if variants.is_empty() {
            return idx;
        }
        variants.get(&idx).map(|v| v.0).unwrap_or(idx)
    }

    /// Does `font` substitute glyphs for the OpenType feature `tag` (e.g.
    /// `smcp`: real small capitals instead of synthesized ones)?
    pub fn has_feature(&self, font: FontId, tag: [u8; 4]) -> bool {
        let base = self.variant_base(font.0);
        if let Some(&v) = self.shaping.gsub_features.borrow().get(&(base, tag)) {
            return v;
        }
        let v = self
            .shaping_data(base)
            .and_then(|(b, _, _)| {
                let face = rustybuzz::ttf_parser::Face::parse(&b, b.index).ok()?;
                let gsub = face.tables().gsub?;
                let want = rustybuzz::ttf_parser::Tag::from_bytes(&tag);
                Some(gsub.features.into_iter().any(|f| f.tag == want))
            })
            .unwrap_or(false);
        self.shaping.gsub_features.borrow_mut().insert((base, tag), v);
        v
    }

    /// Default OpenType features of a face (the `font-feature-settings`
    /// descriptor of its `@font-face` rule).
    pub fn set_face_features(&self, font: FontId, features: &[FontFeature]) {
        self.shaping.face_features.borrow_mut().insert(font.0, Rc::from(features));
    }

    /// The `@font-face` metric overrides of a face (of its base face for
    /// a feature variant).
    pub(crate) fn metric_overrides(&self, idx: usize) -> Option<MetricOverrides> {
        if !self.shaping.any_metric_overrides.get() {
            return None;
        }
        let base = self.variant_base(idx);
        let faces = self.faces.borrow();
        faces.get(base).map(|s| s.metric_overrides).filter(|o| !o.is_empty())
    }

    /// `font` shaped with OpenType `features` (an unbound copy of the
    /// face; the same id for the same request). Features apply to the runs
    /// this face renders, not to fallback faces.
    pub fn with_features(&self, font: FontId, features: &[FontFeature]) -> FontId {
        if features.is_empty() {
            return font;
        }
        let base = self.variant_base(font.0);
        // The face's own defaults come first; the element's settings win.
        let mut merged: Vec<FontFeature> = self.shaping.face_features.borrow().get(&base).map(|f| f.to_vec()).unwrap_or_default();
        for f in features {
            merged.retain(|g| g.0 != f.0);
            merged.push(*f);
        }
        let chain = self.shaping.chains.borrow().get(&font.0).cloned();
        self.variant(base, Rc::from(merged), chain).unwrap_or(font)
    }

    /// Punctuation can come from a later face of a CSS font-family list.
    /// Apply its half-width metrics there too, preserving each face's defaults.
    pub fn with_punctuation_trim(&self, font: FontId, features: &[FontFeature]) -> FontId {
        let chain = self.shaping.chains.borrow().get(&font.0).cloned();
        let mut settings = features.to_vec();
        settings.extend([(*b"halt", 1), (*b"vhal", 1)]);
        let primary = self.with_features(font, &settings);
        let Some(chain) = chain else { return primary };
        let fallbacks = chain.iter().map(|&face| if face == crate::font_ext::PRIVATE_USE_ONLY { face } else { self.with_features(FontId(face), &settings).0 }).collect();
        self.with_chain(primary, fallbacks)
    }

    /// `font` falling back to `chain` (the faces chosen for the later
    /// families of a `font-family` list) for characters outside the
    /// unicode-ranges of its family (CSS Fonts 4 §5.2: such characters
    /// use the next family).
    pub(crate) fn with_chain(&self, font: FontId, chain: Vec<usize>) -> FontId {
        let base = self.variant_base(font.0);
        let feats = self.shaping.variants.borrow().get(&font.0).map(|v| v.1.clone());
        let feats = feats.or_else(|| self.shaping.face_features.borrow().get(&base).cloned()).unwrap_or_else(|| Rc::from(Vec::new()));
        self.variant(base, feats, Some(Rc::from(chain))).unwrap_or(font)
    }

    /// An unbound copy of face `base` shaped with `feats` and falling back
    /// to `chain` (the same id for the same request).
    fn variant(&self, base: usize, feats: Rc<[FontFeature]>, chain: Option<Rc<[usize]>>) -> Option<FontId> {
        let key = (base, feats.clone(), chain.clone());
        if let Some(&id) = self.shaping.variant_ids.borrow().get(&key) {
            return Some(FontId(id));
        }
        // Copies share the parsed font.
        let _ = self.try_face(base);
        let idx = {
            let mut faces = self.faces.borrow_mut();
            let slot = faces.get(base)?;
            let copy = crate::font::FaceSlot {
                name: slot.name.clone(),
                family: slot.family.clone(),
                family_lower: slot.family_lower.clone(),
                weight: slot.weight,
                weight_hi: slot.weight_hi,
                italic: slot.italic,
                stretch: slot.stretch,
                generic: slot.generic,
                unicode_range: slot.unicode_range.clone(),
                metric_overrides: slot.metric_overrides,
                source: match &slot.source {
                    crate::font::FaceSource::Bytes(b) => crate::font::FaceSource::Bytes(Arc::clone(b)),
                    crate::font::FaceSource::Static(b) => crate::font::FaceSource::Static(b),
                    crate::font::FaceSource::Path(p, i) => crate::font::FaceSource::Path(p.clone(), *i),
                },
                font: RefCell::new(slot.font.borrow().clone()),
                failed: std::cell::Cell::new(slot.failed.get()),
            };
            faces.push(copy);
            faces.len() - 1
        };
        self.shaping.variants.borrow_mut().insert(idx, (base, feats));
        if let Some(chain) = chain {
            self.shaping.chains.borrow_mut().insert(idx, chain);
        }
        self.shaping.variant_ids.borrow_mut().insert(key, idx);
        Some(FontId(idx))
    }

    /// SFNT bytes of a face and whether it has OpenType layout tables.
    fn shaping_data(&self, idx: usize) -> Option<(FaceBytes, bool, bool)> {
        let idx = self.variant_base(idx);
        if let Some(d) = self.shaping.data.borrow().get(&idx) {
            return d.clone();
        }
        let bytes = {
            let faces = self.faces.borrow();
            faces.get(idx).and_then(|slot| match &slot.source {
                crate::font::FaceSource::Bytes(b) => Some(FaceBytes::heap(Arc::clone(b))),
                crate::font::FaceSource::Static(b) => Some(FaceBytes::from_static(b)),
                crate::font::FaceSource::Path(p, index) => {
                    shared_face_bytes(p, *index)
                }
            })
        };
        let entry = bytes.and_then(|b| {
            let face = rustybuzz::ttf_parser::Face::parse(&b, b.index).ok()?;
            let t = face.tables();
            let layout = t.gsub.is_some() || t.gpos.is_some() || t.kern.is_some();
            let color = t.colr.is_some() || t.cbdt.is_some() || t.sbix.is_some();
            Some((b.clone(), layout, color))
        });
        self.shaping.data.borrow_mut().insert(idx, entry.clone());
        entry
    }

    /// Does this face have OpenType layout tables?
    pub(crate) fn wants_shaping(&self, idx: usize) -> bool {
        self.shaping_data(idx).map(|(_, l, _)| l).unwrap_or(false)
    }

    /// Does this face have color glyphs (COLR / CBDT / sbix)?
    pub(crate) fn has_color_tables(&self, idx: usize) -> bool {
        self.shaping_data(idx).map(|(_, _, c)| c).unwrap_or(false)
    }

    /// The font's underline and strikeout metrics at `size`, in px:
    /// `(underline position, underline thickness, strikeout position,
    /// strikeout thickness)`, positions measured upwards from the baseline
    /// (an underline below the baseline has a negative position).
    pub fn decoration_metrics(&self, font: crate::FontId, size: f32, variations: &[([u8; 4], f32)]) -> DecorationMetrics {
        let mut m = DecorationMetrics::default();
        let Some(b) = self.face_bytes(font.0) else { return m };
        let Ok(mut face) = rustybuzz::ttf_parser::Face::parse(&b, b.index) else { return m };
        for (tag, v) in variations {
            let _ = face.set_variation(rustybuzz::ttf_parser::Tag::from_bytes(tag), *v);
        }
        let upem = face.units_per_em() as f32;
        if upem <= 0.0 {
            return m;
        }
        let k = size / upem;
        if let Some(u) = face.underline_metrics() {
            m.underline = Some((u.position as f32 * k, u.thickness as f32 * k));
        }
        if let Some(s) = face.strikeout_metrics() {
            m.strikeout = Some((s.position as f32 * k, s.thickness as f32 * k));
        }
        m
    }

    /// HTML text-entry controls reserve an average advance per character
    /// and one maximum advance. Read both from the same primary font.
    /// Letter spacing and the actual value play no part in this measure.
    pub fn text_entry_width(&self, font: FontId, size: f32, columns: u32) -> f32 {
        use rustybuzz::ttf_parser::{Face, Tag};
        let font = self.first_available_face(font);
        let metrics = self.face_bytes(font.0).and_then(|b| {
            let face = Face::parse(&b, b.index).ok()?;
            let word = |tag, offset| {
                let table = face.raw_face().table(Tag::from_bytes(tag))?;
                let bytes = table.get(offset..offset + 2)?;
                Some(u16::from_be_bytes([bytes[0], bytes[1]]))
            };
            let em = face.units_per_em() as f32;
            let average = word(b"OS/2", 2)
                .map(|w| w as i16)
                .filter(|&w| w > 0)
                .map(|w| w as f32)
                .or_else(|| face.glyph_hor_advance(face.glyph_index('0')?).filter(|&w| w > 0).map(|w| w as f32))?;
            let max = word(b"hhea", 10).map_or(average, |w| average.max(w as f32));
            Some((average / em, max / em))
        });
        let (average, max) = metrics.unwrap_or((0.5, 1.0));
        (columns.saturating_sub(1) as f32 * average + max) * size
    }

    /// `ch` (advance of "0") and `ex` (x-height) of the font chosen for a
    /// family list, in em (CSS Values 4 §6.1.1; 0.5em when unknown).
    /// Also `ic` (advance of U+6C34), 1em when the font lacks it.
    pub fn unit_metrics(&self, families: &[String], generic: crate::Family, weight: u16, italic: bool) -> (f32, f32, f32) {
        let font = self.first_available(families, generic, weight, italic);
        let Some(b) = self.face_bytes(font.0) else { return (0.5, 0.5, 1.0) };
        let Ok(face) = rustybuzz::ttf_parser::Face::parse(&b, b.index) else { return (0.5, 0.5, 1.0) };
        let upem = face.units_per_em() as f32;
        if upem <= 0.0 {
            return (0.5, 0.5, 1.0);
        }
        // A mapped glyph counts even with a zero advance.
        let adv = |c: char| face.glyph_index(c).map(|g| face.glyph_hor_advance(g).unwrap_or(0) as f32 / upem);
        let ch = adv('0').unwrap_or(0.5);
        let ic = adv('\u{6C34}').unwrap_or(1.0);
        let ex = face
            .x_height()
            .map(|v| v as f32)
            .filter(|v| *v > 0.0)
            .or_else(|| {
                let g = face.glyph_index('x')?;
                face.glyph_bounding_box(g).map(|r| r.y_max as f32)
            })
            .map(|xh| xh / upem)
            .unwrap_or(0.5);
        (ch, ex, ic)
    }

    /// The first available font of a `font-family` list: the first one
    /// that has a space glyph.
    pub fn first_available(&self, families: &[String], generic: crate::Family, weight: u16, italic: bool) -> FontId {
        for i in 0..families.len() {
            let f = self.select_family(&families[i..], generic, weight, italic);
            let has_space = self
                .face_bytes(f.0)
                .and_then(|b| rustybuzz::ttf_parser::Face::parse(&b, b.index).ok().map(|face| face.glyph_index(' ').is_some()))
                .unwrap_or(true);
            if has_space {
                return f;
            }
        }
        self.select(generic, weight, italic)
    }

    /// The ascent, descent and line gap (in em) of the first available
    /// font of a `font-family` list (for `line-height: normal` in style
    /// computations: the `lh` unit, percentages of the line height).
    pub fn unit_line_metrics(&self, families: &[String], generic: crate::Family, weight: u16, italic: bool) -> crate::LineMetrics {
        let font = if families.is_empty() { self.select(generic, weight, italic) } else { self.select_family(families, generic, weight, italic) };
        self.line_metrics(font, 1.0)
    }

    /// Cap height of the primary face in em (OS/2 sCapHeight, else the
    /// height of `H`).
    pub fn cap_height_em(&self, families: &[String], generic: crate::Family, weight: u16, italic: bool) -> Option<f32> {
        let font = if families.is_empty() { self.select(generic, weight, italic) } else { self.select_family(families, generic, weight, italic) };
        let b = self.face_bytes(font.0)?;
        let face = rustybuzz::ttf_parser::Face::parse(&b, b.index).ok()?;
        let upem = face.units_per_em() as f32;
        let cap = face.capital_height().map(|v| v as f32).filter(|v| *v > 0.0).or_else(|| {
            let g = face.glyph_index('H')?;
            face.glyph_bounding_box(g).map(|r| r.y_max as f32)
        })?;
        (upem > 0.0).then(|| cap / upem)
    }

    /// x-height of the primary face in em (OS/2 sxHeight, else the height of
    /// `x`), for the `ex` edge of `text-box-edge`. Like [`Self::cap_height_em`]
    /// it does not skip a primary font that has no space glyph.
    pub fn x_height_em(&self, families: &[String], generic: crate::Family, weight: u16, italic: bool) -> Option<f32> {
        let font = if families.is_empty() { self.select(generic, weight, italic) } else { self.select_family(families, generic, weight, italic) };
        let b = self.face_bytes(font.0)?;
        let face = rustybuzz::ttf_parser::Face::parse(&b, b.index).ok()?;
        let upem = face.units_per_em() as f32;
        let x = face.x_height().map(|v| v as f32).filter(|v| *v > 0.0).or_else(|| {
            let g = face.glyph_index('x')?;
            face.glyph_bounding_box(g).map(|r| r.y_max as f32)
        })?;
        (upem > 0.0).then(|| x / upem)
    }

    /// The face's SFNT bytes.
    pub(crate) fn face_bytes(&self, idx: usize) -> Option<FaceBytes> {
        self.shaping_data(idx).map(|(b, _, _)| b)
    }

    /// Shape `text` with face `idx` (cached). None when the face cannot be
    /// parsed by the shaper.
    pub(crate) fn shape_units(&self, idx: usize, text: &str, features: ShapeFeatures, rtl: Option<bool>) -> Option<Arc<UnitRun>> {
        let dir_key = match rtl {
            None => 0u8,
            Some(false) => 4,
            Some(true) => 8,
        };
        let key = (idx, features.key() | dir_key);
        if let Some(r) = self.shaping.cache.borrow().get(&key).and_then(|m| m.get(text)) {
            return Some(Arc::clone(r));
        }
        let base = self.variant_base(idx);
        let shaper = {
            let cached = self.shaping.faces.borrow().get(&base).cloned();
            match cached {
                Some(f) => f,
                None => {
                    let (data, _, _) = self.shaping_data(idx)?;
                    let f = Rc::new(ShaperFace::new(data)?);
                    self.shaping.faces.borrow_mut().insert(base, Rc::clone(&f));
                    f
                }
            }
        };
        let face = &shaper.face;
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(text);
        buf.guess_segment_properties();
        if let Some(r) = rtl {
            buf.set_direction(if r { rustybuzz::Direction::RightToLeft } else { rustybuzz::Direction::LeftToRight });
        }
        let mut feats = Vec::new();
        let extra: Option<Rc<[FontFeature]>> = self.shaping.variants.borrow().get(&idx).map(|v| v.1.clone()).or_else(|| self.shaping.face_features.borrow().get(&idx).cloned());
        if let Some(extra) = extra {
            for (tag, value) in extra.iter() {
                if tag == LANGUAGE_TAG {
                    // An OpenType language system (`font-language-override`);
                    // registered tags are upper case, others match nothing.
                    if value.to_be_bytes().iter().any(|b| b.is_ascii_lowercase()) {
                        continue;
                    }
                    let ot: String = value.to_be_bytes().iter().filter(|b| **b != b' ' && **b != 0).map(|b| b.to_ascii_lowercase() as char).collect();
                    if let Ok(lang) = format!("x-hbot{ot}").parse::<rustybuzz::Language>() {
                        buf.set_language(lang);
                    }
                    continue;
                }
                feats.push(rustybuzz::Feature::new(rustybuzz::ttf_parser::Tag::from_bytes(tag), *value, ..));
            }
        }
        // CJK text kerns only with proportional alternates ('palt' or
        // 'vpal'), as in other engines: 'kern' tables of CJK fonts assume
        // proportional glyphs.
        let cjk = matches!(buf.script(), s if s == rustybuzz::script::HAN || s == rustybuzz::script::HIRAGANA || s == rustybuzz::script::KATAKANA || s == rustybuzz::script::HANGUL || s == rustybuzz::script::BOPOMOFO);
        if cjk {
            let tag = |t: &[u8; 4]| rustybuzz::ttf_parser::Tag::from_bytes(t);
            let setting = |t: &[u8; 4]| feats.iter().rev().find(|f| f.tag == tag(t)).map(|f| f.value);
            let palt = setting(b"palt").or(setting(b"vpal"));
            if setting(b"kern").is_some_and(|v| v != 0) && !features.no_kerning {
                // `font-kerning: normal` kerns CJK with its proportional
                // alternates unless they are turned off.
                if palt.is_none() {
                    feats.push(rustybuzz::Feature::new(tag(b"palt"), 1, ..));
                }
            } else if !palt.is_some_and(|v| v != 0) {
                feats.insert(0, rustybuzz::Feature::new(tag(b"kern"), 0, ..));
            }
        }
        if features.no_ligatures {
            for tag in [b"liga", b"clig", b"dlig", b"hlig", b"calt"] {
                feats.push(rustybuzz::Feature::new(rustybuzz::ttf_parser::Tag::from_bytes(tag), 0, ..));
            }
        }
        if features.no_kerning {
            feats.push(rustybuzz::Feature::new(rustybuzz::ttf_parser::Tag::from_bytes(b"kern"), 0, ..));
        }
        // The buffer has no script when it found none (`script()` reports
        // that as UNKNOWN).
        let script = Some(buf.script()).filter(|s| *s != rustybuzz::script::UNKNOWN);
        let plan_key: PlanKey = (base, buf.direction(), script, buf.language(), feats.iter().map(|f| (f.tag.as_u32(), f.value)).collect());
        let plan = {
            let cached = self.shaping.plans.borrow().get(&plan_key).cloned();
            match cached {
                Some(p) => p,
                None => {
                    let p = Rc::new(rustybuzz::ShapePlan::new(face, plan_key.1, plan_key.2, plan_key.3.as_ref(), &feats));
                    let mut plans = self.shaping.plans.borrow_mut();
                    if plans.len() > 512 {
                        plans.clear();
                    }
                    plans.insert(plan_key, Rc::clone(&p));
                    p
                }
            }
        };
        let out = rustybuzz::shape_with_plan(face, &plan, buf);
        let glyphs = out
            .glyph_infos()
            .iter()
            .zip(out.glyph_positions())
            .map(|(i, p)| UnitGlyph { glyph: i.glyph_id.min(u16::MAX as u32 - 1) as u16, cluster: i.cluster, x_advance: p.x_advance, x_offset: p.x_offset, y_offset: p.y_offset })
            .collect();
        let run = Arc::new(UnitRun { glyphs, upem: face.units_per_em() as f32 });
        // (A word of many lines is asked for by every start and every rest of
        // it: kept, they would take the square of its length.)
        if text.len() > 1024 {
            return Some(run);
        }
        let mut cache = self.shaping.cache.borrow_mut();
        if self.shaping.cache_len.get() > 60_000 {
            cache.clear();
            self.shaping.cache_len.set(0);
        }
        cache.entry(key).or_default().insert(Box::from(text), Arc::clone(&run));
        self.shaping.cache_len.set(self.shaping.cache_len.get() + 1);
        Some(run)
    }
}
