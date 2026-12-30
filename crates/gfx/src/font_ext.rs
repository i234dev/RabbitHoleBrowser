//! Web fonts (`@font-face`: TTF/OTF/WOFF/WOFF2), system font discovery and
//! CSS family matching.

pub mod instance;
pub mod sfnt;
pub mod sysfonts;
pub mod woff;
pub mod woff2;

use crate::font::{FaceInfo, FaceSlot, FaceSource, Family, FontContext, FontId, BUNDLED_COUNT};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

/// Starts a name in a family list that stood after a generic family: a web
/// font of that name serves the characters the generic's font lacks.
pub const AFTER_GENERIC: char = '\u{1}';

/// In a fallback chain: the faces after it draw private-use characters only.
pub(crate) const PRIVATE_USE_ONLY: usize = usize::MAX;

/// The names of a family list for SVG text, up to its generic family.
pub fn listed_families(list: &[String]) -> String {
    list.iter().filter(|f| !f.starts_with(AFTER_GENERIC)).map(String::as_str).collect::<Vec<_>>().join(", ")
}

/// Well-known system families to try for a character's script before
/// scanning everything.
pub fn script_fallback_families(ch: char) -> &'static [&'static str] {
    let c = ch as u32;
    match c {
        0x0590..=0x05FF => &["Noto Sans Hebrew", "Segoe UI", "Arial", "Arial Hebrew", "DejaVu Sans"],
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            &["Noto Sans Arabic", "Segoe UI", "Arial", "Geeza Pro", "Noto Naskh Arabic", "DejaVu Sans"]
        }
        0x0900..=0x097F => &["Noto Sans Devanagari", "Nirmala UI", "Kohinoor Devanagari", "Mangal", "Lohit Devanagari"],
        0x0980..=0x0DFF => &["Nirmala UI", "Noto Sans Bengali", "Noto Sans Tamil", "Noto Sans Telugu", "Noto Sans Kannada", "Noto Sans Malayalam"],
        0x0E00..=0x0E7F => &["Noto Sans Thai", "Leelawadee UI", "Thonburi", "Tahoma"],
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => &["Noto Sans CJK KR", "Malgun Gothic", "Apple SD Gothic Neo", "NanumGothic", "Noto Sans KR"],
        0x3040..=0x30FF | 0x31F0..=0x31FF => &["Noto Sans CJK JP", "Yu Gothic", "Meiryo", "Hiragino Sans", "Hiragino Kaku Gothic ProN", "MS Gothic", "Noto Sans JP"],
        0x2E80..=0x2FDF | 0x3000..=0x303F | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => &[
            "Noto Sans CJK SC",
            "Microsoft YaHei",
            "PingFang SC",
            "Hiragino Sans GB",
            "SimSun",
            "Noto Sans CJK JP",
            "Noto Sans CJK TC",
            "WenQuanYi Zen Hei",
            "WenQuanYi Micro Hei",
            "Yu Gothic",
            "Meiryo",
            "Microsoft JhengHei",
            "Noto Sans SC",
        ],
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2300..=0x23FF | 0x2B00..=0x2BFF | 0xFE00..=0xFE0F => {
            &["Segoe UI Emoji", "Apple Color Emoji", "Noto Color Emoji", "Noto Emoji", "Segoe UI Symbol", "Symbola", "DejaVu Sans"]
        }
        0x2000..=0x2BFF | 0x1D400..=0x1D7FF => &["Segoe UI Symbol", "Noto Sans Symbols", "Noto Sans Symbols2", "Apple Symbols", "Symbola", "DejaVu Sans"],
        0x0370..=0x03FF | 0x0400..=0x052F => &["Segoe UI", "Arial", "Helvetica", "Noto Sans", "Liberation Sans", "DejaVu Sans"],
        _ => &["Noto Sans", "Segoe UI", "Arial", "Helvetica", "Liberation Sans", "Arial Unicode MS", "DejaVu Sans"],
    }
}

/// Platform default candidates for the generic families.
fn generic_candidates(name: &str) -> Option<&'static [&'static str]> {
    let platform = if cfg!(target_os = "android") {
        Platform::Android
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::Mac
    } else {
        Platform::Linux
    };
    generic_candidates_for(name, platform)
}

