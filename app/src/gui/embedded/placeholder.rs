//! Browser-drawn stand-ins for cross-site frames that stopped without
//! showing anything. The parent renderer cannot read, style or trigger
//! them. They take the place of the document: what the page shows above the
//! frame stays above them and keeps its taps. A tap on one relaunches a GET
//! frame once, never a POST.

use super::{App, Node, Route, Tree};
use crate::gui::chrome::{draw_centered, pal};
use rabbithole_engine::gfx::{Canvas, Rect};
use crate::gui::ipc::sites;
use rabbithole_engine::net::Request;

/// How long a released frame process may take to leave the pool.
const RELEASE_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// Painting and tap-to-retry are Android only; the records are kept everywhere.
pub(super) const PLACEHOLDERS: bool = cfg!(target_os = "android");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::gui) enum Kind {
    /// The site process pool had no room for this frame.
    ProcessLimit,
    /// The frame refused to load or its process failed before committing.
    Unavailable,
}

impl Kind {
    pub(in crate::gui) fn title(self) -> &'static str {
        match self {
            Kind::ProcessLimit => "Blocked: process limit",
            Kind::Unavailable => "Content unavailable",
        }
    }
}

/// Why a node has no document. `retry` exists only for a GET.
#[derive(Debug)]
pub(super) struct Stopped {
    pub kind: Kind,
    pub retry: Option<Request>,
}

impl Stopped {
    pub(super) fn new(kind: Kind, request: Option<&Request>) -> Self {
        Self { kind, retry: request.filter(|r| r.method == "GET").cloned() }
    }
}

/// A load that ended before it committed was refused or failed. After a
/// commit the content crashed or left on its own: nothing to retry.
pub(super) fn load_failure(committed: bool) -> Option<Kind> {
    (!committed).then_some(Kind::Unavailable)
}

impl Node {
    /// What the browser draws in place of the document. An advertisement over
    /// the share of sandboxed frames is no fault to tell the user of: its
    /// place stays empty, and the record says why.
    pub(super) fn placeholder(&self) -> Option<&Stopped> {
        self.stopped.as_ref().filter(|s| self.document.is_none() && !(self.spec.origin_sandboxed && s.kind == Kind::ProcessLimit))
    }
}

/// Identifies a node across repaints without an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    pub owner: Route,
    pub id: u64,
    pub navigation: u64,
}

impl Key {
    pub(super) fn of(node: &Node) -> Self {
        Self { owner: node.owner, id: node.spec.id, navigation: node.spec.navigation }
    }
}

/// Screen rectangle in physical pixels, clipped like a live child.
#[derive(Clone, Copy, Debug)]
pub(super) struct Hole {
    pub key: Key,
    pub rect: Rect,
    pub kind: Kind,
    pub retry: bool,
    pub place: Place,
}

/// The box of the frame in device pixels, and whose pixels it may take.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Place {
    pub origin: (f32, f32),
    pub size: (u32, u32),
    pub clip: Rect,
    pub owner: u8,
    /// Its pixels in the surface have this token once it is painted.
    pub token: u8,
}

