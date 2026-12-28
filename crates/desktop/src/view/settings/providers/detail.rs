use super::*;
use crate::bridge::BridgeCommand;
use crate::state::{request_provider_report, send_host_command};
use crate::view::{ScrollBarExt, action_button};
use rune_kit::{Dialog, Kit, TextInput};
use serde_json::{Value, json};

fn send(state: &mut State, command: BridgeCommand) {
    let lang = state.settings.lang();
    if state.settings_target_server_id().is_none() || !state.settings_online() {
        state.provider_settings.error = Some(tr(lang, "ホストが利用できません").into());
        return;
    }
    if state.provider_settings.busy {
        return;
    }
    let sent = send_host_command(state, command);
    state.provider_settings.busy = sent;
    state.provider_settings.error = (!sent).then(|| tr(lang, "ホストが利用できません").into());
}

fn patch(state: &mut State, value: Value) {
    let server_id = state
        .settings_target_server_id()
        .unwrap_or_default()
        .to_owned();
    let patch = serde_json::from_value(value).expect("provider patch");
    send(
        state,
        BridgeCommand::PatchHostProviders { server_id, patch },
    );
}

fn update(state: &mut State, fields: Value) {
    if let Some(id) = state.provider_settings.selected.clone() {
        patch(state, json!({"providers":{(id):fields}}));
    }
}

pub(super) fn render(
    state: &State,
    p: &HostProviderView,
    t: &Theme,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let lang = state.settings.lang();
    let settings = &state.provider_settings;
    let feature = |name: &str| state.settings_supports(name);
    let config = settings.config.as_ref().and_then(|all| all.get(&p.id));
    let enabled = p.enabled.unwrap_or(true);
    let mut summary_rows = vec![
        provider_row(state, lang, p, t),
        setting_row(
            tr(lang, "有効"),
            None,
            Some(switch(
                "provider-enabled",
                tr(lang, "有効"),
                enabled,
                settings.busy,
                t,
                move |s| update(s, json!({"enabled":!enabled})),
            )),
            t,
        ),
    ];
    if let Some(extends) = config
        .and_then(|c| c["extends"].as_str())
        .filter(|s| !s.is_empty())
    {
        summary_rows.push(setting_row(
            tr(lang, "継承元"),
            Some(extends.to_owned()),
            None,
            t,
        ));
    }
    if let Some(cmd) = config.and_then(|c| c["command"].as_array()) {
        let joined = cmd
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            summary_rows.push(setting_row(tr(lang, "コマンド"), Some(joined), None, t));
        }
    }
    let mut body = page("provider-detail", &p.label, p.description.as_deref(), t)
        .gap(12.0)
        .child(row().w_full().child(action_button(
            "provider-back",
            tr(lang, "← プロバイダー"),
            tr(lang, "プロバイダーに戻る"),
            true,
            t.surface1,
            t.foreground,
            |s, _| s.provider_settings.select(None),
        )))
        .children(
            settings
                .error
                .as_ref()
                .map(|e| message_row("provider-error".into(), e.clone(), t.status_danger, true)),
        )
        .child(card("provider-summary", summary_rows, t))
        .children(account::render(state, p, t, kit, layer));

    let mut lists_models = false;
    if enabled
        && !matches!(
            p.status.as_str(),
            "unavailable" | "not-installed" | "notInstalled"
        )
        && settings.config.is_some()
    {
        let overrides = config.unwrap_or(&Value::Null);
        let additional = configured_models(state, "additionalModels");
        lists_models = p.status != "error";
        if lists_models {
            let curating = feature("providerShownModels");
            body = body.child(discovered(state, p, overrides, curating, t));
        }
        body = body.child(custom(state, p, additional, t, kit));
    }
    body = body.child(troubleshooting(state, p, !lists_models, t));
    report_dialog(state, t, kit, layer);
    if feature("providerRemoval")
        && p.source.as_deref() == Some("custom")
        && config.is_some_and(|c| {
            c["extends"].as_str().is_some_and(|v| !v.is_empty())
                || matches!(p.id.as_str(), "fx" | "goose" | "hermes" | "hoplite")
        })
    {
        if settings.confirm_remove {
            confirm(lang, &p.label, t, kit, layer);
        }
        body = body.child(row().justify_end().child(action_button(
            "provider-remove",
            tr(lang, "プロバイダーを削除"),
            tr(lang, "プロバイダーを削除"),
            !settings.busy,
            t.destructive,
            Color::WHITE,
            |s, _| s.provider_settings.confirm_remove = true,
        )));
    }
    body
}

