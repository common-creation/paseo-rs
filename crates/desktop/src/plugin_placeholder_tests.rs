//! What stands in for a plugin that shows nothing, and what stays while the connection is down.

use std::collections::BTreeMap;
use std::sync::mpsc::Sender;

use paseo_plugin_ui::{HostComponentKind, NeutralNode, NeutralUiTree};
use rune::Runtime;
use serde_json::json;

use crate::bridge::{BridgeCommand, BridgeEvent};
use crate::state::{
    ConnectionStatus, Page, PluginPlaceholder, PluginRuntimeSnapshot, PluginScreenRoute,
    PluginWorkspacePanelSnapshot, State,
};
use crate::tests::{approval_plugin, plugin_approval_live_state, runtime};

const ID: &str = "notes";

fn panel(location: &str, tree: Option<NeutralUiTree>) -> PluginWorkspacePanelSnapshot {
    PluginWorkspacePanelSnapshot {
        locations: vec![location.into()],
        location: location.into(),
        icon: None,
        plugin_id: ID.into(),
        panel_id: "form".into(),
        agent_id: None,
        instance: Default::default(),
        launch: Some(Default::default()),
        workspace_id: String::new(),
        title: "Form".into(),
        modified: false,
        min_width: None,
        tree,
        error: None,
        render_failed: false,
    }
}

/// A plugin whose screen has one text field, with `value` in it.
fn form(value: &str, revision: u64) -> PluginRuntimeSnapshot {
    let tree = NeutralUiTree {
        panel_id: "form".into(),
        instance_id: 1,
        revision,
        root: NeutralNode::Element {
            component: HostComponentKind::TextInput,
            key: Some("input".into()),
            props: BTreeMap::from([("value".into(), json!(value))]),
            style: BTreeMap::new(),
            accessibility_role: None,
            accessibility_label: Some("Note".into()),
            events: BTreeMap::from([("onChangeText".into(), 7)]),
            children: vec![],
        },
        shortcuts: Default::default(),
    };
    PluginRuntimeSnapshot {
        plugin_id: ID.into(),
        themes: Some(Vec::new()),
        panels: vec![panel("screen", Some(tree))],
        ..Default::default()
    }
}

struct App {
    rt: Runtime<State>,
    events: Sender<BridgeEvent>,
    commands: std::sync::mpsc::Receiver<BridgeCommand>,
}

/// The screen of an allowed plugin that has not drawn yet.
fn app() -> App {
    let (mut state, commands) = plugin_approval_live_state();
    state.replace_live_plugins(vec![approval_plugin(ID, "Notes")]);
    state.set_plugin_approval(ID, true);
    state.open_plugin_screen(PluginScreenRoute {
        plugin_id: ID.into(),
        screen_id: "form".into(),
        sidebar_item: None,
        params: BTreeMap::new(),
    });
    let (events, received) = std::sync::mpsc::channel();
    state.bridge_events = Some(received);
    let mut rt = runtime(state);
    rt.frame(0.);
    App {
        rt,
        events,
        commands,
    }
}

impl App {
    fn tell(&mut self, event: BridgeEvent) {
        self.events.send(event).unwrap();
        self.rt.update(|state, tx| {
            crate::live::poll(state, 0., tx);
        });
        self.rt.frame(0.);
    }

    fn draws(&mut self, plugins: Vec<PluginRuntimeSnapshot>) {
        self.tell(BridgeEvent::PluginPanelsUpdated { plugins });
    }

    fn connection(&mut self, status: ConnectionStatus) {
        self.tell(BridgeEvent::ConnectionChanged(status));
    }

    fn reconnect(&mut self) {
        self.connection(ConnectionStatus::Disconnected {
            reason: "gone".into(),
        });
        self.connection(ConnectionStatus::Connected {
            endpoint: "local".into(),
        });
    }

