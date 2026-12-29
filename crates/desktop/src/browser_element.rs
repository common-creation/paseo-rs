//! Picking an element of a browser tab's page and attaching it, with a comment, to the next
//! message (upstream `desktop/browser/pane/element-selector.electron.ts`).
use std::sync::Arc;

use paseo_protocol::{AgentAttachment, OptionalNullable};
use rune::clipboard::ClipboardImage;
use rune::{ClipboardOffer, Key, KeyEvent, TextEdit, Tx};
use serde::Deserialize;

use crate::State;
use crate::browser_webview::{ElementArea, ScreenshotError, ScreenshotImage, ScreenshotTarget};
use crate::composer::{self, AttachmentKind, ComposerAttachment, ComposerImage, ImageSource};
use crate::i18n::tr;
use crate::state::{ActiveTab, ComposerDraftKey, Page, WorkspaceTab, WorkspaceTabSlot};

const SCRIPT: &str = include_str!("browser_element.js");
const CANCEL: &str = "window.__paseoSelector?.destroy();";
const MARKERS: &str = include_str!("browser_markers.js");
const CLEAR_MARKERS: &str = "window.__paseoAnnotationMarkers?.destroy();";
const SELECT_TIMEOUT_MS: u64 = 30_000;
/// A screenshot asked for here answers with an id that starts with this.
const CALL_PREFIX: &str = "browser-element:";

/// What a tab's page and its toolbar are doing about picking an element.
pub(crate) enum ElementPick {
    /// The page waits for a click.
    Selecting {
        token: String,
        until_ms: u64,
        purpose: Purpose,
    },
    Annotating(Box<Annotation>),
    /// A picture of the element is on its way to the clipboard.
    Copying {
        token: String,
        text: String,
    },
}

/// What the element is picked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    Annotate,
    Copy,
}

/// An element that is ready for the clipboard.
pub(crate) struct ElementCopy {
    text: String,
    image: Option<ClipboardImage>,
}

/// A picked element whose comment the user is writing.
pub(crate) struct Annotation {
    token: String,
    pub(crate) element: Element,
    screenshot: Option<Arc<[u8]>>,
    pub(crate) comment: TextEdit,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Element {
    pub(crate) tag: String,
    text: String,
    selector: String,
    url: String,
    #[serde(rename = "outerHTML")]
    outer_html: String,
    computed_styles: serde_json::Map<String, serde_json::Value>,
    bounding_rect: Rect,
    react_source: Option<ReactSource>,
    parent_chain: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct ReactSource {
    file_name: Option<String>,
    line_number: Option<u32>,
    column_number: Option<u32>,
    component_name: Option<String>,
}

#[derive(Deserialize)]
struct Report {
    token: String,
    #[serde(default)]
    cancelled: bool,
    failed: Option<String>,
    element: Option<Element>,
}

fn truncate(value: &str, max: usize) -> String {
    match value.char_indices().nth(max) {
        Some((end, _)) => format!("{}...", value[..end].trim()),
        None => value.to_owned(),
    }
}

impl Element {
    /// Upstream `elementLabel`: what the card calls the element.
    pub(crate) fn label(&self) -> String {
        let text = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            self.tag.clone()
        } else {
            format!("{} · {}", self.tag, truncate(&text, 60))
        }
    }

    /// Upstream `formatElementAttachment`: what the agent reads.
    fn formatted(&self, comment: &str) -> String {
        let mut parts = Vec::new();
        if let Some(source) = &self.react_source
            && let Some(file) = source.file_name.as_deref().filter(|name| !name.is_empty())
        {
            let component = source.component_name.as_deref().unwrap_or(&self.tag);
            let position: String = [source.line_number, source.column_number]
                .into_iter()
                .flatten()
                .map(|number| format!(":{number}"))
                .collect();
            parts.push(format!("source: {component} @ {file}{position}"));
        }
        parts.push(format!("selector: {}", self.selector));
        let text = truncate(self.text.trim(), 200);
        if !text.is_empty() {
            parts.push(format!("text: {}", serde_json::Value::from(text)));
        }
        let Rect { width, height, .. } = self.bounding_rect;
        parts.push(format!("size: {width}x{height}"));
        let styles: Vec<_> = [
            "display",
            "position",
            "color",
            "background-color",
            "font-size",
        ]
        .into_iter()
        .filter_map(|name| {
            let value = self.computed_styles.get(name)?.as_str()?;
            Some(format!("{name}: {value}"))
        })
        .collect();
        if !styles.is_empty() {
            parts.push(format!("styles: {}", styles.join("; ")));
        }
        if !self.parent_chain.is_empty() {
            let parents = &self.parent_chain[..self.parent_chain.len().min(3)];
            parts.push(format!("parents: {}", parents.join(" > ")));
        }
        let comment = comment.trim();
        if !comment.is_empty() {
            parts.push(format!("feedback: {comment}"));
        }
        parts.push(format!("html: {}", truncate(self.outer_html.trim(), 800)));
        format!(
            "<browser-element url=\"{}\">\n  {}\n</browser-element>",
            self.url,
            parts.join("\n  ")
        )
    }
}

fn new_token() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("{:016x}", RandomState::new().hash_one(()))
}

