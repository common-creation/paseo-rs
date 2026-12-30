use super::*;
use paseo_plugin_ui::LayoutIntent::{Background, New, Reveal};

const WS: &str = "ws-paseo";
const HIDDEN: &str = "ws-plugins";
const PLUGIN: &str = "p";

fn arrange(s: &mut State, ws: &str, command: Value) -> Arranged {
    let command = serde_json::from_value(command).unwrap();
    s.arrange_workspace(ws, PLUGIN, command)
}

fn open(s: &mut State, ws: &str, panel: &str, params: Value, options: Value) -> Arranged {
    let mut command = json!({
        "type": "open",
        "panelId": panel,
        "params": params,
        "intent": "reveal",
        "placement": { "type": "focused" },
    });
    let options = options.as_object().unwrap().clone();
    command.as_object_mut().unwrap().extend(options);
    arrange(s, ws, command)
}

/// Opens one of the plugin's own panels, as its runtime asks for it.
fn review(
    s: &mut State,
    ws: &str,
    key: &str,
    intent: LayoutIntent,
    page: u32,
) -> LayoutTabLocation {
    let command = LayoutCommand::Open {
        panel_id: "p/review".into(),
        launch: PanelLaunch {
            agent_id: None,
            params: [("page".to_owned(), json!(page))].into(),
            key: Some(key.into()),
        },
        intent,
        placement: LayoutPlacement::Focused,
        locations: Some(vec!["workspace".into(), "explorer".into()]),
    };
    s.arrange_workspace(ws, PLUGIN, command).unwrap().unwrap()
}

fn error(done: Arranged) -> String {
    match done {
        Err(LayoutError::Rejected(message)) => message,
        done => panic!("{done:?}"),
    }
}

fn read(s: &State, ws: &str) -> LayoutState {
    s.read_layout(ws).unwrap()
}

fn tab<'a>(layout: &'a LayoutState, id: &str) -> &'a LayoutTab {
    layout.tabs.iter().find(|tab| tab.id == id).unwrap()
}

#[test]
fn a_layout_tells_its_panes_and_tabs() {
    let mut s = State::default();
    let layout = read(&s, WS);
    assert_eq!(layout.panes.len(), 1);
    assert_eq!(layout.panes[0].kind, "main");
    assert_eq!(layout.focused_pane_id.as_deref(), Some("0"));
    assert_eq!(layout.focused_tab_id.as_deref(), Some("tab-agent-claude"));
    assert!(!layout.explorer.visible);
    let agent = tab(&layout, "tab-agent-claude");
    assert_eq!(agent.panel_id, "paseo/agent");
    assert_eq!(agent.params["agentId"], "agent-claude");
    assert_eq!(agent.title, s.workspaces[0].agents[0].title);
    // The Explorer's tabs are there while it is hidden, its pane is not.
    let files = tab(&layout, "files");
    assert_eq!(
        (&*files.pane_id, &*files.panel_id),
        ("explorer", "paseo/files")
    );
    assert_eq!(files.locations, ["explorer"]);

    s.toggle_explorer();
    let layout = read(&s, WS);
    let explorer = layout.panes.last().unwrap();
    assert_eq!((&*explorer.id, explorer.kind), ("explorer", "explorer"));
    assert_eq!(explorer.tab_ids, ["files", "changes"]);
    assert_eq!(explorer.active_tab_id.as_deref(), Some("files"));
    assert!(s.read_layout("missing").is_none());
}

#[test]
fn a_panel_is_opened_once_for_each_identity() {
    for ws in [WS, HIDDEN] {
        let mut s = State::default();
        let agent = read(&s, ws).focused_tab_id;
        let first = review(&mut s, ws, "7", Reveal, 1);
        assert_eq!(read(&s, ws).focused_tab_id, Some(first.tab_id.clone()));
        let other = review(&mut s, ws, "8", Background, 1);
        assert_ne!(other.tab_id, first.tab_id);
        assert_eq!(read(&s, ws).focused_tab_id, Some(first.tab_id.clone()));
        // Another one of the same identity stands beside it.
        let copy = review(&mut s, ws, "7", New, 5);
        assert_ne!(copy.tab_id, first.tab_id);
        assert_eq!(read(&s, ws).focused_tab_id, Some(copy.tab_id.clone()));

        assert_eq!(review(&mut s, ws, "7", Background, 2), first);
        let layout = read(&s, ws);
        assert_eq!(layout.focused_tab_id, Some(copy.tab_id.clone()));
        assert_eq!(tab(&layout, &first.tab_id).params["page"], 2);
        assert_eq!(tab(&layout, &copy.tab_id).params["page"], 5);
        assert_eq!(tab(&layout, &first.tab_id).panel_id, "p/review");
        let target = PluginPanelTarget {
            panel_id: "review".into(),
            agent_id: None,
            instance: PanelInstance {
                key: Some("7".into()),
                copy: 0,
            },
        };
        let key = (ws.to_owned(), PLUGIN.to_owned(), target);
        assert_eq!(s.panel_openings[&key].revision, 2);

        for tab in [&copy, &other, &first] {
            arrange(&mut s, ws, json!({ "type": "close", "tabId": tab.tab_id })).unwrap();
        }
        let layout = read(&s, ws);
        assert!(layout.tabs.iter().all(|tab| tab.panel_id != "p/review"));
        assert_eq!(layout.focused_tab_id, agent, "{ws}");
    }
}

