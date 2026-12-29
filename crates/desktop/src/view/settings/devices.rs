use super::*;
use crate::state::{PasswordEditor, send_host_command};
use crate::view::action_button;
use paseo_protocol::{
    ClientType, DaemonPermission, DaemonSessionSummary, DaemonSessionTransport, TailscaleLockedBy,
    TailscaleState, TailscaleStatus,
};
use rune::TextEdit;
use rune_kit::{Dialog, Kit, TextInput};
use serde_json::json;

pub(super) fn devices_page(state: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) -> El {
    let lang = state.settings.lang();
    let devices = &state.remote_settings.devices;
    if let Some(enabled) = devices.confirm {
        confirm_dialog(state, enabled, t, kit, layer);
    }
    if devices.relay_consent {
        consent_dialog(state, t, kit, layer);
    }
    if state.settings_online() && state.settings_supports("daemonAccounts") {
        return super::access::accounts_page(state, t, kit, layer);
    }
    let title = tr(lang, "デバイス");
    let sessions = if let Some(error) = &devices.clients_error {
        vec![message_row(
            "devices-clients-error".into(),
            error.clone(),
            t.status_danger,
            true,
        )]
    } else if devices.clients.is_empty() {
        vec![message_row(
            "devices-clients-empty".into(),
            tr(lang, "接続中のデバイスはありません").into(),
            t.foreground_muted,
            false,
        )]
    } else {
        devices
            .clients
            .iter()
            .map(|session| client_row(session, lang, state.sidebar_now_ms, t))
            .collect()
    };
    page("settings-devices", title, None, t)
        .children(state.remote_settings.password_configured.map(|configured| {
            let rows = password_rows(state, configured, false, t, kit);
            section("devices-access", tr(lang, "アクセス"), t).child(card(
                "devices-access-card",
                rows,
                t,
            ))
        }))
        .child(ways_section(state, false, t))
        .child(
            section("devices-pair", tr(lang, "デバイスをペアリング"), t).child(card(
                "devices-pair-card",
                vec![pairing(state, false, t)],
                t,
            )),
        )
        .child(section("devices-clients", title, t).child(card(
            "devices-clients-card",
            sessions,
            t,
        )))
}

/// The ways to connect a phone to this host, for the last step of setup.
pub(in crate::view) fn connect_phone(state: &State, t: &Theme) -> El {
    ways_section(state, true, t)
}

/// Pairs a device over the relay in setup (upstream `PairDeviceModal`).
pub(in crate::view) fn pair_dialog(state: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    let lang = state.settings.lang();
    let settings = &state.remote_settings;
    let password = settings
        .password_configured
        .filter(|_| settings.password_editor.open);
    // Setting one takes the place of the link until it is done.
    let (title, content) = match password {
        Some(configured) => (
            "パスワードを設定",
            col()
                .w_full()
                .children(password_rows(state, configured, false, t, kit)),
        ),
        None => ("デバイスをペアリング", pairing(state, true, t)),
    };
    Dialog::new("devices-pair-dialog", tr(lang, title))
        .open(true)
        .width(480.0)
        .fit()
        .child(col().key("devices-pair").w_full().child(content))
        .on_close(|state: &mut State| {
            state.onboarding_setup.shows_pairing = false;
            state.remote_settings.password_editor = Default::default();
        })
        .build(kit, layer);
}

/// Setup leaves the relay as it is, and pairs through it (upstream `WaysToConnect`).
fn relay_row(lang: Lang, t: &Theme) -> El {
    let label = tr(lang, "リレー");
    let hint = tr(
        lang,
        "設定不要、エンドツーエンド暗号化、QR コードをスキャン",
    );
    let more = icon(&crate::icons::CHEVRON_RIGHT, 16.0).color(t.foreground_muted);
    setting_row(label, Some(hint.into()), Some(more), t)
        .key("devices-relay-pair")
        .role("button")
        .label(label)
        .focusable(true)
        .hover_fill(t.surface_hover)
        .on_press(|state: &mut State| state.onboarding_setup.shows_pairing = true)
}

pub(super) fn ways_section(state: &State, in_setup: bool, t: &Theme) -> El {
    let lang = state.settings.lang();
    let link = docs_link(
        "devices-ways-docs",
        tr(lang, "ドキュメント"),
        tr(lang, "接続のドキュメントを開く"),
        "https://paseo.sh/docs/connectivity",
        t,
    );
    let ways = ways_to_connect(state, in_setup, t);
    linked_section("devices-ways", tr(lang, "接続方法"), link, t).child(ways)
}

pub(super) fn local_credential(state: &State) -> bool {
    state
        .remote_settings
        .devices
        .clients
        .iter()
        .find(|session| session.is_current_session)
        .and_then(|session| session.auth_method.as_value())
        .is_some_and(|method| method == "local_credential")
}

