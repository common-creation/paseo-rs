//! Paseo's skills: whether a host has them, which ones, and their updates (upstream
//! `agent-skills`).
use super::*;
use crate::state::{SkillsConfirm, SkillsDraft};
use crate::view::action_button;
use paseo_protocol::{AgentSkillOperationKind, AgentSkillSelection};
use rune::Tx;
use rune_kit::{Dialog, Kit};

pub(super) fn skills_section(state: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) -> El {
    let lang = state.settings.lang();
    let (title, docs) = match lang {
        Lang::Ja => ("オーケストレーションスキル", "スキル"),
        Lang::En => ("Skills", "Skills"),
    };
    let link = docs_link(
        "settings-skills-docs",
        docs,
        tr(lang, "スキルのドキュメントを開く"),
        "https://paseo.sh/docs/skills",
        t,
    );
    let row = if state.offers_skills() {
        // Setup shows them itself, above this page.
        if state.onboarding != crate::state::Onboarding::Orchestration {
            dialogs(state, t, kit, layer);
        }
        let skills = &state.remote_settings.skills;
        let on = skills.installed() == Some(true);
        skills_row(state, "settings-skills", on, false, t, move |state| {
            state.install_skills(!on);
        })
    } else {
        message_row(
            "settings-skills-unsupported".into(),
            tr(
                lang,
                "オーケストレーションスキルを管理するにはホストを更新してください",
            )
            .into(),
            t.foreground_muted,
            false,
        )
    };
    linked_section("settings-skills-section", title, link, t).child(card(
        "settings-skills-card",
        vec![row],
        t,
    ))
}

/// The switch says what the caller binds it to; the picker and the update act on the host.
pub(in crate::view) fn skills_row(
    state: &State,
    key: &str,
    on: bool,
    disabled: bool,
    t: &Theme,
    press: impl Fn(&mut State) + 'static,
) -> El {
    let lang = state.settings.lang();
    let skills = &state.remote_settings.skills;
    let idle = !disabled && skills.status.is_some() && !skills.working;
    let label = tr(lang, "オーケストレーションスキル");
    let outdated = !skills.updates().is_empty();
    let hint = if outdated {
        tr(lang, "更新が利用可能")
    } else {
        tr(lang, "エージェントに Paseo ツールの使い方を教えます")
    };
    let update = outdated.then(|| {
        let label = if skills.working {
            tr(lang, "処理中…")
        } else {
            update_label(lang)
        };
        action_button(
            format!("{key}-update"),
            label,
            label,
            idle,
            t.surface3,
            t.foreground,
            |state: &mut State, _| {
                state.remote_settings.skills.confirm = Some(SkillsConfirm::Update);
            },
        )
    });
    let choose = super::super::icon_button(
        format!("{key}-choose"),
        &icons::SETTINGS_2,
        tr(lang, "スキルを選択"),
        28.0,
        16.0,
        t.foreground_muted,
        t,
    );
    let choose = if idle {
        choose.on_press(State::choose_skills)
    } else {
        choose.disabled(true).focusable(false).opacity(0.5)
    };
    // Nothing picked means nothing to install; the picker is the way forward.
    let fixed = !idle || (!on && !skills.has_selected());
    let control = row()
        .gap(8.0)
        .center_y()
        .children(update)
        .child(choose)
        .child(switch(key, label, on, fixed, t, press));
    setting_row(label, Some(hint.into()), Some(control), t)
}

fn update_label(lang: Lang) -> &'static str {
    // The shared table has 更新 as "Refresh".
    match lang {
        Lang::Ja => "更新",
        Lang::En => "Update",
    }
}

pub(in crate::view) fn dialogs(state: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    let lang = state.settings.lang();
    let skills = &state.remote_settings.skills;
    if let Some(draft) = &skills.draft {
        picker(state, draft, t, kit, layer);
        if let Some(removals) = &draft.removals {
            let body = "{0} を ~/.agents、~/.claude、~/.codex、~/.gemini/config から削除します。それらのスキルフォルダー内に追加したものもすべて削除されます。";
            Confirm {
                key: "skills-remove",
                title: tr(lang, "選択を外したスキルを削除しますか？"),
                message: trf(lang, body, &[&removals.join(", ")]),
                confirm: tr(lang, "削除"),
                destructive: true,
            }
            .build(
                lang,
                |state, _| state.save_skills(),
                |state| {
                    if let Some(draft) = &mut state.remote_settings.skills.draft {
                        draft.removals = None;
                    }
                },
                t,
                kit,
                layer,
            );
        }
    }
    let confirm = match skills.confirm {
        None => return,
        Some(SkillsConfirm::Uninstall) => Confirm::uninstall("skills-uninstall", lang),
        Some(SkillsConfirm::Update) => {
            let lines = skills.updates().into_iter().map(|op| {
                let what = match op.kind {
                    AgentSkillOperationKind::Add => "スキルを追加",
                    _ => "スキルを更新",
                };
                format!("{} {}", tr(lang, what), op.name)
            });
            Confirm {
                key: "skills-update",
                title: tr(lang, "Paseoスキルを更新しますか？"),
                message: lines.collect::<Vec<_>>().join("\n"),
                confirm: update_label(lang),
                destructive: false,
            }
        }
    };
    confirm.build(
        lang,
        |state, _| state.confirm_skills(),
        |state| state.remote_settings.skills.confirm = None,
        t,
        kit,
        layer,
    );
}