#[test]
fn an_identity_without_the_agent_moves_the_tab_to_the_other_agent() {
    let mut s = State::default();
    let launch = |agent: &str| json!({ "agentId": agent, "key": "one", "locations": ["workspace", "explorer"] });
    for (placement, pane) in [("focused", "0"), ("explorer", "explorer")] {
        let mut ids = Vec::new();
        for agent in ["agent-claude", "agent-review"] {
            let mut options = launch(agent);
            options["placement"] = json!({ "type": placement });
            let panel = format!("p/{placement}");
            let done = open(&mut s, WS, &panel, json!({}), options)
                .unwrap()
                .unwrap();
            assert_eq!(done.pane_id, pane);
            ids.push(done.tab_id);
        }
        let layout = read(&s, WS);
        assert_eq!(ids[0], ids[1]);
        let same = layout.tabs.iter().filter(|tab| tab.id == ids[0]);
        assert_eq!(same.count(), 1);
        assert_eq!(tab(&layout, &ids[0]).params["agentId"], "agent-review");
        let mut openings = s.panel_openings.iter();
        let opening = openings.find(|((_, _, target), _)| target.panel_id == placement);
        assert_eq!(opening.unwrap().1.revision, 2);

        // Another one is a tab of its own, for whichever agent it is.
        let mut options = launch("agent-claude");
        options["placement"] = json!({ "type": placement });
        options["intent"] = json!("new");
        let another = open(&mut s, WS, &format!("p/{placement}"), json!({}), options);
        let another = another.unwrap().unwrap().tab_id;
        assert_ne!(another, ids[0]);
        let layout = read(&s, WS);
        assert_eq!(tab(&layout, &another).params["agentId"], "agent-claude");
        assert_eq!(tab(&layout, &ids[0]).params["agentId"], "agent-review");
    }
}

#[test]
fn a_panel_opened_from_a_menu_takes_the_tab_of_its_identity() {
    let mut s = State::default();
    let target = |agent: &str| PluginPanelTarget {
        panel_id: "one".into(),
        agent_id: Some(agent.into()),
        instance: PanelInstance {
            key: Some("k".into()),
            copy: 0,
        },
    };
    for agent in ["agent-claude", "agent-review"] {
        crate::state::open_targeted_panel_tab(
            &mut s,
            PLUGIN,
            target(agent),
            Default::default(),
            false,
        );
    }
    let layout = read(&s, WS);
    let mut tabs = layout.tabs.iter().filter(|tab| tab.panel_id == "p/one");
    assert_eq!(tabs.next().unwrap().params["agentId"], "agent-review");
    assert!(tabs.next().is_none());
}

