//! Incremental style / layout / display-list pipeline.
//!
//! The DOM records its mutations ([`rabbithole_dom::MutationLog`]); the
//! dynamic selector state lives in `Page::state`. Flushing style turns both
//! into a minimal restyle ([`rabbithole_style::StyleEngine::update`]) and
//! accumulates *layout damage*: the elements whose boxes must be rebuilt.
//! Flushing layout rebuilds only those boxes (clean subtrees are moved over
//! from the previous box tree) and re-lays out only boxes whose inputs
//! changed (clean boxes with the same constraints are translated into
//! place). The display list is rebuilt lazily, only when something paints
//! or hit tests.
//!
//! `RH_VERIFY_INCREMENTAL=1` recomputes everything from scratch after each
//! incremental step and panics on any difference.

use crate::{canvas_background, page_media_env, rasterize_inline_svgs, resolve_url, sheet_has_dynamic_rules, stylesheet_signature, Engine, Page};
use rabbithole_dom::{Document, Mutation, MutationLog, NodeId};
use rabbithole_layout::{LayoutContext, LayoutDamage};
use rabbithole_style::{StyleEngine, StyleOptions};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// What the embedder's canvas holds, as far as damage painting knows.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum CanvasSync {
    /// Unknown: repaint everything.
    #[default]
    Unknown,
    /// The current display list painted at this scroll position.
    Current((f32, f32)),
    /// `painted_dl` painted at this scroll position.
    Stale((f32, f32)),
}

/// Counters for profiling / tests.
#[derive(Debug, Default, Clone)]
pub struct IncrementalStats {
    pub style_full: u64,
    pub style_incremental: u64,
    /// Animated style changes that only repainted (the layout tree took the style in place).
    pub paint_only_patches: u64,
    pub elements_restyled: u64,
    pub layout_full: u64,
    pub layout_incremental: u64,
    pub display_lists: u64,
    /// Full restyles that had to build a style engine because the page
    /// had none (its first pass, or one dropped below).
    pub style_full_no_engine: u64,
    /// Style engines dropped (their next flush restyles everything): a font
    /// selection change, sheets the engine could not patch, a color profile.
    pub engine_drops_fonts: u64,
    pub engine_drops_sheets: u64,
    pub engine_drops_color: u64,
}

/// Incremental pipeline state of one page.
#[derive(Default)]
pub struct IncrementalState {
    style: Option<StyleEngine>,
    /// Some element was styled as a query container: layout measures them
    /// for container queries and `cq*` units.
    pub(crate) has_containers: bool,
    /// Some element is `content-visibility: auto`.
    pub(crate) has_content_auto: bool,
    /// Some element was styled `scroll-initial-target: nearest`.
    pub(crate) has_initial_target: bool,
    /// Revision of this document view and the shared host catalog.
    fonts_seen: Option<(u64, u64)>,
    /// `@font-face` rules seen by the styles (count, hash), to load fonts
    /// for rules added after the page loaded.
    font_faces_seen: Option<u64>,
    /// Web fonts registered in the page's font context.
    web_fonts: HashSet<String>,
    /// Faces registered by `load_added_fonts` (see `face_key`).
    registered_faces: HashSet<String>,
    /// Fonts were added during a style flush: the elements naming them are
    /// restyled before that flush returns (see [`IncrementalState::fonts_added`]).
    fonts_restyle: bool,
    /// Families of `@font-face` rules whose fonts are not loaded (no text
    /// used them yet): a restyled element using one loads them.
    unloaded_families: HashSet<String>,
    uses_unloaded_family: bool,
    known_families: HashSet<String>,
    /// (DOM epoch, visited history size, base URL, `frame_origin`) the `:visited` link set
    /// was computed for.
    pub(crate) visited_key: Option<(u64, usize, String, Option<String>)>,
    /// Base URL and the destination of each link
    /// `href` resolved against it, for the `:visited` link set.
    pub(crate) link_targets: (String, HashMap<String, Option<String>>),
    /// Lay out from scratch next time.
    layout_full: bool,
    /// Elements whose boxes must be rebuilt.
    box_dirty: HashSet<NodeId>,
    /// Layout is out of date.
    layout_dirty: bool,
    /// The display list is out of date.
    pub(crate) dl_dirty: bool,
    /// Rasterized inline `<svg>` roots: rasterized again when their
    /// content changes.
    pub(crate) inline_svgs: HashSet<NodeId>,
    /// The tree each rasterized inline `<svg>` root shows (`true`: drawn
    /// as an image of its laid-out size), for hit testing.
    pub(crate) svg_trees: HashMap<NodeId, crate::present::InlineSvg>,
    /// Only present while author selection ink affects inline SVG text.
    pub(crate) svg_selection: Option<Box<crate::svg_selection::Selections>>,
    /// Inline `<svg>` roots rasterized when the page is presented.
    pub(crate) pending_svgs: Vec<crate::present::PendingSvg>,
    /// None of `pending_svgs` was near the painted area for this state of the page: its
    /// generation, the inner scrolls, the area, the scroll and the pictures asked about.
    pub(crate) svgs_far: Option<(u64, u64, rabbithole_gfx::Rect, (f32, f32), u64)>,
    /// Document area (CSS px) the embedder is about to paint: child
    /// frames and inline SVGs outside it keep their last raster until
    /// they come near. `None`: everything is rasterized when presented.
    pub present_area: Option<rabbithole_gfx::Rect>,
    /// Child frame rasters made (this page and below), for tests and benches.
    pub frame_rasters: u64,
    /// Those of them painted twice, for a frame the page shows through.
    pub clear_frame_rasters: u64,
    /// Pixels painted again for the rasters of the frames directly in the page.
    pub frame_raster_px: u64,
    /// Of the last raster of this page, when it is in a frame.
    pub(crate) own_raster_px: u64,
    /// Paint every frame the page shows through twice, whatever is under it:
    /// what tests compare the shorter way with.
    pub clear_frames_only: bool,
    /// Inline SVG rasters made, for tests and benches.
    pub svg_rasters: u64,
    /// Canvases (element, 2D surface) whose drawing is taken when the
    /// page is presented.
    pub(crate) pending_canvases: Vec<(NodeId, u32)>,
    /// Canvas elements in `pending_canvases` left there because they were
    /// out of sight: the page is repainted when one comes into sight.
    pub(crate) parked_canvases: HashSet<NodeId>,
    /// A canvas drew since the last script task ended.
    pub(crate) canvas_drawn: bool,
    /// An element was scrolled since the last [`Engine::settle`]: the display list was brought up
    /// to date at once, and nothing else asks for the paint.
    pub(crate) element_moved: bool,
    /// Inputs of the last layout, to detect changes made behind our back.
    images_seen: HashMap<NodeId, usize>,
    bg_seen: Vec<(String, usize)>,
    scroll_seen: HashMap<NodeId, (f32, f32)>,
    /// Native media controls state the display list was built with
    /// (as bit patterns: the duration is often NaN).
    media_ui_seen: HashMap<NodeId, [u64; 8]>,
    viewport_seen: (f32, f32),
    /// Cached "painting depends on page scroll" for the current layout.
    scroll_dep: Option<bool>,
    /// Element border boxes looked up since the last layout change
    /// (`offsetWidth` & co. read twice cost nothing).
    rects: std::cell::RefCell<HashMap<NodeId, Option<rabbithole_gfx::Rect>>>,
    /// Where the caret of the focused field is, until the layout changes.
    pub(crate) field_marks: std::cell::RefCell<Option<crate::ime::KnownMarks>>,
    /// The collapsed selection last seen by [`crate::Engine::sync_selection`].
    pub(crate) caret_at: Option<rabbithole_dom::BoundaryPoint>,
    /// Text fragments looked at to place carets, for tests.
    pub caret_looks: std::cell::Cell<u64>,
    /// Border-box unions of the line fragments of inline elements, by the
    /// element whose box holds the lines (each made on first use).
    inline_index: std::cell::RefCell<HashMap<NodeId, HashMap<NodeId, rabbithole_gfx::Rect>>>,
    /// Styles of unrendered elements computed since the last style flush
    /// (`getComputedStyle` inside `display: none` subtrees).
    unrendered: std::cell::RefCell<HashMap<NodeId, Option<std::rc::Rc<rabbithole_style::ComputedStyle>>>>,
    /// Those of their unrendered ancestors, met on the way, with them: a
    /// script that measures a closed menu asks for one after the other.
    unrendered_chains: std::cell::RefCell<rabbithole_style::restyle::ChainStyles>,
    /// Mutation log entries scanned since the last style flush, whether
    /// one changed the style sheets, and the nodes they changed (see
    /// [`Engine::style_chain_without_flush`]).
    sheet_scan: std::cell::RefCell<(usize, bool, HashSet<NodeId, rabbithole_css::selector::BuildNodeHasher>)>,
    /// [`side_sheet_signature`] at the last style flush.
    side_sheets: u64,
    /// Device pixel ratio images were last selected for.
    dpr_seen: Option<f32>,
    /// What the embedder's canvas shows (for damage repaints).
    canvas: CanvasSync,
    /// The display list the canvas shows when it is out of date.
    painted_dl: Option<rabbithole_layout::DisplayList>,
    /// Animated pictures (by address) that showed another frame, behind the
    /// same `Arc`, since the canvas was last painted: their places are
    /// damage, whatever the list comparison says.
    animated: Vec<usize>,
    /// A decoded video picture has changed since the last GUI paint.
    pub video_frame_pending: bool,
    pub(crate) video_timings: Vec<(NodeId, rabbithole_script::FrameTiming)>,
    pub stats: IncrementalStats,
    /// Some element became or stopped being absolutely positioned since
    /// the last scroll anchoring step (a suppression trigger).
    pub(crate) abspos_toggled: bool,
    /// Layouts done when the scroll anchor was last selected.
    pub(crate) anchor_layouts: u64,
    /// The scroll anchor was selected at the current scroll position.
    pub(crate) anchor_fresh: bool,
}

impl IncrementalState {
    pub(crate) fn font_faces_seen(&self) -> Option<u64> {
        self.font_faces_seen
    }

    pub(crate) fn set_font_faces_seen(&mut self, sig: u64) {
        self.font_faces_seen = Some(sig);
    }

    /// Whether `key` is a web font not registered yet (and register it).
    pub(crate) fn register_web_font(&mut self, key: String) -> bool {
        self.web_fonts.insert(key)
    }

    /// Faces (by descriptors and sources) the page's fonts have.
    pub(crate) fn registered_faces(&self) -> HashSet<String> {
        self.registered_faces.clone()
    }

    pub(crate) fn note_registered_face(&mut self, key: String) {
        self.registered_faces.insert(key);
    }

    pub(crate) fn known_families(&self) -> HashSet<String> {
        self.known_families.clone()
    }

    pub(crate) fn set_known_families(&mut self, families: HashSet<String>) {
        self.known_families = families;
    }

    pub(crate) fn set_unloaded_families(&mut self, families: HashSet<String>) {
        self.unloaded_families = families;
    }

    /// Web fonts were added for families that the styles of `affected`
    /// (and their pseudo-elements) name: restyle and lay out those
    /// elements only instead of everything. False when there are no
    /// styles to update yet (the caller lays out everything).
    /// `before`: the font selection generation before they were added
    /// (other font changes since the last flush still restyle everything).
    pub(crate) fn fonts_added(&mut self, fonts: &rabbithole_gfx::FontContext, before: (u64, u64), affected: Vec<NodeId>) -> bool {
        let Some(se) = self.style.as_mut() else { return false };
        if self.fonts_seen != Some(before) {
            return false;
        }
        self.fonts_seen = Some(fonts.selection_generation());
        self.box_dirty.extend(affected.iter().copied());
        se.restyle_elements(affected);
        self.fonts_restyle = true;
        self.layout_dirty = true;
        self.dl_dirty = true;
        self.clear_rects();
        true
    }

    pub(crate) fn mark_layout_full(&mut self) {
        self.layout_full = true;
        self.layout_dirty = true;
    }
}

impl IncrementalState {
    /// The style engine of the current styles (after a style flush).
    pub(crate) fn style_engine(&self) -> Option<&StyleEngine> {
        self.style.as_ref()
    }

    pub(crate) fn style_engine_mut(&mut self) -> Option<&mut StyleEngine> {
        self.style.as_mut()
    }

    pub(crate) fn fonts_changed(&self, fonts: &rabbithole_gfx::FontContext) -> bool {
        self.fonts_seen != Some(fonts.selection_generation())
    }

    /// Is a layout or display list flush pending?
    pub fn dirty(&self) -> bool {
        self.layout_dirty || self.dl_dirty || self.layout_full
    }

    /// Layout matches the last style flush.
    pub(crate) fn layout_current(&self) -> bool {
        !self.layout_dirty && !self.layout_full
    }

    /// Changes whenever styles, layout or the display list were updated.
    pub fn generation(&self) -> u64 {
        let s = &self.stats;
        s.style_full + s.style_incremental + s.layout_full + s.layout_incremental + s.display_lists
    }

    /// Like [`Incremental::generation`], without the display lists: changes
    /// whenever styles or boxes may have.
    pub(crate) fn tree_generation(&self) -> u64 {
        let s = &self.stats;
        s.style_full + s.style_incremental + s.layout_full + s.layout_incremental
    }

    /// Did the device pixel ratio change since the last call (image
    /// candidates must be selected again)?
    pub(crate) fn take_dpr_change(&mut self, dpr: f32) -> bool {
        std::mem::replace(&mut self.dpr_seen, Some(dpr)) != Some(dpr)
    }

    /// Was the page last styled at another device pixel ratio than `dpr`?
    pub(crate) fn dpr_differs(&self, dpr: f32) -> bool {
        matches!(self.dpr_seen, Some(seen) if seen != dpr)
    }

    /// `node`'s computed style was replaced outside the style engine (an
    /// animation overlay): rebuild its box.
    pub(crate) fn style_patched(&mut self, node: NodeId) {
        self.box_dirty.insert(node);
        self.layout_dirty = true;
        self.dl_dirty = true;
        self.stats.style_incremental += 1;
        self.clear_rects();
    }

    /// Boxes are marked for layout.
    pub(crate) fn has_box_damage(&self) -> bool {
        !self.box_dirty.is_empty()
    }

    /// Like [`Incremental::style_patched`] for a style change the layout tree
    /// already took in place (`LayoutTree::patch_paint_style`): only the
    /// display list is out of date.
    pub(crate) fn style_patched_paint_only(&mut self) {
        self.dl_dirty = true;
        self.style_patched_image_only();
    }

