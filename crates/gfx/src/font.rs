//! Fonts: bundled DejaVu faces (so rendering is identical on every OS),
//! web fonts (`@font-face`) and system fonts registered by family name,
//! glyph shaping (advances + kerning, per-character font fallback) and a
//! glyph bitmap cache.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use crate::facebytes::FaceBytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    Sans,
    Serif,
    Mono,
    /// The interface font of the system: `system-ui`, `ui-sans-serif`.
    System,
    /// No family was asked for, or none of the ones asked for exists.
    Default,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontId(pub usize);

/// A query over the character cells of an SVG text element, in its own
/// user coordinates. Positions describe the pen, bounds the glyph cells.
#[derive(Debug, Clone, Copy, Default)]
pub struct SvgTextMetrics {
    pub count: usize,
    pub length: f32,
    pub bounds: Option<crate::Rect>,
    pub start: crate::Point,
    pub end: crate::Point,
    pub hit: Option<usize>,
    pub rotation: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineMetrics {
    /// Distance from baseline to top of the line box (positive).
    pub ascent: f32,
    /// Distance from baseline to bottom (positive).
    pub descent: f32,
    pub line_gap: f32,
}

impl LineMetrics {
    pub fn height(&self) -> f32 {
        self.ascent + self.descent + self.line_gap
    }
}

/// `line-height: normal` from a font's metrics (see
/// [`FontContext::normal_line_height`]): Blink's line spacing, the sum of
/// the rounded ascent, descent and line gap.
pub fn normal_line_height(m: LineMetrics) -> f32 {
    m.ascent.round() + m.descent.round() + m.line_gap.round()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapedGlyph {
    /// Font actually used (after fallback).
    pub font: FontId,
    pub glyph: u16,
    /// Horizontal offset from the start of the run (pen position).
    pub x: f32,
    pub advance: f32,
    /// Offset of the glyph from its pen position (mark attachment,
    /// GPOS adjustments); `dy` is upwards.
    pub dx: f32,
    pub dy: f32,
    /// Byte offset of the source char in the shaped string.
    pub byte_index: usize,
}

/// Glyph index used for characters that take no space and draw nothing
/// (zero-width spaces, joiners, soft hyphens, control characters).
pub const ZERO_WIDTH_GLYPH: u16 = u16::MAX;

/// 8-bit coverage mask of a rasterized glyph.
#[derive(Debug, Clone)]
pub struct GlyphBitmap {
    pub width: u32,
    pub height: u32,
    /// Offset from the glyph origin (on the baseline) to the bitmap's left.
    pub left: i32,
    /// Offset from the baseline up to the bitmap's top (positive = above).
    pub top: i32,
    pub coverage: Vec<u8>,
}

impl GlyphBitmap {
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

pub(crate) const SANS: usize = 0;
pub(crate) const SANS_BOLD: usize = 1;
pub(crate) const SANS_ITALIC: usize = 2;
pub(crate) const SANS_BOLD_ITALIC: usize = 3;
pub(crate) const MONO: usize = 4;
pub(crate) const SERIF: usize = 5;
pub(crate) const SERIF_BOLD: usize = 6;
/// Brand faces for the browser interface and about: pages. They live under
/// private family names, have no generic family, and are not part of
/// [`FALLBACK_ORDER`] or the "any registered face" scan (their index is
/// below `BUNDLED_COUNT`), so web content never reaches them by a generic
/// keyword, a default font or glyph fallback.
pub(crate) const UI_SANS: usize = 7;
pub(crate) const UI_SANS_BOLD: usize = 8;
pub(crate) const UI_DISPLAY_BOLD: usize = 9;
pub(crate) const BUNDLED_COUNT: usize = 10;
/// Private family names of the brand faces.
pub const UI_FAMILY: &str = "RabbitHole UI";
pub const DISPLAY_FAMILY: &str = "RabbitHole Display";

/// Fallback search order among the bundled faces when a face lacks a glyph.
const FALLBACK_ORDER: [usize; 7] = [SANS, SERIF, MONO, SANS_BOLD, SANS_ITALIC, SANS_BOLD_ITALIC, SERIF_BOLD];

/// Where a face's bytes come from.
pub(crate) enum FaceSource {
    /// In-memory SFNT data (bundled or web font, already decoded).
    Bytes(Arc<Vec<u8>>),
    /// Bundled SFNT data living in the binary's read-only data: no heap copy.
    Static(&'static [u8]),
    /// A system font file (parsed on first use); `index` selects a face in
    /// a collection.
    Path(PathBuf, u32),
}

impl FaceSource {
    /// A handle to the same in-memory data (None for a system font path).
    pub(crate) fn share_bytes(&self) -> Option<FaceSource> {
        match self {
            FaceSource::Bytes(b) => Some(FaceSource::Bytes(Arc::clone(b))),
            FaceSource::Static(b) => Some(FaceSource::Static(b)),
            FaceSource::Path(..) => None,
        }
    }
}

/// fontdue builds outlines for the entire face when parsing a font. Layout
/// needs its cmap, advances and kerning, while the normal painter already
/// reads individual outlines from the original SFNT.
pub(crate) struct ParsedFace {
    pub(crate) metrics: fontdue::Font,
    // Only populated if the outline painter cannot handle a glyph.
    raster: std::sync::OnceLock<Option<fontdue::Font>>,
    source: FaceBytes,
}

impl ParsedFace {
    pub(crate) fn new(source: FaceBytes) -> Option<Arc<Self>> {
        let tables = crate::font_ext::sfnt::metric_tables(&source, source.index);
        let metrics = match tables.as_deref() {
            Some(t) => fontdue::Font::from_bytes(t, fontdue_settings()).ok()?,
            None => fontdue::Font::from_bytes(source.as_slice(), fontdue_settings_at(source.index)).ok()?,
        };
        Some(Arc::new(Self { metrics, raster: Default::default(), source }))
    }

    pub(crate) fn rasterize(&self, glyph: u16, size: f32) -> (fontdue::Metrics, Vec<u8>) {
        match self.raster.get_or_init(|| fontdue::Font::from_bytes(self.source.as_slice(), fontdue_settings_at(self.source.index)).ok()) {
            Some(font) => font.rasterize_indexed(glyph, size),
            None => (fontdue::Metrics::default(), Vec::new()),
        }
    }
}

/// One registered face.
pub(crate) struct FaceSlot {
    pub name: String,
    pub family: String,
    pub family_lower: String,
    pub weight: u16,
    /// Upper end of the `font-weight` range of a web font that is not
    /// variable (`weight` is the lower one); equal to it otherwise.
    pub weight_hi: u16,
    pub italic: bool,
    /// `font-stretch` range in percent (min, max); 100 for host faces.
    pub stretch: (u16, u16),
    /// Generic family for bundled faces (used for fallback preference).
    pub generic: Option<Family>,
    /// `unicode-range` of a web font as inclusive code point ranges; `None`
    /// covers every character. The face is only used for characters in it.
    pub unicode_range: Option<Rc<[(u32, u32)]>>,
    /// `@font-face` metric override descriptors.
    pub metric_overrides: crate::MetricOverrides,
    pub source: FaceSource,
    pub font: RefCell<Option<Arc<ParsedFace>>>,
    pub failed: Cell<bool>,
}

/// Retained web-font resources per shared store, independent of live document
/// count. This does not bound decoder scratch, parsed fonts or glyph caches.
#[derive(Debug, Clone, Copy)]
pub struct FontLimits {
    pub max_web_bindings: usize,
    pub max_sfnt_bytes: usize,
}

impl Default for FontLimits {
    fn default() -> Self {
        Self { max_web_bindings: 4096, max_sfnt_bytes: 128 * 1024 * 1024 }
    }
}

/// Memory held for one kind of face.
#[derive(Debug, Default, Clone, Copy)]
pub struct FaceKindMemory {
    pub faces: usize,
    /// Faces with a parsed fontdue font.
    pub parsed: usize,
    /// Of those, faces that also hold a full-outline raster font.
    pub raster_faces: usize,
    /// Bytes of the SFNT data these faces hold (bundled and web: the slot's
    /// bytes; system: the bytes read for the parsed faces).
    pub sfnt_bytes: usize,
    /// Estimate of the parsed fontdue fonts (glyph records and cmap).
    pub fontdue_estimate: usize,
}

/// What [`FontContext::memory_detail`] measures.
#[derive(Debug, Default, Clone, Copy)]
pub struct FontMemory {
    pub slots: usize,
    pub bundled: FaceKindMemory,
    pub web: FaceKindMemory,
    pub system: FaceKindMemory,
    /// SFNT buffers (counted once by address) and their bytes.
    pub distinct_sfnt_buffers: usize,
    pub distinct_sfnt_bytes: usize,
    /// Sum over buffers of bytes x holders (slot, parsed face, shaping data):
    /// how much the buffers would take if each holder had its own copy.
    pub sfnt_holder_bytes: usize,
    pub max_holders: usize,
    /// Web font bytes charged against the web font limit.
    pub web_sfnt_charged: usize,
    /// System font files mapped read-only (not heap; only touched pages are
    /// resident, as reclaimable file cache) and their mapped bytes.
    pub mapped_files: usize,
    pub mapped_bytes: usize,
    pub shaping_data_entries: usize,
    pub shaping_runs: usize,
    pub shaping_run_bytes: usize,
    pub shaper_faces: usize,
    pub shape_plans: usize,
    pub glyph_count: usize,
    pub glyph_bytes: usize,
    pub color_glyph_count: usize,
    pub color_glyph_bytes: usize,
    pub hint_faces: usize,
    pub fallback_entries: usize,
}

/// The direction a leading RLO / LRO (put there by bidi layout) forces on a
/// run, and the length of that prefix.
pub(crate) fn bidi_override_prefix(text: &str) -> (Option<bool>, usize) {
    match text.chars().next() {
        Some('\u{202E}') => (Some(true), 3),
        Some('\u{202D}') => (Some(false), 3),
        _ => (None, 0),
    }
}

/// A glyph of a face without layout tables, in font units.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PlainGlyph {
    pub(crate) glyph: u16,
    pub(crate) kern: Option<f32>,
    pub(crate) adv: f32,
    /// Takes letter spacing (not a zero-width character).
    pub(crate) spaced: bool,
    pub(crate) byte: usize,
}

#[derive(Debug)]
pub(crate) enum RunSeg {
    /// A tab (`tab`: advance of a space in units and the face's upem) or a
    /// zero-width character.
    Special { primary: usize, tab: Option<(f32, f32)>, byte: usize },
    /// Shaped by the OpenType shaper.
    Units { face: usize, start: usize, run: Arc<crate::shaping::UnitRun> },
    Plain { face: usize, upem: f32, glyphs: Vec<PlainGlyph> },
}

/// Text shaped without a size: see [`FontContext::shape_run`].
#[derive(Debug, Default)]
pub struct ShapedRun {
    pub(crate) segs: Vec<RunSeg>,
}

impl ShapedRun {
    /// Where the last of the glyphs [`ShapedRun::position`] gives, without
    /// letter spacing, ends: the same sums, in the same order.
    pub(crate) fn width(&self, size: f32) -> f32 {
        let mut x = 0.0f32;
        for seg in &self.segs {
            match seg {
                RunSeg::Special { tab, .. } => x += tab.map_or(0.0, |(space, upem)| (size / upem) * space * 4.0),
                RunSeg::Units { run, .. } => {
                    let scale = size / run.upem.max(1.0);
                    for g in &run.glyphs {
                        x += g.x_advance as f32 * scale;
                    }
                }
                RunSeg::Plain { upem, glyphs, .. } => {
                    let scale = size / upem;
                    for g in glyphs {
                        if let Some(k) = g.kern {
                            x += k * scale;
                        }
                        x += scale * g.adv;
                    }
                }
            }
        }
        x
    }

    /// The glyphs at `size` with `letter_spacing` after each glyph. The
    /// float operations are those `shape` always did.
    pub fn position(&self, size: f32, letter_spacing: f32) -> Vec<ShapedGlyph> {
        let mut out = Vec::new();
        let mut x = 0.0f32;
        for seg in &self.segs {
            match seg {
                RunSeg::Special { primary, tab, byte } => {
                    let adv = match tab {
                        Some((space, upem)) => (size / upem) * space * 4.0 + letter_spacing,
                        None => 0.0,
                    };
                    out.push(ShapedGlyph { font: FontId(*primary), glyph: ZERO_WIDTH_GLYPH, x, advance: adv, dx: 0.0, dy: 0.0, byte_index: *byte });
                    x += adv;
                }
                RunSeg::Units { face, start, run } => {
                    let scale = size / run.upem.max(1.0);
                    // Letter spacing goes after the last glyph of a cluster
                    // (a base and its marks), so it never moves a mark off
                    // its base.
                    let mut visible = false;
                    for (gi, g) in run.glyphs.iter().enumerate() {
                        let mut adv = g.x_advance as f32 * scale;
                        visible |= adv != 0.0;
                        if run.glyphs.get(gi + 1).is_none_or(|n| n.cluster != g.cluster) {
                            if visible {
                                adv += letter_spacing;
                            }
                            visible = false;
                        }
                        out.push(ShapedGlyph { font: FontId(*face), glyph: g.glyph, x, advance: adv, dx: g.x_offset as f32 * scale, dy: g.y_offset as f32 * scale, byte_index: start + g.cluster as usize });
                        x += adv;
                    }
                }
                RunSeg::Plain { face, upem, glyphs } => {
                    let scale = size / upem;
                    for g in glyphs {
                        if let Some(k) = g.kern {
                            x += k * scale;
                        }
                        let adv = scale * g.adv + if g.spaced { letter_spacing } else { 0.0 };
                        out.push(ShapedGlyph { font: FontId(*face), glyph: g.glyph, x, advance: adv, dx: 0.0, dy: 0.0, byte_index: g.byte });
                        x += adv;
                    }
                }
            }
        }
        out
    }
}

pub struct FontContext {
    pub(crate) faces: Rc<RefCell<Vec<FaceSlot>>>,
    /// Lower-cased family name → face indices.
    pub(crate) by_family: Rc<RefCell<HashMap<String, Vec<usize>>>>,
    pub(crate) base_families: Rc<RefCell<HashMap<String, Vec<usize>>>>,
    pub(crate) base_generation: Rc<Cell<u64>>,
    pub(crate) byte_faces: Rc<RefCell<HashMap<u64, Vec<usize>>>>,
    pub(crate) limits: FontLimits,
    pub(crate) web_bindings: Rc<Cell<usize>>,
    pub(crate) web_sfnt_bytes: Rc<Cell<usize>>,
    seen_base_generation: Cell<u64>,
    local_generation: Cell<u64>,
    /// (face, glyph, size×4, subpixel quarter | 0x80 when not grid-fitted)
    /// → bitmap
    pub(crate) store: Arc<crate::glyph_store::GlyphStore>,
    /// (primary face, char) → face that has the char (None = nowhere)
    fallback_cache: RefCell<HashMap<(usize, char), Option<usize>>>,
    /// (base generation, (generic, weight, italic) → the host's face for the
    /// generic keyword).
    #[allow(clippy::type_complexity)]
    pub(crate) host_generic: RefCell<(u64, HashMap<(Family, u16, bool), FontId>)>,
    /// Font → (font selection generation, its first available face, that
    /// face's vertical metrics at 1px), for line layout.
    line_cache: RefCell<crate::fxhash::FxHashMap<usize, ((u64, u64), usize, LineMetrics)>>,
    /// The last `line_cache` entry (consecutive text mostly shares a font).
    line_last: Cell<Option<(usize, (u64, u64), usize, LineMetrics)>>,
    /// The last font asked for its fallback faces: (font, generation, the
    /// printable ASCII it renders itself as its first available face).
    cover_last: Cell<Option<(usize, (u64, u64), u128)>>,
    pub(crate) system_loaded: Rc<Cell<bool>>,
    /// This view takes generic families from the host (see
    /// [`FontContext::use_system_generics`]).
    system_generics: Cell<bool>,
    /// OpenType shaping state (face data, shaped-run cache).
    pub(crate) shaping: Rc<crate::shaping::ShapingState>,
    /// Face → outline data for grid-fitted rasterization (None: rasterize
    /// with fontdue, unfitted).
    hint_faces: Rc<RefCell<HashMap<usize, Option<Arc<crate::glyph_raster::HintFace>>>>>,
    /// Web faces still loading, in their `font-display` block period: the
    /// characters they are to draw are laid out with the fallback but
    /// painted invisible.
    awaited: RefCell<Awaited>,
}

/// The descriptors of a web face still on its way.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AwaitedFace {
    /// Lower-cased.
    pub family: String,
    pub weight: (u16, u16),
    pub italic: bool,
    pub stretch: (u16, u16),
    /// Inclusive code point ranges; `None` for all.
    pub unicode_range: Option<Vec<(u32, u32)>>,
}

/// The awaited faces, and what they hide per font style asked for.
#[derive(Default)]
struct Awaited {
    faces: Vec<AwaitedFace>,
    /// By hash of the style; good for one font selection generation.
    styles: crate::fxhash::FxHashMap<u64, Rc<AwaitedStyle>>,
    generation: (u64, u64),
}

struct AwaitedStyle {
    families: Vec<String>,
    style: (u16, bool, u16),
    /// Per family of the list, its faces that match the style best: those
    /// here, and the ranges of those awaited. Empty: nothing to wait for.
    chosen: Vec<(Vec<usize>, Vec<Option<Vec<(u32, u32)>>>)>,
    /// Per ASCII character: not known yet, painted, hidden.
    ascii: [Cell<u8>; 128],
}

/// `RH_BUNDLED_GENERICS`: generic families keep the bundled fonts.
pub(crate) fn bundled_generics() -> bool {
    static SET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SET.get_or_init(|| std::env::var_os("RH_BUNDLED_GENERICS").is_some())
}

impl Default for FontContext {
    fn default() -> Self {
        Self::new()
    }
}

/// Per character: does it belong to a right-to-left run? Strong Hebrew /
/// Arabic / Syriac / Thaana / NKo... letters are RTL; neutrals (spaces,
/// punctuation) between two RTL letters too. `None` when the text has no
/// RTL letter (the common case, checked on the UTF-8 lead bytes).
fn rtl_chars(text: &str) -> Option<Vec<bool>> {
    if !text.bytes().any(|b| b >= 0xD6) {
        return None;
    }
    // 0 neutral, 1 LTR, 2 RTL.
    let class = |ch: char| -> u8 {
        let c = ch as u32;
        if matches!(c, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF) {
            if ch.is_alphabetic() {
                2
            } else {
                0
            }
        } else if ch.is_alphanumeric() {
            1
        } else {
            0
        }
    };
    let classes: Vec<u8> = text.chars().map(class).collect();
    if !classes.contains(&2) {
        return None;
    }
    let n = classes.len();
    let mut out = vec![false; n];
    let mut prev = 0u8;
    for i in 0..n {
        out[i] = match classes[i] {
            2 => true,
            1 => false,
            _ => {
                let next = classes[i + 1..].iter().copied().find(|c| *c != 0).unwrap_or(0);
                prev == 2 && next == 2
            }
        };
        if classes[i] != 0 {
            prev = classes[i];
        }
    }
    Some(out)
}

/// Combining marks, variation selectors and joiners: they belong to the
/// preceding character's cluster.
fn is_mark_like(ch: char) -> bool {
    matches!(ch as u32,
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06ED
        | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x200C | 0x200D | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0xE0100..=0xE01EF)
}

/// Bidi_Mirroring_Glyph of common paired punctuation.
fn mirror_bracket(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '\u{AB}' => '\u{BB}',
        '\u{BB}' => '\u{AB}',
        '\u{2039}' => '\u{203A}',
        '\u{203A}' => '\u{2039}',
        c => c,
    }
}

pub fn is_zero_width(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}' | '\u{2060}' | '\u{200E}' | '\u{200F}'
            | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2061}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
    ) // Other control characters are visible (CSS Text 3 §4.1.1).
        || matches!(ch, '\n' | '\r' | '\u{0C}' | '\0')
}

