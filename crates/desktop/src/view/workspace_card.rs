//! The card beside a sidebar workspace row under the pointer (upstream
//! `workspace-hover-card.tsx`): what the row itself may be set to leave out.

use rune::{Color, El, Icon, Tx, col, el, icon, row, text};
use rune_kit::{HoverCard, Kit, Placement};

use super::pull_request::{check_look, glyph};
use super::session::{body_digest, copy_with_feedback};
use crate::State;
use crate::i18n::{Lang, tr, trf};
use crate::icons;
use crate::sidebar_actions;
use crate::sidebar_model::{CheckKind, PullRequestHint, compact_count};
use crate::state::Workspace;
use crate::state::turn_overlay::StatsSource;
use crate::theme::{Theme, metrics, type_scale};

const WIDTH: f32 = 260.0;
/// `HoverCard` supplies 4 of upstream's 12 pt inset.
const INSET: f32 = 8.0;

/// The kinds upstream counts (`COUNTED_CHECK_PRESENTATIONS`), in its order.
const COUNTED: [CheckKind; 6] = [
    CheckKind::Success,
    CheckKind::Failure,
    CheckKind::Warning,
    CheckKind::ActionRequired,
    CheckKind::Manual,
    CheckKind::Pending,
];

fn card_key(row_key: &str) -> String {
    format!("{row_key}-card")
}

/// Wraps a workspace row in the trigger of its card. `disabled` keeps the card closed, e.g. while
/// the row's menu is open.
#[expect(clippy::too_many_arguments)]
pub(super) fn with_card(
    state: &State,
    workspace: &Workspace,
    host: &str,
    row_key: &str,
    entry: El,
    disabled: bool,
    t: &Theme,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let key = card_key(row_key);
    let open = !disabled && state.turn_overlay.shows_stats(&key);
    let changed = |source: StatsSource| {
        let key = key.clone();
        move |state: &mut State, active: bool, tx: &mut Tx| {
            // A row dragged over others opens none of their cards.
            let active = active && !disabled && !tx.is_app_dragging();
            state.turn_overlay.stats_changed(&key, source, active, tx);
        }
    };
    let trigger = entry
        .on_hover_change(changed(StatsSource::Trigger))
        .on_focus_change(changed(StatsSource::Focus));
    let mut card = HoverCard::new(key.clone())
        .trigger(trigger)
        .open(open)
        .placement(Placement::Right)
        .surface_fill(kit.c.layer_01)
        .role("menu")
        .label(tr(state.settings.lang(), "ワークスペースの詳細"));
    if open {
        card = card
            .width(WIDTH)
            .on_hover_tx(changed(StatsSource::Surface))
            .child(
                content(state, workspace, host, &key, t)
                    .on_focus_within_change(changed(StatsSource::Inside)),
            );
    }
    card.build(kit, layer)
}

fn content(state: &State, workspace: &Workspace, host: &str, key: &str, t: &Theme) -> El {
    let lang = state.settings.lang();
    let line = |name: &str| {
        row()
            .key(format!("{key}-{name}"))
            .w_full()
            .px(INSET)
            .pb(8.0)
            .gap(6.0)
            .center_y()
    };
    let muted = |glyph: &'static Icon| icon(glyph, metrics::ICON_XS).color(t.foreground_muted);
    let mut body = col().key(format!("{key}-body")).w_full().pt(4.0).child(
        text(workspace.name.clone())
            .key(format!("{key}-name"))
            .font(type_scale::base())
            .color(t.foreground)
            .w_full()
            .px(INSET)
            .pb(8.0)
            .wrap(),
    );
    if let Some(pull_request) = &workspace.pull_request {
        body.push_child(pull_request_line(lang, line("pr"), pull_request, t));
    }
    if let Some(diff) = workspace.diff_stat {
        let counts = [
            ('+', diff.additions, t.status_success),
            ('-', diff.deletions, t.status_danger),
        ];
        body.push_child(
            line("diff")
                .child(muted(icons::named("file-diff")))
                .children(counts.map(|(sign, count, color)| {
                    small(format!("{sign}{}", compact_count(count)), color)
                })),
        );
    }
    body.push_child(
        line("host").child(muted(&icons::SERVER)).child(
            small(
                crate::state::host_label_for(state, host),
                t.foreground_muted,
            )
            .shrink()
            .truncate(),
        ),
    );
    if let Some(branch) = &workspace.branch {
        let label = tr(lang, "ブランチ名をコピー");
        let value = branch.clone();
        body.push_child(copy_line(
            state,
            line("branch"),
            &format!("{key}-branch"),
            &icons::GIT_BRANCH,
            (label, branch.clone(), value),
            t,
        ));
    }
    let directory = workspace
        .worktree_slug
        .clone()
        .unwrap_or_else(|| shorten_path(&workspace.path));
    if !directory.is_empty() {
        let label = tr(lang, "パスをコピー");
        let value = workspace.path.clone();
        body.push_child(copy_line(
            state,
            line("directory"),
            &format!("{key}-directory"),
            &icons::FOLDER,
            (label, directory, value),
            t,
        ));
    }
    if let Some(pull_request) = &workspace.pull_request
        && !pull_request.details.checks.is_empty()
    {
        body.push_child(el().h(1.0).mx(-4.0).fill(t.border));
        let forge = workspace.forge.as_deref();
        body.push_child(checks_line(lang, key, forge, pull_request, t));
    }
    body
}