    /// The pending raster will replace the old image in the display list
    /// at presentation. Its geometry and hit-test root have not moved.
    pub(crate) fn style_patched_image_only(&mut self) {
        self.stats.style_incremental += 1;
        self.stats.paint_only_patches += 1;
        self.clear_rects();
    }

    /// Restyle and lay out everything on the next flush.
    pub fn invalidate_all(&mut self) {
        self.style = None;
        self.invalidate_layout();
    }

    /// Lay out everything on the next flush.
    pub fn invalidate_layout(&mut self) {
        self.layout_full = true;
        self.layout_dirty = true;
        self.dl_dirty = true;
    }

    /// Cached [`rabbithole_layout::LayoutTree::depends_on_page_scroll`].
    pub(crate) fn depends_on_page_scroll(&mut self, layout: &rabbithole_layout::LayoutTree) -> bool {
        *self.scroll_dep.get_or_insert_with(|| layout.depends_on_page_scroll())
    }

    fn clear_rects(&self) {
        self.rects.borrow_mut().clear();
        self.field_marks.take();
        self.inline_index.borrow_mut().clear();
    }

    /// The rect of `node`, an element without a box, from the lines of the
    /// box that holds it. Those are looked through once per layout.
    pub(crate) fn cached_inline_rect(&self, layout: &rabbithole_layout::LayoutTree, doc: &Document, node: NodeId) -> Option<rabbithole_gfx::Rect> {
        let container = layout.line_container(doc, node)?;
        let rect = self.inline_index.borrow_mut().entry(container).or_insert_with(|| layout.inline_rects_of_container(doc, container)).get(&node).copied();
        if verify_enabled() {
            assert_eq!(rect, layout.inline_rect_index(doc).get(&node).copied(), "RH_VERIFY_INCREMENTAL: inline rectangle of {node}");
        }
        rect
    }

    /// Cached element rectangle lookup.
    pub(crate) fn cached_rect(&self, node: NodeId, f: impl FnOnce() -> Option<rabbithole_gfx::Rect>) -> Option<rabbithole_gfx::Rect> {
        if let Some(r) = self.rects.borrow().get(&node) {
            return *r;
        }
        let r = f();
        self.rects.borrow_mut().insert(node, r);
        r
    }

    /// An inner scroll container was scrolled by translation.
    pub(crate) fn scrolled(&mut self, node: NodeId, offset: (f32, f32)) {
        self.clear_rects();
        self.scroll_seen.insert(node, offset);
    }

    /// Preserve the painted list before an in-place image update. Further
    /// updates before painting must keep that first snapshot, not the last
    /// intermediate list; unknown canvases already require a full repaint.
    pub(crate) fn display_list_will_change(&mut self, old: &rabbithole_layout::DisplayList) {
        if matches!(self.canvas, CanvasSync::Current(_)) {
            self.display_list_replaced(old.clone());
        }
    }

    /// Animated pictures `pictures` (addresses of their images) showed
    /// another frame in place: the next paint repaints where they are.
    pub(crate) fn animation_advanced(&mut self, pictures: &[usize]) {
        for p in pictures {
            if !self.animated.contains(p) {
                self.animated.push(*p);
            }
        }
    }

    /// Damage of the animated pictures that advanced since the last paint
    /// (CSS px relative to `origin`): `None` when it cannot be told.
    fn animated_damage(&self, list: &rabbithole_layout::DisplayList, origin: (f32, f32)) -> Option<Vec<rabbithole_gfx::Rect>> {
        if self.animated.is_empty() {
            return Some(Vec::new());
        }
        rabbithole_layout::picture_display_list_damage(list, origin, |img| self.animated.contains(&(img as *const rabbithole_gfx::Image as usize)))
    }

    /// `node`'s image `old` was replaced by `new` in the page and in its
    /// box (same natural size): layout need not look at it again.
    pub(crate) fn image_replaced(&mut self, node: NodeId, old: &Arc<rabbithole_gfx::Image>, new: &Arc<rabbithole_gfx::Image>) {
        let ptr = |v: &Arc<rabbithole_gfx::Image>| Arc::as_ptr(v) as *const u8 as usize;
        if let Some(seen) = self.images_seen.get_mut(&node).filter(|s| **s == ptr(old)) {
            *seen = ptr(new);
        }
    }

    /// A background image `old` was replaced by `new` (a display variant)
    /// in the page: layout need not look at it again.
    pub(crate) fn background_replaced(&mut self, old: &Arc<rabbithole_gfx::Image>, new: &Arc<rabbithole_gfx::Image>) {
        let ptr = |v: &Arc<rabbithole_gfx::Image>| Arc::as_ptr(v) as *const u8 as usize;
        let (o, n) = (ptr(old), ptr(new));
        let mut any = false;
        for e in self.bg_seen.iter_mut().filter(|e| e.1 == o) {
            e.1 = n;
            any = true;
        }
        if any {
            self.bg_seen.sort();
        }
    }

    /// How many styles of unrendered elements were computed so far, those of
    /// their unrendered ancestors included.
    pub fn unrendered_styles(&self) -> usize {
        self.unrendered_chains.borrow().computed
    }

    /// A new display list replaced `old`.
    pub(crate) fn display_list_replaced(&mut self, old: rabbithole_layout::DisplayList) {
        if let CanvasSync::Current(s) = self.canvas {
            self.painted_dl = Some(old);
            self.canvas = CanvasSync::Stale(s);
        }
    }

    /// The embedder discarded the canvas. Release its previous display list
    /// and require a full repaint without invalidating the current layout.
    pub fn forget_canvas(&mut self) {
        self.painted_dl = None;
        self.animated.clear();
        self.canvas = CanvasSync::Unknown;
    }

    /// Paint inputs outside styles and layout changed (fonts in their
    /// block period): rebuild the display list.
    pub(crate) fn invalidate_display_list(&mut self) {
        self.dl_dirty = true;
    }

    pub(crate) fn mark_display_list_clean(&mut self) {
        self.dl_dirty = false;
        self.stats.display_lists += 1;
    }
}

pub(crate) fn verify_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RH_VERIFY_INCREMENTAL").map(|v| v != "0" && !v.is_empty()).unwrap_or(false))
}

pub(crate) fn debug_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_DEBUG_INCREMENTAL").is_some())
}

/// Hash of the style sources kept outside the node tree: CSSOM-modified
/// sheets, adopted / constructed sheets and shadow roots.
fn side_sheet_signature(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    if doc.sheet_overrides.is_empty() && doc.adopted_styles.is_empty() && doc.shadow_roots.is_empty() {
        return 0;
    }
    // Every mutable access to those maps gets a new stamp: no need to hash
    // their (possibly large) texts on every flush.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    doc.sheet_overrides.stamp().hash(&mut h);
    doc.adopted_styles.stamp().hash(&mut h);
    doc.shadow_roots.len().hash(&mut h);
    h.finish() | 1
}

/// Does a mutation possibly change the document's style sheets?
fn touches_sheets(doc: &Document, m: &Mutation) -> bool {
    let is_sheet = |n: NodeId| matches!(doc.tag(n), Some("style" | "link" | "meta"));
    let subtree_has_sheet = |n: NodeId| doc.element(n).is_some() && doc.descendants(n).any(is_sheet);
    match m {
        Mutation::Attr { node, .. } => is_sheet(*node),
        Mutation::Children { parent, child } => is_sheet(*parent) || subtree_has_sheet(*child),
        Mutation::Text { node } => doc.parent(*node).map(is_sheet).unwrap_or(false),
        Mutation::Node { node } => is_sheet(*node) || doc.parent(*node).map(is_sheet).unwrap_or(false),
    }
}

impl Engine {
    /// The styles of `node` and its element ancestors for the current tree
    /// without a style flush, when the pending changes can be resolved
    /// along that chain alone: the sheets, the media environment and the
    /// dynamic state are those of the last flush. None: flush instead.
    pub fn style_chain_without_flush(&self, page: &Page, node: NodeId) -> Option<Vec<(NodeId, std::rc::Rc<rabbithole_style::ComputedStyle>)>> {
        let se = page.incr.style.as_ref()?;
        if page.visual.phone.is_some() && page.layout_viewport() != page.viewport {
            return None;
        }
        let log = page.doc.mutations();
        if !page.doc.is_tracking_mutations() || log.overflow || page.resources.sheets_arrived {
            return None;
        }
        if page.incr.fonts_seen != Some(page.fonts.selection_generation()) || side_sheet_signature(&page.doc) != page.incr.side_sheets {
            return None;
        }
        // (The dynamic state may differ from the last flush: a recomputed
        // part of the chain is matched against the current one.)
        if !se.env_matches(&page_media_env(page, self.scripting, self.device_pixel_ratio)) || se.has_pending(&page.doc) {
            return None;
        }
        // Entries scanned by an earlier call since the last flush are not
        // scanned again (the log only grows until a flush takes it).
        let mut scan = page.incr.sheet_scan.borrow_mut();
        if scan.0 > log.entries.len() {
            *scan = Default::default();
        }
        let (mut touched, mut changed) = (scan.1, std::mem::take(&mut scan.2));
        for m in &log.entries[scan.0..] {
            // (A removed subtree adds no style sheet: only a removed sheet
            // element itself matters, which its own entry shows.)
            touched = touched || match m {
                Mutation::Children { parent, child } if !page.doc.is_connected(*child) => matches!(page.doc.tag(*parent), Some("style" | "link")) || matches!(page.doc.tag(*child), Some("style" | "link")),
                _ => touches_sheets(&page.doc, m),
            };
            match m {
                // Only attributes that commonly decide whether an element is
                // rendered: a control's value or checkedness, ARIA or data
                // attributes keep the stored style of the element (a
                // selector on them hiding the element is not seen here).
                Mutation::Attr { name, .. } if !matches!(name.as_str(), "class" | "id" | "style" | "hidden" | "type" | "popover" | "open" | "inert" | "dir" | "slot" | "is" | "lang") => {}
                Mutation::Attr { node, .. } | Mutation::Node { node } => {
                    changed.insert(*node);
                }
                Mutation::Children { child, .. } => {
                    changed.insert(*child);
                }
                Mutation::Text { .. } => {}
            }
        }
        *scan = (log.entries.len(), touched, changed);
        if touched {
            return None;
        }
        // Common case: nothing on the chain changed since the last flush.
        let changed = &scan.2;
        let html = page.doc.html_element()?;
        let mut stored = Vec::new();
        let mut cur = Some(node);
        let mut all_stored = true;
        while let Some(n) = cur {
            if page.doc.element(n).is_some() {
                match page.styles.get(n) {
                    Some(st) if !changed.contains(&n) => stored.push((n, st.clone())),
                    _ => {
                        all_stored = false;
                        break;
                    }
                }
            }
            if n == html {
                break;
            }
            cur = page.doc.flat_parent(n);
        }
        if all_stored && stored.last().is_some_and(|&(n, _)| n == html) {
            stored.reverse();
            return Some(stored);
        }
        let base_str = page.base_url.to_string();
        let opts = StyleOptions {
            state: &page.state,
            resolve_url: &|base, raw| resolve_url(base, raw),
            document_base: &base_str,
        };
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        // Styles stored by the last flush hold above the highest changed
        // element of the chain.
        se.style_chain_partial(&page.doc, &opts, node, &page.styles, &|n| changed.contains(&n))
    }




    /// Computed style of an element that has no stored style because it
    /// is not rendered (inside a `display: none` subtree): computed along
    /// its ancestor chain. Styles must be flushed first.
    pub fn unrendered_style(&self, page: &Page, node: NodeId) -> Option<std::rc::Rc<rabbithole_style::ComputedStyle>> {
        page.doc.element(node)?;
        if let Some(s) = page.incr.unrendered.borrow().get(&node) {
            return s.clone();
        }
        let s = self.unrendered_style_uncached(page, node);
        page.incr.unrendered.borrow_mut().insert(node, s.clone());
        s
    }

    fn unrendered_style_uncached(&self, page: &Page, node: NodeId) -> Option<std::rc::Rc<rabbithole_style::ComputedStyle>> {
        let se = page.incr.style.as_ref()?;
        let base_str = page.base_url.to_string();
        let opts = StyleOptions {
            state: &page.state,
            resolve_url: &|base, raw| resolve_url(base, raw),
            document_base: &base_str,
        };
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        se.unrendered_style(&page.doc, &opts, &page.styles, node, &mut page.incr.unrendered_chains.borrow_mut())
    }