impl Tree {
    /// The kind, on-screen rect and whether a tap retries, from the last paint.
    pub(in crate::gui) fn placeholders(&self) -> impl Iterator<Item = (Rect, Kind, bool)> + '_ {
        self.display.holes().iter().map(|h| (h.rect, h.kind, h.retry))
    }

    /// Consume a pending tap: the placeholder is cleared before the frame
    /// relaunches, so a rejected retry cannot loop.
    pub(super) fn take_retry(&mut self) -> Option<(usize, Request)> {
        let key = self.input.take_retry()?;
        let pos = self.nodes.iter().position(|n| Key::of(n) == key)?;
        let node = &mut self.nodes[pos];
        if node.document.is_some() { return None; }
        let request = node.stopped.take()?.retry?;
        self.display.invalidate();
        Some((pos, request))
    }

    /// A frame of this page just gave its process back: hand the slot to
    /// the first frame the full pool refused. One relaunch per release, so
    /// a refusal cannot loop; the freed process leaves the pool shortly.
    pub(super) fn retry_one_blocked(&mut self, app: &mut App, idx: usize) {
        if !PLACEHOLDERS { return; }
        let first = |tree: &Tree, sandboxed| tree.nodes.iter().position(|n| n.document.is_none() && n.spec.origin_sandboxed == sandboxed
            && n.stopped.as_ref().is_some_and(|s| s.kind == Kind::ProcessLimit && s.retry.is_some()));
        // A sandboxed frame goes when it has a place of its own share, and
        // does not keep one from the others.
        if let Some(pos) = first(self, true) {
            if let Some(request) = self.nodes[pos].stopped.take().and_then(|s| s.retry) {
                self.display.invalidate();
                self.launch(app, idx, pos, request, 0);
            }
        }
        let Some(pos) = first(self, false) else { return };
        let Some(request) = self.nodes[pos].stopped.take().and_then(|s| s.retry) else { return };
        let site = sites::key_for_url(&request.url);
        let partition = self.partition;
        sites::wait_until(RELEASE_WAIT, || sites::can_start_frame(0, app.next_epoch, &site, partition));
        self.display.invalidate();
        self.launch(app, idx, pos, request, 0);
    }

    pub(super) fn retry(&mut self, app: &mut App, idx: usize) {
        if let Some((pos, request)) = self.take_retry() {
            self.asked = true;
            self.launch(app, idx, pos, request, 0);
            self.asked = false;
        }
    }
}

impl App {
    /// Neutral browser-drawn boxes over the frames that did not start.
    pub(in crate::gui) fn draw_embedded_placeholders(&mut self, scale: f32) {
        if !PLACEHOLDERS { return; }
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(frame) = tab.frame.as_ref() else { return };
        let (fonts, bold, regular) = (&self.engine.fonts, self.ui_font_bold, self.ui_font);
        tab.embeds.paint_holes(frame, &mut self.canvas, |canvas, rect, kind, retry| {
            let p = pal();
            canvas.push_clip(rect);
            canvas.fill_rect(rect, p.panel_bg);
            canvas.stroke_rect(rect, [scale.max(1.0); 4], [p.field_border; 4], [0; 4], 0.0);
            let line = 22.0 * scale;
            let top = rect.y + (rect.h - if retry { 2.0 * line } else { line }) / 2.0;
            let title = Rect::new(rect.x, top, rect.w, line);
            draw_centered(canvas, fonts, bold, 14.0 * scale, kind.title(), title, p.text);
            if retry {
                let hint = Rect::new(rect.x, top + line, rect.w, line);
                draw_centered(canvas, fonts, regular, 12.0 * scale, "Tap to retry", hint, p.text_muted);
            }
            canvas.pop_clip();
        });
    }

    /// A place came free, perhaps by closing another tab: the first refused
    /// frame of the page in front takes it, without a press. True while one
    /// still waits. (The place of a sandboxed one stays empty.)
    pub(super) fn retry_blocked_frame(&mut self) -> bool {
        let (idx, epoch) = (self.active, self.next_epoch);
        let Some(tree) = self.tabs.get_mut(idx).map(|t| &mut t.embeds) else { return false };
        let blocked = |n: &Node| n.document.is_none() && !n.spec.origin_sandboxed
            && n.stopped.as_ref().is_some_and(|s| s.kind == Kind::ProcessLimit && s.retry.is_some());
        let free = |n: &Node| n.stopped.as_ref().and_then(|s| s.retry.as_ref())
            .is_some_and(|request| sites::can_start_frame(0, epoch, &sites::key_for_url(&request.url), tree.partition));
        if let Some(pos) = tree.nodes.iter().position(|n| blocked(n) && free(n)) {
            if let Some(request) = tree.nodes[pos].stopped.take().and_then(|s| s.retry) {
                tree.display.invalidate();
                self.with_embeds(idx, |tree, app| tree.launch(app, idx, pos, request, 0));
                self.request_redraw();
            }
        }
        self.tabs[idx].embeds.nodes.iter().any(blocked)
    }

