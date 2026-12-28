use super::*;
use crate::notifications::{Permission, PermissionCheck, SystemPermission};
use crate::preferences::NotificationEvents;
use crate::state::update_settings;

/// What the system allows, with a way to ask for it.
fn system_section(permission: &SystemPermission, lang: Lang, t: &Theme) -> El {
    let pending = permission.pending();
    let check = |check| {
        move |state: &mut State, _: &mut rune::Tx| {
            if let Some(permission) = &mut state.attention.permission {
                permission.check(check);
            }
        }
    };
    let refreshing = pending == Some(PermissionCheck::Refresh);
    let refresh = row()
        .key("settings-notifications-permission-refresh")
        .role("button")
        .label(tr(lang, "通知の権限を更新"))
        .disabled(pending.is_some())
        .focusable(pending.is_none())
        .center_y()
        .gap(6.0)
        .px(10.0)
        .py(6.0)
        .radius(6.0)
        .hover_fill(t.interaction_highlight)
        .child(icon(&icons::ROTATE_CW, metrics::ICON_MD).color(t.foreground_muted))
        .child(
            text(if refreshing {
                tr(lang, "状態を確認中...")
            } else {
                tr(lang, "更新")
            })
            .font(type_scale::base())
            .color(t.foreground_muted),
        );
    let refresh = if pending.is_none() {
        refresh.on_press_tx(check(PermissionCheck::Refresh))
    } else {
        refresh
    };
    let control = if permission.current == Some(Permission::Granted) {
        row()
            .key("settings-notifications-permission-granted")
            .center_y()
            .gap(4.0)
            .px(10.0)
            .py(4.0)
            .radius(999.0)
            .border(1.0, t.border)
            .child(icon(&icons::CHECK, 14.0).color(t.foreground_muted))
            .child(
                text(tr(lang, "許可済み"))
                    .font(type_scale::sm())
                    .color(t.foreground_muted),
            )
    } else {
        let label = if pending == Some(PermissionCheck::Request) {
            tr(lang, "許可を求めています...")
        } else {
            tr(lang, "許可を求める")
        };
        action_button(
            "settings-notifications-permission-request",
            label,
            label,
            pending != Some(PermissionCheck::Request),
            t.surface3,
            t.foreground,
            check(PermissionCheck::Request),
        )
    };
    let denied = (permission.current == Some(Permission::Denied))
        .then(|| tr(lang, "通知はシステム設定で拒否されています。").to_owned());
    col()
        .key("settings-notification-system")
        .w_full()
        .mb(24.0)
        .child(
            row()
                .w_full()
                .center_y()
                .mb(6.0)
                .child(
                    text(tr(lang, "システム"))
                        .font(type_scale::sm())
                        .color(t.foreground_muted)
                        .grow(1.0),
                )
                .child(refresh),
        )
        .child(card(
            "settings-notification-system-card",
            vec![setting_row(
                tr(lang, "通知の権限"),
                denied,
                Some(control),
                t,
            )],
            t,
        ))
        // The owner may have changed it in the system's settings since.
        .on_mount(check(PermissionCheck::Refresh))
}