/// `protected` hosts keep asking for invitations without the password.
pub(super) fn password_rows(
    state: &State,
    configured: bool,
    protected: bool,
    t: &Theme,
    kit: &Kit,
) -> Vec<El> {
    let lang = state.settings.lang();
    let managed = state.remote_settings.password_managed_by_env;
    let edit = &state.remote_settings.password_editor;
    let enabled = state.settings_online() && !managed && !edit.saving;
    let label = tr(
        lang,
        if managed {
            "環境変数で設定"
        } else if configured {
            "変更する"
        } else {
            "設定する"
        },
    );
    let summary = tr(
        lang,
        if configured {
            "設定済み"
        } else {
            "未設定"
        },
    );
    let mut rows = vec![
        setting_row(
            tr(lang, "パスワード"),
            Some(summary.into()),
            Some(action_button(
                "devices-password-edit",
                label,
                label,
                enabled && !edit.open,
                t.surface3,
                t.foreground,
                |s, _| s.remote_settings.password_editor = PasswordEditor::opened(),
            )),
            t,
        )
        .key("devices-password"),
    ];
    if edit.open && !managed {
        let input = |key: &'static str,
                     label: &'static str,
                     field: &TextEdit,
                     access: fn(&mut PasswordEditor) -> &mut TextEdit| {
            let label = tr(lang, label);
            let control = TextInput::new(field)
                .secure()
                .label(label)
                .width(Some(320.))
                .text_style(type_scale::base())
                .read_only(!enabled)
                .on_edit(move |s: &mut State| access(&mut s.remote_settings.password_editor))
                .build(kit)
                .key(key)
                .disabled(!enabled)
                .shrink()
                .min_w(0.);
            setting_row(label, None, Some(control), t)
        };
        let local = local_credential(state);
        let confirming = configured && local && edit.confirm_remove;
        if configured && !local {
            rows.push(input(
                "devices-password-current",
                "現在のパスワード",
                &edit.current,
                |e| &mut e.current,
            ));
        }
        if confirming {
            rows.push(message_row(
                "devices-password-remove-warning".into(),
                tr(lang, if protected {
                    "アクセス制御はオンのままです。新しいデバイスには招待が必要です。"
                } else {
                    "ペアリングリンクまたはネットワークアクセスを持つ誰でもパスワードなしで接続できるようになります。"
                }).into(),
                t.status_danger,
                true,
            ));
        } else {
            rows.push(input(
                "devices-password-new",
                "新しいパスワード",
                &edit.new_password,
                |e| &mut e.new_password,
            ));
            rows.push(input(
                "devices-password-confirm",
                if configured {
                    "新しいパスワードの確認"
                } else {
                    "パスワードの確認"
                },
                &edit.confirm,
                |e| &mut e.confirm,
            ));
        }
        if let Some(error) = &edit.error {
            rows.push(message_row(
                "devices-password-error".into(),
                error.clone(),
                t.status_danger,
                true,
            ));
        }
        let save = tr(
            lang,
            if configured {
                "パスワードを保存"
            } else {
                "パスワードを設定"
            },
        );
        let cancel = tr(lang, "キャンセル");
        let mut buttons = row().padding(16.).gap(8.);
        if !confirming {
            buttons = buttons.child(action_button(
                "devices-password-save",
                save,
                save,
                enabled,
                t.surface3,
                t.foreground,
                |s, _| submit_password(s, false),
            ));
        }
        if configured {
            let remove = tr(lang, "パスワードを削除");
            buttons = buttons.child(action_button(
                if confirming {
                    "devices-password-confirm-remove"
                } else {
                    "devices-password-remove"
                },
                remove,
                remove,
                enabled,
                t.destructive,
                Color::WHITE,
                |s, _| submit_password(s, true),
            ));
        }
        rows.push(buttons.child(action_button(
            "devices-password-cancel",
            cancel,
            cancel,
            !edit.saving,
            t.surface3,
            t.foreground,
            move |s, _| {
                let edit = &mut s.remote_settings.password_editor;
                if confirming {
                    edit.confirm_remove = false;
                    edit.error = None;
                } else {
                    *edit = Default::default();
                }
            },
        )));
    }
    rows
}

fn submit_password(state: &mut State, remove: bool) {
    let Some(configured) = state.remote_settings.password_configured else {
        return;
    };
    let edit = &state.remote_settings.password_editor;
    if edit.saving || state.remote_settings.password_managed_by_env || (remove && !configured) {
        return;
    }
    let needs_current = configured && !local_credential(state);
    if remove && !needs_current && !edit.confirm_remove {
        let edit = &mut state.remote_settings.password_editor;
        edit.confirm_remove = true;
        edit.error = None;
        return;
    }
    let password = &edit.new_password.text;
    let error = if needs_current && edit.current.text.is_empty() {
        Some("現在のパスワードを入力してください。")
    } else if !remove && password.chars().count() < 8 {
        Some("8文字以上で入力してください。")
    } else if !remove && password.len() > 72 {
        Some("パスワードは72バイト以内で入力してください。")
    } else if !remove && *password != edit.confirm.text {
        Some("パスワードが一致しません。")
    } else {
        None
    };
    let lang = state.settings.lang();
    if let Some(error) = error {
        state.remote_settings.password_editor.error = Some(tr(lang, error).into());
        return;
    }
    let sent = state.settings_online()
        && state.settings_target_server_id().is_some_and(|id| {
            send_host_command(
                state,
                crate::bridge::BridgeCommand::SetHostDaemonPassword {
                    server_id: id.to_owned(),
                    password: (!remove).then(|| password.clone()),
                    current_password: needs_current.then(|| edit.current.text.clone()),
                },
            )
        });
    let edit = &mut state.remote_settings.password_editor;
    edit.saving = sent;
    edit.error = (!sent).then(|| tr(lang, "ホストが利用できません").into());
}

fn tailscale_hint(status: &TailscaleStatus, lang: Lang) -> String {
    match status.state {
        TailscaleState::Unavailable => tr(lang, "このホストで Tailscale が動作していません").into(),
        TailscaleState::Waiting => {
            tr(lang, "このホストで Tailscale が起動するのを待っています").into()
        }
        _ if status.main_is_socket == Some(true) => {
            tr(lang, "オフ。このホストはローカルソケットで待ち受けています").into()
        }
        _ if status.locked_by == Some(TailscaleLockedBy::Launch) => {
            tr(lang, "このホストを起動するコマンドで制御されています").into()
        }
        _ if status.locked_by == Some(TailscaleLockedBy::Main) => tr(
            lang,
            "常にオン。このホストはすでに Tailscale からの接続を受け付けています",
        )
        .into(),
        state => {
            let label = if state == TailscaleState::On {
                tr(lang, "オン")
            } else {
                tr(lang, "オフ")
            };
            format!(
                "{label} · {}",
                tr(lang, "tailnet 経由で直接接続、アドレスを入力")
            )
        }
    }
}