    /// Bring `page.styles` up to date with the DOM, stylesheets, viewport
    /// and dynamic state, restyling only what changed. Layout is marked
    /// dirty (see [`Engine::flush_layout`]).
    pub fn flush_style(&self, page: &mut Page) {
        if page.visual.phone.is_some() {
            page.viewport = page.layout_viewport();
        }
        page.incr.unrendered.get_mut().clear();
        page.incr.unrendered_chains.get_mut().clear();
        *page.incr.sheet_scan.get_mut() = Default::default();
        let fonts_now = page.fonts.selection_generation();
        if page.incr.fonts_seen != Some(fonts_now) {
            if debug_enabled() && page.incr.fonts_seen.is_some() {
                eprintln!("[incr] font selection changed: full restyle + layout");
            }
            page.incr.fonts_seen = Some(fonts_now);
            if page.incr.style.take().is_some() {
                page.incr.stats.engine_drops_fonts += 1;
            }
            page.incr.layout_full = true;
            page.incr.layout_dirty = true;
        }
        let log = if page.doc.is_tracking_mutations() {
            page.note_meta_refresh_mutations();
            page.doc.take_mutations()
        } else {
            page.doc.track_mutations(true);
            MutationLog { entries: Vec::new(), overflow: true }
        };
        // Scripts (this document's, a parent frame's, or evaluated from
        // outside) may add/remove `<style>`/`<link>` elements, change their
        // text or insert rules (CSS-in-JS): re-collect the sheets when
        // their sources changed.
        // CSSOM edits and constructed / adopted sheets live outside the
        // node tree (not in the mutation log).
        let side = side_sheet_signature(&page.doc);
        let side_changed = std::mem::replace(&mut page.incr.side_sheets, side) != side;
        let touched = log.overflow || log.entries.iter().any(|m| touches_sheets(&page.doc, m));
        // Stylesheets fetched in the background arrived.
        let arrived = std::mem::take(&mut page.resources.sheets_arrived);
        if touched {
            page.color_scheme_meta = crate::document_color_scheme(&page.doc);
        }
        let mut sheets_changed = false;
        let mut rescan = std::mem::take(&mut page.cosmetic_rescan) && self.loader.cosmetic_filtering_applies(page.srcdoc.as_ref().map_or(&page.url, |s| &s.fallback_base));
        if rescan {
            // The load event fired: recompute the cosmetic sheet once (one
            // DOM walk) and collect the sheets again only if it changed.
            let origin = page.srcdoc.as_ref().map_or(&page.url, |s| &s.fallback_base);
            let fresh = self.loader.cosmetic_sheet(&page.doc, Some(origin));
            rescan = fresh.as_ref().map(|s| s.source_id) != page.cosmetic_sheet.as_ref().map(|s| s.source_id);
            page.cosmetic_sheet = fresh;
        }
        rescan |= page.overlay_rules_changed();
        if side_changed || touched || arrived || rescan {
            // Only the sheets outside the tree changed (adopted sheets,
            // shadow roots attached): collect again without hashing every
            // `<style>` of the document first; the stored signature then
            // matches no real one, so the next tree change collects again.
            let sig = if touched || arrived { stylesheet_signature(&page.doc) } else { page.sheet_signature ^ 1 };
            if sig != page.sheet_signature || arrived || rescan {
                sheets_changed = true;
                page.sheet_signature = sig;
                // Linked sheets not fetched yet load in the background and
                // apply when they arrive (they do not block this restyle).
                let csp = crate::page_csp(page);
                // (The document URL's origin: unchanged by pushState.)
                let origin = page.srcdoc.as_ref().map_or(&page.url, |s| &s.fallback_base);
                let mut refused = Vec::new();
                let env = page_media_env(page, self.scripting, self.device_pixel_ratio);
                // (Bound to the document while some of its requests may be on
                // their way: a preload becomes a sheet.)
                let loader = if page.early.is_some() { self.loader.bound_to(page) } else { self.loader.for_files_of(page) };
                if page.resources.in_background() {
                    let mut deferred = Vec::new();
                    page.sheets = loader.collect_stylesheets_deferred(&page.doc, &page.base_url, env, &mut deferred, Some(origin), &csp, &mut refused);
                    if !deferred.is_empty() {
                        self.start_css_loads(page, deferred);
                    }
                } else {
                    page.sheets = loader.collect_stylesheets(&page.doc, &page.base_url, env, Some(origin), &csp, &mut refused);
                }
                page.svg_filters.policies = csp;
                page.apply_style_refusals(refused);
                // The cosmetic sheet is recomputed only after `load` (above);
                // every other collection reuses the cached one (no DOM walk).
                if let Some(sheet) = page.cosmetic_sheet.clone() {
                    page.sheets.push(sheet);
                }
                page.push_overlay_sheets();
                page.has_dynamic_rules = page.sheets.iter().any(sheet_has_dynamic_rules);
                // Reuse the style engine for changes it can invalidate locally.
                if !page.incr.style.as_mut().is_some_and(|se| se.set_sheets_for_document(&page.sheets, &page.doc)) && page.incr.style.take().is_some() {
                    page.incr.stats.engine_drops_sheets += 1;
                }
            }
            self.queue_link_events(page);
        }
        let env = page_media_env(page, self.scripting, self.device_pixel_ratio);
        if (sheets_changed || page.incr.style.is_none()) && self.load_color_profiles(page, &env) {
            if page.incr.style.is_some() {
                page.incr.stats.engine_drops_color += 1;
            }
            page.incr.style = None;
        }
        let base_str = page.base_url.to_string();
        self.update_visited_links(page, &log, &base_str);
        let state = page.state.clone();
        let opts = StyleOptions {
            state: &state,
            resolve_url: &|base, raw| resolve_url(base, raw),
            document_base: &base_str,
        };
        let fresh = !matches!(&page.incr.style, Some(se) if se.env_matches(&env));
        if fresh && page.incr.style.is_none() {
            page.incr.stats.style_full_no_engine += 1;
        }
        if !fresh {
            let se = page.incr.style.as_ref().expect("style engine");
            if log.is_empty() && !se_state_differs(se, &state) && !se.has_pending(&page.doc) {
                return;
            }
        }
        // The styled tree already holds the active font faces unless the
        // sheets or media environment changed since its last update.
        let _font_units = if fresh || sheets_changed {
            rabbithole_style::cascade::font_unit_scope(Some(page.fonts.clone()), &page.sheets, &env, &opts)
        } else {
            rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces))
        };
        let mut check_css_images = page.has_css_images();
        let incr = &mut page.incr;
        let mut anim_changes: Vec<crate::animations::Change> = Vec::new();
        let mut anim_full = fresh;
        let mut lent = Default::default();
        // Elements this flush started rendering (incremental restyles).
        let mut newly_styled: Vec<NodeId> = Vec::new();
        // Elements restyled (only collected while inline SVGs exist).
        let mut restyled: Vec<NodeId> = Vec::new();
        let anim_snapshot = page.anim.snapshot(&page.styles);
        // Element styles before a full recomputation.
        let mut previous_styles: Vec<Option<std::rc::Rc<rabbithole_style::ComputedStyle>>> = Vec::new();
        // Some style changed or boxes are damaged: layout and the display
        // list are out of date (a restyle that changed nothing, such as a
        // `:hover` move between elements no rule tells apart, leaves them).
        let mut damaged = fresh;
        // What came or changed, for a page the user freed from an overlay.
        let standing = page.standing.is_some();
        // (What styles asked for one by one, here or in another page, found.)
        if standing { rabbithole_style::cascade::take_user_hidden(); }
        let mut came: Vec<(NodeId, Option<std::rc::Rc<rabbithole_style::ComputedStyle>>, Option<std::rc::Rc<rabbithole_style::ComputedStyle>>)> = Vec::new();
        if fresh {
            let mut se = StyleEngine::new(&page.sheets, &env);
            previous_styles = std::mem::replace(&mut page.styles, se.full(&page.doc, &page.sheets, &opts)).styles;
            page.content.restyled(&page.doc, &log, None);
            incr.style = Some(se);
            incr.stats.style_full += 1;
            incr.layout_full = true;
        } else {
            let se = incr.style.as_mut().expect("style engine");
            let borrowed = page.anim.lend_bases(&page.doc, &mut page.styles);
            let mut out = se.update(&page.doc, &mut page.styles, &log, &opts, &page.sheets);
            lent = crate::animations::give_back(&mut page.styles, borrowed);
            previous_styles = std::mem::take(&mut out.previous);
            page.content.restyled(&page.doc, &log, Some(&out));
            if debug_enabled() {
                eprintln!("[incr] style: full={} recomputed={} changed={} mutations={}", out.full, out.recomputed, out.changes.len(), log.entries.len());
                if out.full || out.recomputed > 500 {
                    let d = &page.doc;
                    let desc = |n: NodeId| format!("{}{}{}", d.tag(n).unwrap_or("#"), d.attr(n, "id").map(|v| format!("#{v}")).unwrap_or_default(), d.attr(n, "class").map(|v| format!(".{}", v.split_whitespace().next().unwrap_or(""))).unwrap_or_default());
                    for m in log.entries.iter().take(8) {
                        match m {
                            rabbithole_dom::Mutation::Attr { node, name, .. } => eprintln!("[incr]   attr {name} on {}", desc(*node)),
                            rabbithole_dom::Mutation::Children { parent, child } => eprintln!("[incr]   children of {} ({})", desc(*parent), desc(*child)),
                            rabbithole_dom::Mutation::Text { node } => eprintln!("[incr]   text in {:?}", d.parent(*node).map(desc)),
                            rabbithole_dom::Mutation::Node { node } => eprintln!("[incr]   node {}", desc(*node)),
                        }
                    }
                }
            }
            anim_full = out.full;
            if standing { came.extend(out.changes.iter().map(|c| (c.node, c.old.clone(), c.new.clone()))); }
            // A removed subtree can disappear without per-element changes.
            check_css_images = check_css_images && (out.full || !out.flat_changed.is_empty()
                || out.changes.iter().any(crate::images::css_images_changed)
                || log.entries.iter().any(|m| matches!(m, Mutation::Children { child, .. } if !page.doc.is_connected(*child))));
            damaged |= out.full || !out.changes.is_empty() || !out.flat_changed.is_empty();
            // Pseudo-elements are animation targets of their own.
            let pseudo_targets = |c: &rabbithole_style::StyleChange| -> Vec<crate::animations::Change> {
                c.pseudo_old.iter().filter_map(|(which, old)| {
                    let which = if *which == rabbithole_css::PseudoElement::Marker && page.doc.top_layer.contains(&c.node) { rabbithole_css::PseudoElement::Backdrop } else { *which };
                    let key = rabbithole_script::pseudo_key(c.node, Some(which))?;
                    let new = page.styles.pseudo_slot_ref(c.node, which).cloned().flatten();
                    Some((key, old.clone(), new))
                }).collect()
            };
            let styled_for_effects = |s: &rabbithole_style::ComputedStyle| !s.transitions.is_empty() || !s.animations.is_empty();
            if !out.full && (!page.anim.is_idle() || out.changes.iter().any(|c| c.new.as_ref().is_some_and(|s| styled_for_effects(s))
                || pseudo_targets(c).iter().any(|(_, old, new)| new.as_ref().is_some_and(|s| styled_for_effects(s)) || old.as_ref().is_some_and(|s| styled_for_effects(s))))) {
                anim_changes = out.changes.iter().map(|c| (c.node, c.old.clone(), c.new.clone())).collect();
                if out.changes.iter().any(|c| !c.pseudo_old.is_empty()) {
                    for c in &out.changes {
                        anim_changes.extend(pseudo_targets(c));
                    }
                }
            }
            if out.full {
                incr.stats.style_full += 1;
                incr.layout_full = true;
            } else {
                incr.stats.style_incremental += 1;
                incr.stats.elements_restyled += out.recomputed as u64;
                if !incr.inline_svgs.is_empty() {
                    let doc = &page.doc;
                    restyled.extend(out.changes.iter().map(|c| c.node).filter(|&n| in_svg(doc, n)));
                }
                if !incr.unloaded_families.is_empty() {
                    let unloaded = &incr.unloaded_families;
                    let asks = |s: &rabbithole_style::ComputedStyle, node: NodeId| asks_for_family(&page.doc, s, node, unloaded);
                    // Generated content (icon fonts reached through `::before` or
                    // `::after`) asks for its family like an element does.
                    let pseudo_asks = |c: &rabbithole_style::StyleChange| {
                        c.pseudo_changed
                            && [&page.styles.before, &page.styles.after].iter().any(|list| list.get(c.node).and_then(|s| s.as_ref()).is_some_and(|s| asks(s, c.node)))
                    };
                    incr.uses_unloaded_family |= out.changes.iter().any(|c| c.new.as_ref().is_some_and(|s| asks(s, c.node)) || pseudo_asks(c));
                }
                for c in &out.changes {
                    if c.old.as_ref().is_none_or(|s| s.display.is_none()) {
                        newly_styled.push(c.node);
                    }
                    incr.box_dirty.insert(c.node);
                    let display_changed = match (&c.old, &c.new) {
                        (Some(a), Some(b)) => {
                            // Scroll anchoring suppression trigger: an
                            // element becomes or stops being absolutely
                            // positioned.
                            let abs = |s: &rabbithole_style::ComputedStyle| matches!(s.position, rabbithole_style::Position::Absolute | rabbithole_style::Position::Fixed);
                            if a.position != b.position && !a.display.is_none() && abs(a) != abs(b) {
                                incr.abspos_toggled = true;
                            }
                            a.display != b.display || a.position != b.position || a.float != b.float
                        }
                        _ => true,
                    };
                    if display_changed {
                        // Children's boxes depend on the parent's formatting
                        // context (blockification, table rows, ...).
                        incr.box_dirty.extend(page.doc.flat_child_elements(c.node));
                    }
                }
                for &n in &out.flat_changed {
                    incr.box_dirty.insert(n);
                    if page.doc.shadow_root(n).is_some() {
                        incr.box_dirty.extend(page.doc.flat_child_elements(n));
                    }
                }
            }
            damage_from_log(&page.doc, &page.styles, &log, &mut incr.box_dirty, &mut incr.layout_full);
            // New text may have characters that only a font named after the
            // generic family has.
            if !incr.unloaded_families.is_empty() && !incr.uses_unloaded_family {
                incr.uses_unloaded_family = incr.box_dirty.iter().any(|&n| page.styles.get(n).is_some_and(|s| {
                    s.font_family_list.last().is_some_and(|f| f.starts_with(rabbithole_gfx::AFTER_GENERIC)) && asks_for_family(&page.doc, s, n, &incr.unloaded_families)
                }));
            }
            if verify_enabled() {
                let mut check = StyleEngine::new(&page.sheets, &env);
                let full = check.full(&page.doc, &page.sheets, &opts);
                let vars = incr.style.as_ref().map_or(Ok(()), |se| check_vars(&page.doc, &page.styles, se, &check, &|n| page.anim.reaches(&page.doc, n)));
                if let Err(e) = check_styles(&page.doc, &page.styles, &full, &|n| page.anim.reaches(&page.doc, n)).and(vars) {
                    panic!("RH_VERIFY_INCREMENTAL: {e}");
                }
            }
        }
        if damaged || incr.layout_full || !incr.box_dirty.is_empty() {
            incr.layout_dirty = true;
            incr.dl_dirty = true;
        } else if page.doc.selection().is_some_and(|selection| !selection.is_collapsed()) || !page.doc.custom_highlights().is_empty() {
            // Highlight pseudo styles are resolved at paint time and can
            // change even when the restyle leaves element styles identical.
            incr.dl_dirty = true;
        }
        let uses_unloaded = std::mem::take(&mut page.incr.uses_unloaded_family);
        self.load_added_fonts(page, uses_unloaded);
        page.background = canvas_background(&page.doc, &page.styles);
        // A page of its own of the dark color scheme lies on a dark canvas (its
        // list paints a translucent background over it). What a frame's
        // document lies on is its embedder's to say.
        if page.background.a < 255 && page.frame_depth == 0 && !self.embedded && !self.has_remote_parent() && crate::frames::is_dark(page.doc.html_element().and_then(|html| page.styles.get(html))) {
            let [r, g, b] = crate::DARK_CANVAS;
            page.background = rabbithole_gfx::Color::rgb(r, g, b);
        }
        // Inline SVGs whose content changed are rasterized again: when the
        // root itself changed (its size may have), right away for layout;
        // otherwise the raster is only redone when the page is presented.
        let mut stale: Vec<NodeId> = Vec::new();
        let mut redraw: Vec<NodeId> = Vec::new();
        if !page.incr.inline_svgs.is_empty() {
            let doc = &page.doc;
            let rendered = &page.incr.inline_svgs;
            if log.overflow {
                stale.extend(rendered.iter().copied());
            } else {
                // `inside`: a descendant of the root changed (else the
                // root's own attributes or style).
                // (Outermost svg of each parent already walked.)
                let mut tops: HashMap<NodeId, Option<NodeId>> = HashMap::new();
                let mut consider = |n: NodeId, inside: bool| {
                    if !in_svg(doc, n) {
                        return;
                    }
                    let own = doc.is_element(n, "svg").then_some(n);
                    let parent_top = match doc.parent(n) {
                        None => None,
                        Some(p) => *tops.entry(p).or_insert_with(|| {
                            let mut top = None;
                            let mut cur = Some(p);
                            while let Some(c) = cur {
                                if doc.is_element(c, "svg") {
                                    top = Some(c);
                                }
                                cur = doc.parent(c);
                            }
                            top
                        }),
                    };
                    let top = parent_top.or(own);
                    let Some(t) = top.filter(|t| rendered.contains(t)) else { return };
                    if t == n && !inside {
                        if !stale.contains(&t) {
                            stale.push(t);
                        }
                    } else if !redraw.contains(&t) {
                        redraw.push(t);
                    }
                };
                for m in &log.entries {
                    match m {
                        Mutation::Attr { node, .. } | Mutation::Node { node } => consider(*node, false),
                        Mutation::Text { node } => {
                            if let Some(p) = doc.parent(*node) {
                                consider(p, true);
                            }
                        }
                        Mutation::Children { parent, .. } => consider(*parent, true),
                    }
                }
                for &n in &restyled {
                    consider(n, false);
                }
                // Drawings that use elements from elsewhere (the icons of a
                // sprite) follow those: the sprite may come after them.
                let users: Vec<(NodeId, &[String])> = page.incr.svg_trees.iter().filter(|(t, s)| !s.uses.is_empty() && rendered.contains(*t)).map(|(&t, s)| (t, &*s.uses)).collect();
                if !users.is_empty() {
                    let changed = changed_svg_ids(doc, &log, &restyled);
                    if !changed.is_empty() {
                        for (t, uses) in users {
                            if uses.iter().any(|id| changed.contains(id.as_str())) && !redraw.contains(&t) {
                                redraw.push(t);
                            }
                        }
                    }
                }
            }
            redraw.retain(|t| !stale.contains(t));
            for &t in &stale {
                page.images.remove(&t);
            }
            let Page { images, incr, .. } = page;
            for t in redraw {
                let Some(svg) = incr.svg_trees.get_mut(&t) else { continue };
                svg.tree = None;
                match incr.pending_svgs.iter_mut().find(|p| p.node == t && images.get(&t).is_some_and(|i| Arc::ptr_eq(i, &p.placeholder))) {
                    Some(p) => p.tree = None,
                    None => {
                        if let Some(image) = images.get(&t) {
                            incr.pending_svgs.push(crate::present::PendingSvg::redraw(t, image.clone(), svg.kind));
                        }
                    }
                }
            }
        }
        if fresh || log.overflow || anim_full {
            crate::present::prune_pending_svgs(page);
            rasterize_inline_svgs(page, &self.loader, None);
        } else {
            // Only newly rendered elements can be SVGs without an image.
            let mut roots: Vec<NodeId> = std::mem::take(&mut newly_styled).into_iter().filter(|&n| page.doc.is_element(n, "svg")).collect();
            for t in stale {
                if !roots.contains(&t) {
                    roots.push(t);
                }
            }
            if !roots.is_empty() {
                crate::present::prune_pending_svgs(page);
                rasterize_inline_svgs(page, &self.loader, Some(&roots));
            }
        }
        self.start_used_documents(page);
        if anim_full {
            // A full restyle lists no changes: compare the elements with
            // transitions against their styles before it.
            let snapshotted: HashSet<NodeId> = anim_snapshot.iter().map(|c| c.0).collect();
            for (n, old) in anim_snapshot {
                let new = crate::animations::style_of_key(&page.styles, n).cloned();
                if new.as_ref().map(|s| **s != *old).unwrap_or(true) {
                    anim_changes.push((n, Some(old), new));
                }
            }
            // Elements that only gained transitions in this restyle: their
            // after-change style decides (CSS Transitions §3).
            for (n, new) in page.styles.styles.iter().enumerate() {
                let Some(new) = new.as_ref().filter(|s| !s.transitions.is_empty()) else { continue };
                if snapshotted.contains(&n) {
                    continue;
                }
                let old = page.anim.base_style(n).or_else(|| previous_styles.get(n).cloned().flatten());
                // (One with no style before may have one to start from.)
                if old.is_none() && page.incr.style_engine().is_some_and(|e| e.has_starting_style()) {
                    anim_changes.push((n, None, Some(new.clone())));
                } else if let Some(old) = old.filter(|o| **o != **new) {
                    anim_changes.push((n, Some(old), Some(new.clone())));
                }
            }
        }
        // Elements with animation effects whose style attribute changed to
        // values equal to the animated ones (`commitStyles`) are not
        // reported as changed: their base style is stale.
        let restyled_bases: Vec<NodeId> = if page.anim.is_idle() {
            Vec::new()
        } else {
            log.entries
                .iter()
                .filter_map(|m| match m {
                    rabbithole_dom::Mutation::Attr { node, name, .. } if name == "style" && !anim_changes.iter().any(|c| c.0 == *node) => Some(*node),
                    _ => None,
                })
                .collect()
        };
        if anim_full || !anim_changes.is_empty() || page.anim.containers_changed || page.anim.has_removed_targets(&page.doc) || !self.var_targets(page).is_empty() {
            if !anim_full { self.settle_transitions(page, &mut anim_changes); }
            self.animations_after_style(page, anim_changes, anim_full);
        }
        // (The view transition tree follows the rules as they change.)
        self.vt_update_styles(page);
        if !restyled_bases.is_empty() && !anim_full {
            self.refresh_animation_bases(page, &restyled_bases, &lent);
        }
        if check_css_images {
            page.release_unused_css_images();
        }
        // A synchronous style read can make :focus hide the focused node.
        // Retain focus until script has finished and the task can dispatch blur.
        page.script.focus_fixup_pending = page.state.focused.filter(|&node| {
            page.doc.is_connected(node) && !page.focus_target_is_rendered(node)
        });
        let mut again = false;
        if standing {
            let hidden = rabbithole_style::cascade::take_user_hidden();
            again = self.overlays_ruled(page, hidden, &log);
            if anim_full {
                came = page.styles.styles.iter().enumerate().filter_map(|(n, new)| {
                    let old = previous_styles.get(n).cloned().flatten();
                    let same = match (&old, new) { (Some(a), Some(b)) => std::rc::Rc::ptr_eq(a, b), (None, None) => true, _ => false };
                    (!same).then(|| (n, old, new.clone()))
                }).collect();
            }
            page.overlays_restyled(came.iter().map(|(n, old, new)| (*n, old.as_deref(), new.as_deref())));
        }
        // Fonts added by this flush: restyle what names them now, before
        // layout uses the new fonts with styles computed for the old ones.
        if std::mem::take(&mut page.incr.fonts_restyle) || again {
            self.flush_style(page);
        }
    }

    /// Flush current styles for script reads. A size query inside a custom
    /// function can make a computed value depend on pending layout.
    pub(crate) fn flush_computed_style(&self, page: &mut Page) {
        self.flush_style(page);
        page.incr.has_containers |= rabbithole_style::take_containers_seen();
        if (page.incr.layout_dirty || page.incr.layout_full
            || page.incr.viewport_seen != (page.viewport.width, page.viewport.height))
            && (page.incr.has_containers || page.incr.style.as_ref().is_some_and(StyleEngine::has_size_query_functions))
        {
            self.flush_layout(page);
        }
    }

    /// Bring `page.layout` up to date (incrementally when possible). The
    /// display list is left stale (see [`Engine::flush_display_list`]).
    /// Query containers measured by layout feed back into style: when
    /// their sizes changed, style and layout run again (a few times at
    /// most, as container queries cannot change their containers' sizes in
    /// ways that loop for long).
    pub fn flush_layout(&self, page: &mut Page) {
        self.flush_layout_after_scroll(page, None);
    }

    pub(super) fn flush_layout_after_scroll(&self, page: &mut Page, motion: Option<(NodeId, (f32, f32))>) {
        let mut clamped = self.flush_layout_containers(page, motion);
        // Scroll-driven animations follow the geometry just laid out (a
        // patched style needs one more layout; a few rounds at most).
        for _ in 0..3 {
            if !page.anim.has_timelines() {
                break;
            }
            if !page.anim.tl_frame {
                // Running timelines are sampled by the next frame, not by a
                // flush a script asked for (only new ones are); a changed
                // layout makes that frame due.
                if page.anim.tl_layouts() != page.incr.stats.layout_full + page.incr.stats.layout_incremental {
                    page.anim.tl_pending = true;
                }
                if !page.anim.has_fresh_tl() {
                    break;
                }
            }
            if !self.sample_timelines_now(page) {
                break;
            }
            clamped |= self.flush_layout_containers(page, None);
        }
        if clamped {
            self.commit_scroll_clamps(page);
        }
    }

    /// Shrinking the scrolling area updates the persistent position as
    /// well as the box. Reconcile only the final geometry, never a
    /// temporary size used for measurement or a container query pass.
    fn commit_scroll_clamps(&self, page: &mut Page) {
        use rabbithole_layout::LayoutBox;

        let Page { layout, doc, scroll_offsets, incr, script, .. } = page;
        let only = (scroll_offsets.len() == 1).then(|| *scroll_offsets.keys().next().unwrap());
        let mut changed = false;
        let mut update = |b: &LayoutBox| {
            if !b.scroll_container || b.pseudo.is_some() {
                return;
            }
            // Skipped contents have no scrolling area: the clamp to zero is
            // only temporary and the saved offset returns with the contents.
            if b.style.content_visibility_hidden {
                return;
            }
            let Some(node) = b.node else { return };
            let Some(offset) = scroll_offsets.get_mut(&node) else { return };
            if *offset != b.scroll_offset {
                *offset = b.scroll_offset;
                incr.scroll_seen.insert(node, *offset);
                changed = true;
                if self.scripting {
                    script.queue_element_scroll(doc, node);
                }
            }
        };
        // One scroller needs only its ancestor path. For a batch, visit
        // boxes in layout order, independent of the map's iteration order.
        if let Some(node) = only {
            if let Some(b) = layout.box_of(doc, node) { update(b); }
        } else {
            fn walk(b: &LayoutBox, update: &mut impl FnMut(&LayoutBox)) {
                update(b);
                for child in &b.children {
                    walk(child, update);
                }
            }
            walk(&layout.root, &mut update);
        }
        if changed {
            page.pointer.scroll_gen = page.pointer.scroll_gen.wrapping_add(1);
            page.anim.tl_pending |= page.anim.has_timelines();
        }
    }

    fn flush_layout_containers(&self, page: &mut Page, motion: Option<(NodeId, (f32, f32))>) -> bool {
        let mut clamped = false;
        for _ in 0..4 {
            clamped |= self.flush_layout_once(page);
            if self.sync_carousel_states(page) {
                continue;
            }
            if !page.incr.has_containers {
                break;
            }
            let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
            let html = page.doc.html_element();
            let root_style = html.and_then(|h| page.styles.get(h).cloned());
            let found = collect_containers(&page.layout.root, html, root_style.as_deref(), &page.state.containers, motion, &page.layout.applied_fallbacks, &page.scroll_snapshots);
            if *page.state.containers == found {
                break;
            }
            // Changed containers restyle their subtrees (also pseudo-elements
            // such as ::first-letter, whose changes are not listed): lay
            // those boxes out again.
            let old = page.state.containers.clone();
            let changed: Vec<NodeId> = old.iter().filter(|(n, i)| found.get(n) != Some(i)).map(|(n, _)| *n).chain(found.keys().filter(|n| !old.contains_key(n)).copied()).collect();
            for n in changed {
                if page.doc.is_connected(n) {
                    page.incr.box_dirty.extend(page.doc.descendants(n).filter(|&d| page.doc.element(d).is_some()));
                    page.incr.layout_dirty = true;
                }
            }
            page.state.containers = Arc::new(found);
            page.anim.containers_changed = !page.anim.is_idle();
        }
        clamped
    }

    fn flush_layout_once(&self, page: &mut Page) -> bool {
        self.flush_style(page);
        self.update_carousel_styles(page, false);
        self.restore_reattached_images(page);
        page.incr.has_containers |= rabbithole_style::take_containers_seen();
        page.incr.has_content_auto |= rabbithole_style::take_content_auto_seen();
        page.incr.has_initial_target |= rabbithole_style::take_initial_target_seen();
        // Two areas of the same aspect ratio can lay out the same 980 px
        // viewport at different reductions. Rebuild cached lines in that case.
        let reading_width = page.phone_layout().filter(|v| v.zoom < 1.0)
            .map(|v| v.viewport.width * v.zoom);
        if page.styles.text_autosizing_width != reading_width {
            page.styles.text_autosizing_width = reading_width;
            page.incr.layout_dirty = true;
            page.incr.layout_full = true;
        }
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let Page { fonts, doc, styles, images, background_images, viewport, scroll_offsets, page_scroll, layout, incr, .. } = page;
        // Inputs changed outside the style system: images, background
        // images, scroll offsets, viewport.
        let img_ptr = |v: &Arc<rabbithole_gfx::Image>| Arc::as_ptr(v) as *const u8 as usize;
        let images_same = images.len() == incr.images_seen.len() && images.iter().all(|(n, img)| incr.images_seen.get(n) == Some(&img_ptr(img)));
        if !images_same {
            let images_now: HashMap<NodeId, usize> = images.iter().map(|(n, img)| (*n, img_ptr(img))).collect();
            for (n, p) in &images_now {
                if incr.images_seen.get(n) != Some(p) {
                    incr.box_dirty.insert(*n);
                }
            }
            for n in incr.images_seen.keys() {
                if !images_now.contains_key(n) {
                    incr.box_dirty.insert(*n);
                }
            }
            incr.images_seen = images_now;
            incr.layout_dirty = true;
        }
        let bg_same = background_images.len() == incr.bg_seen.len() && incr.bg_seen.iter().all(|(k, p)| background_images.get(k).is_some_and(|v| img_ptr(v) == *p));
        if !bg_same {
            let mut bg_now: Vec<(String, usize)> = background_images.iter().map(|(k, v)| (k.clone(), img_ptr(v))).collect();
            bg_now.sort();
            // Background images reach layout only as generated `content:
            // url()` and `shape-outside` images; any other use (backgrounds,
            // border images) is painted from the display list.
            let changed: HashSet<&str> = bg_now
                .iter()
                .filter(|e| incr.bg_seen.binary_search(e).is_err())
                .chain(incr.bg_seen.iter().filter(|e| bg_now.binary_search(e).is_err()))
                .map(|(k, _)| k.as_str())
                .collect();
            if generated_content_uses(styles, &changed) {
                if debug_enabled() {
                    eprintln!("[incr] full layout: generated-content image changed");
                }
                incr.layout_full = true;
                incr.layout_dirty = true;
            } else {
                incr.dl_dirty = true;
            }
            incr.bg_seen = bg_now;
        }
        if *scroll_offsets != incr.scroll_seen {
            for (n, o) in scroll_offsets.iter() {
                if incr.scroll_seen.get(n) != Some(o) {
                    incr.box_dirty.insert(*n);
                }
            }
            for n in incr.scroll_seen.keys() {
                if !scroll_offsets.contains_key(n) {
                    incr.box_dirty.insert(*n);
                }
            }
            incr.scroll_seen = scroll_offsets.clone();
            incr.layout_dirty = true;
        }
        // Native media controls paint what the media bindings last reported:
        // not a style or layout input, so a change repaints on its own.
        if !doc.media_ui.is_empty() || !incr.media_ui_seen.is_empty() {
            let now: HashMap<NodeId, [u64; 8]> = doc
                .media_ui
                .iter()
                .map(|(n, u)| (*n, [u.paused as u64, u.time.to_bits(), u.duration.to_bits(), u.muted as u64, u.volume.to_bits(), u.buffered_end.to_bits(), u.blocked as u64, u.starting as u64]))
                .collect();
            if now != incr.media_ui_seen {
                incr.media_ui_seen = now;
                incr.dl_dirty = true;
            }
        }
        if incr.viewport_seen != (viewport.width, viewport.height) {
            incr.viewport_seen = (viewport.width, viewport.height);
            incr.layout_full = true;
            incr.layout_dirty = true;
        }
        if !incr.layout_dirty && !incr.layout_full {
            return false;
        }
        let ctx = LayoutContext {
            doc,
            styles,
            fonts,
            images,
            background_images,
            viewport_width: viewport.width,
            viewport_height: viewport.height,
            scroll_offsets,
            page_scroll: *page_scroll,
        };
        let damage = LayoutDamage { full: incr.layout_full, dirty: std::mem::take(&mut incr.box_dirty) };
        if debug_enabled() {
            eprintln!("[incr] layout: full={} dirty={}", damage.full, damage.dirty.len());
        }
        if damage.full {
            incr.stats.layout_full += 1;
        } else {
            incr.stats.layout_incremental += 1;
        }
        let prev = std::mem::replace(layout, rabbithole_layout::LayoutTree::empty());
        let t = std::time::Instant::now();
        *layout = rabbithole_layout::layout_incremental(prev, &ctx, &damage);
        if debug_enabled() {
            let (h, m, n) = rabbithole_layout::take_cache_stats();
            eprintln!("[incr] layout {:?}: cache hits {h}, misses {m}, fresh {n}", t.elapsed());
        }
        if verify_enabled() && !damage.full {
            let full = rabbithole_layout::layout(&ctx);
            if let Err(e) = check_dump("layout", &full.dump(), &layout.dump()) {
                panic!("RH_VERIFY_INCREMENTAL: {e}");
            }
        }
        incr.layout_full = false;
        incr.layout_dirty = false;
        incr.dl_dirty = true;
        incr.scroll_dep = None;
        incr.clear_rects();
        layout.clamped_scroll
    }

    /// CSS Scroll Anchoring at the end of a suppression window (layout is
    /// up to date; layouts forced by scripts inside a task do not get
    /// here): scroll by the distance the anchor moved unless a suppression
    /// trigger applied, then select the anchor again when the layout
    /// changed or it was invalidated. Nothing to do at the top of the page.
    pub(crate) fn settle_scroll_anchoring(&self, page: &mut Page) {
        if (page.page_scroll != (0.0, 0.0) || !page.scroll_offsets.is_empty()) && page.incr.layout_current() {
            self.scroll_anchoring(page);
        }
    }

    pub(crate) fn scroll_anchoring(&self, page: &mut Page) {
        let layouts = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
        if page.page_scroll.1 <= 0.0 && page.scroll_offsets.is_empty() {
            page.incr.abspos_toggled = false;
            page.scroll_anchor = None;
            page.element_anchors.clear();
            return;
        }
        if page.incr.anchor_fresh && page.incr.anchor_layouts == layouts {
            return;
        }
        let toggled = std::mem::take(&mut page.incr.abspos_toggled);
        // Element scrollers first: their offsets do not move the page's
        // anchor, which lies outside their contents.
        let mut adjusted = Vec::new();
        for (node, anchor) in std::mem::take(&mut page.element_anchors) {
            if toggled {
                continue;
            }
            let Some(dy) = page.layout.scroll_anchor_shift(&page.doc, &page.styles, &anchor) else { continue };
            adjusted.push((node, anchor.offset.1, dy));
        }
        for (node, was, dy) in adjusted {
            let Some(b) = page.layout.box_of(&page.doc, node) else { continue };
            let area = crate::scrolling_area(b);
            let end = b.scroll_end((b.scroll_width.max(area.0), b.scroll_height.max(area.1))).1.max(0.0);
            // (An offset that something else moved since the selection, other
            // than a clamp to a smaller scrolling area, is left alone.)
            if b.scroll_offset.1 != was && b.scroll_offset.1 != b.clamp_scroll_offset((b.scroll_offset.0, was)).1 {
                continue;
            }
            let y = (was + dy).clamp(0.0, end);
            let offset = (b.scroll_offset.0, y);
            if offset == b.scroll_offset && page.scroll_offsets.get(&node) == Some(&offset) {
                continue;
            }
            if debug_enabled() {
                eprintln!("[incr] scroll anchoring of {node:?}: {:.0} -> {y:.0}", b.scroll_offset.1);
            }
            page.scroll_offsets.insert(node, offset);
            page.pointer.scroll_gen = page.pointer.scroll_gen.wrapping_add(1);
            page.anim.tl_pending |= page.anim.has_timelines();
            if page.layout.set_scroll_offset(&page.doc, node, offset) {
                page.incr.scrolled(node, offset);
                page.incr.dl_dirty = true;
            } else {
                page.incr.layout_dirty = true;
                page.incr.box_dirty.insert(node);
            }
            page.scroll_anchored = true;
            if self.scripting {
                page.script.queue_element_scroll(&page.doc, node);
            }
        }
        if page.page_scroll.1 <= 0.0 {
            page.scroll_anchor = None;
        } else if let Some(anchor) = page.scroll_anchor.take() {
            let shift = if toggled { None } else { page.layout.scroll_anchor_shift(&page.doc, &page.styles, &anchor) };
            if let Some(dy) = shift {
                let max_y = (page.layout.height - page.viewport.height).max(0.0);
                let y = (page.page_scroll.1 + dy).clamp(0.0, max_y);
                if y != page.page_scroll.1 {
                    if debug_enabled() {
                        eprintln!("[incr] scroll anchoring: {:.0} -> {y:.0}", page.page_scroll.1);
                    }
                    page.page_scroll.1 = y;
                    page.scroll_anchored = true;
                    page.script.scroll_event_pending = true;
                    page.incr.dl_dirty = true;
                }
            }
        }
        self.select_scroll_anchor(page);
    }

    /// The priority candidate of anchor selection: the focused element
    /// when it is text-editable.
    fn anchor_priority(page: &Page) -> Option<NodeId> {
        page.state.focused.filter(|&n| {
            let Some(el) = page.doc.element(n) else { return false };
            let mutable = el.attr("disabled").is_none() && el.attr("readonly").is_none();
            match el.tag.as_str() {
                "textarea" => mutable,
                "input" => mutable && matches!(el.attr("type").unwrap_or("text").to_ascii_lowercase().as_str(), "text" | "search" | "url" | "tel" | "email" | "password" | "number" | ""),
                _ => page.doc.editing_host(n).is_some(),
            }
        })
    }

    /// Select the scroll anchors in the current (clean) layout.
    pub(crate) fn select_scroll_anchor(&self, page: &mut Page) {
        page.incr.anchor_layouts = page.incr.stats.layout_full + page.incr.stats.layout_incremental;
        page.incr.anchor_fresh = true;
        let focused = Self::anchor_priority(page);
        page.scroll_anchor = page.layout.scroll_anchor(page.page_scroll, &page.doc, &page.styles, focused);
        page.element_anchors.clear();
        for (&node, offset) in &page.scroll_offsets {
            if offset.1 <= 0.0 {
                continue;
            }
            if let Some(anchor) = page.layout.element_scroll_anchor(node, &page.doc, &page.styles, focused) {
                page.element_anchors.push((node, anchor));
            }
        }
    }

    /// Select the anchor of `node` again after it was scrolled (the next
    /// layout selects it otherwise, without an adjustment).
    pub(crate) fn reselect_element_anchor(&self, page: &mut Page, node: NodeId) {
        page.element_anchors.retain(|(n, _)| *n != node);
        if page.incr.layout_current() && !page.doc.has_mutations() {
            let focused = Self::anchor_priority(page);
            if let Some(anchor) = page.layout.element_scroll_anchor(node, &page.doc, &page.styles, focused) {
                page.element_anchors.push((node, anchor));
            }
        } else {
            page.incr.anchor_fresh = false;
        }
    }

    /// A compositor shows promotable animated elements as layers (see
    /// `AnimationState::promote_layers`): the display list is rebuilt when
    /// this changes.
    pub fn set_compositor_layers(&self, page: &mut Page, on: bool) {
        if page.anim.promote_layers != on {
            page.anim.promote_layers = on;
            page.incr.dl_dirty = true;
        }
    }

    /// Does the canvas last marked painted still show the display list,
    /// except for the matrices and opacities of animated runs (see
    /// [`rabbithole_layout::DisplayList::same_but_animation`])? Only then
    /// can a compositor follow the page with new layer properties.
    pub fn only_animation_changed(&self, page: &mut Page) -> bool {
        self.present(page);
        if page.incr.video_frame_pending {
            return false;
        }
        // A GIF that showed another frame since the paint is a change the list
        // does not show (the frame is behind a shared `Arc`). Without one, a
        // picture that animates must not stop a spinner from being followed.
        let pictures_moved = !page.incr.animated.is_empty();
        match (page.incr.canvas, page.incr.painted_dl.as_ref()) {
            (CanvasSync::Current(_), _) => !pictures_moved,
            (CanvasSync::Stale(_), Some(prev)) => page.display_list.same_but_animation_with(prev, pictures_moved),
            _ => false,
        }
    }

    /// Does the page still paint the very display list the embedder last marked painted, with no
    /// animated picture on another frame? The canvas made from it, at the same view and scroll,
    /// is then what a new paint would give. (A list equal to the painted one takes its place: the
    /// next question and the next damage need no comparison.) Ask after [`Engine::present`].
    pub fn painted_list_still_shows(&self, page: &mut Page) -> bool {
        if page.incr.video_frame_pending || !page.incr.animated.is_empty() {
            return false;
        }
        match (page.incr.canvas, page.incr.painted_dl.as_ref()) {
            (CanvasSync::Current(_), _) => true,
            (CanvasSync::Stale(at), Some(prev)) if page.display_list.same_paint(prev) => {
                page.incr.painted_dl = None;
                page.incr.canvas = CanvasSync::Current(at);
                true
            }
            _ => false,
        }
    }

    /// [`Engine::painted_list_still_shows`] for a list that did change since: is every change
    /// outside `canvas` (what the embedder painted) and `viewport`, both in document coordinates,
    /// and outside the last `tail` items, which the embedder keeps as layers? What was painted is
    /// then right as it is, and stays the picture that later changes are measured against.
    pub fn changes_are_unseen(&self, page: &Page, canvas: rabbithole_gfx::Rect, viewport: rabbithole_gfx::Rect, tail: usize) -> bool {
        use rabbithole_gfx::Rect;
        if page.incr.video_frame_pending {
            return false;
        }
        let prev = match (page.incr.canvas, page.incr.painted_dl.as_ref()) {
            (CanvasSync::Current(_), _) => None,
            (CanvasSync::Stale(_), Some(prev)) => Some(prev),
            _ => return false,
        };
        if prev.is_some_and(|prev| !page.display_list.same_tail(prev, tail)) {
            return false;
        }
        [canvas, viewport].iter().all(|area| {
            let at = (area.x, area.y);
            let seen = Rect::new(-2.0, -2.0, area.w + 4.0, area.h + 4.0);
            let list = match prev {
                Some(prev) => rabbithole_layout::display_list_damage(prev, &page.display_list, at),
                None => Some(Vec::new()),
            };
            let (Some(list), Some(pictures)) = (list, page.incr.animated_damage(&page.display_list, at)) else { return false };
            list.iter().chain(&pictures).all(|r| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite() && r.intersect(&seen).is_empty())
        })
    }

    /// Rebuild the display list if layout or paint inputs changed.
    pub fn flush_display_list(&self, page: &mut Page) {
        self.drop_forced_contents(page);
        self.flush_layout(page);
        self.update_content_relevancy(page);
        self.scroll_anchoring(page);
        self.scroll_to_initial_targets(page);
        self.resnap_after_layout(page);
        self.update_scroll_states(page);
        if page.incr.dl_dirty {
            self.rebuild_display_list(page);
        }
    }
}

