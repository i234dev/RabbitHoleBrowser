//! The UI-thread side of GPU page compositing: which overlays are proven
//! absent, the scene plan for a redraw, the flag of the tile path, and the
//! counters of frames by path. The plan travels to the present thread inside
//! a [`SceneJob`].

use super::patch;
use super::scene::{cpu_plan, plan, Clearances, CpuReason, IRect, PatchInfo, SceneConfig, SceneInput, ScenePlan, ThumbSpec};
use super::tile_cache::CacheConfig;
use crate::gui::chrome::pal;
use crate::gui::content::clip_ints;
use crate::gui::App;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

/// What the present thread needs to draw a page from tiles.
pub struct SceneJob {
    pub plan: ScenePlan,
    /// See `TileCache::sync`.
    pub epoch: u64,
    /// Rectangles of the page area the UI composes in the window canvas
    /// (children, video); the plan draws them over the page.
    pub patches: Vec<IRect>,
}

/// Compare exactly the canvas texels sampled by this frame. The GPU reads
/// the page from tiles, except for window quads such as embeds and overlays.
/// Android and desktop use the same damage for the same scene.
/// `rows`: nothing else of the canvas changed since the last frame.
pub(crate) fn window_damage(
    tracker: &mut crate::gui::present_damage::DamageTracker, canvas: &[u32],
    size: (usize, usize), key: u64, scene: Option<&SceneJob>, rows: Option<std::ops::Range<usize>>,
) -> crate::gui::present_damage::Damage {
    let (w, h) = size;
    let Some(job) = scene else { return tracker.diff(canvas, w, h, key) };
    let regions = job.plan.window_quads().map(|q| {
        crate::gui::present_damage::DRect {
            x: q.src.0 as usize, y: q.src.1 as usize, w: q.dest.w as usize, h: q.dest.h as usize,
        }
    });
    if let Some(damage) = rows.and_then(|rows| tracker.diff_rows(canvas, w, h, key, regions.clone(), rows)) {
        return Some(damage);
    }
    tracker.diff_regions(canvas, w, h, key, regions)
}

/// Is the tile path of the GPU compositor wanted (with the GPU on)? On by
/// default; `RH_GPU_TILES=0` or `debug.rabbithole.gpu_tiles=0` leaves the
/// window-texture presenter alone (a measurement arm).
pub fn tiles_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("RH_GPU_TILES").ok();
        let prop = super::policy::android_property("debug.rabbithole.gpu_tiles");
        super::policy::parse_explicit(env.as_deref()).or_else(|| super::policy::parse_explicit(prop.as_deref())).unwrap_or(true)
    })
}

/// Are children and video composed in patches over the GPU page? On by
/// default; `RH_GPU_PATCH=0` or `debug.rabbithole.gpu_patch=0` sends frames
/// with either to the CPU compose path (a measurement arm).
pub fn patches_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("RH_GPU_PATCH").ok();
        let prop = super::policy::android_property("debug.rabbithole.gpu_patch");
        super::policy::parse_explicit(env.as_deref()).or_else(|| super::policy::parse_explicit(prop.as_deref())).unwrap_or(true)
    })
}

/// The texture budget (`RH_GPU_TILE_MB` / `debug.rabbithole.gpu_tile_mb`).
pub fn cache_config() -> CacheConfig {
    static CFG: OnceLock<CacheConfig> = OnceLock::new();
    *CFG.get_or_init(|| {
        let env = std::env::var("RH_GPU_TILE_MB").ok();
        let prop = super::policy::android_property("debug.rabbithole.gpu_tile_mb");
        CacheConfig::parse(env.as_deref().or(prop.as_deref()))
    })
}

/// Counters of the GPU path, logged every two seconds while frames are drawn
/// (`rh_gpu stats`): the scroll statistics switch does not have to be on.
pub mod counters {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::Mutex;
    use std::time::Instant;