#[test]
fn a_placement_decides_where_a_new_tab_goes() {
    for ws in [WS, HIDDEN] {
        let mut s = State::default();
        let main = read(&s, ws).focused_tab_id;
        let at = |placement: Value| json!({ "intent": "background", "placement": placement });
        let split = at(json!({ "type": "split", "paneId": "0", "side": "right", "size": 0.25 }));
        let file = json!({ "path": "src/a.rs", "lineStart": 3 });
        let file = open(&mut s, ws, "paseo/file", file, split)
            .unwrap()
            .unwrap();
        let layout = read(&s, ws);
        assert_eq!(layout.focused_tab_id, main);
        assert_eq!(layout.panes.len(), 2);
        assert_eq!(layout.panes[1].id, file.pane_id);
        assert_eq!(layout.panes[1].active_tab_id, Some(file.tab_id.clone()));
        assert_eq!(tab(&layout, &file.tab_id).params["lineStart"], 3);
        let SplitNode::Group { sizes, .. } = &s.workspace_tabs[ws].root else {
            panic!()
        };
        assert_eq!(sizes, &[0.75, 0.25]);

        let beside = at(json!({ "type": "beside" }));
        let diff = open(&mut s, ws, "paseo/diff", json!({}), beside)
            .unwrap()
            .unwrap();
        assert_eq!(read(&s, ws).panes.len(), 3);
        assert_eq!(read(&s, ws).focused_tab_id, main);
        // An open one stays where it is.
        let again = at(json!({ "type": "pane", "paneId": "0" }));
        let done = open(&mut s, ws, "paseo/diff", json!({}), again).unwrap();
        assert_eq!(done, Some(diff.clone()));

        // A move takes the focus along, and leaves no empty pane.
        let to = |placement: Value| json!({ "type": "move", "tabId": diff.tab_id, "placement": placement });
        let moved = to(json!({ "type": "pane", "paneId": file.pane_id }));
        let moved = arrange(&mut s, ws, moved).unwrap().unwrap();
        assert_eq!(moved.pane_id, file.pane_id);
        let layout = read(&s, ws);
        assert_eq!(layout.panes.len(), 2);
        assert_eq!(layout.focused_tab_id, Some(diff.tab_id.clone()));

        // Into the Explorer, which stays hidden, and back.
        let moved = arrange(&mut s, ws, to(json!({ "type": "explorer" }))).unwrap();
        assert_eq!(moved.unwrap().pane_id, "explorer");
        assert!(!s.explorer_open());
        assert_eq!(
            s.explorer_selected(ws).as_ref().map(tab_id),
            Some(diff.tab_id.clone())
        );
        arrange(&mut s, ws, json!({ "type": "focus", "tabId": main })).unwrap();
        let moved = arrange(&mut s, ws, to(json!({ "type": "focused" }))).unwrap();
        assert_eq!(moved.unwrap().pane_id, "0");
        assert_eq!(s.explorer_selected(ws), Some(ExplorerTab::Files));

        let close = json!({ "type": "closePane", "paneId": file.pane_id });
        arrange(&mut s, ws, close).unwrap();
        if ws == WS {
            // As when the user closes it.
            assert!(s.tab_actions.asks_to_close());
            continue;
        }
        let layout = read(&s, ws);
        assert_eq!(layout.panes.len(), 1);
        assert!(layout.tabs.iter().all(|tab| tab.id != file.tab_id));
        // The last one stays.
        let close = json!({ "type": "closePane", "paneId": "0" });
        arrange(&mut s, ws, close).unwrap();
        assert_eq!(read(&s, ws), layout);
    }
}

#[test]
fn the_only_tab_of_a_pane_can_move_beside_it() {
    for ws in [WS, HIDDEN] {
        let mut s = State::default();
        let beside = json!({ "placement": { "type": "beside" } });
        let diff = open(&mut s, ws, "paseo/diff", json!({}), beside)
            .unwrap()
            .unwrap();
        let split = json!({ "type": "split", "paneId": diff.pane_id, "side": "bottom" });
        let command = json!({ "type": "move", "tabId": diff.tab_id, "placement": split });
        let moved = arrange(&mut s, ws, command).unwrap().unwrap();
        assert_ne!(moved.pane_id, diff.pane_id);
        let layout = read(&s, ws);
        assert_eq!(layout.panes.len(), 3, "{ws}");
        assert_eq!(layout.focused_tab_id, Some(diff.tab_id));
        let left = layout
            .panes
            .iter()
            .find(|pane| pane.id == diff.pane_id)
            .unwrap();
        let left = tab(&layout, left.active_tab_id.as_ref().unwrap());
        assert_eq!(left.panel_id, "paseo/new_tab");
        // The next tab takes its place.
        let at = json!({ "placement": { "type": "pane", "paneId": diff.pane_id } });
        let file = open(&mut s, ws, "paseo/file", json!({ "path": "a" }), at);
        let layout = read(&s, ws);
        let pane = layout.panes.iter().find(|pane| pane.id == diff.pane_id);
        assert_eq!(pane.unwrap().tab_ids, [file.unwrap().unwrap().tab_id]);
    }
}

