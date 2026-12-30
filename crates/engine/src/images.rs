//! Images after the first paint: responsive selection (`srcset`, `sizes`,
//! `<picture>`/`<source>` by media and type, device pixel ratio), lazy
//! loading (`loading="lazy"`, driven by scroll), script-driven changes
//! (`img.src = ...`, lazy-loader `data-src` swaps, `new Image()`),
//! background fetch + decode with `load`/`error` events, and animated
//! image playback on the engine tick.

use crate::{sources::Sources, Engine, ImageRequest, Page, Viewport};
use rabbithole_style::ImageUrl;
use rabbithole_css::{parse_media_query, MediaEnv};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::{Image, Rect};
use rabbithole_layout::{tree::FragmentKind, LayoutBox};
use rabbithole_net::{csp::{Policy, Violation}, Url};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Lazy images start loading this far (CSS px) outside the viewport.
const LAZY_MARGIN: f32 = 1250.0;

/// Time between two looks at the images that wait in boxes an animation moves.
const MOVED_LOOK_MS: f64 = 100.0;
/// Images without `loading=lazy` load (and keep their pixels) within this
/// many viewports of the visible area, and at least [`LAZY_MARGIN`].
const AUTO_MARGIN_VIEWPORTS: f32 = 3.0;
/// With deferral on, the images fetched before the first layout (which
/// cannot know where they are): only the first ones of the document.
pub(crate) const PREFETCH_DEFER_IMAGES: usize = 16;
pub(crate) const PREFETCH_DEFER_BACKGROUNDS: usize = 8;
/// Decoded pixels of an image farther than this many viewports from the
/// visible area are dropped (the encoded bytes stay); they come back when
/// it is within [`AUTO_MARGIN_VIEWPORTS`] again.
const DROP_PIXELS_VIEWPORTS: f32 = 5.0;
/// Longest side of the placeholder an image shrinks to while far away.
const DROPPED_SIDE: u32 = 16;

/// Images deferred (waiting for scrolling) and images whose pixels were
/// dropped for a placeholder, counted for the whole process (tests read them).
static DEFERRED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// (images deferred, images dropped to a placeholder) since the process started.
pub fn deferral_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (DEFERRED.load(Relaxed), DROPPED.load(Relaxed))
}

/// Deferral of far-away images is on unless the loader's flag is turned
/// off; its default follows `RH_NO_IMAGE_DEFER` (for before/after runs).
pub(crate) fn image_defer_default() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_NO_IMAGE_DEFER").is_none())
}

/// Dropping the pixels of far-away images is on unless
/// `RH_NO_IMAGE_DROP` is set.
pub(crate) fn image_drop_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_NO_IMAGE_DROP").is_none())
}

/// An `<img>` the engine may defer by position: not `loading=eager`
/// (and not `loading=lazy`, which has its own path).
fn is_auto_deferrable(doc: &Document, n: NodeId) -> bool {
    doc.is_element(n, "img") && !doc.attr(n, "loading").is_some_and(|l| l.trim().eq_ignore_ascii_case("eager"))
}
const IMAGE_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Display variants started at once (the rest wait for the next sync).
const MAX_VARIANTS_PENDING: usize = 24;

/// Display variants are on unless `RH_NO_IMAGE_VARIANTS` is set (for
/// before/after measurements).
pub(crate) fn image_variants_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_NO_IMAGE_VARIANTS").is_none())
}

// ============================================================ selection

/// One `srcset` candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct SrcCandidate {
    pub url: String,
    /// `Nw` descriptor.
    pub width: Option<f32>,
    /// `Nx` descriptor.
    pub density: Option<f32>,
}

/// Parse a `srcset` attribute (HTML "parse a srcset attribute": URLs may
/// contain commas; descriptors end at a comma outside parentheses).
pub fn parse_srcset(input: &str) -> Vec<SrcCandidate> {
    let chars: Vec<char> = input.chars().collect();
    let ws = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r');
    let mut i = 0;
    let mut out = Vec::new();
    loop {
        // Splitting loop: skip whitespace and commas, then the URL.
        while i < chars.len() && (ws(chars[i]) || chars[i] == ',') {
            i += 1;
        }
        if i >= chars.len() {
            return out;
        }
        let start = i;
        while i < chars.len() && !ws(chars[i]) {
            i += 1;
        }
        let mut url: String = chars[start..i].iter().collect();
        let mut descriptors: Vec<String> = Vec::new();
        if url.ends_with(',') {
            url = url.trim_end_matches(',').to_string();
        } else {
            // Descriptor tokenizer.
            while i < chars.len() && ws(chars[i]) {
                i += 1;
            }
            #[derive(PartialEq)]
            enum St { In, Parens, After }
            let mut state = St::In;
            let mut current = String::new();
            loop {
                let c = chars.get(i).copied();
                match state {
                    St::In => match c {
                        Some(c) if ws(c) => {
                            if !current.is_empty() {
                                descriptors.push(std::mem::take(&mut current));
                                state = St::After;
                            }
                        }
                        Some(',') => {
                            i += 1;
                            if !current.is_empty() {
                                descriptors.push(std::mem::take(&mut current));
                            }
                            break;
                        }
                        Some('(') => {
                            current.push('(');
                            state = St::Parens;
                        }
                        None => {
                            if !current.is_empty() {
                                descriptors.push(std::mem::take(&mut current));
                            }
                            break;
                        }
                        Some(c) => current.push(c),
                    },
                    St::Parens => match c {
                        Some(')') => {
                            current.push(')');
                            state = St::In;
                        }
                        None => {
                            descriptors.push(std::mem::take(&mut current));
                            break;
                        }
                        Some(c) => current.push(c),
                    },
                    St::After => match c {
                        Some(c) if ws(c) => {}
                        None => break,
                        Some(_) => {
                            state = St::In;
                            continue;
                        }
                    },
                }
                i += 1;
            }
        }
        if url.is_empty() {
            continue;
        }
        // Descriptor parser.
        let digits = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
        let (mut width, mut density, mut height): (Option<f32>, Option<f32>, Option<f32>) = (None, None, None);
        let mut error = false;
        for d in &descriptors {
            let Some(last) = d.chars().last() else { error = true; break };
            let value = &d[..d.len() - last.len_utf8()];
            match last {
                'w' if width.is_none() && density.is_none() && digits(value) => match value.parse::<f32>() {
                    Ok(v) if v > 0.0 && v.is_finite() => width = Some(v),
                    _ => error = true,
                },
                'x' if width.is_none() && density.is_none() && height.is_none() && rabbithole_dom::input_value::is_valid_float(value) => {
                    match rabbithole_dom::input_value::parse_float(value) {
                        Some(v) if v >= 0.0 => density = Some(v as f32),
                        _ => error = true,
                    }
                }
                'h' if height.is_none() && density.is_none() && digits(value) => match value.parse::<f32>() {
                    Ok(v) if v > 0.0 && v.is_finite() => height = Some(v),
                    _ => error = true,
                },
                _ => error = true,
            }
            if error {
                break;
            }
        }
        if height.is_some() && width.is_none() {
            error = true;
        }
        if !error {
            out.push(SrcCandidate { url, width, density });
        }
    }
}

/// Evaluate a media query list with device-pixel-ratio support
/// (`min-resolution`, `-webkit-min-device-pixel-ratio`, ...).
pub fn media_matches(query: &str, vp: Viewport, dpr: f32, scripting: bool) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let env = MediaEnv { width: vp.width, height: vp.height, screen: true, scripting };
    parse_media_query(q).evaluate_dpr(&env, dpr)
}

/// Evaluate a CSS length as used in `sizes` (px, em, rem, vw, vh, vmin,
/// vmax, ch, and `calc()`/`min()`/`max()`/`clamp()` expressions).
pub fn eval_length(src: &str, vp: Viewport) -> Option<f32> {
    let toks = tokenize_len(src)?;
    let mut p = LenParser { toks: &toks, pos: 0, vp };
    let v = p.expr()?;
    if p.pos != toks.len() {
        return None;
    }
    Some(v)
}

#[derive(Debug, Clone, PartialEq)]
enum LTok {
    Num(f32, String),
    Op(char),
    Open,
    Func(String),
    Close,
    Comma,
}

fn tokenize_len(s: &str) -> Option<Vec<LTok>> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() || ch == '.' || ((ch == '-' || ch == '+') && i + 1 < c.len() && (c[i + 1].is_ascii_digit() || c[i + 1] == '.') && !matches!(out.last(), Some(LTok::Num(..)) | Some(LTok::Close))) {
            let st = i;
            i += 1;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            let n: f32 = c[st..i].iter().collect::<String>().parse().ok()?;
            let us = i;
            while i < c.len() && (c[i].is_ascii_alphabetic() || c[i] == '%') {
                i += 1;
            }
            out.push(LTok::Num(n, c[us..i].iter().collect::<String>().to_ascii_lowercase()));
        } else if ch.is_ascii_alphabetic() || ch == '-' && i + 1 < c.len() && c[i + 1].is_ascii_alphabetic() {
            let st = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '-') {
                i += 1;
            }
            let name: String = c[st..i].iter().collect::<String>().to_ascii_lowercase();
            if i < c.len() && c[i] == '(' {
                i += 1;
                out.push(LTok::Func(name));
            } else {
                return None;
            }
        } else {
            match ch {
                '(' => out.push(LTok::Open),
                ')' => out.push(LTok::Close),
                ',' => out.push(LTok::Comma),
                '+' | '-' | '*' | '/' => out.push(LTok::Op(ch)),
                _ => return None,
            }
            i += 1;
        }
    }
    Some(out)
}

struct LenParser<'a> {
    toks: &'a [LTok],
    pos: usize,
    vp: Viewport,
}

impl LenParser<'_> {
    fn expr(&mut self) -> Option<f32> {
        let mut v = self.term()?;
        while let Some(LTok::Op(op @ ('+' | '-'))) = self.toks.get(self.pos) {
            let op = *op;
            self.pos += 1;
            let r = self.term()?;
            v = if op == '+' { v + r } else { v - r };
        }
        Some(v)
    }
    fn term(&mut self) -> Option<f32> {
        let mut v = self.factor()?;
        while let Some(LTok::Op(op @ ('*' | '/'))) = self.toks.get(self.pos) {
            let op = *op;
            self.pos += 1;
            let r = self.factor()?;
            v = if op == '*' { v * r } else if r != 0.0 { v / r } else { return None };
        }
        Some(v)
    }
    fn factor(&mut self) -> Option<f32> {
        let t = self.toks.get(self.pos)?.clone();
        self.pos += 1;
        match t {
            LTok::Num(n, unit) => {
                let vw = self.vp.width / 100.0;
                let vh = self.vp.height / 100.0;
                Some(match unit.as_str() {
                    "" | "px" => n,
                    "em" | "rem" => n * 16.0,
                    "ch" | "ex" => n * 8.0,
                    "vw" | "svw" | "lvw" | "dvw" | "%" => n * vw,
                    "vh" | "svh" | "lvh" | "dvh" => n * vh,
                    "vmin" => n * vw.min(vh),
                    "vmax" => n * vw.max(vh),
                    "pt" => n * 4.0 / 3.0,
                    "cm" => n * 96.0 / 2.54,
                    "mm" => n * 96.0 / 25.4,
                    "in" => n * 96.0,
                    _ => return None,
                })
            }
            LTok::Open => {
                let v = self.expr()?;
                (self.toks.get(self.pos) == Some(&LTok::Close)).then(|| self.pos += 1)?;
                Some(v)
            }
            LTok::Op('-') => Some(-self.factor()?),
            LTok::Func(name) => {
                let mut args = vec![self.expr()?];
                while self.toks.get(self.pos) == Some(&LTok::Comma) {
                    self.pos += 1;
                    args.push(self.expr()?);
                }
                (self.toks.get(self.pos) == Some(&LTok::Close)).then(|| self.pos += 1)?;
                match name.as_str() {
                    "calc" | "-webkit-calc" if args.len() == 1 => Some(args[0]),
                    "min" => args.into_iter().reduce(f32::min),
                    "max" => args.into_iter().reduce(f32::max),
                    "clamp" if args.len() == 3 => Some(args[1].clamp(args[0], args[2].max(args[0]))),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// Evaluate a `sizes` attribute to a CSS pixel width (`auto` uses
/// `layout_width` when known). Defaults to `100vw`.
pub fn eval_sizes(sizes: &str, vp: Viewport, dpr: f32, layout_width: Option<f32>) -> f32 {
    let layout_width = layout_width.filter(|w| *w > 0.0);
    match crate::sizes::source_size(sizes, vp, dpr, layout_width.is_some()) {
        Some(crate::sizes::SourceSize::Px(v)) => v,
        Some(crate::sizes::SourceSize::Auto) => layout_width.unwrap_or(vp.width),
        None => vp.width,
    }
}

/// The resource an element should show.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageChoice {
    /// URL as written in the document (resolve against the base URL).
    pub url: String,
    /// Image pixels per CSS pixel (natural size = pixels / density).
    pub density: f32,
}

/// Pick a candidate for `dpr`: the smallest density that is at least the
/// device pixel ratio, else the densest one.
pub fn choose_candidate(cands: &[SrcCandidate], sizes_px: f32, dpr: f32) -> Option<ImageChoice> {
    let sizes_px = if sizes_px > 0.0 { sizes_px } else { 1.0 };
    let mut best: Option<ImageChoice> = None;
    let mut fallback: Option<ImageChoice> = None;
    for c in cands {
        let d = match (c.width, c.density) {
            (Some(w), _) => w / sizes_px,
            (_, Some(x)) => x,
            _ => 1.0,
        };
        let choice = ImageChoice { url: c.url.clone(), density: d };
        if d + 1e-3 >= dpr {
            if best.as_ref().map(|b| d < b.density).unwrap_or(true) {
                best = Some(choice);
            }
        } else if fallback.as_ref().map(|f| d > f.density).unwrap_or(true) {
            fallback = Some(choice);
        }
    }
    best.or(fallback)
}

fn non_empty<'a>(doc: &'a Document, n: NodeId, attr: &str) -> Option<&'a str> {
    doc.attr(n, attr).map(str::trim).filter(|s| !s.is_empty())
}

/// Is the `src` a lazy-loading placeholder (empty, or an inline data URI
/// while a `data-src`/`data-srcset` holds the real image)?
fn is_placeholder(src: Option<&str>) -> bool {
    match src {
        None => true,
        Some(s) => s.starts_with("data:") || s == "#" || s.eq_ignore_ascii_case("about:blank"),
    }
}

/// Image preloads are processed only by the asynchronous image queue. In
/// particular, they are not renderable elements for the eager page loader.
pub(crate) fn is_image_preload(doc: &Document, n: NodeId) -> bool {
    if !doc.is_element(n, "link") || doc.attr(n, "disabled").is_some()
        || !non_empty(doc, n, "as").is_some_and(|s| s.eq_ignore_ascii_case("image")) {
        return false;
    }
    let rel = doc.attr(n, "rel").unwrap_or("");
    rel.split_ascii_whitespace().any(|token| token.eq_ignore_ascii_case("preload"))
        && !rel.split_ascii_whitespace().any(|token| token.eq_ignore_ascii_case("stylesheet"))
}

pub(crate) fn preload_choice(doc: &Document, n: NodeId, vp: Viewport, dpr: f32, scripting: bool) -> Option<ImageChoice> {
    // This queue makes ordinary image requests. Do not silently downgrade
    // CORS or integrity requirements, or fetch a responsive fallback URL.
    if doc.attr(n, "crossorigin").is_some() || non_empty(doc, n, "integrity").is_some()
        || non_empty(doc, n, "imagesrcset").is_some()
        || non_empty(doc, n, "type").is_some_and(|t| !rabbithole_gfx::image::supports_mime(t))
        || non_empty(doc, n, "media").is_some_and(|m| !media_matches(m, vp, dpr, scripting)) {
        return None;
    }
    Some(ImageChoice { url: non_empty(doc, n, "href")?.to_owned(), density: 1.0 })
}

/// The CORS setting of an image element's request (HTML "CORS settings
/// attribute"): `None` without `crossorigin`, else whether it sends
/// credentials.
pub(crate) fn cors_credentials(doc: &Document, n: NodeId) -> Option<bool> {
    // (A video's poster is asked for as the video's `crossorigin` says.)
    if !(doc.is_element(n, "img") || doc.is_element(n, "video")) {
        return None;
    }
    doc.attr(n, "crossorigin").map(|value| value.eq_ignore_ascii_case("use-credentials"))
}

/// Whether the address of an `<img>` is one of a set (`srcset`, `<picture>`).
fn uses_set(doc: &Document, n: NodeId) -> bool {
    doc.is_element(n, "img") && (doc.attr(n, "srcset").is_some() || doc.parent(n).is_some_and(|p| doc.is_element(p, "picture")))
}

/// Whether the image `url` of the element `n` is mixed content that is not
/// upgraded (Mixed Content §4.1): the insecure address of a set, for a
/// document whose requests are `client`'s.
pub(crate) fn is_blocked_set(doc: &Document, n: NodeId, url: &Url, client: impl FnOnce() -> rabbithole_net::Initiator) -> bool {
    url.scheme == "http" && uses_set(doc, n) && rabbithole_net::fetch::upgraded_url(url, rabbithole_net::Destination::Image, &client()).is_some()
}

/// Mask images use a separate layout namespace even when the network
/// response can also serve a regular image.
pub(crate) fn layout_key(source: &ImageUrl, mask: bool) -> std::borrow::Cow<'_, str> {
    if mask { mask_key(source.key()).into() } else { source.key().as_str().into() }
}

