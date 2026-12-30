use super::*;
use crate::state::ServerInfoView;
use std::sync::mpsc::{Receiver, channel};

fn entry(path: &str, kind: Kind, size: u64, date: &str) -> Entry {
    Entry {
        path: path.into(),
        name: path.rsplit('/').next().unwrap().into(),
        kind,
        size,
        modified_at: date.into(),
    }
}

fn root() -> Listing {
    Listing::Loaded(vec![
        entry("Beta", Kind::File, 5, "2024"),
        entry("z", Kind::Directory, 0, "2021"),
        entry("alpha", Kind::File, 2, "2027"),
        entry(".env", Kind::File, 3, "2026"),
    ])
}

fn names(model: &Model) -> Vec<String> {
    visible_rows(model).into_iter().map(|r| r.name).collect()
}

fn working_view(rt: &rune::Runtime<State>) -> crate::explorer::DiffView {
    let model = rt.state.explorer_model().unwrap();
    let view = model.view(&crate::explorer::DiffDocument::Working(0));
    view.cloned().unwrap_or_default()
}

#[test]
fn sorted_tree_and_inline_drafts() {
    let mut m = Model::default();
    m.listings.insert(ROOT.into(), root());
    m.listings.insert(
        "z".into(),
        Listing::Loaded(vec![entry("z/a", Kind::File, 0, "")]),
    );
    m.expanded.insert("z".into());
    assert_eq!(names(&m), ["z", "a", ".env", "alpha", "Beta"]);
    m.sort = Sort::Size;
    assert_eq!(names(&m), ["z", "a", "Beta", ".env", "alpha"]);
    m.sort = Sort::Modified;
    assert_eq!(names(&m), ["z", "a", "alpha", ".env", "Beta"]);
    m.show_hidden = false;
    m.draft = Some(Draft::Create {
        parent: "z".into(),
        kind: Kind::Directory,
        text: "new".into(),
    });
    assert_eq!(names(&m), ["z", "new", "a", "alpha", "Beta"]);
    let rows = visible_rows(&m);
    assert!(rows[0].expanded && rows[1].editing);
    assert_eq!(rows[1].depth, 1);
    m.draft = Some(Draft::Rename {
        path: "z/a".into(),
        text: "edit".into(),
    });
    assert_eq!(names(&m), ["z", "edit", "alpha", "Beta"]);
    assert_eq!(visible_rows(&m)[1].path, "z/a");
}

fn fixture() -> (State, Receiver<BridgeCommand>) {
    let (tx, rx) = channel();
    let mut s = State::default();
    s.live_mode = true;
    s.connection = ConnectionStatus::Connected {
        endpoint: "test".into(),
    };
    s.server_info = Some(ServerInfoView {
        features: ["fsEntryOps".into()].into(),
        ..Default::default()
    });
    s.bridge_commands = Some(tx);
    (s, rx)
}

fn listing(rx: &Receiver<BridgeCommand>, expected: &str) -> u64 {
    rx.try_iter()
        .find_map(|cmd| match cmd {
            BridgeCommand::ExplorerList {
                path, generation, ..
            } => {
                assert_eq!(path, expected);
                Some(generation)
            }
            _ => None,
        })
        .expect("listing request")
}

#[test]
fn a_download_goes_where_the_user_chose() {
    let (mut state, rx) = fixture();
    let workspace = state.explorer_workspace().unwrap();
    // Another workspace may be selected by the time the dialog closes.
    state.selected_workspace = "elsewhere".into();
    state.explorer_download_to(workspace.clone(), "src/test.txt", "copy.txt".into());
    assert!(!state.explorers[&workspace.0].mutations.is_empty());
    let BridgeCommand::ExplorerDownload {
        workspace: id,
        path,
        destination,
        ..
    } = rx.try_recv().unwrap()
    else {
        panic!("expected download")
    };
    assert_eq!((id, path.as_str()), (workspace.0.clone(), "src/test.txt"));
    assert_eq!(destination, std::path::Path::new("copy.txt"));

    // Outside the workspace the daemon reads from the filesystem root, or from home.
    for (outside, root) in [("/tmp/report.csv", "/"), ("~/report.csv", "~")] {
        state.explorer_download_to(workspace.clone(), outside, "copy.csv".into());
        let BridgeCommand::ExplorerDownload { cwd, path, .. } = rx.try_recv().unwrap() else {
            panic!("expected download")
        };
        assert_eq!((cwd.as_str(), path.as_str()), (root, outside));
    }
}

#[test]
fn changes_refresh_on_selection_button_and_workspace_update_is_independent_of_tree() {
    let (mut s, rx) = fixture();
    let id = s.selected_workspace.clone();
    s.toggle_explorer();
    let tree_request = listing(&rx, ROOT);
    let next_changes = || {
        rx.try_iter().find_map(|command| match command {
            BridgeCommand::ExplorerChanges {
                workspace,
                generation,
                ..
            } => {
                assert_eq!(workspace, id);
                Some(generation)
            }
            _ => None,
        })
    };
    s.select_explorer_tab(ExplorerTab::Changes);
    assert_eq!(s.explorer_tab(), ExplorerTab::Changes);
    let first = next_changes().unwrap();
    s.explorer_refresh();
    let second = next_changes().unwrap();
    s.apply_explorer(&id, ROOT, tree_request, Ok(ExplorerReply::Listed(vec![])));
    s.apply_explorer(
        &id,
        ROOT,
        second,
        Ok(ExplorerReply::Changes {
            files: vec![],
            diff_too_large: false,
            subscribed: false,
        }),
    );
    s.apply_explorer(&id, ROOT, first, Err("stale".into()));
    let model = s.explorer_model().unwrap();
    assert_eq!(model.changes, Some(Ok(vec![].into())));
    assert_eq!(model.listings[ROOT], Listing::Loaded(vec![]));
    s.apply_explorer("elsewhere", ROOT, 0, Ok(ExplorerReply::CheckoutUpdated));
    assert!(next_changes().is_none());
    s.apply_explorer(&id, ROOT, 0, Ok(ExplorerReply::CheckoutUpdated));
    let third = next_changes().unwrap();
    s.apply_explorer(&id, ROOT, third, Err("Not a git repository".into()));
    assert_eq!(
        s.explorer_model().unwrap().changes,
        Some(Err("Not a git repository".into()))
    );
    s.select_explorer_tab(ExplorerTab::Files);
    s.apply_explorer(&id, ROOT, 0, Ok(ExplorerReply::CheckoutUpdated));
    assert!(next_changes().is_none());
}

#[test]
fn changes_compare_every_change_until_another_comparison_is_chosen() {
    use paseo_protocol::CheckoutDiffMode::{All, Base, Uncommitted};
    let (mut s, rx) = fixture();
    let requested = || {
        rx.try_iter().find_map(|command| match command {
            BridgeCommand::ExplorerChanges { mode, .. } => Some(mode),
            _ => None,
        })
    };
    // An older daemon only compares the working tree.
    s.open_changes();
    assert_eq!(requested(), Some(Uncommitted));
    let server = s.server_info.as_mut().unwrap();
    server.features.insert("checkoutDiffAll".into());
    s.explorer_refresh();
    assert_eq!(requested(), Some(All));
    s.select_diff_comparison(Base);
    assert_eq!(requested(), Some(Base));
    assert!(s.explorer_model().unwrap().changes.is_none());
    s.select_diff_comparison(Base);
    assert_eq!(requested(), None);
}

#[test]
fn an_empty_comparison_leads_to_the_one_with_changes() {
    use paseo_protocol::CheckoutDiffMode::{All, Base, Uncommitted};
    let (mut s, rx) = fixture();
    let features = &mut s.server_info.as_mut().unwrap().features;
    features.insert("checkoutDiffAll".into());
    let id = s.selected_workspace.clone();
    let ws = s.workspaces.iter_mut().find(|ws| ws.id == id).unwrap();
    ws.git = Some(crate::state::GitSummary {
        is_dirty: true,
        ahead_of_base: 2,
        ..Default::default()
    });
    s.open_changes();
    assert_eq!((s.diff_comparison(), s.other_comparison()), (All, None));
    s.select_diff_comparison(Base);
    assert_eq!(s.other_comparison(), Some(Uncommitted));
    s.select_diff_comparison(Uncommitted);
    assert_eq!(s.other_comparison(), Some(Base));
    // Whitespace may be what is hidden, so the other comparison is no better guess.
    rx.try_iter().for_each(drop);
    s.toggle_diff_whitespace();
    assert_eq!(s.other_comparison(), None);
    assert!(rx.try_iter().any(|command| matches!(
        command,
        BridgeCommand::ExplorerChanges {
            ignore_whitespace: true,
            ..
        }
    )));
}

