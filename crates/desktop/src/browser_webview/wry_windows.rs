//! Browser tabs in WebView2, as child windows of the app's window.

use super::{
    BrowserWebview, BrowserWebviewFactory, Document, NativeCapabilities, NativeInput,
    ScreenshotTarget, WebviewEvent, WebviewEventSink, WebviewSpec, devtools_windows::DevTools,
    native_windows, page,
};
use std::cell::{Cell, RefCell};
use wry::{
    PermissionKind, PermissionResponse, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows, raw_window_handle::RawWindowHandle,
};

/// wry's own arguments also turn SmartScreen off, which protects a tab that opens any page.
const BROWSER_ARGUMENTS: &str = "--disable-features=msWebOOUI,msPdfOOUI";

pub struct WryWebviewFactory {
    window: rune::WindowHandle,
    /// Where WebView2 keeps the cookies, storage and cache of all profiles.
    context: RefCell<WebContext>,
    /// Gives the keyboard back when the app is clicked. None before the window has a handle.
    clicks: Option<native_windows::ClickFocus>,
}

impl WryWebviewFactory {
    pub fn new(window: rune::WindowHandle, data: std::path::PathBuf) -> Self {
        let clicks = window
            .with_raw_handle(|handle| match handle.as_raw() {
                RawWindowHandle::Win32(handle) => {
                    native_windows::ClickFocus::install(handle.hwnd.get())
                }
                _ => None,
            })
            .ok()
            .flatten();
        Self {
            window,
            context: RefCell::new(WebContext::new(Some(data))),
            clicks,
        }
    }
}

/// Pages get no device or notification. WebView2 asks the user about the rest.
fn permission(kind: PermissionKind) -> PermissionResponse {
    match kind {
        PermissionKind::ClipboardRead
        | PermissionKind::FileSystemAccess
        | PermissionKind::AutomaticDownloads
        | PermissionKind::Autoplay => PermissionResponse::Default,
        _ => PermissionResponse::Deny,
    }
}

/// The WebView2 profile of a data store. All tabs of a profile share its cookies.
fn profile_name(store: [u8; 16]) -> String {
    let mut name = "paseo-".to_owned();
    for byte in store {
        name.push_str(&format!("{byte:02x}"));
    }
    name
}

impl BrowserWebviewFactory for WryWebviewFactory {
    fn native_capabilities(&self) -> NativeCapabilities {
        NativeCapabilities {
            screenshot: true,
            input: true,
            dialogs: true,
        }
    }

    fn create(
        &self,
        spec: WebviewSpec,
        events: WebviewEventSink,
    ) -> Result<Box<dyn BrowserWebview>, String> {
        if spec.proxy_port.is_some() {
            // Without the proxy, the page would come from this computer instead of the host.
            return Err("pages of a remote host are not supported on Windows yet".into());
        }
        let mut context = self.context.borrow_mut();
        let view = self
            .window
            .with_raw_handle(|handle| {
                let mut builder = WebViewBuilder::new_with_web_context(&mut context)
                    .with_additional_browser_args(BROWSER_ARGUMENTS)
                    .with_permission_handler(permission);
                if let Some(store) = spec.data_store_identifier {
                    builder = builder.with_profile_name(profile_name(store));
                }
                let script = format!("window.__paseoNativeDialogs = true;\n{}", spec.init_script);
                page::builder(builder, &spec, script, &events).build_as_child(&handle)
            })?
            .map_err(|e| e.to_string())?;
        native_windows::deny_screen_capture(&view.webview());
        let devtools = DevTools::install(view.webview(), events.clone())?;
        Ok(Box::new(WindowsWebview {
            view,
            window: self.clicks.as_ref().map(native_windows::ClickFocus::window),
            dpi: Cell::new(None),
            shown: Cell::new(false),
            automated: Cell::new(false),
            devtools,
            events,
        }))
    }

    fn create_document(
        &self,
        _: &str,
        _: &Document,
        _: [f32; 4],
        _: Option<WebviewEventSink>,
    ) -> Result<Box<dyn BrowserWebview>, String> {
        Err("documents are not supported on Windows yet".into())
    }
}