/// Choose what an image-bearing element (`img`, `input type=image`,
/// `video poster`) should display for the viewport and pixel ratio.
pub fn select_image(doc: &Document, n: NodeId, vp: Viewport, dpr: f32, scripting: bool, layout_width: Option<f32>) -> Option<ImageChoice> {
    let el = doc.element(n)?;
    match el.tag.as_str() {
        "video" => non_empty(doc, n, "poster").map(|u| ImageChoice { url: u.to_string(), density: 1.0 }),
        "input" => {
            if !el.attr("type").map(|t| t.eq_ignore_ascii_case("image")).unwrap_or(false) {
                return None;
            }
            non_empty(doc, n, "src").map(|u| ImageChoice { url: u.to_string(), density: 1.0 })
        }
        "img" => {
            // <picture>: the first matching <source> wins.
            if let Some(p) = doc.parent(n).filter(|&p| doc.is_element(p, "picture")) {
                for s in doc.child_elements(p) {
                    if s == n {
                        break;
                    }
                    if !doc.is_element(s, "source") {
                        continue;
                    }
                    let Some(srcset) = non_empty(doc, s, "srcset").or_else(|| non_empty(doc, s, "data-srcset")) else { continue };
                    if let Some(m) = non_empty(doc, s, "media") {
                        if !media_matches(m, vp, dpr, scripting) {
                            continue;
                        }
                    }
                    if let Some(t) = non_empty(doc, s, "type") {
                        if !rabbithole_gfx::image::supports_mime(t) {
                            continue;
                        }
                    }
                    let cands = parse_srcset(srcset);
                    if cands.is_empty() {
                        continue;
                    }
                    let sizes = non_empty(doc, s, "sizes").or_else(|| non_empty(doc, n, "sizes")).map(|z| eval_sizes(z, vp, dpr, layout_width)).unwrap_or(vp.width);
                    if let Some(c) = choose_candidate(&cands, sizes, dpr) {
                        return Some(c);
                    }
                }
            }
            let src = non_empty(doc, n, "src");
            let mut srcset = non_empty(doc, n, "srcset");
            let mut src_eff = src;
            if is_placeholder(src) {
                // Common lazy-loader conventions (used when no script swaps
                // them in, e.g. with JavaScript off or unsupported libraries).
                if srcset.is_none() {
                    srcset = non_empty(doc, n, "data-srcset").or_else(|| non_empty(doc, n, "data-lazy-srcset"));
                }
                for a in ["data-src", "data-lazy-src", "data-original", "data-lazy", "data-url"] {
                    if let Some(v) = non_empty(doc, n, a) {
                        src_eff = Some(v);
                        break;
                    }
                }
            }
            if let Some(ss) = srcset {
                let mut cands = parse_srcset(ss);
                if !cands.is_empty() {
                    // `src` is an implicit 1x candidate when no `w` is used.
                    if let Some(s) = src_eff.filter(|s| !s.starts_with("data:") || src_eff != src) {
                        if cands.iter().all(|c| c.width.is_none()) && !cands.iter().any(|c| c.density.unwrap_or(1.0) == 1.0) {
                            cands.push(SrcCandidate { url: s.to_string(), width: None, density: Some(1.0) });
                        }
                    }
                    let sizes = non_empty(doc, n, "sizes").map(|z| eval_sizes(z, vp, dpr, layout_width)).unwrap_or_else(|| layout_width.unwrap_or(vp.width));
                    if let Some(c) = choose_candidate(&cands, sizes, dpr) {
                        return Some(c);
                    }
                }
            }
            src_eff.map(|u| ImageChoice { url: u.to_string(), density: 1.0 })
        }
        "object" => object_image_url(doc, n).map(|u| ImageChoice { url: u.to_string(), density: 1.0 }),
        "embed" => embed_image_url(doc, n).map(|u| ImageChoice { url: u.to_string(), density: 1.0 }),
        _ => None,
    }
}

/// The resource of an `<object>` that could be displayed as an image: its
/// `data` URL unless `type` names something that is not an image (HTML
/// documents and plugin content render the fallback content instead).
fn object_image_url<'d>(doc: &'d Document, n: NodeId) -> Option<&'d str> {
    let data = non_empty(doc, n, "data")?;
    if let Some(t) = non_empty(doc, n, "type") {
        let t = t.to_ascii_lowercase();
        if !t.starts_with("image/") {
            return None;
        }
    }
    Some(data)
}

/// The resource of an `<embed>` shown as an image: its `src` unless
/// `type` names something that is not an image.
fn embed_image_url<'d>(doc: &'d Document, n: NodeId) -> Option<&'d str> {
    let src = non_empty(doc, n, "src")?;
    if let Some(t) = non_empty(doc, n, "type") {
        if !t.to_ascii_lowercase().starts_with("image/") {
            return None;
        }
    }
    Some(src)
}

/// Give an image the natural size implied by its `srcset` density.
/// The natural size reported for a vector image (`naturalWidth`): its
/// natural dimensions (from `width`/`height`, or one of them and the
/// ratio) corrected for the source's density, and the default object size
/// (300×150, or 300 wide with the ratio) for missing ones, uncorrected.
fn vector_natural_size(v: &rabbithole_gfx::image::Vector, density: f32) -> (u32, u32) {
    let density = if density > 0.0 { density } else { 1.0 };
    let (mut w, mut h) = (v.width.or(v.zero_size.0.then_some(0.0)), v.height.or(v.zero_size.1.then_some(0.0)));
    match (w, h, v.ratio) {
        (Some(nw), None, Some(r)) => h = Some(nw / r),
        (None, Some(nh), Some(r)) => w = Some(nh * r),
        _ => {}
    }
    let px = |x: f32| x.max(0.0).round() as u32;
    match (w, h) {
        (Some(w), Some(h)) => (px(w / density), px(h / density)),
        (Some(w), None) => (px(w / density), 150),
        (None, Some(h)) => (300, px(h / density)),
        (None, None) => match v.ratio {
            Some(r) => (300, px(300.0 / r)),
            None => (300, 150),
        },
    }
}

pub(crate) fn apply_density(img: Arc<Image>, density: f32) -> Arc<Image> {
    if (density - 1.0).abs() < 1e-3 || density <= 0.0 || img.broken {
        return img;
    }
    let w = (img.natural_width as f32 / density).round().max(1.0) as u32;
    let h = (img.natural_height as f32 / density).round().max(1.0) as u32;
    Arc::new((*img).clone().with_natural_size(w, h))
}

/// A freshly decoded image that layout already shows `dw`×`dh` device
/// pixels large (either may be 0 when unknown): reduced to its display
/// variant when that is clearly smaller.
pub(crate) fn display_hint(img: Image, dw: f32, dh: f32) -> Image {
    if !image_variants_enabled() || !(dw > 0.0 || dh > 0.0) {
        return img;
    }
    let scale = (dw / img.width as f32).max(dh / img.height as f32);
    match img.variant_plan(scale) {
        Some((tw, th)) if tw < img.width => img.make_variant(tw, th).unwrap_or(img),
        _ => img,
    }
}

impl Page {
    /// Drops the video frame `n` shows, if it shows one; its poster is then
    /// loaded again like any image.
    pub(crate) fn reset_video_picture(&mut self, n: NodeId) {
        if self.doc.tag(n) != Some("video") || !self.images.get(&n).is_some_and(|i| i.video_frame) {
            return;
        }
        self.images.remove(&n);
        self.image_state.reqs.remove(&n);
        self.image_state.script_changed(n);
        self.script.dom_dirty = true;
    }
}

/// Elements whose image is chosen by [`select_image`].
pub(crate) fn is_image_element(doc: &Document, n: NodeId) -> bool {
    match doc.tag(n) {
        Some("img") => true,
        Some("video") => doc.attr(n, "poster").is_some(),
        Some("input") => doc.attr(n, "type").map(|t| t.eq_ignore_ascii_case("image")).unwrap_or(false),
        Some("object") => object_image_url(doc, n).is_some(),
        Some("embed") => embed_image_url(doc, n).is_some(),
        _ => false,
    }
}

/// The directive for the image of the element `n`: an object is one whatever
/// it shows (CSP3 §6.1.9).
pub(crate) fn source_directive(doc: &Document, n: NodeId) -> &'static str {
    if matches!(doc.tag(n), Some("object" | "embed")) { "object-src" } else { "img-src" }
}

pub(crate) fn is_lazy(doc: &Document, n: NodeId) -> bool {
    doc.is_element(n, "img") && doc.attr(n, "loading").is_some_and(|l| l.trim().eq_ignore_ascii_case("lazy"))
}

// ============================================================ state

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// `loading=lazy` and not near the viewport yet.
    Deferred,
    Loading,
    Loaded,
    Failed,
}

#[derive(Debug, Clone)]
struct Req {
    /// Absolute URL.
    url: String,
    /// The element's CORS setting when the request was made (see
    /// [`crate::Loader::image_key`]).
    cors: Option<bool>,
    density: f32,
    status: Status,
    /// Set when the request starts. Resuming a deferred request leaves it clear.
    delays_load: bool,
    /// The element left the document while this request was in flight.
    removed: bool,
}

/// Give the box of `n` its image now. False when it has one of that size, or
/// has no box.
fn show_at_once(page: &mut Page, n: NodeId, img: &Arc<Image>, density: f32) -> bool {
    if !page.doc.is_connected(n) {
        return false;
    }
    let img = apply_density(img.clone(), density);
    let size = |i: &Image| (i.natural_width, i.natural_height);
    if page.images.get(&n).is_some_and(|old| !old.broken && size(old) == size(&img)) {
        return false;
    }
    page.images.insert(n, img);
    true
}

/// The size of the placeholder an image out of sight keeps.
fn stub_size(img: &Image) -> (u32, u32) {
    let (w, h) = img.source.as_ref().map_or((img.width, img.height), |src| (src.full_width, src.full_height));
    let k = DROPPED_SIDE as f32 / w.max(h).max(1) as f32;
    (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1))
}

/// What the object URL stores say of a `blob:` image.
enum BlobImage {
    Found(rabbithole_net::Response),
    /// Revoked, never made, or another origin's.
    Unknown,
    /// A store is out with its running script.
    Later,
}

/// Look in the store of `page` and in those of the documents above it.
fn blob_image(page: &Page, url: &Url) -> BlobImage {
    let requester = crate::frames::page_origin(page);
    let key = url.to_string();
    let mut busy = false;
    // SAFETY: ancestor pages outlive this call (see `AncestorGuard`).
    let above = crate::frames::ancestors().into_iter().map(|a| unsafe { &*a });
    for page in std::iter::once(page).chain(above) {
        match &page.script.host {
            Some(host) => {
                if let Some(response) = host.blob_url_response(&key, &requester) {
                    return BlobImage::Found(response);
                }
            }
            None => busy |= page.script.realm_serial.is_some(),
        }
    }
    if busy { BlobImage::Later } else { BlobImage::Unknown }
}

/// Images fetched at once while scripts of the load are still to come: they
/// share the network with them. The limits hold across all of a page's syncs:
/// repeated script mutations may start another before the first finishes.
const IMAGE_FETCH_LIMIT: usize = 6;
/// Afterwards. One HTTP/2 connection carries them all; an HTTP/1.1 host gets
/// no more than its six connections from the network side.
const IMAGE_FETCH_LIMIT_LOADED: usize = 32;
/// Of those, what one host may have: a slow one must not hold up the others.
const IMAGE_FETCH_LIMIT_PER_HOST: usize = 16;

/// Images decoded at once, however many arrive together: each needs its
/// pixels' memory and a processor.
static DECODING: (Mutex<usize>, std::sync::Condvar) = (Mutex::new(0), std::sync::Condvar::new());

/// A turn to decode an image, given up when dropped.
pub(crate) struct DecodeTurn(());

impl DecodeTurn {
    pub(crate) fn wait() -> DecodeTurn {
        let most = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, IMAGE_FETCH_LIMIT);
        let running = DECODING.0.lock().unwrap_or_else(|e| e.into_inner());
        *DECODING.1.wait_while(running, |running| *running >= most).unwrap_or_else(|e| e.into_inner()) += 1;
        DecodeTurn(())
    }
}

impl Drop for DecodeTurn {
    fn drop(&mut self) {
        *DECODING.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        DECODING.1.notify_one();
    }
}

/// A source change captures its initiator, referrer policy and size hints
/// immediately, even when it must wait for an earlier request to finish.
struct ImageBatch {
    loader: crate::Loader,
    hints: HashMap<String, (f32, f32)>,
}

/// Keep the decoded image alive until the page handles the notification.
/// Cancelling the page drops queued completions with the receiver.
type ImageReady = (String, Option<Arc<Image>>);

/// In tests, a path holding this makes its worker panic.
#[cfg(test)]
const PANICS: &str = "panic-in-worker";

/// Workers hold a weak reference only, so dropping the page cancels its
/// waiting requests. A worker exits as soon as there is no more work.
#[derive(Default)]
struct ImageQueue {
    /// One image request and what the batch shares.
    waiting: VecDeque<(ImageRequest, Arc<ImageBatch>)>,
    /// The URLs the workers are on. Another kind of request for one of them
    /// (with or without `crossorigin`) waits in `waiting`, so that the HTTP
    /// cache can answer it.
    busy: Vec<Url>,
    workers: usize,
    /// No script of the load is still to come (see [`IMAGE_FETCH_LIMIT`]).
    loaded: bool,
}

impl ImageQueue {
    fn next(&mut self) -> Option<(ImageRequest, Arc<ImageBatch>)> {
        // (A worker that finds only what must wait for others leaves it to
        // those.)
        let ready = self.waiting.iter().position(|(image, _)| {
            let url = &image.url;
            !self.busy.contains(url) && self.busy.iter().filter(|b| b.host == url.host).count() < IMAGE_FETCH_LIMIT_PER_HOST
        });
        let next = ready.and_then(|at| self.waiting.remove(at));
        match &next {
            Some((image, _)) => self.busy.push(image.url.clone()),
            None => self.workers -= 1,
        }
        next
    }

    /// Other workers can drain the backlog. If none could start, report
    /// completions without cache entries so normal image error handling runs.
    fn start_failed(&mut self, tx: &Sender<ImageReady>) {
        self.workers -= 1;
        if self.workers == 0 {
            for (image, batch) in self.waiting.drain(..) {
                let _ = tx.send((image.key(&batch.loader), None));
                batch.loader.notify_arrival();
            }
        }
    }
}

/// A worker's hold on the URL it is on, given up when it is done with it,
/// however that ends.
struct OnUrl<'a>(&'a std::sync::Weak<Mutex<ImageQueue>>, Url);

impl Drop for OnUrl<'_> {
    fn drop(&mut self) {
        if let Some(queue) = self.0.upgrade() {
            let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(at) = queue.busy.iter().position(|url| *url == self.1) {
                queue.busy.swap_remove(at);
            }
        }
    }
}

/// Removing an element must not keep its entire pixel buffer alive. It
/// can still be read or reinserted after cache eviction, even if its URL
/// has been revoked or now serves different bytes.
struct DetachedImage {
    source: Arc<rabbithole_gfx::image::ImageSource>,
    natural: (u32, u32),
    decoded: std::sync::Weak<Image>,
    /// The response's answer to who may read the pixels.
    access: Option<Arc<rabbithole_gfx::ImageAccess>>,
}

