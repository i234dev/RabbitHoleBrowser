//! The application icon shown in window decorations, the taskbar and the Dock.

use winit::window::{Icon, WindowAttributes};

static WINDOW_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon/rabbithole-128.png");
#[cfg(target_os = "macos")]
static DOCK_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon/rabbithole-256.png");

fn window_icon() -> Option<Icon> {
    let decoded = image::load_from_memory_with_format(WINDOW_ICON_PNG, image::ImageFormat::Png)
        .map_err(|e| e.to_string())
        .map(|i| i.to_rgba8());
    match decoded.and_then(|rgba| {
        let (w, h) = rgba.dimensions();
        Icon::from_rgba(rgba.into_raw(), w, h).map_err(|e| e.to_string())
    }) {
        Ok(icon) => Some(icon),
        Err(e) => {
            eprintln!("rabbithole: could not load the window icon: {e}");
            None
        }
    }
}

/// Adds the window (and, on Windows, the taskbar) icon to the attributes.
pub fn with_icon(attrs: WindowAttributes) -> WindowAttributes {
    let Some(icon) = window_icon() else { return attrs };
    #[cfg(windows)]
    let attrs = {
        use winit::platform::windows::WindowAttributesExtWindows;
        attrs.with_taskbar_icon(Some(icon.clone()))
    };
    attrs.with_window_icon(Some(icon))
}

/// Sets the macOS Dock icon, which winit has no API for.
#[cfg(target_os = "macos")]
pub fn set_dock_icon() {
    use objc2::rc::Retained;
    use objc2::ClassType;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{MainThreadMarker, NSData};
    let Some(mtm) = MainThreadMarker::new() else { return };
    let data = NSData::with_bytes(DOCK_ICON_PNG);
    let image: Option<Retained<NSImage>> = NSImage::initWithData(NSImage::alloc(), &data);
    match image {
        Some(image) => unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) },
        None => eprintln!("rabbithole: could not load the Dock icon"),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_dock_icon() {}
