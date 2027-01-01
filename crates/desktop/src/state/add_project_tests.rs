use super::*;

fn host(server_id: &str, online: bool) -> Host {
    Host {
        server_id: server_id.into(),
        label: server_id.into(),
        online,
        can_add: true,
        can_clone: true,
        can_search_github: true,
        can_create: true,
        features_known: true,
    }
}

fn two_hosts() -> Model {
    Model::new(vec![host("host-1", true), host("host-2", true)], None)
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn type_query(model: &mut Model, text: &str) {
    match model.tab {
        Tab::Existing => model.existing.query = TextEdit::new(text),
        Tab::Clone => model.clone.query = TextEdit::new(text),
        Tab::NewFolder => panic!("the tab has no query"),
    }
    model.query_changed();
}

#[test]
fn opens_on_the_existing_tab_of_an_online_host() {
    let hosts = || vec![host("host-1", true), host("host-2", true)];
    let model = Model::new(hosts(), Some("host-2"));
    assert_eq!(model.tab, Tab::Existing);
    assert_eq!(model.host_id.as_deref(), Some("host-2"));
    assert_eq!(two_hosts().host_id.as_deref(), Some("host-1"));
    assert_eq!(Model::new(Vec::new(), None).host_id, None);

    let offline_first = || vec![host("host-2", false), host("host-1", true)];
    for preferred in [None, Some("host-2"), Some("gone")] {
        let model = Model::new(offline_first(), preferred);
        assert_eq!(model.host_id.as_deref(), Some("host-1"));
    }
    assert_eq!(Model::new(vec![host("host-2", false)], None).host_id, None);
}

#[test]
fn tabs_keep_their_input() {
    let mut model = two_hosts();
    type_query(&mut model, "paseo");
    model.select_tab(Tab::Clone);
    type_query(&mut model, "getpaseo/");
    model.select_tab(Tab::NewFolder);
    model.new_folder.name = TextEdit::new("acme-api");
    model.name_changed();
    model.select_tab(Tab::Existing);
    assert_eq!(model.existing.query.text, "paseo");
    assert_eq!(model.clone.query.text, "getpaseo/");
    assert_eq!(model.new_folder.name.text, "acme-api");
}

#[test]
fn another_host_keeps_typed_text_but_not_picks_and_locations() {
    let mut model = two_hosts();
    type_query(&mut model, "paseo");
    model.select_row("/code/paseo");
    model.select_tab(Tab::Clone);
    model.select_row("acme/app");
    model.set_location("~/clones".into());
    model.select_tab(Tab::NewFolder);
    model.new_folder.name = TextEdit::new("acme-api");
    model.set_location("~/work".into());
    assert_eq!(model.clone.location.as_deref(), Some("~/clones"));
    assert_eq!(model.new_folder.location.as_deref(), Some("~/work"));

    assert!(!model.select_host("host-1"));
    assert!(model.select_host("host-2"));
    assert_eq!(model.host().unwrap().server_id, "host-2");
    assert_eq!(model.tab, Tab::NewFolder);
    assert_eq!(model.existing.query.text, "paseo");
    assert_eq!(model.new_folder.name.text, "acme-api");
    assert_eq!(model.existing.selected_id, None);
    assert_eq!(model.clone.selected_id, None);
    assert_eq!(model.clone.location, None);
    assert_eq!(model.new_folder.location, None);
}

#[test]
fn a_submission_locks_tab_host_and_row_until_it_fails() {
    let mut model = two_hosts();
    model.select_tab(Tab::Clone);
    model.fail_submission("nothing runs".into());
    assert_eq!(model.submission, Submission::Idle);
    assert!(model.start_submission());
    model.select_tab(Tab::Existing);
    model.select_row("acme/app");
    assert!(!model.select_host("host-2"));
    assert!(!model.start_submission());
    assert_eq!(model.tab, Tab::Clone);
    assert_eq!(model.clone.selected_id, None);
    assert_eq!(model.failure(), None);

    model.fail_submission("Unable to clone project".into());
    assert_eq!(model.failure(), Some("Unable to clone project"));
    model.select_tab(Tab::Existing);
    assert_eq!(model.submission, Submission::Idle);
}

#[test]
fn editing_or_another_pick_clears_a_failure() {
    let edits: [fn(&mut Model); 5] = [
        |model| type_query(model, "~/dev"),
        |model| model.select_row("/code/app"),
        |model| model.set_location("~/work".into()),
        Model::name_changed,
        |model| assert!(model.select_host("host-2")),
    ];
    for edit in edits {
        let mut model = two_hosts();
        model.select_tab(Tab::Clone);
        assert!(model.start_submission());
        model.fail_submission("Directory not found".into());
        edit(&mut model);
        assert_eq!(model.submission, Submission::Idle);
    }
}

#[test]
fn an_offline_host_stays_chosen_and_a_removed_one_does_not() {
    let mut model = two_hosts();
    assert!(model.select_host("host-2"));
    type_query(&mut model, "/srv/app");
    model.select_row("/srv/app");

    assert!(!model.apply_hosts(vec![host("host-1", true), host("host-2", false)]));
    assert_eq!(model.host_id.as_deref(), Some("host-2"));
    assert_eq!(model.existing.selected_id.as_deref(), Some("/srv/app"));
    let ids = |model: &Model| {
        let hosts = model.selectable_hosts();
        hosts
            .iter()
            .map(|host| host.server_id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&model), ["host-1", "host-2"]);

    assert!(model.apply_hosts(vec![host("host-1", true)]));
    assert_eq!(model.host_id.as_deref(), Some("host-1"));
    assert_eq!(model.existing.query.text, "/srv/app");
    assert_eq!(model.existing.selected_id, None);

    assert!(!model.apply_hosts(vec![host("host-1", true), host("host-2", false)]));
    assert_eq!(ids(&model), ["host-1"]);
    assert!(!model.select_host("host-2"));

    let mut empty = Model::new(Vec::new(), None);
    assert!(!empty.apply_hosts(vec![host("host-2", false)]));
    assert!(empty.apply_hosts(vec![host("host-2", true)]));
    assert_eq!(empty.host_id.as_deref(), Some("host-2"));
}

#[test]
fn the_active_row_follows_the_pick_and_never_replaces_it() {
    let row = |id: &str, typed| RowItem {
        id: id.into(),
        title: id.into(),
        subtitle: None,
        typed,
    };
    let rows = [row("/code/beta", false), row("/code/alpha", false)];
    assert_eq!(active_row(&rows, Some("/code/alpha"), false), Some(1));
    assert_eq!(active_row(&rows, Some("/code/alpha"), true), Some(1));
    assert_eq!(active_row(&rows, None, false), Some(0));
    assert_eq!(active_row(&rows, None, true), None);
    assert_eq!(active_row(&rows, Some("/code/gone"), false), None);
    assert_eq!(active_row(&[], None, false), None);
    assert_eq!(active_row(&[row("/code", true)], None, true), Some(0));
}

#[test]
fn moving_the_active_row_goes_around() {
    assert_eq!(move_active(Some(2), 3, true), Some(0));
    assert_eq!(move_active(Some(0), 3, false), Some(2));
    assert_eq!(move_active(Some(0), 3, true), Some(1));
    assert_eq!(move_active(Some(2), 3, false), Some(1));
    assert_eq!(move_active(None, 3, true), Some(0));
    assert_eq!(move_active(None, 3, false), Some(2));
    assert_eq!(move_active(None, 0, true), None);
}

const HOST: Option<&str> = Some("host-1");

fn found<'a>(items: &'a [&'a str], pending: bool, error: Option<&'a str>) -> Found<'a, &'a str> {
    Found {
        items,
        pending,
        error,
    }
}

/// A search that was answered for "app" on host-1.
fn answered(result: Result<Vec<&'static str>, String>) -> (Search<&'static str>, Instant) {
    let mut search = Search::default();
    let start = Instant::now();
    assert_eq!(search.poll(None, "app", start), None);
    let now = start + SEARCH_DEBOUNCE;
    assert_eq!(search.poll(HOST, "app", now).as_deref(), Some("app"));
    assert_eq!(search.found(HOST, "app"), found(&[], true, None));
    search.finish("host-1", "app", result);
    (search, now)
}

#[test]
fn a_search_keeps_the_last_items_while_the_next_is_pending() {
    let (search, _) = answered(Ok(vec!["/code/app"]));
    assert_eq!(
        search.found(HOST, "app"),
        found(&["/code/app"], false, None)
    );
    assert_eq!(
        search.found(HOST, "apps"),
        found(&["/code/app"], true, None)
    );
    // Neither another host's answer, even for the same text, nor anything while it is off.
    assert_eq!(search.found(Some("host-2"), "app"), found(&[], true, None));
    assert_eq!(search.found(None, "app"), found(&[], false, None));
}

#[test]
fn a_search_error_goes_with_its_text() {
    let (search, _) = answered(Err("Rate limited".into()));
    assert_eq!(
        search.found(HOST, "app"),
        found(&[], false, Some("Rate limited"))
    );
    assert_eq!(search.found(HOST, "apps"), found(&[], true, None));
}

#[test]
fn a_search_waits_for_the_typing_to_stop() {
    let mut search = Search::<&str>::default();
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    // The first text is not typed, so it goes out at once.
    assert_eq!(search.poll(HOST, "", start).as_deref(), Some(""));
    assert_eq!(search.wake_after(start), None);
    assert_eq!(search.poll(HOST, "a", at(100)), None);
    assert_eq!(search.poll(HOST, "ap", at(300)), None);
    assert_eq!(search.wake_after(at(400)), Some(Duration::from_millis(150)));
    assert_eq!(search.poll(HOST, "ap", at(400)), None);
    assert_eq!(search.poll(HOST, "ap", at(550)).as_deref(), Some("ap"));
    assert_eq!(search.poll(HOST, "ap", at(600)), None);

    // The answer for the text before comes too late.
    search.finish("host-1", "", Ok(vec!["old"]));
    assert_eq!(search.found(HOST, "ap"), found(&[], true, None));
    // Another host is asked at once, and only its answer counts.
    assert_eq!(
        search.poll(Some("host-2"), "ap", at(610)).as_deref(),
        Some("ap")
    );
    search.finish("host-1", "ap", Ok(vec!["old"]));
    search.finish("host-2", "ap", Ok(vec!["new"]));
    assert_eq!(
        search.found(Some("host-2"), "ap"),
        found(&["new"], false, None)
    );
}

#[test]
fn a_search_that_is_back_on_asks_again_unless_it_was_answered() {
    let (mut search, now) = answered(Ok(vec!["/code/app"]));
    assert_eq!(search.poll(None, "app", now), None);
    assert_eq!(search.poll(HOST, "app", now), None);

    let (mut search, now) = answered(Err("Offline".into()));
    assert_eq!(search.poll(HOST, "app", now), None);
    assert_eq!(search.poll(None, "app", now), None);
    assert_eq!(search.poll(HOST, "app", now).as_deref(), Some("app"));
}

/// The paths of the rows, the typed one marked.
fn options(recommended: &[&str], found: &[&str], query: &str) -> Vec<String> {
    existing_rows(&strings(recommended), &strings(found), query, Lang::Ja)
        .into_iter()
        .map(|row| {
            if row.typed {
                format!("typed {}", row.id)
            } else {
                row.id
            }
        })
        .collect()
}

#[test]
fn paths_of_any_platform_can_be_typed() {
    for path in [
        "/repo",
        "~/src",
        r"C:\Users\mo",
        "c:/users/mo",
        r"\\server\share",
    ] {
        assert!(is_path(path), "{path}");
        assert_eq!(options(&[], &[], path), [format!("typed {path}")]);
    }
    for text in ["repo", "repo/sub", "c:repo", "", "日本"] {
        assert!(!is_path(text), "{text}");
    }
}

#[test]
fn a_typed_path_leads_unless_it_is_listed() {
    assert_eq!(
        options(&["/repo/api"], &["/repo/app"], "repo"),
        ["/repo/api", "/repo/app"]
    );
    assert_eq!(
        options(&["/repo/api"], &["/repo/api"], " /repo "),
        ["typed /repo", "/repo/api"]
    );
    assert_eq!(
        options(&["/Users/mo/src/api"], &["/Users/mo/src/api"], "~/src"),
        ["typed ~/src", "/Users/mo/src/api"]
    );
    assert_eq!(
        options(&["/repo/api"], &["/repo/app"], "/repo/app"),
        ["/repo/app"]
    );
}

#[test]
fn recommended_paths_match_loosely_and_come_before_found_ones() {
    let paseo = "/Users/me/projects/paseo";
    assert_eq!(options(&[paseo, " ", paseo], &["/other"], " "), [paseo]);
    assert_eq!(
        options(
            &["/Users/me/projects/paseo-desktop", "/Users/me/documents"],
            &[
                "/Users/me/projects/paseo-plan",
                "/Users/me/projects/paseo-desktop"
            ],
            "pso"
        ),
        [
            "/Users/me/projects/paseo-desktop",
            "/Users/me/projects/paseo-plan"
        ]
    );
    // The host ranked its own.
    assert_eq!(options(&[], &[paseo], "ranked-by-the-host"), [paseo]);
    let both = ["/Users/me/archive/projects/paseo", paseo];
    assert_eq!(options(&both, &[], "projects/pso"), both);
    let editor = "/Users/me/projects/blankpage/editor";
    assert_eq!(options(&[editor], &[], "blank page editor"), [editor]);
    assert_eq!(
        options(&[r"C:\Code\App"], &[], "code/app"),
        [r"C:\Code\App"]
    );
    assert_eq!(
        options(&[paseo], &["/Users/me/documents"], "~"),
        ["typed ~", paseo, "/Users/me/documents"]
    );
}

#[test]
fn folder_rows_show_short_paths() {
    let rows = existing_rows(&[], &strings(&["/home/me/app"]), "/home/me", Lang::Ja);
    let texts = |row: &RowItem| (row.title.clone(), row.subtitle.clone());
    assert_eq!(texts(&rows[0]), ("~".into(), Some("このパスを開く".into())));
    assert_eq!(texts(&rows[1]), ("app".into(), Some("~/app".into())));

    let rows = location_rows("/home/me/b", &strings(&["/home/me/a/x"]), &[], "", Lang::Ja);
    assert_eq!(texts(&rows[0]), ("~/b".into(), None));
    let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "/home/me/b",
            "/home/me/a",
            "~/dev",
            "~/Developer",
            "~/src",
            "~/projects",
            "~/workspace",
            "~"
        ]
    );
    let rows = location_rows("~", &[], &[], "/srv", Lang::Ja);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].typed);
    assert_eq!(
        texts(&rows[0]),
        ("/srv".into(), Some("このフォルダを使う".into()))
    );
}