/// Number of characters of `text` that take `letter-spacing`: the
/// zero-width formatting characters (ZWSP, joiners, bidi controls ...) take
/// none. Layout and painting both use this count.
pub fn letter_spaced_chars(text: &str) -> usize {
    text.chars().filter(|&c| !is_zero_width(c) && !is_combining(c)).count()
}

/// A combining mark or variation selector: it belongs to the cluster of
/// the character before it, so `letter-spacing` does not follow it.
pub fn is_combining(c: char) -> bool {
    // Fast exit for ASCII and Latin text, the common case on every page.
    c as u32 >= 0x300
        && matches!(
        c as u32,
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x05BF | 0x05C1 | 0x05C2 | 0x05C4 | 0x05C5 | 0x05C7
            | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7 | 0x06E8 | 0x06EA..=0x06ED
            | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0xE0100..=0xE01EF
    )
}

pub(crate) fn fontdue_settings_at(collection_index: u32) -> fontdue::FontSettings {
    fontdue::FontSettings { collection_index, ..fontdue_settings() }
}

pub(crate) fn fontdue_settings() -> fontdue::FontSettings {
    fontdue::FontSettings {
        scale: 40.0,
        ..Default::default()
    }
}

/// [`FontContext::metrics`] from the face and its overrides.
pub(crate) fn line_metrics_of(face: &ParsedFace, overrides: Option<crate::MetricOverrides>, size: f32) -> LineMetrics {
    let mut m = match face.metrics.horizontal_line_metrics(size) {
        Some(m) => LineMetrics {
            ascent: m.ascent.max(0.0),
            descent: m.descent.abs(),
            line_gap: m.line_gap.max(0.0),
        },
        None => LineMetrics {
            ascent: size * 0.9,
            descent: size * 0.25,
            line_gap: 0.0,
        },
    };
    if let Some(o) = overrides {
        if let Some(a) = o.ascent {
            m.ascent = a * size;
        }
        if let Some(d) = o.descent {
            m.descent = d * size;
        }
        if let Some(g) = o.line_gap {
            m.line_gap = g * size;
        }
    }
    m
}

impl FontContext {
    /// Memory held for text: (faces with SFNT data loaded, bytes of that
    /// data, cached glyph bitmaps, bytes of those).
    pub fn memory_report(&self) -> (usize, usize, usize, usize) {
        let (faces, data) = self.shaping.data_report();
        let glyph_bytes = self.store.bitmaps.fold(0usize, |a, g| a + g.coverage.len());
        (faces, data, self.store.bitmaps.len(), glyph_bytes)
    }

