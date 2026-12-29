use super::*;
use crate::state::{ActiveTab, ConnectionStatus, ServerInfoView, close_workspace_tab};
use paseo_protocol::checkout::{DiffHunk, DiffLine, DiffLineType};
use std::sync::mpsc::{Receiver, channel};

fn state() -> (State, Receiver<BridgeCommand>) {
    let (tx, rx) = channel();
    let mut state = State::default();
    state.live_mode = true;
    state.connection = ConnectionStatus::Connected {
        endpoint: "test".into(),
    };
    state.server_info = Some(ServerInfoView {
        features: ["commitsList".into(), "commitBaseClassification".into()].into(),
        ..Default::default()
    });
    state.bridge_commands = Some(tx);
    state.set_explorer_open(true);
    state.select_explorer_tab(ExplorerTab::Changes);
    (state, rx)
}

fn asked(rx: &Receiver<BridgeCommand>) -> Vec<(CommitRead, u64)> {
    let commits = rx.try_iter().filter_map(|command| match command {
        BridgeCommand::ExplorerCommits {
            read, generation, ..
        } => Some((read, generation)),
        _ => None,
    });
    commits.collect()
}

fn commit(sha: &str, on_base: bool, files: &[&str]) -> CheckoutCommit {
    let files = files.iter().map(|path| CheckoutCommitFile {
        path: (*path).to_owned(),
        additions: 1.,
        deletions: 0.,
        status: Some(CheckoutCommitFileStatus::Added),
    });
    CheckoutCommit {
        sha: sha.to_owned(),
        short_sha: sha.chars().take(7).collect(),
        subject: format!("subject of {sha}"),
        author_name: "someone".into(),
        author_date: "2020-01-15T12:00:00Z".into(),
        is_on_remote: on_base,
        is_on_base: Some(on_base),
        files: files.collect(),
    }
}

fn diff(path: &str) -> ExplorerReply {
    let line = |kind, content: &str| DiffLine {
        r#type: kind,
        content: content.to_owned(),
        tokens: None,
    };
    ExplorerReply::CommitFile(Some(Box::new(ParsedDiffFile {
        path: path.to_owned(),
        old_path: None,
        is_new: true,
        is_deleted: false,
        additions: 1.,
        deletions: 0.,
        hunks: vec![DiffHunk {
            old_start: 0.,
            old_count: 0.,
            new_start: 1.,
            new_count: 1.,
            lines: vec![
                line(DiffLineType::Header, "@@ -0,0 +1 @@"),
                line(DiffLineType::Add, "text"),
            ],
        }],
        status: None,
    })))
}

impl State {
    fn answer(&mut self, request: u64, result: Result<ExplorerReply, String>) {
        let workspace = self.selected_workspace.clone();
        self.apply_explorer(&workspace, crate::explorer::ROOT, request, result);
    }

    fn list(&mut self, request: u64, commits: Vec<CheckoutCommit>) {
        let base = Some("refs/remotes/origin/main".to_owned());
        let list = CommitList { base, commits };
        self.answer(request, Ok(ExplorerReply::Commits(list)));
    }

    fn paths(&self, sha: &str) -> Option<Vec<(&str, bool)>> {
        match self.commit_content(sha) {
            CommitContent::Files(files) => Some(
                files
                    .iter()
                    .map(|file| {
                        (
                            &*file.path,
                            file.status == Some(DiffFileStatus::Binary) && file.is_new,
                        )
                    })
                    .collect(),
            ),
            _ => None,
        }
    }
}

fn rect(rt: &rune::Runtime<State>, key: &str) -> [f32; 4] {
    let mut found = rt.elements().into_iter();
    found
        .find(|found| found.key.as_deref() == Some(key))
        .unwrap()
        .rect
}

const SHA: &str = "0123456789abcdef";

