//! UI-thread Win32 and WebView2 calls for the browser backend that wry does not make.

use serde_json::Value;
use std::ffi::c_void;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, DevToolsProtocolEventReceivedEventHandler,
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_27, ICoreWebView2Controller},
    ScreenCaptureStartingEventHandler, take_pwstr,
};
use windows_core::{HSTRING, Interface, PWSTR};

type Hwnd = *mut c_void;
type SubclassProc = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;

const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_ASYNCWINDOWPOS: u32 = 0x4000;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WM_POINTERDOWN: u32 = 0x0246;
/// Tells this subclass from others of the window.
const SUBCLASS_ID: usize = 0x7061_7365;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

impl Point {
    /// As a mouse message has it.
    fn packed(self) -> isize {
        ((self.y & 0xffff) << 16 | (self.x & 0xffff)) as isize
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    safe fn GetCursorPos(point: &mut Point) -> i32;
    safe fn WindowFromPoint(point: Point) -> Hwnd;
    fn ScreenToClient(window: Hwnd, point: *mut Point) -> i32;
    fn PostMessageW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
    safe fn GetFocus() -> Hwnd;
    fn SetFocus(window: Hwnd) -> Hwnd;
    fn IsChild(parent: Hwnd, window: Hwnd) -> i32;
    fn GetDpiForWindow(window: Hwnd) -> u32;
    fn SetWindowPos(
        window: Hwnd,
        after: Hwnd,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> i32;
}

#[link(name = "comctl32")]
unsafe extern "system" {
    fn SetWindowSubclass(window: Hwnd, procedure: SubclassProc, id: usize, data: usize) -> i32;
    fn RemoveWindowSubclass(window: Hwnd, procedure: SubclassProc, id: usize) -> i32;
    fn DefSubclassProc(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
}

/// The app's window, as the parent of its web views. Windows checks the handles it is given, so
/// one of a closed window is harmless.
#[derive(Clone, Copy)]
pub(super) struct Window(Hwnd);

impl Window {
    /// Takes the keyboard from a web view in this window, if one has it.
    pub(super) fn take_focus(self) {
        let focused = GetFocus();
        // SAFETY: Both calls take window handles by value and fail on stale ones.
        unsafe {
            if !focused.is_null() && IsChild(self.0, focused) != 0 {
                SetFocus(self.0);
            }
        }
    }

    /// Hands the app a turn of the wheel over one of its web views, which Windows gave the view.
    /// The page asks for it, so it counts only while the pointer is there.
    pub(super) fn scroll(self, distance: i16) {
        let mut pointer = Point::default();
        if GetCursorPos(&mut pointer) == 0 {
            return;
        }
        let mut inside = pointer;
        // SAFETY: These take window handles by value and fail on stale ones. The point is a live
        // variable, and the messages carry no pointers.
        unsafe {
            if IsChild(self.0, WindowFromPoint(pointer)) == 0
                || ScreenToClient(self.0, &mut inside) == 0
            {
                return;
            }
            // The app last saw the pointer before it entered the view.
            PostMessageW(self.0, WM_MOUSEMOVE, 0, inside.packed());
            let wheel = usize::from(distance as u16) << 16;
            PostMessageW(self.0, WM_MOUSEWHEEL, wheel, pointer.packed());
        }
    }

    pub(super) fn dpi(self) -> u32 {
        // SAFETY: Takes a window handle by value; the answer for a stale one is 0.
        unsafe { GetDpiForWindow(self.0) }
    }
}

/// While it lives, a click on the app's own controls takes the keyboard from the page. Windows
/// leaves it with the child window, and winit does not ask for it.
pub(super) struct ClickFocus(Window);

impl ClickFocus {
    pub(super) fn install(window: isize) -> Option<Self> {
        let window = window as Hwnd;
        // SAFETY: Runs on the thread of the window, which is alive. The procedure is a static
        // function that uses no data, and is removed on drop.
        let installed = unsafe { SetWindowSubclass(window, clicked, SUBCLASS_ID, 0) };
        (installed != 0).then_some(Self(Window(window)))
    }

    pub(super) fn window(&self) -> Window {
        self.0
    }
}

impl Drop for ClickFocus {
    fn drop(&mut self) {
        // SAFETY: Matches the installation, on the same thread. It fails when the window went
        // first, which removes its subclasses.
        unsafe { RemoveWindowSubclass(self.0.0, clicked, SUBCLASS_ID) };
    }
}

unsafe extern "system" fn clicked(
    window: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    _data: usize,
) -> isize {
    // A click in a web view goes to the view's own window, never here.
    if matches!(
        message,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_POINTERDOWN
    ) {
        Window(window).take_focus();
    }
    // SAFETY: Passes the message on unchanged, from within the subclass procedure.
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

/// Screen capture is not among the permissions a page asks for. Runtimes that cannot tell the
/// app about it let the user choose what to share.
pub(super) fn deny_screen_capture(webview: &ICoreWebView2) {
    let Ok(webview) = webview.cast::<ICoreWebView2_27>() else {
        return;
    };
    let deny = ScreenCaptureStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: WebView2 passes live arguments for the time of the call.
            unsafe { args.SetCancel(true)? };
        }
        Ok(())
    }));
    let mut token = 0;
    // SAFETY: Runs on the UI thread that made the view, which keeps the handler until it closes.
    if let Err(error) = unsafe { webview.add_ScreenCaptureStarting(&deny, &mut token) } {
        eprintln!("paseo-desktop: cannot deny screen capture: {error}");
    }
}

