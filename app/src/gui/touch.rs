//! Where a touch drag scrolls (platform-independent so it is unit-tested
//! on the desktop; the gesture handling itself is in `android.rs`).
//!
//! Touch scrolling never dispatches `wheel` events, as in other mobile
//! browsers: scripts that cancel `wheel` (sliders, scroll locks) must not
//! stop a finger from scrolling, and a busy content thread must not delay
//! every finger move.

/// The path a touch drag or fling takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TouchRoute {
    /// The viewport scrolls on the UI side.
    #[default]
    Page,
    /// An inner scroll container scrolls on the content thread
    /// (`ToContent::TouchScroll`), chaining to the page at its end.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        assert_eq!(touch_route(false, false), TouchRoute::Page);
        assert_eq!(touch_route(false, true), TouchRoute::Content);
        assert_eq!(touch_route(true, false), TouchRoute::Popup);
        assert_eq!(touch_route(true, true), TouchRoute::Popup);
        assert_eq!(TouchRoute::Content.name(), "content");
    }
}