#[test]
fn a_tab_of_the_explorer_shows_it() {
    let mut s = State::default();
    let main = read(&s, WS).focused_tab_id;
    let background = json!({ "intent": "background" });
    let done = open(&mut s, WS, "paseo/changes", json!({}), background).unwrap();
    assert_eq!(done.unwrap().pane_id, "explorer");
    assert!(!s.explorer_open());
    s.explorer_model_mut().list_file("src/main.rs");
    let reveal = json!({ "reveal": "src\\main.rs" });
    open(&mut s, WS, "paseo/files", reveal, json!({})).unwrap();
    assert!(s.explorer_open());
    assert_eq!(s.explorer_tab(), ExplorerTab::Files);
    let selected = s.explorer_model().unwrap().selected.clone();
    assert_eq!(selected.as_deref(), Some("src/main.rs"));
    // The keys stay in the workspace.
    let explorer = json!({ "placement": { "type": "explorer" } });
    let diff = open(&mut s, WS, "paseo/diff", json!({}), explorer)
        .unwrap()
        .unwrap();
    assert_eq!(read(&s, WS).focused_tab_id, main);
    assert_eq!(tab_id(&s.explorer_tab()), diff.tab_id);
    arrange(&mut s, WS, json!({ "type": "close", "tabId": diff.tab_id })).unwrap();
    assert_eq!(s.explorer_tab(), ExplorerTab::Changes);

    // Each workspace has its own, which a command shows or hides without going there.
    let simple = |s: &mut State, ws: &str, kind: &str| {
        arrange(s, ws, json!({ "type": kind })).unwrap();
        let layout = read(s, ws);
        let listed = layout.panes.iter().any(|pane| pane.id == "explorer");
        assert_eq!(layout.explorer.visible, listed);
        listed
    };
    assert!(!simple(&mut s, WS, "hideExplorer"));
    assert!(simple(&mut s, HIDDEN, "toggleExplorer"));
    assert!(!read(&s, WS).explorer.visible);
    assert!(simple(&mut s, WS, "toggleExplorer"));
    assert!(simple(&mut s, WS, "showExplorer"));
    for ws in [WS, HIDDEN] {
        let close = json!({ "type": "closePane", "paneId": "explorer" });
        arrange(&mut s, ws, close).unwrap();
        assert!(!read(&s, ws).explorer.visible);
        assert!(simple(&mut s, ws, "showExplorer"));
    }
    // A narrow window has room for one, of the workspace on screen.
    s.narrow_window.set(Some(true));
    assert!(!simple(&mut s, HIDDEN, "showExplorer"));
    assert!(!read(&s, WS).explorer.visible);
    assert!(simple(&mut s, WS, "showExplorer"));
    assert!(!simple(&mut s, WS, "hideExplorer"));
    // Behind another page it stays as it is.
    s.page = Page::Schedules;
    assert!(!simple(&mut s, WS, "showExplorer"));
    s.page = Page::Workspace;
    assert!(simple(&mut s, WS, "showExplorer"));
    // A tab beside it comes to the front, unless it opens in the background.
    let background = json!({ "intent": "background" });
    let path = json!({ "path": "a" });
    open(&mut s, WS, "paseo/file", path.clone(), background).unwrap();
    assert!(s.explorer_open());
    open(&mut s, WS, "paseo/file", path, json!({})).unwrap();
    assert!(!s.explorer_open());
    s.narrow_window.set(Some(false));
    assert!(read(&s, WS).explorer.visible);
}