impl Engine {
    /// Repaint after the page scrolled from `old` to `page.page_scroll`,
    /// given that `canvas` holds the frame painted at `old` (scale 1):
    /// the pixels are shifted and only the exposed strips plus the fixed
    /// and sticky layers are re-rastered. Falls back to a full repaint when
    /// that is not possible. Returns the repainted regions.
    pub fn render_scrolled(&self, page: &mut Page, canvas: &mut rabbithole_gfx::Canvas, old: (f32, f32)) -> Vec<rabbithole_gfx::Rect> {
        use rabbithole_gfx::Rect;
        let new = page.page_scroll;
        let (w, h) = (canvas.width as i64, canvas.height as i64);
        let full = Rect::new(0.0, 0.0, w as f32, h as f32);
        let (dx, dy) = ((new.0 - old.0).round() as i64, (new.1 - old.1).round() as i64);
        let integral = (new.0 - old.0 - dx as f32).abs() < 1e-3 && (new.1 - old.1 - dy as f32).abs() < 1e-3;
        self.present(page);
        let synced = matches!(page.incr.canvas, CanvasSync::Current(s) | CanvasSync::Stale(s) if s == old);
        if !synced || !integral || dx.abs() >= w || dy.abs() >= h || page.incr.depends_on_page_scroll(&page.layout) {
            self.render(page, canvas, new.0, new.1);
            page.incr.painted_dl = None;
            page.incr.animated.clear();
            page.incr.canvas = CanvasSync::Current(new);
            return vec![full];
        }
        // Shift the old pixels: content moves by (-dx, -dy).
        let row = w as usize;
        let data = &mut canvas.data;
        let copy_row = |data: &mut Vec<u32>, src_y: i64, dst_y: i64| {
            let (s0, d0) = (src_y as usize * row, dst_y as usize * row);
            if dx >= 0 {
                let n = (w - dx) as usize;
                data.copy_within(s0 + dx as usize..s0 + dx as usize + n, d0);
            } else {
                let n = (w + dx) as usize;
                data.copy_within(s0..s0 + n, d0 + (-dx) as usize);
            }
        };
        if dy >= 0 {
            for y in 0..h - dy {
                copy_row(data, y + dy, y);
            }
        } else {
            for y in (-dy..h).rev() {
                copy_row(data, y + dy, y);
            }
        }
        let mut damage = Vec::new();
        if dy > 0 {
            damage.push(Rect::new(0.0, (h - dy) as f32, w as f32, dy as f32));
        } else if dy < 0 {
            damage.push(Rect::new(0.0, 0.0, w as f32, (-dy) as f32));
        }
        if dx > 0 {
            damage.push(Rect::new((w - dx) as f32, 0.0, dx as f32, h as f32));
        } else if dx < 0 {
            damage.push(Rect::new(0.0, 0.0, (-dx) as f32, h as f32));
        }
        // Fixed boxes stay put while their shifted copies moved; sticky
        // boxes move by their own displacement. Inflate for shadows.
        const SLOP: f32 = 48.0;
        let inflate = |r: Rect| Rect::new(r.x - SLOP, r.y - SLOP, r.w + 2.0 * SLOP, r.h + 2.0 * SLOP);
        for r in &page.display_list.fixed_bounds {
            damage.push(inflate(*r));
            damage.push(inflate(r.translate(-dx as f32, -dy as f32)));
        }
        let vp = (page.viewport.width, page.viewport.height);
        for p in &page.display_list.sticky {
            let (ox, oy) = p.offset(Rect::new(old.0, old.1, vp.0, vp.1));
            let (nx, ny) = p.offset(Rect::new(new.0, new.1, vp.0, vp.1));
            // Where the old copy landed after the shift, and where it goes.
            damage.push(inflate(p.bounds.translate(ox - new.0, oy - new.1)));
            damage.push(inflate(p.bounds.translate(nx - new.0, ny - new.1)));
        }
        // Display list changes not painted yet.
        if let (CanvasSync::Stale(_), Some(prev)) = (page.incr.canvas, page.incr.painted_dl.as_ref()) {
            match rabbithole_layout::display_list_damage(prev, &page.display_list, new) {
                Some(d) => damage.extend(d),
                None => damage = vec![full],
            }
        }
        match page.incr.animated_damage(&page.display_list, new) {
            Some(d) => damage.extend(d),
            None => damage = vec![full],
        }
        page.incr.painted_dl = None;
        page.incr.animated.clear();
        page.incr.canvas = CanvasSync::Current(new);
        let damage: Vec<Rect> = damage.into_iter().map(|r| r.intersect(&full)).filter(|r| !r.is_empty()).collect();
        self.repaint_regions(page, canvas, &damage, 1.0, rabbithole_gfx::Color::WHITE);
        damage
    }