pub(crate) fn comment_key(browser_id: &str) -> String {
    format!("browser-annotation-comment-{browser_id}")
}

impl State {
    /// Starts picking an element in the tab's page, or stops it.
    pub(crate) fn toggle_browser_element_at(&mut self, id: &str, purpose: Purpose, now_ms: u64) {
        let Some(browser) = self.browsers.get_mut(id) else {
            return;
        };
        if let Some(ElementPick::Selecting { .. }) = browser.element {
            browser.element = None;
            let _ = self.browser_tabs.borrow().evaluate(id, CANCEL);
            return;
        }
        if browser.loading {
            self.browser_element_failed(true);
            return;
        }
        let token = new_token();
        let script = format!("{SCRIPT}({});", serde_json::Value::from(token.as_str()));
        let started = {
            let tabs = self.browser_tabs.borrow();
            // Escape is the page's to hear.
            tabs.evaluate(id, &script).and_then(|()| tabs.focus(id))
        };
        if started.is_err() || (purpose == Purpose::Annotate && !self.takes_browser_elements(id)) {
            let _ = self.browser_tabs.borrow().evaluate(id, CANCEL);
            self.browser_element_failed(false);
            return;
        }
        if let Some(browser) = self.browsers.get_mut(id) {
            browser.element = Some(ElementPick::Selecting {
                token,
                until_ms: now_ms.saturating_add(SELECT_TIMEOUT_MS),
                purpose,
            });
        }
    }

    fn browser_element_failed(&mut self, loading: bool) {
        let message = if loading {
            "ページの読み込みが完了するまでお待ちください"
        } else {
            "要素セレクターを開始できませんでした"
        };
        let message = tr(self.settings.lang(), message);
        crate::sidebar_archive::toast(self, message);
    }

    /// Gives up on pages that never answered. Returns the time to the next check.
    pub(crate) fn expire_browser_elements(&mut self, now_ms: u64) -> (bool, Option<u64>) {
        let mut expired = Vec::new();
        let mut next = None;
        for (id, browser) in &mut self.browsers {
            let Some(ElementPick::Selecting { until_ms, .. }) = browser.element else {
                continue;
            };
            if now_ms >= until_ms {
                browser.element = None;
                expired.push(id.clone());
            } else {
                let left = until_ms - now_ms;
                next = Some(next.map_or(left, |next: u64| next.min(left)));
            }
        }
        for id in &expired {
            let _ = self.browser_tabs.borrow().evaluate(id, CANCEL);
            self.browser_element_failed(false);
        }
        (!expired.is_empty(), next)
    }

    /// What the page reported. Only the pick it was asked for counts.
    pub(crate) fn browser_element_reported(&mut self, id: &str, value: serde_json::Value) {
        let Ok(report) = serde_json::from_value::<Report>(value) else {
            return;
        };
        let Some(browser) = self.browsers.get_mut(id) else {
            return;
        };
        let purpose = match &browser.element {
            Some(ElementPick::Selecting { token, purpose, .. }) if *token == report.token => {
                *purpose
            }
            _ => return,
        };
        if report.cancelled || report.failed.is_some() {
            browser.element = None;
            if let Some(reason) = report.failed {
                self.browser_element_failed(reason == "loading");
            }
            return;
        }
        let Some(element) = report.element else {
            return;
        };
        let rect = element.bounding_rect;
        let call_id = format!("{CALL_PREFIX}{}", report.token);
        browser.element = Some(match purpose {
            Purpose::Annotate => ElementPick::Annotating(Box::new(Annotation {
                token: report.token,
                element,
                screenshot: None,
                comment: TextEdit::default(),
            })),
            Purpose::Copy => ElementPick::Copying {
                token: report.token,
                text: element.formatted(""),
            },
        });
        let tabs = self.browser_tabs.borrow();
        let capturing = rect.width > 0
            && rect.height > 0
            && tabs
                .take_screenshot(
                    id,
                    &call_id,
                    ScreenshotTarget::Element(ElementArea {
                        x: rect.x,
                        y: rect.y,
                        width: rect.width,
                        height: rect.height,
                    }),
                )
                .is_ok();
        if purpose == Purpose::Annotate {
            // The comment is written outside the page, which has the keyboard.
            let _ = tabs.focus_app(id);
        }
        drop(tabs);
        // Without a picture the element is still worth having.
        if !capturing {
            self.copy_browser_element(id, None);
        }
    }

