//! Browser tabs in WebView2, as child windows of the app's window.

use super::{
    BrowserWebview, BrowserWebviewFactory, Document, NativeCapabilities, NativeInput,
    ScreenshotTarget, WebviewEvent, WebviewEventSink, WebviewSpec, devtools_windows::DevTools,
    native_windows, page,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use wry::{
    NewWindowResponse, PermissionKind, PermissionResponse, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
    http::{Response, header},
    raw_window_handle::RawWindowHandle,
};

/// wry's own arguments also turn SmartScreen off, which protects a tab that opens any page.
const BROWSER_ARGUMENTS: &str = "--disable-features=msWebOOUI,msPdfOOUI";

/// Starts what `frame_wheel.js` posts. All else a frame posts is JSON.
const WHEEL_MESSAGE: &str = "paseo-wheel:";
const FRAME_WHEEL: &str = include_str!("frame_wheel.js");

/// How far a page that does not scroll wants the app scrolled, if that is what it posted.
fn wheel_message(body: &str) -> Option<i16> {
    let distance: f64 = body.strip_prefix(WHEEL_MESSAGE)?.parse().ok()?;
    // The cast saturates, and makes no number 0.
    Some(distance.round() as i16)
}

pub struct WryWebviewFactory {
    window: rune::WindowHandle,
    /// The directory that holds what WebView2 keeps, below.
    data: PathBuf,
    contexts: RefCell<BTreeMap<PathBuf, WebContext>>,
    /// Gives the keyboard back when the app is clicked. None before the window has a handle.
    clicks: Option<native_windows::ClickFocus>,
}

impl WryWebviewFactory {
    pub fn new(window: rune::WindowHandle, data: PathBuf) -> Self {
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
            data,
            contexts: RefCell::default(),
            clicks,
        }
    }
}

/// The arguments of the browser process for pages that go through the proxy, if any.
fn browser_arguments(proxy_port: Option<u16>) -> String {
    match proxy_port {
        // Chromium would connect to this computer itself for addresses such as `localhost`, which
        // are the ones that mean the other host.
        Some(port) => format!(
            "{BROWSER_ARGUMENTS} --proxy-server=socks5://127.0.0.1:{port} \
             --proxy-bypass-list=<-loopback>"
        ),
        None => BROWSER_ARGUMENTS.to_owned(),
    }
}

