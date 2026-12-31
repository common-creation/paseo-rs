use super::settings::skills::{self, Confirm, skills_row};
use super::settings::{
    card, confirm_tailscale, connect_phone, message_row, pair_dialog, setting_row, switch,
};
use super::{ScrollBarExt, action_button, icon_button};
use crate::i18n::{tr, trf};
use crate::schedules::relative_time;
use crate::state::{Onboarding, State};
use crate::theme::{Theme, type_scale};
use rune::{Color, El, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Dialog, Kit};

const APP_STORE_URL: &str = "https://apps.apple.com/app/paseo-pocket-engineer/id6758887924";
const PLAY_STORE_URL: &str = "https://play.google.com/store/apps/details?id=sh.paseo";

pub(super) fn overlay(state: &State, compact: bool, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    use Onboarding::*;
    let lang = state.settings.lang();
    let step = state.onboarding;
    let (title, description, content) = match step {
        Pending | Hidden => return,
        Appearance => (
            tr(lang, "Paseo へようこそ"),
            tr(lang, "まずは外観を選びましょう"),
            super::theme_picker::theme_picker(state, "onboarding-theme", compact, t),
        ),
        Providers => (
            tr(lang, "プロバイダー"),
            tr(
                lang,
                "Paseo はこのコンピューターにインストール済みのエージェント CLI を使います",
            ),
            provider_list(state, t),
        ),
        Projects => (
            tr(lang, "プロジェクトを追加"),
            tr(lang, "エージェントにどこで作業させますか"),
            project_list(state, t),
        ),
        Orchestration => (
            tr(lang, "エージェントに Paseo を使わせる"),
            tr(
                lang,
                "エージェントがワークスペースを作成し、ほかのエージェントとやり取りできるようにします",
            ),
            orchestration(state, t),
        ),
        Phone => (
            tr(lang, "エージェントを持ち歩く"),
            tr(
                lang,
                "フル機能のネイティブモバイルアプリで、スマートフォンからどの Paseo コンピューターでも操作できます",
            ),
            phone(state, t),
        ),
    };
    let short = state.onboarding_setup.is_short(compact);
    // The rail numbers the steps where there is room for it.
    let counter = compact.then(|| {
        let steps = Onboarding::steps(short);
        let at = steps.iter().position(|item| *item == step).unwrap_or(0) + 1;
        let (at, all) = (at.to_string(), steps.len().to_string());
        text(trf(lang, "ステップ {0}/{1}", &[&at, &all]))
            .key("onboarding-counter")
            .font(type_scale::sm())
            .color(t.foreground_muted)
    });
    let body = col()
        .grow(1.0)
        .min_w(0.0)
        .padding(24.0)
        .gap(14.0)
        .children(counter)
        .child(
            row()
                .w_full()
                .child(
                    text(title)
                        .grow(1.0)
                        .font(type_scale::xl())
                        .color(t.foreground),
                )
                .child(
                    icon_button(
                        "onboarding-close",
                        &crate::icons::X,
                        tr(lang, "閉じる"),
                        28.0,
                        16.0,
                        t.foreground_muted,
                        t,
                    )
                    .on_press(State::complete_onboarding),
                ),
        )
        .child(
            text(description)
                .w_full()
                .wrap()
                .font(type_scale::base())
                .color(t.foreground_muted),
        )
        .child(
            col()
                .key("onboarding-content")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(content)
                .with_scroll_bar(t),
        );
    let (next, ready, advance) = primary(state, short);
    let footer = row()
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .child(action_button(
            "onboarding-skip",
            tr(lang, "セットアップをスキップ"),
            tr(lang, "セットアップをスキップ"),
            true,
            Color::TRANSPARENT,
            t.foreground_muted,
            |state, _| state.complete_onboarding(),
        ))
        .child(el().grow(1.0))
        .children((step != Appearance).then(|| {
            action_button(
                "onboarding-back",
                tr(lang, "戻る"),
                tr(lang, "戻る"),
                true,
                t.surface2,
                t.foreground,
                |state, _| state.onboarding_back(),
            )
        }))
        .child(action_button(
            "onboarding-next",
            next.clone(),
            next,
            ready,
            t.accent,
            t.accent_foreground,
            advance,
        ));
    Dialog::new("onboarding", "Paseo")
        .open(true)
        .width(880.0)
        .fit()
        .header(false)
        .child(
            row()
                .w_full()
                .h(480.0)
                .children((!compact).then(|| step_rail(state, short, t)))
                .child(body),
        )
        .footer(footer)
        .on_close(State::complete_onboarding)
        .build(kit, layer);
    if step == Orchestration {
        skills::dialogs(state, t, kit, layer);
    }
    if state.onboarding_setup.confirm_uninstall {
        Confirm::uninstall("onboarding-skills-uninstall", lang).build(
            lang,
            |state, _| state.answer_uninstall(true),
            |state| state.answer_uninstall(false),
            t,
            kit,
            layer,
        );
    }
    let devices = &state.remote_settings.devices;
    if let Some(enabled) = devices.confirm.filter(|_| step == Phone) {
        confirm_tailscale(state, enabled, t, kit, layer);
    }
    if state.onboarding_setup.shows_pairing && step == Phone {
        pair_dialog(state, t, kit, layer);
    }
}

