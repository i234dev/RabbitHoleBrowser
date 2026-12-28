//! A from-scratch SVG renderer for RabbitHole.
//!
//! Supports the SVG 1.1 / SVG 2 subset used by icons, logos and charts:
//! structure (`svg`, `g`, `defs`, `symbol`, `use`, `switch`, `a`), shapes,
//! `text`/`tspan`, embedded `image` data URLs, presentation attributes +
//! CSS (inline, internal `<style>`, page cascade), gradients, markers, clip paths,
//! opacity, transforms, `viewBox`/`preserveAspectRatio`.

mod clip;
mod color;
pub mod filter;
mod hit;
mod marker;
mod measure;
mod paint;
mod parse;
mod style;
pub use parse::{data_image_size, element_viewport};
pub use style::tokens_to_string;
mod text;
mod text_path;
mod units;

pub use color::{named_color, parse_color, ColorSpec};
pub use units::{parse_transform as parse_transform_attribute, ViewBox};

use parse::Built;
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::{Canvas, Color, FontContext, Image, Rect};
use std::sync::Arc;

/// Document-scoped resource resolution for SVG filters. Standalone image
/// decoding can omit it, so it never implicitly starts network requests.
pub trait FilterResources {
    fn image(&self, url: &str) -> Option<filter::FilterImage>;
    fn filter(&self, url: &rabbithole_style::ImageUrl) -> Option<(Arc<filter::FilterDef>, Arc<SvgTree>)>;
    /// Data URLs have no network response. Let the embedding engine
    /// verify their bytes before parsing the SVG.
    fn integrity_matches(&self, _metadata: &str, _body: &[u8]) -> bool { false }
    fn local_filter_id(&self, url: &str) -> Option<String>;
    /// The document a `<use>` names in another file, once it is loaded.
    fn used_document(&self, _url: &str) -> Option<Arc<SvgTree>> {
        None
    }
}

/// Decode a URL fragment once, preserving literal plus signs and malformed
/// percent escapes. Most local references can borrow the original string.
fn percent_decode(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('%') { return std::borrow::Cow::Borrowed(s); }
    let decoded = String::from_utf8(parse::percent_decode(s))
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    std::borrow::Cow::Owned(decoded)
}

/// The region (image px) of a spatial media fragment `xywh=[pixel:|percent:]x,y,w,h`,
/// clamped to the image; `None` when invalid.
fn media_fragment(built: &parse::Built, spec: &str) -> Option<Rect> {
    let (percent, list) = match spec.split_once(':') {
        Some(("pixel", l)) => (false, l),
        Some(("percent", l)) => (true, l),
        Some(_) => return None,
        None => (false, spec),
    };
    // (Pixels are integers; percentages may have decimals.)
    let n: Vec<f32> = list.split(',').map(|v| {
        let v = v.trim();
        if !percent && !v.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        v.parse::<f32>().ok().filter(|v| *v >= 0.0)
    }).collect::<Option<_>>()?;
    let [x, y, w, h] = n[..] else { return None };
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let (iw, ih) = match (built.width, built.height, built.viewbox) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(vb)) => (w, w * vb.h / vb.w),
        (None, Some(h), Some(vb)) => (h * vb.w / vb.h, h),
        (None, None, Some(vb)) => (vb.w, vb.h),
        _ => (built.width.unwrap_or(300.0), built.height.unwrap_or(150.0)),
    };
    let r = if percent { Rect::new(x / 100.0 * iw, y / 100.0 * ih, w / 100.0 * iw, h / 100.0 * ih) } else { Rect::new(x, y, w, h) };
    // (Clamped to the image.)
    let x0 = r.x.min(iw);
    let y0 = r.y.min(ih);
    let r = Rect::new(x0, y0, (r.x + r.w).min(iw) - x0, (r.y + r.h).min(ih) - y0);
    (r.w > 0.0 && r.h > 0.0).then_some(r)
}