    pub static FRAMES: AtomicU64 = AtomicU64::new(0);
    pub static GPU_FRAMES: AtomicU64 = AtomicU64::new(0);
    pub static UPLOADS: AtomicU64 = AtomicU64::new(0);
    pub static UPLOAD_BYTES: AtomicU64 = AtomicU64::new(0);
    pub static DRAWS: AtomicU64 = AtomicU64::new(0);
    pub static BINDS: AtomicU64 = AtomicU64::new(0);
    pub static PAINT_US: AtomicU64 = AtomicU64::new(0);
    pub static PRESENT_US: AtomicU64 = AtomicU64::new(0);
    pub static PRESENTED: AtomicU64 = AtomicU64::new(0);
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);

    /// One UI redraw: the time the canvas took to paint.
    pub fn redraw(paint_us: u64) {
        FRAMES.fetch_add(1, Relaxed);
        PAINT_US.fetch_add(paint_us, Relaxed);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let at = *last.get_or_insert(now);
        if now.duration_since(at).as_secs() < 2 {
            return;
        }
        *last = Some(now);
        drop(last);
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (frames, gpu, up, bytes, draws, binds, paint, present, shown) = (take(&FRAMES), take(&GPU_FRAMES), take(&UPLOADS), take(&UPLOAD_BYTES), take(&DRAWS), take(&BINDS), take(&PAINT_US), take(&PRESENT_US), take(&PRESENTED));
        if frames == 0 {
            return;
        }
        let secs = now.duration_since(at).as_secs_f32().max(0.001);
        super::super::log(&format!(
            "stats redraws/s={:.1} paint_ms={:.2} presented/s={:.1} present_ms={:.2} gpu_tile_frames={gpu} uploads={up} upload_kib={} draws/frame={:.1} binds/frame={:.1} paths={}",
            frames as f32 / secs,
            paint as f32 / 1000.0 / frames as f32,
            shown as f32 / secs,
            present as f32 / 1000.0 / shown.max(1) as f32,
            bytes / 1024,
            draws as f32 / gpu.max(1) as f32,
            binds as f32 / gpu.max(1) as f32,
            super::take_paths()
        ));
    }
}

static REASONS: Mutex<BTreeMap<&'static str, u64>> = Mutex::new(BTreeMap::new());

/// Count one frame by the path it took: `gpu-tiles` or a CPU reason.
pub fn count_path(reason: Option<CpuReason>) {
    let key = reason.map_or("gpu-tiles", |r| r.label());
    *REASONS.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert(0) += 1;
}

/// Count one frame of the GPU path that also patched `what` (`patch-embeds`,
/// `patch-video`) next to its `gpu-tiles` count.
pub fn count_patch(what: &'static str) {
    *REASONS.lock().unwrap_or_else(|e| e.into_inner()).entry(what).or_insert(0) += 1;
}

/// Tests that plan scenes count into the same table: they run one at a time.
#[cfg(test)]
pub(crate) fn serial_counts() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The counts since the last call, as `name=n,...`.
pub fn take_paths() -> String {
    let m = std::mem::take(&mut *REASONS.lock().unwrap_or_else(|e| e.into_inner()));
    m.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",")
}

impl App {
    /// Tell every tab's content thread whether a compositor presents its frames
    /// (it then sends layer properties for compositor animations): while the
    /// GPU tile path is in use, and not otherwise.
    pub(in crate::gui) fn sync_compositor(&mut self, on: bool) {
        for tab in &mut self.tabs {
            if tab.compositor_sent != on {
                tab.compositor_sent = on;
                tab.send(crate::gui::content::ToContent::Compositor(on));
            }
        }
    }

