//! Where a clone or new folder goes.
use std::time::Duration;

use rune::{El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, icon, row, text};
use rune_kit::{Placement, Popover, TextInput};

use super::{Asked, Form, INPUT, PADDING, View, WIDTH, folder_search, poll_search, shown};
use crate::i18n::tr;
use crate::icons;
use crate::state::State;
use crate::state::add_project::{
    Found, RowItem, Search, active_row, location_rows, move_active, suggested_paths,
};
use crate::theme::{Theme, metrics, type_scale};
use crate::view::new_workspace::Trigger;
use crate::view::shorten_path;

const SEARCH: &str = "add-project-location-search";
const OPTIONS: &str = "add-project-location-options";

/// The open list of folders. It goes with what was typed in it.
#[derive(Default)]
pub(super) struct Picker {
    query: TextEdit,
    selected: Option<String>,
    search: Search<String>,
    asked: Option<Asked>,
}

fn search_host<'a>(form: &'a Form, picker: &Picker) -> Option<&'a str> {
    let host = form.model.host().filter(|host| host.online)?;
    let typed = !picker.query.text.trim().is_empty();
    typed.then_some(host.server_id.as_str())
}

pub(super) fn poll(state: &State, form: &mut Form, tx: &mut Tx) -> bool {
    let Some(mut picker) = form.location.take() else {
        return false;
    };
    // The host may turn out to be too old while the list is open.
    if form.locked() {
        tx.focus(INPUT, false);
        return true;
    }
    let host_id = search_host(form, &picker);
    let changed = poll_search(
        state,
        (&mut picker.search, &mut picker.asked),
        host_id,
        &picker.query.text,
        &folder_search(state.settings.lang()),
        tx,
    );
    form.location = Some(picker);
    changed
}

struct Options<'a> {
    rows: Vec<RowItem>,
    active: Option<usize>,
    found: Found<'a, String>,
}

fn options<'a>(state: &State, form: &Form, picker: &'a Picker, location: &str) -> Options<'a> {
    let query = &picker.query.text;
    let server_id = form.model.host_id.as_deref().unwrap_or_default();
    let found = picker.search.found(search_host(form, picker), query);
    let rows = location_rows(
        location,
        &suggested_paths(state, server_id),
        found.items,
        query,
        state.settings.lang(),
    );
    Options {
        active: active_row(&rows, picker.selected.as_deref(), found.pending),
        rows,
        found,
    }
}

fn toggle(state: &mut State, tx: &mut Tx) {
    if let Some(form) = &mut state.add_project_dialog
        && !form.locked()
    {
        form.host_open = false;
        form.location = match form.location {
            Some(_) => None,
            None => {
                tx.focus_when_shown(SEARCH, false);
                Some(Picker::default())
            }
        };
    }
}

fn dismiss(state: &mut State, tx: &mut Tx) {
    if let Some(form) = &mut state.add_project_dialog {
        form.location = None;
        tx.focus(INPUT, false);
    }
}

pub(super) fn choose(state: &mut State, path: String, tx: &mut Tx) {
    if let Some(form) = &mut state.add_project_dialog
        && !form.locked()
    {
        form.model.set_location(path);
    }
    dismiss(state, tx);
}

fn row_key(index: usize) -> String {
    format!("add-project-location-{index}")
}

fn key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(form) = &state.add_project_dialog else {
        return false;
    };
    let Some(picker) = form.location.as_ref() else {
        return false;
    };
    if picker.query.is_composing() || event.mods != rune::Mods::default() {
        return false;
    }
    if event.key == Key::Escape {
        dismiss(state, tx);
        return true;
    }
    let Some(shown) = shown(state, form) else {
        return false;
    };
    let options = options(state, form, picker, &shown.location);
    match event.key {
        Key::Up | Key::Down => {
            let forward = event.key == Key::Down;
            let next = move_active(options.active, options.rows.len(), forward);
            let id = next.map(|next| options.rows[next].id.clone());
            if let Some(next) = next {
                tx.scroll_into_view_in(OPTIONS, row_key(next));
            }
            let form = state.add_project_dialog.as_mut();
            if let Some(picker) = form.and_then(|form| form.location.as_mut()) {
                picker.selected = id;
            }
        }
        // It stays open while no row is active, such as those of an older search.
        Key::Enter => {
            let active = options.active.map(|index| options.rows[index].id.clone());
            if let Some(path) = active {
                choose(state, path, tx);
            }
        }
        _ => return false,
    }
    true
}

