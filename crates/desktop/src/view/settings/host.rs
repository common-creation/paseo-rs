use super::*;
use crate::host_appearance::host_look;
use crate::host_route::{Route, format_latency};
use crate::state::{custom_host_label, host_display_label, open_add_host};
use paseo_protocol::{ConnectedHost, HostStatus};
use rune::Tx;
use rune_kit::{Kit, Placement, Popover};

pub(super) fn display_label(host: &ConnectedHost) -> &str {
    host.label
        .0
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&host.target_description)
}

fn remote_label<'a>(state: &'a State, host: &'a ConnectedHost) -> &'a str {
    host.server_id
        .as_option()
        .and_then(|id| custom_host_label(state, id))
        .unwrap_or_else(|| display_label(host))
}

pub(super) fn selected_label(state: &State) -> String {
    state.selected_remote().map_or_else(
        || host_display_label(state),
        |host| remote_label(state, host).to_owned(),
    )
}

pub(super) fn status_label(lang: Lang, status: HostStatus) -> &'static str {
    match status {
        HostStatus::Online => tr(lang, "オンライン"),
        HostStatus::Offline => tr(lang, "オフライン"),
        HostStatus::Error => tr(lang, "エラー"),
        HostStatus::Connecting => tr(lang, "接続中"),
        HostStatus::Disabled => tr(lang, "無効"),
    }
}

fn dot_color(status: HostStatus, t: &Theme) -> Color {
    match status {
        HostStatus::Online => t.status_dot_success,
        HostStatus::Connecting => t.status_dot_warning,
        HostStatus::Error | HostStatus::Offline => t.status_dot_danger,
        HostStatus::Disabled => t.foreground_muted,
    }
}

/// The host's icon with its status dot.
pub(in crate::view) fn dot(
    state: &State,
    server_id: Option<&str>,
    status: HostStatus,
    t: &Theme,
) -> El {
    let color = dot_color(status, t);
    crate::host_appearance::status_icon(state, server_id.unwrap_or_default(), color, t)
        .role("status")
        .label(status_label(state.settings.lang(), status))
}

pub(in crate::view) fn picker_row(t: &Theme) -> El {
    row()
        .w_full()
        .px(8.)
        .py(8.)
        .center_y()
        .gap(8.)
        .radius(6.)
        .role("button")
        .focusable(true)
        .hover_fill(t.interaction_highlight)
}

/// How the host is reached: "Relay relay.paseo.sh".
fn route_line(route: Route, lang: Lang, t: &Theme) -> El {
    row()
        .w_full()
        .center_y()
        .gap(6.)
        .child(
            // As wide as the host's icon above, so that both texts start on one line.
            el().w(14.)
                .center()
                .child(icon(route.kind.icon(), 11.).color(t.foreground_extra_muted)),
        )
        .child(
            text(route.kind.label(lang))
                .font(type_scale::sm())
                .color(t.foreground_muted),
        )
        .children(route.endpoint.map(|endpoint| {
            text(endpoint)
                .font(type_scale::sm())
                .color(t.foreground_extra_muted)
                .shrink()
                .min_w(0.)
                .truncate()
        }))
}

fn has_query(label: &str, server_id: &str, query: &str) -> bool {
    label.to_lowercase().contains(query) || server_id.to_lowercase().contains(query)
}

/// The ids of the hosts that [`options`] shows for `query`.
pub(crate) fn matching(state: &State, query: &str) -> Vec<String> {
    let manager = crate::state::host_id(state).map(|id| (id, host_display_label(state)));
    let others = state.connected_hosts.iter().filter_map(|host| {
        let id = host.server_id.as_option()?;
        Some((id.as_str(), remote_label(state, host).to_owned()))
    });
    manager
        .into_iter()
        .chain(others)
        .filter(|(id, label)| has_query(label, id, query))
        .map(|(id, _)| id.to_owned())
        .collect()
}