#[test]
fn commits_are_read_while_they_show_and_again_when_the_checkout_changes() {
    let (mut state, rx) = state();
    state.sync_changes();
    assert!(asked(&rx).is_empty());
    state.toggle_commits();
    let [(CommitRead::List, request)] = asked(&rx)[..] else {
        panic!()
    };
    state.sync_changes();
    assert!(asked(&rx).is_empty());
    // An error stays until something else asks.
    state.answer(request, Err("no".into()));
    assert!(matches!(state.commits().unwrap().listed, Some(Err(_))));
    state.sync_changes();
    assert!(asked(&rx).is_empty());
    state.toggle_commits();
    state.toggle_commits();
    let [(CommitRead::List, request)] = asked(&rx)[..] else {
        panic!()
    };
    state.list(request, vec![commit(SHA, false, &[])]);
    // A fresh list serves whoever is next.
    state.toggle_commits();
    state.toggle_commits();
    assert!(asked(&rx).is_empty());
    state.answer(0, Ok(ExplorerReply::CheckoutUpdated));
    let [(CommitRead::List, request)] = asked(&rx)[..] else {
        panic!()
    };
    // Another change while the answer is on its way.
    state.answer(0, Ok(ExplorerReply::CheckoutUpdated));
    assert!(asked(&rx).is_empty());
    state.answer(request, Err("no".into()));
    assert!(matches!(state.commits().unwrap().listed, Some(Ok(_))));
    assert!(matches!(asked(&rx)[..], [(CommitRead::List, _)]));
    // A lost connection is made up for.
    state.fail_explorer("gone");
    state.sync_changes();
    assert!(matches!(asked(&rx)[..], [(CommitRead::List, _)]));
    // An older host has no commits to show.
    state.server_info = Some(ServerInfoView {
        features: ["commitsList".into()].into(),
        ..Default::default()
    });
    state.answer(0, Ok(ExplorerReply::CheckoutUpdated));
    assert!(asked(&rx).is_empty());
    assert!(matches!(
        state.commit_content(SHA),
        CommitContent::Unsupported
    ));
}

#[test]
fn the_files_of_a_commit_show_one_by_one_in_its_order() {
    let (mut state, rx) = state();
    state.open_commit(SHA);
    let tab = WorkspaceTab::CommitDiff { sha: SHA.into() };
    assert_eq!(state.active_tab, ActiveTab::Other(tab.clone()));
    let [(CommitRead::List, request)] = asked(&rx)[..] else {
        panic!()
    };
    assert!(matches!(state.commit_content(SHA), CommitContent::Loading));
    let paths = ["a", "b", "c", "d", "e"];
    state.list(request, vec![commit(SHA, false, &paths)]);
    let mut requests = Vec::new();
    for (read, request) in asked(&rx) {
        let CommitRead::File { sha, path } = read else {
            panic!()
        };
        assert_eq!(sha, SHA);
        requests.push((path, request));
    }
    assert_eq!(requests.len(), AT_ONCE);
    assert!(matches!(state.commit_content(SHA), CommitContent::Loading));
    let of = |path: &str| requests.iter().find(|(asked, _)| asked == path).unwrap().1;
    state.answer(of("c"), Ok(diff("c")));
    assert_eq!(state.paths(SHA), Some(vec![("c", false)]));
    let [(CommitRead::File { path, .. }, last)] = &asked(&rx)[..] else {
        panic!()
    };
    assert_eq!(path, "e");
    let last = *last;
    // One without text.
    state.answer(of("a"), Ok(ExplorerReply::CommitFile(None)));
    assert_eq!(state.paths(SHA), Some(vec![("a", true), ("c", false)]));
    state.answer(of("b"), Ok(diff("b")));
    state.answer(last, Ok(diff("e")));
    assert!(asked(&rx).is_empty());
    state.answer(of("d"), Err("no".into()));
    assert!(matches!(state.commit_content(SHA), CommitContent::Failed));
    // Only those are tried again by the next visit.
    state.set_explorer_open(false);
    crate::state::open_workspace_tab(&mut state, WorkspaceTab::WorkingDiff);
    state.sync_changes();
    state.open_commit(SHA);
    let again = asked(&rx);
    let again: Vec<_> = again
        .iter()
        .map(|(read, _)| match read {
            CommitRead::File { path, .. } => path.as_str(),
            CommitRead::List => "list",
        })
        .collect();
    assert_eq!(again, ["a", "d"]);
    // A commit that is not listed any more has none.
    state.open_commit("other");
    assert_eq!(state.paths("other"), Some(vec![]));
    close_workspace_tab(&mut state, &tab);
    state.sync_changes();
    assert!(!state.commits().unwrap().diffs.contains_key(SHA));
}

