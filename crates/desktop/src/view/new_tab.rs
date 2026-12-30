//! The page of a new tab (upstream `panels/new-tab-panel.tsx`).

use super::{ScrollBarExt, pane_key};
use crate::i18n::{tr, tr_en};
use crate::icons;
use crate::new_tab::{self, Item};
use crate::state::State;
use crate::theme::{Theme, metrics, type_scale};
use rune::{Color, El, Key, ScrollSpec, col, el, icon, row, spacer, text};

const MAX_WIDTH: f32 = 380.0;
const PADDING: f32 = 24.0;
const MAX_TOP: f32 = 64.0;
const ROW: f32 = 44.0;
const ROW_GAP: f32 = 4.0;
const HEADER: f32 = 20.0;
const GROUP_GAP: f32 = 32.0;

/// The page of the new tab `id` in `pane`, which has an id once the workspace is split.
pub(super) fn page(state: &State, id: u32, pane: Option<u64>, t: &Theme) -> El {
    let lang = state.settings.lang();
    let items = new_tab::items(state);
    let profiles = new_tab::profiles(state);
    let (archived, more) = new_tab::archived(state);
    let rows = |group: &mut El, items: &[Item]| {
        for item in items {
            group.push_child(item_row(state, item, id, pane, t));
        }
    };
    let height = |items: &[Item]| items.len() as f32 * (ROW + ROW_GAP) - ROW_GAP;

    let mut launchers = col().w_full().gap(GROUP_GAP);
    let mut launchers_height = height(&items);
    let mut group = col().w_full().gap(ROW_GAP);
    rows(&mut group, &items);
    launchers.push_child(group);
    if !profiles.is_empty() {
        launchers_height += GROUP_GAP + HEADER + ROW_GAP + height(&profiles);
        let label = tr_en(lang, "プロファイルを編集", "Edit profiles");
        let edit = el()
            .key(pane_key(pane, "workspace-new-tab-edit-terminal-profiles"))
            .role("button")
            .label(label)
            .help(label)
            .focusable(true)
            .size(HEADER, HEADER)
            .mr(-(HEADER - metrics::ICON_XS) / 2.0)
            .center()
            .radius(6.0)
            .hover_fill(t.surface2)
            .child(
                icon(&icons::PENCIL, metrics::ICON_XS)
                    .color(t.foreground_extra_muted)
                    .opacity(0.5),
            )
            .on_press(crate::terminal::edit_profiles);
        let title = tr(lang, "ターミナルプロファイル");
        let mut group = col()
            .w_full()
            .gap(ROW_GAP)
            .child(header(title, t).child(edit));
        rows(&mut group, &profiles);
        launchers.push_child(group);
    }

    // The archived agents do not move what is above them.
    let scroll_key = pane_key(pane, "workspace-new-tab-scroll");
    let top = rune::memo::layout(&scroll_key).map_or(MAX_TOP, |[_, _, _, viewport]| {
        ((viewport - 2.0 * PADDING - launchers_height) / 2.0).clamp(0.0, MAX_TOP)
    });
    let mut rail = col().w_full().max_w(MAX_WIDTH).pt(top).child(launchers);
    if !archived.is_empty() {
        let mut title = header(tr(lang, "アーカイブ済みのエージェント"), t);
        if more {
            let label = tr(lang, "すべて表示");
            title.push_child(
                el().key(pane_key(pane, "workspace-new-tab-archived-show-all"))
                    .role("button")
                    .label(label)
                    .focusable(true)
                    .h(HEADER)
                    .px(6.0)
                    .mr(-6.0)
                    .center()
                    .radius(6.0)
                    .hover_fill(t.surface2)
                    .child(text(label).font(type_scale::sm()).color(t.foreground_muted))
                    .on_press_tx(crate::command_center::open_archived),
            );
        }
        let mut group = col().w_full().pt(GROUP_GAP).gap(ROW_GAP).child(title);
        rows(&mut group, &archived);
        rail.push_child(group);
    }

    let order: Vec<_> = items
        .iter()
        .chain(&profiles)
        .filter(|item| !item.disabled(state))
        .chain(&archived)
        .map(|item| pane_key(pane, &item.key()))
        .collect();
    col()
        .key(pane_key(pane, "workspace-new-tab-panel"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_key(move |_: &mut State, event, tx| {
            let down = match event.key {
                Key::Down => true,
                Key::Up => false,
                _ => return false,
            };
            let current = tx
                .focused()
                .and_then(|focused| order.iter().position(|key| key == focused));
            let next = match (current, down) {
                (Some(index), true) => (index + 1) % order.len(),
                (Some(index), false) => (index + order.len() - 1) % order.len(),
                (None, true) => 0,
                (None, false) => order.len() - 1,
            };
            tx.focus(&order[next], true);
            true
        })
        .child(
            col()
                .key(scroll_key)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(PADDING)
                .items_center()
                .scroll(ScrollSpec::default())
                .child(rail)
                .with_scroll_bar(t),
        )
}

fn header(label: &str, t: &Theme) -> El {
    row()
        .w_full()
        .h(HEADER)
        .px(2.0)
        .center_y()
        .child(
            text(label.to_owned())
                .font(type_scale::sm())
                .color(t.foreground_extra_muted),
        )
        .child(spacer())
}

fn item_row(state: &State, item: &Item, id: u32, pane: Option<u64>, t: &Theme) -> El {
    let lang = state.settings.lang();
    let size = metrics::ICON_MD;
    let ink = t.foreground_muted;
    let glyph = |glyph| icon(glyph, size).color(ink);
    let keys = |binding| crate::shortcuts::binding(binding).keys(&state.prefs);
    let provider = |provider: &str, fallback| {
        crate::plugin_icons::agent_provider_glyph_or(provider, None, size, ink, fallback)
    };
    let (label, lead, trailing) = match item {
        Item::Agent => (
            tr(lang, "エージェント").to_owned(),
            glyph(&icons::SQUARE_PEN),
            keys(crate::shortcuts::DRAFT_TAB),
        ),
        Item::Terminal => (
            tr_en(lang, "ターミナル", "Terminal").to_owned(),
            glyph(&icons::SQUARE_TERMINAL),
            keys(crate::shortcuts::NEW_TERMINAL),
        ),
        Item::Diff => (
            tr(lang, "差分").to_owned(),
            glyph(icons::named("file-diff")),
            keys(crate::shortcuts::CHANGES),
        ),
        Item::Browser => (
            tr(lang, "ブラウザ").to_owned(),
            glyph(&icons::GLOBE),
            keys(crate::shortcuts::BROWSER_TAB),
        ),
        Item::PullRequest => (
            tr(lang, "プルリクエストの詳細").to_owned(),
            glyph(&icons::GIT_PULL_REQUEST),
            None,
        ),
        Item::Plugin(panel) => (
            panel.title.clone(),
            crate::plugin_icons::glyph(state, panel.icon.as_ref(), size, ink),
            None,
        ),
        Item::Profile(profile) => {
            let icon = crate::terminal_profiles::icon_key(profile).unwrap_or_default();
            (
                profile.name.clone(),
                provider(&icon, &icons::SQUARE_TERMINAL),
                None,
            )
        }
        Item::Archived(entry) => {
            let title = match entry.title.trim() {
                "" => tr(lang, "新しいセッション"),
                title => title,
            };
            let now = crate::pull_request::now_millis();
            let age = entry
                .archive
                .as_ref()
                .and_then(|archive| crate::locale_time::format_compact_time_ago(&archive.at, now));
            (
                title.to_owned(),
                provider(&entry.provider, &icons::BOT),
                age,
            )
        }
    };
    let disabled = item.disabled(state);
    let mut line = row()
        .key(pane_key(pane, &item.key()))
        .role("button")
        .label(label.clone())
        .disabled(disabled)
        .focusable(!disabled)
        .press_on_return()
        .w_full()
        .h(ROW)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(t.surface1)
        .border(1.0, Color::TRANSPARENT)
        .hover_fill(t.surface2)
        .focus_border(t.border_accent)
        .no_focus_ring()
        .child(lead)
        .child(
            text(label)
                .font(type_scale::base())
                .color(t.foreground)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    if let Some(trailing) = trailing {
        let note = text(trailing)
            .font(type_scale::sm())
            .color(t.foreground_muted);
        line.push_child(match item {
            Item::Archived(_) => note,
            // Upstream `components/ui/shortcut.tsx`.
            _ => el()
                .px(4.0)
                .py(2.0)
                .center()
                .radius(6.0)
                .fill(t.surface3.alpha(0.5))
                .child(note),
        });
    }
    if disabled {
        return line;
    }
    let item = item.clone();
    line.on_press(move |state: &mut State| {
        if let Some(pane) = pane {
            state.focus_pane(pane);
        }
        new_tab::launch(state, id, &item);
    })
}
