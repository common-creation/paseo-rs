use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::tests::{start_synthetic, synthetic_bundle};
use crate::{
    HostCallError, HostCompletion, LayoutCommand, LayoutError, LayoutExplorer, LayoutPane,
    LayoutState, LayoutTab, LayoutTabLocation, NeutralNode, PanelRenderInput, PluginClientHost,
    PluginUiEvent, PluginUiRuntime, RpcInvocation,
};

#[derive(Default)]
struct LayoutHost {
    layout: Mutex<Option<Arc<LayoutState>>>,
    commands: Mutex<Vec<LayoutCommand>>,
}

impl PluginClientHost for LayoutHost {
    fn invoke_rpc(&self, _: RpcInvocation, _: HostCompletion<Result<Value, HostCallError>>) {
        panic!("a layout is not a call to the daemon");
    }

    fn workspace_layout(&self, workspace_id: &str) -> Option<Arc<LayoutState>> {
        let layout = self.layout.lock().unwrap();
        layout.clone().filter(|_| workspace_id == "ws")
    }

    fn arrange_workspace(
        &self,
        workspace_id: &str,
        command: LayoutCommand,
    ) -> Result<Option<LayoutTabLocation>, LayoutError> {
        assert_eq!(workspace_id, "ws");
        let rejected = matches!(&command, LayoutCommand::Focus { tab_id } if tab_id == "none");
        self.commands.lock().unwrap().push(command);
        if rejected {
            return Err(LayoutError::Rejected("not today".into()));
        }
        Ok(Some(LayoutTabLocation {
            tab_id: "tab".into(),
            pane_id: "0".into(),
        }))
    }
}

fn layout(revision: u64, title: &str) -> LayoutState {
    LayoutState {
        revision,
        panes: vec![LayoutPane {
            id: "0".into(),
            kind: "main",
            tab_ids: vec!["tab".into()],
            active_tab_id: Some("tab".into()),
        }],
        tabs: vec![LayoutTab {
            id: "tab".into(),
            pane_id: "0".into(),
            panel_id: "synthetic/review".into(),
            params: [("pr".to_owned(), json!("7"))].into(),
            locations: vec!["workspace".into()],
            title: title.into(),
            modified: false,
        }],
        focused_pane_id: Some("0".into()),
        focused_tab_id: Some("tab".into()),
        explorer: LayoutExplorer { visible: false },
    }
}