/// Asks the provider again for its status and models.
fn refresh_button(state: &State, p: &HostProviderView, t: &Theme) -> El {
    let lang = state.settings.lang();
    let busy = state.provider_settings.busy || p.status == "loading";
    let label = if busy {
        tr(lang, "更新中...")
    } else {
        tr(lang, "再読み込み")
    };
    action_button(
        "provider-refresh",
        label,
        label,
        !busy,
        t.surface3,
        t.foreground,
        |s, _| {
            let server_id = s.settings_target_server_id().unwrap_or_default().to_owned();
            if let Some(provider) = s.provider_settings.selected.clone() {
                send(
                    s,
                    BridgeCommand::RefreshHostProvider {
                        server_id,
                        provider,
                    },
                );
            }
        },
    )
}

/// Upstream `useCheckedLabel`: nothing before the provider's first answer.
fn checked_label(state: &State, p: &HostProviderView) -> Option<String> {
    let lang = state.settings.lang();
    let time = crate::agent_usage::ago(p.checked_at.as_deref()?, state.access_now_ms(), lang)?;
    Some(trf(lang, "確認: {0}", &[&time]))
}

/// `refresh` is set when no model list carries the button.
fn troubleshooting(state: &State, p: &HostProviderView, refresh: bool, t: &Theme) -> El {
    let lang = state.settings.lang();
    let link = |key: &str, title: &'static str, mark: &'static rune::Icon| {
        setting_row(
            title,
            None,
            Some(icon(mark, metrics::ICON_MD).color(t.foreground_muted)),
            t,
        )
        .key(key)
        .role("button")
        .label(title)
        .focusable(true)
        .hover_fill(t.interaction_highlight)
    };
    let mut rows = vec![];
    if refresh {
        rows.push(setting_row(
            tr(lang, "プロバイダーの状態"),
            checked_label(state, p),
            Some(refresh_button(state, p, t)),
            t,
        ));
    }
    let report = tr(lang, "診断レポート");
    rows.push(
        link("provider-diagnostic-report", report, &icons::CHEVRON_RIGHT)
            .on_press(request_provider_report),
    );
    if let Some(url) = p.docs_url.clone().filter(|url| !url.is_empty()) {
        let docs = tr(lang, "公式ドキュメント");
        rows.push(link("provider-docs", docs, &icons::EXTERNAL_LINK).on_press(
            move |s: &mut State| {
                crate::sidebar_actions::open_sidebar_link(s, &url, crate::editors::open_url);
            },
        ));
    }
    section(
        "provider-troubleshooting",
        tr(lang, "トラブルシューティング"),
        t,
    )
    .mt(12.0)
    .child(card("provider-troubleshooting-card", rows, t))
}