/// The family name in the file of San Francisco, the font Core Text gives
/// for the interface of macOS.
const MAC_SYSTEM_FONT: &str = "System Font";

#[cfg(test)]
pub(crate) fn first_generic_candidate(name: &str) -> Option<&'static str> {
    generic_candidates(name)?.first().copied()
}

/// The platform whose generic family mapping applies.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Platform {
    Android,
    Windows,
    Mac,
    Linux,
}

/// [`generic_candidates`] for Android (`android`, the Chrome-on-Android
/// mapping of the stock fonts) or for the desktop platforms.
fn generic_candidates_for(name: &str, platform: Platform) -> Option<&'static [&'static str]> {
    // Chrome's own defaults: `sans-serif` is Arial on Windows and Helvetica
    // on macOS (only `system-ui` and friends are the UI font).
    match (platform, name) {
        (Platform::Windows, "sans-serif") => return Some(&["Arial", "Liberation Sans", "Noto Sans", "Segoe UI", "DejaVu Sans", "Helvetica"]),
        (Platform::Mac, "sans-serif") => return Some(&["Helvetica", "Arial", "Liberation Sans", "Noto Sans", "DejaVu Sans"]),
        // (First what fontconfig answers, see `sysfonts::generic_alias`.)
        (Platform::Linux, "sans-serif") => return Some(&[".generic sans-serif", "Arial", "Liberation Sans", "Noto Sans", "DejaVu Sans", "Helvetica", "Cantarell", "Ubuntu", "Roboto"]),
        (Platform::Windows, "serif") => return Some(&["Times New Roman", "Liberation Serif", "Noto Serif", "Georgia", "DejaVu Serif"]),
        (Platform::Mac, "serif") => return Some(&["Times", "Times New Roman", "Liberation Serif", "Noto Serif", "DejaVu Serif"]),
        (Platform::Linux, "serif") => return Some(&[".generic serif", "Times New Roman", "Liberation Serif", "Noto Serif", "DejaVu Serif", "Georgia", "Times"]),
        (Platform::Windows, "monospace") => return Some(&["Consolas", "Courier New", "Liberation Mono", "Noto Sans Mono", "DejaVu Sans Mono"]),
        (Platform::Mac, "monospace") => return Some(&["Menlo", "Courier", "Courier New", "Liberation Mono", "Noto Sans Mono", "DejaVu Sans Mono"]),
        (Platform::Linux, "monospace") => return Some(&[".generic monospace", "Liberation Mono", "DejaVu Sans Mono", "Noto Sans Mono", "Courier New", "Consolas", "Menlo"]),
        (Platform::Mac, "system-ui" | "ui-sans-serif" | "-apple-system") => return Some(&[MAC_SYSTEM_FONT, "Helvetica Neue", "Helvetica", "Arial"]),
        (Platform::Linux, "system-ui" | "ui-sans-serif") => return Some(&[".generic system-ui", "Cantarell", "Ubuntu", "Noto Sans", "Liberation Sans", "DejaVu Sans"]),
        _ => {}
    }
    if platform == Platform::Android {
        match name {
            "sans-serif" | "system-ui" | "ui-sans-serif" | "-apple-system" | "fantasy" => return Some(&["Roboto", "Noto Sans", "Droid Sans", "DejaVu Sans"]),
            "cursive" => return Some(&["Dancing Script", "Roboto", "DejaVu Sans"]),
            "serif" | "ui-serif" => return Some(&["Noto Serif", "Droid Serif", "DejaVu Serif"]),
            "monospace" | "ui-monospace" => return Some(&["Droid Sans Mono", "Cutive Mono", "Noto Sans Mono", "DejaVu Sans Mono"]),
            "emoji" => return Some(&["Noto Color Emoji", "Samsung Color Emoji", "Noto Emoji"]),
            _ => {}
        }
    }
    Some(match name {
        "sans-serif" | "system-ui" | "ui-sans-serif" | "-apple-system" | "cursive" | "fantasy" => {
            &["Segoe UI", "Helvetica Neue", "Helvetica", "Arial", "Noto Sans", "Liberation Sans", "DejaVu Sans", "Cantarell", "Ubuntu", "Roboto"]
        }
        "serif" | "ui-serif" => &["Times New Roman", "Georgia", "Times", "Noto Serif", "Liberation Serif", "DejaVu Serif"],
        "monospace" | "ui-monospace" => &["Consolas", "Menlo", "Cascadia Mono", "SF Mono", "Courier New", "Noto Sans Mono", "Liberation Mono", "DejaVu Sans Mono"],
        "emoji" => &["Segoe UI Emoji", "Apple Color Emoji", "Noto Color Emoji", "Noto Emoji"],
        "math" => &["Cambria Math", "STIX Two Math", "Latin Modern Math", "DejaVu Math TeX Gyre", "DejaVu Serif"],
        "fangsong" => &["FangSong", "Noto Serif CJK SC"],
        _ => return None,
    })
}

