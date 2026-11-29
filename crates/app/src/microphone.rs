//! The microphone for dictation (Linux only; docs/dictation.md).
//!
//! WebKitGTK ships with `navigator.mediaDevices.getUserMedia` switched off:
//! its `enable-media-stream` setting defaults to false and Tauri leaves it
//! there, so the page would find no microphone API at all. This turns the
//! setting on for the main window's webview. Whether a request is granted is
//! decided elsewhere (`on_permission_request` in lib.rs); recording itself
//! needs WebKit's GStreamer audio source on the system (PipeWire or
//! PulseAudio), which the page reports as a missing microphone when absent.

use tauri::{Manager, Runtime};
use webkit2gtk::{SettingsExt, WebViewExt};

/// Lets the main window's page ask for the microphone.
pub fn enable<R: Runtime>(app: &tauri::App<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Err(e) = window.with_webview(|platform| install(&platform.inner())) {
        eprintln!("microphone: could not reach the webview ({e}); dictation finds no microphone");
    }
}

/// Through WebKit's own getter: the view's `settings` property can be
/// written but not read, so the settings object is not reachable by name.
fn install(view: &webkit2gtk::WebView) {
    if let Some(settings) = view.settings() {
        settings.set_enable_media_stream(true);
    }
}