/// Every step, to go to any of them (upstream `StepRail`).
fn step_rail(state: &State, short: bool, t: &Theme) -> El {
    const BADGE: f32 = 20.0;
    let lang = state.settings.lang();
    let steps = Onboarding::steps(short);
    let at = steps.iter().position(|step| *step == state.onboarding);
    let items = steps.iter().enumerate().map(|(index, step)| {
        let step = *step;
        let current = Some(index) == at;
        let done = at.is_some_and(|at| index < at);
        let (slug, label) = match step {
            Onboarding::Appearance => ("appearance", "外観"),
            Onboarding::Providers => ("providers", "プロバイダー"),
            Onboarding::Projects => ("projects", "プロジェクト"),
            Onboarding::Orchestration => ("orchestration", "オーケストレーション"),
            _ => ("phone", "モバイル"),
        };
        let label = tr(lang, label);
        let (font, ink) = if current {
            (type_scale::base_medium(), t.foreground)
        } else {
            (type_scale::base(), t.foreground_muted)
        };
        let (fill, border, number) = if done || current {
            (t.accent, t.accent, t.accent_foreground)
        } else {
            (Color::TRANSPARENT, t.border, t.foreground_muted)
        };
        let mark = if done {
            icon(&crate::icons::CHECK, 12.0).color(number)
        } else {
            text((index + 1).to_string())
                .font(type_scale::sm())
                .color(number)
        };
        let badge = el()
            .size(BADGE, BADGE)
            .radius(BADGE / 2.0)
            .fill(fill)
            .border(1.0, border)
            .center()
            .child(mark);
        row()
            .key(format!("onboarding-step-{slug}"))
            .role("tab")
            .label(label)
            .checked(current)
            .focusable(true)
            .w_full()
            .padding(8.0)
            .gap(8.0)
            .center_y()
            .radius(18.0)
            .fill(if current {
                t.surface_selected
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.surface_selected)
            .child(badge)
            .child(text(label).grow(1.0).font(font).color(ink))
            .on_press(move |state: &mut State| state.enter_onboarding_step(step))
    });
    // Wide enough for the longest label.
    col()
        .w(212.0)
        .h_full()
        .padding(12.0)
        .gap(16.0)
        .fill(t.surface_sidebar)
        .child(
            text("Paseo")
                .px(8.0)
                .font(type_scale::xl())
                .color(t.foreground),
        )
        .child(
            col()
                .key("onboarding-steps")
                .role("tablist")
                .w_full()
                .gap(4.0)
                .children(items),
        )
}

type Press = Box<dyn Fn(&mut State, &mut Tx)>;

/// The footer's main button. A step's own work runs before it moves on, and from the last step,
/// moving on finishes setup.
fn primary(state: &State, compact: bool) -> (String, bool, Press) {
    let lang = state.settings.lang();
    let setup = &state.onboarding_setup;
    let step = state.onboarding;
    let checked = state.checked_suggestion_count();
    if step == Onboarding::Projects && (setup.is_adding() || checked > 0) {
        let label = if setup.is_adding() {
            tr(lang, "追加しています…").to_owned()
        } else if checked == 1 {
            tr(lang, "1 件のプロジェクトを追加").to_owned()
        } else {
            trf(lang, "{0} 件のプロジェクトを追加", &[&checked.to_string()])
        };
        let add = move |state: &mut State, _: &mut Tx| state.add_checked_suggestions(compact);
        return (label, !setup.is_adding(), Box::new(add));
    }
    let label = tr(
        lang,
        if step.is_last(compact) {
            "完了"
        } else {
            "続ける"
        },
    );
    if step == Onboarding::Orchestration {
        let apply = move |state: &mut State, _: &mut Tx| state.apply_orchestration(compact);
        return (label.into(), !setup.is_applying(), Box::new(apply));
    }
    let advance = move |state: &mut State, _: &mut Tx| state.leave_onboarding_step(compact);
    (label.into(), true, Box::new(advance))
}

fn orchestration(state: &State, t: &Theme) -> El {
    let lang = state.settings.lang();
    let setup = &state.onboarding_setup;
    let busy = setup.is_applying();
    let label = tr(lang, "ツールを有効にする");
    let tools = setup.tools;
    let hint = tr(
        lang,
        "Paseo とプラグインからエージェントへツールを提供します。",
    );
    let mut rows = vec![setting_row(
        label,
        Some(hint.into()),
        Some(switch(
            "onboarding-tools",
            label,
            tools,
            busy,
            t,
            move |state| state.onboarding_setup.tools = !tools,
        )),
        t,
    )];
    if state.offers_skills() {
        let on = state.setup_installs_skills();
        let press = move |state: &mut State| state.onboarding_setup.choose_skills(!on);
        rows.push(skills_row(state, "onboarding-skills", on, busy, t, press));
    }
    if state.cli_install.available() {
        let label = tr(lang, "コマンドライン");
        let hint = tr(lang, "ターミナルからエージェントを制御し、スクリプトで操作");
        let on = setup.cli;
        let press = move |state: &mut State| state.onboarding_setup.cli = !on;
        let control = switch("onboarding-cli", label, on, busy, t, press);
        rows.push(setting_row(label, Some(hint.into()), Some(control), t));
    }
    for (index, error) in setup.errors.iter().enumerate() {
        rows.push(message_row(
            format!("onboarding-orchestration-error-{index}"),
            error.clone(),
            t.status_danger,
            true,
        ));
    }
    card("onboarding-orchestration", rows, t)
}

/// Get the app, then connect it the same ways the host's Devices settings offer.
fn phone(state: &State, t: &Theme) -> El {
    let store = |key: &'static str, label: &'static str, url: &'static str| {
        action_button(
            key,
            label,
            label,
            true,
            t.surface2,
            t.foreground,
            move |state, _| crate::external_links::launch(state, url),
        )
    };
    col()
        .key("onboarding-phone")
        .w_full()
        .gap(24.0)
        .child(
            row()
                .gap(8.0)
                .child(store("onboarding-app-store", "App Store", APP_STORE_URL))
                .child(store(
                    "onboarding-play-store",
                    "Google Play",
                    PLAY_STORE_URL,
                )),
        )
        .child(connect_phone(state, t))
}