/// Where WebView2 keeps the cookies, storage and cache of a tab. One browser process with one set
/// of arguments uses a directory, and all profiles in it.
fn data_directory(data: &Path, spec: &WebviewSpec) -> PathBuf {
    match (spec.proxy_port, spec.data_store_identifier) {
        (Some(_), Some(store)) => data.join("webview2-hosts").join(profile_name(store)),
        _ => data.join("webview2"),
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
        let data = data_directory(&self.data, &spec);
        let mut contexts = self.contexts.borrow_mut();
        let context = contexts
            .entry(data.clone())
            .or_insert_with(|| WebContext::new(Some(data)));
        let view = self
            .window
            .with_raw_handle(|handle| {
                let mut builder = WebViewBuilder::new_with_web_context(context)
                    .with_additional_browser_args(browser_arguments(spec.proxy_port))
                    .with_permission_handler(permission);
                if let Some(store) = spec.data_store_identifier {
                    builder = builder.with_profile_name(profile_name(store));
                }
                let script = format!("window.__paseoNativeDialogs = true;\n{}", spec.init_script);
                page::builder(builder, &spec, script, &events).build_as_child(&handle)
            })?
            .map_err(|e| e.to_string())?;
        Ok(Box::new(self.finish(view, None, events)?))
    }

    fn create_document(
        &self,
        _: &str,
        document: &Document,
        rect: [f32; 4],
        events: Option<WebviewEventSink>,
    ) -> Result<Box<dyn BrowserWebview>, String> {
        let data = self.data.join("webview2");
        let mut contexts = self.contexts.borrow_mut();
        let context = contexts
            .entry(data.clone())
            .or_insert_with(|| WebContext::new(Some(data)));
        let loaded = Cell::new(false);
        let (content_type, policy) = document_headers(document);
        let bytes: Arc<[u8]> = document.bytes.as_slice().into();
        let view = self
            .window
            .with_raw_handle(|handle| {
                let mut builder = WebViewBuilder::new_with_web_context(context)
                    .with_additional_browser_args(browser_arguments(None));
                if !document.scripts {
                    builder = builder.with_javascript_disabled();
                }
                if let Some(events) = events {
                    let window = self.clicks.as_ref().map(native_windows::ClickFocus::window);
                    builder = builder
                        .with_initialization_script(
                            FRAME_WHEEL.replace("__PREFIX__", WHEEL_MESSAGE),
                        )
                        .with_ipc_handler(move |request| {
                            let body = request.into_body();
                            match (wheel_message(&body), window) {
                                (Some(distance), Some(window)) => window.scroll(distance),
                                _ => events(WebviewEvent::Ipc(body)),
                            }
                        });
                }
                builder
                    .with_bounds(page::bounds(rect))
                    .with_visible(false)
                    .with_incognito(true)
                    .with_permission_handler(|_| PermissionResponse::Deny)
                    .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
                    // The document itself loads under this URL, once; its links only move
                    // within it.
                    .with_navigation_handler(move |url| match url.strip_prefix(DOCUMENT_URL) {
                        Some("") => !loaded.replace(true),
                        Some(rest) => rest.starts_with('#'),
                        None => false,
                    })
                    // `NavigateToString` takes HTML only, and 2 MB at most.
                    .with_custom_protocol(DOCUMENT_SCHEME.into(), move |_, request| {
                        let mut response =
                            Response::builder().header(header::CONTENT_TYPE, &content_type);
                        if let Some(policy) = policy {
                            response = response.header(header::CONTENT_SECURITY_POLICY, policy);
                        }
                        let found = request.uri().path() == "/";
                        let body = if found { bytes.to_vec() } else { Vec::new() };
                        response
                            .status(if found { 200 } else { 404 })
                            .body(body.into())
                            .unwrap_or_default()
                    })
                    .with_url(format!("{DOCUMENT_SCHEME}://localhost/"))
                    .with_devtools(cfg!(debug_assertions))
                    .build_as_child(&handle)
            })?
            .map_err(|e| e.to_string())?;
        let clip = Clip {
            shown: Cell::new(rect),
            whole: Cell::new([0., 0., rect[2], rect[3]]),
        };
        let view = self.finish(view, Some(clip), Arc::new(|_| {}))?;
        view.set_bounds(rect)?;
        Ok(Box::new(view))
    }
}

const DOCUMENT_SCHEME: &str = "paseo-document";
/// How wry spells `paseo-document://localhost/` for WebView2.
const DOCUMENT_URL: &str = "http://paseo-document.localhost/";

/// The content type of a document, and the policy that keeps it apart from everything else.
fn document_headers(document: &Document) -> (String, Option<&'static str>) {
    let media_type = &document.media_type;
    let content_type = if media_type.starts_with("text/") {
        format!("{media_type}; charset=utf-8")
    } else {
        media_type.clone()
    };
    let policy = if document.scripts {
        // Without `allow-same-origin` the page has no origin, as a frame of the web clients.
        Some("sandbox allow-scripts allow-forms allow-modals allow-pointer-lock")
    } else if media_type == "application/pdf" {
        // Chromium does not start its viewer in a sandbox.
        None
    } else {
        Some("sandbox")
    };
    (content_type, policy)
}

impl WryWebviewFactory {
    fn finish(
        &self,
        view: WebView,
        clip: Option<Clip>,
        events: WebviewEventSink,
    ) -> Result<WindowsWebview, String> {
        native_windows::deny_screen_capture(&view.webview());
        let devtools = DevTools::install(view.webview(), events.clone())?;
        Ok(WindowsWebview {
            view,
            clip,
            window: self.clicks.as_ref().map(native_windows::ClickFocus::window),
            dpi: Cell::new(None),
            shown: Cell::new(false),
            automated: Cell::new(false),
            devtools,
            events,
        })
    }
}

/// What shows of a document, and where all of it is from there.
struct Clip {
    shown: Cell<[f32; 4]>,
    whole: Cell<[f32; 4]>,
}

/// Rounds the edges rather than the size, so that what touches still does, and always in the same
/// direction, so that a document keeps its size when it is scrolled past the edge.
fn pixels([x, y, width, height]: [f32; 4], scale: f32) -> [i32; 4] {
    let edge = |at: f32| (at * scale + 0.5).floor() as i32;
    let (left, top) = (edge(x), edge(y));
    [left, top, edge(x + width) - left, edge(y + height) - top]
}

