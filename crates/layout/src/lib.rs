//! Layout and painting: builds a box tree from the styled DOM, runs block /
//! inline / simple flex layout, produces a display list and rasterizes it
//! onto a `Canvas`.

pub mod display_list;
pub mod view_transition;
pub mod button_hit;
pub mod paint;
pub mod tree;
pub mod selection;

mod anchor;

/// What precedes the URL in the key of a CSS mask image in the map of CSS
/// images: it is asked for with CORS, unlike a background of the same URL.
pub const MASK_IMAGE_KEY_PREFIX: &str = " ";
mod background;
mod border_image;
mod block;
mod box_index;
mod motion;
mod build;
pub mod carousel;
pub mod clip_path;
mod counters;
mod damage;
pub mod item_index;
mod flex;
mod first_letter;
mod float;
mod frameset;
mod gap_rules;
mod grid;
mod incremental;
mod ellipsis;
mod inline;
mod intrinsic;
mod table;
mod scroll_anchor;
mod scrollbars;
mod spacing;
mod text;
mod text_autosizing;
mod linebreak;
mod multicol;
mod widgets;
mod wm;
mod filter;
mod paint3d;
pub use paint::{filters_painted, painting_twice};
pub use paint3d::{planes_painted, project_rect};
mod bidi;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_flexgrid;
#[cfg(test)]
mod tests_css21;
#[cfg(test)]
mod tests_text;
#[cfg(test)]
mod tests_wm;
#[cfg(test)]
mod tests_multicol;
#[cfg(test)]
mod tests_overflow;

pub use damage::{item_bounds as display_item_bounds, anim_key, AnimSpace, AnimTable, AnimUse, diagnose as display_list_damage_diag, damage as display_list_damage, items_damage, hold_groups_moved, run_bounds as items_bounds, picture_damage as picture_display_list_damage, video_damage as video_display_list_damage, video_items_damage, merge_rects as merge_damage, with_damage_window};
pub use incremental::{layout_incremental, take_cache_stats, LayoutDamage};
pub use anchor::AnchorKey;
pub use scroll_anchor::ScrollAnchor;
pub use scrollbars::{classic_scrollbars, set_classic_scrollbars};
pub use item_index::{IndexStats, ItemIndex};
pub use display_list::{AnimatedRun, DisplayItem, DisplayList, Group3d, LayerKind, LayerPlan, ScrollerSpan, StickyPatch, HitEntry, HitList, HitScope, HitScopeNode};
pub use tree::{
    BoxKind, Flow, Formatting, Fragment, FragmentKind, InlineItem, LayoutBox, LayoutTree, LineBox, Marker, Recolor, ScrollInfo,
};

use std::sync::Arc;
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::{Canvas, FontContext, Image};
use rabbithole_style::StyledTree;
use std::collections::HashMap;
use std::rc::Rc;

pub struct LayoutContext<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyledTree,
    pub fonts: &'a FontContext,
    /// Decoded images keyed by the `<img>` node (and by background URL for
    /// elements with background images, via `background_images`).
    pub images: &'a HashMap<NodeId, Arc<Image>>,
    pub background_images: &'a HashMap<String, Arc<Image>>,
    pub viewport_width: f32,
    pub viewport_height: f32,
    /// Scroll offsets of scroll containers (`overflow: auto|scroll`), keyed
    /// by the element node. The engine updates them and re-runs layout.
    pub scroll_offsets: &'a HashMap<NodeId, (f32, f32)>,
    /// Current page scroll position (used for `position: sticky` and
    /// `background-attachment: fixed` at display-list time).
    pub page_scroll: (f32, f32),
}

/// Style of a pseudo-element box (`::before`, `::after`, `::marker`).
pub(crate) fn pseudo_style(styles: &StyledTree, id: NodeId, which: rabbithole_css::PseudoElement) -> Option<Rc<rabbithole_style::ComputedStyle>> {
    styles.pseudo(id, which).cloned()
}

/// Lay out the document into absolute (document-space) coordinates.
/// Does this `<object>` show an HTML document (in a nested browsing
/// context, like an `<iframe>`) rather than an image or its fallback?
pub fn object_shows_document(doc: &rabbithole_dom::Document, n: rabbithole_dom::NodeId) -> bool {
    if !doc.is_element(n, "object") {
        return false;
    }
    let Some(data) = doc.attr(n, "data").map(str::trim).filter(|d| !d.is_empty()) else { return false };
    // (Only documents named by a relative URL, of the page's own site: an
    // object pointing elsewhere keeps its fallback content, which it would
    // show anyway should the load fail.)
    let has_scheme = data.find(':').is_some_and(|i| i > 0 && data[..i].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')));
    if has_scheme || data.starts_with("//") {
        return false;
    }
    match doc.attr(n, "type").map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()) {
        Some(t) => t == "text/html" || t == "application/xhtml+xml",
        None => {
            let path = data.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
            [".html", ".htm", ".xht", ".xhtml"].iter().any(|e| path.ends_with(e))
        }
    }
}