    /// Repaint the page into `canvas` (scale 1) touching only what changed
    /// since the last `render_damage` / `render_scrolled` call: the
    /// rectangles where the old and new display lists differ. The first
    /// call (or after a scroll not done through `render_scrolled`) paints
    /// everything. Returns the repainted device rectangles.
    pub fn render_damage(&self, page: &mut Page, canvas: &mut rabbithole_gfx::Canvas) -> Vec<rabbithole_gfx::Rect> {
        self.render_damage_scaled(page, canvas, 1.0)
    }

    /// [`Engine::render_damage`] for a canvas holding the page magnified by
    /// `scale`: the display list damage (CSS px) is repainted as whole device
    /// pixels, the same pixels as [`Engine::render_scaled`]. Returns the
    /// repainted device rectangles.
    pub fn render_damage_scaled(&self, page: &mut Page, canvas: &mut rabbithole_gfx::Canvas, scale: f32) -> Vec<rabbithole_gfx::Rect> {
        self.render_damage_scaled_over(page, canvas, scale, rabbithole_gfx::Color::WHITE)
    }

    /// [`Engine::render_damage_scaled`] over `backdrop`, the same as for the
    /// last paint into `canvas`.
    pub(crate) fn render_damage_scaled_over(&self, page: &mut Page, canvas: &mut rabbithole_gfx::Canvas, scale: f32, backdrop: rabbithole_gfx::Color) -> Vec<rabbithole_gfx::Rect> {
        use rabbithole_gfx::Rect;
        self.present(page);
        let scroll = page.page_scroll;
        let full = Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32);
        let css_full = Rect::new(0.0, 0.0, canvas.width as f32 / scale, canvas.height as f32 / scale);
        let damage = match (page.incr.canvas, page.incr.painted_dl.as_ref()) {
            (CanvasSync::Current(s), _) if s == scroll => Vec::new(),
            (CanvasSync::Stale(s), Some(prev)) if s == scroll => match rabbithole_layout::display_list_damage(prev, &page.display_list, scroll) {
                Some(d) => d.into_iter().map(|r| r.intersect(&css_full)).filter(|r| !r.is_empty())
                    .map(|r| Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale)).collect(),
                None => vec![full],
            },
            _ => vec![full],
        };
        let damage = if damage.len() == 1 && damage[0] == full { damage } else {
            match page.incr.animated_damage(&page.display_list, scroll) {
                Some(d) => damage.into_iter().chain(d.into_iter().map(|r| r.intersect(&css_full)).filter(|r| !r.is_empty())
                    .map(|r| Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale))).collect(),
                None => vec![full],
            }
        };
        page.incr.painted_dl = None;
        page.incr.animated.clear();
        page.incr.canvas = CanvasSync::Current(scroll);
        if damage.len() == 1 && damage[0] == full {
            self.render_scaled_over(page, canvas, scroll, scale, backdrop);
        } else {
            self.repaint_regions(page, canvas, &damage, scale, backdrop);
        }
        damage
    }

    /// For embedders that rasterize the display list themselves (scaled
    /// or overscanned canvases): the regions, in CSS px relative to
    /// `origin` (the document point at the canvas' top-left corner), where
    /// the display list changed since [`Engine::mark_painted`] was called
    /// with the same origin. `Some(empty)`: nothing changed; `None`:
    /// unknown, repaint everything. With fixed content, pass the unchanged
    /// viewport scroll to both calls and translate the result to the canvas.
    pub fn paint_damage_since(&self, page: &mut Page, origin: (f32, f32)) -> Option<Vec<rabbithole_gfx::Rect>> {
        self.paint_damage_detail(page, origin).map(|d| d.0)
    }

    /// [`Engine::paint_damage_since`] for an embedder that paints only
    /// `window` (CSS px relative to `origin`): damage elsewhere is left out.
    pub fn paint_damage_since_in(&self, page: &mut Page, origin: (f32, f32), window: rabbithole_gfx::Rect) -> Option<Vec<rabbithole_gfx::Rect>> {
        rabbithole_layout::with_damage_window(window, || self.paint_damage_since(page, origin))
    }

    /// [`Engine::paint_damage_since`] and whether the display list itself
    /// changed since then (`false`: only animated pictures stepped inside an
    /// otherwise equal list, so what is derived from the items' places, such as
    /// an item index, still holds).
    pub fn paint_damage_detail(&self, page: &mut Page, origin: (f32, f32)) -> Option<(Vec<rabbithole_gfx::Rect>, bool)> {
        self.present(page);
        let list = match (page.incr.canvas, page.incr.painted_dl.as_ref()) {
            (CanvasSync::Current(s), _) if s == origin => Some(Vec::new()),
            (CanvasSync::Stale(s), Some(prev)) if s == origin && page.incr.video_frame_pending =>
                rabbithole_layout::video_display_list_damage(prev, &page.display_list, origin),
            (CanvasSync::Stale(s), Some(prev)) if s == origin => rabbithole_layout::display_list_damage(prev, &page.display_list, origin),
            _ => None,
        }?;
        let list_changed = !list.is_empty();
        if list.is_empty() && page.incr.animated.is_empty() {
            return Some((list, false));
        }
        let pictures = page.incr.animated_damage(&page.display_list, origin)?;
        // (Joined rectangles and those of the pictures may cut a 3D group again.)
        let all = rabbithole_layout::merge_damage(list.into_iter().chain(pictures).collect());
        Some((rabbithole_layout::hold_groups_moved(&page.display_list.items, all, origin, None)?, list_changed))
    }

    /// [`Engine::paint_damage_detail`] for an embedder whose canvas holds only the first items of the
    /// list, `old` of the list it was painted from (`None`: all of them) and `new` of this one.
    /// `None` also when the canvas looks the same with another number of items.
    pub fn paint_damage_of_base(&self, page: &mut Page, origin: (f32, f32), old: Option<usize>, new: usize) -> Option<(Vec<rabbithole_gfx::Rect>, bool)> {
        self.present(page);
        let before = match (page.incr.canvas, page.incr.painted_dl.as_ref()) {
            (CanvasSync::Current(s), _) if s == origin => &page.display_list,
            (CanvasSync::Stale(s), Some(prev)) if s == origin => prev,
            _ => return None,
        };
        let before = &before.items[..];
        let before = match old { Some(n) => before.get(..n)?, None => before };
        let now = page.display_list.items.get(..new)?;
        let list = if page.incr.video_frame_pending { rabbithole_layout::video_items_damage(before, now, origin) } else { rabbithole_layout::items_damage(before, now, origin) }?;
        if list.is_empty() && before.len() != now.len() { return None; }
        let list_changed = !list.is_empty();
        let pictures = page.incr.animated_damage(&page.display_list, origin)?;
        let all = rabbithole_layout::merge_damage(list.into_iter().chain(pictures).collect());
        Some((rabbithole_layout::hold_groups_moved(now, all, origin, None)?, list_changed))
    }

    /// Diagnostics (scroll statistics): why [`Engine::paint_damage_since`]
    /// may answer `None` for `origin`.
    pub fn paint_damage_diag(&self, page: &Page, origin: (f32, f32)) -> String {
        match (page.incr.canvas, page.incr.painted_dl.as_ref()) {
            (CanvasSync::Unknown, _) => "sync=unknown".to_string(),
            (CanvasSync::Current(s), _) => format!("sync=current origin_match={}", s == origin),
            (CanvasSync::Stale(s), None) => format!("sync=stale-no-list origin_match={}", s == origin),
            (CanvasSync::Stale(s), Some(prev)) => format!("sync=stale origin_match={} video={} {}", s == origin, page.incr.video_frame_pending, rabbithole_layout::display_list_damage_diag(prev, &page.display_list, origin)),
        }
    }

    /// The embedder's canvas now shows the current display list painted
    /// with its top-left corner at document point `origin`.
    pub fn mark_painted(&self, page: &mut Page, origin: (f32, f32)) {
        page.incr.painted_dl = None;
        page.incr.animated.clear();
        page.incr.canvas = CanvasSync::Current(origin);
    }

    pub(crate) fn repaint_regions(&self, page: &Page, canvas: &mut rabbithole_gfx::Canvas, damage: &[rabbithole_gfx::Rect], scale: f32, backdrop: rabbithole_gfx::Color) {
        use rabbithole_gfx::Rect;
        let scroll = page.page_scroll;
        let damage = rabbithole_layout::merge_damage(damage.to_vec());
        // Mostly everything: one full pass is cheaper than several clipped.
        let area: f32 = damage.iter().map(|r| r.w * r.h).sum();
        if area > 0.6 * canvas.width as f32 * canvas.height as f32 {
            self.render_scaled_over(page, canvas, scroll, scale, backdrop);
            return;
        }
        let scaled = (scale - 1.0).abs() > 1e-3;
        for r in &damage {
            // Snap to whole pixels so the repaint covers what it clips.
            let r = Rect::new(r.x.floor(), r.y.floor(), (r.right().ceil() - r.x.floor()).max(0.0), (r.bottom().ceil() - r.y.floor()).max(0.0));
            canvas.push_clip(r);
            canvas.fill_rect(r, backdrop);
            if page.background.a == 255 {
                canvas.fill_rect(r, page.background);
            }
            // (The clip stays: scaled back, `css` can reach a hair further, and
            // what is translucent there would be painted twice.)
            if scaled {
                canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
                let css = Rect::new(r.x / scale, r.y / scale, r.w / scale, r.h / scale);
                rabbithole_layout::paint_region(&page.display_list, canvas, &page.fonts, scroll.0, scroll.1, css);
                canvas.pop_transform();
            } else {
                rabbithole_layout::paint_region(&page.display_list, canvas, &page.fonts, scroll.0, scroll.1, r);
            }
            canvas.pop_clip();
        }
    }
}