fn read_document(xml: &str) -> Option<(Document, NodeId)> {
    // Drop the XML prolog / DOCTYPE; the HTML parser treats the rest as
    // foreign content once the <svg> element starts.
    let start = xml.find("<svg").or_else(|| xml.find("<SVG"))?;
    let body = &xml[start..];
    let doc = rabbithole_html::parse(&format!("<!doctype html><html><body>{body}</body></html>"));
    let root = doc.find_element("svg")?;
    Some((doc, root))
}

/// The used size of a replaced image. A fallback size alone does not
/// supply an intrinsic ratio when only one CSS dimension is definite.
fn resolved_size((iw, ih, vb): (Option<f32>, Option<f32>, Option<ViewBox>),
    width: Option<f32>, height: Option<f32>) -> (f32, f32)
{
    let ratio = match (iw, ih) {
        (Some(w), Some(h)) if h > 0.0 => Some(w / h),
        _ => vb.map(|v| v.w / v.h),
    };
    match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, match ratio {
            Some(r) if r > 0.0 => w / r,
            _ => ih.unwrap_or(150.0),
        }),
        (None, Some(h)) => (match ratio {
            Some(r) => h * r,
            None => iw.unwrap_or(300.0),
        }, h),
        (None, None) => match (iw, ih) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, ratio.map(|r| w / r).unwrap_or(150.0)),
            (None, Some(h)) => (ratio.map(|r| h * r).unwrap_or(300.0), h),
            (None, None) => match ratio {
                Some(r) if r > 0.0 => (300.0, 300.0 / r),
                _ => (300.0, 150.0),
            },
        },
    }
}

/// Paint from the highlight on a single text node. A missing range
/// covers the whole node. Partial ranges are UTF-16 DOM offsets.
#[derive(Clone, Copy, PartialEq)]
pub struct SelectedText {
    pub fill: Option<Color>,
    pub stroke: Option<Color>,
    pub stroke_width: Option<rabbithole_style::Length>,
    pub range: Option<(u32, u32)>,
}

/// Map a boundary text node's UTF-16 offsets to its displayed chunks.
/// The caller can share the whitespace and case mapping with HTML.
pub type SelectionOffsets<'a> = dyn Fn(NodeId, &[&str], (u32, u32)) -> Vec<Option<std::ops::Range<usize>>> + 'a;

pub struct TextSelection<'a> {
    pub sources: &'a std::collections::HashMap<NodeId, SelectedText>,
    pub offsets: &'a SelectionOffsets<'a>,
}

/// A parsed, renderable SVG document.
pub struct SvgTree {
    built: Built,
}

impl SvgTree {
    pub(crate) fn built(&self) -> &Built {
        &self.built
    }

    /// The ids whose elements may lie outside the drawing (`<use
    /// href="#icon">` of a sprite), whether the document has them or not.
    pub fn outside_uses(&self) -> &[String] {
        &self.built.outside_uses
    }
}

impl std::fmt::Debug for SvgTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SvgTree")
            .field("nodes", &self.built.nodes.len())
            .field("width", &self.built.width)
            .field("height", &self.built.height)
            .field("viewbox", &self.built.viewbox)
            .finish()
    }
}

impl SvgTree {
    /// Parse a standalone SVG document (XML text).
    pub fn parse(xml: &str) -> Option<SvgTree> {
        Self::parse_in(xml, None)
    }

    /// Parse a standalone SVG document shown as an image of concrete size
    /// `viewport` (percentages resolve against it when there is no viewBox).
    pub fn parse_in(xml: &str, viewport: Option<(f32, f32)>) -> Option<SvgTree> {
        Self::parse_view(xml, viewport, None)
    }

    /// Like [`SvgTree::parse_in`], showing the `<view>` element whose id is
    /// `fragment` (SVG 2 §8.11: its viewBox / preserveAspectRatio replace
    /// the root's).
    pub fn parse_view(xml: &str, viewport: Option<(f32, f32)>, fragment: Option<&str>) -> Option<SvgTree> {
        Self::parse_view_with_resources(xml, viewport, fragment, None)
    }