#[test]
fn a_commit_of_the_list_opens_its_diff() {
    let (mut state, rx) = state();
    state.toggle_commits();
    let request = asked(&rx)[0].1;
    let mut commits: Vec<_> = (0..40)
        .map(|n| commit(&format!("{n:02}aaaaaaaa"), false, &["new.txt"]))
        .collect();
    commits.push(commit("base", true, &[]));
    state.list(request, commits);
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    let settle = |rt: &mut rune::Runtime<State>| {
        for _ in 0..4 {
            rt.frame(0.2);
        }
    };
    settle(&mut rt);
    let [_, top, _, height] = rect(&rt, "explorer-changes-panel");
    let [_, y, _, h] = rect(&rt, "commits-section");
    // Half of the panel at most, at its bottom.
    assert!((h - height / 2.).abs() < 1., "{h} of {height}");
    assert!((y + h - top - height).abs() < 1.);
    assert!(rt.find("commit-row-39aaaaaaaa").is_none());
    assert!(rt.find("commit-row-base").is_none());
    rt.click("commit-row-01aaaaaaaa");
    settle(&mut rt);
    let sha = "01aaaaaaaa".to_owned();
    assert_eq!(
        rt.state.active_tab,
        ActiveTab::Other(WorkspaceTab::CommitDiff { sha: sha.clone() })
    );
    let request = asked(&rx).pop().unwrap().1;
    rt.update(|state, _| state.answer(request, Ok(diff("new.txt"))));
    settle(&mut rt);
    // It is there to be read only.
    assert!(rt.find("commit-diff-header-new.txt").is_some());
    let keys: Vec<_> = rt.elements().into_iter().filter_map(|el| el.key).collect();
    assert!(!keys.iter().any(|key| key.starts_with("review-add")));
    assert!(!keys.iter().any(|key| key.starts_with("working-diff-")));
    rt.click("commit-diff-toggle-layout");
    settle(&mut rt);
    assert_eq!(
        rt.state.prefs.diff_layout(),
        crate::preferences::DiffLayout::Split
    );
    // Two sides do not fit in a narrow window.
    let sides = |rt: &rune::Runtime<State>| {
        let mut found = rt.elements().into_iter();
        found.any(|found| found.key.as_deref() == Some("diff-source-new"))
    };
    assert!(sides(&rt));
    rt.set_viewport((500., 800.), 1.);
    settle(&mut rt);
    assert!(rt.find("commit-diff-header-new.txt").is_some());
    assert!(!sides(&rt) && rt.find("commit-diff-toggle-layout").is_none());
    rt.set_viewport((1280., 800.), 1.);
    settle(&mut rt);
    assert!(sides(&rt));
    rt.click("commits-section-header");
    settle(&mut rt);
    assert!(rt.find("commit-row-01aaaaaaaa").is_none());
    let [_, y, _, h] = rect(&rt, "commits-section");
    let [_, top, _, height] = rect(&rt, "explorer-changes-panel");
    assert!((y + h - top - height).abs() < 1.);

    // Nothing ahead of the base.
    rt.update(|state, _| {
        state.toggle_commits();
        state.answer(0, Ok(ExplorerReply::CheckoutUpdated));
    });
    let request = asked(&rx).pop().unwrap().1;
    rt.update(|state, _| state.list(request, vec![commit("base", true, &[])]));
    settle(&mut rt);
    assert!(rt.find("commits-section-message").is_some());
}