/// Some image layout reads shows one of the images `urls` names: a content
/// image (of `::before`, `::after`, `::marker` or an element replaced by
/// `content: <image>`) or a `shape-outside` image.
fn generated_content_uses(styles: &rabbithole_style::StyledTree, urls: &HashSet<&str>) -> bool {
    if urls.is_empty() {
        return false;
    }
    // Plain loops over every element's style: this runs on each change of
    // the background image set, and the iterator-adapter form was not
    // reliably inlined.
    for list in [&styles.before, &styles.after, &styles.marker, &styles.styles] {
        for s in list.iter().flatten() {
            if style_uses_urls(s, urls) {
                return true;
            }
        }
    }
    false
}

#[inline]
fn style_uses_urls(s: &rabbithole_style::ComputedStyle, urls: &HashSet<&str>) -> bool {
    let mut used = false;
    s.content.for_each_url(&mut |u| used |= urls.contains(u.as_str()));
    // (A shape image moves the lines around its float.)
    if let Some(image) = crate::images::shape_image(s) {
        image.for_each_url(&mut |u| used |= urls.contains(crate::images::mask_key(u).as_str()));
    }
    if let Some(image) = s.list_style_image.as_deref() {
        image.for_each_url(&mut |u| used |= urls.contains(u.as_str()));
    }
    used
}

fn se_state_differs(se: &StyleEngine, state: &rabbithole_css::MatchState) -> bool {
    se.state() != state
}

