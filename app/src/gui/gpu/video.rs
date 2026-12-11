//! Video layers as textures. `Frame::present` composites each video onto
//! the window canvas after the page and its layers, only while the frame
//! is shown at the scroll and scale it was painted for. Here the same
//! `VideoPlane::composite` code runs into a small scratch canvas the size
//! of the visible video, which is uploaded to a per-video texture only when
//! the picture (or the plane, or the placement) changed, and drawn opaque
//! after the layers. Planes that need the pixels already on the canvas
//! use the software path for the whole page area.

use std::time::{Duration, Instant};

use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::layout::paint::VideoPlane;
use rabbithole_engine::script::{perf::{self, Counter}, FrameTiming};

use super::backend::{Backend, Quad, TextureId};
use super::compositor::{Scene, Stats};
use super::plan::IRect;
use crate::gui::content::{Frame, PictureKey};

fn window_pixels(rect: Rect, window: Rect) -> IRect {
    let clipped = rect.intersect(&window);
    if clipped.is_empty() { IRect::default() } else { IRect::covering(clipped) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SoftReason {
    BackdropFilter,
    GroupFilter,
    FractionalDestination,
    IncompleteCoverage,
    FractionalClipOrigin,
}

impl SoftReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::BackdropFilter => "backdrop-filter",
            Self::GroupFilter => "group-filter",
            Self::FractionalDestination => "fractional-destination",
            Self::IncompleteCoverage => "incomplete-coverage",
            Self::FractionalClipOrigin => "fractional-clip-origin",
        }
    }
}

/// The clipped quad must lie wholly inside the original destination and
/// use the same opaque scaler in window and scratch coordinates. Requiring
/// aligned origins also avoids changing the rounding of a shifted near edge.
fn clipped_snapped_video(src: Rect, dest: Rect, at: IRect) -> bool {
    if dest.x != at.x as f32 || dest.y != at.y as f32
        || dest.right() < at.right() as f32 || dest.bottom() < at.bottom() as f32
    {
        return false;
    }
    let local = dest.translate(-dest.x, -dest.y);
    let snap = rabbithole_engine::gfx::snapped_video_destination;
    match (snap(src, dest), snap(src, local)) {
        (Some(full), Some(scratch)) => full.translate(-dest.x, -dest.y) == scratch
            && scratch.w >= at.w as f32 && scratch.h >= at.h as f32,
        _ => false,
    }
}

/// The first visible plane that needs software page composition, and why.
pub(super) fn soft_reason(scene: &Scene, frame: &Frame, window: Rect) -> Option<(usize, SoftReason)> {
    soft_reason_with_scaler(scene, frame, window, cfg!(target_os = "android") && rabbithole_engine::gfx::video_fast())
}

pub(super) fn soft_reason_with_scaler(scene: &Scene, frame: &Frame, window: Rect, android_fast: bool) -> Option<(usize, SoftReason)> {
    if scene.scroll != frame.scroll || scene.scale != frame.scale {
        return None;
    }
    frame.video.iter().enumerate().find_map(|(index, v)| {
        let plane = v.plane();
        let visible = plane.visible_rect(scene.area);
        let at = window_pixels(visible, window);
        if at.is_empty() {
            return None;
        }
        let dest = plane.device_dest(scene.area, scene.scroll, scene.scale);
        let clip = plane.device_clip().translate(scene.area.x, scene.area.y);
        let reason = if !plane.backdrops().is_empty() {
            SoftReason::BackdropFilter
        } else if plane.group_filter().is_some() {
            SoftReason::GroupFilter
        // An opaque quad must contain only pixels initialized by the plane.
        // Fractional sampling can blend against uncaptured edges, or snap to
        // a smaller rect on Android.
        } else if [dest.x, dest.y, dest.w, dest.h].iter().any(|p| p.fract() != 0.0)
            && !(android_fast && !plane.pixelated && clipped_snapped_video(plane.src, dest, at))
        {
            SoftReason::FractionalDestination
        } else if window_pixels(visible.intersect(&dest), window) != at {
            SoftReason::IncompleteCoverage
        // Foreground indexing must be invariant under the scratch shift.
        } else if (!plane.clipped().is_empty() || plane.foreground.is_some())
            && [clip.x, clip.y].iter().any(|p| p.fract() != 0.0)
        {
            SoftReason::FractionalClipOrigin
        } else {
            return None;
        };
        Some((index, reason))
    })
}

/// What a slot's texture was made from.
struct Shown {
    key: PictureKey,
    size: (u32, u32),
    plane: VideoPlane,
    area: Rect,
    scroll: (f32, f32),
    scale: f32,
    /// Where the texture is drawn (device px).
    at: IRect,
    /// Did the plane draw anything (it refuses invalid pictures)?
    drawn: bool,
}