fn small(value: String, color: Color) -> El {
    text(value).font(type_scale::sm()).color(color)
}

/// `rest`, or while the line is hovered `hovered`.
fn swapping_icon(rest: El, hovered: &'static Icon, t: &Theme) -> El {
    el().size(metrics::ICON_XS, metrics::ICON_XS)
        .child(rest.group_opacity(1.0, 0.0))
        .child(
            icon(hovered, metrics::ICON_XS)
                .color(t.foreground)
                .group_opacity(0.0, 1.0)
                .pin(Some(0.0), Some(0.0), None, None),
        )
}

fn pull_request_line(lang: Lang, line: El, pull_request: &PullRequestHint, t: &Theme) -> El {
    let (state_icon, color) = glyph(pull_request, t);
    let number = pull_request
        .number
        .map(|number| number.to_string())
        .unwrap_or_default();
    let url = pull_request.url.clone();
    line.role("link")
        .label(trf(
            lang,
            "プルリクエスト {0} {1}",
            &[&number, pull_request.state.label(pull_request.draft, lang)],
        ))
        .focusable(true)
        .cursor(rune::Cursor::Pointer)
        .hover_group()
        .on_press(move |state: &mut State| sidebar_actions::open_pr_link(state, &url))
        .child(swapping_icon(
            icon(state_icon, metrics::ICON_XS).color(color),
            &icons::EXTERNAL_LINK,
            t,
        ))
        .child(small(number, t.foreground_muted).group_color(t.foreground))
}

/// A line whose press copies `value`: `(label, shown, value)`.
fn copy_line(
    state: &State,
    line: El,
    key: &str,
    glyph: &'static Icon,
    (label, shown, value): (&'static str, String, String),
    t: &Theme,
) -> El {
    let slot = body_digest(key);
    let copied = state.timeline_copy.copied(slot).is_some();
    let ink = if copied {
        t.foreground
    } else {
        t.foreground_muted
    };
    let mark = if copied {
        icon(&icons::CHECK, metrics::ICON_XS).color(ink)
    } else {
        let rest = icon(glyph, metrics::ICON_XS).color(ink);
        swapping_icon(rest, &icons::COPY, t)
    };
    line.role("button")
        .label(label)
        .focusable(true)
        .cursor(rune::Cursor::Pointer)
        .hover_group()
        .on_press_tx(move |_: &mut State, tx: &mut Tx| {
            copy_with_feedback(tx, slot, slot, value.clone());
        })
        .child(mark)
        .child(
            small(shown, ink)
                .group_color(t.foreground)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
}

/// How the checks went, and the way to all of them on the forge.
fn checks_line(
    lang: Lang,
    key: &str,
    forge: Option<&str>,
    pull_request: &PullRequestHint,
    t: &Theme,
) -> El {
    let title = tr(lang, "チェック");
    let mut label = title.to_owned();
    let mut counts = row().gap(8.0).center_y();
    for kind in COUNTED {
        let checks = &pull_request.details.checks;
        let count = checks.iter().filter(|check| check.kind == kind).count();
        if count == 0 {
            continue;
        }
        let (glyph, color, name) = check_look(kind, t);
        let count = count.to_string();
        label = format!("{label}, {}", trf(lang, name, &[&count]));
        counts.push_child(
            row()
                .key(format!("{key}-checks-{kind:?}"))
                .gap(3.0)
                .center_y()
                .child(icon(glyph, metrics::ICON_XS).color(color))
                .child(small(count, color)),
        );
    }
    let url = crate::forge_url::checks(forge, &pull_request.url)
        .unwrap_or_else(|| pull_request.url.clone());
    let brand = match crate::pull_request::forge_words(&pull_request.url).0 {
        "GitHub" => &icons::GITHUB,
        _ => &icons::GIT_BRANCH,
    };
    row()
        .key(format!("{key}-checks"))
        .role("link")
        .label(label)
        .focusable(true)
        .cursor(rune::Cursor::Pointer)
        .hover_group()
        .hover_fill(t.surface2)
        .radius(6.0)
        .w_full()
        .min_h(28.0)
        .px(INSET)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .on_press(move |state: &mut State| sidebar_actions::open_pr_link(state, &url))
        .child(swapping_icon(
            icon(brand, metrics::ICON_XS).color(t.foreground_muted),
            &icons::EXTERNAL_LINK,
            t,
        ))
        .child(small(title.to_owned(), t.foreground_muted).group_color(t.foreground))
        .child(rune::spacer())
        .child(counts)
}

/// Upstream `shortenPath`: `~` for the home directory of whoever runs the host.
pub(super) fn shorten_path(path: &str) -> String {
    let rest = ["/Users/", "/home/"]
        .into_iter()
        .find_map(|homes| path.strip_prefix(homes))
        .filter(|rest| !rest.is_empty() && !rest.starts_with('/'));
    match rest {
        Some(rest) => format!("~{}", rest.find('/').map_or("", |at| &rest[at..])),
        None => path.to_owned(),
    }
}

#[cfg(test)]
#[path = "workspace_card_tests.rs"]
mod tests;