#[test]
fn what_a_layout_does_not_allow_is_refused() {
    let mut s = State::default();
    let before = read(&s, WS);
    let at = |placement: Value| json!({ "placement": placement });
    let split = |pane: &str| at(json!({ "type": "split", "paneId": pane, "side": "top" }));
    let browser = json!({ "browserId": "b" });
    let refused = [
        (
            "paseo/files",
            json!({}),
            at(json!({ "type": "beside" })),
            "Panel \"paseo/files\" does not allow a main pane",
        ),
        (
            "paseo/browser",
            browser,
            at(json!({ "type": "explorer" })),
            "Panel \"paseo/browser\" does not allow the Explorer",
        ),
        (
            "paseo/diff",
            json!({}),
            split("explorer"),
            "The Explorer cannot be split",
        ),
        (
            "paseo/diff",
            json!({}),
            split("9"),
            "Pane \"9\" does not exist",
        ),
        (
            "paseo/draft",
            json!({}),
            json!({}),
            "Panel \"paseo/draft\" is not registered",
        ),
        (
            "other/panel",
            json!({}),
            json!({}),
            "Panel \"other/panel\" is not registered",
        ),
    ];
    for (panel, params, options, message) in refused {
        assert_eq!(error(open(&mut s, WS, panel, params, options)), message);
    }
    for (panel, params) in [
        ("paseo/diff", json!({ "extra": 1 })),
        ("paseo/agent", json!({})),
        ("paseo/agent", json!({ "agentId": " " })),
        ("paseo/terminal", json!({ "terminalId": 1 })),
        ("paseo/files", json!({ "reveal": "../secret" })),
        ("paseo/files", json!({ "reveal": "/etc" })),
        ("paseo/file", json!({ "path": "a", "lineEnd": 2 })),
        (
            "paseo/file",
            json!({ "path": "a", "lineStart": 3, "lineEnd": 2 }),
        ),
        ("paseo/file", json!({ "path": "a", "lineStart": 1.5 })),
    ] {
        let expected = format!("Panel \"{panel}\" does not accept these params");
        assert_eq!(error(open(&mut s, WS, panel, params, json!({}))), expected);
    }
    let gone = json!({ "type": "move", "tabId": "gone", "placement": { "type": "beside" } });
    assert_eq!(error(arrange(&mut s, WS, gone)), "Tab \"gone\" is not open");
    for command in [
        json!({ "type": "focus", "tabId": "gone" }),
        json!({ "type": "close", "tabId": "gone" }),
        json!({ "type": "closePane", "paneId": "gone" }),
    ] {
        arrange(&mut s, WS, command).unwrap();
    }
    assert_eq!(read(&s, WS), before);
}

#[test]
fn closing_asks_about_unsaved_work() {
    let mut s = State::default();
    let ids = |s: &State, ws: &str| read(s, ws).tabs.len();
    // Something the user has open stays open while tabs come.
    s.open_menu = Some(ShellMenu::Workspace);
    let terminal = json!({ "terminalId": "t" });
    let beside = json!({ "placement": { "type": "beside" } });
    let tab = open(&mut s, WS, "paseo/terminal", terminal.clone(), beside);
    let tab = tab.unwrap().unwrap();
    assert_eq!(s.open_menu, Some(ShellMenu::Workspace));
    let count = ids(&s, WS);
    arrange(&mut s, WS, json!({ "type": "close", "tabId": tab.tab_id })).unwrap();
    assert!(s.tab_actions.asks_to_close());
    assert_eq!(ids(&s, WS), count);

    // There is no place to ask about a workspace that is not shown.
    let mut s = State::default();
    let tab = open(&mut s, HIDDEN, "paseo/terminal", terminal, json!({}));
    let tab = tab.unwrap().unwrap();
    let count = ids(&s, HIDDEN);
    arrange(
        &mut s,
        HIDDEN,
        json!({ "type": "close", "tabId": tab.tab_id }),
    )
    .unwrap();
    assert!(!s.tab_actions.asks_to_close());
    assert_eq!(ids(&s, HIDDEN), count);
}

#[test]
fn what_a_plugin_opened_is_restored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop-layout.json");
    let restart = || {
        let mut s = State::default();
        s.set_layout_store_path(&path);
        s.connect_layout("srv", "local mock endpoint");
        s.replace_live_workspaces(s.workspaces.clone());
        s
    };
    let mut s = restart();
    review(&mut s, WS, "7", Reveal, 3);
    review(&mut s, WS, "7", New, 4);
    review(&mut s, HIDDEN, "7", Background, 5);
    s.flush_layout();
    let restored = restart();
    for ws in [WS, HIDDEN] {
        let of_plugin = |s: &State| -> Vec<_> {
            let tabs = read(s, ws).tabs.into_iter();
            tabs.filter(|tab| tab.panel_id == "p/review").collect()
        };
        assert_eq!(of_plugin(&restored), of_plugin(&s));
        assert!(!of_plugin(&restored).is_empty());
    }
}

#[test]
fn a_registered_panel_of_another_plugin_opens_as_its_plugin_resolved_it() {
    let mut s = State::default();
    crate::scenes::live_plugin_panel_scene(&mut s);
    let panel = "local-example/counter";
    let resolved = json!({ "key": "7", "locations": ["workspace"] });
    let params = json!({ "pr": "7" });
    let done = open(&mut s, WS, panel, params.clone(), resolved.clone());
    let layout = read(&s, WS);
    let opened = tab(&layout, &done.unwrap().unwrap().tab_id);
    assert_eq!(opened.panel_id, panel);
    assert_eq!(json!(opened.params), params);
    // One that its plugin did not resolve, or that shows no more, is not there.
    let unknown = format!("Panel \"{panel}\" is not registered");
    assert_eq!(
        error(open(&mut s, WS, panel, params.clone(), json!({}))),
        unknown
    );
    s.plugin_runtime_snapshots.clear();
    assert_eq!(error(open(&mut s, WS, panel, params, resolved)), unknown);
}

