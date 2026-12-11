//! Where a touch drag scrolls (platform-independent so it is unit-tested
//! on the desktop; the gesture handling itself is in `android.rs`).
//!
//! Touch scrolling never dispatches `wheel` events, as in other mobile
//! browsers: scripts that cancel `wheel` (sliders, scroll locks) must not
//! stop a finger from scrolling, and a busy content thread must not delay
//! every finger move.

#[cfg(any(target_os = "android", test))]
pub(super) mod gesture;

/// The path a touch drag or fling takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TouchRoute {
    /// The viewport scrolls on the UI side.
    #[default]
    Page,
    /// An inner scroll container scrolls on the content thread and can
    /// return steps to the viewport when it reaches an edge.
    Content,
    /// A popup (dropdown, menu) under the finger takes the desktop
    /// wheel path.
    Popup,
}

impl TouchRoute {
    pub fn name(self) -> &'static str {
        match self {
            TouchRoute::Page => "page",
            TouchRoute::Content => "content",
            TouchRoute::Popup => "popup",
        }
    }
}

/// Route of a drag that starts over the page. `over_container`: a scroll
/// container under the finger can scroll along the drag's dominant axis
/// (one that only overflows the other way does not count). A page-wide
/// `wheel` listener plays no part in it.
pub fn touch_route(over_popup: bool, over_container: bool) -> TouchRoute {
    if over_popup {
        TouchRoute::Popup
    } else if over_container {
        TouchRoute::Content
    } else {
        TouchRoute::Page
    }
}

/// Does a step handed back by the content thread latch the rest of the
/// gesture to the page? Only while a drag or fling runs (on the page
/// route a step can only be one still in flight after the latch); a popup
/// keeps the desktop wheel path.
pub fn chains_to_page(route: TouchRoute, gesture_active: bool) -> bool {
    route != TouchRoute::Popup && gesture_active
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chaining_latches_active_gestures() {
        assert!(chains_to_page(TouchRoute::Content, true));
        assert!(!chains_to_page(TouchRoute::Content, false));
        assert!(chains_to_page(TouchRoute::Page, true));
        assert!(!chains_to_page(TouchRoute::Page, false));
        assert!(!chains_to_page(TouchRoute::Popup, true));
    }

    #[test]
    fn routes() {
        assert_eq!(touch_route(false, false), TouchRoute::Page);
        assert_eq!(touch_route(false, true), TouchRoute::Content);
        assert_eq!(touch_route(true, false), TouchRoute::Popup);
        assert_eq!(touch_route(true, true), TouchRoute::Popup);
        assert_eq!(TouchRoute::Content.name(), "content");
    }
}