    /// Where the text memory goes, per kind of face (see [`FontMemory`]).
    /// Walks every face and cache once: for reports only.
    pub fn memory_detail(&self) -> FontMemory {
        let mut m = FontMemory::default();
        // SFNT buffer address -> (bytes, holders found).
        let mut std_buffers: HashMap<usize, (usize, usize)> = HashMap::new();
        // Mapped system font files: address -> mapped length.
        let mut mapped: HashMap<usize, usize> = HashMap::new();
        let std_hash = |buffers: &mut HashMap<usize, (usize, usize)>, mapped: &mut HashMap<usize, usize>, b: &FaceBytes| {
            let (is_mapped, id, len) = b.identity();
            if is_mapped {
                mapped.insert(id, len);
            } else {
                buffers.entry(id).or_insert((len, 0)).1 += 1;
            }
        };
        let faces = self.faces.borrow();
        m.slots = faces.len();
        for (i, slot) in faces.iter().enumerate() {
            let kind = if i < BUNDLED_COUNT {
                &mut m.bundled
            } else if matches!(slot.source, FaceSource::Path(..)) {
                &mut m.system
            } else {
                &mut m.web
            };
            kind.faces += 1;
            match &slot.source {
                FaceSource::Bytes(b) => {
                    std_hash(&mut std_buffers, &mut mapped, &FaceBytes::heap(Arc::clone(b)));
                    kind.sfnt_bytes += b.len();
                }
                FaceSource::Static(b) => {
                    std_hash(&mut std_buffers, &mut mapped, &FaceBytes::from_static(b));
                    kind.sfnt_bytes += b.len();
                }
                FaceSource::Path(..) => {}
            }
            if let Some(p) = slot.font.borrow().as_ref() {
                kind.parsed += 1;
                std_hash(&mut std_buffers, &mut mapped, &p.source);
                // Heap bytes only: a mapped file is reported on its own.
                if matches!(slot.source, FaceSource::Path(..)) && !p.source.identity().0 {
                    kind.sfnt_bytes += p.source.len();
                }
                // fontdue keeps per-glyph records and the cmap; a full
                // outline parse (only when the painter fell back to it) also
                // keeps the outlines, about the size of the file.
                kind.fontdue_estimate += p.metrics.glyph_count() as usize * 140;
                if p.raster.get().is_some_and(|r| r.is_some()) {
                    kind.fontdue_estimate += p.source.len();
                    kind.raster_faces += 1;
                }
            }
        }
        let sh = self.shaping.detail(&mut std_buffers, &mut mapped);
        m.mapped_files = mapped.len();
        m.mapped_bytes = mapped.values().sum();
        m.shaping_data_entries = sh.data_entries;
        m.shaping_runs = sh.run_count;
        m.shaping_run_bytes = sh.run_bytes;
        m.shaper_faces = sh.shaper_faces;
        m.shape_plans = sh.plans;
        m.distinct_sfnt_buffers = std_buffers.len();
        for (bytes, holders) in std_buffers.values() {
            m.distinct_sfnt_bytes += bytes;
            m.sfnt_holder_bytes += bytes * holders;
            m.max_holders = m.max_holders.max(*holders);
        }
        m.glyph_count = self.store.bitmaps.len();
        m.glyph_bytes = self.store.bitmaps.fold(0usize, |a, b| a + b.coverage.capacity() + std::mem::size_of::<GlyphBitmap>() + 64);
        m.color_glyph_count = self.store.colors.len();
        m.color_glyph_bytes = self.store.colors.fold(0usize, |a, cg| match cg {
            Some(cg) => {
                let (x, y) = cg.image.heap_bytes();
                a + x + y
            }
            None => a,
        });
        m.hint_faces = self.hint_faces.borrow().values().filter(|h| h.is_some()).count();
        m.fallback_entries = self.fallback_cache.borrow().len();
        m.web_sfnt_charged = self.web_sfnt_bytes.get();
        m
    }

    /// System font files mapped read-only for text (clean file-backed pages,
    /// not heap): (files, mapped bytes). Only the pages touched are resident.
    pub fn mapped_font_report(&self) -> (usize, usize) {
        self.shaping.mapped_report()
    }

    /// Memory trim: drop what can be rebuilt from the font files (the
    /// parsed system faces with their SFNT bytes, the bytes and shaper
    /// faces kept for shaping, shaped runs, glyph bitmaps, hinting data).
    /// Bundled and web fonts stay: their bytes exist nowhere else. Faces
    /// are parsed again on first use.
    pub fn trim_memory(&self) {
        self.store.clear();
        self.hint_faces.borrow_mut().clear();
        self.shaping.trim();
        for slot in self.faces.borrow().iter() {
            if matches!(slot.source, FaceSource::Path(..)) {
                *slot.font.borrow_mut() = None;
            }
        }
    }

    /// Load the bundled fonts (no system font scan; see
    /// [`FontContext::load_system_fonts`] / [`FontContext::with_system_fonts`]).
    pub fn new() -> FontContext {
        Self::with_limits(FontLimits::default())
    }

    /// Bundled fonts with explicit limits for subsequent web-font registration.
    /// System font paths and bundled data do not consume these quotas.
    pub fn with_limits(limits: FontLimits) -> FontContext {
        let sources: [(&str, &str, u16, bool, Option<Family>, &[u8]); BUNDLED_COUNT] = [
            ("DejaVu Sans", "DejaVu Sans", 400, false, Some(Family::Sans), include_bytes!("../../../assets/fonts/DejaVuSans.ttf")),
            ("DejaVu Sans Bold", "DejaVu Sans", 700, false, Some(Family::Sans), include_bytes!("../../../assets/fonts/DejaVuSans-Bold.ttf")),
            ("DejaVu Sans Oblique", "DejaVu Sans", 400, true, Some(Family::Sans), include_bytes!("../../../assets/fonts/DejaVuSans-Oblique.ttf")),
            ("DejaVu Sans Bold Oblique", "DejaVu Sans", 700, true, Some(Family::Sans), include_bytes!("../../../assets/fonts/DejaVuSans-BoldOblique.ttf")),
            ("DejaVu Sans Mono", "DejaVu Sans Mono", 400, false, Some(Family::Mono), include_bytes!("../../../assets/fonts/DejaVuSansMono.ttf")),
            ("DejaVu Serif", "DejaVu Serif", 400, false, Some(Family::Serif), include_bytes!("../../../assets/fonts/DejaVuSerif.ttf")),
            ("DejaVu Serif Bold", "DejaVu Serif", 700, false, Some(Family::Serif), include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf")),
            ("Inter Regular", UI_FAMILY, 400, false, None, include_bytes!("../../../assets/fonts/Inter-Regular.subset.ttf")),
            ("Inter Bold", UI_FAMILY, 700, false, None, include_bytes!("../../../assets/fonts/Inter-Bold.subset.ttf")),
            ("Space Grotesk Bold", DISPLAY_FAMILY, 700, false, None, include_bytes!("../../../assets/fonts/SpaceGrotesk-Bold.subset.ttf")),
        ];
        let base_families = Rc::new(RefCell::new(HashMap::new()));
        let ctx = FontContext {
            faces: Rc::new(RefCell::new(Vec::with_capacity(BUNDLED_COUNT))),
            by_family: base_families.clone(),
            base_families,
            base_generation: Rc::new(Cell::new(0)),
            byte_faces: Rc::new(RefCell::new(HashMap::new())),
            limits,
            web_bindings: Rc::new(Cell::new(0)),
            web_sfnt_bytes: Rc::new(Cell::new(0)),
            seen_base_generation: Cell::new(0),
            local_generation: Cell::new(0),
            store: crate::glyph_store::GlyphStore::new(),
            fallback_cache: RefCell::new(HashMap::new()),
            host_generic: RefCell::new((0, HashMap::new())),
            line_cache: RefCell::new(Default::default()),
            line_last: Cell::new(None),
            cover_last: Cell::new(None),
            system_loaded: Rc::new(Cell::new(false)),
            system_generics: Cell::new(false),
            shaping: Default::default(),
            hint_faces: Rc::new(RefCell::new(HashMap::new())),
            awaited: Default::default(),
        };
        // Bundled faces are parsed on first use (`try_face`): fontdue builds
        // every glyph outline when parsing, and a page usually needs one or
        // two of the seven.
        for (name, family, weight, italic, generic, bytes) in sources {
            ctx.register(FaceSlot {
                name: name.to_string(),
                family: family.to_string(),
                family_lower: family.to_ascii_lowercase(),
                weight,
                weight_hi: weight,
                italic,
                stretch: (100, 100),
                generic,
                unicode_range: None,
                metric_overrides: Default::default(),
                source: FaceSource::Static(bytes),
                font: RefCell::new(None),
                failed: Cell::new(false),
            });
        }
        ctx
    }

    /// Address of the SFNT bytes the face holds (tests).
    #[cfg(test)]
    pub(crate) fn shaping_data_ptr_for_test(&self, idx: usize) -> usize {
        self.face_bytes(idx).map(|b| b.as_slice().as_ptr() as usize).unwrap_or(0)
    }

    /// Bundled fonts plus every font installed on the system.
    pub fn with_system_fonts() -> FontContext {
        let ctx = FontContext::new();
        ctx.load_system_fonts();
        ctx
    }

    /// A fresh document view. Host/bundled registrations remain visible, but
    /// aliases belonging to this view (or its parent document) do not transfer.
    /// Font IDs and caches stay valid while any view retains the shared store.
    pub fn document_scope(&self) -> Self {
        Self {
            faces: self.faces.clone(),
            by_family: Rc::new(RefCell::new(HashMap::new())),
            base_families: self.base_families.clone(),
            base_generation: self.base_generation.clone(),
            byte_faces: self.byte_faces.clone(),
            limits: self.limits,
            web_bindings: self.web_bindings.clone(),
            web_sfnt_bytes: self.web_sfnt_bytes.clone(),
            seen_base_generation: Cell::new(self.base_generation.get()),
            local_generation: Cell::new(0),
            store: self.store.clone(),
            fallback_cache: RefCell::new(HashMap::new()),
            host_generic: RefCell::new((0, HashMap::new())),
            line_cache: RefCell::new(Default::default()),
            line_last: Cell::new(None),
            cover_last: Cell::new(None),
            system_loaded: self.system_loaded.clone(),
            system_generics: Cell::new(false),
            shaping: self.shaping.clone(),
            hint_faces: self.hint_faces.clone(),
            awaited: Default::default(),
        }
    }

    /// Set the web faces in their `font-display` block period.
    pub fn set_awaited_faces(&self, faces: Vec<AwaitedFace>) {
        *self.awaited.borrow_mut() = Awaited { faces, ..Default::default() };
    }

    /// Some web face is in its block period.
    pub fn awaits_faces(&self) -> bool {
        !self.awaited.borrow().faces.is_empty()
    }

    /// The parts of `text` (byte ranges, in order) painted now: all but the
    /// characters whose own face is in its block period (CSS Fonts 4 §4.9).
    /// A face of the family that is already here is only passed over when
    /// one still loading matches the style better. `None`: all of it.
    pub fn parts_painted(&self, families: &[String], weight: u16, italic: bool, stretch: u16, text: &str) -> Option<Vec<(usize, usize)>> {
        let style = self.awaited_style(families, (weight, italic, stretch));
        if style.chosen.is_empty() {
            return None;
        }
        // The first family has nothing here yet, and what is to come has
        // every character.
        if let (true, [None, ..]) = (style.chosen[0].0.is_empty(), &style.chosen[0].1[..]) {
            return Some(Vec::new());
        }
        // (Spaces and marks go with what they follow.)
        let follows = |ch: char| ch.is_whitespace() || is_mark_like(ch);
        let mut chars = text.char_indices();
        let first = self.awaited_hides(&style, chars.next()?.1);
        // Mostly all of it is one or the other.
        let change = chars.find(|&(_, ch)| !follows(ch) && self.awaited_hides(&style, ch) != first).map(|(at, _)| at);
        let Some(change) = change else { return first.then(Vec::new) };
        let mut parts = Vec::new();
        let (mut start, mut hidden) = (0, first);
        for (at, ch) in text.char_indices().skip_while(|c| c.0 < change) {
            if !follows(ch) && self.awaited_hides(&style, ch) != hidden {
                if !hidden {
                    parts.push((start, at));
                }
                (start, hidden) = (at, !hidden);
            }
        }
        if !hidden {
            parts.push((start, text.len()));
        }
        Some(parts)
    }

    /// Does `ch` in this style wait for a face?
    fn awaited_hides(&self, style: &AwaitedStyle, ch: char) -> bool {
        let known = style.ascii.get(ch as usize);
        if let Some(k) = known.map(Cell::get).filter(|&k| k != 0) {
            return k == 2;
        }
        let covers = |range: &Option<Vec<(u32, u32)>>| range.as_ref().is_none_or(|r| r.iter().any(|&(lo, hi)| (lo..=hi).contains(&(ch as u32))));
        let mut hides = false;
        for (here, coming) in &style.chosen {
            if here.iter().any(|&i| self.covers(i, ch as u32) && self.try_face(i).is_some_and(|f| f.metrics.lookup_glyph_index(ch) != 0)) {
                break;
            }
            if coming.iter().any(covers) {
                hides = true;
                break;
            }
        }
        if let Some(k) = known {
            k.set(1 + hides as u8);
        }
        hides
    }

    fn awaited_style(&self, families: &[String], style: (u16, bool, u16)) -> Rc<AwaitedStyle> {
        use std::hash::{Hash, Hasher};
        let mut h = crate::fxhash::FxHasher::default();
        (families, style).hash(&mut h);
        let key = h.finish();
        let generation = self.selection_generation();
        {
            let mut awaited = self.awaited.borrow_mut();
            if awaited.generation != generation {
                awaited.generation = generation;
                awaited.styles.clear();
            }
            if let Some(s) = awaited.styles.get(&key).filter(|s| s.style == style && s.families == families) {
                return s.clone();
            }
        }
        let chosen = self.awaited_choice(families, style);
        let made = Rc::new(AwaitedStyle { families: families.to_vec(), style, chosen, ascii: [const { Cell::new(0) }; 128] });
        self.awaited.borrow_mut().styles.insert(key, made.clone());
        made
    }

    #[allow(clippy::type_complexity)]
    fn awaited_choice(&self, families: &[String], (weight, italic, stretch): (u16, bool, u16)) -> Vec<(Vec<usize>, Vec<Option<Vec<(u32, u32)>>>)> {
        let awaited = self.awaited.borrow();
        let name = |f: &str| f.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
        let mut chosen = Vec::new();
        // Up to the last family of the list with a face to wait for: what
        // the list has after it hides nothing.
        let Some(last) = families.iter().rposition(|f| !f.starts_with(crate::AFTER_GENERIC) && awaited.faces.iter().any(|a| a.family == name(f))) else { return chosen };
        for family in &families[..=last] {
            let family = name(family);
            let coming: Vec<(i32, &AwaitedFace)> =
                awaited.faces.iter().filter(|a| a.family == family).map(|a| (match_distance(a.weight, a.italic, a.stretch, weight, italic, stretch), a)).collect();
            let here: Vec<(i32, usize)> = if coming.is_empty() {
                self.select_exact_family_stretch(&family, weight, italic, stretch).map(|f| self.same_style(self.variant_base(f.0))).unwrap_or_default().into_iter().map(|i| (0, i)).collect()
            } else {
                let faces = self.faces.borrow();
                let ids = self.family_faces(&family).unwrap_or_default();
                ids.into_iter().filter(|&i| !faces[i].failed.get()).map(|i| (match_score(&faces[i], weight, italic, stretch), i)).collect()
            };
            let Some(best) = here.iter().map(|h| h.0).chain(coming.iter().map(|c| c.0)).min() else { continue };
            chosen.push((
                here.into_iter().filter(|h| h.0 == best).map(|h| h.1).collect(),
                coming.into_iter().filter(|c| c.0 == best).map(|c| c.1.unicode_range.clone()).collect(),
            ));
        }
        chosen
    }

    /// Face `idx` and the other `unicode-range` subsets of its style.
    fn same_style(&self, idx: usize) -> Vec<usize> {
        let faces = self.faces.borrow();
        let s = &faces[idx];
        let mut ids = self.family_faces(&s.family_lower).unwrap_or_default();
        ids.retain(|&i| faces[i].weight == s.weight && faces[i].italic == s.italic && faces[i].stretch == s.stretch);
        if !ids.contains(&idx) {
            ids.push(idx);
        }
        ids
    }

    /// O(1) revision for caches owned by this view. Scope identity still
    /// belongs to the cache owner: equal revisions do not identify two views.
    pub fn selection_generation(&self) -> (u64, u64) {
        (self.base_generation.get(), self.local_generation.get())
    }

    pub(crate) fn host_scope(&self) -> Self {
        let mut host = self.document_scope();
        host.by_family = host.base_families.clone();
        host
    }

    pub(crate) fn bytes_key(bytes: &[u8]) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        hasher.finish()
    }