#[test]
fn urls_and_owner_repo_can_be_cloned_as_typed() {
    for (url, name) in [
        ("git@github.com:getpaseo/paseo.git", "getpaseo/paseo"),
        ("https://github.com/getpaseo/paseo", "getpaseo/paseo"),
        ("https://github.invalid/acme/manual.git", "manual"),
    ] {
        let rows = clone_rows(&format!(" {url} "), &[], Lang::Ja);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].row.id, format!("manual:{url}"));
        assert_eq!(rows[0].row.title, name);
        assert_eq!(rows[0].name_with_owner, name);
        assert_eq!(rows[0].clone_url, url);
        assert_eq!(rows[0].protocol, None);
    }
    let rows = clone_rows("getpaseo/paseo", &[], Lang::Ja);
    let shown: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r.row.title.as_str(),
                r.clone_url.as_str(),
                r.protocol.clone(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            (
                "getpaseo/paseo（HTTPS）",
                "getpaseo/paseo",
                Some(ProjectGithubCloneProtocol::Https)
            ),
            (
                "getpaseo/paseo（SSH）",
                "getpaseo/paseo",
                Some(ProjectGithubCloneProtocol::Ssh)
            ),
        ]
    );
    assert!(rows.iter().all(|row| row.row.typed));
    for query in ["", "paseo", "a/b/c", "a /b", "/b", "a/"] {
        assert!(clone_rows(query, &[], Lang::Ja).is_empty(), "{query}");
    }
}