fn manager_status(state: &State) -> HostStatus {
    match state.connection {
        ConnectionStatus::Connected { .. } => HostStatus::Online,
        ConnectionStatus::Connecting { .. } => HostStatus::Connecting,
        ConnectionStatus::Disconnected { .. } => HostStatus::Offline,
    }
}

/// The hosts whose name or id has `query`. `current` is the one in use, if any stands out; `select`
/// gets no id for the manager.
pub(crate) fn options(
    state: &State,
    t: &Theme,
    query: &str,
    current: Option<&str>,
    select: impl Fn(&mut State, Option<String>) + Clone + 'static,
) -> Vec<El> {
    let others = state.connected_hosts.iter();
    let others = others.filter(|host| !host.server_id.is_null()).map(Some);
    std::iter::once(None)
        .chain(others)
        .filter_map(|host| {
            let id = host.and_then(|host| host.server_id.0.as_deref());
            let id = id.or_else(|| crate::state::host_id(state));
            let selected = current.is_some() && id == current;
            let select = select.clone();
            option(state, host, t, query, selected, move |state, id, _| {
                select(state, id)
            })
        })
        .collect()
}

/// How a host is registered with the manager, or nothing for the manager itself. A host with
/// several registrations goes by one that is online.
fn registration<'a>(state: &'a State, server_id: &str) -> Option<&'a ConnectedHost> {
    let hosts = || {
        let hosts = state.connected_hosts.iter();
        hosts.filter(|host| host.server_id.0.as_deref() == Some(server_id))
    };
    if crate::state::host_id(state) == Some(server_id) {
        return None;
    }
    hosts()
        .find(|host| host.status == HostStatus::Online)
        .or_else(|| hosts().next())
}

fn key_of(host: Option<&ConnectedHost>) -> String {
    let id = host.map_or("self", |host| host.registration_id.as_str());
    format!("settings-host-option-{id}")
}

/// The key of a host's row.
pub(in crate::view) fn option_key(state: &State, server_id: &str) -> String {
    key_of(registration(state, server_id))
}

/// The rows of a menu that picks one of `ids`, with a check on the current one.
pub(in crate::view) fn choices(
    state: &State,
    t: &Theme,
    ids: &[&str],
    current: &str,
    select: impl Fn(&mut State, &str, &mut Tx) + Clone + 'static,
) -> Vec<El> {
    let row = |id: &&str| {
        let (select, server_id, selected) = (select.clone(), id.to_string(), *id == current);
        let host = registration(state, id);
        let row = option(state, host, t, "", selected, move |state, _, tx| {
            select(state, &server_id, tx)
        })?;
        let check = icon(&icons::CHECK, 14.).color(t.foreground_muted);
        Some(row.press_on_return().children(selected.then_some(check)))
    };
    ids.iter().filter_map(row).collect()
}