    pub(crate) fn family_faces(&self, family: &str) -> Option<Vec<usize>> {
        self.by_family
            .borrow()
            .get(family)
            .cloned()
            .or_else(|| self.base_families.borrow().get(family).cloned())
    }

    /// Eligible faces only: historical documents must never enter fallback.
    pub(crate) fn visible_faces(&self) -> Vec<usize> {
        let mut ids: Vec<_> = self.base_families.borrow().values().flatten().copied().collect();
        ids.extend(self.by_family.borrow().values().flatten().copied());
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    pub(crate) fn bind_face(&self, idx: usize) {
        let key = self.faces.borrow()[idx].family_lower.clone();
        let mut families = self.by_family.borrow_mut();
        let ids = families.entry(key).or_default();
        if !ids.contains(&idx) {
            ids.push(idx);
            self.local_generation.set(self.local_generation.get().wrapping_add(1));
            self.fallback_cache.borrow_mut().clear();
            if Rc::ptr_eq(&self.by_family, &self.base_families) {
                self.base_generation.set(self.base_generation.get().wrapping_add(1));
            }
        }
    }

    /// Add a face to the store and bind it only in this view.
    pub(crate) fn register(&self, slot: FaceSlot) -> FontId {
        let bytes_key = match &slot.source {
            FaceSource::Bytes(bytes) => Some(Self::bytes_key(bytes)),
            FaceSource::Static(bytes) => Some(Self::bytes_key(bytes)),
            FaceSource::Path(..) => None,
        };
        let idx = {
            let mut faces = self.faces.borrow_mut();
            let idx = faces.len();
            faces.push(slot);
            idx
        };
        if let Some(key) = bytes_key {
            self.byte_faces.borrow_mut().entry(key).or_default().push(idx);
        }
        self.bind_face(idx);
        FontId(idx)
    }

    /// Choose a bundled face for a generic family, CSS weight (100-900)
    /// and style.
    ///
    /// On Android the system's generic family (Roboto, Noto Serif, Droid
    /// Sans Mono) comes first; elsewhere this is [`FontContext::select_bundled`].
    pub fn select(&self, family: Family, weight: u16, italic: bool) -> FontId {
        if cfg!(target_os = "android") || self.system_generics.get() {
            return self.select_host_generic(family, weight, italic);
        }
        self.select_bundled(family, weight, italic)
    }

    /// Give the pages of this document view the host's fonts for generic
    /// families, as other browsers do; the bundled ones stay for the
    /// browser's own pages and as the last resort. Nothing changes in a
    /// context without system fonts, which test runners use, or with
    /// `RH_BUNDLED_GENERICS` set. (Android always takes the host's.)
    pub fn use_system_generics(&self) {
        if self.system_loaded.get() && !bundled_generics() {
            self.system_generics.set(true);
            // (Caches keyed by revision may serve views of both kinds.)
            self.local_generation.set(self.local_generation.get() | 1 << 63);
        }
    }

    /// The brand interface face (Inter) for the browser chrome and about:
    /// pages: regular, or bold for weights of 600 and up. Not a generic
    /// family: web content never selects it.
    pub fn select_ui(&self, weight: u16) -> FontId {
        FontId(if weight >= 600 { UI_SANS_BOLD } else { UI_SANS })
    }

    /// The brand display face (Space Grotesk Bold) for titles in the browser
    /// interface and about: pages.
    pub fn select_display(&self) -> FontId {
        FontId(UI_DISPLAY_BOLD)
    }

    /// The bundled face for a generic family, CSS weight and style.
    pub fn select_bundled(&self, family: Family, weight: u16, italic: bool) -> FontId {
        let bold = weight >= 600;
        let idx = match family {
            Family::Sans | Family::System | Family::Default => match (bold, italic) {
                (false, false) => SANS,
                (true, false) => SANS_BOLD,
                (false, true) => SANS_ITALIC,
                (true, true) => SANS_BOLD_ITALIC,
            },
            Family::Serif => {
                if bold {
                    SERIF_BOLD
                } else {
                    SERIF
                }
            }
            Family::Mono => MONO,
        };
        FontId(idx)
    }

    /// The parsed font for a face index, loading it on first use. Faces
    /// that fail to load (or out-of-range ids) resolve to the bundled sans.
    pub(crate) fn face(&self, idx: usize) -> Arc<ParsedFace> {
        match self.try_face(idx) {
            Some(f) => f,
            None => self.try_face(SANS).expect("bundled sans"),
        }
    }

    /// Resolve a face index to one that can be loaded.
    pub(crate) fn resolve_index(&self, idx: usize) -> usize {
        if self.try_face(idx).is_some() {
            idx
        } else {
            SANS
        }
    }

    pub(crate) fn try_face(&self, idx: usize) -> Option<Arc<ParsedFace>> {
        let faces = self.faces.borrow();
        let slot = faces.get(idx)?;
        if let Some(f) = slot.font.borrow().as_ref() {
            return Some(Arc::clone(f));
        }
        if slot.failed.get() {
            return None;
        }
        match self.face_bytes(idx).and_then(ParsedFace::new) {
            Some(face) => {
                *slot.font.borrow_mut() = Some(Arc::clone(&face));
                Some(face)
            }
            None => {
                slot.failed.set(true);
                None
            }
        }
    }

    /// The ascent, descent and line gap of `font` at `size`: the OS/2
    /// typographic metrics when its `USE_TYPO_METRICS` flag is set, else
    /// the `hhea` ones (the typographic, then Windows, metrics when those
    /// are zero), as Chrome reads them on Linux; then the face's
    /// `@font-face` metric overrides.
    pub fn metrics(&self, font: FontId, size: f32) -> LineMetrics {
        line_metrics_of(&self.face(font.0), self.metric_overrides(font.0), size)
    }

    /// The used `line-height: normal` of `font` at `size` (CSS Inline 3
    /// §5.1): its ascent, descent and line gap, each rounded to whole
    /// pixels as Chrome does.
    pub fn normal_line_height(&self, font: FontId, size: f32) -> f32 {
        normal_line_height(self.line_metrics(font, size))
    }

    /// The face whose metrics `font` uses for its lines: the first
    /// available font (CSS Fonts 4 §5.3): a face whose `unicode-range`
    /// excludes U+0020 passes to the one that renders the space.
    pub fn first_available_face(&self, font: FontId) -> FontId {
        let primary = self.resolve_index(font.0);
        if self.covers(primary, 0x20) {
            return font;
        }
        match self.fallback_for_char(' ', FontId(primary)) {
            Some(f) => f,
            None => font,
        }
    }

    /// The first available face of `font` and its metrics at 1px (cached
    /// per font and font selection generation).
    fn line_unit(&self, font: FontId) -> (usize, LineMetrics) {
        let generation = self.selection_generation();
        if let Some((f, g, first, m)) = self.line_last.get() {
            if f == font.0 && g == generation {
                return (first, m);
            }
        }
        let cached = self.line_cache.borrow().get(&font.0).copied();
        let (first, m) = match cached {
            Some((g, first, m)) if g == generation => (first, m),
            _ => {
                let first = self.resolve_index(self.first_available_face(font).0);
                let m = self.metrics(FontId(first), 1.0);
                self.line_cache.borrow_mut().insert(font.0, (generation, first, m));
                (first, m)
            }
        };
        self.line_last.set(Some((font.0, generation, first, m)));
        (first, m)
    }

    /// Vertical metrics of the first available face of `font`.
    pub fn line_metrics(&self, font: FontId, size: f32) -> LineMetrics {
        let m = self.line_unit(font).1;
        LineMetrics { ascent: m.ascent * size, descent: m.descent * size, line_gap: m.line_gap * size }
    }

    /// The faces other than the first available one of `font` that render
    /// characters of `text` (font fallback, `unicode-range`): with `line-height: normal` their metrics
    /// also count in the line box (CSS Inline 3 §5.1, as in browsers).
    pub fn fallback_faces(&self, font: FontId, text: &str) -> Vec<FontId> {
        // ASCII the primary face renders itself needs no lookup (the
        // common case, checked first).
        let generation = self.selection_generation();
        let cover = match self.cover_last.get() {
            Some((f, g, c)) if f == font.0 && g == generation => c,
            _ => {
                let primary = self.resolve_index(font.0);
                let c = if self.line_unit(font).0 == primary { self.ascii_cover(primary) } else { 0 };
                self.cover_last.set(Some((font.0, generation, c)));
                c
            }
        };
        // (Fonts usually have every printable ASCII character: then ASCII
        // text needs no per-character check.)
        const PRINTABLE: u128 = ((1u128 << 0x7F) - 1) & !((1u128 << 0x21) - 1);
        if text.is_ascii() && (cover & PRINTABLE == PRINTABLE || text.bytes().all(|b| b <= b' ' || cover & (1u128 << b) != 0)) {
            return Vec::new();
        }
        let primary = self.resolve_index(font.0);
        // (The first available face's metrics are the strut's already.)
        let first = self.line_unit(font).0;
        let mut out: Vec<FontId> = Vec::new();
        for ch in text.chars() {
            if (ch as u32) < 0x80 && ((ch as u32) <= 0x20 || cover & (1u128 << ch as u32) != 0) {
                continue;
            }
            if ch.is_whitespace() || ch.is_control() || is_zero_width(ch) || is_mark_like(ch) {
                continue;
            }
            let (f, g) = self.lookup(primary, ch);
            if f != first && g != 0 && !out.contains(&FontId(f)) {
                out.push(FontId(f));
            }
        }
        out
    }

    /// The printable ASCII characters (space included) face `idx` renders
    /// itself.
    fn ascii_cover(&self, idx: usize) -> u128 {
        if let Some(&c) = self.shaping.ascii_cover.borrow().get(&idx) {
            return c;
        }
        let face = self.face(idx);
        let mut cover = 0u128;
        for b in 0x20u8..0x7F {
            if self.covers(idx, b as u32) && face.metrics.lookup_glyph_index(b as char) != 0 {
                cover |= 1u128 << b;
            }
        }
        self.shaping.ascii_cover.borrow_mut().insert(idx, cover);
        cover
    }

    /// Width of `text` at `size`, including kerning and fallback.
    pub fn measure(&self, font: FontId, size: f32, text: &str) -> f32 {
        let (forced, skip) = bidi_override_prefix(text);
        self.shape_run(font, &text[skip..], crate::ShapeFeatures::default(), forced).width(size)
    }

    /// Does the `unicode-range` of face `idx` include `ch`?
    pub(crate) fn covers(&self, idx: usize, ch: u32) -> bool {
        let faces = self.faces.borrow();
        match faces.get(idx).and_then(|s| s.unicode_range.as_deref()) {
            Some(ranges) => ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi),
            None => true,
        }
    }