    /// What is proven not to be painted over the page area right now.
    /// `embeds_patched`: the cross-site children (if any) are composed in
    /// the patches the caller drew. `overlays_patched`: so is every overlay
    /// listed by [`App::overlay_rects`].
    pub(in crate::gui) fn gpu_clearances(&self, embeds_patched: bool, overlays_patched: bool) -> Clearances {
        let tab = self.tabs.get(self.active);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        let (no_embeds, no_placeholders) = match tab {
            Some(t) => (embeds_patched || !t.embeds.has_nodes(), overlays_patched || (t.embeds.placeholders().next().is_none() && self.dropdown.is_none())),
            None => (false, false),
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
        let (no_embeds, no_placeholders) = (true, true);
        let _ = embeds_patched;
        let press = self.press_rect().is_some();
        Clearances {
            no_embeds,
            no_placeholders,
            // The notice replaces the page: nothing of it is patched.
            // So does a browser permission, a sign-in question or one about another app.
            no_isolation_notice: self.network_prompt.is_none() && tab.is_some_and(|t| t.isolation_notice.is_none() && t.sign_ins.current().is_none() && t.app_ask.is_none()),
            no_button_press: overlays_patched || !press,
            no_notice_bars: overlays_patched || (self.hang_bar().is_none() && self.crash_bar().is_none()),
            no_toasts: overlays_patched || (self.toasts.is_empty() && self.popup_notice().is_none() && self.overlay_notice_until().is_none()),
            no_popups: overlays_patched || (self.menu.is_none() && self.context_menu.is_none() && self.dropdown.is_none() && !(self.ui_focus == crate::gui::UiFocus::Url && !self.suggestions.is_empty())),
            no_debug_overlays: overlays_patched || (!self.show_stats && !self.settings.performance_overlay),
        }
    }

    /// Every overlay the CPU draws over the page area right now, as a
    /// rectangle holding all its pixels (shadows, borders and anti-aliasing
    /// included) with the name of its kind. The geometry is the one the draw
    /// functions use. Rectangles are not cut to the page area. The text
    /// overlays are measured here once and drawn with the same boxes.
    pub(in crate::gui) fn overlay_rects(&mut self, area: rabbithole_engine::gfx::Rect) -> Vec<(rabbithole_engine::gfx::Rect, &'static str)> {
        use rabbithole_engine::gfx::Rect;
        let mut out: Vec<(Rect, &'static str)> = Vec::new();
        self.overlay_layouts = Default::default();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if let Some(t) = self.tabs.get(self.active) {
            out.extend(t.embeds.placeholders().map(|(r, _, _)| (r, "placeholder")));
        }
        if let Some(r) = self.press_rect() {
            out.push((r, "press"));
        }
        out.extend([self.hang_bar().map(|b| b.0), self.crash_bar().map(|b| b.0)].into_iter().flatten().map(|r| (r, "notice-bar")));
        for r in [self.popup_bar(area).map(|b| b.0), self.overlay_bar(area).map(|b| b.bar)].into_iter().flatten() {
            let s = self.chrome().s;
            out.push((Rect::new(r.x, r.y, r.w + 1.0 * s, r.h + 2.0 * s), "toast"));
        }
        // One box for the stack: the gaps between toasts are small.
        let toasts = self.toast_rects(area);
        if let Some(first) = toasts.first() {
            let s = self.chrome().s;
            let last = toasts.last().unwrap_or(first);
            out.push((Rect::new(first.x, first.y, first.w + 1.0 * s, last.bottom() + 2.0 * s - first.y), "toast"));
        }
        if let Some((r, text)) = self.stats_layout(area) {
            out.push((r, "stats"));
            self.overlay_layouts.stats = Some((r, text));
        }
        if let Some((r, text, size)) = self.perf_overlay_layout(area) {
            out.push((r, "perf"));
            self.overlay_layouts.perf = Some((r, text, size));
        }
        out.extend(self.popup_rects().into_iter().map(|r| (r, "popup")));
        out
    }

    /// The scene for this redraw when the GPU draws the page from tiles;
    /// `None` when the CPU paints the page (the reason is counted).
    pub(in crate::gui) fn gpu_scene(&mut self, w: u32, h: u32) -> Option<SceneJob> {
        let on = super::enabled() && tiles_enabled();
        self.sync_compositor(on);
        if !on {
            return None;
        }
        self.scene_job(w, h)
    }

    /// [`App::gpu_scene`] with the GPU taken as wanted.
    pub(in crate::gui) fn scene_job(&mut self, w: u32, h: u32) -> Option<SceneJob> {
        let chrome = self.chrome();
        let area = self.picture_area();
        let scale = self.page_scale();
        // The page area in whole px, and what the CPU composes in it.
        let area_px = clip_ints(w, h, area).map(|(x0, y0, x1, y1)| IRect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))).unwrap_or(IRect::new(0, 0, 0, 0));
        let overlays = self.overlay_rects(area);
        let magnify = self.magnify(w, h);
        if magnify.is_some() && super::array_backend::NO_PAGE_TARGET.load(std::sync::atomic::Ordering::Relaxed) {
            count_path(Some(CpuReason::Unproven("zoom")));
            return None;
        }
        // At rest the CPU draws the sharp pictures of frames of other processes.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if magnify.is_some() && self.zoom_rests() && self.tab().is_some_and(|t| t.embeds.has_sharp()) {
            count_path(Some(CpuReason::Unproven("zoomed-frames")));
            return None;
        }
        let set = self.patch_set(area, area_px, scale, &overlays, magnify.is_some());
        let clear = self.gpu_clearances(set.embeds_ok, set.overlays_ok);
        let holes = if magnify.is_some() { self.picture_holes(area, scale) } else { Vec::new() };
        let bar = self.page_scrollbar();
        let tab = self.tabs.get(self.active)?;
        let zoom = magnify.map(|m| (m, tab.frame.as_ref().and_then(|f| crate::gui::magnify::sharp(f, &m, tab.shown_scroll(), scale, &holes))));
        let thumb = bar.map(|b| ThumbSpec { rect: b.thumb, color: crate::gui::chrome::scroll_thumb(tab.frame.as_ref().map(|f| f.background)) });
        let input = SceneInput { frame: tab.frame.as_ref(), scroll: tab.shown_scroll(), scale, area, target: (w, h), tab: tab.id, clear, thumb, patch: PatchInfo { rects: &set.rects, video_patched: set.video_ok }, zoom };
        let mut p = plan(&input, &SceneConfig::default());
        let capacity = cache_config().capacity_slots;
        if p.cpu.is_none() {
            // The page area spans the window width and fits the cache.
            if !(p.area.x == 0 && p.area.w == w as i32) {
                p = cpu_plan((w, h), p.area, CpuReason::Unproven("narrow-area"));
            } else if p.needed.pinned() > capacity {
                p = cpu_plan((w, h), p.area, CpuReason::CacheFull);
            }
        }
        count_path(p.cpu);
        if p.cpu.is_some() {
            return None;
        }
        if set.embed_n > 0 {
            count_patch("patch-embeds");
        }
        if set.video_n > 0 {
            count_patch("patch-video");
        }
        if set.overlay_n > 0 {
            count_patch("patch-overlay");
        }
        Some(SceneJob { plan: p, epoch: tab.tile_store.epoch, patches: set.rects })
    }

    /// The rectangles of the page area the CPU composes while the GPU draws
    /// the rest: cross-site children, video pictures and the overlays drawn
    /// over the page (`overlays`, any size: only their part in the area
    /// counts). Merged, whole px. Over budget (or patches off) the CPU
    /// composes the page and nothing is covered.
    fn patch_set(&self, area: rabbithole_engine::gfx::Rect, area_px: IRect, scale: f32, overlays: &[(rabbithole_engine::gfx::Rect, &'static str)], zoomed: bool) -> PatchSet {
        let mut set = PatchSet { rects: Vec::new(), embeds_ok: true, video_ok: true, overlays_ok: true, embed_n: 0, video_n: 0, overlay_n: 0 };
        let overlay_px: Vec<IRect> = overlays.iter().map(|(r, _)| patch::pixels_of(r.inset(-OVERLAY_MARGIN, -OVERLAY_MARGIN, -OVERLAY_MARGIN, -OVERLAY_MARGIN), area_px)).filter(|r| !r.is_empty()).collect();
        let (embeds, video) = match self.tabs.get(self.active).and_then(|t| t.frame.as_ref().map(|f| (t, f))) {
            Some((tab, frame)) => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                let embeds = tab.embeds.patch_rects(frame, area, tab.shown_scroll(), scale);
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
                let embeds: Vec<rabbithole_engine::gfx::Rect> = { let _ = tab; Vec::new() };
                (embeds, { let mut own = frame.video_rects(area, tab.shown_scroll(), scale); own.extend(frame.cpu_backdrop_rects(area, tab.shown_scroll(), scale)); own })
            }
            None => return set,
        };
        let (en, vn, on) = (embeds.len(), video.len(), overlay_px.len());
        let mut all = patch::merge(embeds.into_iter().chain(video).map(|r| patch::pixels_of(r, area_px)).chain(overlay_px).collect());
        // A box the GPU blurs is composed by the CPU when any of it is: it shows what is below.
        let mut boxes: Vec<IRect> = self.tabs.get(self.active).and_then(|t| t.frame.as_ref().map(|f| (t, f))).map_or(Vec::new(), |(t, f)| f.backdrop_rects(area, t.shown_scroll(), scale).into_iter().map(|r| patch::pixels_of(r, area_px)).collect());
        while let Some(i) = boxes.iter().position(|b| all.iter().any(|r| r.intersects(b))) {
            all.push(boxes.swap_remove(i));
            all = patch::merge(all);
        }
        // A child frame without a pixel in view needs no patch (and a child
        // that has none yet leaves its marker, as on the CPU).
        // (Patches are part of the page picture: over a zoomed one the CPU
        // draws the overlays, which are not magnified.)
        if patches_enabled() && patch::within_budget(&all, area_px) && !(zoomed && on > 0) {
            set.rects = all;
            (set.embed_n, set.video_n, set.overlay_n) = (en, vn, on);
        } else {
            (set.embeds_ok, set.video_ok, set.overlays_ok) = (en == 0, vn == 0, on == 0);
        }
        set
    }
}

