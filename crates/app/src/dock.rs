//! The macOS Dock icon follows the window: while the window is hidden in the menu-bar tray the app runs as an
//! "accessory" (no Dock icon, not in Cmd+Tab), so there is no Dock icon that does nothing when clicked
//! (winit does not report Dock clicks). Showing the window brings the Dock icon back. No-op elsewhere.

#[cfg(target_os = "macos")]
pub fn set_visible(visible: bool) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    // the UI runs on the main thread; anywhere else, leave the Dock alone
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let policy = if visible {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    };
    if app.activationPolicy() != policy {
        app.setActivationPolicy(policy);
    }
    if visible {
        // an accessory app that becomes regular is not brought to the front on its own
        #[allow(deprecated)] // `activate()` needs macOS 14; the minimum is 11
        app.activateIgnoringOtherApps(true);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_visible(_visible: bool) {}