/// The query containers of a layout tree with their content-box sizes.
fn collect_containers(
    root: &rabbithole_layout::LayoutBox,
    html: Option<NodeId>,
    root_style: Option<&rabbithole_style::ComputedStyle>,
    previous: &HashMap<NodeId, rabbithole_css::container::ContainerInfo>,
    motion: Option<(NodeId, (f32, f32))>,
    applied_fallbacks: &HashMap<rabbithole_layout::AnchorKey, String>,
    snapshots: &HashMap<NodeId, crate::snap::ScrollSnapshot>,
) -> HashMap<NodeId, rabbithole_css::container::ContainerInfo> {
    use rabbithole_css::container::{AnchoredInfo, ContainerInfo, ScrollInfo};
    let mut out = HashMap::new();
    let mut stack = vec![root];
    // `ch`, `ex` and `ic` come in em: container queries want px.
    let units = |s: &rabbithole_style::ComputedStyle| {
        let (ch, ex, ic) = rabbithole_style::values::font_units(s);
        let z = if s.effective_zoom > 0.0 { s.effective_zoom } else { 1.0 };
        let cap = rabbithole_style::values::font_cap_height(s).unwrap_or(0.7);
        ((ch * s.font_size) / z, (ex * s.font_size) / z, (ic * s.font_size) / z, cap * s.font_size / z, s.line_height_px() / z)
    };
    let (root_fs, root_units) = match root_style {
        Some(s) => (s.unzoomed_font_size(), units(s)),
        None => (16.0, (8.0, 8.0, 16.0, 11.2, 18.0)),
    };
    while let Some(b) = stack.pop() {
        let s = &b.style;
        // (Size containment, hence a size container, does not apply to
        // tables and their internal boxes.)
        let table_like = matches!(
            s.display,
            rabbithole_style::Display::Table | rabbithole_style::Display::InlineTable | rabbithole_style::Display::TableCell | rabbithole_style::Display::TableRow
                | rabbithole_style::Display::TableRowGroup | rabbithole_style::Display::TableHeaderGroup | rabbithole_style::Display::TableFooterGroup
                | rabbithole_style::Display::TableColumn | rabbithole_style::Display::TableColumnGroup
        );
        if (s.container_inline && !table_like) || s.container_scroll_state || s.container_anchored {
            if let Some(n) = b.node {
                // Vertical subtrees are laid out transposed (logical
                // width = inline size).
                let (mut width, mut height) = if s.layout_transposed { (b.content_rect.h, b.content_rect.w) } else { (b.content_rect.w, b.content_rect.h) };
                // An inline-size container's block size cannot be queried:
                // leave it out so content growing inside it is no change.
                if !s.container_size {
                    if s.writing_mode.is_vertical() { width = 0.0 } else { height = 0.0 }
                }
                // (Queries compare unzoomed lengths: the container's `zoom` is divided out.)
                let zoom = if s.effective_zoom > 0.0 { s.effective_zoom } else { 1.0 };
                width /= zoom;
                height /= zoom;
                let (ch, ex, ic, cap, lh) = units(s);
                let scroll_state = s.container_scroll_state.then(|| {
                    use rabbithole_style::{Direction, WritingMode};
                    let rtl = s.direction == Direction::Rtl;
                    let (bs, be, is, ie) = match s.writing_mode {
                        WritingMode::HorizontalTb => (0, 2, 3, 1),
                        WritingMode::VerticalRl => (1, 3, 0, 2),
                        WritingMode::VerticalLr => (3, 1, 0, 2),
                        WritingMode::SidewaysLr => (3, 1, 2, 0),
                    };
                    let (is, ie) = if rtl { (ie, is) } else { (is, ie) };
                    let mut info = ScrollInfo { logical: [bs, be, is, ie], ..Default::default() };
                    if b.scroll_container {
                        let area = super::scrolling_area(b);
                        let (ex, ey) = b.scroll_end((b.scroll_width.max(area.0), b.scroll_height.max(area.1)));
                        let (ox, oy) = b.scroll_offset;
                        let available = [oy > ey.min(0.0) + 0.5, ox < ex.max(0.0) - 0.5, oy < ey.max(0.0) - 0.5, ox > ex.min(0.0) + 0.5];
                        // In a turned box layout x runs along the inline
                        // axis and y along the block axis.
                        let sides = if s.layout_transposed {
                            if rtl { [bs, is, be, ie] } else { [bs, ie, be, is] }
                        } else { [0, 1, 2, 3] };
                        for (i, edge) in sides.into_iter().enumerate() {
                            info.scrollable[edge] = available[i];
                        }
                    }
                    if b.scroll_container || Some(n) == html {
                        // CSS Conditional 5: scrolled tracks the last
                        // relative motion independently on each axis.
                        // A resize, anchoring or an absolute scroll can
                        // change the offset without changing this state.
                        if let Some(old) = previous.get(&n).and_then(|c| c.scroll_state.as_ref()) {
                            info.scrolled = old.scrolled;
                        }
                        if let Some((_, (dx, dy))) = motion.filter(|(node, _)| *node == n) {
                            if dx != 0.0 {
                                info.scrolled[1] = dx > 0.0;
                                info.scrolled[3] = dx < 0.0;
                            }
                            if dy != 0.0 {
                                info.scrolled[0] = dy < 0.0;
                                info.scrolled[2] = dy > 0.0;
                            }
                        }
                    }
                    if let Some(s) = snapshots.get(&n) {
                        info.stuck = s.stuck;
                        info.snapped = s.snapped;
                        if let Some(sides) = s.root_scrollable {
                            info.scrollable = sides;
                        }
                    }
                    info
                });
                out.entry(n).or_insert_with(|| ContainerInfo {
                    width,
                    height,
                    both_axes: s.container_size,
                    vertical: s.writing_mode.is_vertical(),
                    names: s.container_names.as_deref().cloned().unwrap_or_default(),
                    font_size: s.font_size / zoom,
                    no_size: !s.container_inline || table_like,
                    ex,
                    ch,
                    ic,
                    cap,
                    lh,
                    root_font_size: root_fs,
                    root_ch: root_units.0,
                    root_ex: root_units.1,
                    root_ic: root_units.2,
                    root_cap: root_units.3,
                    root_lh: root_units.4,
                    scroll_state,
                    anchored: s.container_anchored.then(|| AnchoredInfo { fallback: applied_fallbacks.get(&(n, None)).cloned() }),
                });
            }
        }
        stack.extend(b.children.iter());
    }
    out
}

/// Layout damage implied by DOM mutations (independent of style changes):
/// changed text, child lists and attributes (replaced elements, list
/// markers, form controls...).
/// Whether `n` is an element of the SVG namespace (part of an inline
/// `<svg>` drawing).
/// An animation changed the style of `node`: when it is inside a rendered
/// inline `<svg>`, draw that one again when the page is presented.
/// Return whether the node is inside a replaced image. Only the root
/// can affect the surrounding boxes.
pub(crate) fn redraw_inline_svg(page: &mut Page, node: NodeId) -> bool {
    if page.incr.inline_svgs.is_empty() || !in_svg(&page.doc, node) {
        return false;
    }
    // A named drawing or one of its ancestors can also be used from
    // outside this image, e.g. as the clip path of an HTML element.
    let mut addressable = false;
    let mut top = None;
    let mut cur = Some(node);
    while let Some(c) = cur {
        if page.doc.is_element(c, "svg") {
            top = Some(c);
        } else if in_svg(&page.doc, c) && page.doc.attr(c, "id").is_some() {
            addressable = true;
        }
        cur = page.doc.parent(c);
    }
    let Some(t) = top.filter(|t| page.incr.inline_svgs.contains(t)) else { return false };
    let Page { images, incr, .. } = page;
    let Some(svg) = incr.svg_trees.get_mut(&t) else { return false };
    svg.tree = None;
    match incr.pending_svgs.iter_mut().find(|p| p.node == t && images.get(&t).is_some_and(|i| Arc::ptr_eq(i, &p.placeholder))) {
        Some(p) => p.tree = None,
        None => {
            let Some(image) = images.get(&t) else { return false };
            incr.pending_svgs.push(crate::present::PendingSvg::redraw(t, image.clone(), svg.kind));
        }
    }
    if addressable {
        // Other boxes consuming the resource keep their positions but
        // their painted outlines and hit-test clips need to be updated.
        incr.invalidate_display_list();
    }
    node != t && page.layout.box_of(&page.doc, t).is_some_and(|b| b.image.is_some() && b.children.is_empty())
}

/// The ids under which a changed part of an SVG drawing can be used from
/// another one: those of the changed elements, of the elements around them,
/// and of what was inserted or removed.
fn changed_svg_ids<'a>(doc: &'a Document, log: &'a MutationLog, restyled: &[NodeId]) -> HashSet<&'a str> {
    let mut ids = HashSet::new();
    let id_of = |n: NodeId| doc.element(n).filter(|e| e.ns == rabbithole_dom::Namespace::Svg).and_then(|e| e.id());
    // (Nodes are looked at once: insertions list a subtree and its parts.)
    let (mut around, mut below) = (HashSet::new(), HashSet::new());
    let mut outward = |n: NodeId, ids: &mut HashSet<&'a str>| {
        let mut cur = Some(n);
        while let Some(c) = cur.filter(|&c| in_svg(doc, c) && around.insert(c)) {
            ids.extend(id_of(c));
            cur = doc.parent(c);
        }
    };
    for m in &log.entries {
        match m {
            Mutation::Attr { node, name, old } => {
                if name == "id" && in_svg(doc, *node) {
                    ids.extend(old.as_deref());
                }
                outward(*node, &mut ids);
            }
            Mutation::Node { node } => outward(*node, &mut ids),
            Mutation::Text { node } => {
                if let Some(p) = doc.parent(*node) {
                    outward(p, &mut ids);
                }
            }
            Mutation::Children { parent, child } => {
                outward(*parent, &mut ids);
                let mut stack = vec![*child];
                while let Some(n) = stack.pop() {
                    if n < doc.nodes.len() && below.insert(n) {
                        ids.extend(id_of(n));
                        stack.extend(doc.children(n));
                    }
                }
            }
        }
    }
    for &n in restyled {
        outward(n, &mut ids);
    }
    ids
}

fn in_svg(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Svg)
}

/// Is the text of attribute `name` in the generated content of `node`
/// (`content: attr(name)`)? Its computed style is the same whatever the text.
fn shows_attr(styles: &rabbithole_style::StyledTree, node: NodeId, name: &str) -> bool {
    use rabbithole_css::PseudoElement;
    let shows = |s: &rabbithole_style::ComputedStyle| match &s.content {
        rabbithole_style::Content::Items(items) => items.iter().any(|i| matches!(i, rabbithole_style::ContentItem::Attr(a) if a.eq_ignore_ascii_case(name))),
        _ => false,
    };
    styles.get(node).is_some_and(|s| shows(s))
        || [PseudoElement::Before, PseudoElement::After, PseudoElement::Marker].into_iter().any(|p| styles.pseudo(node, p).is_some_and(|s| shows(s)))
}

/// Does `node` (or its generated content), of style `s`, ask for one of the
/// web fonts `unloaded`? A font named after the generic family is asked for
/// by the characters that family can lack.
fn asks_for_family(doc: &Document, s: &rabbithole_style::ComputedStyle, node: NodeId, unloaded: &HashSet<String>) -> bool {
    let needs = |text: &str| text.chars().any(|c| crate::needs_font_after_generic(c as u32, s.font_family));
    s.font_family_list.iter().any(|f| {
        let after = f.strip_prefix(rabbithole_gfx::AFTER_GENERIC);
        unloaded.contains(&after.unwrap_or(f).trim_matches('"').to_ascii_lowercase())
            && (after.is_none() || match &s.content {
                rabbithole_style::Content::Items(items) => items.iter().any(|i| matches!(i, rabbithole_style::ContentItem::String(t) if needs(t))),
                _ => doc.children(node).any(|n| matches!(&doc.node(n).data, rabbithole_dom::NodeData::Text(t) if needs(t))),
            })
    })
}