pub(super) fn notifications_page(state: &State, t: &Theme) -> El {
    let lang = state.settings.lang();
    let prefs = &state.settings.notifications;
    let label = tr(lang, "通知を有効にする");
    let master = switch(
        "settings-notifications-enabled",
        label,
        prefs.enabled,
        false,
        t,
        |state| {
            update_settings(state, |s| {
                s.notifications.enabled = !s.notifications.enabled
            })
        },
    );
    let event = |slug: &str,
                 label: &str,
                 hint: &str,
                 field: fn(&mut NotificationEvents) -> &mut bool,
                 enabled: bool| {
        let control = switch(
            format!("settings-notifications-{slug}"),
            label,
            enabled,
            !prefs.enabled,
            t,
            move |state| {
                update_settings(state, |s| {
                    let value = field(&mut s.notifications.events);
                    *value = !*value;
                })
            },
        );
        setting_row(label, Some(hint.into()), Some(control), t)
    };
    let events = &prefs.events;
    let plugins_label = tr(lang, "プラグイン通知");
    let plugins = switch(
        "settings-notifications-plugins-enabled",
        plugins_label,
        prefs.plugins.enabled,
        !prefs.enabled,
        t,
        |state| {
            update_settings(state, |s| {
                s.notifications.plugins.enabled = !s.notifications.plugins.enabled
            })
        },
    );
    page("settings-notifications", tr(lang, "通知"), None, t)
        .child(
            card(
                "settings-notifications-card",
                vec![setting_row(label, None, Some(master), t)],
                t,
            )
            .mb(24.0),
        )
        .children(
            state
                .attention
                .permission
                .as_ref()
                .map(|permission| system_section(permission, lang, t)),
        )
        .child(
            section("settings-notification-events", tr(lang, "イベント"), t).child(card(
                "settings-notification-events-card",
                vec![
                    event(
                        "agent-permission",
                        tr(lang, "エージェントが権限を要求"),
                        tr(lang, "承認、プラン、質問"),
                        |e| &mut e.agent_permission,
                        events.agent_permission,
                    ),
                    event(
                        "agent-error",
                        tr(lang, "エージェントのエラー"),
                        tr(lang, "エージェントがエラーで停止したとき"),
                        |e| &mut e.agent_error,
                        events.agent_error,
                    ),
                    event(
                        "agent-finished",
                        tr(lang, "エージェントが完了"),
                        tr(lang, "エージェントがターンを完了したとき"),
                        |e| &mut e.agent_finished,
                        events.agent_finished,
                    ),
                    event(
                        "terminal-needs-input",
                        tr(lang, "ターミナルが入力を待機"),
                        tr(lang, "ターミナルコマンドが入力を待っているとき"),
                        |e| &mut e.terminal_needs_input,
                        events.terminal_needs_input,
                    ),
                    event(
                        "terminal-finished",
                        tr(lang, "ターミナルが完了"),
                        tr(lang, "ターミナルコマンドが完了したとき"),
                        |e| &mut e.terminal_finished,
                        events.terminal_finished,
                    ),
                ],
                t,
            )),
        )
        .child(
            section("settings-notification-plugins", tr(lang, "プラグイン"), t).child(card(
                "settings-notification-plugins-card",
                vec![setting_row(
                    plugins_label,
                    Some(
                        tr(
                            lang,
                            "インストール済みプラグインによる通知の送信を許可します",
                        )
                        .into(),
                    ),
                    Some(plugins),
                    t,
                )],
                t,
            )),
        )
}
#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    #[test]
    fn terminal_and_plugin_toggles_persist() {
        let mut state = State::default();
        state.settings.notifications.enabled = true;
        let before = state.settings.notifications.clone();
        let mut rt = Runtime::new(state, crate::view, (1280., 1100.), Env::new(true, 1.));
        rt.frame(0.);
        rt.click("sidebar-settings");
        rt.click("settings-nav-notifications");
        for slug in [
            "terminal-needs-input",
            "terminal-finished",
            "plugins-enabled",
        ] {
            rt.click(&format!("settings-notifications-{slug}"));
        }
        let saved = rt.state.prefs.app_settings().notifications;
        assert_ne!(
            saved.events.terminal_needs_input,
            before.events.terminal_needs_input
        );
        assert_ne!(
            saved.events.terminal_finished,
            before.events.terminal_finished
        );
        assert_ne!(saved.plugins.enabled, before.plugins.enabled);
        assert_eq!(saved.plugins.muted, before.plugins.muted);
    }

    #[test]
    fn the_system_permission_is_read_and_asked_for() {
        use crate::notifications::PermissionReply;
        use std::sync::Mutex;
        static ASKED: Mutex<Vec<(PermissionCheck, PermissionReply)>> = Mutex::new(Vec::new());
        let mut state = State::default();
        state.attention.permission = Some(SystemPermission::new(
            |check, reply| ASKED.lock().unwrap().push((check, reply)),
            None,
        ));
        let mut rt = Runtime::new(state, crate::view, (1280., 1100.), Env::new(true, 1.));
        rt.click("sidebar-settings");
        rt.click("settings-nav-notifications");
        rt.frame(0.);
        let answer = |rt: &mut Runtime<State>, expected, permission: Option<Permission>| {
            let (check, reply) = ASKED.lock().unwrap().pop().expect("a check");
            assert_eq!(check, expected);
            if let Some(permission) = permission {
                reply.send(permission);
            }
            drop(reply);
            rt.update(|s, _| assert!(crate::notifications::poll_permission(s)));
            rt.frame(0.);
        };
        // Opening the page reads it, without asking.
        answer(
            &mut rt,
            PermissionCheck::Refresh,
            Some(Permission::NotAsked),
        );
        assert!(rt.find("通知はシステム設定で拒否されています。").is_none());
        rt.click("settings-notifications-permission-refresh");
        rt.click("settings-notifications-permission-request");
        rt.click("settings-notifications-permission-request");
        rt.click("settings-notifications-permission-refresh");
        answer(&mut rt, PermissionCheck::Request, Some(Permission::Denied));
        // The refresh it took over from.
        assert_eq!(
            ASKED.lock().unwrap().pop().unwrap().0,
            PermissionCheck::Refresh
        );
        assert!(ASKED.lock().unwrap().is_empty());
        let says_denied = |rt: &Runtime<State>| {
            rt.accessibility_tree().nodes.iter().any(|(_, node)| {
                [node.label(), node.value()]
                    .contains(&Some("通知はシステム設定で拒否されています。"))
            })
        };
        assert!(says_denied(&rt));
        // No answer keeps what was known.
        rt.click("settings-notifications-permission-refresh");
        answer(&mut rt, PermissionCheck::Refresh, None);
        assert!(says_denied(&rt));
        rt.click("settings-notifications-permission-refresh");
        answer(&mut rt, PermissionCheck::Refresh, Some(Permission::Granted));
        assert!(
            rt.find("settings-notifications-permission-granted")
                .is_some()
        );
        assert!(
            rt.find("settings-notifications-permission-request")
                .is_none()
        );
    }

    #[test]
    fn settings_master_disables_events_without_resetting() {
        let mut state = State::default();
        state.settings.notifications.enabled = true;
        let mut rt = Runtime::new(state, crate::view, (1280., 800.), Env::new(true, 1.));
        rt.frame(0.);
        rt.click("sidebar-settings");
        rt.click("settings-nav-notifications");
        rt.click("settings-notifications-agent-error");
        let before = rt.state.settings.notifications.events.clone();
        rt.click("settings-notifications-enabled");
        assert!(!rt.state.settings.notifications.enabled);
        let tree = rt.accessibility_tree();
        for event in ["permission", "error", "finished"] {
            let key = format!("settings-notifications-agent-{event}");
            assert!(
                tree.nodes
                    .iter()
                    .find(|(_, node)| node.author_id() == Some(key.as_str()))
                    .unwrap()
                    .1
                    .is_disabled()
            );
        }
        rt.click("settings-notifications-enabled");
        assert_eq!(before, rt.state.settings.notifications.events);
        rt.click("settings-notifications-agent-error");
        assert_ne!(
            before.agent_error,
            rt.state.settings.notifications.events.agent_error
        );
    }
}