fn option(
    state: &State,
    host: Option<&ConnectedHost>,
    t: &Theme,
    query: &str,
    selected: bool,
    select: impl Fn(&mut State, Option<String>, &mut Tx) + 'static,
) -> Option<El> {
    let lang = state.settings.lang();
    let id = host.and_then(|h| h.server_id.0.clone());
    let status = host.map_or_else(|| manager_status(state), |h| h.status);
    let label = host.map_or_else(
        || host_display_label(state),
        |h| remote_label(state, h).to_owned(),
    );
    let key = host.map_or("self", |h| h.registration_id.as_str());
    let server_id = id
        .as_deref()
        .or_else(|| crate::state::host_id(state))
        .unwrap_or_default();
    if !has_query(&label, server_id, query) {
        return None;
    }
    let route = match (host, &state.connection) {
        (Some(_), _) => Some(Route::via(host_display_label(state))),
        (
            None,
            ConnectionStatus::Connected { endpoint } | ConnectionStatus::Connecting { endpoint },
        ) => Route::parse(endpoint),
        (None, ConnectionStatus::Disconnected { .. }) => {
            state.last_endpoint.as_deref().and_then(Route::parse)
        }
    };
    let latency = (status == HostStatus::Online)
        .then(|| state.host_latency.get(server_id))
        .flatten()
        .map(|latency| format_latency(*latency));
    let spoken = std::iter::once(label.as_str())
        .chain([status_label(lang, status)])
        .chain(route.as_ref().map(|route| route.kind.label(lang)))
        .chain(route.as_ref().and_then(|route| route.endpoint.as_deref()))
        .chain(latency.as_deref())
        .collect::<Vec<_>>()
        .join(" · ");
    let down = matches!(status, HostStatus::Offline | HostStatus::Error);
    let mut item = picker_row(t)
        .key(key_of(host))
        .label(spoken)
        .child(
            el().w(16.)
                .center()
                .child(el().size(8., 8.).radius(4.).fill(dot_color(status, t))),
        )
        .child(
            col()
                .grow(1.)
                .shrink()
                .min_w(0.)
                .gap(2.)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(6.)
                        .child(host_look(state, server_id).glyph(14., t))
                        .child(
                            text(label)
                                .font(type_scale::base_medium())
                                .color(if down {
                                    t.foreground_muted
                                } else {
                                    t.foreground
                                })
                                .grow(1.)
                                .shrink()
                                .min_w(0.)
                                .truncate(),
                        ),
                )
                .children(route.map(|route| route_line(route, lang, t))),
        );
    if selected {
        item = item.fill(t.interaction_highlight);
    }
    if let Some(latency) = latency {
        item = item.child(
            text(latency)
                .key(format!("settings-host-latency-{key}"))
                .font(type_scale::sm())
                .color(t.foreground_muted),
        );
    } else if host.is_some() && status != HostStatus::Online {
        item = item.child(
            text(status_label(lang, status))
                .font(type_scale::sm())
                .color(t.foreground_extra_muted),
        );
    }
    Some(item.on_press_tx(move |s: &mut State, tx: &mut Tx| select(s, id.clone(), tx)))
}

