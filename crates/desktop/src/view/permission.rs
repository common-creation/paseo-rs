use paseo_protocol::{
    AgentPermissionResponse as Response, PermissionActionBehavior as Behavior,
    PermissionActionVariant as Variant, PermissionRequestKind as Kind,
};
use rune::{Color, El, ScrollSpec, Tx, col, row, text};
use rune_kit::{Markdown, TextArea};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

use crate::i18n::{Lang, tr, trf};
use crate::state::{
    PendingPermission, PermissionDraft, PermissionTarget, QuestionAnswer, State, ToolKind,
};
use crate::theme::{self, Theme, type_scale};
use crate::view::{ScrollBarExt, action_button};

/// How tall the cards get, so that some of the conversation stays in view.
const MAX_HEIGHT: f32 = 420.;

/// The cards of `requests`, which links in them open from `cwd`. A question on its own scrolls
/// between its fixed header and buttons; otherwise the cards scroll together.
fn list<'a>(
    key: String,
    requests: &[&'a PendingPermission],
    t: &Theme,
    card: impl Fn(&'a PendingPermission) -> Card<'a>,
) -> El {
    let list = crate::view::content_width(col().key(key))
        .max_h(MAX_HEIGHT)
        .shrink()
        .gap(8.);
    if let [request] = requests
        && request.questions().is_some()
    {
        return list
            .min_h(0.)
            .child(card(request).render().shrink().min_h(0.));
    }
    list.scroll(ScrollSpec::default())
        .children(requests.iter().map(|request| card(request).render()))
        .with_scroll_bar(t)
}

fn directory(cwd: &str) -> Option<PathBuf> {
    (!cwd.trim().is_empty()).then(|| cwd.into())
}

pub(super) fn cards(state: &State, cwd: &str, t: &Theme) -> Option<El> {
    let requests: Vec<_> = state.selected_permissions().collect();
    let first = requests.first()?;
    let key = format!("permissions-{}", first.agent_id);
    let empty = PermissionDraft::default();
    Some(list(key, &requests, t, |request| {
        let target = PermissionTarget::Local((request.agent_id.clone(), request.id.clone()));
        Card {
            cwd: directory(cwd),
            lang: state.settings.lang(),
            draft: state.permission_draft(&target).unwrap_or(&empty),
            busy: state.permission_busy(&target),
            target,
            request,
            t,
        }
    }))
}

/// Permission cards for a displayed remote agent, kept apart from local cards' state and
/// widget keys by `server_id`.
pub(super) fn remote_cards(
    state: &State,
    server_id: &str,
    agent_id: &str,
    cwd: &str,
    t: &Theme,
) -> Option<El> {
    let view = state.remote_view(server_id, agent_id)?;
    let requests: Vec<_> = view.pending_permissions.iter().collect();
    requests.first()?;
    let key = format!(
        "remote-permissions-{}:{server_id}-{agent_id}",
        server_id.len()
    );
    let empty = PermissionDraft::default();
    Some(list(key, &requests, t, |request| {
        let target = PermissionTarget::Remote {
            server_id: server_id.to_owned(),
            agent_id: agent_id.to_owned(),
            permission_id: request.id.clone(),
        };
        Card {
            cwd: directory(cwd),
            lang: state.settings.lang(),
            draft: state.permission_draft(&target).unwrap_or(&empty),
            busy: state.permission_busy(&target),
            target,
            request,
            t,
        }
    }))
}

struct Card<'a> {
    lang: Lang,
    request: &'a PendingPermission,
    draft: &'a PermissionDraft,
    target: PermissionTarget,
    /// Where the agent works.
    cwd: Option<PathBuf>,
    busy: bool,
    t: &'a Theme,
}

fn deny(selected_action_id: Option<String>, message: &str) -> Response {
    Response::Deny {
        selected_action_id,
        message: Some(message.into()),
        interrupt: None,
    }
}

impl PendingPermission {
    fn questions(&self) -> Option<Vec<Question>> {
        if self.kind != Kind::Question && self.tool_name != "AskUserQuestion" {
            return None;
        }
        let questions = Vec::<Question>::deserialize(self.input.get("questions")?).ok()?;
        (!questions.is_empty()).then_some(questions)
    }
}

