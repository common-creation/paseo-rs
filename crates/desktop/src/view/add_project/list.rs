//! The folders or repositories to choose from.
use rune::{El, Icon, ScrollSpec, Tx, col, el, icon, row, text};

use super::{LIST, Notice, View, select_row};
use crate::i18n::{Lang, tr};
use crate::icons;
use crate::state::State;
use crate::state::add_project::{RowItem, Tab};
use crate::theme::{Theme, metrics, type_scale};

fn row_key(index: usize) -> String {
    format!("add-project-row-{index}")
}

pub(super) fn reveal(index: usize, tx: &mut Tx) {
    tx.scroll_into_view_in(LIST, row_key(index));
}

impl View<'_> {
    pub(super) fn list(&self) -> El {
        let (shown, t) = (self.shown, self.t);
        let lang = self.state.settings.lang();
        let model = &self.form.model;
        let glyph = match model.tab {
            Tab::Clone => &icons::GITHUB,
            Tab::Existing | Tab::NewFolder => &icons::FOLDER,
        };
        let notice = shown
            .notice
            .as_ref()
            .filter(|notice| shown.rows.is_empty() || matches!(notice, Notice::Error(_)));
        let mut frame = col()
            .w_full()
            .grow(1.)
            .shrink()
            .min_h(0.)
            .gap(12.)
            .children(notice.map(|notice| self::notice(notice, lang, t)));
        if !shown.rows.is_empty() {
            let rows = shown.rows.iter().enumerate().map(|(index, item)| {
                let active = shown.active == Some(index);
                result(item, index, active, glyph, t).aria_disabled(model.submitting())
            });
            frame.push_child(
                col()
                    .key(LIST)
                    .w_full()
                    .shrink()
                    .min_h(0.)
                    .radius(8.)
                    .clip_rounded(8.)
                    .fill(t.surface1)
                    .border(1., t.border)
                    .scroll(ScrollSpec::default())
                    .children(rows),
            );
        }
        frame
    }
}

fn result(item: &RowItem, index: usize, active: bool, glyph: &'static Icon, t: &Theme) -> El {
    let line = |value: &str| text(value.to_owned()).shrink().min_w(0.).truncate();
    let words = col()
        .grow(1.)
        .shrink()
        .min_w(0.)
        .child(
            line(&item.title)
                .font(type_scale::base())
                .color(t.foreground),
        )
        .children(item.subtitle.as_deref().map(|subtitle| {
            line(subtitle)
                .font(type_scale::sm())
                .color(t.foreground_muted)
        }));
    let label = match &item.subtitle {
        Some(subtitle) => format!("{} · {subtitle}", item.title),
        None => item.title.clone(),
    };
    // Every row keeps the room of the mark, which so never moves the text.
    let mark = active.then(|| crate::view::sidebar::shortcut_chord(vec!["⏎".into()], t));
    let mut line = row()
        .key(row_key(index))
        .role("button")
        .label(label)
        .focusable(true)
        .w_full()
        .min_h(58.)
        .px(16.)
        .py(11.)
        .gap(12.)
        .center_y()
        .press_fill(t.surface2)
        .child(icon(glyph, metrics::ICON_MD).color(t.foreground_muted))
        .child(words)
        .child(
            el().min_w(24.)
                .child(row().w_full().justify_end().children(mark)),
        )
        .on_press(move |state: &mut State| select_row(state, index))
        // Enter adds the row that has focus.
        .on_focus_change(move |state: &mut State, focused, _| {
            if focused {
                select_row(state, index);
            }
        });
    if index > 0 {
        line = line.border_sides([1., 0., 0., 0.], t.border);
    }
    if active { line.fill(t.surface2) } else { line }
}

fn notice(notice: &Notice, lang: Lang, t: &Theme) -> El {
    let (message, ink) = match notice {
        Notice::Pending => (tr(lang, "検索中..."), t.foreground_muted),
        Notice::Empty(message) => (*message, t.foreground_muted),
        Notice::Error(message) => (message.as_str(), t.status_danger),
    };
    let spinner = matches!(notice, Notice::Pending).then(|| {
        let key = "add-project-searching".to_owned();
        crate::view::session::spinner(key, tr(lang, "検索中..."), metrics::ICON_SM, t)
    });
    row()
        .key("add-project-notice")
        .w_full()
        .padding(16.)
        .gap(8.)
        .center_y()
        .radius(8.)
        .fill(t.surface1)
        .border(1., t.border)
        .children(spinner)
        .child(
            text(message.to_owned())
                .font(type_scale::base())
                .color(ink)
                .grow(1.)
                .shrink()
                .min_w(0.)
                .wrap()
                .max_lines(2),
        )
}
