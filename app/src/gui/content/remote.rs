//! Renderer half of subframe isolation. Cross-process routing and
//! placement are done in the browser. No pixels travel to an ancestor.

use super::{ContentConfig, Engine, FromContent, Inbox, Rect, ToContent, Worker};
use crate::gui::ipc::{embedding::{self, Snapshot}, sites};
use rabbithole_engine::{RemoteAnchor, RemoteFrame};
use rabbithole_engine::net::{Destination, Request};
use std::collections::HashSet;

/// Navigation identity includes the request and embedding policy. A new
/// navigation always gets a new serial, even if its URL is unchanged.
#[derive(PartialEq)]
struct Placement {
    id: u64,
    navigation: u64,
    rect: Rect,
    clip: Rect,
    anchor: RemoteAnchor,
    interactive: bool,
    warped: bool,
    scripts_disabled: bool,
    forms_disabled: bool,
    origin_sandboxed: bool,
    sandbox_flags: u32,
    popups_disabled: bool,
    ancestors: Vec<String>,
    frame_policy: Vec<String>,
    containers: Vec<rabbithole_engine::FrameContainer>,
    fullscreen: bool,
    dark: bool,
}

impl From<&RemoteFrame> for Placement {
    fn from(frame: &RemoteFrame) -> Self {
        Self {
            id: frame.id, navigation: frame.navigation, rect: frame.rect, clip: frame.clip, anchor: frame.anchor,
            interactive: frame.interactive, warped: frame.warped, scripts_disabled: frame.scripts_disabled,
            origin_sandboxed: frame.origin_sandboxed, sandbox_flags: frame.sandbox_flags,
            forms_disabled: frame.forms_disabled, popups_disabled: frame.popups_disabled, ancestors: frame.ancestors.clone(), frame_policy: frame.frame_policy.clone(),
            containers: frame.containers.clone(), fullscreen: frame.fullscreen, dark: frame.dark,
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    enabled: bool,
    pub(super) revision: u64,
    sent: Vec<Placement>,
    denied: HashSet<(u64, u64)>,
    /// The browser has this name for the document of this frame.
    name: std::cell::RefCell<String>,
}

impl State {
    #[cfg(target_os = "android")]
    pub(super) fn has_fixed_child(&self) -> bool {
        self.sent.iter().any(|frame| frame.anchor == RemoteAnchor::Viewport && !frame.clip.is_empty())
    }

    #[cfg(target_os = "android")]
    pub(super) fn has_sticky_child(&self) -> bool {
        self.sent.iter().any(|frame| matches!(frame.anchor, RemoteAnchor::Sticky(_)) && !frame.clip.is_empty())
    }

    pub(super) fn configure(engine: &mut Engine, config: &ContentConfig) -> Self {
        engine.embedded = config.embedding.is_some();
        #[cfg(target_os = "android")]
        {
            if !crate::lab::isolated() { return Self::default(); }
            // A missing grant must still not allow local HTTP(S) frames.
            engine.isolate_frames(config.site.clone().unwrap_or_default());
        }
        #[cfg(not(target_os = "android"))]
        {
            let Some(site) = &config.site else { return Self::default() };
            if config.loader.fetcher.network_broker.is_none() { return Self::default(); }
            engine.isolate_frames(site.clone());
        }
        if let Some(parent) = &config.embedding {
            engine.set_remote_parent(parent.ancestors.clone(), parent.scripts_disabled, parent.origin_sandboxed);
            engine.restrict_remote_sandbox(parent.sandbox_flags);
            engine.set_remote_frame_name(parent.name.clone());
            if parent.forms_disabled { engine.disable_remote_forms(); }
            if !parent.popups_disabled { engine.allow_remote_popups(); }
        }
        let name = config.embedding.as_ref().map(|parent| parent.name.clone()).unwrap_or_default();
        State { enabled: true, name: name.into(), ..Default::default() }
    }

    /// Whether the page has remote children placed, i.e. may need mattes.
    pub(super) fn has_children(&self) -> bool { self.enabled && !self.sent.is_empty() }

    /// Where the browser draws them.
    pub(super) fn places(&self) -> impl Iterator<Item = super::tiled_layers::CpuPart> + '_ {
        use super::tiled_layers::CpuPart;
        self.sent.iter().filter(|frame| !frame.clip.is_empty()).map(|frame| match frame.anchor {
            RemoteAnchor::Document => CpuPart::Page(frame.clip),
            RemoteAnchor::Viewport => CpuPart::Fixed(frame.clip),
            RemoteAnchor::Sticky(_) => CpuPart::Anywhere,
        })
    }

    pub(super) fn has_anchored_child(&self) -> bool {
        self.sent.iter().any(|frame| frame.anchor != RemoteAnchor::Document && !frame.clip.is_empty())
    }

    pub(super) fn reset(&mut self) {
        self.sent.clear();
        self.denied.clear();
        // Keep revisions monotonic across commits in this worker.
    }
}

impl Worker {
    pub(super) fn allows_embedded_navigation(&self, request: &Request) -> bool {
        self.remote.enabled
            && request.dest == Destination::IFrame
            && embedding::valid_request(request)
            && self.config.embedding.as_ref().is_some_and(|parent| !parent.forms_disabled || request.method == "GET")
            && self.config.site.as_deref() == Some(sites::key_for_url(&request.url).as_str())
    }

