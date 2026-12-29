//! The What's new dialog (upstream `changelog/internal/changelog-sheet.tsx`).

use rune::{El, ScrollSpec, col, el, icon, row, spacer, text};
use rune_kit::{Dialog, Kit, Markdown};

use super::{ScrollBarExt, action_button, icon_button};
use crate::changelog::{self, Release};
use crate::diagnostics::{self, Dialog as Kind};
use crate::i18n::{Lang, tr};
use crate::icons;
use crate::sidebar_actions::{CHANGELOG_URL, open_help_link};
use crate::state::State;
use crate::theme::{Theme, metrics, type_scale};

pub(super) fn overlay(
    state: &State,
    window_height: f32,
    t: &Theme,
    kit: &Kit,
    layer: &mut Vec<El>,
) {
    if state.support.dialog != Some(Kind::Changelog) {
        return;
    }
    let lang = state.settings.lang();
    let title = tr(lang, "新着情報");
    let button = |key: &str, glyph, label: &'static str| {
        icon_button(
            key,
            glyph,
            tr(lang, label),
            28.0,
            metrics::ICON_MD,
            t.foreground_muted,
            t,
        )
    };
    let header = row()
        .w_full()
        .px(24.0)
        .py(16.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(icon(&icons::GIFT, metrics::ICON_MD).color(t.foreground_muted))
        .child(
            text(title)
                .font(type_scale::base_medium())
                .color(t.foreground),
        )
        .child(spacer())
        .child(
            button(
                "changelog-open-website",
                &icons::EXTERNAL_LINK,
                "変更履歴をすべて表示",
            )
            .on_press(|state: &mut State| open_help_link(state, CHANGELOG_URL)),
        )
        .child(button("changelog-close", &icons::X, "閉じる").on_press(diagnostics::close));
    let content = col()
        .key("changelog-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(body(state, t).w_full().padding(24.0))
        .with_scroll_bar(t);
    Dialog::new("changelog-dialog", title)
        .open(true)
        .header(false)
        .width(620.0)
        .height(window_height * 0.85)
        .child(col().w_full().h_full().child(header).child(content))
        .on_close(diagnostics::close)
        .build(kit, layer);
}

fn body(state: &State, t: &Theme) -> El {
    let lang = state.settings.lang();
    let changelog = &state.support.changelog;
    let centered = || col().min_h(160.0).center().gap(12.0);
    if changelog.failed {
        let title = tr(lang, "変更履歴を読み込めません");
        let retry = tr(lang, "再試行");
        return centered()
            .key("changelog-error")
            .role("alert")
            .label(title)
            .child(
                text(title)
                    .font(type_scale::base_medium())
                    .color(t.status_danger),
            )
            .child(
                text(tr(lang, "接続を確認してもう一度お試しください。"))
                    .font(type_scale::sm())
                    .color(t.foreground_muted),
            )
            .child(action_button(
                "changelog-retry",
                retry,
                retry,
                true,
                t.surface3,
                t.foreground,
                |state, _| changelog::retry(state),
            ));
    }
    let Some((releases, more)) = changelog.page() else {
        let label = tr(lang, "読み込み中...");
        return centered().child(super::session::spinner(
            "changelog-loading".into(),
            label,
            24.0,
            t,
        ));
    };
    let releases = releases.iter().enumerate();
    col()
        .gap(32.0)
        .children(releases.map(|(index, release)| release_view(state, index, release, t)))
        .children(more.then(|| {
            row().w_full().justify_center().child(
                ghost_button("changelog-show-more".into(), tr(lang, "もっと見る"), t)
                    .on_press(changelog::show_more),
            )
        }))
}

fn ghost_button(key: String, label: &'static str, t: &Theme) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .py(6.0)
        .hover_group()
        .child(
            text(label)
                .font(type_scale::base_medium())
                .color(t.foreground_muted)
                .group_color(t.foreground),
        )
}

/// A release with highlights shows only those until the user asks for its sections.
/// Upstream marks the installed one, but these versions are not the ones of this app.
fn release_view(state: &State, index: usize, release: &Release, t: &Theme) -> El {
    let lang = state.settings.lang();
    let heading = row()
        .w_full()
        .gap(8.0)
        .pb(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(
            text(release.version.clone())
                .font(type_scale::lg())
                .color(t.foreground),
        )
        .child(spacer())
        .child(
            text(changelog::format_date(&release.date, lang))
                .font(type_scale::sm())
                .color(t.foreground_muted),
        );
    let mut view = col()
        .key(format!("changelog-release-{index}"))
        .w_full()
        .gap(16.0)
        .child(heading);
    let highlighted = !release.highlights.is_empty();
    let expanded = state.support.changelog.shows_all_changes(release);
    if highlighted {
        view.push_child(markdown(state, &release.highlights, t));
        if !release.sections.is_empty() {
            let id = release.id();
            view.push_child(
                row().w_full().child(
                    all_changes(index, expanded, lang, t).on_press(move |state: &mut State| {
                        changelog::toggle_all_changes(state, &id)
                    }),
                ),
            );
        }
    }
    if highlighted && !expanded {
        return view;
    }
    view.children(release.sections.iter().map(|section| {
        let titled = !section.title.is_empty();
        let written = !section.body.is_empty();
        col()
            .w_full()
            .gap(8.0)
            .children(titled.then(|| {
                text(section.title.to_uppercase())
                    .font(type_scale::sm_medium())
                    .color(t.foreground_muted)
            }))
            .children(written.then(|| markdown(state, &section.body, t)))
    }))
}

fn all_changes(index: usize, expanded: bool, lang: Lang, t: &Theme) -> El {
    let label = if expanded {
        "すべての変更を非表示"
    } else {
        "すべての変更を表示"
    };
    ghost_button(format!("changelog-all-changes-{index}"), tr(lang, label), t).expanded(expanded)
}

/// The changelog comes from the network, so only HTTPS links and images are followed.
fn markdown(state: &State, source: &str, t: &Theme) -> El {
    let images = state.compose.frame_images.resolver(0, None, "", state);
    let https = |url: &str| url.trim().starts_with("https://");
    let markdown = Markdown::new(crate::markdown_html::to_markdown(source).into_owned())
        .images(move |source| https(source).then(|| images(source)).flatten())
        .selectable(true)
        .on_link_tx(move |state: &mut State, url: &str, _: &mut rune::Tx| {
            if https(url) {
                open_help_link(state, url.trim());
            }
        })
        .render(&crate::theme::markdown_style(t, &crate::theme::kit(t.dark)));
    col().w_full().child(markdown)
}

/// Fades the dialogs of `layer` in and out (upstream `components/ui/dialog-fade`).
pub(super) fn fade_dialogs(layer: Vec<El>) -> Vec<El> {
    use rune::{Curve, Easing, Transition};
    const SECONDS: f32 = 0.16;
    let mut dialog = None;
    let fade = |element: El| {
        let key = element.key_ref().unwrap_or_default();
        // A dialog is its scrim and then the layer that holds its panel.
        let scrim = key.strip_suffix("-scrim").map(str::to_owned);
        let panel = dialog.is_some() && key.strip_suffix("-layer") == dialog.as_deref();
        dialog = scrim;
        if !panel && dialog.is_none() {
            return element;
        }
        element
            .transition(Transition::opacity())
            .transition_motion(
                Curve::tween(SECONDS, Easing::EASE_OUT),
                Curve::tween(SECONDS, Easing::EASE),
            )
            // Choosing a menu item closes the menu at once, but not what it opens.
            .enter_in_instant()
    };
    layer.into_iter().map(fade).collect()
}