/// An `<object>` naming an SVG (or other XML) document of the page's own
/// site that is rendered as an image (see the image selection): HTML gives
/// it a nested browsing context all the same (an XML MIME type is not
/// displayed as a plain image), which scripts reach through
/// `contentDocument` / `getSVGDocument()`.
pub fn object_has_script_document(doc: &rabbithole_dom::Document, n: rabbithole_dom::NodeId) -> bool {
    if !doc.is_element(n, "object") || object_shows_document(doc, n) {
        return false;
    }
    let Some(data) = doc.attr(n, "data").map(str::trim).filter(|d| !d.is_empty()) else { return false };
    let has_scheme = data.find(':').is_some_and(|i| i > 0 && data[..i].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')));
    if has_scheme || data.starts_with("//") {
        return false;
    }
    match doc.attr(n, "type").map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()) {
        Some(t) => t == "image/svg+xml",
        None => {
            let path = data.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
            [".svg", ".xml"].iter().any(|e| path.ends_with(e))
        }
    }
}

pub fn layout(ctx: &LayoutContext) -> LayoutTree {
    tree::layout_document(ctx)
}

/// Build a display list from a laid out tree.
pub fn build_display_list(tree: &LayoutTree, ctx: &LayoutContext) -> DisplayList {
    display_list::build(tree, ctx, None, None)
}

/// [`build_display_list`] with the highlight pseudo-element styles of the
/// selection and of the custom highlights (see
/// `StyleEngine::highlight_styles`).
pub fn build_display_list_with_highlights(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>) -> DisplayList {
    display_list::build(tree, ctx, highlights, None)
}

/// Build a display list using the enclosing document's SVG filter resources.
pub fn build_display_list_with_resources(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>, resources: &dyn rabbithole_svg::FilterResources) -> DisplayList {
    display_list::build(tree, ctx, highlights, Some(resources))
}

/// [`build_display_list_with_resources`], recording the simple elements of
/// `promoted` in [`DisplayList::animated`] (see [`display_list::build_promoting`]).
pub fn build_display_list_promoting(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>, resources: Option<&dyn rabbithole_svg::FilterResources>, promoted: &std::collections::HashSet<rabbithole_dom::NodeId>) -> DisplayList {
    display_list::build_promoting(tree, ctx, highlights, resources, Some(promoted))
}

/// [`build_display_list_promoting`] while a view transition runs: the page
/// without the elements `vt` hides, then its pseudo-element tree.
pub fn build_display_list_view_transition(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>, resources: Option<&dyn rabbithole_svg::FilterResources>, vt: &view_transition::VtPaint) -> DisplayList {
    display_list::build_with_vt(tree, ctx, highlights, resources, None, Some((vt, view_transition::VtMode::Page)))
}

/// The snapshot of the `::backdrop` of the top-layer element `node`.
pub fn capture_view_transition_backdrop(tree: &LayoutTree, ctx: &LayoutContext, resources: Option<&dyn rabbithole_svg::FilterResources>, node: rabbithole_dom::NodeId) -> Option<view_transition::VtSnapshot> {
    display_list::capture_backdrop_snapshot(tree, ctx, resources, node)
}

/// The snapshot of a view transition's element (see
/// [`display_list::capture_snapshot`]).
pub fn capture_view_transition_snapshot(tree: &LayoutTree, ctx: &LayoutContext, highlights: Option<&rabbithole_style::highlight::PaintHighlights>, resources: Option<&dyn rabbithole_svg::FilterResources>, vt: &view_transition::VtPaint, node: rabbithole_dom::NodeId) -> Option<view_transition::VtSnapshot> {
    display_list::capture_snapshot(tree, ctx, highlights, resources, vt, node)
}

/// Rasterize a display list. `scroll_x/scroll_y` are subtracted from every
/// item, so the canvas shows the viewport starting at that document offset.
pub fn paint(list: &DisplayList, canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32) {
    paint::paint(list, canvas, fonts, scroll_x, scroll_y)
}

/// Rasterize only `region` (device pixels) of a display list.
pub fn paint_region(list: &DisplayList, canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32, region: rabbithole_gfx::Rect) {
    paint::paint_region(list, canvas, fonts, scroll_x, scroll_y, region)
}

/// Rasterize with `position: fixed` content placed at `fixed_origin`
/// (canvas coordinates of the viewport's top-left corner).
pub fn paint_with_fixed_origin(list: &DisplayList, canvas: &mut Canvas, fonts: &FontContext, scroll_x: f32, scroll_y: f32, fixed_origin: (f32, f32)) {
    paint::paint_with_fixed_origin(list, canvas, fonts, scroll_x, scroll_y, fixed_origin)
}

pub use block::scrolling_area;

/// The bounds of a box's subtree for scrollable overflow (margin boxes,
/// lines, transforms; clipped axes cut).
pub fn block_content_bounds(b: &tree::LayoutBox) -> rabbithole_gfx::Rect {
    block::content_bounds(b)
}