#[test]
fn the_diff_of_a_commit_is_open_once_and_not_restored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop-layout.json");
    let restart = || {
        let mut s = State::default();
        s.set_layout_store_path(&path);
        s.connect_layout("srv", "local mock endpoint");
        s.replace_live_workspaces(s.workspaces.clone());
        s
    };
    let mut s = restart();
    let panel = "paseo/commit-diff";
    let sha = json!({ "sha": "0123456789abcdef" });
    let opened = open(&mut s, WS, panel, sha.clone(), json!({})).unwrap();
    let id = opened.unwrap().tab_id;
    let layout = read(&s, WS);
    let shown = tab(&layout, &id);
    assert_eq!(shown.panel_id, panel);
    assert_eq!(json!(shown.params), sha);
    assert_eq!(shown.title, "0123456");
    assert_eq!(shown.locations, ["workspace", "explorer"]);
    let again = open(&mut s, WS, panel, sha, json!({})).unwrap();
    assert_eq!(again.unwrap().tab_id, id);
    let other = open(&mut s, WS, panel, json!({ "sha": "fedcba" }), json!({}));
    assert_ne!(other.unwrap().unwrap().tab_id, id);
    for params in [
        json!({}),
        json!({ "sha": 1 }),
        json!({ "sha": "a", "path": "b" }),
    ] {
        let refused = error(open(&mut s, WS, panel, params, json!({})));
        assert!(refused.contains("does not accept"), "{refused}");
    }
    // The commits themselves stay listed.
    s.toggle_commits();
    assert!(s.commits_open());
    s.flush_layout();
    let mut restored = restart();
    let tabs = read(&restored, WS).tabs;
    assert!(tabs.iter().all(|tab| tab.panel_id != panel));
    crate::state::select_workspace(&mut restored, WS);
    assert!(restored.commits_open());
}

#[test]
fn a_built_in_panel_opens_in_one_more_tab_when_a_new_one_is_asked_for() {
    let new = || json!({ "intent": "new" });
    let beside = || json!({ "intent": "new", "placement": { "type": "beside" } });
    for ws in [WS, HIDDEN] {
        let mut s = State::default();
        for (panel, params) in [
            ("file", json!({ "path": "src/main.rs" })),
            ("diff", json!({})),
            ("commit-diff", json!({ "sha": "0123456789" })),
            ("pull-request", json!({})),
            (
                "subagent",
                json!({ "parentAgentId": "agent-claude", "subagentId": "c" }),
            ),
        ] {
            let panel = &format!("paseo/{panel}");
            let first = open(&mut s, ws, panel, params.clone(), json!({}));
            let first = first.unwrap().unwrap();
            let second = open(&mut s, ws, panel, params.clone(), new()).unwrap();
            let second = second.unwrap();
            let third = open(&mut s, ws, panel, params.clone(), beside()).unwrap();
            let third = third.unwrap();
            let ids = [&first, &second, &third].map(|at| at.tab_id.clone());
            let layout = read(&s, ws);
            let tabs = ids.each_ref().map(|id| tab(&layout, id));
            assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2]);
            assert_eq!(layout.focused_tab_id.as_ref(), Some(&ids[2]), "{panel}");
            for tab in tabs {
                assert_eq!(tab.panel_id, *panel);
                assert_eq!(json!(tab.params), params);
                assert_eq!(tab.title, tabs[0].title);
                assert_eq!(tab.locations, tabs[0].locations);
            }
            // The first one of them shows again, and what is left when that is gone.
            for id in &ids {
                let shown = open(&mut s, ws, panel, params.clone(), json!({})).unwrap();
                assert_eq!(shown.unwrap().tab_id, *id, "{panel}");
                assert_eq!(read(&s, ws).focused_tab_id.as_ref(), Some(id));
                arrange(&mut s, ws, json!({ "type": "close", "tabId": id })).unwrap();
            }
            assert!(read(&s, ws).tabs.iter().all(|tab| tab.panel_id != *panel));
        }
        // An agent has one tab.
        let agent = read(&s, ws).tabs[0].clone();
        assert_eq!(agent.panel_id, "paseo/agent");
        let again = open(&mut s, ws, "paseo/agent", json!(agent.params), new());
        assert_eq!(again.unwrap().unwrap().tab_id, agent.id);
    }
}