/// Per-page image bookkeeping (lives in [`Page`]).
pub struct ImageState {
    reqs: HashMap<NodeId, Req>,
    /// Responsive candidates chosen for a new viewport or pixel density.
    /// A failed candidate leaves the current request and image intact.
    environment_reqs: HashMap<NodeId, Req>,
    /// Elements left with a broken placeholder because image loading was
    /// off; they are requested for real when it is turned on.
    skipped: HashSet<NodeId>,
    environment: Option<(Viewport, f32, bool)>,
    /// Includes queued URLs so restyles share the request and load waits for it.
    in_flight: HashSet<String>,
    queue: Arc<Mutex<ImageQueue>>,
    tx: Sender<ImageReady>,
    rx: Receiver<ImageReady>,
    /// Elements whose source scripts changed (including detached
    /// `new Image()` elements, which are not in the tree).
    pub(crate) script_nodes: Vec<NodeId>,
    /// A script may flush a newly inserted preload before its task ends.
    pub(crate) preloads_dirty: bool,
    /// Pending image events. Links retain their request key so a replacement
    /// or detached preload cannot receive the previous resource's event.
    pub(crate) events: Vec<(NodeId, &'static str, Option<String>)>,
    /// Image requests Content Security Policy refused (img-src), to report
    /// before their error events.
    /// (with what was found, when only the way the response came tells it).
    csp_violations: Vec<(NodeId, Url, Vec<Violation>)>,
    /// Loads completed by prefetch before the document had a script host.
    initial_loads: Vec<(NodeId, String)>,
    /// While fetches are in flight, the poll deadline stays fixed until
    /// the next poll. A parent frame compares it with the current time.
    next_poll: Option<Instant>,
    look: rabbithole_net::wake::Look,
    pub(crate) next_frame: Option<Instant>,
    /// An animated picture was left out of the last `advance_animations`
    /// because it is far outside the viewport: scrolling must wake the clock.
    pub(crate) animation_parked: bool,
    /// The engine's clock origin (for `next_script_due` in engine ms).
    pub(crate) clock: Option<Instant>,
    /// Pending layout key → decoded image cache key and address. The same
    /// address can be pending with several different request policies.
    bg_pending: HashMap<String, (String, Url)>,
    /// Page scroll at the last sync (scroll-driven syncs are throttled).
    last_sync_scroll: (f32, f32),
    /// Images wait to come near (`Status::Deferred`).
    waiting: bool,
    /// So do background images. `None`: not looked at since the last sync, as
    /// only what moves boxes without one asks ([`Engine::css_images_wait`]).
    waiting_css: Option<bool>,
    /// Boxes that animations moved since the last look at the waiting images
    /// (None: nothing moved; empty: anything can have).
    moved: Option<Vec<NodeId>>,
    /// Engine ms of that look.
    moved_look: Option<f64>,
    /// Offsets of the scroll containers at the last look at the waiting
    /// images in them, since the last sync.
    looked: HashMap<NodeId, (f32, f32)>,
    /// Image elements in the document at a DOM epoch.
    image_nodes: Option<(u64, Vec<NodeId>)>,
    /// A synchronous layout read can refresh image_nodes before sync_images.
    synced_epoch: Option<u64>,
    detached: HashMap<NodeId, DetachedImage>,
    /// Favicon URL once requested.
    favicon_url: Option<String>,
    /// Decoded favicon (`<link rel=icon>` or `/favicon.ico`).
    pub favicon: Option<Arc<Image>>,
    /// Display variants being made on a background thread, by the address
    /// of the image they replace (see [`Engine::schedule_image_variants`]).
    variants_pending: HashSet<usize>,
    vtx: Sender<VariantDone>,
    vrx: Receiver<VariantDone>,
    /// Images a variant could not be made of (kept weakly so they are not
    /// tried again).
    variants_failed: Vec<std::sync::Weak<Image>>,
    /// Elements whose script read the full pixels: they keep them.
    variants_pinned: HashSet<NodeId>,
    /// The page is out of view: only what the screen shows keeps its pixels
    /// (see [`Engine::rest_images`]).
    resting: bool,
    /// A change of `resting` has more images to go than fit in one batch.
    rest_more: bool,
    /// Elements asked to load now (`decode()`): never deferred again.
    forced: HashSet<NodeId>,
    /// Every image loads wherever it is (a full-page capture needs them).
    pub(crate) defer_off: bool,
    /// Images in this document rectangle load even when far away (the
    /// region of an element capture).
    pub(crate) force_rect: Option<Rect>,
}

/// A finished display variant: `new` replaces `old` (None: it failed).
struct VariantDone {
    old: Arc<Image>,
    new: Option<Arc<Image>>,
}

impl Default for ImageState {
    fn default() -> Self {
        let (tx, rx) = channel();
        let (vtx, vrx) = channel();
        ImageState {
            variants_pending: HashSet::new(),
            vtx,
            vrx,
            variants_failed: Vec::new(),
            variants_pinned: HashSet::new(),
            resting: false,
            rest_more: false,
            forced: HashSet::new(),
            defer_off: false,
            force_rect: None,
            reqs: HashMap::new(),
            environment_reqs: HashMap::new(),
            skipped: HashSet::new(),
            environment: None,
            in_flight: HashSet::new(),
            queue: Arc::default(),
            tx,
            rx,
            script_nodes: Vec::new(),
            preloads_dirty: false,
            image_nodes: None,
            synced_epoch: None,
            detached: HashMap::new(),
            events: Vec::new(),
            csp_violations: Vec::new(),
            initial_loads: Vec::new(),
            next_poll: None,
            look: Default::default(),
            next_frame: None,
            animation_parked: false,
            clock: None,
            favicon_url: None,
            favicon: None,
            bg_pending: HashMap::new(),
            last_sync_scroll: (0.0, 0.0),
            waiting: false,
            waiting_css: Some(false),
            moved: None,
            moved_look: None,
            looked: HashMap::new(),
        }
    }
}

/// What scripts can observe about an image element.
#[derive(Debug, Clone, Default)]
pub struct ImageInfo {
    pub natural_width: u32,
    pub natural_height: u32,
    pub complete: bool,
    pub current_src: String,
}

impl ImageState {
    fn enqueue(&self, urls: Vec<ImageRequest>, batch: ImageBatch) {
        let batch = Arc::new(batch);
        self.queue.lock().unwrap().waiting.extend(urls.into_iter().map(|image| (image, batch.clone())));
        self.start_workers();
    }

    /// Say whether the scripts of the load are here.
    fn set_loaded(&self, loaded: bool) {
        let changed = std::mem::replace(&mut self.queue.lock().unwrap().loaded, loaded) != loaded;
        if changed && loaded {
            self.start_workers();
        }
    }

    fn start_workers(&self) {
        let start = {
            let mut queue = self.queue.lock().unwrap();
            let limit = if queue.loaded { IMAGE_FETCH_LIMIT_LOADED } else { IMAGE_FETCH_LIMIT };
            let start = queue.waiting.len().min(limit.saturating_sub(queue.workers));
            queue.workers += start;
            start
        };
        for _ in 0..start {
            let queue = Arc::downgrade(&self.queue);
            let tx = self.tx.clone();
            let worker = std::thread::Builder::new().spawn(move || {
                // Release the queue lock before any network or decode work.
                while let Some((image, batch)) = queue.upgrade().and_then(|q| q.lock().unwrap().next()) {
                    let on_url = OnUrl(&queue, image.url.clone());
                    // (A fetch or decode that panics fails its image; the
                    // worker keeps its place and goes on with the others.)
                    let ready = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        #[cfg(test)]
                        assert!(!image.url.path.contains(PANICS), "a decoder that panics");
                        batch.loader.fetch_image_on_worker(&image, &batch.hints)
                    }))
                    .unwrap_or_else(|_| (image.key(&batch.loader), None));
                    drop(on_url);
                    if tx.send(ready).is_err() {
                        break;
                    }
                    batch.loader.notify_arrival();
                }
            });
            if worker.is_err() {
                self.queue.lock().unwrap().start_failed(&self.tx);
            }
        }
    }

    /// `img.decode()` wants `n` loaded now, wherever it is.
    pub fn force_load(&mut self, n: NodeId) {
        self.forced.insert(n);
        if self.reqs.get(&n).is_some_and(|r| r.status == Status::Deferred) {
            self.script_changed(n);
        }
    }

    /// A script changed an image's source (`img.src = ...`).
    pub fn script_changed(&mut self, n: NodeId) {
        if !self.script_nodes.contains(&n) {
            self.script_nodes.push(n);
        }
    }
}

/// The URLs backed by the page's CSS image map, in prefetch order.
pub(crate) fn for_each_css_image(styles: &rabbithole_style::StyledTree, mut visit: impl FnMut(NodeId, &ImageUrl, bool)) {
    for group in [&styles.styles, &styles.before, &styles.after, &styles.marker, &styles.first_letter, &styles.first_line] {
        for (node, style) in group.iter().enumerate() {
            if let Some(style) = style {
                style_image_sources(style, &mut |u, mask| visit(node, u, mask));
            }
        }
    }
}

/// The image of `shape-outside`.
pub(crate) fn shape_image(style: &rabbithole_style::ComputedStyle) -> Option<&rabbithole_style::BackgroundImage> {
    match style.shape_outside.as_deref() {
        Some(rabbithole_style::ClipPath::Image(image)) => Some(image),
        _ => None,
    }
}

fn style_images(style: &rabbithole_style::ComputedStyle) -> impl Iterator<Item = &rabbithole_style::BackgroundImage> {
    let border = style.border_image.as_deref().map(|b| &b.source);
    let list = style.list_style_image.as_deref().filter(|_| style.display == rabbithole_style::Display::ListItem);
    style.background_layers.iter().map(|l| &l.image).chain(border).chain(list)
}

fn masked_images(style: &rabbithole_style::ComputedStyle) -> impl Iterator<Item = &rabbithole_style::BackgroundImage> {
    let border = style.mask_border.as_deref().map(|b| &b.image.source);
    style.mask_layers.iter().map(|l| &l.image).chain(border).chain(shape_image(style))
}

/// Avoid scanning the styled tree for a color, size or position change.
pub(crate) fn css_images_changed(change: &rabbithole_style::StyleChange) -> bool {
    if change.pseudo_changed {
        return true;
    }
    let Some(old) = &change.old else { return false };
    let Some(new) = &change.new else { return true };
    old.content != new.content || old.cursor_images() != new.cursor_images()
        || style_images(old).ne(style_images(new)) || masked_images(old).ne(masked_images(new))
}

fn style_image_sources(style: &rabbithole_style::ComputedStyle, visit: &mut dyn FnMut(&ImageUrl, bool)) {
    for image in style_images(style) {
        image.for_each_source(&mut |url| visit(url, false));
    }
    // CSS Masking and Shapes use anonymous CORS by default.
    for image in masked_images(style) {
        image.for_each_source(&mut |url| visit(url, true));
    }
    style.content.for_each_source(&mut |url| visit(url, false));
    if let Some(cursors) = style.cursor_images() {
        for cursor in cursors.iter() {
            cursor.image.for_each_source(&mut |url| visit(url, false));
        }
    }
}

pub(crate) fn style_image_urls(style: &rabbithole_style::ComputedStyle, visit: &mut dyn FnMut(&String)) {
    style_image_sources(style, &mut |url, mask| {
        if mask { visit(&mask_key(url.key())); } else { visit(url.key()); }
    });
}

pub(crate) fn mask_key(url: &str) -> String {
    format!("{}{url}", rabbithole_layout::MASK_IMAGE_KEY_PREFIX)
}

/// The origins the response of `image` came through.
pub(crate) fn origins(image: &Image) -> &[String] {
    image.access.as_ref().map_or(&[][..], |access| access.origins.as_slice())
}

/// How far past its line an inline box is looked for: its padding is not part
/// of the line.
const INLINE_BAND: f32 = 200.0;

/// The CSS images not in `have` of the boxes that touch `view`, where layout
/// has them or where the transforms on and around them (`moved`, outermost
/// first) take them. (Every layout that a script asks for ends here: a box
/// away from `view` must cost next to nothing.)
fn collect_backgrounds<'a>(b: &'a LayoutBox, moved: &mut Vec<&'a LayoutBox>, view: &Rect, have: &HashMap<String, Arc<Image>>, sources: &Sources, out: &mut Vec<(String, ImageRequest)>) {
    if out.len() >= 64 { return; }
    let transformed = b.style.has_transform();
    if transformed {
        moved.push(b);
    }
    let mut add = |source: &ImageUrl, mask| {
        let key = layout_key(source, mask);
        if out.len() < 64 && !have.contains_key(key.as_ref()) && !out.iter().any(|(k, _)| k == key.as_ref()) {
            if let Some(request) = ImageRequest::css(source, mask).filter(|r| sources.ask("img-src", &r.url)) {
                out.push((key.into_owned(), request));
            }
        }
    };
    if !b.rect.intersect(view).is_empty()
        || !moved.is_empty() && !moved.iter().rev().fold(b.rect, |r, m| m.transformed_bounds(r)).intersect(view).is_empty()
    {
        style_image_sources(&b.style, &mut add);
    } else if b.rect.is_empty() && b.rect.y >= view.y && b.rect.y <= view.bottom() {
        // A replaced element can be empty until its content image arrives.
        b.style.content.for_each_source(&mut |url| add(url, false));
    }
    // An inline box is in the lines only, and has no width while the image
    // that is all its content is missing.
    let touches = |r: &Rect| r.y <= view.bottom() && r.bottom() >= view.y && r.x <= view.right() && r.right() >= view.x;
    let near = |r: &Rect| touches(r) || !moved.is_empty() && touches(&moved.iter().rev().fold(*r, |r, m| m.transformed_bounds(r)));
    for line in &b.lines {
        // (A transform can bring any line near.)
        if moved.is_empty() && (line.rect.y > view.bottom() + INLINE_BAND || line.rect.bottom() < view.y - INLINE_BAND) {
            continue;
        }
        for f in &line.fragments {
            if let FragmentKind::InlineBox { style, .. } = &f.kind {
                if near(&f.rect) {
                    style_image_sources(style, &mut add);
                }
            }
        }
    }
    for c in &b.children {
        collect_backgrounds(c, moved, view, have, sources, out);
    }
    if transformed {
        moved.pop();
    }
}

/// Does `test` hold for a CSS image of `b` or of what is in it?
fn any_style_image(b: &LayoutBox, test: &mut dyn FnMut(&ImageUrl, bool) -> bool) -> bool {
    let mut found = false;
    style_image_sources(&b.style, &mut |source, mask| found = found || test(source, mask));
    for f in b.lines.iter().flat_map(|line| &line.fragments) {
        if let FragmentKind::InlineBox { style, .. } = &f.kind {
            style_image_sources(style, &mut |source, mask| found = found || test(source, mask));
        }
    }
    found || b.children.iter().any(|c| any_style_image(c, test))
}

/// The boxes of the wanted elements, and whether they can be seen away from
/// there: they are, or are in, a scroller or a moved box.
fn collect_rects(b: &LayoutBox, moved: bool, want: &HashSet<NodeId>, out: &mut HashMap<NodeId, (Rect, bool)>) {
    let moved = moved || b.scroll_container || b.fixed || b.style.position == rabbithole_style::Position::Sticky || b.style.has_transform();
    if let Some(n) = b.node {
        if want.contains(&n) && !out.contains_key(&n) {
            out.insert(n, (b.rect, moved));
        }
    }
    for c in &b.children {
        collect_rects(c, moved, want, out);
    }
}

impl Page {
    pub(crate) fn has_css_images(&self) -> bool {
        !self.background_images.is_empty() || !self.image_state.bg_pending.is_empty()
    }

