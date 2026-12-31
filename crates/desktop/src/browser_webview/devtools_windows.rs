//! Screenshots, input and dialogs of browser automation, over WebView2's DevTools protocol.
//! Its input is trusted by pages and needs neither the pointer nor the keyboard of the user.

use super::{
    ElementArea, FullDocumentSize, InputModifiers, MouseButton, NativeDialog, NativeInput,
    ScreenshotError, ScreenshotImage, ScreenshotTarget, WebviewEvent, WebviewEventSink,
    native_windows,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::ImageFormat;
use paseo_protocol::browser::{BrowserDialogAction, BrowserDialogType};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    io::Cursor,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;

/// The longest side Chromium can draw at once, in pixels.
const MAX_PIXELS: f64 = 16_384.;

/// Calls whose outcome nothing waits for.
fn send(webview: &ICoreWebView2, method: &str, parameters: &Value) -> Result<(), String> {
    native_windows::call(webview, method, parameters, |_| {})
}

/// A drag of the page's own content. Windows would follow the real pointer, so Chromium hands the
/// content over and the page gets its events from here.
#[derive(Default)]
struct Drag {
    content: Option<Value>,
    /// The end of the pointer's way. Whether the page drags anything can turn out only later.
    release: Option<Value>,
}

/// What automation keeps for one page.
pub(super) struct DevTools {
    webview: ICoreWebView2,
    capturing: Rc<Cell<bool>>,
    drag: Rc<RefCell<Drag>>,
}

impl DevTools {
    pub(super) fn install(
        webview: ICoreWebView2,
        events: WebviewEventSink,
    ) -> Result<Self, String> {
        let capturing = Rc::new(Cell::new(false));
        let active = capturing.clone();
        native_windows::on_event(
            &webview,
            "Page.javascriptDialogOpening",
            move |webview, event| {
                // Dialogs outside of automation are for the user.
                if !active.get() {
                    return;
                }
                let Some(dialog) = dialog(&event) else {
                    return;
                };
                let accept = dialog.action == BrowserDialogAction::Accepted;
                let _ = send(
                    webview,
                    "Page.handleJavaScriptDialog",
                    &json!({"accept": accept}),
                );
                events(WebviewEvent::Dialog(dialog));
            },
        )?;
        let drag = Rc::new(RefCell::new(Drag::default()));
        let state = drag.clone();
        native_windows::on_event(
            &webview,
            "Input.dragIntercepted",
            move |webview, mut event| {
                state.borrow_mut().content = Some(event["data"].take());
                drop_content(webview, &state);
            },
        )?;
        Ok(Self {
            webview,
            capturing,
            drag,
        })
    }

    /// Answers the dialogs of the page itself while active.
    pub(super) fn set_capture(&self, active: bool) -> Result<(), String> {
        self.capturing.set(active);
        if !active {
            intercept_drags(&self.webview, false)?;
        }
        // The events of a page come only while its domain is on.
        let method = if active {
            "Page.enable"
        } else {
            "Page.disable"
        };
        send(&self.webview, method, &json!({}))
    }

    pub(super) fn insert_text(&self, text: &str) -> Result<(), String> {
        send(&self.webview, "Input.insertText", &json!({"text": text}))
    }

    pub(super) fn send_input(&self, input: &[NativeInput]) -> Result<(), String> {
        // The caller retries the whole batch synthetically. Reject unsupported input before
        // sending even the first event.
        let calls = input
            .iter()
            .map(input_calls)
            .collect::<Result<Vec<_>, _>>()?
            .concat();
        let dragging = input.iter().any(|item| {
            matches!(
                item,
                NativeInput::MouseMove {
                    pressed: Some(_),
                    ..
                }
            )
        });
        if dragging {
            return self.drag(calls);
        }
        for (method, parameters) in calls {
            send(&self.webview, method, &parameters)?;
        }
        Ok(())
    }

    /// Moves with a button down.
    fn drag(&self, mut calls: Vec<(&'static str, Value)>) -> Result<(), String> {
        let Some((method, release)) = calls.pop() else {
            return Ok(());
        };
        self.drag.take();
        intercept_drags(&self.webview, true)?;
        let last = calls.pop();
        for (method, parameters) in calls {
            send(&self.webview, method, &parameters)?;
        }
        let webview = self.webview.clone();
        let drag = self.drag.clone();
        let finish = move |_| {
            drag.borrow_mut().release = Some(release.clone());
            if !drop_content(&webview, &drag) {
                // A page that is about to drag content ignores it.
                let _ = send(&webview, method, &release);
            }
        };
        match last {
            Some((method, parameters)) => {
                native_windows::call(&self.webview, method, &parameters, finish)
            }
            None => {
                finish(Ok(Value::Null));
                Ok(())
            }
        }
    }

    /// `density` is how many pixels the page draws for one of CSS.
    pub(super) fn take_screenshot(
        &self,
        target: ScreenshotTarget,
        density: f64,
        done: impl Fn(Result<ScreenshotImage, ScreenshotError>) + 'static,
    ) -> Result<(), String> {
        match target {
            ScreenshotTarget::Viewport => capture(&self.webview, json!({}), done, |png| {
                let (width, height) = png_size(&png).ok_or(ScreenshotError::NoFrame)?;
                Ok(ScreenshotImage { png, width, height })
            }),
            // Chromium would lay the page itself out anew to draw only a part of it.
            ScreenshotTarget::Element(area) => {
                capture(&self.webview, json!({}), done, move |png| {
                    crop(&png, area, density)
                })
            }
            ScreenshotTarget::FullDocument(FullDocumentSize { width, height }) => {
                let scale = full_scale(width.max(height).into(), density);
                let parameters = json!({
                    "clip": {"x": 0, "y": 0, "width": width, "height": height, "scale": scale},
                    "captureBeyondViewport": true,
                });
                capture(&self.webview, parameters, done, move |png| {
                    png_size(&png).ok_or(ScreenshotError::NoFrame)?;
                    Ok(ScreenshotImage { png, width, height })
                })
            }
        }
    }
}

/// Drops what the page drags, once both that and the place are known.
fn drop_content(webview: &ICoreWebView2, drag: &RefCell<Drag>) -> bool {
    let mut drag = drag.borrow_mut();
    if drag.content.is_none() || drag.release.is_none() {
        return false;
    }
    let Drag { content, release } = std::mem::take(&mut *drag);
    let release = release.unwrap_or_default();
    for kind in ["dragEnter", "dragOver", "drop"] {
        let _ = send(
            webview,
            "Input.dispatchDragEvent",
            &json!({"type": kind, "x": release["x"], "y": release["y"], "data": content,
                "modifiers": release["modifiers"]}),
        );
    }
    let _ = send(webview, "Input.dispatchMouseEvent", &release);
    true
}

fn intercept_drags(webview: &ICoreWebView2, enabled: bool) -> Result<(), String> {
    send(
        webview,
        "Input.setInterceptDrags",
        &json!({"enabled": enabled}),
    )
}

/// What a dialog of the page is answered with, as the macOS backend does.
fn dialog(event: &Value) -> Option<NativeDialog> {
    use BrowserDialogAction::{Accepted, Dismissed};
    let (kind, action) = match event["type"].as_str()? {
        "alert" => (BrowserDialogType::Alert, Accepted),
        "confirm" => (BrowserDialogType::Confirm, Dismissed),
        "prompt" => (BrowserDialogType::Prompt, Dismissed),
        "beforeunload" => (BrowserDialogType::BeforeUnload, Dismissed),
        _ => return None,
    };
    Some(NativeDialog {
        kind,
        message: event["message"].as_str().unwrap_or_default().to_owned(),
        default_value: (kind == BrowserDialogType::Prompt)
            .then(|| event["defaultPrompt"].as_str().map(str::to_owned))
            .flatten(),
        action,
        timestamp_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
    })
}

/// Shrinks what would not fit into one image.
fn full_scale(longest: f64, density: f64) -> f64 {
    (MAX_PIXELS / (longest * density)).min(1.)
}

/// Cuts `area` out of an image of the viewport.
fn crop(png: &[u8], area: ElementArea, density: f64) -> Result<ScreenshotImage, ScreenshotError> {
    let failed = |error: image::ImageError| ScreenshotError::Failed(error.to_string());
    let whole = image::load_from_memory_with_format(png, ImageFormat::Png).map_err(failed)?;
    let pixel = |at: f64, limit: u32| (at * density).round().clamp(0., limit.into()) as u32;
    let (x, y) = (f64::from(area.x), f64::from(area.y));
    let (left, top) = (pixel(x, whole.width()), pixel(y, whole.height()));
    let width = pixel(x + f64::from(area.width), whole.width()) - left;
    let height = pixel(y + f64::from(area.height), whole.height()) - top;
    if width == 0 || height == 0 {
        return Err(ScreenshotError::NoFrame);
    }
    let mut png = Cursor::new(Vec::new());
    whole
        .crop_imm(left, top, width, height)
        .write_to(&mut png, ImageFormat::Png)
        .map_err(failed)?;
    Ok(ScreenshotImage {
        png: png.into_inner(),
        width,
        height,
    })
}

fn capture(
    webview: &ICoreWebView2,
    mut parameters: Value,
    done: impl Fn(Result<ScreenshotImage, ScreenshotError>) + 'static,
    finish: impl FnOnce(Vec<u8>) -> Result<ScreenshotImage, ScreenshotError> + 'static,
) -> Result<(), String> {
    parameters["format"] = json!("png");
    native_windows::call(
        webview,
        "Page.captureScreenshot",
        &parameters,
        move |result| {
            let png = result.and_then(|result| {
                let data = result["data"].as_str().unwrap_or_default();
                STANDARD.decode(data).map_err(|e| e.to_string())
            });
            done(png.map_err(ScreenshotError::Failed).and_then(finish));
        },
    )
}

/// The size in the header, which a PNG starts with.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    let header = png.strip_prefix(b"\x89PNG\r\n\x1a\n")?.get(..16)?;
    let number = |at: usize| Some(u32::from_be_bytes(header.get(at..at + 4)?.try_into().ok()?));
    (header[4..8] == *b"IHDR")
        .then(|| Some((number(8)?, number(12)?)))
        .flatten()
        .filter(|(width, height)| *width > 0 && *height > 0)
}

fn modifier_bits(modifiers: InputModifiers) -> u32 {
    u32::from(modifiers.alt)
        | u32::from(modifiers.control) << 1
        | u32::from(modifiers.meta) << 2
        | u32::from(modifiers.shift) << 3
}

/// The name of a button, and its bit in the set of those held down.
fn button_name(button: MouseButton) -> (&'static str, u32) {
    match button {
        MouseButton::Left => ("left", 1),
        MouseButton::Right => ("right", 2),
        MouseButton::Middle => ("middle", 4),
    }
}

fn input_calls(input: &NativeInput) -> Result<Vec<(&'static str, Value)>, String> {
    let mouse = |kind: &str, x: f64, y: f64, button, held, count: u32, modifiers| {
        let (name, bit) = button;
        let parameters = json!({
            "type": kind, "x": x, "y": y, "button": name, "buttons": if held { bit } else { 0 },
            "clickCount": count, "modifiers": modifier_bits(modifiers), "pointerType": "mouse",
        });
        vec![("Input.dispatchMouseEvent", parameters)]
    };
    Ok(match *input {
        NativeInput::MouseMove {
            x,
            y,
            pressed,
            modifiers,
        } => {
            let button = pressed.map_or(("none", 0), button_name);
            mouse("mouseMoved", x, y, button, true, 0, modifiers)
        }
        NativeInput::MouseDown {
            x,
            y,
            button,
            click_count,
            modifiers,
        } => {
            let button = button_name(button);
            mouse("mousePressed", x, y, button, true, click_count, modifiers)
        }
        NativeInput::MouseUp {
            x,
            y,
            button,
            click_count,
            modifiers,
        } => {
            let button = button_name(button);
            mouse("mouseReleased", x, y, button, false, click_count, modifiers)
        }
        NativeInput::Key { ref key, modifiers } => {
            let (code, virtual_key, text) = key_mapping(key)?;
            let mut down = json!({
                "type": "keyDown", "key": if key == "Space" { " " } else { key.as_str() },
                "code": code, "windowsVirtualKeyCode": virtual_key,
                "modifiers": modifier_bits(modifiers),
            });
            let mut up = down.clone();
            up["type"] = json!("keyUp");
            // A shortcut types nothing.
            if let Some(text) = text
                && !(modifiers.alt || modifiers.control || modifiers.meta)
            {
                down["text"] = json!(text);
            }
            vec![
                ("Input.dispatchKeyEvent", down),
                ("Input.dispatchKeyEvent", up),
            ]
        }
    })
}

/// The physical key on a US keyboard, its Windows virtual key code and the text it types.
fn key_mapping(key: &str) -> Result<(String, u32, Option<String>), String> {
    let (code, virtual_key, text) = match key {
        "Enter" => ("Enter", 0x0D, Some("\r")),
        "Tab" => ("Tab", 0x09, None),
        " " | "Space" => ("Space", 0x20, Some(" ")),
        "Backspace" => ("Backspace", 0x08, None),
        "Delete" => ("Delete", 0x2E, None),
        "Escape" => ("Escape", 0x1B, None),
        "ArrowLeft" => ("ArrowLeft", 0x25, None),
        "ArrowUp" => ("ArrowUp", 0x26, None),
        "ArrowRight" => ("ArrowRight", 0x27, None),
        "ArrowDown" => ("ArrowDown", 0x28, None),
        "PageUp" => ("PageUp", 0x21, None),
        "PageDown" => ("PageDown", 0x22, None),
        "End" => ("End", 0x23, None),
        "Home" => ("Home", 0x24, None),
        _ => {
            return key
                .chars()
                .next()
                .filter(|ch| ch.len_utf8() == key.len())
                .and_then(printable_key)
                .map(|(code, virtual_key)| (code, virtual_key, Some(key.to_owned())))
                .ok_or_else(|| format!("unsupported key: {key}"));
        }
    };
    Ok((code.to_owned(), virtual_key, text.map(str::to_owned)))
}

/// Shifted characters share the physical key.
fn printable_key(ch: char) -> Option<(String, u32)> {
    if ch.is_ascii_alphabetic() {
        let upper = ch.to_ascii_uppercase();
        return Some((format!("Key{upper}"), upper.into()));
    }
    const DIGITS: &str = ")!@#$%^&*(";
    if let Some(digit) = ch
        .to_digit(10)
        .or_else(|| DIGITS.find(ch).map(|at| at as u32))
    {
        return Some((format!("Digit{digit}"), 0x30 + digit));
    }
    let (code, virtual_key) = match ch {
        ';' | ':' => ("Semicolon", 0xBA),
        '=' | '+' => ("Equal", 0xBB),
        ',' | '<' => ("Comma", 0xBC),
        '-' | '_' => ("Minus", 0xBD),
        '.' | '>' => ("Period", 0xBE),
        '/' | '?' => ("Slash", 0xBF),
        '`' | '~' => ("Backquote", 0xC0),
        '[' | '{' => ("BracketLeft", 0xDB),
        '\\' | '|' => ("Backslash", 0xDC),
        ']' | '}' => ("BracketRight", 0xDD),
        '\'' | '"' => ("Quote", 0xDE),
        _ => return None,
    };
    Some((code.to_owned(), virtual_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: InputModifiers = InputModifiers {
        alt: false,
        control: false,
        meta: false,
        shift: false,
    };

    fn key(key: &str, modifiers: InputModifiers) -> Result<Vec<Value>, String> {
        let input = NativeInput::Key {
            key: key.into(),
            modifiers,
        };
        Ok(input_calls(&input)?
            .into_iter()
            .map(|call| call.1)
            .collect())
    }

    #[test]
    fn keys_have_the_code_of_a_us_keyboard_and_type_their_text() {
        for (name, code, virtual_key, text) in [
            ("a", "KeyA", 0x41, json!("a")),
            ("A", "KeyA", 0x41, json!("A")),
            ("7", "Digit7", 0x37, json!("7")),
            ("&", "Digit7", 0x37, json!("&")),
            (")", "Digit0", 0x30, json!(")")),
            ("?", "Slash", 0xBF, json!("?")),
            ("Enter", "Enter", 0x0D, json!("\r")),
            ("ArrowUp", "ArrowUp", 0x26, Value::Null),
        ] {
            let calls = key(name, PLAIN).unwrap();
            assert_eq!(calls.len(), 2, "{name}");
            assert_eq!(calls[0]["type"], "keyDown", "{name}");
            assert_eq!(calls[0]["text"], text, "{name}");
            assert_eq!(calls[1]["type"], "keyUp", "{name}");
            assert_eq!(calls[1]["text"], Value::Null, "{name}");
            for call in calls {
                assert_eq!(call["key"], name);
                assert_eq!(call["code"], code, "{name}");
                assert_eq!(call["windowsVirtualKeyCode"], virtual_key, "{name}");
            }
        }
        assert_eq!(key("Space", PLAIN).unwrap()[0]["key"], " ");
        for name in ["", "F1", "abc", "字", "😀"] {
            assert_eq!(key(name, PLAIN), Err(format!("unsupported key: {name}")));
        }
    }

    #[test]
    fn shortcuts_type_nothing() {
        let control = InputModifiers {
            control: true,
            ..PLAIN
        };
        let down = &key("a", control).unwrap()[0];
        assert_eq!(
            (&down["text"], &down["modifiers"]),
            (&Value::Null, &json!(2))
        );
        let shift = InputModifiers {
            shift: true,
            ..PLAIN
        };
        let down = &key("A", shift).unwrap()[0];
        assert_eq!(
            (&down["text"], &down["modifiers"]),
            (&json!("A"), &json!(8))
        );
    }

    #[test]
    fn mouse_events_tell_which_buttons_are_down() {
        let (x, y, modifiers) = (3.5, 4., PLAIN);
        let button = MouseButton::Middle;
        for (input, kind, name, buttons) in [
            (
                NativeInput::MouseMove {
                    x,
                    y,
                    pressed: None,
                    modifiers,
                },
                "mouseMoved",
                "none",
                0,
            ),
            (
                NativeInput::MouseDown {
                    x,
                    y,
                    button,
                    click_count: 2,
                    modifiers,
                },
                "mousePressed",
                "middle",
                4,
            ),
            (
                NativeInput::MouseUp {
                    x,
                    y,
                    button,
                    click_count: 2,
                    modifiers,
                },
                "mouseReleased",
                "middle",
                0,
            ),
        ] {
            let (method, call) = input_calls(&input).unwrap().remove(0);
            assert_eq!(method, "Input.dispatchMouseEvent");
            assert_eq!((&call["x"], &call["y"]), (&json!(3.5), &json!(4.)));
            assert_eq!(call["type"], kind);
            assert_eq!(call["button"], name);
            assert_eq!(call["buttons"], buttons);
        }
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([x as u8, y as u8, 0, 255])
        });
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).unwrap();
        png.into_inner()
    }

    #[test]
    fn an_element_is_cut_out_of_the_viewport() {
        let viewport = png(120, 90);
        assert_eq!(png_size(&viewport), Some((120, 90)));
        assert_eq!(png_size(b"other"), None);
        let cut = |x, y, width, height| {
            let area = ElementArea {
                x,
                y,
                width,
                height,
            };
            let shot = crop(&viewport, area, 1.5)?;
            assert_eq!(png_size(&shot.png), Some((shot.width, shot.height)));
            let image = image::load_from_memory(&shot.png).unwrap().to_rgba8();
            let corner = image.get_pixel(0, 0).0;
            Ok(((corner[0], corner[1]), (shot.width, shot.height)))
        };
        assert_eq!(cut(20, 10, 40, 20), Ok(((30, 15), (60, 30))));
        assert_eq!(cut(-10, 50, 30, 100), Ok(((0, 75), (30, 15))));
        assert_eq!(cut(0, 60, 10, 10), Err(ScreenshotError::NoFrame));
    }

    #[test]
    fn a_long_page_is_shrunk_to_what_one_image_holds() {
        assert_eq!(full_scale(1000., 2.), 1.);
        assert_eq!(full_scale(16_384., 2.), 0.5);
    }

    #[test]
    fn dialogs_are_dismissed_except_for_alerts() {
        let answer = |event| dialog(&event).map(|d| (d.kind, d.action, d.default_value));
        assert_eq!(
            answer(json!({"type": "alert", "message": "a", "defaultPrompt": ""})),
            Some((
                BrowserDialogType::Alert,
                BrowserDialogAction::Accepted,
                None
            ))
        );
        assert_eq!(
            answer(json!({"type": "prompt", "message": "a", "defaultPrompt": "b"})),
            Some((
                BrowserDialogType::Prompt,
                BrowserDialogAction::Dismissed,
                Some("b".into())
            ))
        );
        assert_eq!(
            answer(json!({"type": "beforeunload", "message": ""})).map(|a| a.1),
            Some(BrowserDialogAction::Dismissed)
        );
        assert_eq!(answer(json!({"type": "other"})), None);
    }
}