#[test]
fn each_tab_of_a_file_is_edited_on_its_own() {
    let mut s = State::default();
    let params = |line: u32| json!({ "path": "src/main.rs", "lineStart": line });
    let first = open(&mut s, WS, "paseo/file", params(3), json!({}));
    let first = first.unwrap().unwrap().tab_id;
    let new = json!({ "intent": "new" });
    let second = open(&mut s, WS, "paseo/file", params(9), new).unwrap();
    let second = second.unwrap().tab_id;
    let layout = read(&s, WS);
    assert_eq!(tab(&layout, &first).params["lineStart"], 3);
    assert_eq!(tab(&layout, &second).params["lineStart"], 9);
    assert_eq!(s.shown_file(), Some(("src/main.rs", Some((9, 9)))));

    crate::state::file_tab::make_shown_file_dirty(&mut s);
    let layout = read(&s, WS);
    assert!(tab(&layout, &second).modified && !tab(&layout, &first).modified);

    // Both follow the file when it is renamed.
    s.rename_file_tabs(WS, "src", "lib");
    let layout = read(&s, WS);
    let files = layout.tabs.iter();
    let files: Vec<_> = files.filter(|tab| tab.panel_id == "paseo/file").collect();
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|tab| tab.params["path"] == "lib/main.rs"));
    assert!(!files[0].modified && files[1].modified);

    // Only the one with the edits asks.
    let [first, second] = [0, 1].map(|index| files[index].id.clone());
    arrange(&mut s, WS, json!({ "type": "close", "tabId": first })).unwrap();
    assert!(s.file_discard.is_none());
    assert_eq!(s.files.len(), 1);
    arrange(&mut s, WS, json!({ "type": "close", "tabId": second })).unwrap();
    assert!(s.file_discard.is_some() || s.tab_actions.asks_to_close());
    assert_eq!(s.files.len(), 1);
}

#[test]
fn the_tabs_of_one_file_are_restored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop-layout.json");
    let restart = || {
        let mut s = State::default();
        s.set_layout_store_path(&path);
        s.connect_layout("srv", "local mock endpoint");
        s.replace_live_workspaces(s.workspaces.clone());
        s
    };
    let mut s = restart();
    for (panel, params) in [
        ("paseo/file", json!({ "path": "src/main.rs" })),
        ("paseo/diff", json!({})),
        ("paseo/pull-request", json!({})),
    ] {
        for placement in ["focused", "explorer"] {
            let options = json!({ "intent": "new", "placement": { "type": placement } });
            open(&mut s, WS, panel, params.clone(), options)
                .unwrap()
                .unwrap();
        }
    }
    s.flush_layout();
    let ids = |s: &State| -> Vec<_> {
        let tabs = read(s, WS).tabs.into_iter();
        tabs.map(|tab| (tab.pane_id, tab.id)).collect()
    };
    let restored = ids(&restart());
    assert_eq!(restored, ids(&s));
    let copies = restored.iter().filter(|(_, id)| id.ends_with(":copy:1"));
    assert_eq!(copies.count(), 3);
}

#[test]
fn two_tabs_of_a_diff_are_beside_each_other() {
    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    let options = json!({ "intent": "new", "placement": { "type": "beside" } });
    open(&mut s, WS, "paseo/diff", json!({}), options)
        .unwrap()
        .unwrap();
    let mut rt = rune::Runtime::new(s, crate::view, (1600., 900.), rune::Env::new(true, 1.));
    rt.frame(0.016);
    rt.frame(0.016);
    let triggers = |rt: &rune::Runtime<State>| {
        let elements = rt.elements().into_iter();
        let menus = elements.filter(|el| {
            let key = el.key.as_deref();
            key.is_some_and(|key| key.starts_with("working-diff-status-trigger"))
        });
        menus.count()
    };
    assert_eq!(triggers(&rt), 2);
    use crate::explorer::DiffDocument::Working;
    // Each folds its files on its own.
    rt.state.toggle_diff_file(1, "src/lib.rs");
    let model = rt.state.explorer_model().unwrap();
    let folded = |tab| {
        let view = model.view(&Working(tab));
        view.is_some_and(|view| view.collapsed.contains("src/lib.rs"))
    };
    assert!(folded(1) && !folded(0));
    rt.frame(0.032);
    let headers = rt.elements().into_iter();
    let headers = headers.filter(|el| el.key.as_deref() == Some("working-diff-header-src/lib.rs"));
    assert_eq!(headers.count(), 2);
}