    pub fn parse_view_with_resources(xml: &str, viewport: Option<(f32, f32)>, fragment: Option<&str>, resources: Option<&dyn FilterResources>) -> Option<SvgTree> {
        let (doc, root) = read_document(xml)?;
        // `#id` of a <view>, `#svgView(...)` or a media fragment
        // `#xywh=...` (other `&` parts, such as `t=`, are ignored).
        let fragment = fragment.map(percent_decode).filter(|f| !f.is_empty());
        let spec = fragment.as_deref().map(|f| f.split('&').next().unwrap_or(""));
        // (An svgView() may only be followed by a time segment; with a
        // spatial one the whole fragment is ignored.)
        let parts: Vec<&str> = fragment.as_deref().map(|f| f.split('&').collect()).unwrap_or_default();
        let ignored = spec.is_some_and(|f| f.starts_with("svgView(")) && parts[1..].iter().any(|p| !p.starts_with("t="));
        let spec = spec.filter(|_| !ignored);
        let svg_view = spec.and_then(|f| f.strip_prefix("svgView(")).and_then(|f| f.strip_suffix(')'));
        let xywh = if ignored { None } else { parts.iter().find_map(|p| p.strip_prefix("xywh=")) };
        let view = spec.filter(|_| svg_view.is_none()).and_then(|f| {
            doc.descendants(root).into_iter().find(|&n| doc.is_element(n, "view") && doc.attr(n, "id") == Some(f))
        });
        let mut view_box = view.and_then(|v| doc.attr(v, "viewBox").or_else(|| doc.attr(v, "viewbox"))).and_then(units::parse_viewbox);
        let mut view_par = view.and_then(|v| doc.attr(v, "preserveAspectRatio").or_else(|| doc.attr(v, "preserveaspectratio")).map(|p| units::parse_aspect_ratio(Some(p))));
        let mut view_transform = None;
        if let Some(params) = svg_view {
            for part in params.split(';') {
                let part = part.trim();
                let Some((name, rest)) = part.split_once('(') else { continue };
                let arg = rest.strip_suffix(')').unwrap_or(rest).trim();
                match name.trim() {
                    "viewBox" => {
                        if let Some(vb) = units::parse_viewbox(arg) {
                            view_box = Some(vb);
                        }
                    }
                    "preserveAspectRatio" => view_par = Some(units::parse_aspect_ratio(Some(arg))),
                    "transform" => view_transform = Some(units::parse_transform(arg)),
                    _ => {}
                }
            }
        }
        let selected = view_box.filter(|v| !v.is_empty());
        let mut built = parse::build_in(&doc, root, None, &|_, _| None, viewport.or(selected.map(|v| (v.w, v.h))), resources)?;
        if let Some(vb) = view_box {
            built.zero_viewbox = vb.is_empty();
            built.viewbox = selected;
        }
        if let Some(par) = view_par {
            built.par = par;
        }
        built.view_transform = view_transform;
        if let Some(region) = xywh.and_then(|x| media_fragment(&built, x)) {
            // The image is the region: its natural size, and the part of
            // the user space it shows.
            let (iw, ih) = (built.width.unwrap_or(300.0), built.height.unwrap_or(150.0));
            let vb = built.viewbox.unwrap_or(units::ViewBox { x: 0.0, y: 0.0, w: iw, h: ih });
            let (sx, sy) = (vb.w / iw, vb.h / ih);
            built.viewbox = Some(units::ViewBox { x: vb.x + region.x * sx, y: vb.y + region.y * sy, w: region.w * sx, h: region.h * sy });
            built.width = Some(region.w);
            built.height = Some(region.h);
        }
        built.background = parse::root_background(&doc, root);
        Some(SvgTree { built })
    }

    /// Build from an `<svg>` element already in a DOM (inline SVG).
    pub fn from_dom(doc: &Document, root: NodeId, style_of: &dyn Fn(NodeId, &str) -> Option<String>) -> Option<SvgTree> {
        parse::build(doc, root, style_of).map(|built| SvgTree { built })
    }