    /// Drop page references to replaced CSS images so the loader's normal
    /// cache budget can reclaim them. Check all styles, even offscreen and
    /// generated boxes. A detached node can still have an old style slot.
    pub(crate) fn release_unused_css_images(&mut self) {
        let mut unused: HashSet<&str> = self.background_images.keys().chain(self.image_state.bg_pending.keys()).map(String::as_str).collect();
        for_each_css_image(&self.styles, |node, source, mask| {
            let key = layout_key(source, mask);
            if unused.contains(key.as_ref()) && self.doc.is_connected(node) {
                unused.remove(key.as_ref());
            }
        });
        if unused.is_empty() {
            return;
        }
        self.anim.for_each_image_url(&mut |url| {
            // Keyframes computed over an existing style can still carry
            // relative URLs. The loader keys images by absolute URL.
            if !unused.remove(url.as_str()) && !unused.is_empty() {
                let mask = url.strip_prefix(rabbithole_layout::MASK_IMAGE_KEY_PREFIX);
                let url = mask.unwrap_or(url);
                if url.starts_with('\u{1}') || url.starts_with("data:") { return; }
                if let Some(absolute) = self.base_url.join(url) {
                    let absolute = absolute.to_string();
                    let key = if mask.is_some() { mask_key(&absolute) } else { absolute };
                    unused.remove(key.as_str());
                }
            }
        });
        // Leave the actual request in flight. Another element may need
        // it, or this URL may become active again before the reply.
        for url in unused.into_iter().map(str::to_owned).collect::<Vec<_>>() {
            self.background_images.remove(&url);
            self.image_state.bg_pending.remove(&url);
        }
    }

    /// Eager image requests and their queued events finish before `load`.
    pub(crate) fn has_load_delaying_image(&self) -> bool {
        let state = &self.image_state;
        // (An img delays its node document's load event whether or not it
        // is connected: `new Image()` loads delay it too.)
        let delaying = |node, request: &Req| request.delays_load && self.doc.is_element(node, "img");
        (!state.in_flight.is_empty() && state.reqs.iter().any(|(&node, request)| request.status == Status::Loading && delaying(node, request)))
            || state.events.iter().any(|(node, _, _)| state.reqs.get(node).is_some_and(|request| delaying(*node, request)))
    }

    /// Count the encoded bytes which are no longer in any displayed image.
    pub(crate) fn detached_image_bytes(&self) -> usize {
        if self.image_state.detached.is_empty() {
            return 0;
        }
        let mut sources: HashSet<_> = self.images.values().chain(self.background_images.values())
            .filter_map(|i| i.source.as_ref().map(Arc::as_ptr)).collect();
        self.image_state.detached.values().filter(|i| sources.insert(Arc::as_ptr(&i.source))).map(|i| i.source.bytes.len()).sum()
    }

    fn discard_detached_pixels(&mut self, n: NodeId) {
        let Some(img) = self.images.get(&n) else { return };
        let Some(source) = img.source.as_ref() else { return };
        if self.image_state.variants_pinned.contains(&n) {
            return;
        }
        self.image_state.detached.insert(n, DetachedImage {
            source: source.clone(),
            natural: (img.natural_width, img.natural_height),
            decoded: Arc::downgrade(img),
            access: img.access.clone(),
        });
        self.images.remove(&n);
    }

    /// Recover a detached element's pixels without a new request or event.
    fn restore_image(&mut self, n: NodeId, loader: &crate::Loader) {
        let Some(saved) = self.image_state.detached.get(&n) else { return };
        let decoded = saved.decoded.upgrade().or_else(|| {
            // A density view can disappear while the cache still owns the
            // full decode. A URL may have been reloaded since removal, so
            // check source identity just as for other elements and CSS.
            let cached = self.image_state.reqs.get(&n)
                .and_then(|req| loader.cached_image_for(&req.url, req.cors).flatten())
                .filter(|img| !img.is_variant());
            let mut full = None;
            for img in self.images.values().chain(self.background_images.values()).chain(cached.iter()) {
                if !img.source.as_ref().is_some_and(|src| Arc::ptr_eq(src, &saved.source)) {
                    continue;
                }
                if (img.natural_width, img.natural_height) == saved.natural {
                    return Some(img.clone());
                }
                if (img.width, img.height) == (saved.source.full_width, saved.source.full_height) {
                    full = Some(img);
                }
            }
            full.map(|img| Arc::new((**img).clone().with_natural_size(saved.natural.0, saved.natural.1)))
        }).or_else(|| saved.source.decode(saved.natural.0, saved.natural.1).map(|image| match &saved.access {
            Some(access) => image.with_access(access.clone()),
            None => image,
        }).map(Arc::new));
        if let Some(img) = decoded {
            self.images.insert(n, img);
            self.image_state.detached.remove(&n);
        }
    }

    /// Script-visible state of an `<img>` (naturalWidth, complete, ...).
    pub fn image_info(&self, n: NodeId) -> ImageInfo {
        let img = self.images.get(&n).filter(|i| !i.broken);
        let req = self.image_state.reqs.get(&n);
        let has_src = self.doc.attr(n, "src").map(|s| !s.trim().is_empty()).unwrap_or(false) || self.doc.attr(n, "srcset").is_some();
        let complete = !self.image_state.environment_reqs.get(&n).is_some_and(|r| r.status == Status::Loading) && match req.map(|r| r.status) {
            Some(Status::Loaded) | Some(Status::Failed) => true,
            Some(Status::Loading) | Some(Status::Deferred) => false,
            None => img.is_some() || !has_src,
        };
        let (natural_width, natural_height) = match img {
            Some(i) => match &i.vector {
                Some(v) => vector_natural_size(v, req.map(|r| r.density).unwrap_or(1.0)),
                None => (i.natural_width, i.natural_height),
            },
            None => self.image_state.detached.get(&n).map_or((0, 0), |i| i.natural),
        };
        ImageInfo {
            natural_width,
            natural_height,
            complete,
            current_src: req.map(|r| r.url.clone()).unwrap_or_default(),
        }
    }

    /// When the image pipeline next needs a tick (engine ms).
    pub(crate) fn image_due(&self) -> Option<f64> {
        let state = &self.image_state;
        // (Held events wait for the scripts, whose progress wakes the page.)
        if state.events.iter().any(|(node, _, _)| !self.holds_image_event(*node)) {
            return Some(0.0);
        }
        let moved = state.moved.as_ref().map(|_| state.moved_look.map_or(0.0, |at| at + MOVED_LOOK_MS));
        let at = state.next_poll.filter(|_| state.look.stale()).into_iter().chain(state.next_frame).min();
        let at = at.zip(state.clock).map(|(at, origin)| at.saturating_duration_since(origin).as_secs_f64() * 1000.0);
        at.into_iter().chain(moved).reduce(f64::min)
    }

    /// An animation moved the box of `node`, or (None) changed the layout:
    /// images that wait can be near now.
    pub(crate) fn note_moved_images(&mut self, node: Option<NodeId>) {
        let state = &mut self.image_state;
        if !state.waiting && state.waiting_css == Some(false) {
            return;
        }
        let Some(node) = node else {
            state.moved = Some(Vec::new());
            return;
        };
        match &mut state.moved {
            None => state.moved = Some(vec![node]),
            // (Empty: already anywhere.)
            Some(nodes) => if !nodes.is_empty() && !nodes.contains(&node) { nodes.push(node) },
        }
    }

    /// Whether the `load` / `error` event of `node` has to wait. Images are
    /// requested as soon as the document's text is there, but a parser
    /// creates an element only after the blocking scripts before it have
    /// run: until then the page has no handler for the event, or not even
    /// the function its `onload` attribute calls.
    fn holds_image_event(&self, node: NodeId) -> bool {
        self.script.before_scripts || self.parser_not_at(node)
    }

    /// Whether a parser that ran the scripts would not have come to `node` yet:
    /// it is of the document's source, after a script still to run that blocks.
    pub(crate) fn parser_not_at(&self, node: NodeId) -> bool {
        self.script.parser_waits_at.is_some_and(|(script, nodes)| node > script && node < nodes)
    }

    /// The page's favicon, once loaded.
    pub fn favicon(&self) -> Option<Arc<Image>> {
        self.image_state.favicon.clone()
    }

    /// Images still being fetched in the background.
    pub fn images_in_flight(&self) -> usize {
        self.image_state.in_flight.len()
    }
}

/// The part of the page whose animated pictures run.
fn animation_view(page: &Page) -> Rect {
    let v = Rect::new(page.page_scroll.0, page.page_scroll.1, page.viewport.width, page.viewport.height);
    Rect::new(v.x - 200.0, v.y - 200.0, v.w + 400.0, v.h + 400.0)
}

/// Every place of an animated picture in a display list, and whether it may
/// be on screen (`view`, see [`animation_view`]).
fn for_animated_pictures(items: &[rabbithole_layout::DisplayItem], view: Rect, visit: &mut dyn FnMut(&Arc<Image>, bool)) {
    use rabbithole_layout::DisplayItem as D;
    /// `fixed`: inside fixed layers; `moving`: inside transforms (also
    /// sticky boxes) and groups, whose items are not at their document place.
    fn walk(items: &[D], view: Rect, visit: &mut dyn FnMut(&Arc<Image>, bool), fixed: &mut i32, moving: &mut i32) {
        for it in items {
            let (img, rect) = match it {
                D::PushFixed => {
                    *fixed += 1;
                    continue;
                }
                D::PopFixed => {
                    *fixed -= 1;
                    continue;
                }
                // A sticky box is a transform in the list: its picture is on
                // screen while the page scrolls, whatever its document position.
                D::PushTransform(_) => {
                    *moving += 1;
                    continue;
                }
                D::PopTransform => {
                    *moving -= 1;
                    continue;
                }
                // Groups (filters, blending, 3D planes) hold pictures too.
                D::Filtered { items, .. } | D::Isolated { items, .. } | D::Blended { items, .. } => {
                    walk(items, view, visit, fixed, moving);
                    continue;
                }
                D::Transform3d(g) => {
                    *moving += 1;
                    walk(&g.items, view, visit, fixed, moving);
                    *moving -= 1;
                    continue;
                }
                D::Image { image, rect, .. } => (image, *rect),
                D::ImageTiled { image, area, .. } => (image, *area),
                _ => continue,
            };
            if img.anim.is_some() {
                // Transforms (also sticky boxes) and fixed layers move items; only
                // skip clearly off-screen ones outside them.
                visit(img, *fixed != 0 || *moving != 0 || !rect.intersect(&view).is_empty());
            }
        }
    }
    walk(items, view, visit, &mut 0, &mut 0);
}

impl Engine {
    /// A script can append an image and immediately ask for offsetWidth.
    /// Restore the pixels before layout, without running source selection.
    pub(crate) fn restore_reattached_images(&self, page: &mut Page) {
        if !page.image_state.detached.is_empty() {
            self.refresh_image_nodes(page);
        }
    }

    fn refresh_image_nodes(&self, page: &mut Page) {
        let epoch = page.doc.epoch();
        if matches!(&page.image_state.image_nodes, Some((e, _)) if *e == epoch) {
            return;
        }
        let mut hints = self.loader.max_images;
        let nodes: Vec<_> = page.doc.shadow_including_descendants(Document::ROOT).into_iter().filter(|&n| {
            if is_image_element(&page.doc, n) { return true; }
            if hints == 0 || !is_image_preload(&page.doc, n) { return false; }
            hints -= 1;
            true
        }).collect();
        let old = page.image_state.image_nodes.take();
        if old.as_ref().is_some_and(|(_, prev)| *prev == nodes) {
            page.image_state.image_nodes = Some((epoch, nodes));
            return;
        }
        if !page.image_state.detached.is_empty() {
            for &n in &nodes {
                page.restore_image(n, &self.loader);
            }
        }
        page.image_state.image_nodes = Some((epoch, nodes));
        if let Some((_, old)) = old.filter(|_| self.can_drop_image_pixels(page)) {
            // Only images formerly in the tree. Leave detached preloads
            // (new Image()), script-pinned pixels and animations alone.
            for n in old {
                if !page.doc.is_element(n, "img") || page.doc.is_connected(n) {
                    continue;
                }
                if let Some(req) = page.image_state.reqs.get_mut(&n).filter(|r| r.status == Status::Loading) {
                    req.removed = true;
                }
                page.discard_detached_pixels(n);
            }
        }
    }

    fn can_drop_image_pixels(&self, page: &Page) -> bool {
        image_variants_enabled() && image_drop_enabled() && !page.image_state.defer_off && page.image_state.force_rect.is_none()
    }

    /// The image a source just set on `n` gets at once, from the images at
    /// hand: the element is `complete` before the next look at it, and its box
    /// has the size of the image.
    pub(crate) fn available_image(&self, page: &mut Page, n: NodeId) -> Option<ImageInfo> {
        if !page.image_state.script_nodes.contains(&n) {
            return None;
        }
        let (img, url, density) = self.image_at_hand(page, n)?;
        if show_at_once(page, n, &img, density) {
            // The others too, so that a script that measures them one after
            // the other needs one layout. (Requests and `load` events follow
            // in `sync_images`.)
            for other in page.image_state.script_nodes.clone() {
                if !page.images.contains_key(&other) && page.doc.is_connected(other) {
                    if let Some((img, _, density)) = self.image_at_hand(page, other) {
                        show_at_once(page, other, &img, density);
                    }
                }
            }
            page.script.dom_dirty = true;
        }
        let (natural_width, natural_height) = match &img.vector {
            Some(v) => vector_natural_size(v, density),
            None => {
                let img = apply_density(img, density);
                (img.natural_width, img.natural_height)
            }
        };
        Some(ImageInfo { natural_width, natural_height, complete: true, current_src: url.to_string() })
    }

    /// The image of the source of `n`, if it is decoded, with its URL and
    /// density.
    fn image_at_hand(&self, page: &Page, n: NodeId) -> Option<(Arc<Image>, Url, f32)> {
        if !page.doc.is_element(n, "img") || is_lazy(&page.doc, n) {
            return None;
        }
        let choice = select_image(&page.doc, n, page.viewport, self.device_pixel_ratio, self.scripting, None)?;
        let url = crate::encoding_join(&page.doc, &page.base_url, &choice.url).filter(|u| matches!(u.scheme.as_str(), "http" | "https" | "data"))?;
        // (A policy of the page may refuse what another one let in.)
        if !crate::page_csp(page).is_empty() {
            return None;
        }
        let key = self.loader.bound_to_frames_of(page).image_key(&url.to_string(), cors_credentials(&page.doc, n));
        Some((self.loader.cached_image(&key).flatten()?, url, choice.density))
    }

    /// Fetch what loading skipped because `loader.load_images` /
    /// `load_fonts` were off, once they are turned on: `<img>` elements,
    /// background images near the viewport and web fonts. Results arrive
    /// through [`Engine::tick`]; wait for `images_in_flight` and
    /// `resources_in_flight` to drain.
    pub fn fetch_skipped_resources(&self, page: &mut Page) {
        if self.sync_images(page) {
            self.relayout_only(page);
        }
        if self.loader.load_fonts && page.incr.font_faces_seen().is_none() {
            // Faces nobody loaded yet: not the "first flush" of a page
            // that already holds its fonts.
            page.incr.set_font_faces_seen(0);
            self.load_added_fonts(page, false);
            self.restyle(page);
        }
    }