#[test]
fn a_closed_tab_does_not_come_back_while_another_one_shows_the_same() {
    let mut s = State::default();
    let params = json!({ "path": "src/main.rs" });
    let mut ids = Vec::new();
    for _ in 0..2 {
        let new = json!({ "intent": "new" });
        let opened = open(&mut s, WS, "paseo/file", params.clone(), new);
        ids.push(opened.unwrap().unwrap().tab_id);
    }
    for id in ids.iter().rev() {
        assert!(!crate::closed_tabs::reopen(&mut s));
        arrange(&mut s, WS, json!({ "type": "close", "tabId": id })).unwrap();
    }
    assert!(crate::closed_tabs::reopen(&mut s));
    assert_eq!(s.shown_file(), Some(("src/main.rs", None)));
}

#[test]
fn a_narrow_window_is_not_split() {
    let mut s = State::default();
    s.narrow_window.set(Some(true));
    let split = json!({ "type": "split", "paneId": "0", "side": "left" });
    for (path, placement) in [("a.rs", json!({ "type": "beside" })), ("b.rs", split)] {
        let file = json!({ "path": path });
        let placement = json!({ "placement": placement });
        open(&mut s, WS, "paseo/file", file, placement).unwrap();
        assert_eq!(read(&s, WS).panes.len(), 1);
    }
    let id = read(&s, WS).focused_tab_id.unwrap();
    let side = json!({ "type": "beside" });
    arrange(
        &mut s,
        WS,
        json!({ "type": "move", "tabId": id, "placement": side }),
    )
    .unwrap();
    assert_eq!(read(&s, WS).panes.len(), 1);
}

#[test]
fn a_file_is_shown_in_a_workspace_that_is_visited_later() {
    use crate::bridge::{BridgeCommand, ExplorerReply};
    use crate::explorer::Listing;

    for there in [true, false] {
        let (sender, received) = std::sync::mpsc::channel();
        let mut s = State {
            live_mode: true,
            bridge_commands: Some(sender),
            ..State::default()
        };
        let model = s.explorers.entry(HIDDEN.into()).or_default();
        model.search = rune::TextEdit::new("lib");
        model.selected = Some("Cargo.toml".into());
        let reveal = json!({ "reveal": "src/deep/main.rs" });
        open(&mut s, HIDDEN, "paseo/files", reveal, json!({})).unwrap();
        assert_eq!(s.selected_workspace, WS);
        assert!(
            s.explorer_model()
                .is_none_or(|model| model.selected.is_none())
        );
        let asked: Vec<_> = received
            .try_iter()
            .filter_map(|command| match command {
                BridgeCommand::ExplorerList {
                    path, generation, ..
                } => Some((path, generation)),
                _ => None,
            })
            .collect();
        assert_eq!(asked.len(), 3, "{asked:?}");
        for (path, generation) in asked {
            // Nothing changes until the file is known to be there.
            let model = &s.explorers[HIDDEN];
            assert_eq!(model.selected.as_deref(), Some("Cargo.toml"));
            assert_eq!(model.search.text, "lib");
            let file = crate::explorer::Entry {
                name: "main.rs".into(),
                path: "src/deep/main.rs".into(),
                kind: crate::explorer::Kind::File,
                size: 0,
                modified_at: String::new(),
            };
            let entries = (there && path == "src/deep").then_some(file);
            let listed = ExplorerReply::Listed(entries.into_iter().collect());
            s.apply_explorer(HIDDEN, &path, generation, Ok(listed));
        }
        select_workspace(&mut s, HIDDEN);
        let model = s.explorer_model().unwrap();
        assert!(matches!(
            model.listings.get("src/deep"),
            Some(Listing::Loaded(_))
        ));
        assert!(
            ["src", "src/deep"]
                .iter()
                .all(|at| model.expanded.contains(*at))
        );
        let (selected, search) = if there {
            ("src/deep/main.rs", "")
        } else {
            ("Cargo.toml", "lib")
        };
        assert_eq!(model.selected.as_deref(), Some(selected));
        assert_eq!(model.reveal.is_some(), there);
        assert_eq!(model.search.text, search);
    }
}
