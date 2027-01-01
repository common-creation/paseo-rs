//! The host a project goes to.
use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, icon, text};
use rune_kit::{Kit, Placement, Popover};

use super::{Form, INPUT, button, button_text, close};
use crate::i18n::{Lang, tr};
use crate::icons;
use crate::state::State;
use crate::theme::{Theme, metrics, type_scale};
use crate::view::new_workspace::Trigger;
use crate::view::settings::host;
use paseo_protocol::HostStatus;

/// Shown once there is a choice.
pub(super) fn pill(
    state: &State,
    form: &Form,
    t: &Theme,
    kit: &Kit,
    over: &mut Vec<El>,
) -> Option<El> {
    let lang = state.settings.lang();
    let chosen = form.model.host()?;
    let ids: Vec<_> = form
        .model
        .selectable_hosts()
        .into_iter()
        .map(|host| host.server_id.as_str())
        .collect();
    if ids.len() < 2 {
        return None;
    }
    let status = if chosen.online {
        HostStatus::Online
    } else {
        HostStatus::Offline
    };
    let title = tr(lang, "ホスト");
    let glyph = host::dot(state, Some(&chosen.server_id), status, t);
    let mut trigger = Trigger::new(
        "add-project-host",
        tr(lang, "プロジェクトのホスト"),
        glyph,
        chosen.label.clone(),
        form.host_open,
    );
    trigger.locked = form.model.submitting();
    let locked = trigger.locked;
    let mut trigger = trigger.build(false, t).press_on_return().help(title);
    if !locked {
        trigger = trigger.on_press_tx(toggle);
    }
    let mut picker = Popover::new("add-project-host-menu")
        .label(title)
        .trigger(trigger)
        .open(form.host_open)
        .placement(Placement::BottomEnd)
        .gutter(5.)
        .min_width(240.)
        .max_width(400.)
        .padding(4.);
    if form.host_open {
        let rows = host::choices(state, t, &ids, &chosen.server_id, choose);
        picker = picker.child(
            col()
                .w_full()
                .max_h(400.)
                .scroll(ScrollSpec::default())
                .on_key_preview(key)
                .children(rows),
        );
    }
    Some(picker.on_close_tx(dismiss).build(kit, over))
}

fn toggle(state: &mut State, tx: &mut Tx) {
    let Some(form) = &mut state.add_project_dialog else {
        return;
    };
    form.host_open = !form.host_open;
    form.location = None;
    if !form.host_open {
        return;
    }
    let chosen = form.model.host_id.clone().unwrap_or_default();
    tx.focus_when_shown(host::option_key(state, &chosen), false);
    crate::host_route::measure(state);
}

/// The popover gives focus back to the pill.
fn dismiss(state: &mut State, tx: &mut Tx) {
    if let Some(form) = &mut state.add_project_dialog {
        form.host_open = false;
        // The pill goes when no other host is left to choose.
        if form.model.selectable_hosts().len() < 2 {
            tx.focus(INPUT, false);
        }
    }
}

fn choose(state: &mut State, server_id: &str, tx: &mut Tx) {
    if let Some(form) = &mut state.add_project_dialog
        && form.model.select_host(server_id)
    {
        form.host_changed();
    }
    dismiss(state, tx);
    tx.wake_after(std::time::Duration::ZERO);
}

/// Up and Down go around the hosts. Enter presses the one that has focus.
fn key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let forward = match event.key {
        Key::Down => true,
        Key::Up => false,
        Key::Escape => {
            dismiss(state, tx);
            return true;
        }
        _ => return false,
    };
    let Some(form) = &state.add_project_dialog else {
        return false;
    };
    let keys: Vec<_> = form
        .model
        .selectable_hosts()
        .into_iter()
        .map(|host| host::option_key(state, &host.server_id))
        .collect();
    let focused = keys.iter().position(|key| tx.focus_within(key));
    if let Some(next) = crate::state::add_project::move_active(focused, keys.len(), forward) {
        tx.focus(keys[next].clone(), true);
    }
    true
}

/// What the dialog shows without any host that is online.
pub(super) fn none(lang: Lang, t: &Theme) -> El {
    let label = tr(lang, "ホストを追加");
    col()
        .w_full()
        .grow(1.)
        .center()
        .gap(12.)
        .child(
            text(tr(lang, "接続中のホストがありません"))
                .key("add-project-no-hosts")
                .font(type_scale::base())
                .color(t.foreground_muted),
        )
        .child(
            button(
                "add-project-add-host",
                label,
                true,
                t.surface3,
                t.foreground,
            )
            .child(icon(&icons::PLUS, metrics::ICON_SM).color(t.foreground))
            .child(button_text(label, t.foreground))
            .on_press(|state: &mut State| {
                close(state);
                crate::sidebar_actions::add_host(state);
            }),
        )
}