/// A question about the skills, whose buttons are `{key}-cancel` and `{key}-confirm`.
pub(in crate::view) struct Confirm {
    key: &'static str,
    title: &'static str,
    message: String,
    confirm: &'static str,
    destructive: bool,
}

impl Confirm {
    /// Uninstalling deletes whole skill folders, including anything the user added inside them.
    pub(in crate::view) fn uninstall(key: &'static str, lang: Lang) -> Self {
        Self {
            key,
            title: tr(lang, "Paseoスキルをアンインストールしますか？"),
            message: tr(lang, "~/.agents、~/.claude、~/.codex、~/.gemini/configからすべてのPaseoオーケストレーションスキルを削除します。").into(),
            confirm: tr(lang, "アンインストール"),
            destructive: true,
        }
    }

    pub(in crate::view) fn build(
        self,
        lang: Lang,
        confirm: impl Fn(&mut State, &mut Tx) + 'static,
        dismiss: impl Fn(&mut State) + Copy + 'static,
        t: &Theme,
        kit: &Kit,
        layer: &mut Vec<El>,
    ) {
        let key = self.key;
        let cancel = tr(lang, "キャンセル");
        let (fill, color) = if self.destructive {
            (t.destructive, Color::WHITE)
        } else {
            (t.accent, t.accent_foreground)
        };
        let actions = row()
            .gap(8.0)
            .child(action_button(
                format!("{key}-cancel"),
                cancel,
                cancel,
                true,
                t.surface3,
                t.foreground,
                move |state, _| dismiss(state),
            ))
            .child(action_button(
                format!("{key}-confirm"),
                self.confirm,
                self.confirm,
                true,
                fill,
                color,
                confirm,
            ));
        let line = |line: String| text(line).w_full().wrap();
        Dialog::new(format!("{key}-dialog"), self.title)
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
                        line(self.title.into())
                            .font(type_scale::xl())
                            .color(t.foreground),
                    )
                    .child(
                        line(self.message)
                            .font(type_scale::base())
                            .color(t.foreground_muted),
                    ),
            )
            .footer(actions)
            .on_close(dismiss)
            .build(kit, layer);
    }
}

/// Upstream `SkillSelectionSheet`: which of the host's skills to have.
fn picker(state: &State, draft: &SkillsDraft, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    let lang = state.settings.lang();
    let skills = &state.remote_settings.skills;
    let saving = skills.working;
    let available = match &skills.status {
        Some(status) => status.available.as_slice(),
        None => &[],
    };
    let all = draft.selection == AgentSkillSelection::All;
    let label = tr(lang, "すべてのスキル");
    let edit = |change: fn(&mut SkillsDraft, &[String])| {
        move |state: &mut State| {
            let skills = &mut state.remote_settings.skills;
            if let (Some(draft), Some(status)) = (&mut skills.draft, &skills.status) {
                change(draft, &status.available);
            }
        }
    };
    let every = card(
        "skill-selection-all-card",
        vec![setting_row(
            label,
            Some(
                tr(
                    lang,
                    "後から追加されるものも含め、バンドルされたスキルをすべてインストールしたままにします。",
                )
                .into(),
            ),
            Some(switch(
                "skill-selection-all",
                label,
                all,
                saving,
                t,
                edit(|draft, available| {
                    let all = draft.selection == AgentSkillSelection::All;
                    draft.choose_all(!all, available);
                }),
            )),
            t,
        )],
        t,
    );
    let mut rows: Vec<_> = available
        .iter()
        .map(|name| {
            let skill = name.clone();
            let control = switch(
                format!("skill-selection-{name}"),
                name.clone(),
                draft.has(name),
                all || saving,
                t,
                move |state| {
                    if let Some(draft) = &mut state.remote_settings.skills.draft {
                        draft.toggle(&skill);
                    }
                },
            );
            setting_row(name, None, Some(control), t)
        })
        .collect();
    if rows.is_empty() {
        rows.push(message_row(
            "skill-selection-empty".into(),
            tr(lang, "このビルドにはスキルが含まれていません。").into(),
            t.foreground_muted,
            false,
        ));
    }
    let failed = draft.failed.then(|| {
        message_row(
            "skill-selection-error".into(),
            tr(lang, "スキルの選択を保存できませんでした。").into(),
            t.status_danger,
            true,
        )
    });
    let cancel = tr(lang, "キャンセル");
    let save = tr(lang, if saving { "保存中..." } else { "保存" });
    let actions = row()
        .gap(8.0)
        .child(action_button(
            "skill-selection-cancel",
            cancel,
            cancel,
            !saving,
            t.surface3,
            t.foreground,
            |state: &mut State, _| state.close_skill_picker(),
        ))
        .child(action_button(
            "skill-selection-save",
            save,
            save,
            !saving,
            t.accent,
            t.accent_foreground,
            |state: &mut State, _| state.save_skills(),
        ));
    let list = section("skill-selection-list", tr(lang, "バンドルされたスキル"), t).child(card(
        "skill-selection-list-card",
        rows,
        t,
    ));
    Dialog::new("skill-selection", tr(lang, "スキルを選択"))
        .open(true)
        .width(480.0)
        .fit()
        .child(
            col()
                .key("skill-selection-content")
                .w_full()
                .max_h(480.0)
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .w_full()
                        .padding(16.0)
                        .gap(24.0)
                        .child(every)
                        .child(list)
                        .children(failed),
                )
                .with_scroll_bar(t),
        )
        .footer(actions)
        .on_close(State::close_skill_picker)
        .build(kit, layer);
}