#[test]
fn an_exact_repository_replaces_the_typed_rows() {
    let repository = |name: &str| RepositoryMatch {
        name_with_owner: name.into(),
        clone_url: format!("https://github.com/{name}.git"),
        description: (name == "acme/app").then(|| "The app".into()),
    };
    let found = [repository("acme/app-web"), repository("acme/app")];
    let titles = |query: &str| {
        clone_rows(query, &found, Lang::Ja)
            .into_iter()
            .map(|row| row.row.title)
            .collect::<Vec<_>>()
    };
    assert_eq!(titles("Acme/App"), ["acme/app", "acme/app-web"]);
    assert_eq!(
        titles("https://github.com/acme/app.git"),
        ["acme/app", "acme/app-web"]
    );
    assert_eq!(
        titles("acme/ap"),
        [
            "acme/ap（HTTPS）",
            "acme/ap（SSH）",
            "acme/app-web",
            "acme/app"
        ]
    );
    let row = clone_rows("acme/app", &found, Lang::Ja).remove(0);
    assert_eq!(row.row.subtitle.as_deref(), Some("The app"));
    assert_eq!(row.protocol, None);
    assert!(!row.row.typed);
}

#[test]
fn the_default_location_is_a_folder_that_exists() {
    let paths = strings(&["/code/app"]);
    assert_eq!(default_location(None, &[]), "~");
    assert_eq!(default_location(None, &paths), "/code");
    assert_eq!(default_location(Some("~/work"), &paths), "~/work");
    assert_eq!(default_location(None, &strings(&[r"\\nas\work"])), "~");
    assert_eq!(default_location(None, &strings(&[r"C:\repo"])), r"C:\");
}

#[test]
fn roots_keep_their_separator() {
    for (path, parent) in [
        (r"C:\repo", Some(r"C:\")),
        ("/repo", Some("/")),
        ("/", None),
        (r"\\nas\work", None),
        (r"\\nas\work\app", Some(r"\\nas\work")),
        ("/code/app/", Some("/code")),
    ] {
        assert_eq!(parent_directory(path), parent, "{path}");
    }
    assert_eq!(join_path(r"C:\", "new-project"), r"C:\new-project");
    assert_eq!(join_path("/", "new-project"), "/new-project");
    assert_eq!(join_path("~", "new-project"), "~/new-project");
}

#[test]
fn destinations_name_the_folder_the_host_makes() {
    assert_eq!(checkout_name("acme/app.git"), "app");
    assert_eq!(checkout_name("acme/app"), "app");
    let rows = clone_rows("https://github.invalid/acme/manual.git", &[], Lang::Ja);
    assert_eq!(clone_destination("~/dev", rows.first()), "~/dev/manual");
    assert_eq!(clone_destination("~/dev", None), "~/dev");
    assert_eq!(
        new_folder_destination("~/dev", " acme-api "),
        "~/dev/acme-api"
    );
    for name in ["", "../invalid", "C:repo"] {
        assert_eq!(new_folder_destination("~/dev", name), "~/dev");
    }
}

#[test]
fn folder_names_stay_inside_the_location() {
    for (name, error) in [
        ("", Some("フォルダ名を入力してください")),
        (" .. ", Some("フォルダ名を入力してください")),
        (".", Some("フォルダ名を入力してください")),
        ("../invalid", Some("スラッシュを含まない名前にしてください")),
        (r"a\b", Some("スラッシュを含まない名前にしてください")),
        ("C:repo", Some("ドライブ文字を含まない名前にしてください")),
        (" acme-api ", None),
        ("日本語", None),
    ] {
        assert_eq!(validate_folder_name(name, Lang::Ja), error, "{name}");
    }
}

fn info(server_id: &str, features: &[&str]) -> ServerInfoView {
    ServerInfoView {
        server_id: server_id.into(),
        hostname: Some(format!("{server_id}.local")),
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        ..Default::default()
    }
}

fn live_state() -> State {
    State {
        connection: ConnectionStatus::Connected {
            endpoint: "test".into(),
        },
        server_info: Some(info("manager", &["projectAdd", "projectGithubClone"])),
        connected_hosts: sample_connected_hosts(),
        ..State::default()
    }
}

#[test]
fn hosts_start_with_the_manager_and_need_its_connection() {
    let mut state = live_state();
    let online = state.connected_hosts[0].clone();
    let online_id = online.server_id.as_option().unwrap().clone();
    let mut same_as_manager = online.clone();
    same_as_manager.server_id = paseo_protocol::RequiredNullable::value("manager".into());
    let mut unknown = online.clone();
    unknown.server_id = paseo_protocol::RequiredNullable::null();
    state
        .connected_hosts
        .extend([same_as_manager, unknown, online]);

    let listed = hosts(&state);
    let shown: Vec<_> = listed
        .iter()
        .map(|h| (h.label.as_str(), h.online))
        .collect();
    assert_eq!(
        shown,
        [
            ("manager.local", true),
            ("Build server", true),
            ("Studio Mac", false)
        ]
    );
    // projectAdd alone is not enough, and nothing is held against an unknown host.
    assert!(listed[0].features_known && !listed[0].can_add && listed[0].can_clone);
    assert!(!listed[0].can_create && !listed[0].can_search_github);
    assert!(!listed[1].features_known && listed[1].can_add && listed[1].can_create);

    state
        .remote_host_features
        .insert(online_id.clone(), BTreeSet::new());
    let host = &hosts(&state)[1];
    assert!(host.features_known && !host.can_add && !host.can_clone);

    // Another displayed host does not become the manager.
    state.manager_server_info = state.server_info.take();
    state.server_info = Some(info(&online_id, &["projectAdd", "stableProjectIdentity"]));
    state.active_host = Some(online_id);
    let listed = hosts(&state);
    assert_eq!(listed[0].server_id, "manager");
    assert!(!listed[0].can_add && listed[1].can_add);

    state.connection = ConnectionStatus::Disconnected {
        reason: "gone".into(),
    };
    assert!(hosts(&state).iter().all(|host| !host.online));
}

#[test]
fn suggested_paths_are_those_of_the_host() {
    let workspace = |root: &str| Workspace {
        project_root_path: root.into(),
        ..Workspace::default()
    };
    let mut state = live_state();
    state.workspaces = vec![workspace("/b"), workspace("/a"), workspace("/b")];
    state.workspaces.push(workspace(""));
    state.host_directories.insert(
        "remote".into(),
        HostWorkspaceDirectory {
            workspaces: vec![workspace("/srv/app")],
            ..Default::default()
        },
    );
    assert_eq!(suggested_paths(&state, "manager"), ["/b", "/a"]);
    assert_eq!(suggested_paths(&state, "remote"), ["/srv/app"]);
    assert!(suggested_paths(&state, "unknown").is_empty());
}