fn ways_to_connect(state: &State, in_setup: bool, t: &Theme) -> El {
    let lang = state.settings.lang();
    let settings = &state.remote_settings;
    let devices = &settings.devices;
    let status = devices.tailscale.as_ref();
    let enabled =
        status.is_some_and(|s| matches!(s.state, TailscaleState::On | TailscaleState::Waiting));
    let disabled = !state.settings_online()
        || devices.saving
        || status.is_none_or(|s| s.state == TailscaleState::Unavailable || s.locked_by.is_some());
    let refresh = tr(lang, "更新");
    let controls = row()
        .center_y()
        .gap(12.0)
        .child(action_button(
            "devices-refresh",
            refresh,
            refresh,
            state.settings_online() && !devices.saving,
            t.surface3,
            t.foreground,
            |s, _| s.fetch_host_devices(),
        ))
        .child(switch(
            "devices-tailscale",
            tr(lang, "Tailscale"),
            enabled,
            disabled,
            t,
            move |s| s.set_host_tailscale(!enabled, None),
        ));
    let mut rows = vec![
        setting_row(
            tr(lang, "Tailscale"),
            status.map(|s| tailscale_hint(s, lang)),
            Some(controls),
            t,
        )
        .key("devices-tailscale-row"),
    ];
    if let Some(address) = status
        .filter(|s| s.state == TailscaleState::On)
        .and_then(|s| s.address.as_option())
    {
        rows.push(copy_row("devices-tailscale-address", address, lang, t));
    }
    for (key, error) in [
        ("devices-status-error", &devices.status_error),
        ("devices-change-error", &devices.change_error),
    ] {
        if let Some(error) = error {
            rows.push(message_row(
                key.into(),
                error.clone(),
                t.status_danger,
                true,
            ));
        }
    }
    if in_setup {
        rows.insert(0, relay_row(lang, t));
        return card("devices-ways-card", rows, t);
    }
    let relay = state.host_config_bool("/relay/enabled");
    let label = tr(lang, "リレー");
    rows.push(
        setting_row(
            label,
            None,
            Some(switch(
                "devices-relay",
                label,
                relay == Some(true),
                !state.settings_online()
                    || settings.busy
                    || settings.daemon_config_saving
                    || relay.is_none(),
                t,
                move |s| {
                    if relay == Some(true) {
                        s.set_host_daemon_config(json!({"relay":{"enabled": false}}));
                    } else {
                        s.remote_settings.devices.relay_consent = true;
                    }
                },
            )),
            t,
        )
        .key("devices-relay-row"),
    );
    if let Some(error) = &settings.daemon_config_error {
        rows.push(message_row(
            "devices-relay-error".into(),
            error.clone(),
            t.status_danger,
            true,
        ));
    }
    card("devices-ways-card", rows, t)
}

pub(super) fn copy_row(key: &'static str, value: &str, lang: Lang, t: &Theme) -> El {
    let copy = tr(lang, "コピー");
    let value = value.to_owned();
    row()
        .key(format!("{key}-row"))
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .center_y()
        .child(
            text(value.clone())
                .key(key)
                .font(type_scale::code())
                .color(t.foreground)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap()
                .selectable(true),
        )
        .child(action_button(
            format!("{key}-copy"),
            copy,
            copy,
            true,
            t.surface3,
            t.foreground,
            move |_, tx| tx.copy(value.clone()),
        ))
}

pub(super) fn qr_tile(state: &State, url: Option<&str>, t: &Theme) -> El {
    if let Some((side, pixels)) = state.remote_settings.pairing_qr.image(url) {
        el().key("devices-pair-qr")
            .size(224., 224.)
            .padding(12.)
            .radius(8.)
            .border(1., t.border)
            .fill(Color::WHITE)
            .center()
            .child(el().size(side, side).pixels(&pixels))
    } else {
        text(tr(state.settings.lang(), "QRコードを表示できません。"))
            .font(type_scale::sm())
            .color(t.foreground_muted)
    }
}