    /// Find a face that has `ch`: the primary face first, then fallbacks.
    fn lookup(&self, primary: usize, ch: char) -> (usize, u16) {
        if ch >= '\u{E000}' && matches!(ch, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..) {
            if let Some(found) = self.private_use_face(primary, ch) {
                return found;
            }
        }
        if self.covers(primary, ch as u32) {
            let g = self.face(primary).metrics.lookup_glyph_index(ch);
            if g != 0 {
                return (primary, g);
            }
        }
        // Control characters are visible (CSS Text 3 §4.1.1) as the
        // missing glyph: a fallback face may map one to an empty glyph.
        if ch.is_control() {
            return (primary, 0);
        }
        match self.fallback_for_char(ch, FontId(primary)) {
            Some(FontId(f)) => {
                let g = self.face(f).metrics.lookup_glyph_index(ch);
                (f, g)
            }
            None => (primary, 0),
        }
    }

    /// Unicode-aware fallback used by `shape`: find a face containing `ch`,
    /// preferring other styles of the same family, bundled faces of the
    /// same generic family, then script-specific well-known system fonts,
    /// then any registered face. Results are cached per (face, char).
    pub fn fallback_for_char(&self, ch: char, prefer: FontId) -> Option<FontId> {
        let primary = self.resolve_index(prefer.0);
        let generation = self.base_generation.get();
        if self.seen_base_generation.replace(generation) != generation {
            self.fallback_cache.borrow_mut().clear();
        }
        if let Some(r) = self.fallback_cache.borrow().get(&(primary, ch)) {
            return r.map(FontId);
        }
        let result = self.find_fallback(ch, primary);
        self.fallback_cache.borrow_mut().insert((primary, ch), result);
        result.map(FontId)
    }

    fn find_fallback(&self, ch: char, primary: usize) -> Option<usize> {
        // A face not loaded yet is first checked in its character map:
        // loading it (fontdue builds every glyph outline up front) costs far
        // more, and most candidates of a fallback search lack the character.
        // Only a face that maps it is loaded, which also confirms it is usable.
        let has = |idx: usize| -> bool {
            // A face is only used for the characters of its unicode-range.
            if !self.covers(idx, ch as u32) {
                return false;
            }
            let loaded = self.faces.borrow().get(idx).and_then(|s| s.font.borrow().clone());
            if let Some(f) = loaded {
                return f.metrics.lookup_glyph_index(ch) != 0;
            }
            if self.faces.borrow().get(idx).is_none_or(|s| s.failed.get()) {
                return false;
            }
            // A system face: its coverage comes from its cmap alone (shared
            // by the process); the file is only loaded for a face that maps
            // the character.
            let path_source = self.faces.borrow().get(idx).and_then(|s| match &s.source {
                FaceSource::Path(p, i) => Some((p.clone(), *i)),
                FaceSource::Bytes(_) | FaceSource::Static(_) => None,
            });
            if let Some((p, i)) = path_source {
                if crate::shaping::system_face_maps(&p, i, ch) == Some(false) {
                    return false;
                }
            }
            let mapped = self.face_bytes(idx).is_some_and(|b| {
                rustybuzz::ttf_parser::Face::parse(&b, b.index).ok().and_then(|f| f.glyph_index(ch)).is_some_and(|g| g.0 != 0)
            });
            mapped && self.try_face(idx).is_some_and(|f| f.metrics.lookup_glyph_index(ch) != 0)
        };
        if has(primary) {
            return Some(primary);
        }
        let (family_lower, generic, prim_italic, prim_weight, prim_stretch) = {
            let faces = self.faces.borrow();
            let s = &faces[primary];
            (s.family_lower.clone(), s.generic, s.italic, s.weight, s.stretch.0)
        };
        // 1. The other unicode-range subsets of the same style (later
        //    @font-face rules first).
        let composite = |family: &str, idx: usize| -> Vec<usize> {
            let faces = self.faces.borrow();
            let Some(s) = faces.get(idx) else { return Vec::new() };
            let (w, it, st) = (s.weight, s.italic, s.stretch);
            let mut ids: Vec<usize> = self.family_faces(family).unwrap_or_default();
            ids.retain(|&i| i != idx && faces.get(i).is_some_and(|f| f.weight == w && f.italic == it && f.stretch == st));
            ids.sort_by_key(|&i| std::cmp::Reverse(i));
            ids
        };
        for idx in composite(&family_lower, primary) {
            if has(idx) {
                return Some(idx);
            }
        }
        // 2. The later families of the `font-family` list, when the
        //    family's unicode-ranges leave the character out.
        let chain = self.shaping.chains.borrow().get(&primary).cloned();
        if let Some(chain) = chain {
            for &c in chain.iter().take_while(|&&c| c != crate::font_ext::PRIVATE_USE_ONLY) {
                if has(c) {
                    return Some(c);
                }
                let fam = self.faces.borrow().get(c).map(|s| s.family_lower.clone()).unwrap_or_default();
                for idx in composite(&fam, c) {
                    if has(idx) {
                        return Some(idx);
                    }
                }
            }
        }
        // 3. Same family, other styles (closest first), except
        //    unicode-range subsets: they only serve their own style.
        let mut same_family: Vec<usize> = self.family_faces(&family_lower).unwrap_or_default();
        {
            let faces = self.faces.borrow();
            same_family.retain(|&i| faces.get(i).is_some_and(|f| f.unicode_range.is_none()));
            let score = |idx: usize| faces.get(idx).map(|s| match_score(s, prim_weight, prim_italic, prim_stretch)).unwrap_or(i32::MAX);
            same_family.sort_by_key(|&idx| (score(idx), idx));
        }
        for idx in same_family {
            if idx != primary && has(idx) {
                return Some(idx);
            }
        }
        // Emoji-presentation characters prefer the system's color emoji
        // font over the monochrome symbols of the bundled faces.
        if matches!(ch as u32, 0x1F000..=0x1FAFF) {
            for fam in crate::font_ext::script_fallback_families(ch) {
                if let Some(ids) = self.family_faces(&fam.to_ascii_lowercase()) {
                    if let Some(idx) = self.best_of(&ids, prim_weight, prim_italic) {
                        if has(idx) {
                            return Some(idx);
                        }
                    }
                }
            }
        }
        // 2. Bundled faces of the same generic, then all bundled.
        let generic = generic.unwrap_or(Family::Sans);
        let bundled_pref: Vec<usize> = match generic {
            Family::Serif => vec![SERIF, SERIF_BOLD],
            Family::Mono => vec![MONO],
            Family::Sans | Family::System | Family::Default => vec![SANS, SANS_BOLD, SANS_ITALIC, SANS_BOLD_ITALIC],
        };
        for idx in bundled_pref.into_iter().chain(FALLBACK_ORDER) {
            if idx != primary && has(idx) {
                return Some(idx);
            }
        }
        // 3. Script-specific system fonts.
        for fam in crate::font_ext::script_fallback_families(ch) {
            if let Some(ids) = self.family_faces(&fam.to_ascii_lowercase()) {
                if let Some(idx) = self.best_of(&ids, prim_weight, prim_italic) {
                    if has(idx) {
                        return Some(idx);
                    }
                }
            }
        }
        // 4. Any registered face (bounded scan: loading hundreds of system
        //    fonts for one glyph is not worth it).
        let mut scanned = 0;
        for idx in self.visible_faces().into_iter().filter(|&idx| idx >= BUNDLED_COUNT) {
            if scanned >= 48 {
                break;
            }
            let already_loaded = self.faces.borrow()[idx].font.borrow().is_some();
            if !already_loaded {
                scanned += 1;
            }
            if has(idx) {
                return Some(idx);
            }
        }
        None
    }