    /// Set the device pixel ratio used for `srcset` / resolution queries
    /// (HiDPI scale × zoom). Takes effect on the next restyle.
    pub fn set_device_pixel_ratio(&mut self, dpr: f32) {
        let dpr = if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 };
        self.device_pixel_ratio = dpr;
        self.loader.device_pixel_ratio = dpr;
    }

    /// Whether the reader prefers dark pages (`prefers-color-scheme`,
    /// `color-scheme`). [`Engine::update_color_scheme`] takes it to a page
    /// that is already there.
    pub fn set_prefers_dark(&mut self, dark: bool) {
        self.prefers_dark = dark;
        self.loader.prefers_dark = dark;
    }

    /// Style `page` for the preference in force. Frames follow the scheme of
    /// their elements. Returns whether it changed.
    pub fn update_color_scheme(&self, page: &mut Page) -> bool {
        if page.prefers_dark == self.prefers_dark {
            return false;
        }
        page.set_prefers_dark(self.prefers_dark);
        self.restyle(page);
        true
    }

    /// The whole display in CSS pixels (`screen.width`, `device-width`), or
    /// `None` when unknown (the page viewport stands for it). Takes effect
    /// on the next restyle.
    pub fn set_screen_size(&mut self, size: Option<(f32, f32)>) {
        self.screen_size = size.filter(|&(w, h)| w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0);
        crate::set_media_screen_size(self.screen_size);
    }

    /// Reconcile image elements with what is loaded: (re)select sources,
    /// start background fetches, install cached results and defer lazy
    /// images that are far from the viewport. Returns true when
    /// `page.images` changed (a relayout is needed).
    pub(crate) fn sync_images(&self, page: &mut Page) -> bool {
        // A `file:` image cached for a local document is not for others.
        let local = page.local_files;
        let may_use = |url: &Url| local || url.scheme != "file";
        page.image_state.preloads_dirty = false;
        page.image_state.clock.get_or_insert(self.start);
        page.image_state.last_sync_scroll = page.page_scroll;
        page.image_state.looked.clear();
        let vp = page.viewport;
        rabbithole_css::media::set_color_scheme(page.color_scheme());
        let dpr = self.device_pixel_ratio;
        let scripting = self.scripting;
        let environment = (vp, dpr, page.prefers_dark);
        let environment_changed = page.image_state.environment.replace(environment).is_some_and(|previous| previous != environment);
        let epoch = page.doc.epoch();
        let dom_changed = page.image_state.synced_epoch.replace(epoch) != Some(epoch);
        if dom_changed {
            self.refresh_image_nodes(page);
        }
        let mut nodes: Vec<NodeId> = match &page.image_state.image_nodes {
            Some((_, v)) => v.iter().copied().filter(|&n| {
                // Image submit buttons fetch their source even in a closed dialog.
                // A preload in <head> has no layout box, and an <img> that is
                // not displayed loads all the same unless it is lazy.
                page.doc.is_element(n, "link") || page.styles.get(n).is_some() || page.doc.is_image_submit_button(n)
                    || page.doc.is_element(n, "img") && !(scripting && is_lazy(&page.doc, n))
            }).collect(),
            None => Vec::new(),
        };
        let attached: HashSet<NodeId> = nodes.iter().copied().collect();
        if dom_changed {
            page.image_state.environment_reqs.retain(|node, _| attached.contains(node));
            page.image_state.reqs.retain(|node, _| attached.contains(node) || !page.doc.is_element(*node, "link"));
        }
        let script_nodes = std::mem::take(&mut page.image_state.script_nodes);
        // A script that sets a new source cancels the undelivered event of
        // the previous one.
        if !page.image_state.events.is_empty() && !script_nodes.is_empty() {
            page.image_state.events.retain(|(node, _, url)| url.is_some() || !script_nodes.contains(node));
        }
        for &n in &script_nodes {
            if !attached.contains(&n) && page.doc.element(n).is_some() && !page.doc.is_connected(n) {
                nodes.push(n);
            }
        }
        // Layout rects for lazy candidates and `sizes="auto"`.
        let want: HashSet<NodeId> = nodes
            .iter()
            .copied()
            .filter(|&n| scripting && is_lazy(&page.doc, n) || page.doc.attr(n, "sizes").map(|s| s.contains("auto")).unwrap_or(false))
            .collect();
        let mut rects = HashMap::new();
        if !want.is_empty() {
            collect_rects(&page.layout.root, false, &want, &mut rects);
        }
        let view = Rect::new(page.page_scroll.0 - LAZY_MARGIN, page.page_scroll.1 - LAZY_MARGIN, vp.width + 2.0 * LAZY_MARGIN, vp.height + 2.0 * LAZY_MARGIN);
        // Images far from the visible area wait for scrolling (see
        // `docs/image-memory.md`).
        let auto_defer = self.loader.defer_offscreen_images && !page.image_state.defer_off && !page.layout.root.children.is_empty();
        let auto_margin = (vp.height * AUTO_MARGIN_VIEWPORTS).max(LAZY_MARGIN);
        let auto_view = Rect::new(page.page_scroll.0, page.page_scroll.1, vp.width, vp.height);
        let forced = std::mem::take(&mut page.image_state.forced);
        let mut changed = false;
        // (URL, CORS setting) of the requests to start.
        let mut to_fetch = Vec::new();
        let cors_loader = self.loader.bound_to_frames_of(page);
        // Elements waiting for each request made now (their boxes give the
        // display size hints).
        let mut fetch_nodes: Vec<(NodeId, String)> = Vec::new();
        // The page's CSP list, built when the first new request needs it.
        let mut csp: Option<Vec<Policy>> = None;
        let mut blobs = HashMap::new();
        for n in nodes {
            let layout_w = rects.get(&n).map(|(r, _)| r.w);
            // (Dangling markup: not fetched.)
            let preload = page.doc.is_element(n, "link");
            let choice = if preload {
                if !self.loader.load_images { continue; }
                preload_choice(&page.doc, n, vp, dpr, scripting)
            } else {
                select_image(&page.doc, n, vp, dpr, scripting, layout_w)
            }.filter(|c| !is_dangling_fetch(&c.url))
                .and_then(|c| crate::encoding_join(&page.doc, &page.base_url, &c.url).filter(|u| u.scheme != "javascript").map(|u| (u, c.density)));
            let Some((url, density)) = choice else {
                // `<img src="">` is a broken request: one `error`.
                let empty = scripting && page.doc.is_element(n, "img") && page.doc.attr(n, "srcset").is_none()
                    && page.doc.attr(n, "src").is_some_and(|src| src.trim().is_empty());
                let told = !script_nodes.contains(&n) && page.image_state.reqs.get(&n).is_some_and(|r| r.url.is_empty());
                if empty && !told {
                    page.image_state.events.push((n, "error", None));
                }
                page.image_state.detached.remove(&n);
                page.image_state.environment_reqs.remove(&n);
                if page.image_state.reqs.remove(&n).is_some() || page.images.contains_key(&n) {
                    if page.images.remove(&n).is_some() {
                        changed = true;
                    }
                }
                if empty {
                    page.image_state.reqs.insert(n, Req { url: String::new(), cors: None, density: 1.0, status: Status::Failed, delays_load: false, removed: false });
                }
                continue;
            };
            let key = url.to_string();
            let cors = cors_credentials(&page.doc, n);
            let existing = page.image_state.reqs.get(&n);
            if let Some(r) = existing {
                // (A relevant mutation by script, even to the same URL,
                // updates the image data again and fires load again.)
                if r.url == key && r.cors == cors && r.status != Status::Deferred && !(script_nodes.contains(&n) && matches!(r.status, Status::Loaded | Status::Failed)) {
                    page.image_state.environment_reqs.remove(&n);
                    continue;
                }
            } else if let Some(image) = page.images.get(&n).filter(|_| !script_nodes.contains(&n) && !page.image_state.skipped.contains(&n)) {
                // Preloading supplies pixels, but does not dispatch the
                // element's load event.
                if scripting && !page.frame_scripts_disabled && !image.broken && matches!(page.doc.tag(n), Some("img" | "input")) {
                    page.image_state.initial_loads.push((n, key.clone()));
                }
                let delays_load = !scripting || !is_lazy(&page.doc, n);
                page.image_state.reqs.insert(n, Req { url: key, cors, density, status: Status::Loaded, delays_load, removed: false });
                continue;
            }
            if !dom_changed && !script_nodes.contains(&n)
                && page.image_state.environment_reqs.get(&n).is_some_and(|r| r.url == key && r.cors == cors && r.density == density) {
                continue;
            }
            page.image_state.environment_reqs.remove(&n);
            let environment_update = environment_changed && !dom_changed && !script_nodes.contains(&n)
                && existing.is_some_and(|r| matches!(r.status, Status::Loaded | Status::Failed))
                && uses_set(&page.doc, n);
            if !self.loader.load_images {
                page.image_state.detached.remove(&n);
                page.image_state.skipped.insert(n);
                if !page.images.get(&n).map(|i| i.broken).unwrap_or(false) {
                    page.images.insert(n, Arc::new(Image::broken()));
                    changed = true;
                }
                continue;
            }
            page.image_state.skipped.remove(&n);
            let lazy = scripting && is_lazy(&page.doc, n);
            if lazy && !script_nodes.contains(&n) && page.doc.is_connected(n) {
                let near = !page.frame_hidden && rects.get(&n).is_some_and(|&(r, moved)| {
                    !r.intersect(&view).is_empty() || r.is_empty() && r.y >= view.y && r.y <= view.bottom()
                        || moved && page.layout.near_scrollports(&page.doc, n, auto_view, LAZY_MARGIN, page.page_scroll)
                });
                if !near {
                    DEFERRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    page.image_state.reqs.insert(n, Req { url: key, cors, density, status: Status::Deferred, delays_load: false, removed: false });
                    continue;
                }
            }
            else if auto_defer && !lazy && !preload && is_auto_deferrable(&page.doc, n) && page.doc.is_connected(n) && !forced.contains(&n)
                && existing.is_none_or(|r| r.status == Status::Deferred) {
                // No box: its place is not known, load it as before.
                let near = page.layout.box_of(&page.doc, n).is_none()
                    || page.layout.near_scrollports(&page.doc, n, auto_view, auto_margin, page.page_scroll)
                    || page.image_state.force_rect.is_some_and(|f| page.rect_of(n).is_some_and(|r| !r.intersect(&f).is_empty()));
                if !near {
                    DEFERRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    page.image_state.reqs.insert(n, Req { url: key, cors, density, status: Status::Deferred, delays_load: false, removed: false });
                    continue;
                }
            }
            page.resource_timings.lock().unwrap().asked_by_element(&url);
            let delays_load = !preload && !lazy && !environment_update && existing.is_none_or(|request| request.url != key || request.cors != cors || request.delays_load);
            let mut request = Req { url: key, cors, density, status: Status::Loading, delays_load, removed: false };
            if is_blocked_set(&page.doc, n, &url, || page.client()) {
                changed |= install(page, n, Some(None), request, false);
                continue;
            }
            // Content Security Policy (img-src): a refused request fails.
            let policies = csp.get_or_insert_with(|| crate::page_csp(page));
            if !policies.is_empty() {
                let violations = rabbithole_net::csp::check_request(policies, source_directive(&page.doc, n), &url, &page.client());
                if !violations.is_empty() {
                    page.image_state.csp_violations.push((n, url.clone(), Vec::new()));
                }
                if violations.iter().any(|v| !v.report_only) {
                    changed |= install(page, n, Some(None), request, false);
                    continue;
                }
            }
            if !may_use(&url) {
                changed |= install(page, n, Some(None), request, false);
                continue;
            }
            // Asked of the store each time, cached or not: it answers only
            // the creator's origin, and not after a revocation.
            if url.scheme == "blob" {
                match blob_image(page, &url) {
                    BlobImage::Found(response) => {
                        blobs.insert(request.url.clone(), response);
                    }
                    BlobImage::Unknown => {
                        changed |= install(page, n, Some(None), request, false);
                        continue;
                    }
                    BlobImage::Later => {
                        page.image_state.script_changed(n);
                        page.image_state.preloads_dirty = true;
                        continue;
                    }
                }
            }
            let image_key = cors_loader.image_key(&request.url, cors);
            let cached = cors_loader.cached_image(&image_key).map(|image| image.filter(|image| accepts(page, n, &url, image, policies)));
            match cached {
                Some(None) if environment_update => {
                    request.status = Status::Failed;
                    page.image_state.environment_reqs.insert(n, request);
                }
                Some(result) => {
                    let document = self.loader.is_document_resource(&image_key);
                    changed |= install(page, n, Some(result), request, document);
                }
                None => {
                    if page.image_state.in_flight.insert(image_key.clone()) {
                        to_fetch.push(ImageRequest::new(url, cors));
                    }
                    if !preload && !environment_update {
                        fetch_nodes.push((n, image_key));
                    }
                    let requests = if environment_update { &mut page.image_state.environment_reqs } else { &mut page.image_state.reqs };
                    requests.insert(n, request);
                }
            }
        }
        // CSS background images the page loader did not fetch (beyond its
        // cap, or added later by scripts / dynamic classes): load the ones
        // on boxes near the viewport.
        if self.loader.load_images {
            let collect = |sources: &Sources| {
                let mut bg = Vec::new();
                let everywhere = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
                collect_backgrounds(&page.layout.root, &mut Vec::new(), if page.image_state.defer_off { &everywhere } else { &view }, &page.background_images, sources, &mut bg);
                if let Some(region) = page.image_state.force_rect {
                    collect_backgrounds(&page.layout.root, &mut Vec::new(), &region, &page.background_images, sources, &mut bg);
                }
                bg
            };
            let mut bg = collect(&Sources::new(&[]));
            // (The policies are looked at only when there is something to ask for.)
            let policies: &[Policy] = if bg.is_empty() { &[] } else { csp.get_or_insert_with(|| crate::page_csp(page)).as_slice() };
            let sources = Sources::new(policies);
            if !policies.is_empty() {
                bg = collect(&sources);
            }
            page.image_state.waiting_css = None;
            for (key, request) in bg {
                if page.image_state.bg_pending.contains_key(&key) || !may_use(&request.url) {
                    continue;
                }
                let u = &request.url;
                if u.scheme == "blob" {
                    match blob_image(page, u) {
                        BlobImage::Found(response) => {
                            blobs.insert(u.to_string(), response);
                        }
                        BlobImage::Unknown => continue,
                        BlobImage::Later => {
                            page.image_state.preloads_dirty = true;
                            continue;
                        }
                    }
                }
                let image_key = request.key(&cors_loader);
                match self.loader.cached_image(&image_key) {
                    Some(Some(img)) if sources.accept("img-src", &request.url, origins(&img)) => {
                        page.background_images.insert(key, img);
                        changed = true;
                    }
                    Some(_) => {}
                    None => {
                        page.image_state.bg_pending.insert(key, (image_key.clone(), request.url.clone()));
                        // A pending <img> can share this request with CSS.
                        if page.image_state.in_flight.insert(image_key) {
                            to_fetch.push(request);
                        }
                    }
                }
            }
            page.report_found(sources.take());
        }
        let mut icon = None;
        if page.image_state.favicon_url.is_none() && self.loader.load_images {
            let candidate = favicon_url(&page.doc, &page.base_url, &page.url).filter(|u| may_use(u));
            let policies: &[Policy] = if candidate.is_none() { &[] } else { csp.get_or_insert_with(|| crate::page_csp(page)).as_slice() };
            let sources = Sources::new(policies);
            if let Some(u) = candidate.filter(|u| sources.ask("img-src", u)) {
                let key = cors_loader.image_key(&u.to_string(), None);
                page.image_state.favicon_url = Some(key.clone());
                match self.loader.cached_image(&key) {
                    Some(r) => page.image_state.favicon = r.filter(|image| sources.accept("img-src", &u, origins(image))),
                    None => {
                        if page.image_state.in_flight.insert(key) {
                            icon = Some(u.clone());
                            to_fetch.push(ImageRequest::new(u, None));
                        }
                    }
                }
            } else {
                page.image_state.favicon_url = Some(String::new());
            }
        }
        if !to_fetch.is_empty() {
            page.image_state.next_poll.get_or_insert_with(|| Instant::now() + IMAGE_POLL_INTERVAL);
            // Sizes the boxes of the elements have now (known after the first
            // layout; an image without dimensions has none yet).
            let mut hints: HashMap<String, (f32, f32)> = HashMap::new();
            if image_variants_enabled() && !page.layout.root.children.is_empty() {
                let started: HashSet<String> = to_fetch.iter().map(|image| image.key(&cors_loader)).collect();
                let wanted: HashSet<NodeId> = fetch_nodes.iter().filter(|(_, k)| started.contains(k)).map(|(n, _)| *n).collect();
                let mut boxes = HashMap::new();
                if !wanted.is_empty() {
                    collect_rects(&page.layout.root, false, &wanted, &mut boxes);
                }
                let dpr = self.device_pixel_ratio.max(1.0);
                for (n, k) in &fetch_nodes {
                    let Some((r, _)) = boxes.get(n).filter(|(r, _)| r.w > 0.0 || r.h > 0.0) else { continue };
                    let e = hints.entry(k.clone()).or_insert((0.0, 0.0));
                    *e = (e.0.max(r.w * dpr), e.1.max(r.h * dpr));
                }
                // One use of the URL without a size is as big as anything.
                for (n, k) in &fetch_nodes {
                    if !boxes.get(n).is_some_and(|(r, _)| r.w > 0.0 || r.h > 0.0) {
                        hints.remove(k);
                    }
                }
            }
            let mut loader = self.loader.bound_to(page);
            loader.icon = icon;
            loader.blobs = Arc::new(blobs);
            page.image_state.set_loaded(!page.has_scripts_to_come());
            page.image_state.enqueue(to_fetch, ImageBatch { loader, hints });
        }
        page.image_state.waiting = page.image_state.reqs.values().any(|r| r.status == Status::Deferred);
        changed
    }

    /// After scrolling: start lazy images (and background images) that came
    /// near the viewport.
    /// Load the images a capture needs: all of them (`region` None), or
    /// those in the document rectangle `region`, even when far from the
    /// viewport. The loads run in the background (see
    /// [`Page::images_in_flight`]).
    pub fn load_images_for_capture(&self, page: &mut Page, region: Option<Rect>) {
        match region {
            None => page.image_state.defer_off = true,
            Some(r) => page.image_state.force_rect = Some(r),
        }
        if self.sync_images(page) {
            self.relayout_only(page);
        }
        self.schedule_image_variants(page);
    }

    pub(crate) fn sync_lazy_images(&self, page: &mut Page) {
        let (lx, ly) = page.image_state.last_sync_scroll;
        let moved = (page.page_scroll.0 - lx).abs().max((page.page_scroll.1 - ly).abs());
        // Lazy images start 1250px ahead, so checking every 250px is plenty.
        if moved < 250.0 {
            return;
        }
        if self.sync_images(page) {
            self.relayout_only(page);
        }
        self.schedule_image_variants(page);
    }

    /// The same after a scroll of the container `node`, at `before` until now
    /// (a strip of pictures, a list with a scrollbar of its own): only the
    /// images still waiting inside it are looked at.
    pub(crate) fn sync_scroller_images(&self, page: &mut Page, node: NodeId, before: (f32, f32)) {
        if page.frame_hidden || !page.image_state.waiting && page.image_state.waiting_css == Some(false) {
            return;
        }
        let Some(&at) = page.scroll_offsets.get(&node) else { return };
        let from = *page.image_state.looked.entry(node).or_insert(before);
        if (at.0 - from.0).abs().max((at.1 - from.1).abs()) < 250.0 {
            return;
        }
        page.image_state.looked.insert(node, at);
        self.sync_images_in(page, &[node]);
    }

    /// The same for the boxes that animations moved. As in Chrome, which looks
    /// some ten times a second while they run, and once more at their end.
    pub(crate) fn sync_moved_images(&self, page: &mut Page) {
        if page.image_state.moved.is_none() {
            return;
        }
        let now = self.start.elapsed().as_secs_f64() * 1000.0;
        if page.image_state.moved_look.is_some_and(|at| now < at + MOVED_LOOK_MS) {
            return;
        }
        page.image_state.moved_look = Some(now);
        let nodes = page.image_state.moved.take().unwrap_or_default();
        if !page.image_state.waiting && !self.css_images_wait(page) || page.frame_hidden {
            return;
        }
        // (The frame about to be painted needs it too.)
        self.relayout_only(page);
        self.sync_images_in(page, &nodes);
    }

    /// Has the page CSS images that it did not ask for yet? (Near or not: what
    /// moved since the last sync can have brought them.)
    fn css_images_wait(&self, page: &mut Page) -> bool {
        if let Some(waiting) = page.image_state.waiting_css {
            return waiting;
        }
        let waiting = self.loader.load_images && {
            let loader = self.loader.bound_to_frames_of(page);
            let (have, state) = (&page.background_images, &page.image_state);
            any_style_image(&page.layout.root, &mut |source, mask| {
                let key = layout_key(source, mask);
                !have.contains_key(key.as_ref()) && !state.bg_pending.contains_key(key.as_ref())
                    && ImageRequest::css(source, mask).is_some_and(|request| !matches!(self.loader.cached_image(&request.key(&loader)), Some(None)))
            })
        };
        page.image_state.waiting_css = Some(waiting);
        waiting
    }

    /// Start the images that wait inside `nodes` (none: anywhere) if one of
    /// them is near.
    fn sync_images_in(&self, page: &mut Page, nodes: &[NodeId]) {
        let view = Rect::new(page.page_scroll.0, page.page_scroll.1, page.viewport.width, page.viewport.height);
        let auto_margin = (page.viewport.height * AUTO_MARGIN_VIEWPORTS).max(LAZY_MARGIN);
        let ahead = Rect::new(view.x - LAZY_MARGIN, view.y - LAZY_MARGIN, view.w + 2.0 * LAZY_MARGIN, view.h + 2.0 * LAZY_MARGIN);
        let near = page.image_state.waiting && page.image_state.reqs.iter().any(|(&n, r)| {
            r.status == Status::Deferred && page.doc.is_connected(n)
                && (nodes.is_empty() || std::iter::successors(Some(n), |&p| page.doc.flat_parent(p)).any(|p| nodes.contains(&p)))
                && if is_lazy(&page.doc, n) {
                    page.layout.box_of(&page.doc, n).is_some_and(|b| !b.rect.intersect(&ahead).is_empty() || b.rect.is_empty() && b.rect.y >= ahead.y && b.rect.y <= ahead.bottom())
                        || page.layout.near_scrollports(&page.doc, n, view, LAZY_MARGIN, page.page_scroll)
                } else {
                    page.layout.near_scrollports(&page.doc, n, view, auto_margin, page.page_scroll)
                }
        });
        let near = near || self.css_images_wait(page) && {
            let mut found = Vec::new();
            collect_backgrounds(&page.layout.root, &mut Vec::new(), &ahead, &page.background_images, &Sources::new(&[]), &mut found);
            let loader = self.loader.bound_to_frames_of(page);
            let policies = if found.is_empty() { Vec::new() } else { crate::page_csp(page) };
            let sources = Sources::new(&policies);
            // (Neither those on their way nor those that failed or that the page may not use.)
            found.iter().any(|(key, request)| !page.image_state.bg_pending.contains_key(key) && sources.ask("img-src", &request.url)
                && match self.loader.cached_image(&request.key(&loader)) {
                    Some(image) => image.is_some_and(|image| sources.accept("img-src", &request.url, origins(&image))),
                    None => true,
                })
        };
        if !near {
            return;
        }
        if self.sync_images(page) {
            self.relayout_only(page);
        }
        self.schedule_image_variants(page);
    }

    /// Install finished background fetches. Returns true when the page's
    /// images changed.
    pub(crate) fn poll_images(&self, page: &mut Page) -> bool {
        page.image_state.look.take(self.loader.fetcher.signal.as_ref());
        let variants = self.apply_image_variants(page);
        if page.image_state.next_poll.is_none() {
            return variants;
        }
        page.image_state.set_loaded(!page.has_scripts_to_come());
        let state = &mut page.image_state;
        // Hold the reference through every consumer of this URL. Read the
        // authoritative cache below so explicit invalidation still wins.
        let mut done = HashMap::new();
        while let Ok((key, image)) = state.rx.try_recv() {
            state.in_flight.remove(&key);
            done.insert(key, image);
        }
        state.next_poll = (!state.in_flight.is_empty() || !state.variants_pending.is_empty()).then(|| Instant::now() + IMAGE_POLL_INTERVAL);
        if done.is_empty() {
            return variants;
        }
        let policies = crate::page_csp(page);
        if let Some(f) = page.image_state.favicon_url.clone() {
            if done.contains_key(&f) {
                // (The key starts with the address, which holds no space.)
                let url = f.split(' ').next().and_then(Url::parse_absolute);
                page.image_state.favicon = self.loader.cached_image(&f).flatten()
                    .filter(|image| url.as_ref().is_none_or(|url| Sources::new(&policies).accept("img-src", url, origins(image))));
            }
        }
        let loader = self.loader.bound_to_frames_of(page);
        let mut bg_changed = false;
        let finished: Vec<_> = page.image_state.bg_pending.iter()
            .filter(|(_, (image_key, _))| done.contains_key(image_key))
            .map(|(key, (image_key, url))| (key.clone(), image_key.clone(), url.clone()))
            .collect();
        let sources = Sources::new(&policies);
        for (key, image_key, url) in finished {
            page.image_state.bg_pending.remove(&key);
            if let Some(Some(img)) = self.loader.cached_image(&image_key).filter(|img| img.as_ref().is_none_or(|img| sources.accept("img-src", &url, origins(img)))) {
                page.background_images.insert(key, img);
                bg_changed = true;
            }
        }
        page.report_found(sources.take());
        let ready: Vec<_> = page
            .image_state
            .reqs
            .iter()
            .filter(|(_, r)| r.status == Status::Loading)
            .map(|(&node, request)| (node, loader.image_key(&request.url, request.cors), request.clone()))
            .filter(|(_, key, _)| done.contains_key(key))
            .collect();
        let mut changed = bg_changed || variants;
        for (node, key, request) in ready {
            let url = Url::parse_absolute(&request.url);
            let cached = self.loader.cached_image(&key)
                .map(|image| image.filter(|image| url.as_ref().is_none_or(|url| accepts(page, node, url, image, &policies))));
            let document = self.loader.is_document_resource(&key);
            let removed = request.removed && self.can_drop_image_pixels(page) && !page.doc.is_connected(node);
            changed |= install(page, node, cached, request, document);
            if removed {
                page.discard_detached_pixels(node);
            }
        }
        let ready: Vec<_> = page.image_state.environment_reqs.iter()
            .filter(|(_, req)| req.status == Status::Loading && done.contains_key(&loader.image_key(&req.url, req.cors)))
            .map(|(&node, request)| (node, request.clone()))
            .collect();
        for (node, request) in ready {
            let url = Url::parse_absolute(&request.url);
            let image = loader.cached_image_for(&request.url, request.cors).flatten()
                .filter(|image| url.as_ref().is_none_or(|url| accepts(page, node, url, image, &policies)));
            if let Some(image) = image {
                page.image_state.environment_reqs.remove(&node);
                changed |= install(page, node, Some(Some(image)), request, false);
            } else if let Some(req) = page.image_state.environment_reqs.get_mut(&node) {
                req.status = Status::Failed;
            }
        }
        changed
    }

    /// Advance animated images that are on screen. Returns true when a
    /// frame changed (repaint needed).
    pub(crate) fn advance_animations(&self, page: &mut Page) -> bool {
        let now = Instant::now();
        let (mut changed, mut parked, mut next) = (false, false, None::<Duration>);
        let mut advanced: Vec<usize> = Vec::new();
        let mut seen: HashSet<*const Image> = HashSet::new();
        for_animated_pictures(&page.display_list.items, animation_view(page), &mut |img, near| {
            if seen.contains(&Arc::as_ptr(img)) {
                return;
            }
            if !near {
                parked = true;
                return;
            }
            seen.insert(Arc::as_ptr(img));
            let (c, n) = img.update_animation(now);
            if c {
                changed = true;
                advanced.push(Arc::as_ptr(img) as usize);
            }
            if let Some(n) = n {
                next = Some(next.map_or(n, |x| x.min(n)));
            }
        });
        page.image_state.next_frame = next.map(|d| now + d.max(Duration::from_millis(16)));
        page.image_state.animation_parked = parked;
        if changed {
            // The list is the same but a picture behind an unchanged `Arc` shows
            // another frame: the next paint's damage is where those pictures are.
            page.incr.animation_advanced(&advanced);
        }
        changed
    }

    /// A new display list may show an animated picture the last tick did not
    /// see (a script displayed it, or the layout or an inner scroll brought
    /// it into view) while the animation clock rests: wake it. A picture that
    /// has played to its end, or is far off screen, wakes nothing.
    pub(crate) fn wake_animated_pictures(&self, page: &mut Page) {
        if page.image_state.next_frame.is_some() {
            return;
        }
        let now = Instant::now();
        let (mut wake, mut parked) = (false, false);
        for_animated_pictures(&page.display_list.items, animation_view(page), &mut |img, near| {
            if near {
                wake |= img.animation_running(now);
            } else {
                parked = true;
            }
        });
        page.image_state.animation_parked |= parked;
        if wake {
            page.image_state.clock.get_or_insert(self.start);
            page.image_state.next_frame = Some(now);
        }
    }

    /// Holds every animated image of the page at the frame it shows now
    /// until dropped. A paint takes one first, so that all the regions (or
    /// tiles, possibly rastered on several threads) of one frame read the
    /// same frame of an image whatever the animation clock does meanwhile
    /// (`update_animation` keeps moving the current frame; the next
    /// snapshot sees it). One scan of the list. `None` unless the tiles
    /// work (`RH_TILES`) is on.
    pub fn paint_snapshot(&self, page: &Page) -> Option<rabbithole_gfx::FrameSnapshot> {
        use rabbithole_layout::DisplayItem as D;
        if !crate::tiles::enabled() {
            return None;
        }
        let mut seen: HashSet<*const Image> = HashSet::new();
        let mut images = Vec::new();
        for it in &page.display_list.items {
            if let D::Image { image, .. } | D::ImageTiled { image, .. } = it {
                if image.is_animated() && seen.insert(Arc::as_ptr(image)) {
                    images.push(image.clone());
                }
            }
        }
        // Pictures in nested groups (filters, masks, 3D) come from the side table.
        let table = rabbithole_layout::AnimTable::build(&page.display_list);
        for image in table.images() {
            if seen.insert(Arc::as_ptr(image)) {
                images.push(image.clone());
            }
        }
        Some(rabbithole_gfx::FrameSnapshot::capture(images))
    }

    /// Memory/paint saver, called after images or layout changed: draws
    /// inline SVGs that are shown much smaller than their raster right
    /// away, and starts display variants (see
    /// [`Engine::schedule_image_variants`]). Returns false (nothing is
    /// reduced on the calling thread any more).
    pub(crate) fn shrink_oversized_images(&self, page: &mut Page) -> bool {
        use rabbithole_layout::DisplayItem as D;
        let dpr = self.device_pixel_ratio.max(1.0);
        if !page.incr.pending_svgs.is_empty() {
            let mut need: HashMap<*const Image, f32> = HashMap::new();
            for it in &page.display_list.items {
                let (img, s) = match it {
                    D::Image { image, rect, src, .. } if src.w > 0.0 && src.h > 0.0 => (image, (rect.w * dpr / src.w).max(rect.h * dpr / src.h)),
                    D::ImageTiled { image, tile, .. } => (image, (tile.0 * dpr / image.width as f32).max(tile.1 * dpr / image.height as f32)),
                    _ => continue,
                };
                let e = need.entry(Arc::as_ptr(img)).or_insert(0.0);
                *e = e.max(s);
            }
            // Inline SVGs waiting for their raster are drawn now when it is
            // to be shrunk (as when they were rasterized right away).
            let small = |img: &Image, s: Option<&f32>| !(img.anim.is_some() || img.broken || (img.width as u64 * img.height as u64) < 512 * 512) && s.is_some_and(|&s| s > 0.0 && s < 0.25);
            let pending: HashSet<*const Image> = page.incr.pending_svgs.iter().filter(|p| small(&p.placeholder, need.get(&Arc::as_ptr(&p.placeholder)))).map(|p| Arc::as_ptr(&p.placeholder)).collect();
            if !pending.is_empty() {
                self.raster_svgs(page, |p| pending.contains(&Arc::as_ptr(&p.placeholder)));
            }
        }
        self.schedule_image_variants(page);
        false
    }

    /// The page went out of view (`resting`) or is back. Out of view its large
    /// images keep their encoded bytes and, unless they are on the visible part
    /// or next to it, no pixels; back in view the nearest are decoded first.
    pub fn rest_images(&self, page: &mut Page, resting: bool) {
        for child in &mut page.frames.children {
            if let Some(p) = child.page.as_mut() { self.rest_images(p, resting); }
        }
        if std::mem::replace(&mut page.image_state.resting, resting) == resting { return; }
        page.image_state.rest_more = true;
        self.schedule_image_variants(page);
    }

    /// Start the *display variants* of the page's large images: a
    /// box-filtered copy at 1.25x the size the display list shows the
    /// image at (rounded up to a [`rabbithole_gfx::image::size_bucket`]),
    /// made on a background thread, nearest to the viewport first, and
    /// installed by `poll_images` (without relayout: the natural size does
    /// not change). An image shown larger than its variant is decoded
    /// again from the kept bytes the same way. Images used with a scale
    /// transform, in nested lists, pixelated, animated, or read by a
    /// script (canvas, WebGL, `createImageBitmap`) are left alone.
    pub(crate) fn schedule_image_variants(&self, page: &mut Page) {
        use rabbithole_layout::DisplayItem as D;
        if !image_variants_enabled() || page.image_state.variants_pending.len() >= MAX_VARIANTS_PENDING {
            return;
        }
        struct Need {
            scale: f32,
            blocked: bool,
            dist: f32,
            /// A use whose distance from the viewport is not known from
            /// its rectangle (fixed layers): the pixels are never dropped.
            keep: bool,
        }
        fn note(out: &mut HashMap<*const Image, Need>, view: (f32, f32), image: &Arc<Image>, scale: f32, blocked: bool, keep: bool, y0: f32, y1: f32) {
            let dist = (view.0 - y1).max(y0 - view.1).max(0.0);
            let e = out.entry(Arc::as_ptr(image)).or_insert(Need { scale: 0.0, blocked: false, dist: f32::MAX, keep: false });
            e.scale = e.scale.max(scale);
            e.blocked |= blocked;
            e.keep |= keep;
            e.dist = e.dist.min(dist);
        }
        fn scan(items: &[D], dpr: f32, nested: bool, view: (f32, f32), out: &mut HashMap<*const Image, Need>) {
            // For each open transform: does it scale?
            let mut open: Vec<bool> = Vec::new();
            let mut scaling = 0usize;
            let mut fixed = 0usize;
            for it in items {
                match it {
                    D::PushFixed => fixed += 1,
                    D::PopFixed => fixed = fixed.saturating_sub(1),
                    D::Image { image, rect, src, pixelated, .. } => {
                        let s = if src.w > 0.0 && src.h > 0.0 { (rect.w * dpr / src.w).max(rect.h * dpr / src.h) } else { f32::MAX };
                        note(out, view, image, s, nested || *pixelated || scaling > 0, fixed > 0, rect.y, rect.bottom());
                    }
                    D::ImageTiled { image, tile, area, pixelated, .. } => {
                        let s = (tile.0 * dpr / image.width as f32).max(tile.1 * dpr / image.height as f32);
                        note(out, view, image, s, nested || *pixelated || scaling > 0, fixed > 0, area.y, area.bottom());
                    }
                    D::PushTransform(m) => {
                        // Only moves and turns keep the scale known.
                        let scales = (m[0].hypot(m[1]) - 1.0).abs() > 0.01 || (m[2].hypot(m[3]) - 1.0).abs() > 0.01;
                        open.push(scales);
                        scaling += scales as usize;
                    }
                    D::PopTransform => {
                        if open.pop() == Some(true) {
                            scaling -= 1;
                        }
                    }
                    D::LayerMask(items) | D::Filtered { items, .. } | D::Blended { items, .. } | D::Isolated { items, .. } => scan(items, dpr, true, view, out),
                    D::MaskComposite(layers) => layers.iter().for_each(|l| scan(&l.0, dpr, true, view, out)),
                    D::Transform3d(g) => scan(&g.items, dpr, true, view, out),
                    _ => {}
                }
            }
        }
        let dpr = self.device_pixel_ratio.max(1.0);
        let view = (page.page_scroll.1, page.page_scroll.1 + page.viewport.height);
        let mut needs: HashMap<*const Image, Need> = HashMap::new();
        scan(&page.display_list.items, dpr, false, view, &mut needs);
        let pinned: HashSet<*const Image> = page.image_state.variants_pinned.iter().filter_map(|n| page.images.get(n)).map(Arc::as_ptr).collect();
        page.image_state.variants_failed.retain(|w| w.strong_count() > 0);
        let mut seen: HashSet<*const Image> = HashSet::new();
        let mut jobs: Vec<(f32, Arc<Image>, u32, u32)> = Vec::new();
        // Far from the viewport an image keeps only a small placeholder of
        // its pixels, and gets them back when it is near again.
        // Only position-based dropping needs deferral on scroll. Removed
        // elements have no layout box, even in the progressive browser.
        let resting = page.image_state.resting;
        let drop_pixels = (self.loader.defer_offscreen_images || resting) && self.can_drop_image_pixels(page);
        let near_dist = if resting { page.viewport.height } else { (page.viewport.height * AUTO_MARGIN_VIEWPORTS).max(LAZY_MARGIN) };
        let far_dist = if resting { near_dist } else { (page.viewport.height * DROP_PIXELS_VIEWPORTS).max(near_dist + 1000.0) };
        // Pictures of `display: none` elements of the page.
        let hidden: HashSet<*const Image> = if self.can_drop_image_pixels(page) {
            page.images.iter().filter(|(&n, _)| page.doc.is_element(n, "img") && page.styles.get(n).is_none() && page.doc.is_connected(n)).map(|(_, i)| Arc::as_ptr(i)).collect()
        } else {
            HashSet::new()
        };
        for img in page.images.values().chain(page.background_images.values()) {
            let p = Arc::as_ptr(img);
            if !seen.insert(p) || img.source.is_none() || pinned.contains(&p) || page.image_state.variants_pending.contains(&(p as usize)) {
                continue;
            }
            let Some(need) = needs.get(&p) else {
                // Loaded but not displayed: only the encoded bytes stay, until
                // it is shown or a script reads it.
                let stub = img.is_variant() && img.width.max(img.height) <= DROPPED_SIDE;
                if !stub && img.anim.is_none() && hidden.contains(&p) {
                    let (tw, th) = stub_size(img);
                    DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    jobs.push((2.0e9, img.clone(), tw, th));
                }
                continue;
            };
            if page.image_state.variants_failed.iter().any(|w| std::ptr::eq(w.as_ptr(), p)) {
                continue;
            }
            if drop_pixels && !need.blocked && !need.keep {
                let stub = img.is_variant() && img.width.max(img.height) <= DROPPED_SIDE;
                if stub && need.dist > near_dist {
                    // Dropped images stay so until they are near again.
                    continue;
                }
                if !stub && need.dist > far_dist && img.anim.is_none() {
                    let (tw, th) = stub_size(img);
                    DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    jobs.push((1.0e9 + need.dist, img.clone(), tw, th));
                    continue;
                }
            }
            if need.blocked || !(need.scale > 0.0 && need.scale < 1e6) {
                // A use whose size is not known (scaled, pixelated, in an
                // effect group) needs the real pixels.
                if let Some(src) = img.source.as_ref().filter(|_| img.is_variant()) {
                    jobs.push((-1.0, img.clone(), src.full_width, src.full_height));
                }
                continue;
            }
            if let Some((tw, th)) = img.variant_plan(need.scale) {
                // Growing (the picture is blurry now) goes first.
                // The nearest of them before the others.
                let grows = tw > img.width;
                jobs.push((if grows { -1.0 / (1.0 + need.dist) } else { need.dist }, img.clone(), tw, th));
            }
        }
        let room = MAX_VARIANTS_PENDING - page.image_state.variants_pending.len();
        page.image_state.rest_more &= jobs.len() > room;
        if jobs.is_empty() {
            return;
        }
        jobs.sort_by(|a, b| a.0.total_cmp(&b.0));
        jobs.truncate(room);
        for (_, img, _, _) in &jobs {
            page.image_state.variants_pending.insert(Arc::as_ptr(img) as usize);
        }
        page.image_state.next_poll.get_or_insert_with(|| Instant::now() + IMAGE_POLL_INTERVAL);
        let tx = page.image_state.vtx.clone();
        let signal = self.loader.fetcher.signal.clone();
        std::thread::spawn(move || {
            for (_, old, tw, th) in jobs {
                let new = old.make_variant(tw, th).map(Arc::new);
                if tx.send(VariantDone { old, new }).is_err() {
                    break;
                }
                if let Some(signal) = &signal {
                    signal.notify();
                }
            }
        });
    }

    /// Install the variants finished in the background: in `page.images`,
    /// the layout boxes and the display list (source rectangles scaled),
    /// and in the shared cache when the cache holds the same picture.
    /// Returns true when something was replaced (repaint).
    fn apply_image_variants(&self, page: &mut Page) -> bool {
        let mut swaps: Vec<(Arc<Image>, Arc<Image>)> = Vec::new();
        while let Ok(done) = page.image_state.vrx.try_recv() {
            let old_ptr = Arc::as_ptr(&done.old);
            page.image_state.variants_pending.remove(&(old_ptr as usize));
            let Some(new) = done.new else {
                page.image_state.variants_failed.push(Arc::downgrade(&done.old));
                continue;
            };
            if self.replace_image(page, &done.old, &new, true) {
                swaps.push((done.old, new));
            }
        }
        let swapped = !swaps.is_empty();
        if swapped { Self::swap_variants_in_page(page, &swaps); }
        drop(swaps);
        if swapped && page.image_state.resting { self.loader.forget_unused_images(); }
        // (Nothing scrolls a page out of view, which is what asks for the next batch elsewhere.)
        if page.image_state.rest_more && page.image_state.variants_pending.is_empty() {
            self.schedule_image_variants(page);
        }
        swapped
    }

    /// `new` replaces `old` (same natural size) in `page.images` and
    /// `page.background_images`; false when the page does not use `old`.
    /// `skip_pinned`: leave elements that keep their full pixels.
    fn replace_image(&self, page: &mut Page, old: &Arc<Image>, new: &Arc<Image>, skip_pinned: bool) -> bool {
        let old_ptr = Arc::as_ptr(old);
        let nodes: Vec<NodeId> = page.images.iter().filter(|(n, i)| Arc::as_ptr(i) == old_ptr && !(skip_pinned && page.image_state.variants_pinned.contains(n))).map(|(n, _)| *n).collect();
        let keys: Vec<String> = page.background_images.iter().filter(|(_, i)| Arc::as_ptr(i) == old_ptr).map(|(k, _)| k.clone()).collect();
        if nodes.is_empty() && keys.is_empty() {
            return false;
        }
        for n in nodes {
            page.images.insert(n, new.clone());
            page.incr.image_replaced(n, old, new);
        }
        for k in keys {
            page.background_images.insert(k, new.clone());
        }
        page.incr.background_replaced(old, new);
        if page.image_state.resting && new.width.max(new.height) <= DROPPED_SIDE {
            // Another tab must not get the placeholder: the cache keeps the picture while a tab shows it.
            self.loader.let_image_go(old);
        } else {
            self.loader.replace_cached_image(old, new);
        }
        true
    }

    fn swap_variants_in_page(page: &mut Page, swaps: &[(Arc<Image>, Arc<Image>)]) {
        crate::present::swap_box_images(&mut page.layout.root, swaps);
        if crate::present::contains_images(&page.display_list.items, swaps) {
            page.incr.display_list_will_change(&page.display_list);
            crate::present::swap_variants(&mut page.display_list.items, swaps);
        }
    }

    /// The pixels a script reads from `node`'s image: when the page holds
    /// only a display variant, the image is decoded again at full size
    /// now (from the kept bytes), the element keeps it from then on, and
    /// the repaint is requested.
    pub(crate) fn full_image_for_script(&self, page: &mut Page, node: NodeId) -> Option<Arc<Image>> {
        page.restore_image(node, &self.loader);
        let img = page.images.get(&node).filter(|i| !i.broken)?.clone();
        page.image_state.variants_pinned.insert(node);
        if !img.is_variant() {
            return Some(img);
        }
        let Some(full) = img.decode_again().map(Arc::new) else { return Some(img) };
        if self.replace_image(page, &img, &full, false) {
            Self::swap_variants_in_page(page, &[(img, full.clone())]);
            page.incr.canvas_drawn = true;
        }
        Some(full)
    }

    /// Variants being made.
    pub fn image_variants_in_flight(&self, page: &Page) -> usize {
        page.image_state.variants_pending.len()
    }

    /// Fire queued `load`/`error` events on image elements.
    pub(crate) fn fire_image_events(&self, page: &mut Page, initial: bool) -> crate::ScriptOutcome {
        let (initial_loads, events) = if initial {
            (std::mem::take(&mut page.image_state.initial_loads), Vec::new())
        } else {
            if page.script.before_scripts {
                return crate::ScriptOutcome::default();
            }
            let queued = std::mem::take(&mut page.image_state.events);
            let (held, ready) = queued.into_iter().partition(|(node, _, _)| page.holds_image_event(*node));
            page.image_state.events = held;
            (Vec::new(), ready)
        };
        let mut out = crate::ScriptOutcome::default();
        if page.script.host.is_none() {
            return out;
        }
        // Violations first: the report task was queued before the error.
        for (n, url, found) in std::mem::take(&mut page.image_state.csp_violations) {
            let Some(mut host) = page.script.host.take() else { break };
            let directive = source_directive(&page.doc, n);
            {
                let mut env = crate::scripting::EngineEnv { engine: self, page };
                if found.is_empty() {
                    host.csp_report_url(&mut env, directive, n, &url);
                } else {
                    host.csp_report_found(&mut env, n, &url, &found);
                }
                host.run_jobs(&mut env);
            }
            page.script.host = Some(host);
        }
        // A fetch can finish after this tick's delivery: the entry must be
        // visible to the load and error handlers that are about to run.
        self.deliver_resource_timings(page);
        let early = initial_loads.into_iter().map(|(node, url)| (node, "load", Some(url)));
        for (n, ev, original_url) in early.chain(events) {
            if let Some(url) = original_url {
                // A parser script or an earlier event handler can have
                // replaced the resource before this load was delivered.
                let expected = if ev == "load" { Status::Loaded } else { Status::Failed };
                if page.image_state.script_nodes.contains(&n)
                    || !page.image_state.reqs.get(&n).is_some_and(|req| req.url == url && req.status == expected)
                    || (!initial && (!page.doc.is_connected(n) || !is_image_preload(&page.doc, n))) {
                    continue;
                }
            }
            let o = self.dispatch_event(page, n, ev, rabbithole_script::EventInit { bubbles: false, cancelable: false, detail: None });
            out.relayout |= o.relayout;
            if o.navigation.is_some() {
                out.navigation = o.navigation;
            }
            out.new_windows.extend(o.new_windows);
            out.dialogs.extend(o.dialogs);
            if o.scroll_to.is_some() {
                out.scroll_to = o.scroll_to;
            }
            out.visual_to = o.visual_to.or(out.visual_to);
        }
        out
    }
}