impl FontContext {
    /// Register a font from raw bytes (TTF/OTF, TTC, WOFF, WOFF2) under
    /// `family` with the given weight/style (from the `@font-face`
    /// descriptors). Returns None when the data cannot be decoded.
    pub fn add_font_data(&self, family: &str, weight: u16, italic: bool, data: &[u8]) -> Option<FontId> {
        self.add_font_data_stretch(family, weight, italic, (100, 100), data)
    }

    /// [`FontContext::add_font_data`] with the face's `font-stretch` range
    /// in percent (min, max).
    pub fn add_font_data_stretch(&self, family: &str, weight: u16, italic: bool, stretch: (u16, u16), data: &[u8]) -> Option<FontId> {
        self.add_font_data_ranged(family, weight, italic, stretch, None, data)
    }

    /// [`FontContext::add_font_data_stretch`] with the face's
    /// `unicode-range` (inclusive code point ranges; `None` for all).
    /// Faces of one family and style that differ only in their ranges form
    /// a composite font (CSS Fonts 4 §4.5): each character uses the face
    /// whose range includes it, later registrations first.
    pub fn add_font_data_ranged(&self, family: &str, weight: u16, italic: bool, stretch: (u16, u16), unicode_range: Option<&[(u32, u32)]>, data: &[u8]) -> Option<FontId> {
        self.add_font_face(family, (weight, weight), italic, stretch, unicode_range, data).into_iter().next()
    }

    /// Register an `@font-face` with its weight range (min, max). A
    /// variable font is drawn at the axis values the descriptors select
    /// (CSS Fonts 4 §5.1: they clamp the variations): one static instance
    /// per hundred of weight in the range, so each requested weight finds
    /// its own. Other fonts register once, at the range's minimum.
    /// Returns the registered faces (empty when the data cannot be used).
    pub fn add_font_face(&self, family: &str, weight: (u16, u16), italic: bool, stretch: (u16, u16), unicode_range: Option<&[(u32, u32)]>, data: &[u8]) -> Vec<FontId> {
        self.add_font_face_with_metrics(family, weight, italic, stretch, unicode_range, crate::MetricOverrides::default(), data)
    }