/// Puts the window of a view at `shown`, and all of its page at `whole` inside of that, which cuts
/// it off. Both are pixels from the top left of what they are in: left, top, width, height.
pub(super) fn place(
    controller: &ICoreWebView2Controller,
    shown: [i32; 4],
    whole: [i32; 4],
) -> Result<(), String> {
    let mut bounds = Default::default();
    let mut window = Default::default();
    // SAFETY: Runs on the UI thread that made the view, and writes to live variables.
    unsafe {
        controller
            .Bounds(&mut bounds)
            .and_then(|()| controller.ParentWindow(&mut window))
            .and_then(|()| {
                [bounds.left, bounds.top] = [whole[0], whole[1]];
                [bounds.right, bounds.bottom] = [whole[0] + whole[2], whole[1] + whole[3]];
                controller.SetBounds(bounds)
            })
            .map_err(|e| e.to_string())?;
    }
    let [x, y, width, height] = shown;
    let flags = SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER;
    // SAFETY: Takes window handles by value and fails on stale ones.
    match unsafe { SetWindowPos(window.0, std::ptr::null_mut(), x, y, width, height, flags) } {
        0 => Err(std::io::Error::last_os_error().to_string()),
        _ => Ok(()),
    }
}

/// Lets the page draw or not, whether its window shows or not.
pub(super) fn set_drawing(
    controller: &ICoreWebView2Controller,
    active: bool,
) -> Result<(), String> {
    // SAFETY: Runs on the UI thread that made the view.
    unsafe { controller.SetIsVisible(active) }.map_err(|e| e.to_string())
}

/// How much the user zoomed the page.
pub(super) fn zoom(controller: &ICoreWebView2Controller) -> f64 {
    let mut zoom = 1.;
    // SAFETY: Runs on the UI thread that made the view, and writes to a live variable.
    match unsafe { controller.ZoomFactor(&mut zoom) } {
        Ok(()) => zoom,
        Err(_) => 1.,
    }
}

/// Calls a method of the DevTools protocol. Calls of one page run in the order they were made.
pub(super) fn call(
    webview: &ICoreWebView2,
    method: &str,
    parameters: &Value,
    done: impl FnOnce(Result<Value, String>) + 'static,
) -> Result<(), String> {
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
        move |status: windows_core::Result<()>, result| {
            done(match status {
                Ok(()) => serde_json::from_str(&result).map_err(|e| e.to_string()),
                Err(error) => Err(error.to_string()),
            });
            Ok(())
        },
    ));
    let (method, parameters) = (HSTRING::from(method), HSTRING::from(parameters.to_string()));
    // SAFETY: Runs on the UI thread that made the view. WebView2 copies the strings and keeps the
    // handler until the call ends.
    unsafe { webview.CallDevToolsProtocolMethod(&method, &parameters, &handler) }
        .map_err(|e| e.to_string())
}

/// Hands the events of that name to `handle` for as long as the view lives.
pub(super) fn on_event(
    webview: &ICoreWebView2,
    name: &str,
    handle: impl Fn(&ICoreWebView2, Value) + 'static,
) -> Result<(), String> {
    let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(
        move |webview: Option<ICoreWebView2>, args| {
            if let (Some(webview), Some(args)) = (webview, args) {
                let mut json = PWSTR::null();
                // SAFETY: WebView2 passes live arguments for the time of the call, and fills in a
                // string that `take_pwstr` frees.
                let json = unsafe {
                    args.ParameterObjectAsJson(&mut json)?;
                    take_pwstr(json)
                };
                handle(&webview, serde_json::from_str(&json).unwrap_or_default());
            }
            Ok(())
        },
    ));
    let mut token = 0;
    // SAFETY: Runs on the UI thread that made the view, which keeps the handler until it closes.
    unsafe {
        webview
            .GetDevToolsProtocolEventReceiver(&HSTRING::from(name))
            .and_then(|events| events.add_DevToolsProtocolEventReceived(&handler, &mut token))
    }
    .map_err(|e| e.to_string())
}