    /// Called after a pointer release was routed through the active tab.
    pub(in crate::gui) fn run_embedded_retry(&mut self) {
        let idx = self.active;
        if !self.tabs.get(idx).is_some_and(|t| t.embeds.input.has_retry()) { return; }
        self.with_embeds(idx, |tree, app| tree.retry(app, idx));
        self.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::embedded::FrameLoad;
    use rabbithole_engine::net::Url;
    use rabbithole_engine::RemoteFrame;
    use std::sync::Arc;
    use std::time::Instant;

    fn request(method: &str) -> Request {
        Request::new(method, Url::parse("https://b.test/frame").unwrap())
    }

    fn node(stopped: Option<Stopped>) -> Node {
        let spec = RemoteFrame {
            name: String::new(),
            id: 3, navigation: 4, request: Arc::new(request("GET")), placement_only: true,
            anchor: Default::default(), rect: Rect::new(0.0, 0.0, 10.0, 10.0), clip: Rect::new(0.0, 0.0, 10.0, 10.0),
            interactive: true, warped: false, ancestors: vec!["https://a.test".into()], frame_policy: Vec::new(),
            scripts_disabled: false, margins: Default::default(), forms_disabled: false, origin_sandboxed: false, sandbox_flags: 0, popups_disabled: false, apps_disabled: false, top_disabled: false, top_unasked: false, containers: Vec::new(), fullscreen: false, dark: false,
        };
        Node { owner: Route { tab: 1, epoch: 2 }, spec, delegation: Default::default(), fullscreen: Default::default(), fullscreen_deadline: None, document: None, load: FrameLoad::new(Instant::now()), stopped, far: false, distant: false, distance: 0.0, evicted: None, held: Vec::new(), restoring: false, waiting: None }
    }

    #[test]
    fn process_limit_keeps_the_get_request_for_a_retry() {
        let stopped = Stopped::new(Kind::ProcessLimit, Some(&request("GET")));
        assert_eq!(stopped.kind, Kind::ProcessLimit);
        assert_eq!(stopped.retry.unwrap().url.to_string(), "https://b.test/frame");
    }

    #[test]
    fn a_sandboxed_frame_over_its_share_is_an_empty_place() {
        for (sandboxed, kind, shown) in [(true, Kind::ProcessLimit, false), (true, Kind::Unavailable, true), (false, Kind::ProcessLimit, true)] {
            let mut node = node(Some(Stopped::new(kind, Some(&request("GET")))));
            node.spec.origin_sandboxed = sandboxed;
            assert_eq!(node.placeholder().map(|s| s.kind), shown.then_some(kind));
            assert_eq!(node.stopped.unwrap().kind, kind, "the reason is kept");
        }
    }

    #[test]
    fn a_post_stop_has_a_placeholder_but_no_retry() {
        let stopped = Stopped::new(Kind::ProcessLimit, Some(&request("POST")));
        assert_eq!(stopped.kind, Kind::ProcessLimit);
        assert!(stopped.retry.is_none());
        let mut tree = Tree::default();
        tree.nodes.push(node(Some(stopped)));
        tree.input.request_retry(Key::of(&tree.nodes[0]));
        assert!(tree.take_retry().is_none());
    }

    #[test]
    fn failure_before_commit_is_unavailable_and_after_commit_is_not_a_placeholder() {
        assert_eq!(load_failure(false), Some(Kind::Unavailable));
        assert_eq!(load_failure(true), None);
    }

    #[test]
    fn retry_clears_the_placeholder_and_runs_once() {
        let mut tree = Tree::default();
        tree.nodes.push(node(Some(Stopped::new(Kind::Unavailable, Some(&request("GET"))))));
        let key = Key::of(&tree.nodes[0]);
        tree.input.request_retry(key);
        let (pos, req) = tree.take_retry().expect("one retry");
        assert_eq!((pos, req.method.as_str()), (0, "GET"));
        assert!(tree.nodes[0].stopped.is_none());
        // A second tap, or one for a rejected relaunch, has nothing to start.
        tree.input.request_retry(key);
        assert!(tree.take_retry().is_none());
    }
}