/// The link that pairs a device over the relay (upstream `PairDeviceSection`). In setup it can be
/// put away again.
fn pairing(state: &State, in_setup: bool, t: &Theme) -> El {
    let lang = state.settings.lang();
    let devices = &state.remote_settings.devices;
    let note = |key: &str, message: String, color: Color| {
        message_row(key.into(), message, color, color == t.status_danger)
    };
    if let Some(error) = &devices.pairing_error {
        let label = tr(lang, "再試行");
        let retry = action_button(
            "devices-pair-retry",
            label,
            label,
            state.settings_online(),
            t.surface3,
            t.foreground,
            |state: &mut State, _| state.fetch_host_devices(),
        );
        return col()
            .w_full()
            .child(note("devices-pair-error", error.clone(), t.status_danger))
            .child(row().w_full().px(16.0).pb(16.0).child(retry));
    }
    let offer = match &devices.pairing {
        Some(offer) if offer.relay_enabled => offer,
        None if !devices.unsupported => {
            let loading = tr(lang, "読み込み中…").into();
            return note("devices-pair-hint", loading, t.foreground_muted);
        }
        // Off, or a host that cannot tell.
        _ => return relay_consent(state, in_setup, t),
    };
    let url = offer.url.trim();
    if url.is_empty() {
        let message = tr(lang, "ペアリングオファーが利用できません。").into();
        return note("devices-pair-hint", message, t.foreground_muted);
    }
    let intro = tr(
        lang,
        "スマートフォンのPaseoでこのQRコードをスキャンするか、下のリンクをコピーしてください。",
    );
    let protected = state.remote_settings.password_configured == Some(true);
    let security = if protected {
        note(
            "devices-pair-protected",
            tr(lang, "パスワードが必要です。このコードをスキャンしたデバイスはこのホストのパスワードを入力します。").into(),
            t.foreground_muted,
        )
    } else {
        note(
            "devices-pair-security",
            tr(lang, "ペアリングリンクはパスワードと同様に扱ってください。リンクを知っている人は誰でもこのデーモンにアクセスできます。").into(),
            t.status_warning,
        )
    };
    let set_password = (!protected && state.can_set_password()).then(|| {
        let label = tr(lang, "パスワードを設定");
        row().w_full().px(16.0).pb(16.0).child(action_button(
            "devices-pair-password",
            label,
            label,
            true,
            t.surface3,
            t.foreground,
            |s: &mut State, tx| {
                s.remote_settings.password_editor = PasswordEditor::opened();
                tx.scroll_center("devices-password");
            },
        ))
    });
    col()
        .w_full()
        .child(note("devices-pair-intro", intro.into(), t.foreground_muted))
        .child(row().w_full().center().child(qr_tile(state, Some(url), t)))
        .child(copy_row("devices-pair-url", url, lang, t))
        .child(security)
        .children(set_password)
}

/// What the relay is, and how to do without it, before it is turned on (upstream `RelayConsent`).
fn relay_consent(state: &State, in_setup: bool, t: &Theme) -> El {
    let lang = state.settings.lang();
    let settings = &state.remote_settings;
    let not_now = in_setup.then(|| {
        not_now_button("devices-relay-later", lang, t, |state| {
            state.onboarding_setup.shows_pairing = false;
        })
    });
    let error = settings.daemon_config_error.as_ref();
    let label = if settings.daemon_config_saving {
        "有効化中..."
    } else if error.is_some() {
        "再試行"
    } else {
        "リレーを有効にする"
    };
    let actions = row()
        .w_full()
        .gap(8.0)
        .children(not_now)
        .children(enable_button("devices-relay-enable", label, state, t));
    consent_text(state, t)
        .children(error.map(|error| {
            text(error.clone())
                .w_full()
                .wrap()
                .font(type_scale::sm())
                .color(t.status_danger)
        }))
        .child(actions)
        .padding(16.0)
}

fn not_now_button(
    key: &'static str,
    lang: Lang,
    t: &Theme,
    press: impl Fn(&mut State) + 'static,
) -> El {
    let label = tr(lang, "今はしない");
    action_button(
        key,
        label,
        label,
        true,
        t.surface3,
        t.foreground,
        move |s, _| press(s),
    )
}

/// None on a host whose relay cannot be turned on from here.
fn enable_button(key: &'static str, label: &'static str, state: &State, t: &Theme) -> Option<El> {
    let settings = &state.remote_settings;
    let label = tr(state.settings.lang(), label);
    state.can_configure_relay().then(|| {
        action_button(
            key,
            label,
            label,
            !settings.busy && !settings.daemon_config_saving,
            t.accent,
            t.accent_foreground,
            |state: &mut State, _| state.enable_relay(),
        )
    })
}

fn consent_text(state: &State, t: &Theme) -> El {
    let lang = state.settings.lang();
    let line = |line: &'static str| {
        text(tr(lang, line))
            .w_full()
            .wrap()
            .font(type_scale::base())
            .color(t.foreground_muted)
    };
    let badge = el()
        .size(48.0, 48.0)
        .radius(24.0)
        .fill(t.surface2)
        .border(1.0, t.border)
        .center()
        .child(icon(&icons::SHIELD_CHECK, 20.0).color(t.accent_bright));
    let outdated = (!state.can_configure_relay()).then(|| {
        line("Paseo Desktop からリレーを有効にするにはホストを更新してください。")
            .key("devices-relay-outdated")
            .color(t.status_warning)
    });
    let direct = row()
        .w_full()
        .gap(8.0)
        .child(icon(icons::named("network"), 14.0).color(t.foreground_muted))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(8.0)
                .items_start()
                .child(
                    line("リレーを使わない場合は、TCP、Tailscale、または別の VPN で直接接続してください。QR コードは作成されません。")
                        .font(type_scale::sm()),
                )
                .child(docs_link(
                    "devices-tailscale-docs",
                    tr(lang, "Tailscale を設定"),
                    tr(lang, "Tailscale で接続する方法を読む"),
                    "https://paseo.sh/docs/connectivity#tailscale",
                    t,
                )),
        );
    col()
        .key("devices-relay-consent")
        .w_full()
        .gap(12.0)
        .items_start()
        .child(badge)
        .child(
            line("リレーを有効にしますか？")
                .font(type_scale::base_medium())
                .color(t.foreground),
        )
        .child(line(
            "リレーを使うと、このデバイスからどこでも接続できます。ペアリング通信はエンドツーエンドで暗号化されます。",
        ))
        .child(docs_link(
            "devices-relay-docs",
            tr(lang, "リレーの仕組み"),
            tr(lang, "Paseo リレーの仕組みを読む"),
            "https://paseo.sh/docs/security",
            t,
        ))
        .children(outdated)
        .child(direct)
}