#[derive(Default)]
struct Slot {
    tex: Option<(TextureId, (u32, u32))>,
    shown: Option<Shown>,
}

/// The per-video textures of the frame being shown (by position in
/// `Frame::video`) and the scratch canvas they are composited in.
#[derive(Default)]
pub(super) struct VideoTextures {
    slots: Vec<Slot>,
    scratch: Option<Canvas>,
}

impl VideoTextures {
    /// Drop every texture.
    pub fn release<B: Backend>(&mut self, backend: &mut B) {
        for slot in self.slots.drain(..) {
            if let Some((tex, _)) = slot.tex {
                backend.delete_texture(tex);
            }
        }
    }

    /// Draw the frame's videos (the page, canvas and layers, is already
    /// drawn). Returns the timing of the last picture drawn, like
    /// `Frame::present`.
    pub fn draw<B: Backend>(&mut self, backend: &mut B, stats: &mut Stats, upload_time: &mut Duration, scene: &Scene, frame: &Frame, window: Rect) -> Result<Option<FrameTiming>, String> {
        // Slots of videos that are gone lose their textures.
        while self.slots.len() > frame.video.len() {
            if let Some((tex, _)) = self.slots.pop().and_then(|s| s.tex) {
                backend.delete_texture(tex);
            }
        }
        while self.slots.len() < frame.video.len() {
            self.slots.push(Slot::default());
        }
        // Like the software path: nothing at another scroll or zoom.
        if scene.scroll != frame.scroll || scene.scale != frame.scale {
            return Ok(None);
        }
        let mut timing = None;
        for (layer, slot) in frame.video.iter().zip(self.slots.iter_mut()) {
            let Some(pic) = layer.picture() else {
                slot.shown = None;
                continue;
            };
            let plane = layer.plane();
            let vis = window_pixels(plane.visible_rect(scene.area), window);
            let same = slot.shown.as_ref().is_some_and(|s| {
                s.key.same(&pic.key) && s.size == pic.size && s.plane.same_as(plane)
                    && s.area == scene.area && s.scroll == scene.scroll && s.scale == scene.scale && s.at == vis
            });
            if !same {
                let mut drawn = false;
                if !vis.is_empty() {
                    let size = (vis.w as u32, vis.h as u32);
                    let mut scratch = match self.scratch.take().filter(|c| (c.width, c.height) == size) {
                        Some(mut c) => {
                            c.clear(Color::BLACK);
                            c
                        }
                        None => Canvas::new(size.0, size.1),
                    };
                    perf::add(Counter::VideoLayers, 1);
                    {
                        let _t = perf::timer(Counter::VideoLayerNs);
                        if let Some(rgba) = pic.rgba() {
                            drawn = plane.composite_shifted(&mut scratch, rgba, pic.size, scene.area, scene.scroll, scene.scale, (-vis.x as f32, -vis.y as f32));
                        }
                    }
                    if drawn {
                        if slot.tex.is_some_and(|(_, s)| s != size) {
                            if let Some((old, _)) = slot.tex.take() {
                                backend.delete_texture(old);
                            }
                        }
                        let tex = match slot.tex {
                            Some((tex, _)) => tex,
                            None => {
                                let tex = backend.create_texture(size.0, size.1)?;
                                slot.tex = Some((tex, size));
                                tex
                            }
                        };
                        let start = Instant::now();
                        backend.upload(tex, 0, 0, 0, size.0, size.1, &scratch.data, size.0 as usize);
                        *upload_time += start.elapsed();
                        stats.upload_calls += 1;
                        stats.video_uploads += 1;
                        stats.video_bytes += size.0 as u64 * size.1 as u64 * 4;
                        stats.bytes += size.0 as u64 * size.1 as u64 * 4;
                    }
                    self.scratch = Some(scratch);
                }
                slot.shown = Some(Shown { key: pic.key.clone(), size: pic.size, plane: plane.clone(), area: scene.area, scroll: scene.scroll, scale: scene.scale, at: vis, drawn });
            }
            let Some(shown) = slot.shown.as_ref().filter(|s| s.drawn) else { continue };
            let Some((tex, _)) = slot.tex else { continue };
            let at = shown.at;
            backend.draw(&Quad {
                texture: tex,
                layer: 0,
                src: None,
                corners: [[at.x as f32, at.y as f32], [at.right() as f32, at.y as f32], [at.x as f32, at.bottom() as f32], [at.right() as f32, at.bottom() as f32]],
                opacity: 1.0,
                opaque: true,
                smooth: false,
            });
            timing = pic.timing.clone().or(timing);
        }
        Ok(timing)
    }
}