pub(super) fn header(state: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) -> El {
    let lang = state.settings.lang();
    let local_status = manager_status(state);
    let remote = state.selected_remote();
    let (label, status, version) = match remote {
        Some(h) => (
            remote_label(state, h).to_owned(),
            dot(
                state,
                h.server_id.0.as_deref(),
                if state.is_connected() {
                    h.status
                } else {
                    local_status
                },
                t,
            ),
            state
                .remote_settings
                .info
                .as_ref()
                .and_then(|info| info.version.as_ref())
                .or_else(|| h.version.as_value()),
        ),
        None => (
            host_display_label(state),
            dot(state, crate::state::host_id(state), local_status, t)
                .label(state.connection.label(lang)),
            state
                .server_info
                .as_ref()
                .and_then(|info| info.version.as_ref()),
        ),
    };
    let trigger = row()
        .key("settings-host-header")
        .w_full()
        .px(8.)
        .py(6.)
        .gap(8.)
        .center_y()
        .child(status)
        .child(
            text(label.clone())
                .key("settings-host-label")
                .font(type_scale::base_medium())
                .color(t.foreground)
                .grow(1.)
                .shrink()
                .min_w(0.)
                .truncate(),
        )
        .children(version.filter(|v| !v.is_empty()).map(|v| {
            text(v.clone())
                .key("settings-host-version")
                .font(type_scale::sm())
                .color(t.foreground_muted)
                .shrink()
                .truncate()
        }));
    if !state.manager_supports("connectedHosts") {
        return trigger;
    }
    let open = state.host_management.picker_open;
    let trigger = trigger
        .role("button")
        .label(trf(lang, "ホストを切り替え · {0}", &[&label]))
        .expanded(open)
        .focusable(true)
        .radius(6.)
        .hover_fill(t.interaction_highlight)
        .child(icon(&icons::CHEVRON_DOWN, 14.).color(t.foreground_muted))
        .on_press(move |s: &mut State| {
            s.host_management.picker_open = !open;
            if !open {
                crate::host_route::measure(s);
            }
        });
    let mut picker = Popover::new("settings-host-picker")
        .label(tr(lang, "ホストを切り替え"))
        .trigger(trigger)
        .open(open)
        .placement(Placement::BottomStart)
        .width(328.)
        .padding(6.);
    if open {
        let hosts = col()
            .w_full()
            .max_h(288.)
            .scroll(ScrollSpec::default())
            .children(options(
                state,
                t,
                "",
                state.settings_target_server_id(),
                State::select_settings_host,
            ));
        picker = picker.child(hosts.with_scroll_bar(t)).child(
            picker_row(t)
                .key("settings-add-host")
                .label(tr(lang, "ホストを追加"))
                .disabled(state.host_management.pending)
                .child(icon(&icons::PLUS, 14.).color(t.foreground_muted))
                .child(
                    text(tr(lang, "ホストを追加"))
                        .font(type_scale::base())
                        .color(t.foreground),
                )
                .on_press(open_add_host),
        );
    }
    picker
        .on_close(|s: &mut State| s.host_management.picker_open = false)
        .build(kit, layer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::BridgeEvent;
    use crate::state::{ServerInfoView, open_settings, sample_connected_hosts};
    use paseo_protocol::{HostDirectory, HostDirectorySelf};
    use rune::{Env, Runtime};

    #[test]
    fn the_picker_shows_the_route_and_the_latency() {
        use crate::bridge::BridgeCommand;
        let mut state = State::default();
        state.settings.set_language("en");
        open_settings(&mut state);
        state.live_mode = true;
        state.connection = ConnectionStatus::Connected {
            endpoint: "127.0.0.1:6767".into(),
        };
        state.server_info = Some(ServerInfoView {
            server_id: "manager".into(),
            features: ["connectedHosts".into()].into(),
            ..Default::default()
        });
        let hosts = sample_connected_hosts();
        let online = hosts[0].server_id.0.clone().unwrap();
        state.connected_hosts = hosts;
        let (events, received) = std::sync::mpsc::channel();
        state.bridge_events = Some(received);
        let (commands, asked) = std::sync::mpsc::channel();
        state.bridge_commands = Some(commands);
        let mut rt = Runtime::new(state, crate::view, (1280., 800.), Env::new(true, 1.));
        rt.frame(0.);
        let measured = || {
            asked
                .try_iter()
                .filter_map(|command| match command {
                    BridgeCommand::MeasureLatency { server_id } => Some(server_id),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        rt.click("settings-host-header");
        assert_eq!(measured(), ["manager".to_owned(), online.clone()]);
        let tell = |rt: &mut Runtime<State>, server_id: &str, millis: Option<u64>| {
            events
                .send(BridgeEvent::HostLatency {
                    server_id: server_id.into(),
                    latency: millis.map(std::time::Duration::from_millis),
                })
                .unwrap();
            rt.update(|s, tx| {
                crate::live::poll(s, 0., tx);
            });
            rt.frame(0.);
        };
        let label = |rt: &Runtime<State>, key: &str| {
            let tree = rt.accessibility_tree();
            let node = tree
                .nodes
                .iter()
                .find(|(_, node)| node.author_id() == Some(key));
            node.and_then(|(_, node)| node.label().map(str::to_owned))
                .unwrap()
        };
        let manager = host_display_label(&rt.state);
        tell(&mut rt, "manager", Some(3));
        tell(&mut rt, &online, Some(1500));
        assert!(label(&rt, "settings-host-option-self").ends_with("Online · Local · 3ms"));
        assert_eq!(
            label(&rt, "settings-host-option-reg-online"),
            format!("Build server · Online · Via · {manager} · 1.5s")
        );
        assert_eq!(
            label(&rt, "settings-host-option-reg-offline"),
            format!("Studio Mac · Offline · Via · {manager}")
        );
        tell(&mut rt, &online, None);
        assert!(rt.find("settings-host-latency-reg-online").is_none());
        // So does one of a host that went down, which is measured again once it is back.
        tell(&mut rt, &online, Some(40));
        for (status, asked) in [
            (HostStatus::Connecting, vec![]),
            (HostStatus::Online, vec![online.clone()]),
        ] {
            let mut hosts = sample_connected_hosts();
            hosts[0].status = status;
            events
                .send(BridgeEvent::ConnectedHosts {
                    server_id: "manager".into(),
                    result: Ok(HostDirectory {
                        self_host: HostDirectorySelf {
                            server_id: "manager".into(),
                            label: "Manager".into(),
                        },
                        hosts,
                    }),
                })
                .unwrap();
            rt.update(|s, tx| {
                crate::live::poll(s, 0., tx);
            });
            rt.frame(0.);
            assert_eq!(measured(), asked);
            assert!(rt.find("settings-host-latency-reg-online").is_none());
        }
        // A measurement ends with its connection, but the route is still known.
        for status in [
            ConnectionStatus::Connecting {
                endpoint: "127.0.0.1:6767".into(),
            },
            ConnectionStatus::Disconnected {
                reason: "gone".into(),
            },
        ] {
            events.send(BridgeEvent::ConnectionChanged(status)).unwrap();
        }
        rt.update(|s, tx| {
            crate::live::poll(s, 0., tx);
        });
        rt.frame(0.);
        assert!(rt.state.host_latency.is_empty());
        assert!(label(&rt, "settings-host-option-self").ends_with("Offline · Local"));
        assert!(measured().is_empty());
        events
            .send(BridgeEvent::ConnectionChanged(
                ConnectionStatus::Connected {
                    endpoint: "127.0.0.1:6767".into(),
                },
            ))
            .unwrap();
        rt.update(|s, tx| {
            crate::live::poll(s, 0., tx);
        });
        rt.frame(0.);
        assert_eq!(measured().len(), 2);
        // Closing it measures nothing.
        rt.click("settings-host-header");
        assert!(measured().is_empty());
        rt.update(|s, _| crate::sidebar_actions::open_hosts(s));
        assert_eq!(measured().len(), 2);
    }

    #[test]
    fn connected_hosts_picker_observes_directory_and_resets_selection() {
        let mut state = State::default();
        open_settings(&mut state);
        let (tx, rx) = std::sync::mpsc::channel();
        state.bridge_events = Some(rx);
        state.live_mode = true;
        let mut rt = Runtime::new(state, crate::view, (1280., 800.), Env::new(true, 1.));
        let deliver = |rt: &mut Runtime<State>, event| {
            tx.send(event).unwrap();
            rt.update(|s, tx| {
                crate::live::poll(s, 0., tx);
            });
            rt.frame(0.);
        };
        let info = |id: &str| {
            BridgeEvent::ServerInfo(
                ServerInfoView {
                    server_id: id.into(),
                    features: ["connectedHosts".into()].into(),
                    ..Default::default()
                },
                crate::state::ServerInfoRole::Manager,
            )
        };
        let directory = |id: &str, hosts| BridgeEvent::ConnectedHosts {
            server_id: id.into(),
            result: Ok(HostDirectory {
                self_host: HostDirectorySelf {
                    server_id: id.into(),
                    label: "Manager".into(),
                },
                hosts,
            }),
        };
        deliver(&mut rt, info("manager"));
        let mut hosts = sample_connected_hosts();
        let online_id = hosts[0].server_id.0.clone().unwrap();
        hosts[1].label = paseo_protocol::RequiredNullable::null();
        assert_eq!(display_label(&hosts[1]), "studio.local:6767");
        hosts[1].error = paseo_protocol::RequiredNullable::value(paseo_protocol::HostErrorInfo {
            code: "offline".into(),
            message: "Connection refused".into(),
        });
        let mut unknown = hosts[1].clone();
        unknown.registration_id = "unknown".into();
        unknown.server_id = paseo_protocol::RequiredNullable::null();
        hosts.push(unknown);
        let offline_id = hosts[1].server_id.0.clone().unwrap();
        deliver(&mut rt, directory("manager", hosts));
        let (commands, rx) = std::sync::mpsc::channel();
        rt.state.bridge_commands = Some(commands);
        rt.click("settings-host-header");
        assert!(
            rx.try_iter().all(|command| matches!(
                command,
                crate::bridge::BridgeCommand::MeasureLatency { .. }
            ))
        );
        assert!(rt.find("settings-host-option-unknown").is_none());
        assert!(rt.find("settings-host-option-self").is_some());
        rt.click("settings-host-option-reg-offline");
        assert_eq!(rt.state.managed_host.as_ref(), Some(&offline_id));
        rt.click("settings-nav-daemon");
        assert!(rt.find("settings-connection-status").is_some());
        assert!(rt.find("host-connection-error").is_some());
        assert!(rt.find("settings-runtime-section").is_none());
        assert!(rt.find("settings-daemon-update").is_none());
        rt.update(|s, _| {
            s.remote_settings.info = Some(ServerInfoView {
                server_id: offline_id.clone(),
                features: ["daemonSelfUpdate".into()].into(),
                version: Some("1.2.3".into()),
                ..Default::default()
            });
        });
        rt.frame(0.);
        for key in [
            "settings-host-rename",
            "settings-daemon-restart",
            "settings-daemon-restart-close-terminals",
            "settings-daemon-update",
        ] {
            assert!(
                rt.accessibility_tree()
                    .nodes
                    .iter()
                    .any(|(_, node)| { node.author_id() == Some(key) && node.is_disabled() }),
                "{key}"
            );
        }
        for section in ["plugins", "usage", "projects", "providers"] {
            rt.click(&format!("settings-nav-{section}"));
            assert!(rt.find("settings-host-offline").is_some());
        }
        assert!(rx.try_recv().is_err());
        let mut restored = sample_connected_hosts();
        restored[1].status = HostStatus::Online;
        deliver(&mut rt, directory("manager", restored));
        assert!(rt.find("settings-host-offline").is_none());
        use crate::bridge::BridgeCommand;
        assert_eq!(
            rx.try_recv().unwrap(),
            BridgeCommand::FetchRemoteSettings {
                server_id: offline_id.clone()
            }
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            BridgeCommand::FetchHostProviders {
                generation: 0,
                server_id: offline_id
            }
        );
        rt.click("settings-nav-daemon");
        assert!(rt.find("settings-runtime-section").is_some());
        assert!(rt.find("host-connection-error").is_none());
        rt.click("settings-host-header");
        rt.click("settings-host-option-reg-online");
        assert_eq!(rt.state.managed_host.as_deref(), Some(online_id.as_str()));
        assert_eq!(
            rt.state.settings_target_server_id(),
            Some(online_id.as_str())
        );
        deliver(&mut rt, directory("other", vec![]));
        assert_eq!(
            rt.state.settings_target_server_id(),
            Some(online_id.as_str())
        );
        deliver(&mut rt, directory("manager", vec![]));
        assert_eq!(rt.state.managed_host, None);
        deliver(&mut rt, directory("manager", sample_connected_hosts()));
        rt.click("settings-host-header");
        rt.click("settings-host-option-reg-online");
        for status in [
            HostStatus::Connecting,
            HostStatus::Error,
            HostStatus::Offline,
            HostStatus::Disabled,
        ] {
            let mut hosts = sample_connected_hosts();
            hosts[0].enabled = status != HostStatus::Disabled;
            hosts[0].status = status;
            deliver(&mut rt, directory("manager", hosts));
            assert_eq!(rt.state.managed_host.as_ref(), Some(&online_id));
            assert!(!rt.state.settings_online());
        }
        deliver(&mut rt, info("other"));
        assert_eq!(rt.state.managed_host, None);
        assert!(rt.state.connected_hosts.is_empty());
        rt.click("settings-host-header");
        rt.click("settings-add-host");
        assert!(rt.find("add-host-method-pair-link").is_some());
    }
}