/// Asks the same when the switch turns the relay on.
fn consent_dialog(state: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    let lang = state.settings.lang();
    let dismiss = |state: &mut State| state.remote_settings.devices.relay_consent = false;
    let actions = row()
        .gap(8.0)
        .child(not_now_button("devices-consent-later", lang, t, dismiss))
        .children(enable_button(
            "devices-consent-enable",
            "リレーを有効にする",
            state,
            t,
        ));
    Dialog::new(
        "devices-consent-dialog",
        tr(lang, "リレーを有効にしますか？"),
    )
    .open(true)
    .width(480.0)
    .fit()
    .header(false)
    .child(consent_text(state, t).key("devices-consent").padding(20.0))
    .footer(actions)
    .on_close(dismiss)
    .build(kit, layer);
}

/// What a client may do on the host, in a word: everything, only reading, or how many scopes.
fn scope_summary(permissions: &[DaemonPermission], lang: Lang) -> String {
    let unique = |i: &usize| !permissions[..*i].contains(&permissions[*i]);
    let count = (0..permissions.len()).filter(unique).count();
    let read_only = permissions.iter().all(|permission| {
        matches!(
            permission,
            DaemonPermission::DaemonRead | DaemonPermission::WorkspaceRead
        )
    });
    match count {
        0 => tr(lang, "なし").into(),
        n if n >= DaemonPermission::ALL.len() => tr(lang, "フルアクセス").into(),
        _ if read_only => tr(lang, "読み取り専用").into(),
        1 => tr(lang, "1 スコープ").into(),
        n => trf(lang, "{0} スコープ", &[&n.to_string()]),
    }
}