fn damage_from_log(doc: &Document, styles: &rabbithole_style::StyledTree, log: &MutationLog, dirty: &mut HashSet<NodeId>, full: &mut bool) {
    if log.overflow {
        *full = true;
        return;
    }
    // No style changed in this flush: attributes that act only through
    // styles cannot have moved anything. (With style changes they damage
    // as before: boxes such as anchor-positioned ones depend on others
    // without changing style themselves.)
    let style_quiet = dirty.is_empty();
    let shadow = !doc.shadow_roots.is_empty();
    // Boxes follow the flat tree: a shadow root's children are laid out in
    // its host, a host's light children in the slots they are assigned to.
    let boxed = |n: NodeId| if shadow { doc.shadow_host(n).unwrap_or(n) } else { n };
    let add_with_children = |n: NodeId, dirty: &mut HashSet<NodeId>| {
        let n = boxed(n);
        dirty.insert(n);
        if !shadow {
            dirty.extend(doc.child_elements(n));
            return;
        }
        dirty.extend(doc.flat_child_elements(n));
        if let Some(root) = doc.shadow_root(n) {
            // Light children (re)assigned: their slots hold the boxes.
            dirty.extend(doc.descendants(root).filter(|&d| doc.is_element(d, "slot")));
        }
    };
    let host_slots = |host: NodeId, dirty: &mut HashSet<NodeId>| {
        if let Some(root) = doc.shadow_root(host) {
            dirty.insert(host);
            dirty.extend(doc.descendants(root).filter(|&d| doc.is_element(d, "slot")));
        }
    };
    // Nothing in a `<head>` that is not displayed has a box (the links,
    // scripts and styles pages keep adding there), or had one: a change of
    // its display is a style change, and damages it.
    let head = doc.head().filter(|&h| styles.styles.get(h).and_then(|s| s.as_ref()).is_some_and(|s| s.display.is_none()));
    let unboxed = |n: NodeId| head.is_some_and(|h| n == h || doc.parent(n) == Some(h));
    let mut parents_done: HashSet<NodeId> = HashSet::new();
    // Numbered list markers count their `li` siblings: an inserted or
    // removed child renumbers the ordinal markers after it (all of them in
    // reversed lists, or when the removed child's place is unknown).
    // Bullets do not depend on position.
    let ordinal = |n: NodeId| {
        styles.styles.get(n).and_then(|s| s.as_ref()).is_none_or(|s| {
            !matches!(s.list_style_type, rabbithole_style::ListStyleType::None | rabbithole_style::ListStyleType::Disc | rabbithole_style::ListStyleType::Circle | rabbithole_style::ListStyleType::Square)
        })
    };
    let mut renumbered: HashSet<NodeId> = HashSet::new();
    let mut renumbered_all: HashSet<NodeId> = HashSet::new();
    for m in &log.entries {
        match m {
            Mutation::Attr { node, .. } | Mutation::Node { node } if unboxed(*node) => {}
            Mutation::Children { parent, .. } if unboxed(*parent) => {}
            Mutation::Text { node } if doc.parent(*node).is_some_and(&unboxed) => {}
            Mutation::Attr { node, name, .. } => {
                // These reach the boxes of HTML elements only through their
                // styles: when no style changed, the boxes stay as they are.
                let style_only = matches!(name.as_str(), "class" | "id" | "style" | "title" | "role" | "tabindex")
                    || (name.starts_with("data-") && !name.starts_with("data-rh-"))
                    || name.starts_with("aria-");
                if style_only && style_quiet && doc.element(*node).is_some_and(|e| e.ns == rabbithole_dom::Namespace::Html) && !shows_attr(styles, *node, name) {
                    continue;
                }
                add_with_children(*node, dirty);
                if name == "value" {
                    if let Some(p) = doc.parent(*node) {
                        add_with_children(p, dirty);
                    }
                }
                if shadow {
                    if let Some(p) = doc.parent(*node) {
                        if name == "slot" {
                            host_slots(p, dirty);
                        }
                    }
                    if name == "name" && doc.is_element(*node, "slot") {
                        if let Some(h) = doc.containing_shadow_root(*node).and_then(|r| doc.shadow_host(r)) {
                            add_with_children(h, dirty);
                        }
                    }
                }
            }
            Mutation::Children { parent, child } => {
                if doc.element(boxed(*parent)).is_none() {
                    if debug_enabled() {
                        eprintln!("[incr] full layout: child list of a non-element ({:?}) changed", doc.tag(*parent));
                    }
                    *full = true;
                    continue;
                }
                let p = boxed(*parent);
                dirty.insert(p);
                dirty.insert(*child);
                // (What depends on the parent alone, once per parent.)
                let inserted = doc.parent(*child) == Some(*parent);
                if !doc.is_element(*child, "li") {
                    // Markers count `li` elements only.
                } else if inserted && doc.attr(*parent, "reversed").is_none() {
                    // Walk the following siblings until one an earlier
                    // mutation already walked from.
                    renumbered.insert(*child);
                    let mut s = doc.next_sibling(*child);
                    while let Some(n) = s {
                        if !renumbered.insert(n) {
                            break;
                        }
                        if doc.is_element(n, "li") && ordinal(n) {
                            dirty.insert(n);
                        }
                        s = doc.next_sibling(n);
                    }
                } else if renumbered_all.insert(*parent) {
                    dirty.extend(doc.child_elements(*parent).filter(|&c| doc.is_element(c, "li") && ordinal(c)));
                }
                // Other children keep their boxes (the parent's box is
                // rebuilt around them).
                if parents_done.insert(*parent) {
                    if shadow && p == *parent {
                        // A light child of a host is laid out in its slot.
                        host_slots(p, dirty);
                    }
                }
                if shadow && doc.element(*child).is_some() && doc.descendants(*child).any(|d| doc.is_element(d, "slot")) {
                    if let Some(h) = doc.containing_shadow_root(*parent).and_then(|r| doc.shadow_host(r)) {
                        add_with_children(h, dirty);
                    }
                }
            }
            Mutation::Text { node } => {
                if let Some(p) = doc.parent(*node) {
                    dirty.insert(boxed(p));
                    if shadow {
                        host_slots(p, dirty);
                    }
                }
            }
            Mutation::Node { node } => {
                add_with_children(*node, dirty);
                if let Some(p) = doc.parent(*node) {
                    dirty.insert(boxed(p));
                    if shadow {
                        host_slots(p, dirty);
                    }
                }
            }
        }
    }
}

/// The same for the custom properties, which can differ where no declaration reads them.
fn check_vars(doc: &Document, inc: &rabbithole_style::StyledTree, engine: &StyleEngine, full: &StyleEngine, animated: &dyn Fn(NodeId) -> bool) -> Result<(), String> {
    let nodes = (Document::ROOT..doc.nodes.len()).filter(|&n| doc.is_connected(n) && doc.element(n).is_some() && doc.ancestor_or_self(n, animated).is_none());
    match engine.custom_properties_differ(full, inc, nodes) {
        Some(n) => Err(format!("custom properties of <{}> (node {n}) differ from a full restyle", doc.tag(n).unwrap_or("?"))),
        None => Ok(()),
    }
}

/// Compare incremental and full styles. Elements with animation effects
/// (and their subtrees, which inherit animated values) hold animated
/// values a full restyle does not compute: `animated` skips them.
fn check_styles(doc: &Document, inc: &rabbithole_style::StyledTree, full: &rabbithole_style::StyledTree, animated: &dyn Fn(NodeId) -> bool) -> Result<(), String> {
    for n in rabbithole_dom::Document::ROOT..doc.nodes.len() {
        if !doc.is_connected(n) || doc.element(n).is_none() {
            continue;
        }
        if doc.ancestor_or_self(n, animated).is_some() {
            continue;
        }
        let pairs = [
            ("style", inc.styles.get(n).cloned().flatten(), full.styles.get(n).cloned().flatten()),
            ("::before", inc.before.get(n).cloned().flatten(), full.before.get(n).cloned().flatten()),
            ("::after", inc.after.get(n).cloned().flatten(), full.after.get(n).cloned().flatten()),
            ("::marker", inc.marker.get(n).cloned().flatten(), full.marker.get(n).cloned().flatten()),
            ("::first-letter", inc.first_letter.get(n).cloned().flatten(), full.first_letter.get(n).cloned().flatten()),
            ("::first-line", inc.first_line.get(n).cloned().flatten(), full.first_line.get(n).cloned().flatten()),
        ];
        for (what, a, b) in pairs {
            let same = match (&a, &b) {
                (Some(a), Some(b)) => **a == **b,
                (None, None) => true,
                _ => false,
            };
            let pseudo = match what {
                "::before" => Some(rabbithole_css::PseudoElement::Before),
                "::after" => Some(rabbithole_css::PseudoElement::After),
                "::marker" => Some(rabbithole_css::PseudoElement::Marker),
                "::first-letter" => Some(rabbithole_css::PseudoElement::FirstLetter),
                "::first-line" => Some(rabbithole_css::PseudoElement::FirstLine),
                _ => None,
            };
            if !same && !pseudo.is_some_and(|p| rabbithole_script::pseudo_key(n, Some(p)).is_some_and(animated)) {
                let path: Vec<String> = {
                    let mut v = Vec::new();
                    let mut cur = Some(n);
                    while let Some(c) = cur {
                        if let Some(e) = doc.element(c) {
                            v.push(format!("{}{}", e.tag, e.attr("class").map(|c| format!(".{}", c.replace(' ', "."))).unwrap_or_default()));
                        }
                        cur = doc.parent(c);
                    }
                    v.reverse();
                    v
                };
                let diff = match (&a, &b) {
                    (Some(a), Some(b)) => style_diff(a, b),
                    _ => format!("incremental {:?} vs full {:?}", a.is_some(), b.is_some()),
                };
                return Err(format!("{what} mismatch at node {n} ({}): {diff}", path.join(" > ")));
            }
        }
    }
    Ok(())
}

/// Field-level difference of two styles (via their Debug output).
fn style_diff(a: &rabbithole_style::ComputedStyle, b: &rabbithole_style::ComputedStyle) -> String {
    let da = format!("{a:#?}");
    let db = format!("{b:#?}");
    let mut out = String::new();
    for (la, lb) in da.lines().zip(db.lines()) {
        if la != lb {
            out.push_str(&format!("\n  incremental: {}\n  full:        {}", la.trim(), lb.trim()));
            if out.len() > 2000 {
                break;
            }
        }
    }
    out
}

/// Compare two layout dumps, tolerating float noise from translating
/// reused subtrees instead of laying them out again.
fn check_dump(what: &str, full: &str, inc: &str) -> Result<(), String> {
    if full == inc {
        return Ok(());
    }
    let (fl, il): (Vec<&str>, Vec<&str>) = (full.lines().collect(), inc.lines().collect());
    // Line 0 (document size) last: the first differing box says more.
    for i in (1..fl.len().max(il.len())).chain(std::iter::once(0)) {
        let (a, b) = (fl.get(i).copied().unwrap_or("<missing>"), il.get(i).copied().unwrap_or("<missing>"));
        if a != b && !numbers_close(a, b) {
            let from = i.saturating_sub(if std::env::var_os("RH_VERIFY_CONTEXT").is_some() { 60 } else { 6 });
            let after: usize = std::env::var("RH_VERIFY_AFTER").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
            let ctx: Vec<String> = (from..(i + after).min(fl.len())).map(|j| format!("  full {j}: {}", fl[j])).chain((i..(i + after).min(il.len())).map(|j| format!("  incr {j}: {}", il[j]))).collect();
            // Further differing lines (deeper boxes come after their
            // containers: the cause is often there).
            let more: Vec<String> = (i + 1..fl.len().max(il.len()))
                .filter(|&j| {
                    let (x, y) = (fl.get(j).copied().unwrap_or("<missing>"), il.get(j).copied().unwrap_or("<missing>"));
                    x != y && !numbers_close(x, y)
                })
                .take(10)
                .map(|j| format!("  line {j}:\n    full:        {}\n    incremental: {}", fl.get(j).copied().unwrap_or("<missing>"), il.get(j).copied().unwrap_or("<missing>")))
                .collect();
            return Err(format!("{what} mismatch at line {i}:\n  full:        {a}\n  incremental: {b}\ncontext:\n{}\nmore differences:\n{}", ctx.join("\n"), more.join("\n")));
        }
    }
    Ok(())
}

fn display_list_dump(dl: &rabbithole_layout::DisplayList) -> String {
    let mut out = String::new();
    for it in &dl.items {
        out.push_str(&format!("{it:?}\n"));
    }
    for h in &dl.hits.entries {
        out.push_str(&format!("hit {:?} {} {:?}\n", h.rect, h.node, h.scope));
    }
    out
}

impl Engine {
    /// Compare the page's (incrementally maintained) styles, layout and
    /// display list with a from-scratch computation. Flushes first.
    pub fn check_incremental(&self, page: &mut Page) -> Result<(), String> {
        self.flush_display_list(page);
        let env = page_media_env(page, self.scripting, self.device_pixel_ratio);
        let base_str = page.base_url.to_string();
        let opts = StyleOptions {
            state: &page.state,
            resolve_url: &|base, raw| resolve_url(base, raw),
            document_base: &base_str,
        };
        let _font_units = rabbithole_style::cascade::font_unit_scope(Some(page.fonts.clone()), &page.sheets, &env, &opts);
        let full_styles = StyleEngine::new(&page.sheets, &env).full(&page.doc, &page.sheets, &opts);
        check_styles(&page.doc, &page.styles, &full_styles, &|n| page.anim.reaches(&page.doc, n))?;
        let ctx = LayoutContext {
            doc: &page.doc,
            styles: &page.styles,
            fonts: &page.fonts,
            images: &page.images,
            background_images: &page.background_images,
            viewport_width: page.viewport.width,
            viewport_height: page.viewport.height,
            scroll_offsets: &page.scroll_offsets,
            page_scroll: page.page_scroll,
        };
        let full_layout = rabbithole_layout::layout(&ctx);
        check_dump("layout", &full_layout.dump(), &page.layout.dump())?;
        let filters = crate::svg_filters::Resolver::for_page(&self.loader, page);
        let full_dl = rabbithole_layout::build_display_list_with_resources(&full_layout, &ctx, None, &filters);
        check_dump("display list", &display_list_dump(&full_dl), &display_list_dump(&page.display_list))
    }
}

impl Engine {
    /// Lay the page out from scratch twice (with its current styles) and
    /// compare: layout must not depend on state left by an earlier layout
    /// (shaping or intrinsic-size caches, thread-local counters).
    pub fn check_layout_idempotent(&self, page: &mut Page) -> Result<(), String> {
        self.flush_display_list(page);
        let _font_units = rabbithole_style::values::scope_unit_fonts(Some(page.fonts.clone()), rabbithole_style::values::font_unit_skip(&page.styles.font_faces));
        let ctx = LayoutContext {
            doc: &page.doc,
            styles: &page.styles,
            fonts: &page.fonts,
            images: &page.images,
            background_images: &page.background_images,
            viewport_width: page.viewport.width,
            viewport_height: page.viewport.height,
            scroll_offsets: &page.scroll_offsets,
            page_scroll: page.page_scroll,
        };
        let first = rabbithole_layout::layout(&ctx).dump();
        let second = rabbithole_layout::layout(&ctx).dump();
        check_dump("repeated layout", &first, &second)
    }
}

/// Same text except for numbers that differ by at most 0.15 (dumps print
/// one decimal, so rounding flips show up as 0.1).
fn numbers_close(a: &str, b: &str) -> bool {
    fn split(s: &str) -> Vec<Result<f32, String>> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut num = false;
        for ch in s.chars() {
            // (Exponents included: `6.1035156e-5`.)
            let exp = num && (ch == 'e' && cur.chars().last().is_some_and(|c| c.is_ascii_digit()) || ch == '-' && cur.ends_with('e'));
            // (A minus sign starts a number after text: `[480.0,-0.0`.)
            let is_num = ch.is_ascii_digit() || ch == '.' || (ch == '-' && !num) || exp;
            if is_num != num && !cur.is_empty() {
                out.push(if num { cur.parse::<f32>().map_err(|_| cur.clone()) } else { Err(cur.clone()) });
                cur.clear();
            }
            num = is_num;
            cur.push(ch);
        }
        if !cur.is_empty() {
            out.push(if num { cur.parse::<f32>().map_err(|_| cur.clone()) } else { Err(cur.clone()) });
        }
        out
    }
    let (x, y) = (split(a), split(b));
    x.len() == y.len()
        && x.iter().zip(&y).all(|(p, q)| match (p, q) {
            (Ok(p), Ok(q)) => (p - q).abs() <= 0.15,
            (Err(p), Err(q)) => p == q,
            _ => false,
        })
}

/// `RH_NO_PAINT_PATCH=1` (Android: `debug.rabbithole.paintpatch` = 0) lays out for every animated style step again.
pub(crate) fn paint_patch_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var("RH_NO_PAINT_PATCH").is_ok_and(|v| v == "1") || paint_patch_property_off())
}

#[cfg(target_os = "android")]
fn paint_patch_property_off() -> bool {
    extern "C" {
        fn __system_property_get(name: *const std::ffi::c_char, value: *mut std::ffi::c_char) -> i32;
    }
    let mut buf = [0 as std::ffi::c_char; 92];
    // SAFETY: valid NUL-terminated name; `buf` is PROP_VALUE_MAX bytes and gets NUL-terminated.
    let n = unsafe { __system_property_get(c"debug.rabbithole.paintpatch".as_ptr(), buf.as_mut_ptr()) };
    n == 1 && buf[0] as u8 == b'0'
}

#[cfg(not(target_os = "android"))]
fn paint_patch_property_off() -> bool {
    false
}
