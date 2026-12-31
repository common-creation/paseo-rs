//! What went wrong or which keys there are, and the main button.
use rune::{El, icon, row, text};

use super::{Form, PADDING, Shown, button, button_text, submit};
use crate::i18n::{Lang, tr, trf};
use crate::icons;
use crate::state::State;
use crate::state::add_project::Tab;
use crate::theme::{Theme, metrics, type_scale};
use crate::view::sidebar::shortcut_chord;

pub(super) fn footer(form: &Form, shown: &Shown, lang: Lang, t: &Theme) -> El {
    let model = &form.model;
    let offline = model.host().filter(|host| !host.online);
    let problem = model
        .failure()
        .map(str::to_owned)
        .or_else(|| offline.map(|host| trf(lang, "{0} はオフラインです", &[&host.label])));
    let left = match problem {
        Some(problem) => text(problem)
            .key("add-project-error")
            .role("alert")
            .font(type_scale::sm())
            .color(t.status_danger)
            .wrap()
            .max_lines(2),
        None => hints(!shown.rows.is_empty(), lang, t),
    };
    let label = match model.tab {
        Tab::Existing => tr(lang, "プロジェクトを開く"),
        Tab::Clone => tr(lang, "プロジェクトをクローン"),
        Tab::NewFolder => tr(lang, "プロジェクトを作成"),
    };
    let ink = t.accent_foreground;
    let spinner = model.submitting().then(|| {
        icon(&icons::LOADER_CIRCLE, metrics::ICON_SM)
            .key("add-project-submitting")
            .color(ink)
            .sequence(
                rune::Sequence::new(crate::view::workspace::RING_TURN)
                    .repeating()
                    .fps(30.),
            )
    });
    let mut main = button(
        "add-project-submit",
        label,
        shown.action.is_some(),
        t.accent,
        ink,
    )
    .children(spinner)
    .child(button_text(label, ink));
    if shown.action.is_some() {
        main = main.on_press_tx(|state: &mut State, tx| {
            submit(state, tx);
        });
    }
    row()
        .w_full()
        .px(PADDING)
        .py(12.)
        .gap(8.)
        .center_y()
        .border_sides([1., 0., 0., 0.], t.border)
        .child(left.grow(1.).shrink().min_w(0.))
        .child(main)
}

/// The keys that no control names.
fn hints(can_move: bool, lang: Lang, t: &Theme) -> El {
    let hint = |keys: &str, label: &'static str| {
        row()
            .center_y()
            .gap(6.)
            .child(shortcut_chord(vec![keys.to_owned()], t))
            .child(text(label).font(type_scale::sm()).color(t.foreground_muted))
    };
    let tabs = if cfg!(target_os = "macos") {
        "⌘1–3"
    } else {
        "Ctrl+1–3"
    };
    row()
        .key("add-project-hints")
        .center_y()
        .gap(16.)
        .children(can_move.then(|| hint("↑↓", tr(lang, "移動"))))
        .child(hint(tabs, tr(lang, "切り替え")))
}