    /// Hands the element waiting for its picture to the clipboard.
    fn copy_browser_element(&mut self, id: &str, image: Option<ClipboardImage>) {
        if let Some(browser) = self.browsers.get_mut(id)
            && let Some(ElementPick::Copying { text, .. }) = browser
                .element
                .take_if(|pick| matches!(pick, ElementPick::Copying { .. }))
        {
            self.element_copy = Some(ElementCopy { text, image });
        }
    }

    pub(crate) fn drain_element_copy(&mut self, tx: &mut Tx) {
        let Some(ElementCopy { text, image }) = self.element_copy.take() else {
            return;
        };
        let mut offer = ClipboardOffer::new().text(text);
        let mut copied = "要素をクリップボードにコピーしました";
        if let Some(image) = image {
            offer = offer.image(&image);
            copied = "スクリーンショットをクリップボードにコピーしました";
        }
        tx.copy_formats_then(offer, move |state: &mut State, result, _| {
            let message = match result {
                Ok(()) => copied,
                Err(_) => "スクリーンショットをコピーできませんでした",
            };
            let message = tr(state.settings.lang(), message);
            crate::sidebar_archive::toast(state, message);
        });
    }

    /// Whether `call_id` was the picture of an element.
    pub(crate) fn browser_element_captured(
        &mut self,
        id: &str,
        call_id: &str,
        result: &Result<ScreenshotImage, ScreenshotError>,
    ) -> bool {
        let Some(token) = call_id.strip_prefix(CALL_PREFIX) else {
            return false;
        };
        let png = result.as_ref().ok().map(|image| image.png.as_slice());
        match self
            .browsers
            .get_mut(id)
            .and_then(|browser| browser.element.as_mut())
        {
            Some(ElementPick::Annotating(annotation)) if annotation.token == token => {
                annotation.screenshot = png.map(Into::into);
            }
            Some(ElementPick::Copying { token: own, .. }) if own == token => {
                self.copy_browser_element(id, png.and_then(ClipboardImage::from_png));
            }
            _ => {}
        }
        true
    }

    /// The comment field to focus once it is shown.
    pub(crate) fn browser_annotation_key(&self, id: &str) -> Option<String> {
        matches!(
            self.browsers.get(id)?.element,
            Some(ElementPick::Annotating(_))
        )
        .then(|| comment_key(id))
    }

    /// The comment being written. Without one, edits go nowhere.
    pub(crate) fn browser_annotation_comment(&mut self, id: &str) -> &mut TextEdit {
        match self
            .browsers
            .get_mut(id)
            .map(|browser| &mut browser.element)
        {
            Some(Some(ElementPick::Annotating(annotation))) => &mut annotation.comment,
            _ => &mut self.idle_annotation,
        }
    }

    pub(crate) fn cancel_browser_annotation(&mut self, id: &str) {
        if let Some(browser) = self.browsers.get_mut(id) {
            browser.element = None;
        }
    }

    /// Whether an element of the tab's page has a message to join.
    fn takes_browser_elements(&self, id: &str) -> bool {
        self.browsers
            .get(id)
            .is_some_and(|browser| !browser.workspace_id.is_empty())
            || self.pull_request_chat().is_some()
    }

    /// Cancels or attaches on Escape and ⌘/Ctrl+Enter while a card is on screen, whatever has
    /// the keyboard (upstream listens on the window).
    pub(crate) fn browser_annotation_key_pressed(&mut self, event: &KeyEvent) -> bool {
        let attach = event.key == Key::Enter && (event.mods.cmd || event.mods.ctrl);
        if !(attach || event.key == Key::Escape) || self.page != Page::Workspace {
            return false;
        }
        let shown: Vec<_> = self
            .visible_panes()
            .filter_map(|pane| match &pane.selected {
                Some(WorkspaceTabSlot::Other(WorkspaceTab::Browser { browser_id })) => {
                    Some(browser_id.clone())
                }
                _ => None,
            })
            .filter(|id| self.browser_annotation_key(id).is_some())
            .collect();
        for id in &shown {
            if attach {
                self.attach_browser_element(id);
            } else {
                self.cancel_browser_annotation(id);
            }
        }
        !shown.is_empty()
    }