    /// A frame load error never synthesizes a document at the target origin.
    /// The owner receives the same completion signal as a successful load.
    pub(super) fn reject_embedding(&mut self) {
        self.pending = None;
        self.navigation_client = None;
        self.awaiting_scripts = false;
        self.load_phase = None;
        self.send(FromContent::Loading { load: self.loads, phase: None });
    }

    /// Tell the browser the name the document has now, if it is a new one.
    pub(super) fn send_frame_name(&self) {
        if !self.remote.enabled || self.config.embedding.is_none() { return; }
        let Some(mut name) = self.page.as_ref().and_then(|p| p.window_name()) else { return };
        if name.len() > rabbithole_engine::MAX_REMOTE_NAME { name = String::new(); }
        if *self.remote.name.borrow() == name { return; }
        self.remote.name.replace(name.clone());
        (self.sink)(self.tab_id, self.epoch, FromContent::FrameName(name));
    }

    pub(super) fn sync_remote_frames(&mut self) {
        if !self.remote.enabled { return; }
        self.send_frame_name();
        let Some(page) = self.page.as_mut() else { return };
        // Hidden owners still create and navigate frames. Keep their
        // placement current without producing a raster while inactive.
        if self.dirty && !self.active {
            self.engine.flush_display_list(page);
        }
        let layers = page.remote_frame_layers();
        let refused: Vec<_> = layers.iter().filter(|f| !f.placement_only)
            .map(|f| ((f.id, f.navigation), f.name.len(), f.request.url.clone(), embedding::refusal(f))).collect();
        let (frames, denied) = Snapshot::select(layers, &self.remote.denied);
        let next: Vec<_> = frames.iter().map(Placement::from).collect();
        for (key, name, url, why) in &refused {
            if denied.contains(key) && !self.remote.denied.contains(key) {
                page.warn_frame(url, why);
            } else if *name > 0 && frames.iter().any(|f| (f.id, f.navigation) == *key && f.name.is_empty()) {
                page.warn_frame(url, "starts without its name: the frames of the page have too much in their names");
            }
        }
        for &(id, navigation) in denied.difference(&self.remote.denied) {
            page.release_remote_request(id, navigation);
            let _ = self.tx.send(Inbox::Ui(ToContent::RemoteLoaded { id, navigation, document: 0 }));
        }
        self.remote.denied = denied;
        if self.remote.sent != next {
            // The outgoing snapshot owns the last full request. Geometry
            // updates carry neither the form data nor a second load grant.
            for frame in frames.iter().filter(|frame| !frame.placement_only) {
                page.release_remote_request(frame.id, frame.navigation);
            }
            self.remote.revision = self.remote.revision.saturating_add(1);
            self.remote.sent = next;
            self.send(FromContent::RemoteFrames(Snapshot { revision: self.remote.revision, sender: Default::default(), frames }));
            // Even a pure clip/placement change needs a matching raster.
            self.dirty = true;
        }
        if let Some(request) = self.engine.take_top_navigation() {
            self.send(FromContent::NavigateTop(request));
        }
        for message in self.engine.take_remote_messages() {
            self.send(FromContent::RemoteMessage(message));
        }
    }
}