    /// Like [`SvgTree::from_dom`] for an `<svg>` laid out at `viewport`
    /// (its CSS size): percentages resolve against it when there is no
    /// `viewBox` or width / height attributes.
    pub fn from_dom_in(doc: &Document, root: NodeId, style_of: &dyn Fn(NodeId, &str) -> Option<String>, viewport: (f32, f32)) -> Option<SvgTree> {
        Self::from_dom_with_resources(doc, root, style_of, Some(viewport), None)
    }

    pub fn from_dom_with_resources(doc: &Document, root: NodeId, style_of: &dyn Fn(NodeId, &str) -> Option<String>, viewport: Option<(f32, f32)>, resources: Option<&dyn FilterResources>) -> Option<SvgTree> {
        parse::build_in(doc, root, None, style_of, viewport, resources).map(|built| SvgTree { built })
    }

    /// Inline SVG with a page cascade. Keep typed lengths until the
    /// nearest viewport, including the base for comparisons, is known.
    pub fn from_styled_dom(
        doc: &Document, root: NodeId, styles: &rabbithole_style::StyledTree,
        style_of: &dyn Fn(NodeId, &str) -> Option<String>,
        viewport: Option<(f32, f32)>, resources: Option<&dyn FilterResources>,
    ) -> Option<SvgTree> {
        parse::build_in(doc, root, Some(styles), style_of, viewport, resources).map(|built| SvgTree { built })
    }

    /// A non-scaling stroke needs the CSS viewport even with a viewBox.
    pub fn has_non_scaling_stroke(&self) -> bool {
        self.built.nodes.iter().any(|n| n.spec.non_scaling_stroke == Some(true))
    }

    /// Do percentages depend on the size the SVG is laid out at (no
    /// `viewBox`, not both width and height attributes)?
    pub fn viewport_dependent(&self) -> bool {
        self.built.viewbox.is_none() && (self.built.width.is_none() || self.built.height.is_none())
    }

    /// `width`/`height` attributes in px (percentages → None) and `viewBox`.
    pub fn intrinsic_size(&self) -> (Option<f32>, Option<f32>, Option<ViewBox>) {
        (self.built.width, self.built.height, self.built.viewbox)
    }

    /// Whether the root's `width` / `height` attributes are zero (natural
    /// dimensions of zero, which [`Self::intrinsic_size`] leaves out).
    pub fn zero_size(&self) -> (bool, bool) {
        self.built.zero_size
    }

    /// Size to use when laid out with the given available dimensions (CSS
    /// replaced-element sizing using the intrinsic ratio from `viewBox`).
    pub fn resolve_size(&self, width: Option<f32>, height: Option<f32>) -> (f32, f32) {
        resolved_size(self.intrinsic_size(), width, height)
    }

    /// The used geometry of an inline image already decoded for paint.
    pub fn image_size(&self, node: NodeId) -> Option<(f32, f32)> {
        let n = self.built.nodes.iter().find(|n| n.dom == Some(node))?;
        let parse::Kind::Image { rect, .. } = &n.kind else { return None };
        Some((rect.w, rect.h))
    }

    /// Number of renderable nodes (diagnostics).
    pub fn node_count(&self) -> usize {
        self.built.nodes.len()
    }