    /// Attaches the picked element, its picture and the comment to the workspace's next message.
    pub(crate) fn attach_browser_element(&mut self, id: &str) {
        if !self.takes_browser_elements(id) {
            self.browser_element_failed(false);
            return;
        }
        let remote = self.pull_request_chat().filter(|key| key.is_remote());
        let Some(browser) = self.browsers.get_mut(id) else {
            return;
        };
        let Some(ElementPick::Annotating(annotation)) = browser
            .element
            .take_if(|pick| matches!(pick, ElementPick::Annotating(_)))
        else {
            return;
        };
        let workspace_id = browser.workspace_id.clone();
        let Annotation {
            element,
            screenshot,
            comment,
            ..
        } = *annotation;
        let text = element.formatted(&comment.text);
        let identity = serde_json::json!([
            element.url,
            element.selector,
            element.tag,
            element.text,
            element.outer_html,
            comment.text.trim(),
        ]);
        let attachment = ComposerAttachment {
            id: self.compose.next_attachment_id(),
            size: text.len() as u64,
            mime_type: "text/plain".into(),
            kind: AttachmentKind::BrowserElement {
                value: Box::new(AgentAttachment::Text {
                    mime_type: paseo_protocol::TextMime,
                    context_kind: None,
                    title: OptionalNullable::Value(format!("Browser element · {}", element.tag)),
                    text,
                    external_resource: None,
                }),
                screenshot: screenshot.map(|bytes| ComposerImage {
                    mime_type: "image/png".into(),
                    source: ImageSource::File {
                        name: format!("element-{}.png", element.tag),
                        bytes,
                    },
                }),
                url: element.url,
                selector: element.selector,
                identity: identity.to_string(),
            },
            name: element.tag,
        };
        if let Some(key) = remote {
            composer::push_attachment(self, &key, attachment);
            return;
        }
        self.compose
            .browser_elements
            .push((workspace_id, attachment));
        self.carry_browser_elements();
    }

    /// Picked elements belong to the workspace: every chat of it on screen shows them, until one
    /// of the chats sends or drops them.
    pub(crate) fn carry_browser_elements(&mut self) {
        let workspace = &self.selected_workspace;
        let mut chats: Vec<_> = self
            .visible_panes()
            .filter_map(|pane| match &pane.selected {
                Some(WorkspaceTabSlot::Agent(id)) => Some(ComposerDraftKey::new(workspace, id)),
                Some(WorkspaceTabSlot::Other(WorkspaceTab::NewAgent { id })) => {
                    Some(ComposerDraftKey::draft_tab(workspace, *id))
                }
                None if pane.slots.is_empty() => Some(ComposerDraftKey::empty_workspace(workspace)),
                _ => None,
            })
            .collect();
        // The new-workspace form's agent works elsewhere.
        let elsewhere = matches!(
            self.active_tab,
            ActiveTab::Other(WorkspaceTab::NewWorkspace { .. })
        );
        chats.extend(self.pull_request_chat().filter(|_| !elsewhere));
        let compose = &mut self.compose;
        // A failed send put these back.
        for (owner, attachments) in &compose.attachments {
            if owner.is_remote() || owner.chat.is_some() {
                continue;
            }
            for attachment in attachments {
                if matches!(attachment.kind, AttachmentKind::BrowserElement { .. })
                    && !compose
                        .browser_elements
                        .iter()
                        .any(|(_, element)| element.id == attachment.id)
                {
                    compose
                        .browser_elements
                        .push((owner.workspace_id.clone(), attachment.clone()));
                }
            }
        }
        for chat in chats {
            if chat.is_remote() || chat.chat.is_some() || compose.creating.contains_key(&chat) {
                continue;
            }
            for (workspace_id, element) in &compose.browser_elements {
                if *workspace_id != chat.workspace_id {
                    continue;
                }
                let attachments = compose.attachments.entry(chat.clone()).or_default();
                if attachments.iter().all(|shown| shown.id != element.id) {
                    attachments.push(element.clone());
                }
            }
        }
    }

    /// Numbers the attached elements on the pages they came from.
    pub(crate) fn sync_browser_markers(&mut self) {
        for (id, browser) in &mut self.browsers {
            let markers: Vec<_> = self
                .compose
                .browser_elements
                .iter()
                .filter(|(workspace_id, _)| *workspace_id == browser.workspace_id)
                .enumerate()
                .filter_map(|(index, (_, element))| match &element.kind {
                    AttachmentKind::BrowserElement { url, selector, .. } if *url == browser.url => {
                        Some((index + 1, selector.clone()))
                    }
                    _ => None,
                })
                .collect();
            if markers == browser.markers {
                continue;
            }
            let script = if markers.is_empty() {
                CLEAR_MARKERS.to_owned()
            } else {
                format!("{MARKERS}({});", serde_json::json!(markers))
            };
            if self.browser_tabs.borrow().evaluate(id, &script).is_ok() {
                browser.markers = markers;
            }
        }
    }
}

#[cfg(test)]
#[path = "browser_element_tests.rs"]
mod tests;