/// Pixels added around an overlay's box before it is patched (anti-aliased
/// edges, strokes, the fractional start of the box).
const OVERLAY_MARGIN: f32 = 2.0;

/// What [`App::patch_set`] decided.
struct PatchSet {
    rects: Vec<IRect>,
    /// The children, the video and the overlays are covered by `rects` (or
    /// there are none of that kind).
    embeds_ok: bool,
    video_ok: bool,
    overlays_ok: bool,
    embed_n: usize,
    video_n: usize,
    overlay_n: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_damaged_window_quads_need_uploads() {
        use crate::gui::present_damage::{DRect, DamageTracker};
        let chrome = IRect::new(0, 0, 10, 2);
        let patch = IRect::new(2, 4, 5, 3);
        let mut plan = cpu_plan((10, 8), IRect::new(0, 2, 10, 6), CpuReason::NoFrame);
        plan.cpu = None;
        let window = |r: IRect| super::super::scene::Quad { dest: r, src: (r.x, r.y), ..plan.quads[0] };
        plan.quads = vec![window(chrome), window(patch)];
        let mut scene = SceneJob { plan, epoch: 0, patches: vec![patch] };
        let mut tracker = DamageTracker::default();
        let mut data = vec![0; 80];
        let mut diff = |pixels: &[u32], job: &SceneJob| window_damage(&mut tracker, pixels, (10, 8), 42, Some(job), None);
        assert_eq!(diff(&data, &scene), None);
        data[50] = 9; // in a GPU tile, outside the patch
        assert!(diff(&data, &scene).unwrap().is_empty());
        data[52] = 1;
        assert_eq!(diff(&data, &scene), Some(DRect { x: 2, y: 5, w: 1, h: 1 }));
        assert!(diff(&data, &scene).unwrap().is_empty());
        scene.plan.quads.pop();
        scene.patches.clear();
        assert!(diff(&data, &scene).unwrap().is_empty());
        data[52] = 2;
        data[1] = 1;
        data[79] = 1;
        assert_eq!(diff(&data, &scene), Some(DRect { x: 1, y: 0, w: 1, h: 1 }));
        let full = window_damage(&mut tracker, &data, (10, 8), 42, None, None);
        assert_eq!(full, Some(DRect { x: 0, y: 0, w: 10, h: 8 }));
    }

    #[test]
    fn paths_count_the_patches_next_to_the_gpu_frames() {
        let _serial = serial_counts();
        let _ = take_paths();
        count_path(None);
        count_patch("patch-video");
        count_path(Some(CpuReason::Embeds));
        assert_eq!(take_paths(), "embeds=1,gpu-tiles=1,patch-video=1");
    }
}
