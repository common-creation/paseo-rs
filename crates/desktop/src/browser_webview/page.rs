//! What a browser tab asks of wry on every platform.

use super::{WebviewEvent, WebviewEventSink, WebviewSpec};
use wry::{
    NewWindowResponse, PageLoadEvent, Rect, WebViewBuilder,
    dpi::{LogicalPosition, LogicalSize},
};

pub(super) fn bounds([x, y, width, height]: [f32; 4]) -> Rect {
    Rect {
        position: LogicalPosition::new(x, y).into(),
        size: LogicalSize::new(width, height).into(),
    }
}

/// A hidden view of the tab's page, which reports to `events` and stays on the web.
pub(super) fn builder<'a>(
    builder: WebViewBuilder<'a>,
    spec: &WebviewSpec,
    init_script: String,
    events: &WebviewEventSink,
) -> WebViewBuilder<'a> {
    let ipc = events.clone();
    let page = events.clone();
    let title = events.clone();
    let new_window = events.clone();
    builder
        .with_url(spec.url.as_deref().unwrap_or("about:blank"))
        .with_bounds(bounds(spec.initial_bounds))
        .with_visible(false)
        .with_initialization_script(init_script)
        .with_ipc_handler(move |request| ipc(WebviewEvent::Ipc(request.into_body())))
        .with_on_page_load_handler(move |event, url| {
            page(match event {
                PageLoadEvent::Started => WebviewEvent::PageLoadStarted(url),
                PageLoadEvent::Finished => WebviewEvent::PageLoadFinished(url),
            })
        })
        .with_document_title_changed_handler(move |value| title(WebviewEvent::TitleChanged(value)))
        .with_new_window_req_handler(move |url, _| {
            new_window(WebviewEvent::NewWindowRequested(url));
            NewWindowResponse::Deny
        })
        .with_navigation_handler(|url| {
            url.split_once(':').is_some_and(|(scheme, _)| {
                ["http", "https", "about"]
                    .iter()
                    .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
            })
        })
        .with_devtools(cfg!(debug_assertions))
}