struct WindowsWebview {
    view: WebView,
    /// None for a browser tab, which nothing cuts off.
    clip: Option<Clip>,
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
    fn place(&self, clip: &Clip) -> Result<(), String> {
        let dpi = self.window.map(native_windows::Window::dpi);
        let scale = dpi.unwrap_or(96) as f32 / 96.;
        let (shown, whole) = (clip.shown.get(), clip.whole.get());
        native_windows::place(
            &self.view.controller(),
            pixels(shown, scale),
            pixels(whole, scale),
        )?;
        self.dpi.set(dpi);
        Ok(())
    }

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
        if let Some(clip) = &self.clip {
            clip.shown.set(rect);
            return self.place(clip);
        }
        self.view
            .set_bounds(page::bounds(rect))
            .map_err(|e| e.to_string())?;
        self.dpi.set(self.window.map(native_windows::Window::dpi));
        Ok(())
    }
    fn bounds_outdated(&self) -> bool {
        self.dpi.get() != self.window.map(native_windows::Window::dpi)
    }
    fn set_whole(&self, rect: [f32; 4]) -> Result<(), String> {
        let clip = self.clip.as_ref().ok_or("Not a document")?;
        clip.whole.set(rect);
        self.place(clip)
    }
    fn set_behind(&self, [r, g, b]: [u8; 3]) -> Result<(), String> {
        // Below a transparent view, Windows shows what the app drew there before the view came.
        self.view
            .set_background_color((r, g, b, 255))
            .map_err(|e| e.to_string())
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
    fn only_the_wheel_script_scrolls_the_app() {
        assert_eq!(wheel_message("paseo-wheel:-120"), Some(-120));
        assert_eq!(wheel_message("paseo-wheel:1e9"), Some(i16::MAX));
        assert_eq!(wheel_message("paseo-wheel:NaN"), Some(0));
        assert_eq!(wheel_message("paseo-wheel:{}"), None);
        assert_eq!(wheel_message("\"paseo-wheel:120\""), None);
        assert!(FRAME_WHEEL.contains("\"__PREFIX__\""));
    }

    #[test]
    fn a_proxied_host_has_data_and_arguments_of_its_own() {
        let spec = |proxy_port, store| WebviewSpec {
            initial_bounds: [0.; 4],
            browser_id: "a".into(),
            url: None,
            init_script: String::new(),
            data_store_identifier: store,
            proxy_port,
        };
        let data = |port, store| data_directory(Path::new("data"), &spec(port, store));
        let own = data(None, None);
        assert_eq!(own, data(None, Some([1; 16])), "profiles share a directory");
        let host = data(Some(1080), Some([1; 16]));
        assert_ne!(host, own);
        assert_ne!(host, data(Some(1080), Some([2; 16])));
        assert_eq!(host, data(Some(1081), Some([1; 16])), "it outlives a port");

        assert_eq!(browser_arguments(None), BROWSER_ARGUMENTS);
        let proxied = browser_arguments(Some(1080));
        assert!(proxied.starts_with(BROWSER_ARGUMENTS));
        assert!(proxied.contains(" --proxy-server=socks5://127.0.0.1:1080 "));
        assert!(proxied.ends_with(" --proxy-bypass-list=<-loopback>"));
    }

    #[test]
    fn documents_have_no_origin_of_their_own() {
        let headers = |media_type: &str, scripts| {
            document_headers(&Document {
                media_type: media_type.into(),
                bytes: Vec::new(),
                scripts,
            })
        };
        let (content_type, policy) = headers("text/html", true);
        assert_eq!(content_type, "text/html; charset=utf-8");
        let policy = policy.unwrap();
        assert!(policy.starts_with("sandbox allow-scripts"));
        assert!(!policy.contains("allow-same-origin"));
        assert_eq!(
            headers("image/png", false),
            ("image/png".into(), Some("sandbox"))
        );
        assert_eq!(headers("application/pdf", false).1, None);
    }

    #[test]
    fn documents_side_by_side_leave_no_gap() {
        let [_, top, _, height] = pixels([0., 10.3, 5., 7.1], 1.25);
        let [_, next, _, _] = pixels([0., 17.4, 5., 7.1], 1.25);
        assert_eq!(top + height, next);
        assert_eq!(pixels([-3., -40., 100., 200.], 1.5), [-4, -60, 150, 300]);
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