    /// Shape a run: glyphs with their pen positions, with per-character
    /// font fallback when the primary face lacks a glyph. Runs of a face
    /// with OpenType layout tables are shaped with its GSUB/GPOS
    /// (ligatures, kerning, marks, joining and Indic forms).
    /// `letter_spacing` is added after every glyph (and turns off
    /// ligatures).
    pub fn shape(&self, font: FontId, size: f32, text: &str, letter_spacing: f32) -> Vec<ShapedGlyph> {
        let features = crate::ShapeFeatures { no_ligatures: letter_spacing.abs() > 0.001, no_kerning: false };
        self.shape_with(font, size, text, letter_spacing, features)
    }

    /// [`FontContext::shape`] with explicit font features.
    pub fn shape_with(&self, font: FontId, size: f32, text: &str, letter_spacing: f32, features: crate::ShapeFeatures) -> Vec<ShapedGlyph> {
        // A leading RLO / LRO (put there by bidi layout) gives the whole run
        // its direction: right-to-left runs come out in visual order.
        let (forced, skip) = bidi_override_prefix(text);
        let text = &text[skip..];
        let mut out = self.shape_run(font, text, features, forced).position(size, letter_spacing);
        if skip > 0 {
            for g in &mut out {
                g.byte_index += skip;
            }
        }
        out
    }

    /// Shape `text` into a scale-independent run: faces, fallback, direction
    /// and glyph ids are decided here; [`ShapedRun::position`] then applies
    /// a size and letter spacing. `shape_with` is exactly `shape_run` +
    /// `position`.
    pub(crate) fn shape_run(&self, font: FontId, text: &str, features: crate::ShapeFeatures, forced: Option<bool>) -> ShapedRun {
        let primary = self.resolve_index(font.0);
        let primary_face = self.face(primary);
        // Plain text whose characters are all in the face itself (nearly
        // every word) is one run of it: no look at each character.
        if forced.is_none() && !text.is_empty() {
            let cover = self.ascii_cover(primary);
            if text.bytes().all(|b| b < 0x7F && cover & (1u128 << b) != 0) && self.wants_shaping(primary) {
                if let Some(run) = self.shape_units(primary, text, features, None) {
                    return ShapedRun { segs: vec![RunSeg::Units { face: primary, start: 0, run }] };
                }
            }
        }
        let mut out: Vec<RunSeg> = Vec::new();
        const SPECIAL: usize = usize::MAX;
        let mut segs: Vec<(usize, usize, usize, bool)> = Vec::new(); // (start, end, face, rtl)
        let dirs = match forced {
            Some(true) => Some(vec![true; text.chars().count()]),
            Some(false) => None,
            None => rtl_chars(text),
        };
        let mut ci = 0usize;
        for (i, ch) in text.char_indices() {
            let end = i + ch.len_utf8();
            let joiner = matches!(ch, '\u{200C}' | '\u{200D}');
            let face = if ch == '\t' || (is_zero_width(ch) && !joiner) {
                SPECIAL
            } else {
                let prev = segs.last().map(|s| s.2).filter(|&f| f != SPECIAL);
                match prev {
                    Some(pf) if is_mark_like(ch) && (joiner || self.face(pf).metrics.lookup_glyph_index(ch) != 0) => pf,
                    _ if joiner => prev.unwrap_or(SPECIAL),
                    _ => self.lookup(primary, ch).0,
                }
            };
            let rtl = dirs.as_ref().map(|d| d[ci]).unwrap_or(false);
            ci += 1;
            match segs.last_mut() {
                Some(s) if s.2 == face && face != SPECIAL && s.3 == rtl => s.1 = end,
                _ => segs.push((i, end, face, rtl)),
            }
        }
        for (start, end, face_idx, seg_rtl) in segs {
            let run = &text[start..end];
            if face_idx == SPECIAL {
                let ch = run.chars().next().unwrap_or(' ');
                let tab = if ch == '\t' {
                    let space = primary_face.metrics.lookup_glyph_index(' ');
                    let upem = primary_face.metrics.units_per_em();
                    // The advance at size == upem is the unscaled value.
                    Some((primary_face.metrics.metrics_indexed(space, upem).advance_width, upem))
                } else {
                    None
                };
                out.push(RunSeg::Special { primary, tab, byte: start });
                continue;
            }
            if self.wants_shaping(face_idx) {
                let dir = if forced.is_some() || seg_rtl { Some(seg_rtl) } else { None };
                if let Some(units) = self.shape_units(face_idx, run, features, dir) {
                    out.push(RunSeg::Units { face: face_idx, start, run: units });
                    continue;
                }
            }
            // No layout tables: advances plus `kern` pairs (right-to-left
            // runs in reverse, with mirrored brackets).
            let face = self.face(face_idx);
            let upem = face.metrics.units_per_em();
            let mut prev: Option<u16> = None;
            let chars: Vec<(usize, char)> = if seg_rtl {
                run.char_indices().rev().map(|(i, c)| (i, mirror_bracket(c))).collect()
            } else {
                run.char_indices().collect()
            };
            let mut glyphs = Vec::with_capacity(chars.len());
            for (k, &(bi, ch)) in chars.iter().enumerate() {
                let glyph = face.metrics.lookup_glyph_index(ch);
                let kern = prev.and_then(|pg| face.metrics.horizontal_kern_indexed(pg, glyph, upem));
                let adv = face.metrics.metrics_indexed(glyph, upem).advance_width;
                // The spacing follows the last character of a cluster: the
                // base itself when the marks come before it (right to left).
                let ends_cluster = seg_rtl || chars.get(k + 1).is_none_or(|n| !is_combining(n.1));
                let spaced = !is_zero_width(ch) && ends_cluster && (!seg_rtl || !is_combining(ch));
                glyphs.push(PlainGlyph { glyph, kern, adv, spaced, byte: start + bi });
                prev = Some(glyph);
            }
            out.push(RunSeg::Plain { face: face_idx, upem, glyphs });
        }
        ShapedRun { segs: out }
    }

    /// Rasterize (cached) a glyph at a given size, grid-fitted vertically.
    pub fn rasterize(&self, font: FontId, glyph: u16, size: f32) -> Arc<GlyphBitmap> {
        self.rasterize_subpixel(font, glyph, size, 0)
    }

    /// Rasterize a glyph without grid fitting, for glyphs drawn rotated or
    /// skewed (the pixel grid is not the glyph's).
    pub fn rasterize_unhinted(&self, font: FontId, glyph: u16, size: f32) -> Arc<GlyphBitmap> {
        self.rasterize_key(font, glyph, size, 0, false)
    }

    /// Rasterize a glyph shifted right by `quarter`/4 px (subpixel
    /// positioning), grid-fitted vertically like FreeType's "slight"
    /// hinting: horizontal edges land on whole pixels relative to the
    /// baseline, horizontal positions are untouched.
    pub fn rasterize_subpixel(&self, font: FontId, glyph: u16, size: f32, quarter: u8) -> Arc<GlyphBitmap> {
        self.rasterize_key(font, glyph, size, quarter % 4, true)
    }

    fn rasterize_key(&self, font: FontId, glyph: u16, size: f32, quarter: u8, hinted: bool) -> Arc<GlyphBitmap> {
        crate::raster_fonts::rasterize_key(self, font, glyph, size, quarter, hinted)
    }

    /// Outline data of a face (cached; None when its bytes do not parse).
    pub(crate) fn hint_face(&self, face_idx: usize) -> Option<Arc<crate::glyph_raster::HintFace>> {
        if let Some(h) = self.hint_faces.borrow().get(&face_idx) {
            return h.clone();
        }
        let bytes = {
            let faces = self.faces.borrow();
            match faces.get(face_idx).map(|s| &s.source) {
                Some(FaceSource::Bytes(b)) => Some(FaceBytes::heap(Arc::clone(b))),
                Some(FaceSource::Static(b)) => Some(FaceBytes::from_static(b)),
                Some(FaceSource::Path(..)) => None,
                None => None,
            }
        };
        let bytes = bytes.or_else(|| self.face_bytes(face_idx));
        let made = bytes.and_then(crate::glyph_raster::HintFace::new).map(Arc::new);
        self.hint_faces.borrow_mut().insert(face_idx, made.clone());
        made
    }

    /// Append the unhinted outline of one shaped glyph at the run's
    /// baseline. Clipping uses the contours, independent of ink and stroke.
    pub fn append_glyph_path(
        &self,
        path: &mut Vec<crate::PathSeg>,
        glyph: &ShapedGlyph,
        size: f32,
        origin: crate::Point,
        limit: usize,
    ) -> bool {
        crate::raster_fonts::glyph_path(self, path, glyph, size, origin, limit)
    }

    /// Advance width of a single char (used for tab stops / list markers).
    pub fn char_advance(&self, font: FontId, size: f32, ch: char) -> f32 {
        if is_zero_width(ch) {
            return 0.0;
        }
        let primary = self.resolve_index(font.0);
        let face = self.face(primary);
        if ch == '\t' {
            let space = face.metrics.lookup_glyph_index(' ');
            return face.metrics.metrics_indexed(space, size).advance_width * 4.0;
        }
        let (face_idx, glyph) = self.lookup(primary, ch);
        self.face(face_idx).metrics.metrics_indexed(glyph, size).advance_width
    }

    /// Can the data of `font` be loaded (false: it resolves to the bundled
    /// sans, e.g. a system face whose file is unavailable)?
    pub fn is_face_available(&self, font: FontId) -> bool {
        self.try_face(font.0).is_some()
    }

    pub fn face_name(&self, font: FontId) -> String {
        let faces = self.faces.borrow();
        faces.get(font.0).or(faces.first()).map(|s| s.name.clone()).unwrap_or_default()
    }

    /// Number of faces eligible in this view. IDs are shared, not contiguous.
    pub fn face_count(&self) -> usize {
        self.visible_faces().len()
    }

    /// Whether `font` has a real glyph for `ch` (no fallback considered).
    pub fn has_glyph(&self, font: FontId, ch: char) -> bool {
        self.face(font.0).metrics.lookup_glyph_index(ch) != 0
    }

    /// Among candidate faces, the one best matching weight/style (CSS font
    /// matching).
    pub(crate) fn best_of(&self, ids: &[usize], weight: u16, italic: bool) -> Option<usize> {
        self.best_of_stretch(ids, weight, italic, 100)
    }

    /// CSS Fonts 4 §5.2 matching: width first (narrower faces first for a
    /// desired width at or below 100%, wider ones above), then style, then
    /// weight.
    pub(crate) fn best_of_stretch(&self, ids: &[usize], weight: u16, italic: bool, stretch: u16) -> Option<usize> {
        let faces = self.faces.borrow();
        let mut best: Option<(i64, usize)> = None;
        for &idx in ids {
            let Some(s) = faces.get(idx) else { continue };
            if s.failed.get() {
                continue;
            }
            // Among the unicode-range subsets of one style, the first
            // available font is one whose range includes U+0020 (CSS Fonts 4
            // §5.2): it gives the metrics of the text.
            let no_space = match s.unicode_range.as_deref() {
                Some(r) => !r.iter().any(|&(lo, hi)| lo <= 0x20 && hi >= 0x20),
                None => false,
            };
            let score = match_score(s, weight, italic, stretch) as i64 * 2 + no_space as i64;
            if best.map(|(b, _)| score < b).unwrap_or(true) {
                best = Some((score, idx));
            }
        }
        best.map(|(_, i)| i)
    }
}