    /// The texts of the fields on screen.
    fn typed(&self) -> Vec<&str> {
        let inputs = self.rt.state.plugin_text_inputs.values();
        let inputs = inputs.filter(|input| !input.waiting);
        inputs.map(|input| input.edit.text.as_str()).collect()
    }

    fn field(&self) -> Option<String> {
        let elements = self.rt.elements().into_iter();
        let mut fields = elements.filter(|el| el.role == "textbox");
        fields.next().and_then(|el| el.key)
    }

    fn type_text(&mut self, text: &str) {
        let field = self.field().expect("a field");
        self.rt.click(&field);
        self.rt
            .key(rune::KeyEvent::from(rune::Key::Text(text.into())));
        self.rt.frame(0.);
    }

    fn sent(&self) -> Vec<(u64, serde_json::Value)> {
        let commands = self.commands.try_iter();
        commands
            .filter_map(|command| match command {
                BridgeCommand::DispatchPluginUiEvent {
                    revision, payload, ..
                } => Some((revision, payload.unwrap())),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn a_screen_waits_for_its_plugin_before_it_is_unavailable() {
    let mut app = app();
    let loading = "plugin-screen-unavailable-loading";
    assert!(app.rt.find(loading).is_some());
    let starting = PluginRuntimeSnapshot {
        plugin_id: ID.into(),
        ..Default::default()
    };
    app.draws(vec![starting]);
    assert!(app.rt.find(loading).is_some());
    let without_it = PluginRuntimeSnapshot {
        panels: Vec::new(),
        ..form("", 1)
    };
    app.draws(vec![without_it]);
    assert!(app.rt.find(loading).is_none());
    assert!(app.rt.find("plugin-screen-unavailable").is_some());

    app.rt
        .update(|state, _| state.set_plugin_approval(ID, false));
    app.rt.frame(0.);
    app.rt.click("plugin-screen-unavailable-allow");
    assert_eq!(app.rt.state.plugin_approval(ID), Some(true));
    app.rt.frame(0.);
    assert!(app.rt.find(loading).is_some());
}

#[test]
fn a_screen_and_what_was_typed_into_it_outlast_the_connection() {
    let mut app = app();
    app.draws(vec![form("", 3)]);
    app.type_text("draft");
    assert_eq!(app.sent(), [(3, json!("draft"))]);
    let mut drawn = form("draft", 4);
    let command = paseo_plugin_ui::SlashCommandContribution {
        name: "note".into(),
        description: String::new(),
        argument_hint: String::new(),
        context: "workspace".into(),
    };
    drawn.composer.slash_commands.push(command);
    app.draws(vec![drawn]);

    app.connection(ConnectionStatus::Disconnected {
        reason: "gone".into(),
    });
    assert!(matches!(app.rt.state.page, Page::PluginScreen(_)));
    let elsewhere = |app: &mut App, id: &str| {
        app.rt.update(|state, _| {
            let Page::PluginScreen(route) = &mut state.page else {
                unreachable!()
            };
            route.params = BTreeMap::from([("record".into(), id.into())]);
            if id.is_empty() {
                route.params.clear();
            }
        });
        app.rt.frame(1.);
        app.rt.frame(1.);
    };
    elsewhere(&mut app, "2");
    app.connection(ConnectionStatus::Disconnected {
        reason: "still gone".into(),
    });
    assert!(app.field().is_none(), "another record was drawn");
    elsewhere(&mut app, "");
    app.type_text("!");
    assert_eq!(app.typed(), ["draft!"]);
    assert!(app.rt.state.visible_error.is_none());
    app.connection(ConnectionStatus::Connected {
        endpoint: "local".into(),
    });
    // The old view stays until the plugin is up again.
    app.draws(Vec::new());
    app.draws(vec![PluginRuntimeSnapshot {
        plugin_id: ID.into(),
        ..Default::default()
    }]);
    assert!(app.field().is_some());
    assert!(app.sent().is_empty());
    // Its commands do not run until then.
    let held = &app.rt.state.plugin_runtime_snapshots[0];
    assert!(held.composer.slash_commands.is_empty());

    app.draws(vec![form("", 1)]);
    assert_eq!(app.typed(), ["draft!"]);
    assert_eq!(app.sent(), [(1, json!("draft!"))]);
    app.draws(vec![form("draft!", 2)]);
    assert!(app.sent().is_empty());
    app.rt.update(|state, _| state.close_plugin_screen());
    assert!(!matches!(app.rt.state.page, Page::PluginScreen(_)));
}

#[test]
fn only_what_the_user_typed_overrides_a_plugin_that_starts_over() {
    let mut app = app();
    app.draws(vec![form("saved", 1)]);
    app.reconnect();
    app.draws(vec![form("changed elsewhere", 1)]);
    assert_eq!(app.typed(), ["changed elsewhere"]);
    assert!(app.sent().is_empty());
}

#[test]
fn what_was_typed_about_one_workspace_is_not_given_to_another() {
    let of = |workspace: &str, revision| {
        let mut plugin = form("", revision);
        plugin.panels[0].workspace_id = workspace.into();
        plugin
    };
    let mut app = app();
    app.draws(vec![of("a", 1)]);
    app.type_text("draft");
    assert_eq!(app.sent().len(), 1);
    app.reconnect();
    app.draws(vec![of("b", 1)]);
    assert_eq!(app.typed(), [""]);
    assert!(app.sent().is_empty());
}

#[test]
fn what_was_typed_waits_while_the_plugin_loads_its_record_and_is_for_that_one() {
    for same in [true, false] {
        let mut app = app();
        app.draws(vec![form("", 1)]);
        app.type_text("draft");
        assert_eq!(app.sent().len(), 1);
        app.reconnect();
        if !same {
            app.rt.update(|state, _| {
                let Page::PluginScreen(route) = &mut state.page else {
                    unreachable!()
                };
                route.params.insert("record".into(), "2".into());
            });
        }
        let mut loading = form("", 1);
        loading.panels[0].tree.as_mut().unwrap().root = NeutralNode::Empty;
        app.draws(vec![loading]);
        assert!(app.typed().is_empty());
        app.draws(vec![form("", 2)]);
        assert_eq!(app.typed(), [if same { "draft" } else { "" }]);
        assert_eq!(app.sent().len(), usize::from(same));
    }
}

#[test]
fn a_closed_tab_takes_what_was_typed_into_it_along() {
    let mut app = app();
    let tab = crate::state::WorkspaceTab::PluginPanel {
        plugin_id: ID.into(),
        panel_id: "form".into(),
        agent_id: None,
        instance: Default::default(),
    };
    app.rt.update(|state, _| {
        state.workspaces = State::default().workspaces;
        state.selected_workspace = state.workspaces[0].id.clone();
        state.page = Page::Workspace;
        crate::state::open_plugin_panel_tab(state, ID, "form");
    });
    let mut drawn = form("", 1);
    drawn.panels[0].location = "workspace".into();
    drawn.panels[0].workspace_id = app.rt.state.selected_workspace.clone();
    app.draws(vec![drawn]);
    app.type_text("draft");
    app.connection(ConnectionStatus::Disconnected {
        reason: "gone".into(),
    });
    assert_eq!(app.typed(), ["draft"]);
    app.rt
        .update(|state, _| crate::state::remove_workspace_tab(state, &tab));
    assert!(app.typed().is_empty());
}

#[test]
fn each_agents_panel_gets_back_its_own_text() {
    // The agents of the panels, by their instances.
    let of = |agents: [(&str, u64); 2]| {
        let mut plugin = form("", 1);
        let first = plugin.panels.remove(0);
        plugin.panels = agents
            .map(|(agent, instance)| {
                let mut panel = first.clone();
                panel.location = "agent".into();
                panel.agent_id = Some(agent.into());
                panel.tree.as_mut().unwrap().instance_id = instance;
                panel
            })
            .into();
        plugin
    };
    let mut app = app();
    app.draws(vec![of([("a", 1), ("b", 2)])]);
    app.rt.update(|state, _| {
        for (input, text) in state
            .plugin_text_inputs
            .values_mut()
            .zip(["for a", "for b"])
        {
            input.edit.replace_text(text.to_owned());
            input.typed = true;
        }
    });
    app.reconnect();
    app.draws(vec![of([("b", 1), ("a", 2)])]);
    assert_eq!(app.typed(), ["for b", "for a"]);
}

#[test]
fn an_undecided_plugin_loads_until_the_plugins_are_listed() {
    let (mut state, _commands) = plugin_approval_live_state();
    assert_eq!(state.plugin_placeholder(ID), PluginPlaceholder::Loading);
    state.replace_live_plugins(vec![approval_plugin(ID, "Notes")]);
    assert_eq!(state.plugin_placeholder(ID), PluginPlaceholder::Unavailable);
}

#[test]
fn a_plugin_that_was_blocked_or_removed_meanwhile_is_let_go() {
    let mut blocked = app();
    blocked.draws(vec![form("", 1)]);
    blocked.connection(ConnectionStatus::Disconnected {
        reason: "gone".into(),
    });
    assert!(blocked.field().is_some());
    blocked
        .rt
        .update(|state, _| state.set_plugin_approval(ID, false));
    blocked.rt.frame(0.);
    assert!(blocked.field().is_none());
    assert!(
        blocked
            .rt
            .find("plugin-screen-unavailable-blocked")
            .is_some()
    );

    let mut unlisted = app();
    unlisted.draws(vec![form("", 1)]);
    unlisted.reconnect();
    unlisted.tell(BridgeEvent::PluginListUnavailable);
    assert!(unlisted.field().is_none());
    assert_eq!(
        unlisted.rt.state.plugin_placeholder(ID),
        PluginPlaceholder::Unavailable
    );

    let mut removed = app();
    removed.draws(vec![form("", 1)]);
    removed.reconnect();
    assert!(removed.field().is_some());
    removed
        .rt
        .update(|state, _| state.replace_live_plugins(Vec::new()));
    removed.rt.frame(0.);
    assert!(removed.field().is_none());
    assert!(removed.rt.find("plugin-screen-unavailable").is_some());
}

#[test]
fn the_tab_of_a_blocked_plugin_offers_to_allow_it() {
    let App { mut rt, .. } = app();
    rt.update(|state, _| {
        state.workspaces = State::default().workspaces;
        state.selected_workspace = state.workspaces[0].id.clone();
        state.page = Page::Workspace;
        crate::state::open_plugin_panel_tab(state, ID, "form");
    });
    rt.frame(0.);
    assert_eq!(
        rt.state
            .plugin_panel_title(ID, "form", None, &Default::default()),
        "Notes"
    );
    rt.update(|state, _| state.set_plugin_approval(ID, false));
    rt.frame(0.);
    assert_eq!(
        rt.state
            .plugin_panel_title(ID, "form", None, &Default::default()),
        "このデバイスでブロックされています"
    );
    rt.click("live-plugin-panels-empty-allow");
    rt.frame(0.);
    assert_eq!(rt.state.plugin_approval(ID), Some(true));
    assert!(rt.find("live-plugin-panels-empty-loading").is_some());
}

#[test]
fn a_broken_panel_is_retried_alone() {
    let mut app = app();
    let mut broken = form("", 1);
    broken.panels[0].tree = None;
    broken.panels[0].error = Some("boom".into());
    broken.panels[0].render_failed = true;
    app.draws(vec![broken]);
    app.rt.click("live-plugin-panel-retry-notes-form");
    assert!(app.commands.try_iter().any(|command| command
        == BridgeCommand::RetryPluginPanel {
            plugin_id: ID.into(),
            panel_id: "form".into(),
            agent_id: None,
            instance: Default::default(),
            location: "screen".into(),
        }));
}