#[test]
fn uncommitted_changes_are_discarded_after_a_confirmation() {
    use paseo_protocol::CheckoutDiffMode::Uncommitted;
    let (tx, rx) = channel();
    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    s.live_mode = true;
    s.bridge_commands = Some(tx);
    s.connection = ConnectionStatus::Connected {
        endpoint: "test".into(),
    };
    s.server_info = Some(ServerInfoView {
        features: ["checkoutDiffAll".into(), "checkoutDiscardChanges".into()].into(),
        ..Default::default()
    });
    assert!(!s.can_discard_changes());
    s.explorer_model_mut().comparison = Uncommitted;
    let id = s.selected_workspace.clone();
    let mut rt = rune::Runtime::new(s, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    rt.frame(0.);
    // A deleted file has nothing to open, but it can be restored.
    let ([x, y, w, h], _) = rt.presented("explorer-change-config/dev.env").unwrap();
    rt.secondary_down(x + w / 2., y + h / 2.);
    rt.secondary_up(x + w / 2., y + h / 2.);
    rt.frame(0.2);
    assert!(rt.find("changes-open-file").is_none());
    rt.click("changes-discard-file");
    rt.frame(0.4);
    let discarded = || {
        rx.try_iter().find_map(|command| match command {
            BridgeCommand::ExplorerDiscard {
                path, generation, ..
            } => Some((path, generation)),
            _ => None,
        })
    };
    assert_eq!(discarded(), None);
    rt.click("changes-discard-confirm");
    let (path, generation) = discarded().unwrap();
    assert_eq!(path, "config/dev.env");
    rt.state
        .apply_explorer(&id, &path, generation, Err("denied".into()));
    assert_eq!(
        rt.state.explorer_model().unwrap().error.as_deref(),
        Some("denied")
    );

    // The diff asks for itself, so it also works with the explorer closed.
    rt.state.set_explorer_open(false);
    rt.frame(1.);
    file_menu(&mut rt, "src/main.rs");
    rt.click("diff-file-revert");
    rt.frame(1.2);
    rt.click("changes-discard-confirm");
    assert_eq!(discarded().unwrap().0, "src/main.rs");
}

#[test]
fn discarding_a_rename_leaves_a_new_file_at_the_old_path_and_relists_both_directories() {
    let (mut s, rx) = fixture();
    let id = s.selected_workspace.clone();
    let pending = PendingDiscard {
        surface: ChangesSurface::List,
        path: "lib/a.rs".into(),
        old_path: Some("src/a.rs".into()),
    };
    let features = &mut s.server_info.as_mut().unwrap().features;
    features.insert("checkoutDiscardChanges".into());
    let file = |path: &str| paseo_protocol::ParsedDiffFile {
        path: path.into(),
        old_path: None,
        is_new: true,
        is_deleted: false,
        additions: 1.,
        deletions: 0.,
        hunks: vec![],
        status: None,
    };
    let discard = |s: &mut State, files: Vec<_>| {
        s.explorer_model_mut().changes = Some(Ok(files.into()));
        s.request_discard(pending.clone());
        s.confirm_discard_changes();
        match rx.try_iter().last().unwrap() {
            BridgeCommand::ExplorerDiscard {
                old_path,
                generation,
                ..
            } => (old_path, generation),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(discard(&mut s, vec![file("src/a.rs")]).0, None);
    let (old_path, generation) = discard(&mut s, vec![]);
    assert_eq!(old_path.as_deref(), Some("src/a.rs"));
    for dir in ["src", "lib"] {
        let m = s.explorer_model_mut();
        m.listings.insert(dir.into(), Listing::Loaded(vec![]));
    }
    s.apply_explorer(
        &id,
        "lib/a.rs",
        generation,
        Ok(ExplorerReply::Discarded(old_path)),
    );
    let listed: Vec<_> = rx
        .try_iter()
        .filter_map(|command| match command {
            BridgeCommand::ExplorerList { path, .. } => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(listed, ["lib", "src"]);
}

#[test]
fn both_changes_surfaces_have_their_own_comparison_menu() {
    use paseo_protocol::CheckoutDiffMode::Base;
    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    let mut rt = rune::Runtime::new(s, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    rt.frame(0.);
    rt.click("working-diff-status-trigger");
    rt.frame(0.2);
    assert!(rt.find("changes-diff-mode-base").is_none());
    rt.click("working-diff-mode-base");
    assert_eq!(rt.state.explorer_model().unwrap().comparison, Base);
}

#[test]
fn explorer_f12_page_visibility_releases_and_restores_changes() {
    for diff_only in [false, true] {
        let (mut s, rx) = fixture();
        if diff_only {
            s.open_working_diff("example");
        } else {
            s.select_explorer_tab(ExplorerTab::Changes);
            s.toggle_explorer();
        }
        let subscribe = || {
            rx.try_iter().find_map(|cmd| match cmd {
                BridgeCommand::ExplorerChanges { generation, .. } => Some(generation),
                _ => None,
            })
        };
        let mut generation = subscribe().unwrap();
        for page in [Page::Schedules, Page::Settings] {
            s.page = page;
            s.sync_explorer_page();
            assert!(rx.try_iter().any(|cmd| matches!(cmd,
                BridgeCommand::ExplorerChangesUnsubscribe { workspace } if workspace == s.selected_workspace
            )));
            s.page = Page::Workspace;
            s.sync_explorer_page();
            let next = subscribe().unwrap();
            assert_ne!(next, generation);
            generation = next;
        }
    }
}

#[test]
fn changes_subscription_replaces_snapshots_and_releases_the_last_surface() {
    use crate::state::{WorkspaceTab, close_workspace_tab, open_setup_tab};
    let (mut s, rx) = fixture();
    let id = s.selected_workspace.clone();
    s.select_explorer_tab(ExplorerTab::Changes);
    let subscribe = || {
        rx.try_iter().find_map(|command| match command {
            BridgeCommand::ExplorerChanges { generation, .. } => Some(generation),
            _ => None,
        })
    };
    assert_eq!(subscribe(), None);
    s.toggle_explorer();
    let first = subscribe().unwrap();
    let snapshot = |diff_too_large| {
        Ok(ExplorerReply::Changes {
            files: vec![],
            diff_too_large,
            subscribed: true,
        })
    };
    s.apply_explorer(&id, ROOT, first, snapshot(false));
    s.apply_explorer(&id, ROOT, first, snapshot(true));
    assert!(s.explorer_model().unwrap().diff_too_large);
    s.apply_explorer(&id, ROOT, 0, Ok(ExplorerReply::CheckoutUpdated));
    s.open_working_diff("removed");
    s.toggle_explorer();
    assert!(!rx.try_iter().any(|cmd| matches!(
        cmd,
        BridgeCommand::ExplorerChangesUnsubscribe { .. } | BridgeCommand::ExplorerChanges { .. }
    )));
    s.fail_explorer("offline");
    s.reconnect_explorer();
    let second = subscribe().unwrap();
    assert_ne!(first, second);
    s.apply_explorer(&id, ROOT, second, snapshot(false));
    s.apply_explorer(&id, ROOT, first, snapshot(true));
    assert!(!s.explorer_model().unwrap().diff_too_large);
    open_setup_tab(&mut s);
    assert!(rx.try_iter().any(|cmd| matches!(cmd,
        BridgeCommand::ExplorerChangesUnsubscribe { workspace } if workspace == id
    )));
    s.apply_explorer(&id, ROOT, second, snapshot(true));
    assert!(!s.explorer_model().unwrap().diff_too_large);
    close_workspace_tab(&mut s, &WorkspaceTab::Setup);
    assert!(subscribe().is_some());
    close_workspace_tab(&mut s, &WorkspaceTab::WorkingDiff);
    assert!(rx.try_iter().any(|cmd| matches!(cmd,
        BridgeCommand::ExplorerChangesUnsubscribe { workspace } if workspace == id
    )));
}

#[test]
fn changes_click_opens_one_diff_and_reveals_deleted_files() {
    use crate::state::{ActiveTab, WorkspaceTab, WorkspaceTabSlot, close_workspace_tab};
    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    close_workspace_tab(&mut s, &WorkspaceTab::WorkingDiff);
    let mut rt = rune::Runtime::new(s, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    rt.frame(0.);
    rt.click("explorer-change-src/lib.rs");
    rt.frame(0.);
    assert_eq!(
        rt.state.active_tab,
        ActiveTab::Other(WorkspaceTab::WorkingDiff)
    );
    rt.click("working-diff-header-config/dev.env");
    rt.frame(0.);
    assert!(working_view(&rt).collapsed.contains("config/dev.env"));
    rt.click("explorer-change-config/dev.env");
    rt.frame(0.);
    assert!(!working_view(&rt).collapsed.contains("config/dev.env"));
    assert_eq!(
        rt.state.active_tab,
        ActiveTab::Other(WorkspaceTab::WorkingDiff)
    );
    assert_eq!(
        rt.state
            .selected_workspace_tabs()
            .iter()
            .filter(|slot| matches!(slot, WorkspaceTabSlot::Other(WorkspaceTab::WorkingDiff)))
            .count(),
        1
    );
}

#[test]
fn changes_row_menu_opens_the_regular_file() {
    use crate::state::{ActiveTab, WorkspaceTab};
    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    let mut rt = rune::Runtime::new(s, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    rt.frame(0.);
    let ([x, y, w, h], _) = rt.presented("explorer-change-src/lib.rs").unwrap();
    rt.secondary_down(x + w / 2., y + h / 2.);
    rt.secondary_up(x + w / 2., y + h / 2.);
    rt.frame(0.2);
    rt.click("changes-open-file");
    assert_eq!(
        rt.state.active_tab,
        ActiveTab::Other(WorkspaceTab::File {
            path: "src/lib.rs".into(),
        })
    );
}

#[test]
fn changes_subscription_follows_workspace_selection_and_removal() {
    let (mut s, rx) = fixture();
    let id = s.selected_workspace.clone();
    let other = s.workspaces.iter().find(|w| w.id != id).unwrap().clone();
    s.open_working_diff("example");
    let subscribed = || {
        rx.try_iter().any(|cmd| {
            matches!(cmd,
                BridgeCommand::ExplorerChanges { workspace, .. } if workspace == id
            )
        })
    };
    let released = || {
        rx.try_iter().any(|cmd| {
            matches!(cmd,
                BridgeCommand::ExplorerChangesUnsubscribe { workspace } if workspace == id
            )
        })
    };
    assert!(subscribed());
    crate::state::select_workspace(&mut s, &other.id);
    assert!(released());
    crate::state::select_workspace(&mut s, &id);
    assert!(subscribed());
    s.replace_live_workspaces(vec![other]);
    assert!(released());
}

#[test]
fn explorer_search_debounces_and_reveals_nested_matches() {
    use paseo_protocol::{DirectorySuggestionEntry, DirectorySuggestionKind};
    let (mut s, rx) = fixture();
    let id = s.selected_workspace.clone();
    let now = Instant::now();
    let m = s.explorer_model_mut();
    m.search = rune::TextEdit::new("a");
    m.search_changed(now);
    assert!(!s.poll_explorer_search(now + Duration::from_millis(99)));
    assert!(rx.try_recv().is_err());
    assert!(s.poll_explorer_search(now + SEARCH_DELAY));
    let BridgeCommand::ExplorerSearch {
        generation: first, ..
    } = rx.try_recv().unwrap()
    else {
        panic!("missing search");
    };
    let m = s.explorer_model_mut();
    m.search = rune::TextEdit::new(" api ");
    m.search_changed(now + SEARCH_DELAY);
    s.apply_explorer(&id, "a", first, Err("stale".into()));
    let model = s.explorer_model().unwrap();
    assert_eq!(model.empty_search_message(Lang::Ja), "ファイルを検索中…");
    assert_eq!(model.empty_search_message(Lang::En), "Searching files...");
    assert!(s.poll_explorer_search(now + SEARCH_DELAY * 2));
    let BridgeCommand::ExplorerSearch {
        query,
        cwd,
        generation,
        ..
    } = rx.try_recv().unwrap()
    else {
        panic!("missing second search");
    };
    assert_eq!(query, "api");
    assert_eq!(cwd, s.selected_workspace().unwrap().path);
    s.apply_explorer(
        &id,
        &query,
        generation,
        Ok(ExplorerReply::Matches(vec![
            DirectorySuggestionEntry {
                path: "src/api.rs".into(),
                kind: DirectorySuggestionKind::File,
            },
            DirectorySuggestionEntry {
                path: "src/api".into(),
                kind: DirectorySuggestionKind::Directory,
            },
        ])),
    );
    assert_eq!(names(s.explorer_model().unwrap()), ["api.rs", "api"]);
    s.explorer_press_row("src/api.rs");
    assert!(s.file_tab("src/api.rs").is_some());
    s.explorer_press_row("src/api");
    let m = s.explorer_model().unwrap();
    assert!(!m.filtering());
    assert!(m.expanded.contains("src") && m.expanded.contains("src/api"));
    assert_eq!(m.selected.as_deref(), Some("src/api"));
    listing(&rx, "src/api");
    listing(&rx, "src");
}

#[test]
fn explorer_search_escape_restores_tree() {
    let mut state = State::default();
    state.toggle_explorer();
    let m = state.explorer_model_mut();
    m.listings.insert(ROOT.into(), root());
    m.search = rune::TextEdit::new("beta");
    m.search_changed(Instant::now());
    let mut rt = rune::Runtime::new(
        state,
        crate::view,
        (1280.0, 800.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.);
    rt.update(|_, tx| tx.focus("explorer-search", false));
    rt.key(rune::Key::Escape.into());
    rt.frame(0.);
    let m = rt.state.explorer_model().unwrap();
    assert!(m.search.text.is_empty() && m.search_due.is_none());
    assert_eq!(names(m), ["z", ".env", "alpha", "Beta"]);
}

#[test]
fn lazy_loading_refresh_and_stale_results() {
    let (mut s, rx) = fixture();
    let id = s.selected_workspace.clone();
    s.toggle_explorer();
    let generation = listing(&rx, ROOT);
    let Listing::Loaded(entries) = root() else {
        unreachable!()
    };
    s.apply_explorer(&id, ROOT, generation, Ok(ExplorerReply::Listed(entries)));
    s.explorer_press_row("z");
    let first = listing(&rx, "z");
    s.explorer_press_row("z");
    s.explorer_press_row("z");
    assert!(rx.try_iter().next().is_none());
    s.explorer_refresh();
    listing(&rx, ROOT);
    let second = listing(&rx, "z");
    s.apply_explorer(&id, "z", first, Err("stale".into()));
    assert_eq!(s.explorers[&id].listings["z"], Listing::Loading);
    s.apply_explorer(&id, "z", second, Ok(ExplorerReply::Listed(vec![])));
    s.fail_explorer("offline");
    assert_eq!(s.explorers[&id].listings["z"], Listing::Loaded(vec![]));
    assert_eq!(
        s.explorers[&id].listings[ROOT],
        Listing::Failed("offline".into())
    );
}

#[test]
fn mutations_relist_and_remap_only_descendants() {
    let (mut s, rx) = fixture();
    let id = s.selected_workspace.clone();
    s.explorer_model_mut().listings.insert(ROOT.into(), root());
    s.explorer_begin_create("alpha", Kind::File);
    s.explorer_draft_edit("  new ".into());
    s.explorer_draft_submit();
    let BridgeCommand::ExplorerCreate {
        generation,
        name,
        path,
        ..
    } = rx.try_recv().unwrap()
    else {
        panic!()
    };
    assert_eq!((name, path), ("new".into(), ROOT.into()));
    s.apply_explorer(
        &id,
        ROOT,
        generation,
        Ok(ExplorerReply::Created("new".into())),
    );
    assert_eq!(s.explorers[&id].selected.as_deref(), Some("new"));
    listing(&rx, ROOT);
    for path in ["z/one", "zz/two", "z/sub/name"] {
        s.open_file_tab(path);
    }
    rx.try_iter().for_each(drop);
    let m = s.explorer_model_mut();
    m.selected = Some("z/sub/name".into());
    m.expanded = ["z".into(), "z/sub".into(), "zz".into()].into();
    s.explorer_begin_rename("z");
    s.explorer_draft_edit("moved".into());
    s.explorer_draft_submit();
    let BridgeCommand::ExplorerRename { generation, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    s.apply_explorer(
        &id,
        "z",
        generation,
        Ok(ExplorerReply::Renamed("moved".into())),
    );
    assert_eq!(s.explorers[&id].selected.as_deref(), Some("moved/sub/name"));
    assert!(s.file_tab("z/one").is_none());
    assert!(s.file_tab("moved/one").is_some());
    assert!(s.file_tab("moved/sub/name").is_some());
    assert!(s.file_tab("zz/two").is_some());
    assert_eq!(
        s.explorers[&id].expanded,
        ["moved".into(), "moved/sub".into(), "zz".into()].into()
    );
    for path in [ROOT, "moved", "moved/sub"] {
        listing(&rx, path);
    }
    s.explorer_request_delete("moved");
    assert!(rx.try_recv().is_err());
    s.explorer_confirm_delete();
    let BridgeCommand::ExplorerDelete { generation, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    s.apply_explorer(&id, "moved", generation, Err("denied".into()));
    assert_eq!(s.explorers[&id].error.as_deref(), Some("denied"));
}

#[test]
fn explorer_menu_capabilities() {
    use crate::state::{ActiveTab, WorkspaceTab};
    use Action::*;
    let (mut s, _rx) = fixture();
    assert_eq!(s.explorer_actions(None, true), [File, Folder]);
    assert_eq!(
        s.explorer_actions(Some(&Kind::Directory), true),
        [File, Folder, External, Copy, Relative, Rename, Delete]
    );
    s.server_info
        .as_mut()
        .unwrap()
        .features
        .insert("fsEntryDuplicate".into());
    assert_eq!(
        s.explorer_actions(Some(&Kind::File), true),
        [
            File, Folder, Open, Side, DefaultApp, External, Copy, Relative, Download, AddToChat,
            Rename, Duplicate, Delete
        ]
    );
    assert!(
        s.explorer_actions(Some(&Kind::File), false)
            .contains(&DefaultApp)
    );
    s.row_actions.local = false;
    s.active_tab = ActiveTab::Other(WorkspaceTab::File { path: "a".into() });
    s.server_info.as_mut().unwrap().features = ["fsEntryDuplicate".into()].into();
    assert!(s.explorer_actions(None, false).is_empty());
    assert_eq!(
        s.explorer_actions(Some(&Kind::File), false),
        [Open, Side, Copy, Relative, Download, Duplicate]
    );
    s.server_info = None;
    assert_eq!(
        s.explorer_actions(Some(&Kind::Directory), false),
        [Copy, Relative]
    );
    s.active_tab = ActiveTab::Other(WorkspaceTab::NewAgent { id: 1 });
    assert!(
        s.explorer_actions(Some(&Kind::File), false)
            .contains(&AddToChat)
    );
}

#[test]
fn explorer_d1_chat_preserves_selection_text_and_skips_non_chat_tabs() {
    use crate::state::{ActiveTab, WorkspaceTab};
    let mut s = State::default();
    let edit = s.selected_composer_mut();
    edit.replace_text("See this now".to_owned());
    edit.set_selection(3, 8);
    let focused = edit.focused;
    let key = s.selected_composer_key().unwrap();
    s.explorer_add_to_chat("src/lib.rs");
    assert_eq!(s.composer.text, "See this now");
    assert_eq!((s.composer.anchor, s.composer.focus), (3, 8));
    assert_eq!(s.composer.focused, focused);
    assert_eq!(s.compose.attachments[&key][0].name, "lib.rs");
    s.active_tab = ActiveTab::Other(WorkspaceTab::Setup);
    s.explorer_add_to_chat("other");
    assert_eq!(s.compose.attachments[&key].len(), 1);
    assert_eq!(s.composer.text, "See this now");
}

#[test]
fn explorer_external_open_records_only_local_targets() {
    use crate::state::MockOutgoingAction;
    let mut s = State::default();
    let folder = s.explorer_copy_path("src", false);
    let file = s.explorer_copy_path("src/lib.rs", false);
    assert_eq!(
        s.explorer_external_label(true).as_deref(),
        Some("VS Codeで開く")
    );
    s.explorer_open_external("src", true);
    s.explorer_open_external("src/lib.rs", false);
    s.explorer_open_default_app("src/lib.rs");
    assert!(matches!(
        s.outgoing_actions.as_slice(),
        [MockOutgoingAction::OpenInEditorRequested { path: dir, .. },
         MockOutgoingAction::OpenFileRequested { path, editor_id: Some(_) },
         MockOutgoingAction::OpenFileRequested { path: default_path, editor_id: None }]
            if dir == &folder && path == &file && default_path == &file
    ));
    s.row_actions.local = false;
    assert!(s.explorer_external_label(false).is_none());
    s.explorer_open_external("src", true);
    s.explorer_open_default_app("src/lib.rs");
    assert_eq!(s.outgoing_actions.len(), 3);
}

#[test]
fn independent_capabilities_and_mock_isolation() {
    let (mut s, rx) = fixture();
    assert!(s.explorer_can_edit() && !s.explorer_can_duplicate());
    s.explorer_duplicate("x");
    s.server_info.as_mut().unwrap().features = ["fsEntryDuplicate".into()].into();
    assert!(!s.explorer_can_edit() && s.explorer_can_duplicate());
    s.explorer_begin_rename("x");
    assert!(s.explorer_model_mut().draft.is_none());
    s.live_mode = false;
    s.toggle_explorer();
    s.explorer_duplicate("x");
    s.explorer_refresh();
    assert!(rx.try_recv().is_err());
}

#[test]
fn refresh_defers_expanded_descendants_until_visible() {
    let (mut s, rx) = fixture();
    s.set_explorer_open(true);
    let id = s.selected_workspace.clone();
    let m = s.explorer_model_mut();
    m.listings.insert(ROOT.into(), root());
    m.listings.insert(
        "z".into(),
        Listing::Loaded(vec![entry("z/a", Kind::Directory, 0, "")]),
    );
    m.expanded.insert("z/a".into());
    m.listings.insert("z/a".into(), Listing::Loaded(vec![]));
    s.explorer_refresh();
    let generation = listing(&rx, ROOT);
    assert!(rx.try_recv().is_err());
    assert!(!s.explorers[&id].listings.contains_key("z/a"));
    let Listing::Loaded(entries) = root() else {
        panic!()
    };
    s.apply_explorer(&id, ROOT, generation, Ok(ExplorerReply::Listed(entries)));
    s.explorer_press_row("z");
    listing(&rx, "z/a");
}

#[test]
fn reconnect_retries_visible_failed_and_missing_expansions() {
    let (mut s, rx) = fixture();
    s.set_explorer_open(true);
    let m = s.explorer_model_mut();
    m.listings.insert(ROOT.into(), root());
    s.explorer_press_row("z");
    listing(&rx, "z");
    s.explorer_refresh();
    listing(&rx, ROOT);
    listing(&rx, "z");
    s.fail_explorer("offline");
    s.reconnect_explorer();
    listing(&rx, ROOT);
    listing(&rx, "z");
    s.reconnect_explorer();
    assert!(rx.try_recv().is_err());
    s.fail_explorer("offline");
    s.explorer_model_mut().listings.remove("z");
    s.reconnect_explorer();
    listing(&rx, ROOT);
    listing(&rx, "z");
}

#[test]
fn failed_child_has_indented_retry_row() {
    let (mut s, rx) = fixture();
    let m = s.explorer_model_mut();
    m.listings.insert(ROOT.into(), root());
    m.expanded.insert("z".into());
    m.listings
        .insert("z".into(), Listing::Failed("denied".into()));
    let rows = visible_rows(m);
    assert!(rows[1].error);
    assert_eq!((rows[1].depth, rows[1].name.as_str()), (1, "denied"));
    s.ensure_directory(&rows[1].path);
    listing(&rx, "z");
    assert!(visible_rows(s.explorer_model().unwrap())[0].loading);
}

fn plugin_fixture() -> (State, Receiver<BridgeCommand>) {
    let (mut s, rx) = fixture();
    s.plugin_runtime_snapshots = vec![crate::state::PluginRuntimeSnapshot {
        plugin_id: "p".into(),
        panels: vec![crate::state::PluginWorkspacePanelSnapshot {
            modified: false,
            min_width: None,
            agent_id: None,
            instance: Default::default(),
            launch: Some(Default::default()),
            locations: vec!["explorer".into()],
            location: "explorer".into(),
            plugin_id: "p".into(),
            panel_id: "a".into(),
            workspace_id: s.selected_workspace.clone(),
            title: "Example".into(),
            icon: None,
            tree: None,
            error: None,
            render_failed: false,
        }],
        ..Default::default()
    }];
    (s, rx)
}

#[test]
fn explorer_agent_plugin_requests_its_target_before_the_first_snapshot() {
    let (mut s, rx) = plugin_fixture();
    let agent = s.selected_agent.clone();
    let workspace = s.selected_workspace.clone();
    crate::state::open_requested_panel(
        &mut s,
        "p",
        "details",
        Some(&workspace),
        Some(&agent),
        true,
        "explorer",
        Default::default(),
    );
    assert!(s.explorer_open());
    assert!(rx.try_iter().any(|cmd| matches!(cmd,
        BridgeCommand::PluginWorkspaceInput { open_panels, .. }
        if open_panels.iter().any(|(_, target, location)| {
            target.panel_id == "details"
                && target.agent_id.as_ref() == Some(&agent)
                && location == "explorer"
        })
    )));
    let mut details = s.plugin_runtime_snapshots[0].panels[0].clone();
    details.panel_id = "details".into();
    details.agent_id = Some(agent.clone());
    s.plugin_runtime_snapshots[0].panels.push(details);
    assert_eq!(s.explorer_plugin_panels().count(), 1);
    assert_eq!(
        s.explorer_tab(),
        ExplorerTab::Plugin {
            plugin_id: "p".into(),
            panel_id: "details".into(),
            agent_id: Some(agent),
            instance: Default::default(),
        }
    );
    s.select_explorer_tab(ExplorerTab::Files);
    assert_eq!(s.explorer_tab(), ExplorerTab::Files);
}

#[test]
fn explorer_plugin_agent_tabs_stay_mounted_until_closed() {
    let (mut s, rx) = plugin_fixture();
    s.toggle_explorer();
    let tab = |agent: &str| ExplorerTab::Plugin {
        plugin_id: "p".into(),
        panel_id: "details".into(),
        agent_id: Some(agent.into()),
        instance: Default::default(),
    };
    let mounted = || {
        rx.try_iter()
            .filter_map(|cmd| match cmd {
                BridgeCommand::PluginWorkspaceInput { open_panels, .. } => Some(open_panels.len()),
                _ => None,
            })
            .last()
            .unwrap()
    };
    for agent in ["a", "b", "a"] {
        s.select_explorer_tab(tab(agent));
    }
    assert_eq!(s.explorer_tab(), tab("a"));
    assert_eq!(mounted(), 2);
    assert_eq!(s.explorer_tabs()[2..], [tab("a"), tab("b")]);
    s.select_explorer_tab(ExplorerTab::Files);
    assert_eq!(mounted(), 2);
    s.select_explorer_tab(tab("b"));
    s.request_explorer_tabs_close(vec![tab("a")], None);
    assert_eq!(s.explorer_tab(), tab("b"));
    assert_eq!(mounted(), 1);
    // Unsaved changes are asked about, and keep the app from quitting unasked.
    let mut panel = s.plugin_runtime_snapshots[0].panels[0].clone();
    panel.panel_id = "details".into();
    panel.agent_id = Some("b".into());
    panel.modified = true;
    s.plugin_runtime_snapshots[0].panels.push(panel);
    s.request_explorer_tabs_close(vec![tab("b")], None);
    assert_eq!(s.explorer_tab(), tab("b"));
    let quit = crate::tab_menu::request_quit(&mut s);
    assert_eq!(quit, rune::QuitResponse::Defer);
    // Another host would close the panel.
    let host = s.active_host.clone();
    crate::state::select_host(&mut s, "peer");
    assert_eq!(s.active_host, host);
    assert!(s.visible_error.take().is_some());
    let mut rt = rune::Runtime::new(s, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    rt.state.quit_confirmation = None;
    rt.frame(0.);
    rt.click("tab-cancel");
    assert!(rt.state.explorer_tab_actions.discard.is_none());
    assert_eq!(rt.state.explorer_tab(), tab("b"));
    rt.state.request_explorer_tabs_close(vec![tab("b")], None);
    rt.frame(1.);
    rt.click("tab-archive");
    assert_eq!(rt.state.explorer_tab(), ExplorerTab::Changes);
    assert_eq!(mounted(), 0);
}

#[test]
fn removed_plugin_initializes_files() {
    let (mut s, rx) = plugin_fixture();
    s.select_explorer_tab(ExplorerTab::Plugin {
        agent_id: None,
        instance: Default::default(),
        plugin_id: "p".into(),
        panel_id: "a".into(),
    });
    s.toggle_explorer();
    assert_ne!(s.explorer_tab(), ExplorerTab::Files);
    s.replace_plugin_runtime_snapshots(vec![]);
    assert_eq!(s.explorer_tab(), ExplorerTab::Files);
    listing(&rx, ROOT);
}

#[test]
fn plugin_visibility_follows_open_and_active_tab() {
    let (mut s, rx) = plugin_fixture();
    let visible = || {
        rx.try_iter()
            .filter_map(|cmd| match cmd {
                BridgeCommand::PluginWorkspaceInput { open_panels, .. } => {
                    Some(open_panels.contains(&("p".into(), "a".into(), "explorer".into())))
                }
                _ => None,
            })
            .last()
            .unwrap()
    };
    s.select_explorer_tab(ExplorerTab::Plugin {
        agent_id: None,
        instance: Default::default(),
        plugin_id: "p".into(),
        panel_id: "a".into(),
    });
    assert!(!visible());
    s.toggle_explorer();
    assert!(visible());
    s.toggle_explorer();
    assert!(!visible());
    s.toggle_explorer();
    assert!(visible());
    s.open_schedules();
    assert!(!visible());
    s.page = crate::state::Page::Workspace;
    s.sync_explorer_page();
    assert!(visible());
    s.select_explorer_tab(ExplorerTab::Files);
    listing(&rx, ROOT);
    assert!(!visible());
}

#[test]
fn live_poll_routes_to_original_workspace_and_prunes_removed_trees() {
    let (mut s, commands) = fixture();
    let (events, receiver) = channel();
    s.bridge_events = Some(receiver);
    let first = s.selected_workspace.clone();
    let second = s
        .workspaces
        .iter()
        .find(|w| w.id != first)
        .unwrap()
        .id
        .clone();
    s.toggle_explorer();
    let generation = listing(&commands, ROOT);
    crate::state::select_workspace(&mut s, &second);
    // Each workspace has its own Explorer.
    assert!(!s.explorer_open());
    s.toggle_explorer();
    assert_ne!(generation, listing(&commands, ROOT));
    events
        .send(crate::bridge::BridgeEvent::Explorer {
            workspace: first.clone(),
            path: ROOT.into(),
            generation,
            result: Ok(ExplorerReply::Listed(vec![])),
        })
        .unwrap();
    let mut rt = rune::Runtime::new(s, crate::view, (1280.0, 800.0), rune::Env::new(true, 1.0));
    rt.update(|state, tx| {
        crate::live::poll(state, 0.0, tx);
        assert_eq!(
            state.explorers[&first].listings[ROOT],
            Listing::Loaded(vec![])
        );
        assert_eq!(state.explorers[&second].listings[ROOT], Listing::Loading);
        state.replace_live_workspaces(vec![state.selected_workspace().unwrap().clone()]);
        assert!(!state.explorers.contains_key(&first));
    });
}

#[test]
fn explorer_overlay_and_dock_at_compact_breakpoint() {
    use rune::{Env, Runtime};

    let mut state = State::default();
    crate::scenes::explorer_files(&mut state);
    state.sidebar_open = false;
    let mut rt = Runtime::new(state, crate::spec().view, (599., 720.), Env::new(true, 1.));
    rt.frame(0.);
    // What is beside a workspace in a wide window does not cover a narrow one.
    assert!(!rt.state.explorer_open());
    rt.click("explorer-toggle");
    for width in [599., 600.] {
        rt.set_viewport((width, 720.), 1.);
        rt.frame(0.);
        rt.settle_all();
        rt.frame(0.016);
        assert!(rt.state.explorer_open());
        let [left, _, available, _] = rt.presented("main-pane").unwrap().0;
        let [x, _, panel, _] = rt.presented("explorer").unwrap().0;
        let content = rt.presented("workspace-content").unwrap().0[2];
        if width == 599. {
            assert_eq!((x, panel, content), (left, available, available));
        } else {
            assert_eq!(
                (x, panel, content),
                (left + available - 240., 240., available - 240.)
            );
        }
        rt.click("explorer-toggle");
        rt.frame(0.016);
        assert!(!rt.state.explorer_open());
        assert!(rt.find("explorer").is_none());
        rt.click("explorer-toggle");
    }
}

#[test]
fn explorer_sheet_discard_restores_agent() {
    use rune::{Env, Runtime};

    let mut state = State::default();
    crate::scenes::explorer_files(&mut state);
    state.sidebar_open = false;
    state.explorer_over = true;
    state.open_file_tab("other.rs");
    state.active_tab = ActiveTab::Agent;
    let mut rt = Runtime::new(state, crate::spec().view, (599., 720.), Env::new(true, 1.));
    rt.frame(0.);
    rt.settle_all();
    rt.frame(0.016);
    rt.click("explorer-row-src/main.rs");
    rt.frame(0.016);
    assert!(rt.find("explorer-sheet").is_some());
    let state = &mut rt.state;
    crate::state::file_tab::open_dirty_file(state, "src/main.rs");
    state.close_explorer_sheet();
    assert!(state.file_discard.is_some());
    state.resolve_file_discard(true);
    assert_eq!(state.active_tab, ActiveTab::Agent);
    assert!(state.file_tab("src/main.rs").is_none());
    assert!(state.file_tab("other.rs").is_some());
}

#[test]
fn explorer_sheet_keeps_files_and_changes_open_at_compact_width() {
    use rune::{Env, Runtime};

    for width in [599., 600.] {
        for (changes, key) in [
            (false, "explorer-row-src/main.rs"),
            (true, "explorer-change-src/lib.rs"),
        ] {
            let mut state = State::default();
            if changes {
                crate::scenes::working_diff_scene(&mut state);
            } else {
                crate::scenes::explorer_files(&mut state);
            }
            state.sidebar_open = false;
            state.explorer_over = true;
            let mut rt = Runtime::new(state, crate::spec().view, (width, 720.), Env::new(true, 1.));
            rt.frame(0.);
            rt.settle_all();
            rt.frame(0.016);
            rt.click(key);
            rt.frame(0.016);
            assert!(rt.find("explorer").is_some(), "{key}");
            assert_eq!(rt.find("explorer-sheet").is_some(), width < 600., "{key}");
            let panel = if changes {
                "working-diff-header-src/lib.rs"
            } else {
                "file-panel"
            };
            assert!(rt.find(panel).is_some());
            if width < 600. {
                rt.click("explorer-sheet-close");
                rt.frame(0.016);
                assert!(rt.find("explorer-sheet").is_none());
                assert!(rt.state.explorer_open());
                rt.click(key);
                rt.frame(0.016);
                assert!(rt.find("explorer-sheet").is_some());
            }
        }
    }
}

#[test]
fn desktop_t1_picker_checks_missing_upstream_base() {
    use crate::composer;
    use rune::{Env, Runtime, accesskit::Toggled};

    let mut state = State::default();
    crate::sidebar_actions::new_workspace(&mut state);
    let key = state.selected_composer_key().unwrap();
    let form = composer::workspace_form_mut(&mut state, &key).unwrap();
    form.project.is_git = true;
    form.isolation = composer::WorkspaceIsolation::Worktree;
    form.worktree.default_ref = Some("refs/remotes/upstream/main".into());
    let inputs = state.compose.branches.entry(key).or_default();
    inputs
        .suggestions
        .set(Ok(vec!["refs/remotes/origin/main".into()]))
        .unwrap();
    state.open_menu = Some(crate::state::ShellMenu::WorkspaceRef);
    let mut rt = Runtime::new(state, crate::spec().view, (1280., 900.), Env::new(true, 1.));
    rt.frame(0.);
    assert!(rt.find("new-workspace-ref-main").is_some());
    let tree = rt.accessibility_tree();
    let row = tree
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some("new-workspace-ref-main (upstream)"))
        .unwrap();
    assert_eq!(row.1.toggled(), Some(Toggled::True));
}

/// Each pane's id, tabs and whether it has the focus.
fn panes(s: &State) -> Vec<(u64, Vec<WorkspaceTabSlot>, bool)> {
    s.selected_workspace_layout()
        .unwrap()
        .panes()
        .map(|(pane, focused)| (pane.id, pane.slots.clone(), focused))
        .collect()
}

#[test]
fn what_the_user_chose_opens_in_the_side_panel() {
    let file = |path: &str| WorkspaceTabSlot::Other(WorkspaceTab::File { path: path.into() });
    let diff = WorkspaceTabSlot::Other(WorkspaceTab::WorkingDiff);
    let (mut s, _rx) = fixture();
    s.narrow_window.set(Some(false));
    let chat = s.active_slot().unwrap();
    s.open_explorer_target("main.rs", false, OpenSource::ExplorerFiles, false);
    assert_eq!(panes(&s).len(), 1);

    s.settings.open_in_side_pane = [OpenSource::ExplorerFiles, OpenSource::Diffs].into();
    // An open file shows where it is.
    s.open_explorer_target("main.rs", false, OpenSource::ExplorerFiles, false);
    assert_eq!(panes(&s).len(), 1);
    s.open_explorer_target("a.rs", false, OpenSource::ExplorerFiles, false);
    let [(main, tabs, false), (side, beside, true)] = &panes(&s)[..] else {
        panic!("{:?}", panes(&s))
    };
    assert!(tabs.contains(&chat) && tabs.contains(&file("main.rs")));
    assert_eq!(beside, &[file("a.rs")]);
    assert_eq!(s.active_slot(), Some(file("a.rs")));

    // The next ones join it, wherever the focus is; the others stay with the focus.
    s.focus_pane(*main);
    s.open_working_diff("");
    s.focus_pane(*main);
    s.open_file_tab_from_link("b.rs", None);
    assert!(panes(&s)[0].1.contains(&file("b.rs")));
    assert_eq!(panes(&s)[1].1, [file("a.rs"), diff]);

    // Once closed, the panel comes back for the next one.
    s.focus_pane(*side);
    while panes(&s).iter().any(|(id, ..)| id == side) {
        assert!(s.close_active_tab());
    }
    assert_eq!(panes(&s).len(), 1);
    s.open_explorer_target("c.rs", false, OpenSource::ExplorerFiles, false);
    assert_eq!(panes(&s)[1].1, [file("c.rs")]);

    // A narrow window has no room for it.
    s.narrow_window.set(Some(true));
    s.focus_pane(*main);
    s.open_explorer_target("d.rs", false, OpenSource::ExplorerFiles, true);
    assert!(panes(&s)[0].1.contains(&file("d.rs")));
}

#[test]
fn the_side_panel_leaves_a_draft_without_a_tab_in_its_pane() {
    let (mut s, _rx) = fixture();
    let id = s.selected_workspace.clone();
    s.workspace_tabs.insert(id, Default::default());
    s.selected_agent.clear();
    s.sync_composer_owner();
    s.composer.replace_text("draft");
    s.settings.open_in_side_pane = [OpenSource::Diffs].into();
    s.open_working_diff("");
    let panes = panes(&s);
    assert!(matches!(
        &panes[0].1[..],
        [WorkspaceTabSlot::Other(WorkspaceTab::NewAgent { .. })]
    ));
    s.focus_pane(panes[0].0);
    assert_eq!(s.composer.text, "draft");
}

#[test]
fn the_diff_pill_opens_the_diff_beside_an_open_explorer() {
    let (mut s, _rx) = fixture();
    let diff = ActiveTab::Other(WorkspaceTab::WorkingDiff);
    s.set_explorer_open(false);
    s.open_changes();
    assert_eq!(s.explorer_tab(), ExplorerTab::Changes);
    assert_ne!(s.active_tab, diff);
    s.open_changes();
    assert_eq!(s.active_tab, diff);
}

#[test]
fn a_file_opens_from_its_diff() {
    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    let files = s
        .explorer_model()
        .unwrap()
        .changes
        .clone()
        .unwrap()
        .unwrap();
    let path = files.iter().find(|f| !f.is_deleted).unwrap().path.clone();
    s.settings.open_in_side_pane = [OpenSource::DiffFiles].into();
    let mut rt = rune::Runtime::new(s, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    rt.frame(0.);
    file_menu(&mut rt, &path);
    rt.click("diff-file-open");
    let panes = panes(&rt.state);
    assert_eq!(
        panes.last().unwrap().1,
        [WorkspaceTabSlot::Other(WorkspaceTab::File { path })]
    );
    assert_eq!(panes.len(), 2);
}

#[test]
fn a_file_replaces_the_unmodified_one_that_shows() {
    let file = |path: &str| WorkspaceTabSlot::Other(WorkspaceTab::File { path: path.into() });
    let open = |s: &mut State, path: &str| {
        s.open_explorer_target(path, false, OpenSource::ExplorerFiles, false);
    };
    let (mut s, _rx) = fixture();
    let count = panes(&s)[0].1.len();
    open(&mut s, "a.rs");
    open(&mut s, "b.rs");
    let tabs = panes(&s).remove(0).1;
    assert_eq!(tabs.len(), count + 1);
    assert!(tabs.contains(&file("b.rs")) && s.file_tab("a.rs").is_none());
    assert_eq!(s.active_slot(), Some(file("b.rs")));

    // Edits, and tabs that show something else, stay.
    crate::state::file_tab::open_dirty_file(&mut s, "b.rs");
    open(&mut s, "c.rs");
    s.open_working_diff("");
    open(&mut s, "d.rs");
    let tabs = panes(&s).remove(0).1;
    for path in ["b.rs", "c.rs", "d.rs"] {
        assert!(tabs.contains(&file(path)), "{path}");
    }
    // An open one only shows.
    open(&mut s, "c.rs");
    assert_eq!(panes(&s)[0].1, tabs);
}

#[test]
fn opening_to_the_side_takes_an_open_tab_along() {
    let file = WorkspaceTabSlot::Other(WorkspaceTab::File {
        path: "a.rs".into(),
    });
    let diff = WorkspaceTabSlot::Other(WorkspaceTab::WorkingDiff);
    let (mut s, _rx) = fixture();
    let main = panes(&s).remove(0).1;
    let shown = |s: &State| {
        let layout = s.selected_workspace_layout().unwrap();
        layout.panes().next().unwrap().0.selected.clone()
    };
    s.open_file_tab("a.rs");
    let workspace = s.selected_workspace.clone();
    crate::state::select_agent(&mut s, &workspace, main[1].agent_id().unwrap());
    s.open_explorer_beside("a.rs", false);
    // The pane it left shows what it did.
    assert_eq!(shown(&s).as_ref(), Some(&main[1]));
    s.open_explorer_beside("a.rs", true);
    let [(_, left, false), (_, right, true)] = &panes(&s)[..] else {
        panic!("{:?}", panes(&s))
    };
    assert_eq!((left, &right[..]), (&main, &[file, diff.clone()][..]));
    assert_eq!(s.active_slot(), Some(diff));
}

/// Opens the menu of the header of a file in the working diff.
fn file_menu(rt: &mut rune::Runtime<State>, path: &str) {
    let key = format!("working-diff-header-{path}");
    let elements = rt.elements();
    let header = elements.iter().find(|e| e.key.as_ref() == Some(&key));
    let [x, y, w, h] = header.unwrap().rect;
    rt.secondary_down(x + w / 2., y + h / 2.);
    rt.secondary_up(x + w / 2., y + h / 2.);
    rt.frame(1.);
}

#[test]
fn the_header_of_a_file_tells_what_changed_and_has_its_actions() {
    let actions = [
        "open",
        "copy-path",
        "copy-relative-path",
        "reveal",
        "download",
        "duplicate",
        "revert",
    ];
    let shown = |rt: &rune::Runtime<State>| -> Vec<&str> {
        let found = |key: &&str| rt.find(&format!("diff-file-{key}")).is_some();
        actions.into_iter().filter(found).collect()
    };
    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    s.set_explorer_open(false);
    s.row_actions.local = true;
    let Some(Ok(files)) = &mut s.explorer_model_mut().changes else {
        unreachable!()
    };
    let files = std::sync::Arc::make_mut(files);
    files.retain(|file| file.path == "src/main.rs");
    files[0].hunks.clear();
    files[0].additions = 1234.;
    let mut gone = files[0].clone();
    gone.path = "gone.rs".into();
    gone.is_deleted = true;
    files.push(gone);
    let mut rt = rune::Runtime::new(s, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.);
    let elements = rt.elements();
    let texts: Vec<_> = elements.iter().filter_map(|e| e.text.as_deref()).collect();
    for text in ["main.rs", "src", "+1.2k", "gone.rs"] {
        assert!(texts.contains(&text), "{text}: {texts:?}");
    }
    file_menu(&mut rt, "src/main.rs");
    assert_eq!(
        shown(&rt),
        [
            "open",
            "copy-path",
            "copy-relative-path",
            "reveal",
            "download",
            "duplicate"
        ]
    );
    rt.click("diff-file-copy-relative-path");
    rt.frame(2.);
    assert!(working_view(&rt).menu.is_none());
    assert_eq!(
        clipboard.text().as_deref().map(|text| &**text),
        Some("src/main.rs")
    );
    assert_eq!(
        crate::sidebar_archive::take_toast(&mut rt.state).as_deref(),
        Some("相対パスをコピーしました")
    );
    assert!(working_view(&rt).collapsed.is_empty());
    // Nothing is left of a deleted file to open.
    file_menu(&mut rt, "gone.rs");
    assert_eq!(shown(&rt), ["copy-path", "copy-relative-path", "reveal"]);
}

#[test]
fn a_file_of_the_diff_is_found_from_the_directory_of_the_workspace() {
    use paseo_protocol::OptionalNullable::{self, Missing, Null, Value};
    let (mut s, rx) = fixture();
    s.server_info.as_mut().unwrap().features = ["fsEntryDuplicate".into()].into();
    let id = s.selected_workspace.clone();
    let place = |s: &mut State, path: &str, root: &str, cwd: OptionalNullable<String>| {
        let ws = s.workspaces.iter_mut().find(|ws| ws.id == id).unwrap();
        ws.path = path.into();
        let git = ws.git.get_or_insert_default();
        git.repo_root = Some(root.into());
        git.worktree_relative_cwd = cwd;
    };
    let find = |s: &State, path: &str| {
        let file = s.diff_file(path).unwrap();
        (file.target().to_owned(), file.absolute)
    };
    let own = ("src/a.rs".to_owned(), "/repo/app/src/a.rs".to_owned());
    let other = ("/repo/apple/a.rs".to_owned(), "/repo/apple/a.rs".to_owned());
    for (path, cwd) in [
        ("/repo/app", Missing),
        ("/repo/app", Value("app".into())),
        ("/link", Value("app".into())),
    ] {
        place(&mut s, path, "/repo", cwd);
        assert_eq!(find(&s, "app/src/a.rs"), own);
        assert_eq!(find(&s, "apple/a.rs"), other);
    }
    place(&mut s, "/elsewhere", "/repo", Null);
    assert_eq!(find(&s, "apple/a.rs"), other);
    place(&mut s, r"C:\repo\App", r"C:\repo", Value("App".into()));
    assert_eq!(find(&s, "app/src/a.rs").0, "src/a.rs");
    assert_eq!(find(&s, "lib/a.rs").0, r"C:\repo\lib\a.rs");
    place(&mut s, "/repo", "/repo", Value(String::new()));
    assert_eq!(find(&s, "apple/a.rs").0, "apple/a.rs");

    place(&mut s, "/repo/app", "/repo", Missing);
    rx.try_iter().for_each(drop);
    s.duplicate_diff_file("app/src/a.rs");
    s.duplicate_diff_file("apple/a.rs");
    let sent: Vec<_> = rx
        .try_iter()
        .filter_map(|command| match command {
            BridgeCommand::ExplorerDuplicate {
                cwd,
                path,
                generation,
                ..
            } => Some((cwd, path, generation)),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 2);
    assert_eq!((&*sent[0].0, &*sent[0].1), ("/repo/app", "src/a.rs"));
    assert_eq!((&*sent[1].0, &*sent[1].1), ("/repo", "apple/a.rs"));
    // The explorer does not read a folder it does not have.
    s.apply_explorer(
        &s.selected_workspace.clone(),
        "apple/a.rs",
        sent[1].2,
        Ok(ExplorerReply::Duplicated("apple/a copy.rs".into())),
    );
    assert!(
        !rx.try_iter()
            .any(|command| matches!(command, BridgeCommand::ExplorerList { .. }))
    );
    s.open_diff_file("app/src/a.rs");
    let tab = |path: &str| {
        crate::state::ActiveTab::Other(crate::state::WorkspaceTab::File { path: path.into() })
    };
    assert_eq!(s.active_tab, tab("src/a.rs"));
    s.open_diff_file("apple/a.rs");
    assert_eq!(s.active_tab, tab("/repo/apple/a.rs"));
}

#[test]
fn a_file_attaches_to_the_chat_beside_it() {
    use crate::state::{PaneDirection, WorkspaceTab, open_workspace_tab};
    let mut s = State::default();
    open_workspace_tab(&mut s, WorkspaceTab::NewAgent { id: 7 });
    let first = s.selected_composer_key();
    let left = s.selected_workspace_layout().unwrap().focused_pane_id;
    let chat = |s: &State| s.file_chat().map(|(key, _)| key);
    assert_eq!(chat(&s), first);
    assert!(s.split_pane_with_draft(PaneDirection::Right));
    open_workspace_tab(&mut s, WorkspaceTab::NewAgent { id: 8 });
    let second = s.selected_composer_key();
    assert_ne!(first, second);
    let parent = s.active_slot();
    // The diff covers the second chat, so the first is the one that shows.
    s.open_working_diff("");
    let right = s.selected_workspace_layout().unwrap().focused_pane_id;
    assert_eq!(chat(&s), first);
    s.toggle_pane_maximized(right);
    assert!(s.maximized_pane().is_some());
    assert_eq!(chat(&s), first);
    // A tab goes with the chat it was opened from.
    let workspace = s.selected_workspace.clone();
    s.remember_parent_tab(&workspace, parent);
    assert_eq!(chat(&s), second);
    s.explorer_add_to_chat("src/lib.rs");
    assert_eq!(s.compose.attachments[second.as_ref().unwrap()].len(), 1);
    // The chat comes to the front, whatever pane has it.
    assert_eq!(s.selected_composer_key(), second);
    s.open_working_diff("");
    s.tab_parents.clear();
    s.explorer_add_to_chat("src/lib.rs");
    assert_eq!(s.selected_composer_key(), first);
    assert_eq!(s.focused_pane_id(), Some(left));
    assert_eq!(s.compose.attachments[first.as_ref().unwrap()].len(), 1);
    // In a narrow window the diff covers the chat, as the Explorer does.
    s.narrow_window.set(Some(true));
    s.set_explorer_open(true);
    s.open_explorer_target("src/lib.rs", true, OpenSource::Diffs, true);
    assert!(s.explorer_sheet().is_some());
    assert_eq!(chat(&s), first);
    s.explorer_add_to_chat("src/main.rs");
    assert_eq!(s.selected_composer_key(), first);
    assert!(!s.explorer_open());
    assert_eq!(s.compose.attachments[first.as_ref().unwrap()].len(), 2);
    s.narrow_window.set(Some(false));
    // Without a chat in sight there is none.
    s.focus_pane(right);
    s.open_working_diff("");
    s.focus_pane(left);
    open_workspace_tab(&mut s, WorkspaceTab::Setup);
    assert_eq!(chat(&s), None);
}

#[test]
fn a_file_dragged_onto_a_chat_attaches_to_it() {
    use crate::state::{PaneDirection, WorkspaceTab, open_workspace_tab};
    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    crate::state::close_workspace_tab(&mut s, &WorkspaceTab::WorkingDiff);
    open_workspace_tab(&mut s, WorkspaceTab::NewAgent { id: 7 });
    let chat = s.selected_composer_key().unwrap();
    let left = s.focused_pane_id();
    assert!(s.split_pane_with_draft(PaneDirection::Right));
    s.open_working_diff("");
    s.select_explorer_tab(ExplorerTab::Files);
    let mut rt = rune::Runtime::new(s, crate::view, (1600., 900.), rune::Env::new(true, 1.));
    rt.frame(0.);
    let center = |rt: &rune::Runtime<State>, key: &str| {
        let ([x, y, w, h], _) = rt.presented(key).unwrap();
        (x + w / 2., y + h / 2.)
    };
    let onto = center(&rt, &crate::view::pane_key(left, "drop-target"));
    let drag = |rt: &mut rune::Runtime<State>, key: &str| {
        let (x, y) = center(rt, key);
        rt.pointer_down(x, y);
        rt.pointer_move(onto.0, onto.1);
        rt.frame(0.1);
        let over = rt.state.compose.drop_hover;
        rt.pointer_up(onto.0, onto.1);
        rt.frame(0.1);
        assert!(!rt.state.compose.drop_hover);
        over
    };
    let attached = |rt: &rune::Runtime<State>| {
        let attached = rt.state.compose.attachments.get(&chat);
        attached.map_or(0, Vec::len)
    };
    let row = |rt: &rune::Runtime<State>, kind: Kind| {
        let rows = visible_rows(rt.state.explorer_model().unwrap());
        let row = rows.into_iter().find(|row| row.kind == kind).unwrap();
        format!("explorer-row-{}", row.path)
    };
    let folder = row(&rt, Kind::Directory);
    assert!(!drag(&mut rt, &folder));
    assert_eq!(attached(&rt), 0);
    let file = row(&rt, Kind::File);
    assert!(drag(&mut rt, &file));
    assert_eq!(attached(&rt), 1);
    assert_eq!(rt.state.selected_composer_key().as_ref(), Some(&chat));
    let header = rt
        .elements()
        .iter()
        .find(|e| e.label.as_deref() == Some("src/main.rs 変更"))
        .and_then(|e| e.key.clone())
        .unwrap();
    assert!(drag(&mut rt, &header));
    assert_eq!(attached(&rt), 2);
    // Not into a chat of another workspace, nor into the form for a new one.
    let file = crate::composer::DraggedFile {
        workspace: "elsewhere".into(),
        path: "a.rs".into(),
    };
    assert!(!file.fits(&rt.state, &chat));
    open_workspace_tab(&mut rt.state, WorkspaceTab::NewWorkspace { id: 9 });
    let file = crate::composer::DraggedFile {
        workspace: rt.state.selected_workspace.clone(),
        path: "a.rs".into(),
    };
    assert!(file.fits(&rt.state, &chat));
    let form = rt.state.selected_composer_key().unwrap();
    assert!(!file.fits(&rt.state, &form));
    assert!(rt.state.split_pane_with_draft(PaneDirection::Right));
    assert!(!file.fits(&rt.state, &form));
    // Nor while the chat uploads another.
    let upload = crate::composer::ComposerAttachment {
        id: 99,
        name: "a.txt".into(),
        size: 1,
        mime_type: "text/plain".into(),
        kind: crate::composer::AttachmentKind::File {
            path: "/tmp/a.txt".into(),
            status: crate::composer::UploadStatus::Uploading(1),
        },
    };
    crate::composer::push_attachment(&mut rt.state, &chat, upload);
    assert!(!file.fits(&rt.state, &chat));
}

#[test]
fn revealing_a_file_scrolls_to_its_row() {
    let mut state = State::default();
    crate::scenes::explorer_files(&mut state);
    let entries = (0..100).map(|n| entry(&format!("src/{n:03}.rs"), Kind::File, 0, ""));
    state
        .explorer_model_mut()
        .listings
        .insert("src".into(), Listing::Loaded(entries.collect()));
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    rt.frame(0.);
    for path in ["src/090.rs", "src/002.rs"] {
        rt.update(|state, _| state.reveal_explorer_entry(path, false));
        for _ in 0..60 {
            rt.frame(1. / 60.);
        }
        assert!(rt.state.explorer_model().unwrap().reveal.is_none());
        let key = format!("explorer-row-{path}");
        let elements = rt.elements();
        let row = elements.iter().find(|e| e.key.as_ref() == Some(&key));
        let [_, y, _, h] = row.unwrap().rect;
        assert!(y > 0. && y + h <= 800., "{path} at {y}");
    }
}

#[test]
fn revealing_a_file_reads_its_folders_again() {
    let (mut state, rx) = fixture();
    let m = state.explorer_model_mut();
    m.listings.insert(ROOT.into(), root());
    m.listings.insert("src".into(), Listing::Loaded(vec![]));
    rx.try_iter().for_each(drop);
    state.reveal_explorer_entry("src/deep/new.rs", false);
    let mut listed: Vec<_> = rx
        .try_iter()
        .filter_map(|command| match command {
            BridgeCommand::ExplorerList { path, .. } => Some(path),
            _ => None,
        })
        .collect();
    listed.sort();
    assert_eq!(listed, [ROOT, "src", "src/deep"]);
}

#[test]
fn the_source_of_a_diff_is_selected_and_copied_from_its_menu() {
    use paseo_protocol::ReviewCommentSide::{New, Old};
    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    let mut s = State::default();
    crate::scenes::working_diff_scene(&mut s);
    s.set_explorer_open(false);
    let Some(Ok(files)) = &mut s.explorer_model_mut().changes else {
        unreachable!()
    };
    let files = std::sync::Arc::make_mut(files);
    files.retain(|file| file.path == "src/main.rs");
    files[0].hunks.remove(0);
    // An empty line in between.
    let mut empty = files[0].hunks[0].lines[1].clone();
    empty.content.clear();
    files[0].hunks[0].lines.insert(2, empty);
    let mut rt = Runtime::new(s, crate::view, (1280., 800.), Env::new(true, 1.));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.);
    let mut now = 0.;
    let mut settle = |rt: &mut Runtime<State>| {
        for _ in 0..3 {
            now += 0.2;
            rt.frame(now);
        }
    };
    let texts = |rt: &Runtime<State>, key: &str| -> Vec<[f32; 4]> {
        let found = rt.elements().into_iter();
        let found = found.filter(|found| found.key.as_deref() == Some(key));
        found.map(|found| found.rect).collect()
    };
    let press = |rt: &mut Runtime<State>, [x, y, _, h]: [f32; 4]| {
        rt.pointer_move(x + 20., y + h / 2.);
        rt.secondary_down(x + 20., y + h / 2.);
        rt.secondary_up(x + 20., y + h / 2.);
    };
    let copied = || clipboard.text().map(|text| text.to_string());

    let lines = texts(&rt, "diff-source");
    assert_eq!(lines.len(), 6);
    // The line under the pointer, with nothing selected.
    press(&mut rt, lines[3]);
    settle(&mut rt);
    let menu = working_view(&rt).menu.clone().unwrap();
    assert_eq!(menu.selected, None);
    rt.click("diff-source-copy");
    settle(&mut rt);
    assert_eq!(copied().as_deref(), Some("    serve(3000);"));
    press(&mut rt, lines[4]);
    settle(&mut rt);
    rt.click("diff-source-copy-line");
    settle(&mut rt);
    assert_eq!(copied().as_deref(), Some("    serve(PORT);"));
    press(&mut rt, lines[3]);
    settle(&mut rt);
    rt.click("diff-source-copy-line");
    settle(&mut rt);
    assert_eq!(copied().as_deref(), Some("    serve(3000);"));
    assert!(working_view(&rt).menu.is_none());
    // A press beside the lines has none.
    let mut header = texts(&rt, "working-diff-header-src/main.rs")[0];
    header[1] += 500.;
    press(&mut rt, header);
    settle(&mut rt);
    let menu = working_view(&rt).menu.clone().unwrap();
    assert!(menu.line.is_none() && menu.selected.is_none());
    rt.click("diff-source-select-all");
    settle(&mut rt);
    press(&mut rt, lines[1]);
    settle(&mut rt);
    rt.click("diff-source-copy");
    settle(&mut rt);
    let all = "@@ -24,3 +24,3 @@\nfn main() {\n\n    serve(3000);\n    serve(PORT);\n}";
    assert_eq!(copied().as_deref(), Some(all));
    let drag = |rt: &mut Runtime<State>, from: [f32; 4], to: [f32; 4]| {
        rt.pointer_move(from[0] + 1., from[1] + from[3] / 2.);
        rt.pointer_down(from[0] + 1., from[1] + from[3] / 2.);
        rt.frame(20.);
        rt.pointer_move(to[0] + to[2] - 2., to[1] + to[3] / 2.);
        rt.frame(20.1);
        rt.pointer_up(to[0] + to[2] - 2., to[1] + to[3] / 2.);
        rt.frame(20.2);
    };
    let command = |rt: &mut Runtime<State>, key| {
        let mac = cfg!(target_os = "macos");
        rt.key(KeyEvent {
            key: Key::Command(key),
            mods: Mods {
                cmd: mac,
                ctrl: !mac,
                ..Default::default()
            },
        });
        rt.frame(20.3);
    };
    let copy = |rt: &mut Runtime<State>| command(rt, 'c');
    drag(&mut rt, lines[1], lines[3]);
    copy(&mut rt);
    let part = "fn main() {\n\n    serve(3000);";
    assert_eq!(copied().as_deref(), Some(part));
    // The line break alone, which the menu copies as well.
    let end = [lines[1][0] + lines[1][2] - 3., lines[1][1], 0., lines[1][3]];
    let start = [lines[2][0], lines[2][1], 3., lines[2][3]];
    drag(&mut rt, end, start);
    copy(&mut rt);
    assert_eq!(copied().as_deref(), Some("\n"));
    drag(&mut rt, lines[1], lines[3]);
    copy(&mut rt);
    drag(&mut rt, end, start);
    press(&mut rt, lines[4]);
    rt.frame(20.4);
    rt.frame(20.6);
    rt.click("diff-source-copy");
    rt.frame(20.7);
    assert_eq!(copied().as_deref(), Some("\n"));

    // Of a split diff, one side.
    rt.update(|s, _| s.prefs.toggle_diff_layout());
    rt.frame(21.);
    rt.frame(21.2);
    let (old, new) = (texts(&rt, "diff-source-old"), texts(&rt, "diff-source-new"));
    assert_eq!((old.len(), new.len()), (5, 4));
    drag(&mut rt, old[1], old[3]);
    assert_eq!(working_view(&rt).side, Some(Old));
    copy(&mut rt);
    assert_eq!(copied().as_deref(), Some(part));
    drag(&mut rt, new[0], new[2]);
    assert_eq!(working_view(&rt).side, Some(New));
    copy(&mut rt);
    let part = "fn main() {\n\n    serve(PORT);";
    assert_eq!(copied().as_deref(), Some(part));
    assert!(clipboard.content().unwrap().html().is_none());
    // Up to the start of the next line.
    let start = [old[2][0], old[2][1], 3., old[2][3]];
    drag(&mut rt, old[1], start);
    copy(&mut rt);
    assert_eq!(copied().as_deref(), Some("fn main() {\n"));
    let end = [old[1][0] + old[1][2] - 3., old[1][1], 0., old[1][3]];
    drag(&mut rt, end, start);
    copy(&mut rt);
    assert_eq!(copied().as_deref(), Some("\n"));
    // Beside the lines, all of the side that is selected in.
    drag(&mut rt, old[1], old[3]);
    let mut header = texts(&rt, "working-diff-header-src/main.rs")[0];
    header[1] += 500.;
    press(&mut rt, header);
    rt.frame(21.4);
    rt.frame(21.6);
    rt.click("diff-source-select-all");
    rt.frame(21.7);
    copy(&mut rt);
    let all = "@@ -24,3 +24,3 @@\nfn main() {\n\n    serve(3000);\n}";
    assert_eq!(copied().as_deref(), Some(all));
    // Or both, when it goes from one to the other.
    drag(&mut rt, old[3], new[2]);
    copy(&mut rt);
    let both = "    serve(3000);\n    serve(PORT);";
    assert_eq!(copied().as_deref(), Some(both));
    // Cmd+A then takes the side where that ended.
    command(&mut rt, 'a');
    rt.frame(20.4);
    assert_eq!(working_view(&rt).side, Some(New));
    copy(&mut rt);
    let all = "fn main() {\n\n    serve(PORT);\n}";
    assert_eq!(copied().as_deref(), Some(all));
    // The header of a hunk is of neither side.
    drag(&mut rt, new[1], [old[0][0], old[0][1], 12., old[0][3]]);
    assert_eq!(working_view(&rt).side, None);
    command(&mut rt, 'a');
    copy(&mut rt);
    assert_eq!(copied().as_deref(), Some(all));
    drag(&mut rt, old[3], new[2]);
    assert_eq!(working_view(&rt).side, None);
    // And beside the lines all of the side where that ends.
    press(&mut rt, header);
    rt.frame(21.8);
    rt.frame(21.9);
    rt.click("diff-source-select-all");
    rt.frame(21.95);
    copy(&mut rt);
    let all = "fn main() {\n\n    serve(PORT);\n}";
    assert_eq!(copied().as_deref(), Some(all));
    for (line, all) in [
        (
            old[2],
            "@@ -24,3 +24,3 @@\nfn main() {\n\n    serve(3000);\n}",
        ),
        (new[1], "fn main() {\n\n    serve(PORT);\n}"),
        (old[0], "fn main() {\n\n    serve(PORT);\n}"),
    ] {
        press(&mut rt, line);
        rt.frame(22.);
        rt.frame(22.5);
        rt.click("diff-source-select-all");
        rt.frame(23.);
        rt.frame(23.5);
        copy(&mut rt);
        assert_eq!(copied().as_deref(), Some(all));
    }
}

#[test]
fn a_long_diff_shows_the_file_that_was_opened_and_copies_what_is_off_the_screen() {
    let mut state = State::default();
    crate::scenes::working_diff_scene(&mut state);
    state.set_explorer_open(false);
    let Some(Ok(files)) = &mut state.explorer_model_mut().changes else {
        unreachable!()
    };
    let files = std::sync::Arc::make_mut(files);
    let mut long = files
        .iter()
        .find(|f| f.path == "src/main.rs")
        .unwrap()
        .clone();
    let line = long.hunks[0].lines[1].clone();
    long.hunks.truncate(1);
    long.hunks[0].lines = (0..500)
        .map(|n| paseo_protocol::checkout::DiffLine {
            content: format!("line {n}"),
            tokens: None,
            ..line.clone()
        })
        .collect();
    let mut last = long.clone();
    last.path = "src/last.rs".into();
    *files = vec![long, last];
    let key = format!("working-diff-{}", state.selected_workspace);
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.);
    // Only the rows around the view are built.
    assert!(rt.find("working-diff-header-src/last.rs").is_none());
    rt.update(|_, tx| tx.scroll_center("working-diff-header-src/last.rs"));
    for frame in 1..40 {
        rt.frame(f64::from(frame) / 20.);
    }
    let elements = rt.elements();
    let header = Some("working-diff-header-src/last.rs");
    let header = elements.iter().find(|e| e.key.as_deref() == header);
    let [_, y, _, h] = header.unwrap().rect;
    assert!(y > 0. && y + h <= 800., "at {y}");
    rt.update(|_, tx| tx.select_all_text(key));
    rt.frame(5.);
    let mac = cfg!(target_os = "macos");
    rt.key(rune::KeyEvent {
        key: rune::Key::Command('c'),
        mods: rune::Mods {
            cmd: mac,
            ctrl: !mac,
            ..Default::default()
        },
    });
    rt.frame(5.1);
    let copied = clipboard.text().unwrap().to_string();
    assert_eq!(copied.lines().count(), 1002);
    assert!(copied.ends_with("line 498\nline 499"));
}

#[test]
fn long_lines_of_a_diff_scroll_file_by_file_under_headers_that_stay() {
    let mut state = State::default();
    crate::scenes::working_diff_scene(&mut state);
    state.set_explorer_open(false);
    let Some(Ok(files)) = &mut state.explorer_model_mut().changes else {
        unreachable!()
    };
    let files = std::sync::Arc::make_mut(files);
    let mut first = files
        .iter()
        .find(|file| file.path == "src/main.rs")
        .unwrap()
        .clone();
    first.hunks.truncate(1);
    first.hunks[0].lines = (0..100)
        .map(|n| paseo_protocol::checkout::DiffLine {
            content: format!("line {n} {}", "long ".repeat(40)),
            tokens: None,
            r#type: paseo_protocol::checkout::DiffLineType::Context,
        })
        .collect();
    let header = paseo_protocol::checkout::DiffLine {
        r#type: paseo_protocol::checkout::DiffLineType::Header,
        content: format!("@@ -1,100 +1,100 @@ {}", "long ".repeat(40)),
        tokens: None,
    };
    first.hunks[0].lines.insert(0, header);
    let mut last = first.clone();
    last.path = "src/last.rs".into();
    *files = vec![first, last];
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    let mut now = 0.;
    let mut settle = |rt: &mut rune::Runtime<State>| {
        for _ in 0..4 {
            now += 0.5;
            rt.frame(now);
        }
    };
    settle(&mut rt);
    let rects = |rt: &rune::Runtime<State>, key: &str| -> Vec<[f32; 4]> {
        let found = rt.elements().into_iter();
        let found = found.filter(|found| found.key.as_deref() == Some(key));
        let found = found.map(|found| found.rect);
        // What is off the screen is not kept up to date.
        found
            .filter(|[_, y, _, h]| *y + h > 0. && *y < 800.)
            .collect()
    };
    const FIRST: &str = "working-diff-header-src/main.rs";
    const LAST: &str = "working-diff-header-src/last.rs";
    let top = rects(&rt, FIRST)[0][1];
    let before = rects(&rt, "diff-source");
    // After the header of the hunk.
    let row = before[3];
    let one_line = row[3];
    // Up to the edge.
    let clipped = rt.elements().into_iter();
    let mut clipped = clipped.filter(|found| found.key.as_deref() == Some("diff-source"));
    let [x, _, w, _] = clipped.nth(3).unwrap().visible;
    assert_eq!(x + w, 1280.);
    // Sideways, all the lines of the file move, with the header of the hunk, and nothing else does.
    let (x, y) = (row[0] + 100., row[1] + row[3] / 2.);
    rt.pointer_move(x, y);
    rt.wheel_xy(x, y, -120., 0.);
    settle(&mut rt);
    let moved = rects(&rt, "diff-source");
    assert_eq!(moved.len(), before.len());
    for (moved, before) in moved.iter().zip(&before) {
        assert!(
            (moved[0] - (before[0] - 120.)).abs() < 0.5,
            "{moved:?} {before:?}"
        );
        assert_eq!(moved[1], before[1]);
    }
    assert_eq!(rects(&rt, FIRST)[0][1], top);
    // To the end of the longest, which is the header, and back.
    rt.wheel_xy(x, y, -50_000., 0.);
    settle(&mut rt);
    let end = rects(&rt, "diff-source")[0];
    assert!((end[0] + end[2] - 1272.).abs() < 1., "{end:?}");
    // Where that ends before any scrolling.
    let furthest = before[0][0] + end[2];
    rt.wheel_xy(x, y, 50_000., 0.);
    settle(&mut rt);
    rt.wheel_xy(x, y, -120., 0.);
    settle(&mut rt);
    // Down, the lines go under the header.
    rt.wheel_xy(x, y, 0., -600.);
    settle(&mut rt);
    assert_eq!(rects(&rt, FIRST)[0][1], top);
    assert!(rects(&rt, "diff-source")[0][0] < row[0] - 100.);
    // The next file has its own header there, and its own lines.
    rt.wheel_xy(x, y, 0., -(100. * one_line + 100.));
    settle(&mut rt);
    assert_eq!(rects(&rt, LAST)[0][1], top);
    assert_eq!(rects(&rt, "diff-source").last().unwrap()[0], row[0]);
    rt.wheel_xy(x, y, 0., 20_000.);
    settle(&mut rt);
    assert!((rects(&rt, "diff-source")[0][0] - moved[0][0]).abs() < 0.5);

    // The scroll bar is below the last line, and is dragged.
    const BAR: &str = "diff-sideways-bar-0";
    assert!(rects(&rt, BAR).is_empty());
    rt.update(|_, tx| tx.scroll_center(LAST));
    settle(&mut rt);
    let bar = rects(&rt, BAR)[0];
    assert_eq!(bar[1] + bar[3], rects(&rt, LAST)[0][1]);
    let last_line = |rt: &rune::Runtime<State>| {
        let lines = rects(rt, "diff-source").into_iter();
        let mut lines = lines.filter(|line| line[1] < bar[1]);
        lines.next_back().unwrap()
    };
    let [start, y_last, _, h_last] = last_line(&rt);
    assert!(y_last + h_last <= bar[1]);
    let (from, to) = (bar[0] + 200., bar[1] + 5.);
    rt.pointer_move(from, to);
    rt.pointer_down(from, to);
    settle(&mut rt);
    assert!(
        (last_line(&rt)[0] - start).abs() < 0.5,
        "grabbed, not moved"
    );
    rt.pointer_move(from + 50., to);
    settle(&mut rt);
    assert!(last_line(&rt)[0] < start - 50.);
    rt.pointer_move(from + 5_000., to);
    settle(&mut rt);
    let end = last_line(&rt)[0];
    assert!((end - (row[0] + 1272. - furthest)).abs() < 1., "{end}");
    rt.pointer_move(from, to);
    settle(&mut rt);
    rt.pointer_up(from, to);
    settle(&mut rt);
    assert!((last_line(&rt)[0] - start).abs() < 0.5);
    rt.pointer_move(x, y);
    rt.wheel_xy(x, y, 0., 20_000.);
    settle(&mut rt);

    // Both sides of a split diff move together.
    rt.update(|s, _| s.prefs.toggle_diff_layout());
    settle(&mut rt);
    let sides = |rt: &rune::Runtime<State>| {
        ["diff-source-old", "diff-source-new"].map(|key| rects(rt, key)[0][0])
    };
    let [old, new] = sides(&rt);
    rt.wheel_xy(x, y, -50., 0.);
    settle(&mut rt);
    let [old_moved, new_moved] = sides(&rt);
    assert!((old - old_moved - 50.).abs() < 0.5 && (new - new_moved - 50.).abs() < 0.5);
    rt.update(|s, _| s.prefs.toggle_diff_layout());
    settle(&mut rt);

    // Wrapped, there is nothing to scroll.
    rt.click("changes-toggle-wrap-lines");
    settle(&mut rt);
    assert!(rt.state.prefs.wraps_diffs());
    let wrapped = rects(&rt, "diff-source");
    assert_eq!([wrapped[0][0], wrapped[1][0]], [before[0][0], row[0]]);
    assert!(wrapped[0][3] > one_line * 1.5 && wrapped[1][3] > one_line * 1.5);
    let elements = rt.elements();
    let mut keys = elements.iter().filter_map(|found| found.key.as_deref());
    assert!(!keys.any(|key| key.starts_with("diff-sideways-")));
    // Also where there is no space in it.
    rt.update(|state, _| {
        let Some(Ok(files)) = &mut state.explorer_model_mut().changes else {
            unreachable!()
        };
        let lines = &mut std::sync::Arc::make_mut(files)[0].hunks[0].lines;
        lines[0].content = "@".repeat(300);
        lines[1].content = "x".repeat(300);
    });
    settle(&mut rt);
    let wrapped = rects(&rt, "diff-source");
    assert!(wrapped[0][3] > one_line * 1.5 && wrapped[1][3] > one_line * 1.5);
}

#[test]
fn the_header_of_a_hunk_scrolls_a_diff_only_where_it_does_not_fit() {
    use paseo_protocol::checkout::{DiffLine, DiffLineType};

    let mut state = State::default();
    crate::scenes::working_diff_scene(&mut state);
    state.set_explorer_open(false);
    state.prefs.toggle_diff_layout();
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    let mut now = 0.;
    // How far a header that many columns long is scrolled.
    let mut scrolled = |columns: usize| {
        rt.update(|state, _| {
            let Some(Ok(files)) = &mut state.explorer_model_mut().changes else {
                unreachable!()
            };
            let files = std::sync::Arc::make_mut(files);
            files.retain(|file| file.path == "src/main.rs");
            files[0].hunks.truncate(1);
            let lines = &mut files[0].hunks[0].lines;
            lines.retain(|line| line.r#type != DiffLineType::Header);
            let header = DiffLine {
                r#type: DiffLineType::Header,
                content: "@".repeat(columns),
                tokens: None,
            };
            lines.insert(0, header);
        });
        let mut settle = |rt: &mut rune::Runtime<State>| {
            for _ in 0..4 {
                now += 0.5;
                rt.frame(now);
            }
        };
        settle(&mut rt);
        let source = |rt: &rune::Runtime<State>| {
            let found = rt.elements().into_iter();
            let mut found = found.filter(|found| found.key.as_deref() == Some("diff-source-old"));
            found.next().unwrap().rect
        };
        let [x, y, _, h] = source(&rt);
        rt.pointer_move(x + 50., y + h / 2.);
        rt.wheel_xy(x + 50., y + h / 2., -5_000., 0.);
        settle(&mut rt);
        x - source(&rt)[0]
    };
    // Wider than one side, not than both.
    assert_eq!(scrolled(90), 0.);
    let far = scrolled(200);
    assert!(far > 300. && far < 900., "{far}");
}

#[test]
fn a_drag_beside_a_line_of_one_side_ends_on_that_side() {
    use paseo_protocol::checkout::{DiffLine, DiffLineType};
    use rune::{Key, KeyEvent, Mods};

    let mut state = State::default();
    crate::scenes::working_diff_scene(&mut state);
    state.set_explorer_open(false);
    state.prefs.toggle_diff_layout();
    let Some(Ok(files)) = &mut state.explorer_model_mut().changes else {
        unreachable!()
    };
    let files = std::sync::Arc::make_mut(files);
    files.retain(|file| file.path == "src/main.rs");
    files[0].hunks.truncate(1);
    let line = |kind, content: &str| DiffLine {
        r#type: kind,
        content: content.into(),
        tokens: None,
    };
    files[0].hunks[0].lines = vec![
        line(DiffLineType::Context, "first"),
        line(DiffLineType::Remove, "gone"),
        line(DiffLineType::Remove, "gone too"),
        line(DiffLineType::Context, "last"),
    ];
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    let mut now = 0.;
    let mut frame = |rt: &mut rune::Runtime<State>| {
        now += 0.2;
        rt.frame(now);
    };
    frame(&mut rt);
    frame(&mut rt);
    let lines = |key: &str| -> Vec<[f32; 4]> {
        let found = rt.elements().into_iter();
        let found = found.filter(|found| found.key.as_deref() == Some(key));
        found.map(|found| found.rect).collect()
    };
    // The header of the hunk is on the old side.
    let (old, new) = (lines("diff-source-old"), lines("diff-source-new"));
    assert_eq!((old.len(), new.len()), (5, 2));
    let middle = |[_, y, _, h]: [f32; 4]| y + h / 2.;
    rt.pointer_move(old[1][0] + 1., middle(old[1]));
    rt.pointer_down(old[1][0] + 1., middle(old[1]));
    frame(&mut rt);
    for x in [old[2][0] + 20., new[0][0] + 20., new[0][0] + 40.] {
        rt.pointer_move(x, middle(old[2]));
        frame(&mut rt);
        frame(&mut rt);
    }
    rt.pointer_up(new[0][0] + 40., middle(old[2]));
    frame(&mut rt);
    let mac = cfg!(target_os = "macos");
    for key in ['a', 'c'] {
        rt.key(KeyEvent {
            key: Key::Command(key),
            mods: Mods {
                cmd: mac,
                ctrl: !mac,
                ..Default::default()
            },
        });
        frame(&mut rt);
    }
    let copied = clipboard.text().map(|text| text.to_string()).unwrap();
    assert!(copied.ends_with("first\ngone\ngone too\nlast"), "{copied}");
}

#[test]
fn two_diffs_side_by_side_scroll_on_their_own() {
    let mut state = State::default();
    crate::scenes::working_diff_scene(&mut state);
    state.set_explorer_open(false);
    crate::state::open_workspace_tab(&mut state, WorkspaceTab::WorkingDiff);
    let side = state.ensure_side_pane().unwrap();
    let workspace = state.selected_workspace.clone();
    let layout = state.workspace_tabs.get_mut(&workspace).unwrap();
    let pane = layout.pane_mut(side).unwrap();
    let another = WorkspaceTabSlot::Other(WorkspaceTab::WorkingDiff.with_copy(1));
    pane.slots.push(another.clone());
    pane.select(Some(another));
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    for now in [0., 0.5, 1.] {
        rt.frame(now);
    }
    let elements = rt.elements();
    let keys = elements.iter().filter_map(|found| found.key.as_deref());
    let keys = keys.filter(|key| key.starts_with("diff-sideways-") && !key.contains("-bar-"));
    let keys: Vec<_> = keys.collect();
    let unique: std::collections::BTreeSet<_> = keys.iter().collect();
    assert!(keys.len() > 1);
    assert_eq!(unique.len(), keys.len(), "{keys:?}");
}

#[test]
fn the_focus_mode_hides_the_explorer_of_a_wide_window() {
    let mut state = State::default();
    crate::scenes::explorer_files(&mut state);
    let mut rt = rune::Runtime::new(state, crate::view, (1200., 800.), rune::Env::new(true, 1.));
    rt.frame(0.);
    assert!(rt.find("explorer").is_some());
    rt.update(|state, _| state.toggle_focus_mode());
    rt.frame(1.);
    assert!(rt.find("explorer").is_none() && rt.find("explorer-resize").is_none());
    assert!(rt.state.explorer_open());
    rt.update(|state, _| state.toggle_focus_mode());
    rt.frame(2.);
    assert!(rt.find("explorer").is_some());
}

#[test]
fn an_explorer_over_a_narrow_window_is_gone_after_a_visit_elsewhere() {
    let mut state = State::default();
    state.narrow_window.set(Some(true));
    state.set_explorer_open(true);
    state.narrow_window.set(Some(false));
    let other = state.workspaces[1].id.clone();
    crate::state::select_workspace(&mut state, &other);
    state.narrow_window.set(Some(true));
    assert!(!state.explorer_open());
}