/// Upstream `DiagnosticSheet`. An earlier report stays while it runs again.
fn report_dialog(state: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    let lang = state.settings.lang();
    let Some(report) = &state.provider_settings.report else {
        return;
    };
    let running = report.request_id.is_some();
    let content = if let Some(report) = &report.text {
        col()
            .key("provider-report")
            .w_full()
            .max_h(480.0)
            .scroll(ScrollSpec::default())
            .child(
                text(report.clone())
                    .key("provider-report-text")
                    .w_full()
                    .wrap()
                    .selectable(true)
                    .font(type_scale::code())
                    .color(t.foreground),
            )
            .with_scroll_bar(t)
    } else {
        let label = tr(lang, "診断を実行しています...");
        row()
            .key("provider-report-running")
            .role("status")
            .label(label)
            .w_full()
            .center_y()
            .gap(8.0)
            .child(crate::view::session::history_spinner(
                "provider-report-spinner".into(),
                label,
                t,
            ))
            .child(
                text(label)
                    .font(type_scale::base())
                    .color(t.foreground_muted),
            )
    };
    let title = tr(lang, "診断レポート");
    let again = if running {
        tr(lang, "診断を実行しています...")
    } else {
        tr(lang, "再実行")
    };
    let actions = row()
        .gap(8.0)
        .child(action_button(
            "provider-report-again",
            again,
            again,
            !running,
            t.surface3,
            t.foreground,
            |s, _| request_provider_report(s),
        ))
        .child(action_button(
            "provider-report-copy",
            tr(lang, "レポートをコピー"),
            tr(lang, "レポートをコピー"),
            report.text.is_some(),
            t.surface3,
            t.foreground,
            move |s, tx| {
                let report = s.provider_settings.report.as_ref();
                if let Some(report) = report.and_then(|report| report.text.clone()) {
                    tx.copy(report);
                    crate::sidebar_archive::toast(s, tr(lang, "レポートをコピーしました"));
                }
            },
        ))
        .child(action_button(
            "provider-report-close",
            tr(lang, "閉じる"),
            tr(lang, "閉じる"),
            true,
            t.surface3,
            t.foreground,
            |s, _| s.provider_settings.report = None,
        ));
    Dialog::new("provider-report-dialog", title)
        .open(true)
        .width(620.0)
        .fit()
        .child(col().w_full().padding(16.0).child(content))
        .footer(actions)
        .on_close(|s: &mut State| s.provider_settings.report = None)
        .build(kit, layer);
}

fn configured_models(state: &State, key: &str) -> Vec<Value> {
    let settings = &state.provider_settings;
    settings
        .selected
        .as_ref()
        .and_then(|id| settings.config.as_ref()?[id][key].as_array())
        .cloned()
        .unwrap_or_default()
}

/// Upstream `discoveredList`: a provider can report hundreds of models, and the rest of the page
/// stays in reach.
const DISCOVERED_MAX_HEIGHT: f32 = 320.0;