/// The page icon: the best `<link rel="icon">` (closest to 32px, SVG and
/// ICO accepted), else `/favicon.ico` on http(s) pages.
fn favicon_url(doc: &Document, base: &Url, page: &Url) -> Option<Url> {
    let mut best: Option<(f32, Url)> = None;
    for n in doc.descendants(Document::ROOT) {
        let Some(el) = doc.element(n) else { continue };
        if el.tag != "link" {
            continue;
        }
        let rel = el.attr("rel").unwrap_or("").to_ascii_lowercase();
        if !rel.split_ascii_whitespace().any(|r| r == "icon" || r == "apple-touch-icon") {
            continue;
        }
        let Some(u) = el.attr("href").map(str::trim).filter(|h| !h.is_empty()).and_then(|h| base.join(h)) else { continue };
        let size = el
            .attr("sizes")
            .and_then(|s| s.split_ascii_whitespace().next().and_then(|d| d.split(['x', 'X']).next()).and_then(|w| w.parse::<f32>().ok()))
            .unwrap_or(if rel.contains("apple") { 180.0 } else { 32.0 });
        let score = (size - 32.0).abs() + if rel.contains("apple") { 100.0 } else { 0.0 };
        if best.as_ref().map(|(b, _)| score < *b).unwrap_or(true) {
            best = Some((score, u));
        }
    }
    best.map(|(_, u)| u).or_else(|| page.is_http().then(|| page.join("/favicon.ico")).flatten())
}