    /// [`FontContext::add_font_face`] with the rule's `ascent-override`,
    /// `descent-override` and `line-gap-override` descriptors (faces that
    /// differ in them are distinct).
    #[allow(clippy::too_many_arguments)]
    pub fn add_font_face_with_metrics(&self, family: &str, weight: (u16, u16), italic: bool, stretch: (u16, u16), unicode_range: Option<&[(u32, u32)]>, metric_overrides: crate::MetricOverrides, data: &[u8]) -> Vec<FontId> {
        // Raw SFNT can be compared against the store without first copying it.
        let sfnt = match data.get(..4) {
            Some([0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true") => std::borrow::Cow::Borrowed(data),
            _ => match decode_font_container(data) {
                Some(d) => std::borrow::Cow::Owned(d),
                None => return Vec::new(),
            },
        };
        let lo = weight.0.clamp(1, 1000);
        let hi = weight.1.clamp(lo, 1000);
        let mut weights = vec![lo];
        if hi > lo {
            weights.extend((1..=9).map(|n| n * 100).filter(|&w| w > lo && w < hi));
            weights.push(hi);
        }
        let axes = |w: u16| {
            let mut axes = vec![(*b"wght", w as f32)];
            if stretch.0 == stretch.1 {
                axes.push((*b"wdth", stretch.0 as f32));
            }
            if italic {
                axes.push((*b"ital", 1.0));
            }
            axes
        };
        if !instance::has_axis(sfnt.as_ref(), b"wght") {
            // Not weight-variable: one face for the whole range (other axes
            // still follow the descriptors).
            let face = match instance::instantiate(sfnt.as_ref(), &axes(lo)) {
                Some(static_font) => std::borrow::Cow::Owned(static_font),
                None => sfnt,
            };
            return self.register_sfnt(family, (lo, hi), italic, stretch, unicode_range, metric_overrides, face).into_iter().collect();
        }
        let mut out = Vec::new();
        for w in weights {
            let face = match instance::instantiate(sfnt.as_ref(), &axes(w)) {
                Some(static_font) => std::borrow::Cow::Owned(static_font),
                None => std::borrow::Cow::Borrowed(sfnt.as_ref()),
            };
            out.extend(self.register_sfnt(family, (w, w), italic, stretch, unicode_range, metric_overrides, face));
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn register_sfnt(&self, family: &str, (weight, weight_hi): (u16, u16), italic: bool, stretch: (u16, u16), unicode_range: Option<&[(u32, u32)]>, metric_overrides: crate::MetricOverrides, sfnt: std::borrow::Cow<[u8]>) -> Option<FontId> {
        // An empty or full range is no restriction.
        let unicode_range: Option<Rc<[(u32, u32)]>> = unicode_range
            .filter(|r| !r.iter().any(|&(lo, hi)| lo == 0 && hi >= 0x10FFFF))
            .map(Rc::from);
        let family = family.trim().trim_matches('"').trim_matches('\'').to_string();
        if family.is_empty() {
            return None;
        }
        let family_lower = family.to_ascii_lowercase();
        let (existing_binding, existing_data) = {
            let faces = self.faces.borrow();
            let mut binding = None;
            let mut data = None;
            let candidates = self.byte_faces.borrow();
            for &idx in candidates.get(&Self::bytes_key(sfnt.as_ref())).into_iter().flatten() {
                let slot = &faces[idx];
                let Some(shared) = slot.source.share_bytes() else { continue };
                let same = match &shared {
                    FaceSource::Bytes(b) => b.as_slice() == sfnt.as_ref(),
                    FaceSource::Static(b) => *b == sfnt.as_ref(),
                    FaceSource::Path(..) => false,
                };
                if !same {
                    continue;
                }
                data = Some((shared, slot.font.borrow().clone()));
                if slot.generic.is_none()
                    && slot.family_lower == family_lower
                    && slot.weight == weight
                    && slot.weight_hi == weight_hi
                    && slot.italic == italic
                    && slot.stretch == stretch
                    && slot.unicode_range == unicode_range
                    && slot.metric_overrides == metric_overrides
                {
                    binding = Some(idx);
                    break;
                }
            }
            (binding, data)
        };
        if let Some(idx) = existing_binding {
            self.bind_face(idx);
            return Some(FontId(idx));
        }
        // Interning hits above remain usable even at capacity. Nothing is
        // published or charged until decoding and parsing have both succeeded.
        let additional_bytes = if existing_data.is_some() { 0 } else { sfnt.len() };
        let retained_bytes = self.web_sfnt_bytes.get().checked_add(additional_bytes)?;
        if self.web_bindings.get() >= self.limits.max_web_bindings || retained_bytes > self.limits.max_sfnt_bytes {
            return None;
        }
        let (bytes, parsed) = existing_data.unwrap_or_else(|| (FaceSource::Bytes(Arc::new(sfnt.into_owned())), None));
        let font = match parsed {
            Some(font) => font,
            None => {
                let face_bytes = match &bytes {
                    FaceSource::Bytes(b) => crate::facebytes::FaceBytes::heap(b.clone()),
                    FaceSource::Static(b) => crate::facebytes::FaceBytes::from_static(b),
                    FaceSource::Path(..) => return None,
                };
                crate::font::ParsedFace::new(face_bytes)?
            }
        };
        if !metric_overrides.is_empty() {
            self.shaping.any_metric_overrides.set(true);
        }
        let name = format!("{family} {weight}{}", if italic { " Italic" } else { "" });
        let id = self.register(FaceSlot {
            name,
            family_lower,
            family,
            weight,
            weight_hi,
            italic,
            stretch,
            generic: None,
            unicode_range,
            metric_overrides,
            source: bytes,
            font: RefCell::new(Some(font)),
            failed: Cell::new(false),
        });
        self.web_bindings.set(self.web_bindings.get() + 1);
        self.web_sfnt_bytes.set(retained_bytes);
        Some(id)
    }

    /// Scan the platform font directories and register every TTF/OTF/TTC
    /// face by family name. Only the font headers are read now; glyph data
    /// is parsed on first use. Returns the number of faces found.
    pub fn load_system_fonts(&self) -> usize {
        if self.system_loaded.get() {
            return 0;
        }
        self.system_loaded.set(true);
        // A system scan belongs to the host catalog even when requested
        // through a document view. Other views share the loaded flag.
        let host = self.host_scope();
        let found = sysfonts::scan_system_fonts();
        let n = found.len();
        let found = found.into_iter().flat_map(|f| {
            // The interface font of macOS is one variable file.
            let weights = if cfg!(target_os = "macos") && f.family == MAC_SYSTEM_FONT { 1..=9 } else { 0..=0 };
            weights.map(move |w| match w * 100 {
                0 => f.clone(),
                weight => sysfonts::SystemFace { weight, index: crate::shaping::instance_index(f.index, weight), ..f.clone() },
            })
        });
        for f in found {
            if host.has_exact_face(&f.family, f.weight, f.italic) {
                continue;
            }
            host.register(FaceSlot {
                name: f.full_name.clone(),
                family_lower: f.family.to_ascii_lowercase(),
                family: f.family,
                weight: f.weight,
                weight_hi: f.weight,
                italic: f.italic,
                stretch: (100, 100),
                generic: None,
                unicode_range: None,
                metric_overrides: Default::default(),
                source: FaceSource::Path(f.path, f.index),
                font: RefCell::new(None),
                failed: Cell::new(false),
            });
        }
        n
    }

    fn has_exact_face(&self, family: &str, weight: u16, italic: bool) -> bool {
        let key = family.to_ascii_lowercase();
        let faces = self.faces.borrow();
        self.family_faces(&key)
            .map(|ids| ids.iter().any(|&i| faces[i].weight == weight && faces[i].italic == italic && i >= BUNDLED_COUNT))
            .unwrap_or(false)
    }

    /// Pick the best face for a CSS family list, falling back to the
    /// bundled face for `generic`.
    pub fn select_family(&self, families: &[String], generic: Family, weight: u16, italic: bool) -> FontId {
        self.select_family_stretch(families, generic, weight, italic, 100)
    }

    /// [`FontContext::select_family`] for a `font-stretch` in percent. Width
    /// only ranks faces within a family, so host faces (all `normal`) are
    /// unaffected.
    pub fn select_family_stretch(&self, families: &[String], generic: Family, weight: u16, italic: bool, stretch: u16) -> FontId {
        let id = self.select_listed_family(families, generic, weight, italic, stretch);
        if !families.last().is_some_and(|f| f.starts_with(AFTER_GENERIC)) {
            return id;
        }
        // Web fonts named after the generic family: the last of the chain.
        let web: Vec<usize> = families.iter().filter_map(|f| f.strip_prefix(AFTER_GENERIC))
            .filter_map(|f| self.select_exact_family_stretch(&f.to_ascii_lowercase(), weight, italic, stretch))
            .map(|f| f.0).filter(|&f| self.is_web_face(f)).collect();
        if web.is_empty() {
            return id;
        }
        let mut chain = self.shaping.chains.borrow().get(&id.0).map_or_else(|| vec![self.select_default(generic, weight, italic, stretch).0], |c| c.to_vec());
        // (`system-ui` stands for the system's fonts of every script.)
        if generic == Family::System {
            chain.push(PRIVATE_USE_ONLY);
        }
        chain.extend(web);
        self.with_chain(id, chain)
    }

    /// Did the page bring face `idx`? (A face of this view alone.)
    fn is_web_face(&self, idx: usize) -> bool {
        let base = self.variant_base(idx);
        let faces = self.faces.borrow();
        !Rc::ptr_eq(&self.by_family, &self.base_families)
            && faces.get(base).is_some_and(|s| self.by_family.borrow().get(&s.family_lower).is_some_and(|ids| ids.contains(&base)))
    }

    /// The web font that draws the private-use character `ch` for a list
    /// whose first face is the system's: what a system font has there is
    /// not what the page means.
    pub(crate) fn private_use_face(&self, primary: usize, ch: char) -> Option<(usize, u16)> {
        let chain = self.shaping.chains.borrow().get(&primary).cloned()?;
        if self.is_web_face(primary) {
            return None;
        }
        chain.iter().filter(|&&f| self.is_web_face(f) && self.covers(f, ch as u32)).find_map(|&f| {
            let glyph = self.try_face(f)?.metrics.lookup_glyph_index(ch);
            (glyph != 0).then_some((f, glyph))
        })
    }

    fn select_listed_family(&self, families: &[String], generic: Family, weight: u16, italic: bool, stretch: u16) -> FontId {
        for (i, fam) in families.iter().enumerate() {
            let Some(id) = self.select_one_family(fam, generic, weight, italic, stretch) else { continue };
            // A character the chosen family has no glyph for (outside its
            // unicode-ranges, or simply missing from the font) is drawn
            // with the next family of the list that has it (CSS Fonts 4
            // §5.2), e.g. an icon font listed after a text font. Only a
            // later named family (not a generic keyword, which the generic
            // fallback covers) makes the chain worth a face variant.
            // (Host fonts keep the generic fallback: a variant per system
            // font would cost more than it gives.)
            let (primary_family, web) = self.faces.borrow().get(id.0).map(|s| (s.family_lower.clone(), matches!(s.source, FaceSource::Bytes(_) | FaceSource::Static(_)))).unwrap_or_default();
            let later: Vec<usize> = families[i + 1..].iter().filter_map(|f| self.select_one_family(f, generic, weight, italic, stretch)).map(|f| f.0).collect();
            let names_other_family = web && later.iter().any(|&f| self.faces.borrow().get(f).is_some_and(|s| s.generic.is_none() && s.family_lower != primary_family));
            if self.has_range_limits(id) || names_other_family {
                let mut chain = later;
                let last = self.select_default(generic, weight, italic, stretch).0;
                if !chain.contains(&last) {
                    chain.push(last);
                }
                return self.with_chain(id, chain);
            }
            return id;
        }
        self.select_default(generic, weight, italic, stretch)
    }

    /// The face used when no family of a list matches (see
    /// [`FontContext::select`]).
    fn select_default(&self, generic: Family, weight: u16, italic: bool, _stretch: u16) -> FontId {
        self.select(generic, weight, italic)
    }

    /// The host's face for the generic keyword of `generic`
    /// (page `@font-face` rules never take over a generic), cached per
    /// host font generation; the bundled face when no system font matches.
    pub(crate) fn select_host_generic(&self, generic: Family, weight: u16, italic: bool) -> FontId {
        let generation = self.base_generation.get();
        {
            let mut c = self.host_generic.borrow_mut();
            if c.0 != generation {
                *c = (generation, std::collections::HashMap::new());
            }
            if let Some(id) = c.1.get(&(generic, weight, italic)) {
                return *id;
            }
        }
        let keyword = match generic {
            Family::Sans => "sans-serif",
            Family::Serif => "serif",
            Family::Mono => "monospace",
            Family::System => "system-ui",
            // (The standard font of other desktop browsers has serifs.)
            Family::Default if cfg!(target_os = "android") => "sans-serif",
            Family::Default => "serif",
        };
        let host = self.host_scope();
        let id = generic_candidates(keyword)
            .and_then(|cands| cands.iter().find_map(|c| host.select_exact_family(c, weight, italic)))
            .unwrap_or_else(|| self.select_bundled(generic, weight, italic));
        self.host_generic.borrow_mut().1.insert((generic, weight, italic), id);
        id
    }

    /// The face one entry of a `font-family` list selects, if any.
    fn select_one_family(&self, fam: &str, generic: Family, weight: u16, italic: bool, stretch: u16) -> Option<FontId> {
        // A quoted generic keyword names a family literally.
        if let Some(quoted) = fam.trim().strip_prefix('"').and_then(|f| f.strip_suffix('"')) {
            return self.select_exact_family_stretch(&quoted.to_ascii_lowercase(), weight, italic, stretch);
        }
        let name = fam.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase();
        if name.is_empty() {
            return None;
        }
        if let Some(candidates) = generic_candidates(&name) {
            for c in candidates {
                if let Some(id) = self.select_exact_family(c, weight, italic) {
                    return Some(id);
                }
            }
            // A generic keyword with no system match: use the bundled face.
            let g = match name.as_str() {
                "serif" | "ui-serif" => Family::Serif,
                "monospace" | "ui-monospace" => Family::Mono,
                _ => generic,
            };
            return Some(self.select_bundled(g, weight, italic));
        }
        self.select_exact_family_stretch(&name, weight, italic, stretch)
    }

    /// Does any face of `font`'s family have a unicode-range?
    fn has_range_limits(&self, font: FontId) -> bool {
        let family = match self.faces.borrow().get(font.0) {
            Some(s) if s.generic.is_none() => s.family_lower.clone(),
            _ => return false,
        };
        let faces = self.faces.borrow();
        self.family_faces(&family).is_some_and(|ids| ids.iter().any(|&i| faces.get(i).is_some_and(|s| s.unicode_range.is_some())))
    }

    /// Resolve a generic through host fonts, without treating a document's
    /// named aliases as platform generic candidates. Unknown generic names
    /// use Sans; the rounded generic currently shares the Sans fallback.
    pub fn select_generic_family(&self, family: &str, weight: u16, italic: bool) -> FontId {
        let family = family.to_ascii_lowercase();
        let family = if family == "ui-rounded" { "sans-serif".to_string() } else { family };
        if generic_candidates(&family).is_none() {
            return self.select_bundled(Family::Sans, weight, italic);
        }
        self.host_scope().select_family(&[family], Family::Sans, weight, italic)
    }

    /// Select a literal family name without interpreting generic keywords.
    /// A quoted CSS family such as `"serif"` uses this path.
    pub fn select_exact_family(&self, family_lower: &str, weight: u16, italic: bool) -> Option<FontId> {
        self.select_exact_family_stretch(family_lower, weight, italic, 100)
    }

    pub(crate) fn select_exact_family_stretch(&self, family_lower: &str, weight: u16, italic: bool, stretch: u16) -> Option<FontId> {
        let ids = self.family_faces(&family_lower.to_ascii_lowercase())?;
        let idx = self.best_of_stretch(&ids, weight, italic, stretch)?;
        // Make sure the face actually loads.
        self.try_face(idx)?;
        Some(FontId(idx))
    }

    /// True when `font` is an upright face chosen for an italic request.
    pub fn needs_synthetic_italic(&self, font: FontId, italic: bool) -> bool {
        if !italic {
            return false;
        }
        let faces = self.faces.borrow();
        faces.get(font.0).map(|s| !s.italic).unwrap_or(false)
    }

    /// True when `font` is a non-bold face chosen for a bold request.
    pub fn needs_synthetic_bold(&self, font: FontId, weight: u16) -> bool {
        if weight < 600 {
            return false;
        }
        let faces = self.faces.borrow();
        faces.get(font.0).map(|s| s.weight < 600).unwrap_or(false)
    }

    /// Registered faces (bundled + web + system).
    pub fn faces(&self) -> Vec<FaceInfo> {
        let faces = self.faces.borrow();
        self.visible_faces()
            .into_iter()
            .map(|i| {
                let s = &faces[i];
                FaceInfo { family: s.family.clone(), weight: s.weight, italic: s.italic, id: FontId(i) }
            })
            .collect()
    }

    /// Does any registered face provide `family`?
    pub fn has_family(&self, family: &str) -> bool {
        self.family_faces(&family.trim().to_ascii_lowercase()).is_some()
    }

    /// Family name of a face.
    pub fn family_of(&self, font: FontId) -> String {
        self.faces.borrow().get(font.0).map(|s| s.family.clone()).unwrap_or_default()
    }
}

/// Decode any supported container (TTF/OTF/TTC/WOFF/WOFF2) into plain SFNT
/// bytes that fontdue accepts.
pub fn decode_font_container(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 {
        return None;
    }
    match &data[0..4] {
        b"wOFF" => woff::decode(data),
        b"wOF2" => woff2::decode(data),
        b"ttcf" => sfnt::extract_face(data, 0),
        [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" => Some(data.to_vec()),
        _ => None,
    }
}

#[cfg(test)]
mod generic_candidate_tests {
    use super::{generic_candidates_for, Platform, MAC_SYSTEM_FONT};

    #[test]
    fn android_generics_use_the_stock_fonts() {
        for n in ["sans-serif", "system-ui", "ui-sans-serif", "-apple-system"] {
            assert_eq!(generic_candidates_for(n, Platform::Android).unwrap()[0], "Roboto", "{n}");
        }
        assert_eq!(generic_candidates_for("serif", Platform::Android).unwrap()[0], "Noto Serif");
        let mono = generic_candidates_for("monospace", Platform::Android).unwrap();
        assert_eq!(mono[0], "Droid Sans Mono");
        assert!(mono.contains(&"Cutive Mono"));
        assert_eq!(generic_candidates_for("emoji", Platform::Android).unwrap()[0], "Noto Color Emoji");
        assert_eq!(generic_candidates_for("math", Platform::Android), generic_candidates_for("math", Platform::Linux));
        assert!(generic_candidates_for("bogus", Platform::Android).is_none());
    }

    #[test]
    fn desktop_generics_follow_chrome_per_platform() {
        let ui: &[&str] = &["Segoe UI", "Helvetica Neue", "Helvetica", "Arial", "Noto Sans", "Liberation Sans", "DejaVu Sans", "Cantarell", "Ubuntu", "Roboto"];
        for p in [Platform::Windows, Platform::Mac, Platform::Linux] {
            for n in ["system-ui", "ui-sans-serif", "-apple-system", "cursive", "fantasy"] {
                if p == Platform::Mac && (n.contains("ui") || n == "-apple-system") {
                    assert_eq!(generic_candidates_for(n, p).unwrap()[..2], [MAC_SYSTEM_FONT, "Helvetica Neue"]);
                    continue;
                }
                if p == Platform::Linux && n.contains("ui") {
                    assert_eq!(generic_candidates_for(n, p).unwrap()[0], ".generic system-ui");
                    continue;
                }
                assert_eq!(generic_candidates_for(n, p), Some(ui), "{n} {p:?}");
            }
        }
        let first = |n: &str, p| generic_candidates_for(n, p).unwrap()[0];
        assert_eq!(first("sans-serif", Platform::Windows), "Arial");
        assert_eq!(first("sans-serif", Platform::Mac), "Helvetica");
        // (Fontconfig's answer, then the usual fonts where it gives none.)
        for n in ["sans-serif", "serif", "monospace"] {
            assert_eq!(first(n, Platform::Linux), format!(".generic {n}"));
        }
        assert_eq!(generic_candidates_for("sans-serif", Platform::Linux).unwrap()[1], "Arial");
        assert!(generic_candidates_for("sans-serif", Platform::Linux).unwrap().contains(&"DejaVu Sans"));
        assert_eq!(first("serif", Platform::Windows), "Times New Roman");
        assert_eq!(first("serif", Platform::Mac), "Times");
        assert_eq!(first("monospace", Platform::Windows), "Consolas");
        assert_eq!(first("monospace", Platform::Mac), "Menlo");
        assert_eq!(generic_candidates_for("emoji", Platform::Linux), Some(&["Segoe UI Emoji", "Apple Color Emoji", "Noto Color Emoji", "Noto Emoji"][..]));
    }
}