fn discovered(
    state: &State,
    p: &HostProviderView,
    config: &Value,
    curating: bool,
    t: &Theme,
) -> El {
    let lang = state.settings.lang();
    let busy = state.provider_settings.busy;
    let shown = config["shownModels"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let hint = if shown.is_empty() {
        tr(lang, "すべてのモデルを表示").into()
    } else {
        tr(lang, "選択したモデルを優先して表示").into()
    };
    let count = (!p.models.is_empty()).then(|| p.models.len().to_string());
    let facts = [count, checked_label(state, p)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let mut trailing = row()
        .center_y()
        .gap(8.0)
        .child(
            text(facts)
                .key("provider-models-checked")
                .font(type_scale::sm())
                .color(t.foreground_muted),
        )
        .child(refresh_button(state, p, t));
    let curating = curating && !p.models.is_empty();
    if curating {
        trailing.push_child(action_button(
            "provider-reset",
            tr(lang, "リセット"),
            tr(lang, "すべてのモデルを表示"),
            !busy && !shown.is_empty(),
            t.surface3,
            t.foreground,
            |s, _| update(s, json!({"shownModels":[]})),
        ));
    }
    let hint = curating.then_some(hint);
    let header = setting_row(tr(lang, "モデル"), hint, Some(trailing), t);
    if p.models.is_empty() {
        let message = if p.status == "loading" {
            tr(lang, "モデルを読み込んでいます...")
        } else {
            tr(lang, "モデルが見つかりません")
        };
        let empty = value_text("provider-models-empty", message, t);
        let empty = row().w_full().padding(16.0).child(empty);
        return card("provider-models", vec![header, empty], t);
    }
    let mut list = col()
        .key("provider-discovered-models")
        .w_full()
        .max_h(DISCOVERED_MAX_HEIGHT)
        .scroll(ScrollSpec::default());
    for (index, (id, label)) in p.models.iter().enumerate() {
        let checked = shown.iter().any(|v| v == id);
        let model_id = id.clone();
        let mut line = setting_row(
            label,
            Some(id.clone()),
            curating.then(|| {
                switch(
                    format!("show-model-{id}"),
                    label.clone(),
                    checked,
                    busy,
                    t,
                    move |s| {
                        let mut next = configured_models(s, "shownModels");
                        if checked {
                            next.retain(|v| v != &model_id);
                        } else {
                            next.push(json!(model_id));
                        }
                        update(s, json!({"shownModels":next}));
                    },
                )
            }),
            t,
        );
        if index > 0 {
            line = line.border_sides([1.0, 0.0, 0.0, 0.0], t.border);
        }
        list.push_child(line);
    }
    card("provider-models", vec![header, list.with_scroll_bar(t)], t)
}

fn custom(state: &State, p: &HostProviderView, models: Vec<Value>, t: &Theme, kit: &Kit) -> El {
    let lang = state.settings.lang();
    let settings = &state.provider_settings;
    let mut rows = vec![setting_row(tr(lang, "カスタムモデル"), None, None, t)];
    for model in &models {
        let Some(id) = model["id"].as_str() else {
            continue;
        };
        let model_id = id.to_owned();
        rows.push(setting_row(
            model["label"].as_str().unwrap_or(id),
            Some(id.into()),
            Some(action_button(
                format!("delete-model-{id}"),
                tr(lang, "削除"),
                trf(lang, "{0} を削除", &[id]),
                !settings.busy,
                t.surface3,
                t.status_danger,
                move |s, _| {
                    let mut next = configured_models(s, "additionalModels");
                    next.retain(|m| m["id"] != model_id);
                    update(s, json!({"additionalModels":next}));
                },
            )),
            t,
        ));
    }
    let id = settings.model_id.text.trim();
    let duplicate =
        models.iter().any(|m| m["id"] == id) || p.models.iter().any(|(key, _)| key == id);
    let input = TextInput::new(&settings.model_id)
        .placeholder(tr(lang, "モデル ID"))
        .label(tr(lang, "モデル ID"))
        .on_edit(|s: &mut State| &mut s.provider_settings.model_id)
        .build(kit)
        .key("model-id")
        .grow(1.0)
        .min_w(0.0);
    let label = TextInput::new(&settings.model_label)
        .placeholder(tr(lang, "表示名（任意）"))
        .label(tr(lang, "表示名"))
        .on_edit(|s: &mut State| &mut s.provider_settings.model_label)
        .build(kit)
        .key("model-label")
        .grow(1.0)
        .min_w(0.0);
    rows.push(
        row()
            .w_full()
            .padding(12.0)
            .center_y()
            .gap(8.0)
            .child(input)
            .child(label)
            .child(action_button(
                "add-model",
                tr(lang, "追加"),
                tr(lang, "モデルを追加"),
                !settings.busy && !id.is_empty() && !duplicate,
                t.surface3,
                t.foreground,
                move |s, _| {
                    let id = s.provider_settings.model_id.text.trim();
                    let label = s.provider_settings.model_label.text.trim();
                    let mut next = models.clone();
                    next.push(json!({"id":id,"label":if label.is_empty(){id}else{label}}));
                    update(s, json!({"additionalModels":next}));
                },
            )),
    );
    if duplicate {
        rows.push(message_row(
            "duplicate-model".into(),
            tr(lang, "このモデル ID は登録済みです").into(),
            t.status_danger,
            true,
        ));
    }
    card("provider-custom", rows, t)
}

fn confirm(lang: Lang, label: &str, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    let title = trf(lang, "{0} を削除しますか？", &[label]);
    let actions = row()
        .gap(8.0)
        .child(action_button(
            "provider-cancel",
            tr(lang, "キャンセル"),
            tr(lang, "キャンセル"),
            true,
            t.surface3,
            t.foreground,
            |s, _| s.provider_settings.confirm_remove = false,
        ))
        .child(action_button(
            "provider-confirm",
            tr(lang, "削除"),
            tr(lang, "削除"),
            true,
            t.destructive,
            Color::WHITE,
            |s, _| {
                s.provider_settings.confirm_remove = false;
                if let Some(id) = s.provider_settings.selected.clone() {
                    patch(s, json!({"removeProviders":[id]}));
                }
            },
        ));
    Dialog::new("provider-remove-dialog", title.clone())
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
                    text(tr(
                        lang,
                        "config.json からプロバイダーを削除します。この操作は取り消せません。",
                    ))
                    .w_full()
                    .wrap()
                    .font(type_scale::base())
                    .color(t.foreground_muted),
                ),
        )
        .footer(actions)
        .on_close(|s: &mut State| s.provider_settings.confirm_remove = false)
        .build(kit, layer);
}