#[cfg(test)]
mod tests {
    use crate::bridge::BridgeCommand;
    use crate::state::{
        ConnectionStatus, DevicePart, Page, SettingsSection, SkillsAction, SkillsReply, State,
    };
    use paseo_protocol::AgentSkillSelection;
    use rune::{Env, Runtime};
    use serde_json::{Value, json};
    use std::sync::mpsc::{Receiver, channel};

    fn page() -> (Runtime<State>, Receiver<BridgeCommand>) {
        let (sender, received) = channel();
        let mut state = State::default();
        state.live_mode = true;
        state.bridge_commands = Some(sender);
        state.connection = ConnectionStatus::Connected {
            endpoint: String::new(),
        };
        state.server_info = Some(crate::state::ServerInfoView {
            server_id: "home".into(),
            features: ["skillManagement".to_owned()].into(),
            ..Default::default()
        });
        state.remote_settings.apply_config(json!({}));
        state.page = Page::Settings;
        state.settings_section = SettingsSection::Tools;
        let rt = Runtime::new(state, crate::view, (1280.0, 1600.0), Env::new(true, 1.0));
        (rt, received)
    }

    fn answer(
        rt: &mut Runtime<State>,
        action: SkillsAction,
        status: Value,
        removals: Option<&str>,
    ) {
        let mut payload = json!({
            "requestId":"r", "state":"up-to-date", "ops":[], "installed":["a", "b"],
            "available":["a", "b"], "selection":{"mode":"all"}
        });
        let fields = payload.as_object_mut().unwrap();
        fields.extend(status.as_object().unwrap().clone());
        let reply = SkillsReply {
            status: serde_json::from_value(payload).unwrap(),
            removals: removals.map(|name| vec![name.to_owned()]),
        };
        rt.update(|state, _| {
            state.apply_device_part("home".into(), DevicePart::Skills(action, Ok(reply)));
        });
        rt.frame(0.1);
    }

    fn asked(received: &Receiver<BridgeCommand>) -> Vec<SkillsAction> {
        let commands = received.try_iter().filter_map(|command| match command {
            BridgeCommand::HostSkills { action, .. } => Some(action),
            _ => None,
        });
        commands.collect()
    }

    #[test]
    fn updates_and_uninstalls_ask_first() {
        let (mut rt, received) = page();
        rt.frame(0.0);
        answer(
            &mut rt,
            SkillsAction::Status,
            json!({"state":"drift", "ops":[{"kind":"update","name":"a"}]}),
            None,
        );
        rt.click("settings-skills-update");
        assert!(asked(&received).is_empty());
        rt.click("skills-update-confirm");
        assert_eq!(asked(&received), [SkillsAction::Reconcile]);
        answer(&mut rt, SkillsAction::Reconcile, json!({}), None);
        assert!(rt.find("settings-skills-update").is_none());
        rt.click("settings-skills");
        rt.click("skills-uninstall-cancel");
        assert!(asked(&received).is_empty());
        rt.click("settings-skills");
        rt.click("skills-uninstall-confirm");
        assert_eq!(asked(&received), [SkillsAction::Uninstall]);
    }

    #[test]
    fn deselecting_a_skill_deletes_it_only_once_agreed() {
        let (mut rt, received) = page();
        rt.frame(0.0);
        answer(&mut rt, SkillsAction::Status, json!({}), None);
        rt.click("settings-skills-choose");
        rt.frame(0.1);
        rt.click("skill-selection-all");
        rt.frame(0.1);
        rt.click("skill-selection-b");
        rt.frame(0.1);
        rt.click("skill-selection-save");
        let save = |confirmed: &[&str]| SkillsAction::Save {
            selection: AgentSkillSelection::Custom {
                skills: vec!["a".into()],
            },
            confirmed: confirmed.iter().map(|name| (*name).to_owned()).collect(),
        };
        assert_eq!(asked(&received), [save(&[])]);
        answer(&mut rt, save(&[]), json!({}), Some("b"));
        rt.click("skills-remove-confirm");
        assert_eq!(asked(&received), [save(&["b"])]);
        answer(&mut rt, save(&["b"]), json!({}), None);
        assert!(rt.find("skill-selection-save").is_none());
    }
}