/// CSS Fonts 4 §5.2 distance of a face from a requested width, style and
/// weight (lower is better): width first (narrower faces first for a desired
/// width at or below 100%, wider ones above), then style, then weight.
pub(crate) fn match_score(s: &FaceSlot, weight: u16, italic: bool, stretch: u16) -> i32 {
    match_distance((s.weight, s.weight_hi), s.italic, s.stretch, weight, italic, stretch)
}

/// [`match_score`] of the descriptors of a face.
fn match_distance(weights: (u16, u16), face_italic: bool, widths: (u16, u16), weight: u16, italic: bool, stretch: u16) -> i32 {
    let style_penalty = if face_italic == italic { 0 } else { 10_000 };
    let d = weight as i32;
    // A range matches as its value nearest to the desired one.
    let w = d.clamp(weights.0 as i32, weights.1.max(weights.0) as i32);
    let weight_penalty = if (400..=500).contains(&d) {
        // Weights from the desired one up to 500 first, then lighter ones
        // (closest first), then heavier than 500.
        if w >= d && w <= 500 {
            w - d
        } else if w < d {
            1000 + (d - w)
        } else {
            2000 + (w - d)
        }
    } else if d < 400 {
        // Lighter (or equal) weights first, closest first; then heavier.
        if w <= d {
            d - w
        } else {
            1000 + (w - d)
        }
    } else if w >= d {
        w - d
    } else {
        1000 + (d - w)
    };
    let (lo, hi) = (widths.0 as i32, widths.1 as i32);
    let want = stretch as i32;
    let stretch_penalty = if want >= lo && want <= hi {
        0
    } else if want <= 100 {
        if hi < want { want - hi } else { 1000 + (lo - want) }
    } else if lo > want {
        lo - want
    } else {
        1000 + (want - hi)
    };
    stretch_penalty * 100_000 + style_penalty + weight_penalty
}

/// Shift a coverage bitmap right by `frac` (0..1) pixels with linear
/// resampling (adds one column).
pub(crate) fn shift_coverage(b: &GlyphBitmap, frac: f32) -> GlyphBitmap {
    let w = b.width as usize;
    let h = b.height as usize;
    let nw = w + 1;
    let mut out = vec![0u8; nw * h];
    let f = frac;
    for y in 0..h {
        let src = &b.coverage[y * w..(y + 1) * w];
        let dst = &mut out[y * nw..(y + 1) * nw];
        for x in 0..nw {
            let left = if x < w { src[x] as f32 } else { 0.0 };
            let prev = if x > 0 { src[x - 1] as f32 } else { 0.0 };
            dst[x] = (left * (1.0 - f) + prev * f + 0.5) as u8;
        }
    }
    GlyphBitmap { width: nw as u32, height: b.height, left: b.left, top: b.top, coverage: out }
}

#[cfg(test)]
mod weight_range_tests {
    use super::*;