fn entry(label: &str, detail: &str, t: &Theme) -> El {
    row()
        .w_full()
        .padding(10.0)
        .gap(10.0)
        .radius(8.0)
        .fill(t.surface2)
        .child(
            text(label.to_owned())
                .grow(1.0)
                .font(type_scale::base_medium())
                .color(t.foreground),
        )
        .child(
            text(detail.to_owned())
                .font(type_scale::sm_medium())
                .color(t.foreground_muted),
        )
}

fn provider_list(state: &State, t: &Theme) -> El {
    let lang = state.settings.lang();
    let list = col().key("onboarding-providers").w_full().gap(6.0);
    let message = match &state.host_providers {
        None => tr(lang, "読み込み中…"),
        Some(Err(error)) => error.as_str(),
        Some(Ok(items)) if items.is_empty() => tr(lang, "プロバイダーが見つかりません"),
        Some(Ok(items)) => {
            return list.children(items.iter().map(|p| {
                let status = match p.status.as_str() {
                    "ready" => tr(lang, "利用可能"),
                    "loading" => tr(lang, "読み込み中"),
                    "error" => tr(lang, "エラー"),
                    _ => tr(lang, "利用不可"),
                };
                entry(&p.label, status, t)
            }));
        }
    };
    list.child(
        text(message.to_owned())
            .w_full()
            .wrap()
            .color(t.foreground_muted),
    )
}