    /// The clip of a CSS box referencing an SVG clipPath. Coordinates
    /// start at the box origin and objectBoundingBox uses its dimensions.
    pub fn clip_for_box(
        &self,
        fonts: &FontContext,
        id: &str,
        bbox: Rect,
        zoom: f32,
        viewport: (f32, f32),
        transform: Option<rabbithole_gfx::Matrix>,
    ) -> Option<rabbithole_gfx::raster::ClipShape<'static>> {
        clip::for_box(&self.built, fonts, id, bbox, zoom, viewport, transform)
    }

    /// Does any element use the `filter` or `mask` property?
    pub fn has_filters(&self) -> bool {
        self.built.nodes.iter().any(|n| n.spec.mask.is_some() || n.spec.filter.as_ref().is_some_and(|f| !f.is_empty()))
    }

    /// The `<filter>` named by the fragment of an SVG `data:` URL, with
    /// the document holding it.
    pub fn data_url_filter(url: &str) -> Option<(Arc<filter::FilterDef>, Arc<SvgTree>)> {
        Self::data_url_filter_if(url, |_| true)
    }

    pub fn data_filter(url: &rabbithole_style::ImageUrl, resources: Option<&dyn FilterResources>) -> Option<(Arc<filter::FilterDef>, Arc<SvgTree>)> {
        let metadata = url.options().and_then(|o| o.modifiers.integrity.as_deref());
        Self::data_url_filter_if(url, |body| metadata.is_none_or(|m| resources.is_some_and(|r| r.integrity_matches(m, body))))
    }

    fn data_url_filter_if(url: &str, allowed: impl FnOnce(&[u8]) -> bool) -> Option<(Arc<filter::FilterDef>, Arc<SvgTree>)> {
        let (doc_url, frag) = url.rsplit_once('#')?;
        let (meta, bytes) = parse::data_url_bytes(doc_url)?;
        if !meta.contains("svg") || !allowed(&bytes) {
            return None;
        }
        let tree = SvgTree::parse(&String::from_utf8_lossy(&bytes))?;
        let def = tree.filter(frag)?;
        Some((def, std::sync::Arc::new(tree)))
    }

    /// The `<filter>` element with this `id` (for `filter: url(#id)` on
    /// CSS boxes).
    pub fn filter(&self, id: &str) -> Option<std::sync::Arc<filter::FilterDef>> {
        self.built.filters.get(id).cloned()
    }

    /// An imported filter owns its source tree for local feImage references.
    pub fn imported_filter(self: &Arc<Self>, id: &str) -> Option<Arc<filter::FilterDef>> {
        let mut filter = (*self.filter(id)?).clone();
        filter.source = Some(filter::SvgRef(self.clone()));
        Some(Arc::new(filter))
    }

    /// Render the element `id` through `m` into a transparent `w`×`h`
    /// buffer (feImage references).
    pub fn render_element(&self, fonts: &FontContext, id: &str, m: &rabbithole_gfx::Matrix, w: usize, h: usize) -> Option<filter::Pixels> {
        let vp = match self.built.viewbox {
            Some(v) => (v.w, v.h),
            None => (self.built.width.unwrap_or(300.0), self.built.height.unwrap_or(150.0)),
        };
        paint::render_element(&self.built, fonts, vp, id, m, w, h)
    }

    /// The `<mask>` `id` for a CSS box `bbox` (`mask-image: url(#id)`),
    /// as an RGBA image of `scale` pixels per CSS px whose luminance ×
    /// alpha is the mask.
    pub fn render_mask(&self, fonts: &FontContext, id: &str, bbox: Rect, scale: f32) -> Option<Image> {
        let px = paint::render_mask(&self.built, fonts, id, bbox, scale)?;
        Some(Image::new(px.w as u32, px.h as u32, filter::css::to_rgba(&px)))
    }

    /// Draw into `canvas` filling `dest` (applies viewBox + preserveAspectRatio).
    pub fn render(&self, canvas: &mut Canvas, fonts: &FontContext, dest: Rect) {
        self.render_mode(canvas, fonts, dest, false, None);
    }

    /// Draw as an image whose concrete size is `dest` (SVG as a CSS image:
    /// the size replaces `width`/`height`, so `dest` is the viewport and
    /// content without a `viewBox` is not scaled).
    pub fn render_viewport(&self, canvas: &mut Canvas, fonts: &FontContext, dest: Rect) {
        self.render_mode(canvas, fonts, dest, true, None);
    }

    /// The user space of the root drawn into `dest` (see
    /// [`SvgTree::render`], [`SvgTree::render_viewport`]): the matrix to
    /// `dest`'s space and the viewport size in user units. `None` when
    /// nothing renders.
    fn root_space(&self, dest: Rect, viewport: bool) -> Option<(rabbithole_gfx::Matrix, (f32, f32))> {
        // A zero-sized `viewBox` disables rendering (SVG 2 §8.7).
        if dest.w <= 0.0 || dest.h <= 0.0 || self.built.zero_viewbox {
            return None;
        }
        let b = &self.built;
        // As an image, an SVG with a width and height but no viewBox scales
        // as if it had `viewBox="0 0 width height"` (SVG integration).
        let synthesized = match (viewport, b.viewbox, b.width, b.height) {
            (true, None, Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(units::ViewBox { x: 0.0, y: 0.0, w, h }),
            _ => None,
        };
        let viewbox = b.viewbox.or(synthesized);
        let size = match viewbox {
            Some(v) => (v.w, v.h),
            None if viewport => (dest.w, dest.h),
            None => (b.width.unwrap_or(dest.w), b.height.unwrap_or(dest.h)),
        };
        let m = match viewbox {
            Some(vb) => units::viewbox_transform(vb, dest, b.par),
            None if viewport => [1.0, 0.0, 0.0, 1.0, dest.x, dest.y],
            None => {
                // No viewBox: user units are px; scale the intrinsic size to dest.
                let sx = if let Some(w) = b.width { dest.w / w } else { 1.0 };
                let sy = if let Some(h) = b.height { dest.h / h } else { 1.0 };
                [sx, 0.0, 0.0, sy, dest.x, dest.y]
            }
        };
        Some((m, size))
    }

    /// The elements whose painted area (as `pointer-events` selects it)
    /// is under point `(x, y)`, topmost first, for the tree drawn into
    /// `dest` (`as_image`: as by [`SvgTree::render_viewport`]). Elements
    /// in `<use>` shadow trees hit as their `<use>`.
    pub fn hit_test(&self, fonts: &FontContext, dest: Rect, as_image: bool, x: f32, y: f32) -> Vec<NodeId> {
        let Some((m, size)) = self.root_space(dest, as_image) else { return Vec::new() };
        if !self.built.overflow_visible && !dest.contains(x, y) {
            return Vec::new();
        }
        hit::hit_test(&self.built, fonts, m, size, (x, y))
    }

    fn render_mode(&self, canvas: &mut Canvas, fonts: &FontContext, dest: Rect, viewport: bool,
        selection: Option<&TextSelection<'_>>) {
        let Some((m, (vw, vh))) = self.root_space(dest, viewport) else { return };
        let b = &self.built;
        if !b.overflow_visible {
            canvas.push_clip(dest);
        }
        if let Some(bg) = b.background {
            canvas.fill_rect(dest, bg);
        }
        // The outermost SVG viewport is the host coordinate space of
        // non-scaling strokes. Keep CSS and raster scaling outside it.
        let host = canvas.surface_transform();
        canvas.push_transform(m);
        if let Some(t) = b.view_transform {
            canvas.push_transform(t);
        }
        {
            let mut painter = paint::Painter::new(b, canvas, fonts, (vw, vh), host);
            painter.selection = selection;
            painter.paint_root();
        }
        if b.view_transform.is_some() {
            canvas.pop_transform();
        }
        canvas.pop_transform();
        if !b.overflow_visible {
            canvas.pop_clip();
        }
    }

    /// Rasterize the image of concrete size `vw`×`vh` (user units of the
    /// referencing content) seen through `m` (image space → pixels) into a
    /// transparent `pw`×`ph` buffer.
    pub(crate) fn rasterize_stretched(&self, fonts: &FontContext, vw: f32, vh: f32, m: rabbithole_gfx::Matrix, pw: usize, ph: usize) -> filter::Pixels {
        let render = |bg: Color| {
            let mut c = Canvas::new(pw as u32, ph as u32);
            c.clear(bg);
            c.push_transform(m);
            self.render_mode(&mut c, fonts, Rect::new(0.0, 0.0, vw, vh), true, None);
            c.data
        };
        let black = render(Color::BLACK);
        let white = render(Color::WHITE);
        filter::css::from_black_white(&black, &white, pw, ph)
    }

    /// Rasterize to an RGBA image with a transparent background.
    pub fn rasterize(&self, fonts: &FontContext, width: u32, height: u32) -> Image {
        self.rasterize_with_selection(fonts, width, height, None, None)
    }

    /// Rasterize as an image of concrete size `width`×`height` (see
    /// [`SvgTree::render_viewport`]).
    /// `scale` maps the CSS size to the pixel size.
    pub fn rasterize_viewport(&self, fonts: &FontContext, width: f32, height: f32, scale: f32) -> Image {
        let pw = (width * scale).round().max(1.0) as u32;
        let ph = (height * scale).round().max(1.0) as u32;
        self.rasterize_with_selection(fonts, pw, ph, Some((width, height)), None)
    }

    /// Rasterize as an image of the CSS size `width`×`height` into exactly
    /// `pw`×`ph` pixels (each axis scaled on its own).
    pub fn rasterize_viewport_px(&self, fonts: &FontContext, width: f32, height: f32, pw: u32, ph: u32) -> Image {
        self.rasterize_with_selection(fonts, pw, ph, Some((width, height)), None)
    }

    /// `viewport`: render as an image of that CSS size scaled to the pixels.
    /// The optional selection affects paint only, never layout or hit testing.
    pub fn rasterize_with_selection(&self, fonts: &FontContext, width: u32, height: u32,
        viewport: Option<(f32, f32)>, selection: Option<&TextSelection<'_>>) -> Image {
        let width = width.max(1);
        let height = height.max(1);
        let dest = Rect::new(0.0, 0.0, width as f32, height as f32);
        let mut on_black = Canvas::new(width, height);
        on_black.clear(Color::BLACK);
        match viewport {
            Some((vw, vh)) => {
                on_black.push_transform([width as f32 / vw.max(1e-3), 0.0, 0.0, height as f32 / vh.max(1e-3), 0.0, 0.0]);
                self.render_mode(&mut on_black, fonts, Rect::new(0.0, 0.0, vw, vh), true, selection);
                on_black.pop_transform();
            }
            None => self.render_mode(&mut on_black, fonts, dest, false, selection),
        }
        let mut on_white = Canvas::new(width, height);
        on_white.clear(Color::WHITE);
        match viewport {
            Some((vw, vh)) => {
                on_white.push_transform([width as f32 / vw.max(1e-3), 0.0, 0.0, height as f32 / vh.max(1e-3), 0.0, 0.0]);
                self.render_mode(&mut on_white, fonts, Rect::new(0.0, 0.0, vw, vh), true, selection);
                on_white.pop_transform();
            }
            None => self.render_mode(&mut on_white, fonts, dest, false, selection),
        }
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for (pb, pw) in on_black.data.iter().zip(on_white.data.iter()) {
            let (rb, gb, bb) = ((pb >> 16) & 0xff, (pb >> 8) & 0xff, pb & 0xff);
            let (rw, gw, bw) = ((pw >> 16) & 0xff, (pw >> 8) & 0xff, pw & 0xff);
            // alpha = 1 - (white - black) / 255, averaged over channels.
            let diff = (rw as i32 - rb as i32) + (gw as i32 - gb as i32) + (bw as i32 - bb as i32);
            let alpha = (255 - (diff / 3).clamp(0, 255)) as u32;
            if alpha == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            // Un-premultiply the black-background sample.
            let un = |c: u32| ((c * 255 + alpha / 2) / alpha).min(255) as u8;
            rgba.extend_from_slice(&[un(rb), un(gb), un(bb), alpha as u8]);
        }
        Image::new(width, height, rgba)
    }
}

#[cfg(test)]
mod tests;