/// Dangling markup mitigation for an image URL (not `data:` URLs, which
/// are not fetched from the network).
pub(crate) fn is_dangling_fetch(url: &str) -> bool {
    !url.trim_start().get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) && Url::potentially_dangling_markup(url)
}

/// Whether the element `n` may show `image`, the response to its request for
/// `url`, under the policies `csp`. What violates them is kept to report.
fn accepts(page: &mut Page, n: NodeId, url: &Url, image: &Image, csp: &[Policy]) -> bool {
    let sources = Sources::new(csp);
    let accepted = sources.accept(source_directive(&page.doc, n), url, origins(image));
    page.image_state.csp_violations.extend(sources.take().into_iter().map(|found| (n, found.url, found.violations)));
    accepted
}

/// Put a fetch result on an element (`None` = failed). Returns true when
/// the element's image changed. `document`: the resource is a document,
/// which an `<object>` shows as a nested browsing context (its content is
/// not rendered here: a transparent 300×150 box, the default object size)
/// instead of falling back to its children.
fn install(page: &mut Page, n: NodeId, result: Option<Option<Arc<Image>>>, mut request: Req, document: bool) -> bool {
    let decoded = result.flatten();
    let decoded = match decoded {
        None if document && (page.doc.is_element(n, "object") || page.doc.is_element(n, "embed")) => Some(Arc::new(Image::new(1, 1, vec![0; 4]).with_natural_size(300, 150))),
        d => d,
    };
    let is_img = page.doc.is_element(n, "img") || page.doc.is_element(n, "input");
    let ok = decoded.is_some();
    request.status = if ok { Status::Loaded } else { Status::Failed };
    let density = request.density;
    let preload = page.doc.is_element(n, "link");
    let key = preload.then(|| request.url.clone());
    page.image_state.reqs.insert(n, request);
    page.image_state.events.push((n, if ok { "load" } else { "error" }, key));
    // The shared cache owns the decoded result. A link neither displays
    // pixels nor needs to invalidate layout when the fetch completes.
    if preload { return false; }
    page.image_state.detached.remove(&n);
    match decoded {
        Some(img) => {
            page.images.insert(n, apply_density(img, density));
            true
        }
        None if is_img => {
            page.images.insert(n, Arc::new(Image::broken()));
            true
        }
        None => page.images.remove(&n).is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VP: Viewport = Viewport { width: 1000.0, height: 800.0 };

    #[test]
    fn a_second_kind_of_request_waits_for_the_first_without_a_worker() {
        let mut queue = ImageQueue { workers: 2, ..ImageQueue::default() };
        let batch = Arc::new(ImageBatch { loader: crate::Loader::default(), hints: HashMap::new() });
        let url = |name: &str| Url::parse_absolute(&format!("https://example.test/{name}.png")).unwrap();
        for (name, cors) in [("a", None), ("a", Some(false)), ("b", None)] {
            queue.waiting.push_back((ImageRequest::new(url(name), cors), batch.clone()));
        }
        assert_eq!(queue.next().map(|(r, _)| (r.url, r.cors)), Some((url("a"), None)));
        // The second worker passes over `a`, and leaves when only it is left.
        assert_eq!(queue.next().map(|(r, _)| (r.url, r.cors)), Some((url("b"), None)));
        assert!(queue.next().is_none());
        assert_eq!((queue.workers, queue.waiting.len()), (1, 1));
        let queue = Arc::new(Mutex::new(queue));
        // Given up even by a worker that dies on it.
        let weak = Arc::downgrade(&queue);
        let on = url("a");
        assert!(std::thread::spawn(move || { let _hold = OnUrl(&weak, on); panic!("decode") }).join().is_err());
        assert_eq!(queue.lock().unwrap().next().map(|(r, _)| (r.url, r.cors)), Some((url("a"), Some(false))));
    }

    #[test]
    fn a_host_has_its_share_and_more_start_once_the_scripts_are_here() {
        let batch = || ImageBatch { loader: crate::Loader::default(), hints: HashMap::new() };
        let url = |host: &str, i: usize| Url::parse_absolute(&format!("https://{host}/{i}.png")).unwrap();
        let mut queue = ImageQueue { workers: IMAGE_FETCH_LIMIT_LOADED, ..ImageQueue::default() };
        let shared = Arc::new(batch());
        for i in 0..IMAGE_FETCH_LIMIT_LOADED {
            queue.waiting.push_back((ImageRequest::new(url("slow.test", i), None), shared.clone()));
        }
        queue.waiting.push_back((ImageRequest::new(url("other.test", 0), None), shared));
        for i in 0..IMAGE_FETCH_LIMIT_PER_HOST {
            assert_eq!(queue.next().unwrap().0.url, url("slow.test", i));
        }
        assert_eq!(queue.next().unwrap().0.url, url("other.test", 0));
        assert!(queue.next().is_none());
        queue.busy.remove(0);
        assert_eq!(queue.next().unwrap().0.url, url("slow.test", IMAGE_FETCH_LIMIT_PER_HOST));

        // A server that takes connections and answers none keeps every worker
        // where it is.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let urls = (0..40).map(|i| ImageRequest::new(Url::parse_absolute(&format!("http://h{}.localhost:{port}/{i}.png", i % 4)).unwrap(), None)).collect();
        let state = ImageState::default();
        let workers = |state: &ImageState| state.queue.lock().unwrap().workers;
        state.enqueue(urls, batch());
        assert_eq!(workers(&state), IMAGE_FETCH_LIMIT);
        state.set_loaded(true);
        assert_eq!(workers(&state), IMAGE_FETCH_LIMIT_LOADED);
        state.set_loaded(false);
        state.start_workers();
        assert_eq!(workers(&state), IMAGE_FETCH_LIMIT_LOADED);
    }

    #[test]
    fn failed_image_worker_start_releases_waiters_only_if_no_worker_remains() {
        let (tx, rx) = channel();
        let mut queue = ImageQueue { workers: 2, ..ImageQueue::default() };
        let batch = Arc::new(ImageBatch { loader: crate::Loader::default(), hints: HashMap::new() });
        let urls = ["https://example.test/a.png", "https://example.test/b.png"];
        for url in urls {
            queue.waiting.push_back((ImageRequest::new(Url::parse_absolute(url).unwrap(), None), batch.clone()));
        }
        queue.start_failed(&tx);
        assert!(rx.try_recv().is_err());
        assert_eq!(queue.waiting.len(), 2);
        queue.start_failed(&tx);
        assert_eq!(rx.try_iter().map(|(key, image)| { assert!(image.is_none()); key }).collect::<Vec<_>>(), urls);
        assert!(queue.waiting.is_empty());
        assert_eq!(queue.workers, 0);
    }

    #[test]
    fn a_fetch_that_panics_leaves_the_other_images_loading() {
        let state = ImageState::default();
        let count = IMAGE_FETCH_LIMIT * 2;
        let url = |name: String| Url::parse_absolute(&format!("data:,{name}")).unwrap();
        let urls: Vec<_> = (0..count).map(|i| ImageRequest::new(url(format!("{PANICS}-{i}")), None)).chain((0..count).map(|i| ImageRequest::new(url(format!("fine-{i}")), None))).collect();
        state.enqueue(urls, ImageBatch { loader: crate::Loader::default(), hints: HashMap::new() });
        for _ in 0..count * 2 {
            state.rx.recv_timeout(std::time::Duration::from_secs(20)).expect("every image is answered");
        }
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while state.queue.lock().unwrap().workers != 0 {
            assert!(std::time::Instant::now() < end, "a worker kept its place");
            std::thread::yield_now();
        }
    }

    #[test]
    fn srcset_parsing() {
        let c = parse_srcset("a.jpg 1x, b.jpg 2x");
        assert_eq!(c.len(), 2);
        assert_eq!(c[1], SrcCandidate { url: "b.jpg".into(), width: None, density: Some(2.0) });
        let c = parse_srcset("https://x/a,b.jpg 400w,\n https://x/c.jpg 800w");
        assert_eq!(c[0].url, "https://x/a,b.jpg");
        assert_eq!(c[0].width, Some(400.0));
        assert_eq!(c[1].url, "https://x/c.jpg");
        let c = parse_srcset("one.png");
        assert_eq!(c, vec![SrcCandidate { url: "one.png".into(), width: None, density: None }]);
        // Bad descriptors drop the candidate.
        assert!(parse_srcset("x.png 2q").is_empty());
    }

    #[test]
    fn sizes_and_lengths() {
        assert_eq!(eval_length("50vw", VP), Some(500.0));
        assert_eq!(eval_length("calc(100vw - 2rem)", VP), Some(968.0));
        assert_eq!(eval_length("min(300px, 50vw)", VP), Some(300.0));
        assert_eq!(eval_sizes("(max-width: 600px) 100vw, (max-width: 1200px) 50vw, 33vw", VP, 1.0, None), 500.0);
        assert_eq!(eval_sizes("(min-width: 1200px) 400px, calc(100vw - 20px)", VP, 1.0, None), 980.0);
        assert_eq!(eval_sizes("auto, 200px", VP, 1.0, Some(321.0)), 321.0);
        assert_eq!(eval_sizes("auto, 200px", VP, 1.0, None), 200.0);
        assert_eq!(eval_sizes("", VP, 1.0, None), 1000.0);
    }

    #[test]
    fn candidate_choice_by_dpr() {
        let c = parse_srcset("s.jpg 300w, m.jpg 600w, l.jpg 1200w");
        assert_eq!(choose_candidate(&c, 500.0, 1.0).unwrap().url, "m.jpg");
        assert_eq!(choose_candidate(&c, 500.0, 2.0).unwrap().url, "l.jpg");
        assert_eq!(choose_candidate(&c, 300.0, 1.0).unwrap().url, "s.jpg");
        // Nothing dense enough: the densest one.
        assert_eq!(choose_candidate(&c, 2000.0, 1.0).unwrap().url, "l.jpg");
        let x = parse_srcset("a.png, b.png 2x");
        assert_eq!(choose_candidate(&x, 100.0, 1.0).unwrap().url, "a.png");
        let b = choose_candidate(&x, 100.0, 2.0).unwrap();
        assert_eq!((b.url.as_str(), b.density), ("b.png", 2.0));
    }

    #[test]
    fn resolution_queries() {
        assert!(media_matches("(min-resolution: 2dppx)", VP, 2.0, true));
        assert!(!media_matches("(min-resolution: 2dppx)", VP, 1.0, true));
        assert!(media_matches("(-webkit-min-device-pixel-ratio: 1.5), (min-resolution: 144dpi)", VP, 1.5, true));
        assert!(media_matches("(max-width: 1200px)", VP, 1.0, true));
        assert!(!media_matches("(max-width: 600px)", VP, 1.0, true));
        assert!(media_matches("not print", VP, 1.0, true));
    }

    #[test]
    fn picture_source_selection() {
        let doc = rabbithole_html::parse(
            r#"<picture>
                 <source type="image/jxl" srcset="a.jxl">
                 <source media="(max-width: 600px)" srcset="small.webp">
                 <source type="image/avif" srcset="big.avif 1x, big2.avif 2x">
                 <img src="fallback.jpg">
               </picture>
               <img id=lazy src="data:image/gif;base64,R0lGOD" data-src="real.jpg">
               <img id=s srcset="a.jpg 1x, b.jpg 2x" src="a.jpg">"#,
        );
        let imgs: Vec<NodeId> = doc.descendants(Document::ROOT).filter(|&n| doc.is_element(n, "img")).collect();
        assert_eq!(select_image(&doc, imgs[0], VP, 1.0, true, None).unwrap().url, "big.avif");
        assert_eq!(select_image(&doc, imgs[0], VP, 2.0, true, None).unwrap().url, "big2.avif");
        let narrow = Viewport { width: 500.0, height: 800.0 };
        assert_eq!(select_image(&doc, imgs[0], narrow, 1.0, true, None).unwrap().url, "small.webp");
        assert_eq!(select_image(&doc, imgs[1], VP, 1.0, true, None).unwrap().url, "real.jpg");
        assert_eq!(select_image(&doc, imgs[2], VP, 2.0, true, None).unwrap().url, "b.jpg");
    }

    const PHONE: Viewport = Viewport { width: 412.0, height: 915.0 };

    fn pick(html: &str, vp: Viewport, dpr: f32, layout_width: Option<f32>) -> ImageChoice {
        let doc = rabbithole_html::parse(html);
        let img = doc.descendants(Document::ROOT).find(|&n| doc.is_element(n, "img")).unwrap();
        select_image(&doc, img, vp, dpr, true, layout_width).unwrap()
    }

    #[test]
    fn phone_width_descriptors_pick_the_smallest_adequate_candidate() {
        let page = r#"<img src="fallback.jpg" sizes="100vw" srcset="w400.jpg 400w, w800.jpg 800w, w1080.jpg 1080w, w1200.jpg 1200w, w1600.jpg 1600w, w2400.jpg 2400w">"#;
        // 412 css px: 2.625x needs 1081.5 px, 3x needs 1236 px.
        let a = pick(page, PHONE, 2.625, None);
        assert_eq!(a.url, "w1200.jpg");
        assert!((a.density - 1200.0 / 412.0).abs() < 1e-3);
        assert_eq!(pick(page, PHONE, 3.0, None).url, "w1600.jpg");
        assert_eq!(pick(page, PHONE, 1.0, None).url, "w800.jpg");
        // Without `sizes` the default is 100vw as well.
        let plain = r#"<img src="fallback.jpg" srcset="w400.jpg 400w, w800.jpg 800w, w1200.jpg 1200w, w1600.jpg 1600w">"#;
        assert_eq!(pick(plain, PHONE, 2.625, None).url, "w1200.jpg");
        // Fewer pixels than needed: the largest one.
        let small = r#"<img src="fallback.jpg" srcset="w400.jpg 400w, w800.jpg 800w">"#;
        assert_eq!(pick(small, PHONE, 3.0, None).url, "w800.jpg");
    }

    #[test]
    fn phone_sizes_with_media_conditions() {
        let page = r#"<img src="f.jpg" sizes="(max-width: 600px) 100vw, (max-width: 1000px) 50vw, 400px"
            srcset="a300.jpg 300w, a600.jpg 600w, a900.jpg 900w, a1200.jpg 1200w, a1600.jpg 1600w">"#;
        // Phone: 100vw = 412 css px -> 1081.5 px (2.625x) / 1236 px (3x).
        assert_eq!(pick(page, PHONE, 2.625, None).url, "a1200.jpg");
        assert_eq!(pick(page, PHONE, 3.0, None).url, "a1600.jpg");
        // Tablet: 50vw of 800 = 400 css px at 2x = 800 px.
        let tablet = Viewport { width: 800.0, height: 1200.0 };
        assert_eq!(pick(page, tablet, 2.0, None).url, "a900.jpg");
        // Desktop: 400 css px at 1x.
        assert_eq!(pick(page, VP, 1.0, None).url, "a600.jpg");
        // calc() in a length.
        let calc = r#"<img src="f.jpg" sizes="calc(100vw - 32px)" srcset="b300.jpg 300w, b800.jpg 800w, b1200.jpg 1200w">"#;
        assert_eq!(pick(calc, PHONE, 2.0, None).url, "b800.jpg");
    }

    #[test]
    fn phone_density_descriptors_and_picture_sources() {
        let x = r#"<img src="a.jpg" srcset="a.jpg 1x, b.jpg 2x, c.jpg 3x">"#;
        assert_eq!(pick(x, PHONE, 2.625, None).url, "c.jpg");
        assert_eq!(pick(x, PHONE, 3.0, None).url, "c.jpg");
        assert_eq!(pick(x, PHONE, 2.0, None).url, "b.jpg");
        let picture = r#"<picture>
            <source media="(min-width: 700px)" srcset="wide1.jpg 1x, wide2.jpg 2x">
            <source media="(max-width: 700px)" srcset="narrow.jpg 400w, narrow2.jpg 800w, narrow3.jpg 1200w" sizes="100vw">
            <img src="fallback.jpg"></picture>"#;
        let c = pick(picture, PHONE, 2.625, None);
        assert_eq!((c.url.as_str(), (c.density * 100.0).round()), ("narrow3.jpg", (1200.0 / 412.0 * 100.0_f32).round()));
        assert_eq!(pick(picture, Viewport { width: 900.0, height: 700.0 }, 2.0, None).url, "wide2.jpg");
    }

    #[test]
    fn sizes_auto_uses_the_layout_width() {
        let page = r#"<img loading="lazy" src="f.jpg" sizes="auto" srcset="c200.jpg 200w, c400.jpg 400w, c800.jpg 800w, c1200.jpg 1200w">"#;
        // The element is 150 css px wide: at 2.625x that is 394 px.
        assert_eq!(pick(page, PHONE, 2.625, Some(150.0)).url, "c400.jpg");
        // Wide element: 412 css px.
        assert_eq!(pick(page, PHONE, 2.625, Some(412.0)).url, "c1200.jpg");
        // Layout not known yet: the viewport width.
        assert_eq!(pick(page, PHONE, 2.625, None).url, "c1200.jpg");
        let tagged = r#"<img src="f.jpg" sizes="auto, 100vw" srcset="c200.jpg 200w, c400.jpg 400w, c800.jpg 800w, c1200.jpg 1200w">"#;
        assert_eq!(pick(tagged, PHONE, 2.0, Some(150.0)).url, "c400.jpg");
    }

    #[test]
    fn display_hint_reduces_at_decode_time() {
        let mut buf = image::RgbaImage::new(1024, 768);
        for (i, p) in buf.pixels_mut().enumerate() {
            *p = image::Rgba([(i % 251) as u8, (i % 13) as u8, 7, 255]);
        }
        let mut bytes = Vec::new();
        buf.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        let img = || Image::decode(&bytes).unwrap().with_source(&bytes);
        // Known width only (an image without height yet): 300 device px.
        let small = display_hint(img(), 300.0, 0.0);
        assert_eq!((small.width, small.height, small.natural_width, small.natural_height), (512, 384, 1024, 768));
        assert!(small.is_variant());
        // Shown nearly at full size, or size unknown: untouched.
        assert_eq!(display_hint(img(), 900.0, 700.0).width, 1024);
        assert_eq!(display_hint(img(), 0.0, 0.0).width, 1024);
    }
}