impl View<'_> {
    /// Shows where the project ends up; pressing it chooses the parent folder.
    pub(super) fn location(&self, over: &mut Vec<El>) -> El {
        let (form, t) = (self.form, self.t);
        let lang = self.state.settings.lang();
        let destination = shorten_path(&self.shown.destination);
        let title = tr(lang, "場所");
        let label = format!("{}: {destination}", tr(lang, "プロジェクトの場所"));
        let glyph = icon(icons::named("hard-drive"), metrics::ICON_MD).color(t.foreground_muted);
        let open = form.location.is_some();
        let mut trigger = Trigger::new("add-project-location", title, glyph, destination, open);
        trigger.locked = self.locked;
        let mut trigger = trigger.build(true, t).press_on_return().label(label);
        if !self.locked {
            trigger = trigger.on_press_tx(toggle);
        }
        let mut popover = Popover::new("add-project-location-menu")
            .label(title)
            .trigger(trigger)
            .open(open)
            .placement(Placement::BottomStart)
            .width(WIDTH - 2. * PADDING)
            .padding(0.);
        if let Some(picker) = &form.location {
            popover = popover.child(self.folders(picker));
        }
        popover.on_close_tx(dismiss).build(self.kit, over)
    }

    fn folders(&self, picker: &Picker) -> El {
        let t = self.t;
        let lang = self.state.settings.lang();
        let options = options(self.state, self.form, picker, &self.shown.location);
        let placeholder = tr(lang, "フォルダを検索、またはパスを入力");
        let search = TextInput::new(&picker.query)
            .plain()
            .leading_icon(&icons::SEARCH)
            .label(placeholder)
            .placeholder(placeholder)
            .width(None)
            .active_descendant(options.active.map(row_key))
            .on_edit(|state: &mut State| {
                let form = state.add_project_dialog.as_mut();
                let Some(picker) = form.and_then(|form| form.location.as_mut()) else {
                    unreachable!("the search belongs to the open list");
                };
                &mut picker.query
            })
            .on_change(|state: &mut State, tx: &mut Tx| {
                let form = state.add_project_dialog.as_mut();
                if let Some(picker) = form.and_then(|form| form.location.as_mut()) {
                    picker.selected = None;
                    tx.scroll_into_view_in(OPTIONS, row_key(0));
                    tx.wake_after(Duration::ZERO);
                }
            })
            .on_key(key)
            .build(self.kit)
            .key(SEARCH);
        let mut list = col()
            .key(OPTIONS)
            .w_full()
            .shrink()
            .min_h(0.)
            .max_h(300.)
            .py(4.)
            .scroll(ScrollSpec::default());
        if options.rows.is_empty() {
            let (message, ink) = match options.found.error {
                Some(error) => (error, t.status_danger),
                None if options.found.pending => (tr(lang, "検索中..."), t.foreground_muted),
                None => (tr(lang, "一致するフォルダがありません"), t.foreground_muted),
            };
            list.push_child(
                text(message.to_owned())
                    .key("add-project-location-empty")
                    .font(type_scale::base())
                    .color(ink)
                    .w_full()
                    .wrap()
                    .px(12.)
                    .py(8.),
            );
        }
        for (index, item) in options.rows.into_iter().enumerate() {
            let current = item.id == self.shown.location;
            let active = options.active == Some(index);
            list.push_child(option(item, index, active, current, t));
        }
        let search = row()
            .w_full()
            .py(4.)
            .border_sides([0., 0., 1., 0.], t.border)
            .child(search);
        col().w_full().shrink().min_h(0.).child(search).child(list)
    }
}

fn option(item: RowItem, index: usize, active: bool, current: bool, t: &Theme) -> El {
    let part = |value: String, style, ink| text(value).font(style).color(ink).truncate();
    let label = item.title.clone();
    let mut line = row()
        .key(row_key(index))
        .role("option")
        .label(label)
        .w_full()
        .min_h(36.)
        .px(12.)
        .py(8.)
        .gap(8.)
        .center_y()
        .child(icon(&icons::FOLDER, metrics::ICON_MD).color(t.foreground_muted))
        .child(
            row()
                .grow(1.)
                .shrink()
                .min_w(0.)
                .gap(8.)
                .center_y()
                .child(
                    part(item.title, type_scale::base(), t.foreground)
                        .shrink()
                        .min_w(0.),
                )
                .children(
                    item.subtitle
                        .map(|hint| part(hint, type_scale::sm(), t.foreground_muted)),
                ),
        )
        .children(current.then(|| icon(&icons::CHECK, metrics::ICON_MD).color(t.foreground_muted)))
        .on_press_tx(move |state: &mut State, tx: &mut Tx| choose(state, item.id.clone(), tx));
    if active {
        line = line.fill(t.surface_selected);
    } else {
        line = line.hover_fill(t.surface_hover);
    }
    line
}