fn logged(runtime: &PluginUiRuntime) -> Vec<String> {
    let events = runtime.drain_events().into_iter();
    events
        .filter_map(|event| match event {
            PluginUiEvent::Console { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

fn text(node: &NeutralNode) -> String {
    match node {
        NeutralNode::Empty => String::new(),
        NeutralNode::Text { text, .. } => text.clone(),
        NeutralNode::Element { children, .. } => children.iter().map(text).collect(),
    }
}

/// `zod` is what a plugin's own bundle would bring.
const PANELS: &str = r#"
    import { z } from "zod";
    const Component = ({ params, revision, tab }) =>
        `${JSON.stringify(params)} ${revision} ${tab.id} ${Object.isFrozen(params)}`;
    const review = {
        id: "review", title: "Review", Component, locations: ["workspace", "explorer"],
        params: z.object({ pr: z.string(), page: z.number().default(1) }),
        identity: ({ pr }) => pr,
    };
"#;

#[test]
fn a_panel_tells_which_params_it_accepts() {
    let runtime = start_synthetic(
        &(PANELS.to_owned()
            + r#"export default client => {
            const fails = (change, text) => {
                try { client.addWorkspacePanel({ ...review, ...change }); } catch (error) {
                    if (error.message === text) return;
                    throw error;
                }
                throw new Error("accepted: " + text);
            };
            fails({ params: {} }, "Workspace panel review has invalid params schema");
            fails({ params: null }, "Workspace panel review has invalid params schema");
            fails({ identity: "pr" }, "Workspace panel review has invalid identity function");
            client.addWorkspacePanel(review);
            client.addWorkspacePanel({ id: "plain", title: "Plain", Component });
            client.addWorkspacePanel({
                id: "keyed", title: "Keyed", Component,
                params: z.object({ page: z.number().default(3) }), identity: () => "one",
            });
            client.addWorkspacePanel({
                id: "picky", title: "Picky", Component,
                params: z.object({ pr: z.string().optional() }), identity: ({ pr }) => pr.trim(),
            });
            client.addAgentPanel({
                id: "agent", title: "Agent", Component, identity: ({ agentId }) => `a:${agentId}`,
            });
            client.openPanel("keyed", { workspaceId: "ws" });
            client.openPanel("agent", { workspaceId: "ws", agentId: "a" });
            try { client.openPanel("review", { workspaceId: "ws" }); } catch (error) { console.log(error.message); }
            return () => {};
        }"#),
    )
    .unwrap();
    let panels = runtime.contributions().workspace_panels;
    let launch = |id: &str| panels.iter().find(|p| p.id == id).unwrap().launch.clone();
    // A menu opens a panel without params, which these do not accept.
    for id in ["review", "picky", "agent"] {
        assert_eq!(launch(id), None, "{id}");
    }
    assert_eq!(launch("plain").unwrap(), Default::default());
    let keyed = launch("keyed").unwrap();
    assert_eq!(keyed.key.as_deref(), Some("one"));
    assert_eq!(keyed.params, [("page".to_owned(), json!(3))].into());

    let events = runtime.drain_events();
    let opened: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            PluginUiEvent::OpenPanelRequested { launch, .. } => Some(launch.key.as_deref()),
            _ => None,
        })
        .collect();
    assert_eq!(opened, [Some("one"), Some("a:a")]);
    assert!(events.iter().any(|event| matches!(event,
        PluginUiEvent::Console { message, .. }
            if message == "Panel \"synthetic/review\" does not accept these params")));

    let render = |id: &str, params: Value, revision: u64| {
        let mut input = PanelRenderInput::new("ws", "Workspace");
        input.tab.id = "tab-1".into();
        input.tab.params = serde_json::from_value(params).unwrap();
        input.tab.instance.key = Some("7".into());
        input.tab.revision = revision;
        runtime.render_workspace_panel(id, input)
    };
    let first = render("review", json!({ "pr": "7" }), 1).unwrap();
    assert_eq!(text(&first.root), r#"{"page":1,"pr":"7"} 1 tab-1 true"#);
    // Opened again with other params, it is still the same one.
    let second = render("review", json!({ "pr": "7", "page": 2 }), 2).unwrap();
    assert_eq!(second.instance_id, first.instance_id);
    assert_eq!(text(&second.root), r#"{"page":2,"pr":"7"} 2 tab-1 true"#);
    let error = render("review", json!({}), 0).unwrap_err().to_string();
    assert!(
        error.contains("This plugin panel is unavailable."),
        "{error}"
    );
    runtime.shutdown().unwrap();
}

#[test]
fn a_plugin_arranges_a_workspace() {
    let host = Arc::new(LayoutHost::default());
    let source = PANELS.to_owned()
        + r#"
        import { useWorkspaceLayout, PluginWorkspaceUnavailableError } from "@getpaseo/plugin/client";
        export default client => {
            client.addWorkspacePanel(review);
            client.addWorkspacePanel({ id: "titles", title: "Titles", Component() {
                const handle = useWorkspaceLayout("ws");
                const titles = useWorkspaceLayout("ws", (state) => state.tabs.map((tab) => tab.title));
                return `${handle === client.workspaceLayout("ws")} ${titles}`;
            }});
            const layout = client.workspaceLayout("ws");
            const { open } = layout;
            let state;
            const stop = layout.subscribe(({ type }) => console.log(type, layout.get().tabs[0]?.title));
            const attempt = (run) => {
                try { return run(); } catch (error) {
                    console.log(error instanceof PluginWorkspaceUnavailableError, error.message);
                }
            };
            const item = (id, onSelect) => client.addCommandCenterItem({ context: "workspace", id, title: id, onSelect });
            item("read", () => {
                const next = layout.get();
                console.log(next === state, next.tabs[0] === state?.tabs[0], JSON.stringify(next.tabs));
                state = next;
            });
            item("open", () => attempt(() => {
                console.log(JSON.stringify(open({ panelId: "review", params: { pr: "7", page: undefined } })));
                open({ panelId: "paseo/file", params: { path: "a.rs" } }, {
                    intent: "background",
                    placement: { type: "split", paneId: "0", side: "right", size: 0.3 },
                });
            }));
            item("rejected", () => {
                attempt(() => open({ panelId: "review" }));
                attempt(() => open({ panelId: "review", params: { pr: "7", page: Number.NaN } }));
                attempt(() => open({ panelId: "none" }));
                attempt(() => open({ panelId: "paseo/file", params: { path: true } }));
                attempt(() => layout.focus("none"));
            });
            item("rest", () => {
                console.log(JSON.stringify(layout.move("tab", { type: "explorer" })));
                console.log(layout.close("tab"), layout.closePane("0"));
                layout.explorer.toggle();
            });
            item("stop", stop);
            return () => {};
        }"#;
    let runtime =
        PluginUiRuntime::start_bundle_with_host(synthetic_bundle(&source), host.clone()).unwrap();
    let run = |item: &str| {
        let target = Default::default();
        runtime.select_command_center_item(item, &target).unwrap();
        logged(&runtime)
    };
    let publish = |layout: LayoutState| {
        *host.layout.lock().unwrap() = Some(Arc::new(layout));
        runtime.layouts_changed().unwrap();
    };
    assert_eq!(
        run("open"),
        ["true The workspace is not available on this client."]
    );
    assert_eq!(run("read"), ["false true []"]);

    publish(layout(1, "One"));
    // The panel's schema gives the params it is drawn with, and its registration the places.
    let tab = r#"[{"id":"tab","paneId":"0","panelId":"synthetic/review","params":{"pr":"7","page":1},"locations":["workspace","explorer"],"title":"One","modified":false}]"#;
    let read = run("read");
    assert_eq!(read[0], "changed One");
    assert!(read[1].starts_with("false false "));
    let sorted = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    assert_eq!(sorted(read[1].splitn(3, ' ').nth(2).unwrap()), sorted(tab));
    assert!(run("read")[0].starts_with("true true "));

    let titles = runtime
        .render_workspace_panel("titles", PanelRenderInput::new("ws", "Workspace"))
        .unwrap();
    assert_eq!(text(&titles.root), "true One");
    // Another focus is another state, with the same tabs in it.
    let mut unfocused = layout(2, "One");
    unfocused.focused_tab_id = None;
    publish(unfocused);
    assert!(run("read")[1].starts_with("false true "));
    publish(layout(3, "Two"));
    runtime
        .select_command_center_item("stop", &Default::default())
        .unwrap();
    let events = runtime.drain_events();
    let drawn: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            PluginUiEvent::PanelRendered { tree } => Some(text(&tree.root)),
            _ => None,
        })
        .collect();
    assert_eq!(drawn, ["true Two"]);
    publish(layout(4, "Three"));
    assert_eq!(logged(&runtime), [""; 0]);

    assert!(host.commands.lock().unwrap().is_empty());
    assert_eq!(run("open"), [r#"{"tabId":"tab","paneId":"0"}"#]);
    let sent = std::mem::take(&mut *host.commands.lock().unwrap());
    let command = |value: Value| serde_json::from_value::<LayoutCommand>(value).unwrap();
    assert_eq!(
        sent,
        [
            command(json!({
                "type": "open", "panelId": "synthetic/review", "intent": "reveal",
                "placement": { "type": "focused" }, "params": { "pr": "7", "page": 1 },
                "key": "7", "locations": ["workspace", "explorer"],
            })),
            command(json!({
                "type": "open", "panelId": "paseo/file", "intent": "background",
                "placement": { "type": "split", "paneId": "0", "side": "right", "size": 0.3 },
                "params": { "path": "a.rs" },
            })),
        ]
    );
    assert_eq!(
        run("rejected"),
        [
            "false Panel \"synthetic/review\" does not accept these params",
            "false Panel \"synthetic/review\" does not accept these params",
            "false Panel \"synthetic/none\" is not registered",
            "false Panel \"paseo/file\" does not accept these params",
            "false not today",
        ]
    );
    host.commands.lock().unwrap().clear();
    assert_eq!(
        run("rest"),
        [r#"{"tabId":"tab","paneId":"0"}"#, "undefined undefined"]
    );
    let sent = std::mem::take(&mut *host.commands.lock().unwrap());
    assert_eq!(
        sent,
        [
            command(json!({
                "type": "move", "tabId": "tab", "placement": { "type": "explorer" },
                "locations": ["workspace", "explorer"],
            })),
            command(json!({ "type": "close", "tabId": "tab" })),
            command(json!({ "type": "closePane", "paneId": "0" })),
            LayoutCommand::ToggleExplorer,
        ]
    );
    runtime.shutdown().unwrap();
}
