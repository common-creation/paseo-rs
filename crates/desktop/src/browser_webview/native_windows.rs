//! UI-thread Win32 and WebView2 calls for the browser backend that wry does not make.

use std::ffi::c_void;
use webview2_com::{
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_27},
    ScreenCaptureStartingEventHandler,
};
use windows_core::Interface;

type Hwnd = *mut c_void;
type SubclassProc = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;

const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WM_POINTERDOWN: u32 = 0x0246;
/// Tells this subclass from others of the window.
const SUBCLASS_ID: usize = 0x7061_7365;

#[link(name = "user32")]
unsafe extern "system" {
    safe fn GetFocus() -> Hwnd;
    fn SetFocus(window: Hwnd) -> Hwnd;
    fn IsChild(parent: Hwnd, window: Hwnd) -> i32;
    fn GetDpiForWindow(window: Hwnd) -> u32;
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