impl Card<'_> {
    /// Text people can select, whose links open as those of a reply do.
    fn markdown(&self, body: &str, link: Color) -> Markdown {
        // A plugin's chat may show an agent of another workspace.
        let (host, home) = match &self.target {
            PermissionTarget::Local(_) => (None, Some(self.request.workspace_id.clone())),
            PermissionTarget::Remote { server_id, .. } => (Some(server_id.clone()), None),
        };
        let (menu_host, menu_home, menu_cwd) = (host.clone(), home.clone(), self.cwd.clone());
        let cwd = self.cwd.clone();
        Markdown::new(body.to_owned())
            .hard_breaks(true)
            .selectable(true)
            .code_link(link, crate::file_links::inline_code_target)
            .on_link_tx(move |state: &mut State, url: &str, _: &mut Tx| {
                crate::sidebar_actions::enter_link_workspace(state, home.as_deref(), url);
                crate::sidebar_actions::open_timeline_link_at(
                    state,
                    host.as_deref(),
                    url,
                    cwd.as_deref(),
                );
            })
            .on_link_secondary(move |state: &mut State, url: &str, point, _: &mut Tx| {
                let (host, cwd) = (menu_host.clone(), menu_cwd.clone());
                crate::link_menu::open(state, host, url, cwd, menu_home.clone(), point);
            })
    }

    fn body(&self, body: &str) -> El {
        self.markdown(body, self.t.accent_bright)
            .render(&theme::markdown_style(self.t, &theme::kit(self.t.dark)))
    }

    /// An option's description, readable on the option's fill.
    fn description(&self, body: &str, selected: bool) -> El {
        let mut t = *self.t;
        if selected {
            t.foreground = t.accent_foreground;
            t.accent_bright = t.accent_foreground;
        }
        let mut style = theme::markdown_style(&t, &theme::kit(t.dark)).body_font(type_scale::BASE);
        if selected {
            style = style
                .link_underline(t.accent_foreground)
                .inline_code_bg(Color::TRANSPARENT);
        }
        self.markdown(body, t.accent_bright).render(&style)
    }

    fn id(&self, part: &str) -> String {
        match &self.target {
            PermissionTarget::Local((agent_id, permission_id)) => format!(
                "permission-{part}-{}:{agent_id}-{permission_id}",
                agent_id.len()
            ),
            PermissionTarget::Remote {
                server_id,
                agent_id,
                permission_id,
            } => format!(
                "remote-permission-{part}-{}:{}-{}:{agent_id}-{permission_id}",
                server_id.len(),
                server_id,
                agent_id.len()
            ),
        }
    }
    fn scroll(&self, part: &str) -> El {
        col()
            .key(self.id(part))
            .w_full()
            .max_h(200.)
            .scroll(ScrollSpec::default())
    }
    fn render(&self) -> El {
        let r = self.request;
        let t = self.t;
        let mut card = col()
            .key(self.id("card"))
            .role("group")
            .label(trf(
                self.lang,
                "{0} の許可リクエストが保留中です",
                &[&r.tool_name],
            ))
            .w_full()
            .padding(12.)
            .gap(10.)
            .radius(12.)
            .fill(t.status_warning_tint)
            .border(1., t.status_warning);
        let mut buttons = None;
        if let Some(qs) = r.questions() {
            let (body, nav) = self.questions(&qs);
            card = card.max_h(MAX_HEIGHT).child(body);
            buttons = Some(nav);
        } else {
            if r.kind == Kind::Plan {
                let target = self.target.clone();
                let arrow = if self.draft.collapsed { "▸" } else { "▾" };
                let title = format!("{arrow} {}", r.summary);
                card.push_child(action_button(
                    self.id("toggle"),
                    title,
                    &r.summary,
                    true,
                    t.surface2,
                    t.foreground,
                    move |s, _| {
                        let d = s.permission_draft_mut(&target);
                        d.collapsed = !d.collapsed;
                    },
                ));
                if !self.draft.collapsed {
                    card.push_child(
                        self.scroll("plan")
                            .child(self.body(r.plan.as_deref().unwrap_or(&r.detail)))
                            .with_scroll_bar(t),
                    );
                }
            } else {
                if r.tool_name != r.summary {
                    card.push_child(
                        text(r.tool_name.clone())
                            .font(type_scale::CODE)
                            .color(t.status_warning),
                    );
                }
                card.push_child(
                    text(r.summary.clone())
                        .font(type_scale::BASE_MEDIUM)
                        .color(t.foreground)
                        .w_full()
                        .wrap(),
                );
                if let Some(description) = &r.description {
                    card.push_child(
                        text(description.clone())
                            .key(self.id("description"))
                            .font(type_scale::BASE)
                            .color(t.foreground_muted)
                            .w_full()
                            .wrap()
                            .selectable(true),
                    );
                }
                let mono = |body: String, color| {
                    text(body)
                        .font(type_scale::CODE)
                        .color(color)
                        .w_full()
                        .wrap_anywhere()
                        .selectable(true)
                };
                let mut detail = self
                    .scroll("scroll")
                    .child(mono(r.detail.clone(), t.foreground_muted).key(self.id("detail")));
                if let Some(tool) = &r.preview
                    && let Some(body) = &tool.detail
                {
                    if tool.kind == ToolKind::Edit {
                        for line in body.lines() {
                            let ink = if line.starts_with('+') {
                                t.diff_addition
                            } else if line.starts_with('-') {
                                t.diff_deletion
                            } else {
                                t.foreground_muted
                            };
                            detail.push_child(mono(line.into(), ink));
                        }
                    } else {
                        detail.push_child(mono(body.clone(), t.foreground));
                    }
                }
                card.push_child(detail.with_scroll_bar(t));
            }
            card.push_child(
                text("How would you like to proceed?")
                    .font(type_scale::BASE)
                    .color(t.foreground),
            );
            if r.actions.is_empty() {
                let accept = if r.kind == Kind::Plan {
                    "Implement"
                } else {
                    "Accept"
                };
                card.push_child(
                    row()
                        .justify_end()
                        .w_full()
                        .gap(8.)
                        .child(self.button(
                            "deny",
                            "Deny",
                            Variant::Danger,
                            Some(deny(Some("reject".into()), "Denied by user")),
                        ))
                        .child(self.button(
                            "approve",
                            accept,
                            Variant::Primary,
                            Some(Response::Allow {
                                selected_action_id: Some("accept".into()),
                                updated_input: None,
                                updated_permissions: None,
                            }),
                        )),
                );
            } else {
                for (i, a) in r.actions.iter().enumerate() {
                    let id = Some(a.id.clone());
                    let response = match a.behavior {
                        Behavior::Allow => Response::Allow {
                            selected_action_id: id,
                            updated_input: None,
                            updated_permissions: None,
                        },
                        Behavior::Deny => deny(id, "Denied by user"),
                    };
                    card.push_child(
                        self.button(
                            &format!("action-{i}"),
                            &a.label,
                            a.variant.unwrap_or(Variant::Secondary),
                            Some(response),
                        )
                        .w_full(),
                    );
                }
            }
        }
        if !self.busy
            && let Some(error) = self.draft.error.as_deref().or_else(|| {
                self.draft.submitted.as_ref().map(|_| {
                    tr(
                        self.lang,
                        "許可リクエストへの応答を確認できませんでした。もう一度お試しください。",
                    )
                })
            })
        {
            card.push_child(
                text(error.to_owned())
                    .key(self.id("error"))
                    .color(t.destructive)
                    .w_full()
                    .wrap(),
            );
        }
        if let Some(buttons) = buttons {
            card.push_child(buttons);
        }
        card
    }

    fn button(&self, part: &str, label: &str, variant: Variant, response: Option<Response>) -> El {
        let target = self.target.clone();
        let id = self.id(part);
        let loading = self.busy && self.draft.submitted.as_ref() == Some(&id);
        let caption = if loading {
            format!("{label}…")
        } else {
            label.into()
        };
        let (fill, ink) = match variant {
            Variant::Primary => (self.t.accent, self.t.accent_foreground),
            Variant::Secondary => (self.t.surface2, self.t.foreground),
            Variant::Danger => (self.t.destructive, Color::WHITE),
        };
        action_button(
            id.clone(),
            caption,
            label,
            !self.busy && response.is_some(),
            fill,
            ink,
            move |s, _| {
                if let Some(response) = response.clone() {
                    s.respond_to_permission_target(&target, &id, response);
                }
            },
        )
    }

    /// The question being answered, and the buttons that stay below it.
    fn questions(&self, qs: &[Question]) -> (El, El) {
        let t = self.t;
        let page = self.draft.page.min(qs.len() - 1);
        let q = &qs[page];
        let empty = QuestionAnswer::default();
        let answer = self.draft.answers.get(&page).unwrap_or(&empty);
        let mut form = col()
            .key(self.id(&format!("question-{page}")))
            .w_full()
            .shrink()
            .min_h(0.)
            .scroll(ScrollSpec::default())
            .gap(8.)
            .child(
                text(format!("{}  {}/{}", q.header, page + 1, qs.len()))
                    .font(type_scale::BASE_MEDIUM)
                    .color(t.foreground),
            )
            .child(self.body(&q.question));
        for (i, option) in q.options.iter().enumerate() {
            let selected = answer.selected.contains(&i);
            let mut item = col()
                .key(self.id(&format!("option-{page}-{i}")))
                .w_full()
                .padding(8.)
                .radius(6.)
                .role("button")
                .label(option.label.clone())
                .focusable(!self.busy)
                .disabled(self.busy)
                .fill(if selected { t.accent } else { t.surface2 });
            let ink = if selected {
                t.accent_foreground
            } else {
                t.foreground
            };
            let mark = match (q.multi_select, selected) {
                (true, true) => "☑",
                (true, false) => "☐",
                (false, true) => "●",
                (false, false) => "○",
            };
            item.push_child(
                text(format!("{mark}  {}", option.label))
                    .font(type_scale::BASE_MEDIUM)
                    .color(ink)
                    .w_full()
                    .wrap(),
            );
            if let Some(description) = &option.description {
                item.push_child(
                    self.description(description, selected)
                        .key(self.id(&format!("option-description-{page}-{i}"))),
                );
            }
            if let Some(preview) = option.preview.as_ref().filter(|s| !s.is_empty()) {
                item.push_child(
                    self.scroll(&format!("option-preview-{page}-{i}"))
                        .child(
                            text(preview.clone())
                                .font(type_scale::CODE)
                                .color(ink)
                                .w_full()
                                .wrap_anywhere(),
                        )
                        .with_scroll_bar(self.t),
                );
            }
            let target = self.target.clone();
            let multi = q.multi_select;
            if !self.busy {
                item = item.on_press_tx(move |s: &mut State, _| {
                    let a = s
                        .permission_draft_mut(&target)
                        .answers
                        .entry(page)
                        .or_default();
                    if !multi {
                        a.selected.clear();
                        a.other = Default::default();
                    }
                    if a.selected.contains(&i) {
                        a.selected.retain(|v| *v != i);
                    } else {
                        a.selected.push(i);
                    }
                });
            }
            form.push_child(item);
        }
        if q.free_text() {
            let target = self.target.clone();
            let change = target.clone();
            let multi = q.multi_select;
            form.push_child(
                TextArea::new(&answer.other)
                    .width(None)
                    .auto_grow(1, 4)
                    .label("Answer")
                    .placeholder(if q.options.is_empty() {
                        "Your answer"
                    } else {
                        "Other"
                    })
                    .read_only(self.busy)
                    .on_edit(move |s: &mut State| {
                        &mut s
                            .permission_draft_mut(&target)
                            .answers
                            .entry(page)
                            .or_default()
                            .other
                    })
                    .on_change(move |s: &mut State, _| {
                        let a = s
                            .permission_draft_mut(&change)
                            .answers
                            .entry(page)
                            .or_default();
                        if !multi && !a.other.text.trim().is_empty() {
                            a.selected.clear();
                        }
                    })
                    .build(&theme::kit(t.dark))
                    .key(self.id(&format!("answer-{page}")))
                    .w_full(),
            );
        }
        let mut nav = row().w_full().gap(8.).child(self.button(
            "dismiss",
            "Dismiss",
            Variant::Secondary,
            Some(deny(None, "Dismissed by user")),
        ));
        if page > 0 {
            nav.push_child(self.navigate("Back", page - 1, true));
        }
        if page + 1 < qs.len() {
            nav.push_child(self.navigate("Next", page + 1, q.answer(answer).is_some()));
        } else {
            let response = self.submit(qs);
            nav.push_child(self.button("submit", "Submit", Variant::Primary, response));
        }
        (form.with_scroll_bar(t), nav)
    }

    fn navigate(&self, label: &str, page: usize, enabled: bool) -> El {
        let target = self.target.clone();
        action_button(
            self.id(label),
            label,
            label,
            enabled && !self.busy,
            self.t.surface2,
            self.t.foreground,
            move |s, _| s.permission_draft_mut(&target).page = page,
        )
    }

    fn submit(&self, qs: &[Question]) -> Option<Response> {
        let mut answers = serde_json::Map::new();
        let empty = QuestionAnswer::default();
        for (i, q) in qs.iter().enumerate() {
            let value = q.answer(self.draft.answers.get(&i).unwrap_or(&empty))?;
            if !q.options.is_empty() && value.is_empty() {
                continue;
            }
            answers.insert(q.header.clone(), json!(value));
            answers.insert(q.question.clone(), json!(value));
        }
        let mut input = self.request.input.clone();
        input.insert("answers".into(), answers.into());
        Some(Response::Allow {
            selected_action_id: None,
            updated_input: Some(input),
            updated_permissions: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Question {
    header: String,
    question: String,
    #[serde(default)]
    options: Vec<Choice>,
    #[serde(default)]
    multi_select: bool,
    #[serde(default)]
    allow_other: bool,
    #[serde(default)]
    allow_empty: bool,
    #[serde(default)]
    is_other: bool,
}
#[derive(Deserialize)]
struct Choice {
    label: String,
    description: Option<String>,
    preview: Option<String>,
}

impl Question {
    fn free_text(&self) -> bool {
        self.options.is_empty() || self.allow_other || self.is_other
    }
    fn answer(&self, a: &QuestionAnswer) -> Option<String> {
        let mut parts: Vec<_> = a
            .selected
            .iter()
            .filter_map(|i| self.options.get(*i))
            .map(|o| o.label.as_str())
            .collect();
        let custom = a.other.text.trim();
        if self.free_text() && !custom.is_empty() {
            if !self.multi_select {
                parts.clear();
            }
            parts.push(custom);
        }
        (!parts.is_empty() || (self.allow_empty && self.free_text())).then(|| parts.join(", "))
    }
}
