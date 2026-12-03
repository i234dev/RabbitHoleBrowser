//! A from-scratch SVG renderer for RabbitHole.
//!
//! Supports the SVG 1.1 / SVG 2 subset used by icons, logos and charts:
//! structure (`svg`, `g`, `defs`, `symbol`, `use`, `switch`, `a`), shapes,
//! `text`/`tspan`, embedded `image` data URLs, presentation attributes +
//! CSS (inline, internal `<style>`, page cascade), gradients, clip paths,
//! opacity, transforms, `viewBox`/`preserveAspectRatio`.

mod color;
pub mod filter;
mod hit;
mod paint;
mod parse;
mod style;
pub use style::tokens_to_string;
mod text;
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
    fn filter(&self, url: &str) -> Option<(Arc<filter::FilterDef>, Arc<SvgTree>)>;
    fn local_filter_id(&self, url: &str) -> Option<String>;
}

/// A parsed, renderable SVG document.
pub struct SvgTree {
    built: Built,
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
        // Drop the XML prolog / DOCTYPE; the HTML parser treats the rest as
        // foreign content once the <svg> element starts.
        let start = xml.find("<svg").or_else(|| xml.find("<SVG"))?;
        let body = &xml[start..];
        let doc = rabbithole_html::parse(&format!("<!doctype html><html><body>{body}</body></html>"));
        let root = doc.find_element("svg")?;
        let view = fragment.filter(|f| !f.is_empty()).and_then(|f| {
            doc.descendants(root).into_iter().find(|&n| doc.is_element(n, "view") && doc.attr(n, "id") == Some(f))
        });
        let view_box = view.and_then(|v| doc.attr(v, "viewBox").or_else(|| doc.attr(v, "viewbox"))).and_then(units::parse_viewbox);
        let view_par = view.and_then(|v| doc.attr(v, "preserveAspectRatio").or_else(|| doc.attr(v, "preserveaspectratio")).map(|p| units::parse_aspect_ratio(Some(p))));
        let mut built = parse::build_in(&doc, root, &|_, _| None, viewport.or(view_box.map(|v| (v.w, v.h))), resources)?;
        if let Some(vb) = view_box {
            built.viewbox = Some(vb);
        }
        if let Some(par) = view_par {
            built.par = par;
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
        parse::build_in(doc, root, style_of, viewport, resources).map(|built| SvgTree { built })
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
        let (iw, ih, vb) = self.intrinsic_size();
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

    /// Number of renderable nodes (diagnostics).
    pub fn node_count(&self) -> usize {
        self.built.nodes.len()
    }

    /// The outline of the `<clipPath>` with this `id` (for `clip-path:
    /// url(#id)` on CSS boxes) and its clip rule.
    ///
    /// `bbox` is the referencing box: `objectBoundingBox` units map onto
    /// it and user units start at its origin.
    /// `transform` (CSS `transform` of the `<clipPath>`) replaces its
    /// `transform` attribute.
    pub fn clip_outline(&self, id: &str, bbox: Rect, transform: Option<rabbithole_gfx::Matrix>) -> Option<(Vec<rabbithole_gfx::PathSeg>, rabbithole_gfx::FillRule)> {
        let (path, rule, units_bbox) = paint::clip_outline(&self.built, id, transform)?;
        let m = if units_bbox { [bbox.w, 0.0, 0.0, bbox.h, bbox.x, bbox.y] } else { [1.0, 0.0, 0.0, 1.0, bbox.x, bbox.y] };
        Some((paint::transform_path(&path, &m), rule))
    }

    /// Does any element use the `filter` or `mask` property?
    pub fn has_filters(&self) -> bool {
        self.built.nodes.iter().any(|n| n.spec.mask.is_some() || n.spec.filter.as_ref().is_some_and(|f| !f.is_empty()))
    }

    /// The `<filter>` named by the fragment of an SVG `data:` URL, with
    /// the document holding it.
    pub fn data_url_filter(url: &str) -> Option<(std::sync::Arc<filter::FilterDef>, std::sync::Arc<SvgTree>)> {
        let (doc_url, frag) = url.rsplit_once('#')?;
        let (meta, bytes) = parse::data_url_bytes(doc_url)?;
        if !meta.contains("svg") {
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
        self.render_mode(canvas, fonts, dest, false);
    }

    /// Draw as an image whose concrete size is `dest` (SVG as a CSS image:
    /// the size replaces `width`/`height`, so `dest` is the viewport and
    /// content without a `viewBox` is not scaled).
    pub fn render_viewport(&self, canvas: &mut Canvas, fonts: &FontContext, dest: Rect) {
        self.render_mode(canvas, fonts, dest, true);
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

    fn render_mode(&self, canvas: &mut Canvas, fonts: &FontContext, dest: Rect, viewport: bool) {
        let Some((m, (vw, vh))) = self.root_space(dest, viewport) else { return };
        let b = &self.built;
        if !b.overflow_visible {
            canvas.push_clip(dest);
        }
        if let Some(bg) = b.background {
            canvas.fill_rect(dest, bg);
        }
        canvas.push_transform(m);
        {
            let mut painter = paint::Painter::new(b, canvas, fonts, (vw, vh));
            painter.paint_root();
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
            self.render_mode(&mut c, fonts, Rect::new(0.0, 0.0, vw, vh), true);
            c.data
        };
        let black = render(Color::BLACK);
        let white = render(Color::WHITE);
        filter::css::from_black_white(&black, &white, pw, ph)
    }

    /// Rasterize to an RGBA image with a transparent background.
    pub fn rasterize(&self, fonts: &FontContext, width: u32, height: u32) -> Image {
        self.rasterize_mode(fonts, width, height, None)
    }

    /// Rasterize as an image of concrete size `width`×`height` (see
    /// [`SvgTree::render_viewport`]).
    /// `scale` maps the CSS size to the pixel size.
    pub fn rasterize_viewport(&self, fonts: &FontContext, width: f32, height: f32, scale: f32) -> Image {
        let pw = (width * scale).round().max(1.0) as u32;
        let ph = (height * scale).round().max(1.0) as u32;
        self.rasterize_mode(fonts, pw, ph, Some((width, height)))
    }

    /// `viewport`: render as an image of that CSS size scaled to the pixels.
    fn rasterize_mode(&self, fonts: &FontContext, width: u32, height: u32, viewport: Option<(f32, f32)>) -> Image {
        let width = width.max(1);
        let height = height.max(1);
        let dest = Rect::new(0.0, 0.0, width as f32, height as f32);
        let mut on_black = Canvas::new(width, height);
        on_black.clear(Color::BLACK);
        match viewport {
            Some((vw, vh)) => {
                on_black.push_transform([width as f32 / vw.max(1e-3), 0.0, 0.0, height as f32 / vh.max(1e-3), 0.0, 0.0]);
                self.render_mode(&mut on_black, fonts, Rect::new(0.0, 0.0, vw, vh), true);
                on_black.pop_transform();
            }
            None => self.render_mode(&mut on_black, fonts, dest, false),
        }
        let mut on_white = Canvas::new(width, height);
        on_white.clear(Color::WHITE);
        match viewport {
            Some((vw, vh)) => {
                on_white.push_transform([width as f32 / vw.max(1e-3), 0.0, 0.0, height as f32 / vh.max(1e-3), 0.0, 0.0]);
                self.render_mode(&mut on_white, fonts, Rect::new(0.0, 0.0, vw, vh), true);
                on_white.pop_transform();
            }
            None => self.render_mode(&mut on_white, fonts, dest, false),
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
