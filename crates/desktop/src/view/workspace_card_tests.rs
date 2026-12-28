use rune::{Env, Key, KeyEvent, Runtime};

use super::shorten_path;
use crate::State;
use crate::sidebar_model::{CheckKind, DiffStat, PrCheck};

const ROW: &str = "workspace-ws-awayuki-spec";

fn runtime(state: State) -> Runtime<State> {
    let spec = crate::spec();
    let mut rt = Runtime::new(state, spec.view, spec.size, Env::new(true, 1.0));
    rt.on_key = spec.on_key;
    rt.frame(0.0);
    rt
}

/// Moves the pointer onto an element, or off everything.
fn hover(rt: &mut Runtime<State>, key: Option<&str>) {
    let (x, y) = key.map_or((900.0, 700.0), |key| {
        let [x, y, w, h] = rt.presented(key).unwrap().0;
        (x + w / 3.0, y + h / 2.0)
    });
    rt.pointer_move(x, y);
    settle(rt);
    // The grace period of whatever the pointer left is over.
    rt.update(|state, _| {
        state.turn_overlay.expire(f64::MAX);
    });
    settle(rt);
}

fn settle(rt: &mut Runtime<State>) {
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
}

fn check(kind: CheckKind) -> PrCheck {
    PrCheck {
        name: "ci".into(),
        workflow: None,
        duration: None,
        url: None,
        kind,
        failed: false,
        check_run_id: None,
        workflow_run_id: None,
    }
}

fn state() -> State {
    let mut state = State::default();
    let workspace = state
        .workspaces
        .iter_mut()
        .find(|workspace| workspace.id == "ws-awayuki-spec")
        .unwrap();
    workspace.path = "/Users/someone/src/awayuki".into();
    workspace.branch = Some("feat/spec".into());
    workspace.diff_stat = Some(DiffStat {
        additions: 12,
        deletions: 3,
    });
    let pull_request = workspace.pull_request.as_mut().unwrap();
    pull_request.details.checks = vec![
        check(CheckKind::Success),
        check(CheckKind::Success),
        check(CheckKind::Failure),
        check(CheckKind::Ignored),
    ];
    state
}

#[test]
fn a_row_under_the_pointer_shows_its_details() {
    let mut rt = runtime(state());
    let part = |name: &str| format!("{ROW}-card-{name}");
    assert!(rt.find(&part("body")).is_none());
    hover(&mut rt, Some(ROW));
    for name in [
        "name",
        "pr",
        "diff",
        "host",
        "branch",
        "directory",
        "checks",
        "checks-Success",
        "checks-Failure",
    ] {
        assert!(rt.find(&part(name)).is_some(), "{name}");
    }
    assert!(rt.find(&part("checks-Ignored")).is_none());
    assert!(rt.find(&part("checks-Pending")).is_none());

    // The card stays while the pointer crosses onto it, and its lines copy.
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    hover(&mut rt, Some(&part("directory")));
    rt.click(&part("directory"));
    let copied = clipboard.text().map(|text| text.to_string());
    assert_eq!(copied.as_deref(), Some("/Users/someone/src/awayuki"));
    assert!(rt.find(&part("body")).is_some());

    hover(&mut rt, None);
    assert!(rt.find(&part("body")).is_none());
}

#[test]
fn escape_closes_the_card_and_a_menu_keeps_it_closed() {
    let mut rt = runtime(state());
    let body = format!("{ROW}-card-body");
    hover(&mut rt, Some(ROW));
    assert!(rt.find(&body).is_some());
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);
    assert!(rt.find(&body).is_none());

    hover(&mut rt, None);
    hover(&mut rt, Some(ROW));
    assert!(rt.find(&body).is_some());
    rt.update(|state, _| {
        crate::sidebar_actions::open_row_menu(state, "ws-awayuki-spec", None);
    });
    settle(&mut rt);
    assert!(rt.find(&body).is_none());
}

#[test]
fn only_a_home_directory_is_shortened() {
    for (path, shown) in [
        ("/Users/someone/src/app", "~/src/app"),
        ("/home/someone", "~"),
        ("/srv/app", "/srv/app"),
        ("/Users/", "/Users/"),
    ] {
        assert_eq!(shorten_path(path), shown);
    }
}