pub(super) fn client_row(session: &DaemonSessionSummary, lang: Lang, now: i64, t: &Theme) -> El {
    let transport = match session.transport {
        DaemonSessionTransport::LocalIpc | DaemonSessionTransport::Local => tr(lang, "ローカル"),
        DaemonSessionTransport::Direct => tr(lang, "ダイレクト"),
        DaemonSessionTransport::Tailscale => tr(lang, "Tailscale"),
        DaemonSessionTransport::Relay => tr(lang, "リレー"),
        DaemonSessionTransport::Hub => tr(lang, "Hub"),
        DaemonSessionTransport::Via => tr(lang, "ホスト経由"),
    };
    let client = match session.client_type {
        ClientType::Mobile => tr(lang, "モバイル"),
        ClientType::Browser => tr(lang, "Web"),
        ClientType::Cli => tr(lang, "CLI"),
        ClientType::Mcp => tr(lang, "MCP"),
        ClientType::Hub => tr(lang, "Hub"),
    };
    let fallback = match session.app_kind.as_value().map(String::as_str) {
        Some("desktop") => tr(lang, "デスクトップ"),
        Some("mobile") => tr(lang, "モバイル"),
        Some("web") => tr(lang, "Web"),
        Some("hub") => tr(lang, "Hub"),
        Some("cli") => tr(lang, "CLI"),
        Some("mcp") => tr(lang, "MCP"),
        Some("plugin") => tr(lang, "プラグイン"),
        Some("daemon") => tr(lang, "ホスト"),
        _ => match session.platform.0.as_deref() {
            Some("macos" | "linux" | "windows") => tr(lang, "デスクトップ"),
            Some("android" | "ios") => tr(lang, "モバイル"),
            Some("web") => tr(lang, "Web"),
            _ => client,
        },
    };
    let name = session
        .name
        .0
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or(fallback);
    let connected = crate::sidebar_model::iso_millis(&session.connected_at)
        .map(|at| crate::locale_time::format_prompt_timestamp(at, now))
        .unwrap_or_else(|| session.connected_at.clone());
    let time = format!("{} {connected}", tr(lang, "接続時間"));
    let details = [
        (session.socket_count == 0).then(|| tr(lang, "再接続中")),
        Some(transport),
        Some(client),
        session.app_version.0.as_deref(),
        session.remote_ip.as_value().map(String::as_str),
        Some(&time),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let pill = |label: String, ink| {
        text(label)
            .font(type_scale::sm())
            .color(ink)
            .px(8.0)
            .py(4.0)
            .radius(8.0)
            .fill(t.surface3)
    };
    let badges =
        row()
            .gap(6.0)
            .center_y()
            .children(session.is_current_session.then(|| {
                pill(tr(lang, "このデバイス").into(), t.foreground).key("devices-current")
            }))
            // One that is reconnecting may do nothing for now.
            .children((session.socket_count > 0).then(|| {
                let scopes = session
                    .permissions
                    .iter()
                    .filter_map(|permission| serde_json::to_value(permission).ok())
                    .filter_map(|permission| permission.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
                    .join(", ");
                let pill = pill(
                    scope_summary(&session.permissions, lang),
                    t.foreground_muted,
                )
                .key(format!("devices-scopes-{}", session.session_id));
                if scopes.is_empty() {
                    pill
                } else {
                    pill.help(scopes)
                }
            }));
    setting_row(name, Some(details), Some(badges), t)
        .key(format!("devices-client-{}", session.session_id))
}

pub(in crate::view) fn confirm_dialog(
    state: &State,
    enabled: bool,
    t: &Theme,
    kit: &Kit,
    layer: &mut Vec<El>,
) {
    let lang = state.settings.lang();
    let title = tr(lang, "Tailscale をオフにしますか？");
    let cancel = tr(lang, "キャンセル");
    let confirm = tr(lang, "オフにする");
    let dismiss = |s: &mut State| s.remote_settings.devices.confirm = None;
    let actions = row()
        .gap(8.0)
        .child(action_button(
            "devices-cancel",
            cancel,
            cancel,
            true,
            t.surface3,
            t.foreground,
            move |s, _| dismiss(s),
        ))
        .child(action_button(
            "devices-confirm",
            confirm,
            confirm,
            state.settings_online(),
            t.destructive,
            Color::WHITE,
            move |s, _| {
                dismiss(s);
                s.set_host_tailscale(enabled, Some(true));
            },
        ));
    let message = tr(
        lang,
        "このデバイスは Tailscale 経由で接続しているため、ホストとの接続が切れます。",
    );
    Dialog::new("devices-confirm-dialog", title)
        .open(true)
        .width(460.0)
        .fit()
        .header(false)
        .child(
            col()
                .w_full()
                .padding(20.0)
                .gap(12.0)
                .child(
                    text(title)
                        .w_full()
                        .wrap()
                        .font(type_scale::xl())
                        .color(t.foreground),
                )
                .child(
                    text(message)
                        .w_full()
                        .wrap()
                        .font(type_scale::base())
                        .color(t.foreground_muted),
                ),
        )
        .footer(actions)
        .on_close(dismiss)
        .build(kit, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::BridgeCommand;
    use crate::state::{DevicePart, Page, ServerInfoView};
    use std::sync::mpsc;

    fn status(value: &str) -> TailscaleStatus {
        serde_json::from_value(json!({"state":value,"address":"100.90.0.2:6767","ip":"100.90.0.2"}))
            .unwrap()
    }

    fn devices() -> (rune::Runtime<State>, mpsc::Receiver<BridgeCommand>) {
        let (tx, rx) = mpsc::channel();
        let mut s = State::default();
        s.page = Page::Settings;
        s.settings_section = SettingsSection::Devices;
        s.live_mode = true;
        s.bridge_commands = Some(tx);
        s.server_info = Some(ServerInfoView {
            current_account: None,
            machine_kind: None,
            server_id: "host".into(),
            hostname: None,
            desktop_managed: false,
            version: None,
            features: Default::default(),
        });
        s.remote_settings
            .apply_config(json!({"relay":{"enabled":true}}));
        s.remote_settings.devices.tailscale = Some(status("on"));
        let mut rt =
            rune::Runtime::new(s, crate::view, (1280.0, 1200.0), rune::Env::new(true, 1.0));
        rt.frame(0.);
        (rt, rx)
    }

    fn shows(rt: &rune::Runtime<State>, needle: &str) -> bool {
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref().is_some_and(|v| v.contains(needle)))
    }

    #[test]
    fn tailscale_states_and_locks() {
        let (mut rt, _) = devices();
        for (state, lock, socket, hint, disabled) in [
            (
                "unavailable",
                None,
                None,
                "このホストで Tailscale が動作していません",
                true,
            ),
            (
                "waiting",
                None,
                None,
                "このホストで Tailscale が起動するのを待っています",
                false,
            ),
            ("off", None, None, "オフ ·", false),
            ("on", None, None, "オン ·", false),
            ("on", Some(TailscaleLockedBy::Main), None, "常にオン", true),
            (
                "off",
                Some(TailscaleLockedBy::Launch),
                None,
                "このホストを起動するコマンド",
                true,
            ),
            ("off", None, Some(true), "ローカルソケット", false),
        ] {
            rt.update(|s, _| {
                let mut info = status(state);
                info.locked_by = lock;
                info.main_is_socket = socket;
                s.remote_settings.devices.tailscale = Some(info);
            });
            rt.frame(0.);
            assert!(shows(&rt, hint), "{hint}");
            assert_eq!(
                rt.find("devices-tailscale-address").is_some(),
                state == "on"
            );
            if state == "on" {
                assert!(shows(&rt, "100.90.0.2:6767"));
            }
            assert!(
                rt.accessibility_tree()
                    .nodes
                    .iter()
                    .any(|(_, n)| n.author_id() == Some("devices-tailscale")
                        && n.is_disabled() == disabled)
            );
        }
    }

    #[test]
    fn tailscale_confirm_resends_only_on_confirmation() {
        let (mut rt, rx) = devices();
        let command = |confirmed| BridgeCommand::SetHostTailscale {
            server_id: "host".into(),
            enabled: false,
            confirmed,
        };
        rt.click("devices-tailscale");
        assert_eq!(rx.try_recv().unwrap(), command(None));
        rt.update(|s, _| {
            s.apply_device_part(
                "host".into(),
                DevicePart::Changed(
                    false,
                    Ok(paseo_protocol::DaemonTailscaleSetResponsePayload {
                        request_id: "test".into(),
                        confirmation_required: true,
                        tailscale: status("on"),
                        extra_listeners: vec![],
                    }),
                ),
            )
        });
        rt.frame(0.);
        assert!(shows(&rt, "ホストとの接続が切れます"));
        assert!(rx.try_recv().is_err());
        rt.click("devices-confirm");
        assert_eq!(rx.try_recv().unwrap(), command(Some(true)));
    }

    #[test]
    fn refresh_and_relay_target_the_selected_host() {
        let (mut rt, rx) = devices();
        rt.click("devices-refresh");
        assert_eq!(
            rx.try_recv().unwrap(),
            BridgeCommand::FetchHostDevices {
                server_id: "host".into()
            }
        );
        rt.click("devices-relay");
        assert_eq!(
            rx.try_recv().unwrap(),
            BridgeCommand::SetHostDaemonConfig {
                server_id: "host".into(),
                patch: json!({"relay":{"enabled":false}})
            }
        );
    }

    #[test]
    fn pairing_copy_disabled_unsupported_and_stale() {
        let (mut rt, _) = devices();
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        let url = "https://example.com/pair#test";
        let offer = |link: &str, relay: bool| {
            DevicePart::Pairing(Ok(Some(
                serde_json::from_value(json!({"requestId":"test","url":link,"relayEnabled":relay}))
                    .unwrap(),
            )))
        };
        rt.update(|s, _| {
            s.apply_device_part("host".into(), offer(url, true));
            s.apply_device_part("old-host".into(), DevicePart::Pairing(Ok(None)));
        });
        rt.frame(0.);
        assert!(!rt.state.remote_settings.devices.unsupported);
        assert!(shows(&rt, url));
        assert!(shows(&rt, "スマートフォンのPaseoでこのQRコード"));
        assert!(rt.find("devices-pair-qr").is_some());
        rt.click("devices-pair-url-copy");
        assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(url));
        for (link, relay) in [(url, false), ("", true)] {
            rt.update(|s, _| s.apply_device_part("host".into(), offer(link, relay)));
            rt.frame(0.);
            let consent = rt.find("devices-relay-consent").is_some();
            assert_eq!(consent, !relay);
            assert!(rt.find("devices-pair-url").is_none());
            assert!(rt.find("devices-pair-qr").is_none());
            assert!(rt.find("devices-pair-intro").is_none());
        }
        rt.update(|s, _| s.apply_device_part("host".into(), DevicePart::Pairing(Ok(None))));
        rt.frame(0.);
        // Nothing to turn on where the host has no relay setting.
        assert!(rt.find("devices-relay-outdated").is_some());
        assert!(rt.find("devices-relay-enable").is_none());
        rt.update(|s, _| offer_relay(s));
        rt.frame(0.);
        assert!(rt.find("devices-relay-outdated").is_none());
        assert!(rt.find("devices-relay-enable").is_some());
    }

    #[test]
    fn a_pairing_link_that_failed_can_be_asked_for_again() {
        let (mut rt, rx) = devices();
        rt.update(|s, _| {
            let failed = DevicePart::Pairing(Err("timed out".into()));
            s.apply_device_part("host".into(), failed);
        });
        rt.frame(0.);
        rt.click("devices-pair-retry");
        let server_id = "host".into();
        let ask = BridgeCommand::FetchHostDevices { server_id };
        assert_eq!(rx.try_recv().unwrap(), ask);
    }

    fn offer_relay(s: &mut State) {
        let info = s.server_info.as_mut().unwrap();
        let features = ["daemonStatusRpc", "relayConfig"];
        info.features.extend(features.map(str::to_owned));
    }

    #[test]
    fn the_relay_explains_itself_before_it_turns_on() {
        let (mut rt, rx) = devices();
        let config = json!({"relay":{"enabled":false}});
        rt.update(|s, _| {
            offer_relay(s);
            s.remote_settings.apply_config(config);
        });
        rt.frame(0.);
        rt.click("devices-relay");
        rt.frame(0.);
        assert!(rx.try_recv().is_err());
        rt.click("devices-consent-later");
        assert!(!rt.state.remote_settings.devices.relay_consent);
        assert!(rx.try_recv().is_err());
        rt.click("devices-relay");
        rt.frame(0.);
        rt.click("devices-consent-enable");
        assert_eq!(
            rx.try_recv().unwrap(),
            BridgeCommand::SetHostDaemonConfig {
                server_id: "host".into(),
                patch: json!({"relay":{"enabled":true}})
            }
        );
        assert!(!rt.state.remote_settings.devices.relay_consent);
    }

    #[test]
    fn the_pairing_link_says_whether_a_password_guards_it() {
        let (mut rt, _) = devices();
        let offer = json!({"requestId":"t","url":"https://example.com/p#1","relayEnabled":true});
        rt.update(|s, _| {
            let offer = serde_json::from_value(offer).unwrap();
            s.apply_device_part("host".into(), DevicePart::Pairing(Ok(Some(offer))));
            s.remote_settings.password_configured = Some(true);
        });
        rt.frame(0.);
        assert!(rt.find("devices-pair-protected").is_some());
        assert!(rt.find("devices-pair-password").is_none());
        rt.update(|s, _| s.remote_settings.password_configured = Some(false));
        rt.frame(0.);
        assert!(rt.find("devices-pair-security").is_some());
        rt.click("devices-pair-password");
        assert!(rt.state.remote_settings.password_editor.open);
    }

    #[test]
    fn password_feature_and_set_validation() {
        let (mut rt, rx) = devices();
        assert!(rt.find("devices-password").is_none());
        rt.update(|s, _| s.remote_settings.password_configured = Some(false));
        rt.frame(0.);
        rt.click("devices-password-edit");
        rt.frame(0.);
        assert!(rt.find("devices-password-current").is_none());
        for (value, confirm, message) in [
            ("short", "short", "8文字以上"),
            ("abcdefgh", "different", "パスワードが一致しません"),
            ("あいうえお".repeat(5).as_str(), "", "72バイト以内"),
            ("abcdefgh", "abcdefgh", ""),
        ] {
            rt.update(|s, _| {
                let edit = &mut s.remote_settings.password_editor;
                edit.new_password = TextEdit::new(value).secure();
                edit.confirm = TextEdit::new(confirm).secure();
            });
            rt.frame(0.);
            rt.click("devices-password-save");
            rt.frame(0.);
            if !message.is_empty() {
                assert!(shows(&rt, message));
                assert!(rx.try_recv().is_err());
            }
        }
        assert!(
            matches!(rx.try_recv(), Ok(BridgeCommand::SetHostDaemonPassword {
            server_id, password:Some(value), current_password:None
        }) if server_id == "host" && value == "abcdefgh")
        );
    }

    #[test]
    fn password_environment_disables_editor() {
        let (mut rt, rx) = devices();
        rt.update(|s, _| {
            s.settings.set_language("en");
            s.remote_settings.password_configured = Some(true);
            s.remote_settings.password_managed_by_env = true;
        });
        rt.frame(0.);
        assert!(shows(&rt, "Set by environment"));
        rt.click("devices-password-edit");
        rt.frame(0.);
        assert!(rt.find("devices-password-current").is_none());
        assert!(rx.try_recv().is_err());
    }

    fn session(current: bool, method: &str) -> DaemonSessionSummary {
        let id = if current { "current" } else { "other" };
        serde_json::from_value(json!({
            "sessionId":id,"principalId":id,"isCurrentSession":current,"name":null,
            "platform":"macos","clientType":"browser","appVersion":"0.21.1",
            "transport":"direct","authMethod":method,"permissions":[],
            "socketCount":1,"connectedAt":"2026-12-10T12:00:00Z"
        }))
        .unwrap()
    }

    #[test]
    fn a_client_says_what_it_may_do() {
        let all = DaemonPermission::ALL;
        let read = [
            DaemonPermission::DaemonRead,
            DaemonPermission::WorkspaceRead,
        ];
        for (permissions, expected) in [
            (&all[..], "Full access"),
            (&read, "Read-only"),
            (&[read[0], read[0]], "Read-only"),
            (&[DaemonPermission::WorkspaceWrite], "1 scope"),
            (&[read[0], DaemonPermission::WorkspaceWrite], "2 scopes"),
            (&[], "None"),
        ] {
            assert_eq!(scope_summary(permissions, Lang::En), expected);
        }
        let (mut rt, _rx) = devices();
        rt.update(|s, _| {
            let mut away = session(false, "password");
            away.socket_count = 0;
            s.remote_settings.devices.clients = vec![away, session(true, "password")];
        });
        rt.frame(0.);
        assert!(rt.find("devices-scopes-current").is_some());
        assert!(rt.find("devices-scopes-other").is_none());
    }

    #[test]
    fn password_local_credential_change_and_confirmed_removal() {
        for remove in [false, true] {
            let (mut rt, rx) = devices();
            rt.update(|s, _| {
                s.settings.set_language("en");
                s.remote_settings.password_configured = Some(true);
                s.remote_settings.devices.clients = vec![
                    session(false, "password"),
                    session(true, "local_credential"),
                ];
            });
            rt.frame(0.);
            rt.click("devices-password-edit");
            rt.frame(0.);
            assert!(rt.find("devices-password-current").is_none());
            if remove {
                rt.click("devices-password-remove");
                rt.frame(0.);
                assert!(shows(&rt, "Anyone with a pairing link or network access"));
                assert!(rx.try_recv().is_err());
                rt.click("devices-password-cancel");
                rt.frame(0.);
                assert!(rt.find("devices-password-new").is_some());
                rt.click("devices-password-remove");
                rt.frame(0.);
                assert!(rx.try_recv().is_err());
                rt.click("devices-password-confirm-remove");
            } else {
                rt.update(|s, _| {
                    let edit = &mut s.remote_settings.password_editor;
                    edit.new_password = TextEdit::new("abcdefgh").secure();
                    edit.confirm = TextEdit::new("abcdefgh").secure();
                });
                rt.frame(0.);
                rt.click("devices-password-save");
            }
            assert_eq!(
                rx.try_recv().unwrap(),
                BridgeCommand::SetHostDaemonPassword {
                    server_id: "host".into(),
                    password: (!remove).then(|| "abcdefgh".to_owned()),
                    current_password: None,
                }
            );
        }
    }

    #[test]
    fn password_remove_requires_current() {
        let (mut rt, rx) = devices();
        rt.update(|s, _| {
            s.remote_settings.password_configured = Some(true);
            s.remote_settings.devices.clients = vec![
                session(false, "local_credential"),
                session(true, "password"),
            ];
        });
        rt.frame(0.);
        rt.click("devices-password-edit");
        rt.frame(0.);
        rt.click("devices-password-remove");
        rt.frame(0.);
        assert!(shows(&rt, "現在のパスワードを入力してください。"));
        assert!(rx.try_recv().is_err());
        rt.update(|s, _| {
            s.remote_settings.password_editor.current = TextEdit::new("existing").secure()
        });
        rt.frame(0.);
        rt.click("devices-password-remove");
        assert!(
            matches!(rx.try_recv(), Ok(BridgeCommand::SetHostDaemonPassword {
            server_id, password:None, current_password:Some(value)
        }) if server_id == "host" && value == "existing")
        );
    }

    #[test]
    fn english_devices_and_current_session_badge() {
        let (mut rt, _) = devices();
        rt.update(|s, _| {
            s.settings.set_language("en");
            let session = |id: &str, name: Option<&str>, count: u64| {
                serde_json::from_value(json!({
                    "sessionId":id,"principalId":id,"isCurrentSession":id=="a","name":name,
                    "platform":"macos","clientType":"browser","appVersion":"0.20.3",
                    "transport":"direct","remoteIp":"192.0.2.10","permissions":[],
                    "socketCount":count,"connectedAt":"2026-12-10T12:00:00Z"
                }))
                .unwrap()
            };
            s.remote_settings.devices.clients =
                vec![session("a", Some("Studio"), 1), session("b", None, 0)];
        });
        rt.frame(0.);
        for key in ["devices-client-a", "devices-client-b", "devices-current"] {
            assert!(rt.find(key).is_some(), "{key}");
        }
        for label in [
            "Ways to connect",
            "Relay",
            "Pair a device",
            "Devices",
            "Studio",
            "This device",
            "Direct",
            "Web",
            "0.20.3",
            "192.0.2.10",
            "Connected",
            "Desktop",
            "Reconnecting",
        ] {
            assert!(shows(&rt, label), "{label}");
        }
    }
}