    /// CSS Fonts 4 §5.2: of two ranges below 400, the one reaching closer.
    #[test]
    fn a_weight_range_matches_by_its_nearest_value() {
        let slot = |lo: u16, hi: u16| FaceSlot {
            name: String::new(),
            family: "R".into(),
            family_lower: "r".into(),
            weight: lo,
            weight_hi: hi,
            italic: false,
            stretch: (100, 100),
            generic: None,
            unicode_range: None,
            metric_overrides: Default::default(),
            source: FaceSource::Static(&[]),
            font: RefCell::new(None),
            failed: Cell::new(false),
        };
        let score = |lo, hi, want| match_score(&slot(lo, hi), want, false, 100);
        assert!(score(350, 399, 400) < score(351, 398, 400));
        assert!(score(420, 440, 430) < score(450, 460, 430));
        assert_eq!(score(100, 900, 430), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_memory_drops_system_face_data_and_measures_the_same_afterwards() {
        let path = std::env::temp_dir().join(format!("rh-trim-test-{}.ttf", std::process::id()));
        std::fs::write(&path, include_bytes!("../../../assets/fonts/DejaVuSerif.ttf")).unwrap();
        let fc = FontContext::new();
        let id = fc.register(FaceSlot {
            name: "Trim Test".into(),
            family: "Trim Test".into(),
            family_lower: "trim test".into(),
            weight: 400,
            weight_hi: 400,
            italic: false,
            stretch: (100, 100),
            generic: None,
            unicode_range: None,
            metric_overrides: Default::default(),
            source: FaceSource::Path(path.clone(), 0),
            font: RefCell::new(None),
            failed: Cell::new(false),
        });
        let before = fc.measure(id, 16.0, "Hello, world");
        assert!(before > 0.0);
        assert!(fc.faces.borrow()[id.0].font.borrow().is_some());
        fc.trim_memory();
        assert!(fc.faces.borrow()[id.0].font.borrow().is_none(), "system face dropped");
        assert_eq!(fc.memory_report().2, 0, "glyph bitmaps dropped");
        assert_eq!(fc.measure(id, 16.0, "Hello, world"), before, "the face is parsed again on demand");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn layout_and_outline_raster_leave_fallback_geometry_unloaded() {
        let fc = FontContext::new();
        let font = fc.select(Family::Sans, 400, false);
        let parsed = fc.face(font.0);
        let original = fontdue::Font::from_bytes(parsed.source.as_slice(), fontdue_settings_at(parsed.source.index)).unwrap();
        for ch in ['W', ' ', 'é', 'Ж', 'א'] {
            let glyph = parsed.metrics.lookup_glyph_index(ch);
            assert_eq!(glyph, original.lookup_glyph_index(ch));
            for size in [11.0, 18.5, 32.0] {
                assert_eq!(parsed.metrics.metrics_indexed(glyph, size).advance_width,
                           original.metrics_indexed(glyph, size).advance_width);
                let bitmap = fc.rasterize(font, glyph, size);
                assert_eq!(bitmap.is_empty(), ch == ' ');
            }
        }
        assert!(parsed.raster.get().is_none());
    }

    #[test]
    fn kerning_can_be_turned_off_with_a_feature_variant() {
        let fc = FontContext::new();
        let f = fc.select(Family::Sans, 400, false);
        let nk = fc.with_features(f, &[(*b"kern", 0)]);
        assert_ne!(nk, f);
        assert_eq!(fc.with_features(f, &[(*b"kern", 0)]), nk, "variants are reused");
        // DejaVu Sans kerns "AV": without kerning the pair is the sum of
        // its advances.
        let sum = fc.measure(f, 32.0, "A") + fc.measure(f, 32.0, "V");
        let kerned = fc.measure(f, 32.0, "AV");
        let plain = fc.measure(nk, 32.0, "AV");
        assert!(kerned < sum - 0.5, "{kerned} vs {sum}");
        assert!((plain - sum).abs() < 0.01, "{plain} vs {sum}");
        assert_eq!(fc.metrics(nk, 16.0), fc.metrics(f, 16.0));
    }

    #[test]
    fn loads_and_measures() {
        let fc = FontContext::new();
        assert_eq!(fc.face_count(), BUNDLED_COUNT);
        let f = fc.select(Family::Sans, 400, false);
        assert_eq!(f, FontId(SANS));
        assert_eq!(fc.select(Family::Sans, 700, true), FontId(SANS_BOLD_ITALIC));
        assert_eq!(fc.select(Family::Serif, 700, false), FontId(SERIF_BOLD));
        assert_eq!(fc.select(Family::Mono, 700, true), FontId(MONO));
        let w = fc.measure(f, 16.0, "Hello");
        assert!(w > 20.0 && w < 80.0, "width {w}");
        assert!(fc.measure(f, 16.0, "") == 0.0);
        let m = fc.metrics(f, 16.0);
        assert!(m.ascent > 10.0 && m.descent > 2.0);
        assert_eq!(fc.face_name(f), "DejaVu Sans");
        // Bold should be wider.
        assert!(fc.measure(fc.select(Family::Sans, 700, false), 16.0, "Hello") > w);
    }

    /// The brand faces are private: generic families, default fonts, glyph
    /// fallback and system-font names of web content never reach them, while
    /// the browser interface selects them by name.
    #[test]
    fn brand_faces_are_private_to_the_interface() {
        let fc = FontContext::new();
        // (d) the interface and about: pages select them.
        assert_eq!(fc.select_ui(400), FontId(UI_SANS));
        assert_eq!(fc.select_ui(700), FontId(UI_SANS_BOLD));
        assert_eq!(fc.select_display(), FontId(UI_DISPLAY_BOLD));
        assert_eq!(fc.family_of(fc.select_ui(400)), UI_FAMILY);
        assert_eq!(fc.family_of(fc.select_display()), DISPLAY_FAMILY);
        let by_name = fc.select_family(&[UI_FAMILY.to_string()], Family::Sans, 700, false);
        assert_eq!(by_name, FontId(UI_SANS_BOLD));
        let display = fc.select_family(&[DISPLAY_FAMILY.to_string(), "sans-serif".to_string()], Family::Sans, 700, false);
        assert_eq!(display, FontId(UI_DISPLAY_BOLD));
        // (a) generic families and the default keep the DejaVu faces.
        for (name, weight, italic, want) in [
            ("sans-serif", 400, false, SANS),
            ("sans-serif", 700, false, SANS_BOLD),
            ("sans-serif", 400, true, SANS_ITALIC),
            ("system-ui", 400, false, SANS),
            ("serif", 400, false, SERIF),
            ("monospace", 400, false, MONO),
            ("ui-sans-serif", 700, false, SANS_BOLD),
        ] {
            let id = fc.select_family(&[name.to_string()], Family::Sans, weight, italic);
            assert_eq!(id, FontId(want), "{name} {weight} {italic}");
        }
        assert_eq!(fc.select_family(&["Nonexistent".to_string()], Family::Sans, 400, false), FontId(SANS));
        assert_eq!(fc.select(Family::Sans, 400, false), FontId(SANS));
        assert_eq!(fc.select(Family::Sans, 700, false), FontId(SANS_BOLD));
        assert_eq!(fc.select(Family::Serif, 400, false), FontId(SERIF));
        assert_eq!(fc.select(Family::Mono, 400, false), FontId(MONO));
        // (c) the name `Inter` (or the faces' internal names) is not theirs.
        assert!(!fc.has_family("Inter"));
        assert!(!fc.has_family("Space Grotesk"));
        assert!(fc.select_exact_family("inter", 400, false).is_none());
        assert!(fc.select_exact_family("space grotesk", 700, false).is_none());
        assert_eq!(fc.select_family(&["Inter".to_string()], Family::Sans, 400, false), FontId(SANS));
        assert_eq!(fc.select_family(&["Inter".to_string(), "serif".to_string()], Family::Sans, 400, false), FontId(SERIF));
        // (b) glyph fallback from any bundled or web face never lands on them.
        let web = fc.add_font_data("Page Face", 400, false, include_bytes!("../../../assets/fonts/DejaVuSansMono.ttf")).unwrap();
        let brand = [UI_SANS, UI_SANS_BOLD, UI_DISPLAY_BOLD];
        for ch in ['A', 'é', 'Ж', 'α', '€', '→', '…', '\u{2603}', '東'] {
            for prefer in [FontId(SANS), FontId(SERIF), FontId(MONO), web] {
                if let Some(f) = fc.fallback_for_char(ch, prefer) {
                    assert!(!brand.contains(&f.0), "{ch:?} fell back to a brand face from {prefer:?}");
                }
            }
        }
        // Text with a character the page face lacks is shaped with other faces than the brand ones.
        let shaped = fc.shape(web, 16.0, "Ж→é", 0.0);
        assert!(shaped.iter().all(|g| !brand.contains(&g.font.0)));
        // A brand face lacking a character falls back to the DejaVu faces.
        assert!(!fc.has_glyph(fc.select_ui(400), '\u{2315}'));
        let f = fc.fallback_for_char('\u{2315}', fc.select_ui(400));
        assert!(f.is_some_and(|f| f.0 < 7 || f.0 >= BUNDLED_COUNT), "{f:?}");
        // The faces load: Inter covers Latin, Greek and Cyrillic; Space
        // Grotesk only Latin (other scripts fall back to DejaVu).
        for idx in [UI_SANS, UI_SANS_BOLD, UI_DISPLAY_BOLD] {
            assert!(fc.try_face(idx).is_some());
            let chars: &[char] = if idx == UI_DISPLAY_BOLD { &['R', 'é', 'ñ'] } else { &['R', 'é', 'ñ', 'Ж', 'α'] };
            for &ch in chars {
                assert!(fc.has_glyph(FontId(idx), ch), "{idx} lacks {ch:?}");
            }
        }
        assert!(fc.fallback_for_char('Ж', FontId(UI_DISPLAY_BOLD)).is_some_and(|f| f.0 < 7));
        // The extra heap per context is the bundled bytes (none: they are shared from the binary).
        let extra = include_bytes!("../../../assets/fonts/Inter-Regular.subset.ttf").len()
            + include_bytes!("../../../assets/fonts/Inter-Bold.subset.ttf").len()
            + include_bytes!("../../../assets/fonts/SpaceGrotesk-Bold.subset.ttf").len();
        assert!(extra < 450_000, "brand font bytes grew to {extra}");
    }

    /// Every context shares the bundled font bytes baked into the binary
    /// instead of copying them to the heap.
    #[test]
    fn contexts_share_bundled_font_bytes() {
        let a = FontContext::new();
        let b = FontContext::new();
        for i in 0..BUNDLED_COUNT {
            let pa = a.shaping_data_ptr_for_test(i);
            let pb = b.shaping_data_ptr_for_test(i);
            assert_eq!(pa, pb, "bundled face {i} bytes are copied per context");
        }
        // And they live in the binary, not on the heap: same address as the
        // include_bytes! constant.
        assert!(a.faces.borrow()[..BUNDLED_COUNT].iter().all(|s| matches!(s.source, FaceSource::Static(_))));
    }

    /// Bundled faces load on first use, and every one of them is valid.
    #[test]
    fn bundled_faces_load_lazily_and_parse() {
        let fc = FontContext::new();
        assert!(fc.faces.borrow().iter().all(|s| s.font.borrow().is_none()), "nothing parsed up front");
        for i in 0..BUNDLED_COUNT {
            assert!(fc.try_face(i).is_some(), "bundled face {i} parses");
        }
    }

    /// Fallback candidates are screened by their character map before being
    /// loaded; the chosen face must still map the character once loaded,
    /// and the result must not depend on which faces were loaded before.
    #[test]
    fn fallback_faces_map_their_characters() {
        let chars = ['A', 'é', 'Ж', 'ש', 'ب', 'क', '中', 'あ', '한', '€', '→', '∑', '★', '♪', '😀', '\u{10FFFF}'];
        let fresh = || FontContext::with_system_fonts();
        let warm = fresh();
        // Load every face of the warm context first.
        for i in 0..warm.faces.borrow().len() {
            let _ = warm.try_face(i);
        }
        for &ch in &chars {
            let cold = fresh();
            let a = cold.fallback_for_char(ch, FontId(0));
            let b = warm.fallback_for_char(ch, FontId(0));
            assert_eq!(a, b, "fallback for {ch:?} depends on loaded faces");
            if let Some(f) = a {
                let face = cold.try_face(cold.resolve_index(f.0)).expect("chosen face loads");
                assert_ne!(face.metrics.lookup_glyph_index(ch), 0, "chosen face lacks {ch:?}");
            }
        }
    }

    /// Faces of one family differing only in width are kept apart and
    /// ranked by `font-stretch` (narrower first at or below 100%).
    #[test]
    fn web_faces_match_font_stretch() {
        let fc = FontContext::new();
        let sans = include_bytes!("../../../assets/fonts/DejaVuSans.ttf");
        let serif = include_bytes!("../../../assets/fonts/DejaVuSerif.ttf");
        let mono = include_bytes!("../../../assets/fonts/DejaVuSansMono.ttf");
        let normal = fc.add_font_data_stretch("W", 400, false, (100, 100), sans).unwrap();
        let condensed = fc.add_font_data_stretch("W", 400, false, (75, 75), serif).unwrap();
        let expanded = fc.add_font_data_stretch("W", 400, false, (125, 150), mono).unwrap();
        let family = ["W".to_string()];
        let pick = |stretch| fc.select_family_stretch(&family, Family::Sans, 400, false, stretch);
        assert_eq!(pick(100), normal);
        assert_eq!(pick(75), condensed);
        assert_eq!(pick(50), condensed, "narrower first, then wider");
        assert_eq!(pick(87), condensed);
        assert_eq!(pick(112), expanded, "wider first above 100%");
        assert_eq!(pick(140), expanded, "inside a range");
        assert_eq!(pick(200), expanded);
        assert_eq!(fc.select_family(&family, Family::Sans, 400, false), normal);
    }

    #[test]
    fn letter_spacing_follows_the_cluster() {
        assert_eq!(letter_spaced_chars("e\u{301}x\u{200B}"), 2);
        let fc = FontContext::new();
        let f = fc.select(Family::Sans, 400, false);
        let glyphs = fc.shape(f, 16.0, "e\u{301}e", 5.0);
        let plain = fc.shape(f, 16.0, "e\u{301}e", 0.0);
        let total = |g: &[ShapedGlyph]| g.last().map(|g| g.x + g.advance).unwrap();
        // Two clusters: the mark adds no spacing of its own.
        assert!((total(&glyphs) - total(&plain) - 10.0).abs() < 0.01, "{} vs {}", total(&glyphs), total(&plain));
    }

    #[test]
    fn shaping_and_fallback() {
        let fc = FontContext::new();
        let f = fc.select(Family::Sans, 400, false);
        let glyphs = fc.shape(f, 16.0, "a\u{200B}b\t漢", 0.0);
        assert_eq!(glyphs.len(), 5);
        assert_eq!(glyphs[1].glyph, ZERO_WIDTH_GLYPH);
        assert_eq!(glyphs[1].advance, 0.0);
        assert_eq!(glyphs[2].byte_index, 1 + '\u{200B}'.len_utf8());
        assert!(glyphs[3].advance > 0.0); // tab
        // CJK is missing from every bundled face -> glyph 0 of primary
        assert_eq!(glyphs[4].glyph, 0);
        assert_eq!(glyphs[4].font, f);
        // Letter spacing adds up
        let w0 = fc.measure(f, 16.0, "abc");
        let spaced = fc.shape(f, 16.0, "abc", 2.0);
        let w1 = spaced.last().map(|g| g.x + g.advance).unwrap();
        assert!((w1 - (w0 + 6.0)).abs() < 0.01);
        // A char only in Serif? DejaVu Sans is very complete; just make sure
        // fallback picks a face that has the glyph when primary is Mono.
        let mono = fc.select(Family::Mono, 400, false);
        let g = fc.shape(mono, 16.0, "☃", 0.0);
        if !fc.has_glyph(mono, '☃') {
            assert_ne!(g[0].font, mono);
        }
    }

    #[test]
    fn opentype_shaping() {
        let fc = FontContext::new();
        let f = fc.select(Family::Sans, 400, false);
        // GPOS kerning pulls "AV" together.
        let a = fc.measure(f, 40.0, "A");
        let v = fc.measure(f, 40.0, "V");
        assert!(fc.measure(f, 40.0, "AV") < a + v - 1.0, "AV is kerned");
        // Arabic letters take their joining forms (other glyphs than the
        // isolated ones of the cmap).
        let word = fc.shape(f, 20.0, "\u{0633}\u{0644}\u{0627}\u{0645}", 0.0);
        let face = fc.face(f.0);
        let isolated: Vec<u16> = "\u{0633}\u{0644}\u{0627}\u{0645}".chars().map(|c| face.metrics.lookup_glyph_index(c)).collect();
        assert!(isolated.iter().all(|g| *g != 0), "DejaVu Sans has Arabic");
        let shaped: Vec<u16> = word.iter().map(|g| g.glyph).collect();
        assert!(shaped.iter().any(|g| !isolated.contains(g)), "joining forms: {shaped:?} vs {isolated:?}");
        // Right-to-left: glyphs come out in visual order (last char first).
        assert!(word.first().unwrap().byte_index > word.last().unwrap().byte_index);
        // Letter spacing turns ligatures off and is added per glyph.
        let spaced = fc.shape(f, 16.0, "ff", 3.0);
        assert_eq!(spaced.len(), 2);
    }

    /// Digest of the shaped output over a text corpus; the value printed
    /// must not change across the shape/position split (compared against the
    /// parent commit by hand).
    #[test]
    fn shape_digest_over_corpus() {
        let fc = FontContext::new();
        let mut h: u64 = 0xcbf29ce484222325;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x100000001b3);
        };
        let texts = [
            "Hello, world", "office ffi fl affluent", "a\tb\tc", "zero\u{200B}width\u{200D}join", "\u{202E}abc\u{202C}",
            "\u{5d0}\u{5d1}\u{5d2} abc (x) \u{5d3}", "\u{627}\u{644}\u{639}\u{631}\u{628}\u{64a}\u{629} 123", "e\u{301} a\u{308}",
            "\u{1F600} smile \u{2603}", "\u{4e2d}\u{6587} fallback", "AV To Ty kerning", "",
        ];
        for fam in [Family::Sans, Family::Serif, Family::Mono] {
            for (w, it) in [(400, false), (700, true)] {
                let f = fc.select(fam, w, it);
                for t in texts {
                    for size in [8.0f32, 13.0, 16.0, 21.0, 24.0, 39.375, 48.0] {
                        for ls in [0.0f32, 0.5, 3.0, -1.0] {
                            for g in fc.shape(f, size, t, ls) {
                                mix(g.font.0 as u64);
                                mix(g.glyph as u64);
                                mix(g.x.to_bits() as u64);
                                mix(g.advance.to_bits() as u64);
                                mix(g.dx.to_bits() as u64);
                                mix(g.dy.to_bits() as u64);
                                mix(g.byte_index as u64);
                            }
                        }
                    }
                }
            }
        }
        println!("SHAPE_DIGEST {h:016x}");
        assert_ne!(h, 0xcbf29ce484222325);
    }

    #[test]
    fn rasterize_cached() {
        let fc = FontContext::new();
        let f = fc.select(Family::Sans, 400, false);
        let g = fc.shape(f, 20.0, "A", 0.0)[0];
        let a = fc.rasterize(g.font, g.glyph, 20.0);
        let b = fc.rasterize(g.font, g.glyph, 20.0);
        assert!(std::sync::Arc::ptr_eq(&a, &b));
        assert!(a.width > 5 && a.height > 10);
        assert!(a.top > 0);
        assert!(a.coverage.iter().any(|&c| c == 255));
        let z = fc.rasterize(f, ZERO_WIDTH_GLYPH, 20.0);
        assert!(z.is_empty());
    }
}


/// A font face registered by name (web font or system font).
#[derive(Debug, Clone, PartialEq)]
pub struct FaceInfo {
    pub family: String,
    pub weight: u16,
    pub italic: bool,
    pub id: FontId,
}