struct WindowsWebview {
    view: WebView,
    window: Option<native_windows::Window>,
    /// What the last bounds were scaled with.
    dpi: Cell<Option<u32>>,
    /// Whether the page shows, and whether automation uses it meanwhile.
    shown: Cell<bool>,
    automated: Cell<bool>,
    devtools: DevTools,
    events: WebviewEventSink,
}

impl WindowsWebview {
    /// A page that does not draw answers no screenshot, and holds pointer moves back.
    fn update_drawing(&self) -> Result<(), String> {
        let active = self.shown.get() || self.automated.get();
        native_windows::set_drawing(&self.view.controller(), active)
    }

    /// A hidden or closed page must not keep the keyboard.
    fn release_focus(&self) {
        if let Some(window) = self.window {
            window.take_focus();
        }
    }
}

impl Drop for WindowsWebview {
    fn drop(&mut self) {
        self.release_focus();
    }
}

impl BrowserWebview for WindowsWebview {
    fn load_url(&self, url: &str) -> Result<(), String> {
        self.view.load_url(url).map_err(|e| e.to_string())
    }
    fn can_go_back(&self) -> Result<bool, String> {
        self.view.can_go_back().map_err(|e| e.to_string())
    }
    fn can_go_forward(&self) -> Result<bool, String> {
        self.view.can_go_forward().map_err(|e| e.to_string())
    }
    fn reload(&self) -> Result<(), String> {
        self.view.reload().map_err(|e| e.to_string())
    }
    fn evaluate(&self, script: &str) -> Result<(), String> {
        self.view.evaluate_script(script).map_err(|e| e.to_string())
    }
    fn set_bounds(&self, rect: [f32; 4]) -> Result<(), String> {
        self.view
            .set_bounds(page::bounds(rect))
            .map_err(|e| e.to_string())?;
        self.dpi.set(self.window.map(native_windows::Window::dpi));
        Ok(())
    }
    fn bounds_outdated(&self) -> bool {
        self.dpi.get() != self.window.map(native_windows::Window::dpi)
    }
    fn set_visible(&self, visible: bool) -> Result<(), String> {
        if !visible {
            self.release_focus();
        }
        self.view.set_visible(visible).map_err(|e| e.to_string())?;
        self.shown.set(visible);
        self.update_drawing()
    }
    fn focus(&self) -> Result<(), String> {
        self.view.focus().map_err(|e| e.to_string())
    }
    fn focus_app(&self) -> Result<(), String> {
        self.view.focus_parent().map_err(|e| e.to_string())
    }
    fn take_screenshot(&self, call_id: &str, target: ScreenshotTarget) -> Result<(), String> {
        let events = self.events.clone();
        let call_id = call_id.to_owned();
        let dpi = self.window.map_or(96, native_windows::Window::dpi);
        let density = f64::from(dpi) / 96. * native_windows::zoom(&self.view.controller());
        self.devtools
            .take_screenshot(target, density, move |result| {
                events(WebviewEvent::Screenshot {
                    call_id: call_id.clone(),
                    result,
                });
            })
    }
    fn send_input(&self, input: &[NativeInput]) -> Result<(), String> {
        self.devtools.send_input(input)
    }
    fn insert_text(&self, text: &str) -> Result<(), String> {
        self.devtools.insert_text(text)
    }
    fn set_dialog_capture(&self, active: bool) -> Result<(), String> {
        self.automated.set(active);
        self.update_drawing()?;
        self.devtools.set_capture(active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_get_no_device_or_notification() {
        for kind in [
            PermissionKind::Microphone,
            PermissionKind::Camera,
            PermissionKind::Geolocation,
            PermissionKind::Notifications,
            PermissionKind::DisplayCapture,
            PermissionKind::Midi,
            PermissionKind::Sensors,
            PermissionKind::Other,
        ] {
            assert_eq!(permission(kind), PermissionResponse::Deny);
        }
    }

    #[test]
    fn profiles_have_names_webview2_accepts() {
        let name = profile_name([0xab; 16]);
        assert_eq!(name, format!("paseo-{}", "ab".repeat(16)));
        assert_ne!(name, profile_name([0; 16]));
        // Letters, digits and a few signs, at most 64 of them.
        assert!(name.len() <= 64);
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    }
}