fn project_list(state: &State, t: &Theme) -> El {
    let lang = state.settings.lang();
    col()
        .key("onboarding-projects")
        .w_full()
        .gap(6.0)
        .child(action_button(
            "onboarding-add",
            tr(lang, "プロジェクトを追加"),
            tr(lang, "プロジェクトを追加"),
            true,
            t.surface2,
            t.foreground,
            |state, _| crate::sidebar_actions::add_project_here(state),
        ))
        .children(
            state
                .projects
                .iter()
                .map(|p| entry(&p.name, tr(lang, "追加済み"), t)),
        )
        .children(suggestions(state, t))
}

/// Folders agents already worked in, ready to add as projects. The footer adds the checked ones.
fn suggestions(state: &State, t: &Theme) -> Option<El> {
    if !state.offers_suggestions() {
        return None;
    }
    let lang = state.settings.lang();
    let setup = &state.onboarding_setup;
    let note = |note: &str| {
        text(note.to_owned())
            .w_full()
            .wrap()
            .py(8.0)
            .font(type_scale::sm())
            .color(t.foreground_muted)
    };
    let mut rows = Vec::new();
    for offered in state.project_suggestions() {
        let checked = setup.is_checked(offered);
        let used = relative_time(lang, &offered.last_activity, state.access_now_ms());
        let used = trf(lang, "最終使用 {0}", &[&used]);
        let root = offered.root.clone();
        let control = switch(
            format!("onboarding-suggestion-{root}"),
            offered.name.clone(),
            checked,
            setup.is_adding(),
            t,
            move |state| state.onboarding_setup.choose(root.clone(), !checked),
        );
        let hint = format!("{}\n{used}", offered.root);
        let mut line = setting_row(&offered.name, Some(hint), Some(control), t);
        if let Some(error) = setup.failures.get(&offered.root) {
            let error = match error.as_str() {
                "" => tr(lang, "このフォルダーを追加できませんでした"),
                error => error,
            };
            let key = format!("onboarding-suggestion-error-{}", offered.root);
            let error = message_row(key, error.to_owned(), t.status_danger, true);
            line = col().w_full().child(line).child(error);
        }
        rows.push(line);
    }
    let reading = setup.is_reading().then(|| {
        note(tr(lang, "作業したフォルダーを探しています")).key("onboarding-suggestions-loading")
    });
    if rows.is_empty() {
        let none = tr(lang, "最近のプロジェクトは見つかりませんでした");
        return reading.or_else(|| Some(note(none).key("onboarding-suggestions-empty")));
    }
    let rows = card("onboarding-suggestions", rows, t);
    Some(col().w_full().child(rows).children(reading))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{AddProjectAction, AddProjectResult, BridgeCommand, ProjectReply};
    use crate::preferences::ONBOARDING_KEY;
    use crate::state::{ConnectionStatus, DevicePart, HostProviderView, SkillsAction, SkillsReply};
    use Onboarding::*;
    use rune::{Env, Runtime};
    use serde_json::json;
    use std::sync::mpsc::{Receiver, channel};

    type ProjectAnswer = ProjectReply<Result<AddProjectResult, String>>;

    #[test]
    fn onboarding_decision_waits_for_live_connected_snapshot_and_decides_once() {
        let mut state = State::default();
        state.projects.clear();
        state.projects_loaded = true;
        assert_eq!(state.onboarding_decision(), Pending);
        state.live_mode = true;
        state.connection = ConnectionStatus::Connecting {
            endpoint: String::new(),
        };
        assert_eq!(state.onboarding_decision(), Pending);
        state.connection = ConnectionStatus::Connected {
            endpoint: String::new(),
        };
        state.projects_loaded = false;
        assert_eq!(state.onboarding_decision(), Pending);
        state.projects_loaded = true;
        assert_eq!(state.onboarding_decision(), Appearance);
        state.projects = State::default().projects;
        state.onboarding = state.onboarding_decision();
        assert_eq!(state.onboarding, Hidden);
        state.projects.clear();
        assert_eq!(state.onboarding_decision(), Hidden);
        state.onboarding = Providers;
        assert_eq!(state.onboarding_decision(), Providers);
    }

    #[test]
    fn onboarding_completion_and_corrupt_storage_suppress_launch() {
        let mut state = State::default();
        state.live_mode = true;
        state.projects.clear();
        state.projects_loaded = true;
        assert_eq!(state.onboarding_decision(), Appearance);
        state.complete_onboarding();
        assert_eq!(state.onboarding, Hidden);
        let record = state.prefs.get(ONBOARDING_KEY).unwrap();
        let date = record["completedAt"].as_str().unwrap();
        assert_eq!(date.len(), 24);
        assert!(date.ends_with('Z'));
        assert_eq!(date.as_bytes()[10], b'T');
        state.onboarding = Pending;
        assert_eq!(state.onboarding_decision(), Hidden);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("storage.json");
        assert!(crate::live::onboarding_store_readable(&path));
        std::fs::write(&path, "{").unwrap();
        assert!(!crate::live::onboarding_store_readable(&path));
    }

    #[test]
    fn settings_onboarding_reopen_advance_skip_and_finish() {
        let mut rt = Runtime::new(
            State::default(),
            crate::view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.click("sidebar-settings");
        rt.click("settings-setup-show");
        assert!(rt.find("onboarding-theme").is_some());
        rt.click("onboarding-theme-light");
        assert_eq!(
            rt.state.theme_preference,
            crate::state::ThemePreference::Light
        );
        rt.click("onboarding-next");
        assert!(rt.find("onboarding-providers").is_some());
        assert!(rt.state.host_providers.is_some());
        rt.click("onboarding-skip");
        assert!(rt.find("onboarding-providers").is_none());
        assert!(rt.state.prefs.get(ONBOARDING_KEY).is_some());
        rt.click("settings-setup-show");
        assert!(rt.find("onboarding-theme").is_some());
        rt.click("onboarding-next");
        rt.click("onboarding-next");
        assert!(rt.find("onboarding-add").is_some());
        rt.click("onboarding-back");
        assert_eq!(rt.state.onboarding, Providers);
        rt.click("onboarding-next");
        rt.click("onboarding-next");
        assert_eq!(rt.state.onboarding, Orchestration);
        assert!(rt.find("onboarding-tools").is_some());
        rt.update(|state, _| state.enter_onboarding_step(Phone));
        rt.frame(0.0);
        assert!(rt.find("onboarding-app-store").is_some());
        // The pairing link works like a password: it waits to be asked for.
        assert!(rt.find("devices-relay").is_none() && rt.find("devices-pair").is_none());
        rt.click("devices-relay-pair");
        assert!(rt.state.onboarding_setup.shows_pairing);
        rt.frame(0.1);
        assert!(rt.find("devices-pair").is_some());
        // It is put away again without leaving the step.
        rt.key(rune::Key::Escape.into());
        rt.frame(0.1);
        assert!(!rt.state.onboarding_setup.shows_pairing);
        assert_eq!(rt.state.onboarding, Phone);
        rt.click("onboarding-next");
        assert_eq!(rt.state.onboarding, Hidden);
        rt.click("settings-setup-show");
        rt.click("onboarding-close");
        assert_eq!(rt.state.onboarding, Hidden);
    }

    /// A connected host with `features`, whose commands `received` collects.
    fn live(features: &[&str]) -> (State, Receiver<BridgeCommand>) {
        let (sender, received) = channel();
        let mut state = State::default();
        state.live_mode = true;
        state.bridge_commands = Some(sender);
        state.connection = ConnectionStatus::Connected {
            endpoint: String::new(),
        };
        state.projects.clear();
        let info = crate::state::ServerInfoView {
            server_id: "home".into(),
            features: features.iter().map(|f| (*f).to_owned()).collect(),
            ..Default::default()
        };
        state.server_info = Some(info.clone());
        state.manager_server_info = Some(info);
        state.projects_loaded = true;
        (state, received)
    }

    fn asked(received: &Receiver<BridgeCommand>) -> (AddProjectAction, ProjectAnswer) {
        received
            .try_iter()
            .find_map(|command| match command {
                BridgeCommand::AddProject { action, reply } => Some((action, reply)),
                _ => None,
            })
            .expect("a project request")
    }

    fn suggestion(name: &str, sessions: u64, at: &str) -> paseo_protocol::ProjectSuggestion {
        paseo_protocol::ProjectSuggestion {
            root_path: format!("/dev/{name}"),
            display_name: name.into(),
            session_count: sessions,
            provider_ids: vec!["claude".into()],
            last_activity_at: at.into(),
        }
    }

    #[test]
    fn checked_suggestions_are_added_in_turn_before_setup_moves_on() {
        let (mut state, received) =
            live(&["projectAdd", "projectSuggestions", "stableProjectIdentity"]);
        state.decide_onboarding();
        assert_eq!(state.onboarding, Appearance);
        // Only the enabled providers are asked about, so they have to be known first.
        assert!(
            !received
                .try_iter()
                .any(|c| matches!(c, BridgeCommand::AddProject { .. }))
        );
        state.host_providers = Some(Ok([("claude", true), ("codex", true), ("pi", false)]
            .map(|(id, enabled)| HostProviderView {
                id: id.into(),
                enabled: Some(enabled),
                ..Default::default()
            })
            .into()));
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.update(|state, tx| assert!(state.poll_onboarding(tx)));
        let recent = |provider: &str| AddProjectAction::Recent(Some(provider.into()));
        let (action, reply) = asked(&received);
        assert_eq!(action, recent("claude"));
        let (action, codex) = asked(&received);
        assert_eq!(action, recent("codex"));
        assert!(received.try_recv().is_err());
        // The real clock decides what is recent.
        reply.send(Ok(AddProjectResult::Recent(vec![
            suggestion("old", 9, "2026-01-01T00:00:00Z"),
            suggestion("site", 3, "2126-12-10T00:00:00Z"),
            suggestion("app", 2, "2126-12-11T00:00:00Z"),
            suggestion("once", 1, "2126-12-14T12:00:00Z"),
        ])));
        rt.update(|state, tx| assert!(state.poll_onboarding(tx)));
        // The rows so far show while Codex still reads, whose answer adds to the same folder.
        assert_eq!(rt.state.checked_suggestion_count(), 1);
        assert!(rt.state.onboarding_setup.is_reading());
        let more = suggestion("app", 1, "2126-12-14T00:00:00Z");
        codex.send(Ok(AddProjectResult::Recent(vec![more])));
        rt.update(|state, tx| assert!(state.poll_onboarding(tx)));
        assert!(!rt.state.onboarding_setup.is_reading());
        rt.update(|state, tx| {
            state.enter_onboarding_step(Projects);
            state.poll_onboarding(tx);
        });
        // The step reads them again, and a failure keeps what it had.
        for provider in ["claude", "codex"] {
            let (action, reply) = asked(&received);
            assert_eq!(action, recent(provider));
            reply.send(Err("timed out".into()));
        }
        rt.update(|state, tx| assert!(state.poll_onboarding(tx)));
        rt.frame(0.0);
        assert_eq!(rt.state.checked_suggestion_count(), 2);
        rt.click("onboarding-suggestion-/dev/once");
        rt.click("onboarding-next");
        assert!(rt.state.onboarding_setup.is_adding());
        let mut added = Vec::new();
        for ok in [true, false, true] {
            rt.update(|state, tx| _ = state.poll_onboarding(tx));
            let (AddProjectAction::Add(root), reply) = asked(&received) else {
                panic!("expected a folder to add");
            };
            reply.send(if ok {
                Ok(AddProjectResult::Directories(Vec::new()))
            } else {
                Err("no access".into())
            });
            added.push(root);
        }
        assert_eq!(added, ["/dev/once", "/dev/app", "/dev/site"]);
        rt.update(|state, tx| _ = state.poll_onboarding(tx));
        rt.frame(0.1);
        // The one that failed stays, with its reason, and setup waits.
        assert_eq!(rt.state.onboarding, Projects);
        assert!(rt.find("onboarding-suggestion-error-/dev/app").is_some());
        assert!(rt.find("onboarding-suggestion-/dev/site").is_none());
        rt.click("onboarding-suggestion-/dev/app");
        rt.click("onboarding-next");
        assert_eq!(rt.state.onboarding, Orchestration);
    }

    #[test]
    fn orchestration_applies_what_differs_and_asks_before_uninstalling() {
        let skills = |state: &str| {
            serde_json::from_value::<paseo_protocol::AgentSkillsStatusPayload>(json!({
                "requestId":"r", "state":state, "ops":[], "installed":[],
                "available":["paseo"], "selection":{"mode":"all"}
            }))
            .unwrap()
        };
        let sent = |received: &Receiver<BridgeCommand>| -> Vec<_> {
            let commands = received.try_iter().filter_map(|command| match command {
                BridgeCommand::HostSkills { action, .. } => Some(format!("{action:?}")),
                BridgeCommand::SetHostDaemonConfig { patch, .. } => Some(patch.to_string()),
                _ => None,
            });
            commands.collect()
        };
        let part = |state: &mut State, action, status: &str| {
            let part = DevicePart::Skills(
                action,
                Ok(SkillsReply {
                    status: skills(status),
                    removals: None,
                }),
            );
            state.apply_device_part("home".into(), part);
        };
        let (mut state, received) = live(&["skillManagement", "daemonToolsConfig"]);
        state.enter_onboarding_step(Orchestration);
        assert_eq!(sent(&received), ["Status"]);
        state.remote_settings.busy = false;
        state
            .remote_settings
            .apply_config(json!({"tools":{"enabled":true}}));
        part(&mut state, SkillsAction::Status, "not-installed");
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.click("onboarding-tools");
        rt.click("onboarding-next");
        rt.update(|state, tx| _ = state.poll_onboarding(tx));
        assert_eq!(
            sent(&received),
            [r#"{"tools":{"enabled":false}}"#, "Reconcile"]
        );
        rt.update(|state, tx| {
            part(state, SkillsAction::Reconcile, "up-to-date");
            state.remote_settings.daemon_config_saving = false;
            state.remote_settings.daemon_config_error = Some("refused".into());
            state.poll_onboarding(tx);
        });
        rt.frame(0.1);
        assert_eq!(rt.state.onboarding, Orchestration);
        assert!(rt.find("onboarding-orchestration-error-0").is_some());

        // Tools now match again, and the installed skills are to go.
        rt.click("onboarding-tools");
        rt.click("onboarding-skills");
        rt.click("onboarding-next");
        assert!(rt.state.onboarding_setup.is_applying());
        rt.click("onboarding-skills-uninstall-cancel");
        rt.update(|state, tx| _ = state.poll_onboarding(tx));
        // The skills stay, and so does the step.
        assert!(!rt.state.onboarding_setup.is_applying());
        assert_eq!(rt.state.onboarding, Orchestration);
        assert!(rt.find("onboarding-orchestration-error-0").is_none());
        rt.click("onboarding-next");
        rt.click("onboarding-skills-uninstall-confirm");
        rt.update(|state, tx| _ = state.poll_onboarding(tx));
        assert_eq!(sent(&received), ["Uninstall"]);
        rt.update(|state, tx| {
            part(state, SkillsAction::Uninstall, "not-installed");
            state.poll_onboarding(tx);
        });
        assert_eq!(rt.state.onboarding, Phone);
    }

    #[test]
    fn a_small_window_ends_setup_without_a_phone() {
        assert!(Orchestration.is_last(true));
        assert!(!Orchestration.is_last(false));
        assert!(!Onboarding::steps(true).contains(&Phone));
        let mut rt = Runtime::new(
            State::default(),
            crate::view,
            (420.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.update(|state, _| state.enter_onboarding_step(Orchestration));
        rt.frame(0.0);
        let width = rt.presented("onboarding-content").unwrap().0[2];
        assert!(width > 280.0, "{width}");
        assert!(rt.find("onboarding-counter").is_some());
        // The steps stay those of the window that setup started in.
        rt.set_viewport((1280.0, 800.0), 1.0);
        rt.frame(0.1);
        assert!(rt.find("onboarding-step-orchestration").is_some());
        assert!(rt.find("onboarding-step-phone").is_none());
        rt.update(|state, _| state.leave_onboarding_step(false));
        assert_eq!(rt.state.onboarding, Hidden);
    }

    #[test]
    fn the_rail_goes_to_any_step() {
        let (state, _received) = live(&[]);
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.update(|state, _| state.open_onboarding());
        rt.frame(0.0);
        for (key, step) in [
            ("onboarding-step-phone", Phone),
            ("onboarding-step-providers", Providers),
            ("onboarding-step-orchestration", Orchestration),
        ] {
            rt.click(key);
            assert_eq!(rt.state.onboarding, step);
            rt.frame(0.1);
        }
    }

    #[test]
    fn setup_installs_the_command_unless_it_is_switched_off() {
        let home = tempfile::tempdir().unwrap();
        let (mut state, _received) = live(&["daemonToolsConfig"]);
        state.cli_install = crate::cli_install::sample(home.path().into());
        state.enter_onboarding_step(Orchestration);
        state.remote_settings.busy = false;
        let config = json!({"tools":{"enabled":true}});
        state.remote_settings.apply_config(config);
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.click("onboarding-cli");
        rt.click("onboarding-next");
        rt.update(|state, tx| _ = state.poll_onboarding(tx));
        assert_eq!(rt.state.onboarding, Phone);
        assert!(!rt.state.cli_install.installed);
    }

    #[test]
    fn waiting_changes_never_reach_another_host() {
        let (mut state, received) = live(&["skillManagement"]);
        state.enter_onboarding_step(Orchestration);
        state.apply_orchestration(false);
        state.complete_onboarding();
        state.select_settings_host(Some("studio".into()));
        state.remote_settings.busy = false;
        state.onboarding_setup.tools = false;
        state
            .remote_settings
            .apply_config(json!({"tools":{"enabled":true}}));
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.update(|state, tx| _ = state.poll_onboarding(tx));
        assert!(!rt.state.onboarding_setup.is_applying());
        assert!(!received.try_iter().any(|command| matches!(
            command,
            BridgeCommand::SetHostDaemonConfig { .. }
                | BridgeCommand::HostSkills {
                    action: SkillsAction::Reconcile,
                    ..
                }
        )));
    }

    #[test]
    fn setup_shows_this_computer_and_waits_for_unsaved_changes() {
        let (mut state, _received) = live(&[]);
        state.active_host = Some("studio".into());
        state.open_onboarding();
        assert_eq!((state.active_host, state.onboarding), (None, Appearance));
    }

    #[test]
    fn turning_off_tailscale_asks_above_setup() {
        let (mut state, _received) = live(&["tailscale"]);
        state.enter_onboarding_step(Phone);
        state.remote_settings.devices.confirm = Some(false);
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        // The pairing link comes from the watch that the step keeps open.
        rt.update(|state, tx| _ = state.tick_access(tx));
        assert!(rt.state.remote_settings.devices.watching);
        rt.click("devices-cancel");
        assert_eq!(rt.state.remote_settings.devices.confirm, None);
        assert_eq!(rt.state.onboarding, Phone);
    }
}
