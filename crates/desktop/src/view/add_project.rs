//! The Add project dialog (upstream `add-project-flow`): one tab per way to add a project, on any
//! host that is online. What it holds is in [`crate::state::add_project`].
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use rune::{Color, El, Key, KeyEvent, Mods, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{
    Dialog, DialogMetrics, FieldMetrics, Kit, SegmentedControl, SegmentedMetrics, TextInput,
};

use crate::bridge::{
    AddProjectAction as Action, AddProjectResult as Response, BridgeCommand, ProjectReply,
    RepositoryMatch,
};
use crate::host_route::{Route, RouteKind};
use crate::i18n::{Lang, tr};
use crate::icons;
use crate::sidebar_actions::send;
use crate::sidebar_model::ProjectInfo;
use crate::state::add_project::{
    Model, RowItem, Search, Tab, active_row, clone_destination, clone_rows, default_location,
    existing_rows, hosts, move_active, new_folder_destination, suggested_paths,
    validate_folder_name,
};
use crate::state::{ConnectionStatus, State, displayed_host_id, host_id, send_host_command};
use crate::theme::{Theme, metrics, type_scale};

mod footer;
mod host;
mod list;
mod location;
#[cfg(test)]
mod tests;

const WIDTH: f32 = 520.;
/// Tall enough for the search, five rows and the location, so that no tab resizes the dialog.
const HEIGHT: f32 = 560.;
const PADDING: f32 = 24.;
const RADIUS: f32 = 12.;
const INPUT: &str = "add-project-input";
const LIST: &str = "add-project-list";
const TABS: [Tab; 3] = [Tab::Existing, Tab::Clone, Tab::NewFolder];
/// How soon to look again for an answer.
const POLL: Duration = Duration::from_millis(50);

type Reply = Receiver<Result<Response, String>>;

pub(crate) struct Form {
    model: Model,
    folders: Search<String>,
    folders_asked: Option<Asked>,
    repositories: Search<RepositoryMatch>,
    repositories_asked: Option<Asked>,
    submission: Option<Submitted>,
    host_open: bool,
    location: Option<location::Picker>,
    /// The hosts asked for their features since they came online.
    features_asked: BTreeSet<String>,
    /// Tells a folder chosen for this dialog from one chosen for a dialog closed since.
    alive: Arc<()>,
}

/// A search on its way.
struct Asked {
    host_id: String,
    query: String,
    reply: Reply,
    due: Instant,
}

struct Submitted {
    host_id: String,
    /// The parent folder of a clone or new folder, remembered once it worked.
    location: Option<String>,
    reply: Reply,
    due: Instant,
    /// What to say about a failure that says nothing itself.
    failure: &'static str,
}

/// What a tab shows and does.
struct Shown {
    rows: Vec<RowItem>,
    active: Option<usize>,
    notice: Option<Notice>,
    /// The host is too old for this tab.
    outdated: Option<&'static str>,
    name_error: Option<&'static str>,
    location: String,
    destination: String,
    /// What the main button does, if it can.
    action: Option<Action>,
}

enum Notice {
    Pending,
    Empty(&'static str),
    Error(String),
}

pub(crate) fn open(state: &mut State, preferred: Option<&str>) {
    state.add_project_dialog = Some(Form {
        model: Model::new(hosts(state), preferred),
        folders: Search::default(),
        folders_asked: None,
        repositories: Search::default(),
        repositories_asked: None,
        submission: None,
        host_open: false,
        location: None,
        features_asked: BTreeSet::new(),
        alive: Arc::default(),
    });
}

/// An answer still on its way is dropped with the dialog.
fn close(state: &mut State) {
    state.add_project_dialog = None;
}

/// Whether the hosts to choose from are listed.
pub(crate) fn picker_open(state: &State) -> bool {
    let form = state.add_project_dialog.as_ref();
    form.is_some_and(|form| form.host_open)
}

impl Form {
    fn folders_host(&self) -> Option<&str> {
        let host = self.model.host()?;
        // A host answers a blank query with nothing.
        let on = self.model.tab == Tab::Existing
            && host.online
            && host.can_add
            && !self.model.existing.query.text.trim().is_empty();
        on.then_some(host.server_id.as_str())
    }

    fn repositories_host(&self) -> Option<&str> {
        let host = self.model.host()?;
        let on =
            self.model.tab == Tab::Clone && host.online && host.can_clone && host.can_search_github;
        on.then_some(host.server_id.as_str())
    }

    /// Forgets what was asked of the last host.
    fn host_changed(&mut self) {
        self.folders_asked = None;
        self.repositories_asked = None;
        self.submission = None;
        self.location = None;
    }

    /// Nothing can be entered while a project is added, nor on a host too old for the tab.
    fn locked(&self) -> bool {
        let supported = self.model.host().is_none_or(|host| match self.model.tab {
            Tab::Existing => host.can_add,
            Tab::Clone => host.can_clone,
            Tab::NewFolder => host.can_create,
        });
        self.model.submitting() || !supported
    }

    fn composing(&self) -> bool {
        let model = &self.model;
        [
            &model.existing.query,
            &model.clone.query,
            &model.new_folder.name,
        ]
        .into_iter()
        .any(TextEdit::is_composing)
    }

    /// The text of the current tab.
    fn edit(&mut self) -> &mut TextEdit {
        match self.model.tab {
            Tab::Existing => &mut self.model.existing.query,
            Tab::Clone => &mut self.model.clone.query,
            Tab::NewFolder => &mut self.model.new_folder.name,
        }
    }
}

fn ask(state: &State, server_id: &str, action: Action) -> Option<Reply> {
    let (reply, received) = ProjectReply::channel();
    let command = BridgeCommand::HostAddProject {
        server_id: server_id.to_owned(),
        action,
        reply,
    };
    (state.is_connected() && send(state, command)).then_some(received)
}

/// A failure without words gets those of what was tried.
fn answer(
    received: Result<Result<Response, String>, TryRecvError>,
    failure: &str,
) -> Result<Response, String> {
    match received {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(message)) if !message.trim().is_empty() => Err(message),
        _ => Err(failure.to_owned()),
    }
}

/// Which search to run, and what to say when it fails without words.
struct Kind<T> {
    action: fn(String) -> Action,
    found: fn(Response) -> Option<Vec<T>>,
    failure: &'static str,
    /// Whether a blank query finds something.
    blank: bool,
}

fn folder_search(lang: Lang) -> Kind<String> {
    Kind {
        action: Action::Directories,
        found: |response| match response {
            Response::Directories(paths) => Some(paths),
            _ => None,
        },
        failure: tr(lang, "フォルダを検索できません"),
        blank: false,
    }
}

fn repository_search(lang: Lang) -> Kind<RepositoryMatch> {
    Kind {
        action: Action::Search,
        found: |response| match response {
            Response::Repositories(repositories) => Some(repositories),
            _ => None,
        },
        failure: tr(lang, "GitHub を検索できません"),
        blank: true,
    }
}

/// Takes the answer of a search and sends the next request. Returns whether there is news.
fn poll_search<T>(
    state: &State,
    (search, asked): (&mut Search<T>, &mut Option<Asked>),
    host_id: Option<&str>,
    query: &str,
    kind: &Kind<T>,
    tx: &mut Tx,
) -> bool {
    let mut changed = false;
    asked.take_if(|asked| host_id != Some(asked.host_id.as_str()));
    if let Some(waiting) = asked.take() {
        match waiting.reply.try_recv() {
            Err(TryRecvError::Empty) if Instant::now() < waiting.due => *asked = Some(waiting),
            received => {
                let found = answer(received, kind.failure)
                    .and_then(|response| (kind.found)(response).ok_or(kind.failure.to_owned()));
                search.finish(&waiting.host_id, &waiting.query, found);
                changed = true;
            }
        }
    }
    let now = Instant::now();
    if let Some(query) = search.poll(host_id, query, now)
        && let Some(host_id) = host_id
    {
        *asked = None;
        if query.trim().is_empty() && !kind.blank {
            search.finish(host_id, &query, Ok(Vec::new()));
        } else if let Some(reply) = ask(state, host_id, (kind.action)(query.clone())) {
            *asked = Some(Asked {
                host_id: host_id.to_owned(),
                query,
                reply,
                due: now + Action::SEARCH_TIMEOUT,
            });
        } else {
            search.finish(host_id, &query, Err(kind.failure.to_owned()));
        }
        changed = true;
    }
    if asked.is_some() {
        tx.wake_after(POLL);
    }
    if let Some(settles) = search.wake_after(now) {
        tx.wake_after(settles);
    }
    changed
}

pub(crate) fn poll(state: &mut State, tx: &mut Tx) -> bool {
    let Some(mut form) = state.add_project_dialog.take() else {
        return false;
    };
    let lang = state.settings.lang();
    let mut changed = false;
    let hosts = hosts(state);
    if hosts != form.model.hosts {
        changed = true;
        if form.model.apply_hosts(hosts) {
            form.host_changed();
        }
        let online = |id: &String| {
            let mut hosts = form.model.hosts.iter();
            hosts.any(|host| host.online && host.server_id == *id)
        };
        form.features_asked.retain(online);
        form.host_open &= form.model.selectable_hosts().len() > 1;
    }
    ask_features(state, &mut form);
    if let Some(submitted) = form.submission.take() {
        match submitted.reply.try_recv() {
            Err(TryRecvError::Empty) if Instant::now() < submitted.due => {
                tx.wake_after(POLL);
                form.submission = Some(submitted);
            }
            received => {
                changed = true;
                match answer(received, submitted.failure) {
                    Ok(Response::Added(project)) => {
                        added(state, submitted, project);
                        return true;
                    }
                    Ok(_) => form.model.fail_submission(submitted.failure.to_owned()),
                    Err(message) => form.model.fail_submission(message),
                }
            }
        }
    }
    let host_id = form.folders_host().map(str::to_owned);
    let mut found = poll_search(
        state,
        (&mut form.folders, &mut form.folders_asked),
        host_id.as_deref(),
        &form.model.existing.query.text,
        &folder_search(lang),
        tx,
    );
    let host_id = form.repositories_host().map(str::to_owned);
    found |= poll_search(
        state,
        (&mut form.repositories, &mut form.repositories_asked),
        host_id.as_deref(),
        &form.model.clone.query.text,
        &repository_search(lang),
        tx,
    );
    if found && let Some(active) = shown(state, &form).and_then(|shown| shown.active) {
        list::reveal(active, tx);
    }
    changed |= found | location::poll(state, &mut form, tx);
    state.add_project_dialog = Some(form);
    changed
}

/// Until its features are known, a host counts as able to do everything.
fn ask_features(state: &State, form: &mut Form) {
    let Some(host) = form.model.host() else {
        return;
    };
    let server_id = host.server_id.clone();
    if host.online && !host.features_known && !form.features_asked.contains(&server_id) {
        let command = BridgeCommand::FetchRemoteSettings {
            server_id: server_id.clone(),
        };
        if send_host_command(state, command) {
            form.features_asked.insert(server_id);
        }
    }
}

/// Upstream goes on to the New workspace form of the project it added.
fn added(state: &mut State, submitted: Submitted, project: ProjectInfo) {
    let server_id = submitted.host_id;
    if let Some(location) = submitted.location {
        state
            .add_project_locations
            .insert(server_id.clone(), location);
    }
    if displayed_host_id(state) == server_id {
        state.expanded_groups.insert(project.id.clone());
        crate::composer::form_host::project_added(state, project);
    } else {
        crate::composer::form_host::project_added_on(state, &server_id, project);
    }
}

fn start(state: &mut State, action: Action) {
    let lang = state.settings.lang();
    let Some(form) = &mut state.add_project_dialog else {
        return;
    };
    let Some(host_id) = form.model.host_id.clone() else {
        return;
    };
    if !form.model.start_submission() {
        return;
    }
    form.host_open = false;
    form.location = None;
    let (failure, seconds, location) = match &action {
        // The host itself gives up on a clone after 300 seconds.
        Action::Clone {
            target_directory, ..
        } => (
            tr(lang, "プロジェクトをクローンできません"),
            330,
            Some(target_directory.clone()),
        ),
        Action::Create { parent_path, .. } => (
            tr(lang, "フォルダを作成できません"),
            60,
            Some(parent_path.clone()),
        ),
        _ => (tr(lang, "プロジェクトを追加できません"), 60, None),
    };
    let reply = ask(state, &host_id, action);
    let Some(form) = &mut state.add_project_dialog else {
        return;
    };
    match reply {
        Some(reply) => {
            form.submission = Some(Submitted {
                host_id,
                location,
                reply,
                due: Instant::now() + Duration::from_secs(seconds),
                failure,
            });
        }
        None => form.model.fail_submission(failure.to_owned()),
    }
}

/// Does what the main button says, if it can.
fn submit(state: &mut State, tx: &mut Tx) {
    let form = state.add_project_dialog.as_ref();
    let shown = form.and_then(|form| shown(state, form));
    if let Some(action) = shown.and_then(|shown| shown.action) {
        start(state, action);
        tx.wake_after(POLL);
    }
}

#[cfg(test)]
pub(crate) fn submit_path(state: &mut State, path: &str) {
    start(state, Action::Add(path.to_owned()));
}

/// The system's folder dialog lists the folders of this computer, so it is only for its host.
fn can_browse(state: &State, form: &Form) -> bool {
    let ConnectionStatus::Connected { endpoint } = &state.connection else {
        return false;
    };
    let local = Route::parse(endpoint).is_some_and(|route| route.kind == RouteKind::Local);
    form.model.host().is_some_and(|host| {
        local && host.online && host.can_add && host_id(state) == Some(host.server_id.as_str())
    })
}

/// Adds the chosen folder without asking again.
fn browse(state: &mut State) {
    let Some(form) = &state.add_project_dialog else {
        return;
    };
    let Some(server_id) = form.model.host_id.clone() else {
        return;
    };
    let alive = Arc::downgrade(&form.alive);
    let title = tr(state.settings.lang(), "フォルダを選択");
    crate::file_dialog::open(
        state,
        move || rfd::FileDialog::new().set_title(title).pick_folder(),
        move |state, path| {
            if alive.strong_count() > 0 {
                browsed(state, &server_id, &path.to_string_lossy());
            }
        },
    );
}

fn browsed(state: &mut State, server_id: &str, path: &str) {
    let form = state.add_project_dialog.as_ref();
    let same = |form: &Form| form.model.host_id.as_deref() == Some(server_id);
    if form.is_some_and(|form| same(form) && can_browse(state, form)) {
        start(state, Action::Add(path.to_owned()));
    }
}

fn select_tab(state: &mut State, tab: Tab, tx: &mut Tx) {
    if let Some(form) = &mut state.add_project_dialog
        && !form.model.submitting()
    {
        form.model.select_tab(tab);
        form.location = None;
        tx.focus(INPUT, false);
        tx.wake_after(Duration::ZERO);
    }
}

fn select_row(state: &mut State, index: usize) {
    let form = state.add_project_dialog.as_ref();
    let shown = form.and_then(|form| shown(state, form));
    if let Some(row) = shown.as_ref().and_then(|shown| shown.rows.get(index))
        && let Some(form) = &mut state.add_project_dialog
    {
        form.model.select_row(&row.id);
    }
}

/// The keys of the whole dialog, whatever has focus in it.
fn key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(form) = &state.add_project_dialog else {
        return false;
    };
    if form.model.host().is_none() || form.composing() {
        return false;
    }
    let mods = event.mods;
    // Off macOS, Ctrl reports as Cmd too.
    let control = cfg!(target_os = "macos") && mods.ctrl;
    if mods.cmd && !mods.shift && !mods.alt && !control {
        let tab = ['1', '2', '3']
            .into_iter()
            .zip(TABS)
            .find(|(digit, _)| event.is_command(*digit));
        if let Some((_, tab)) = tab {
            select_tab(state, tab, tx);
        }
        return tab.is_some();
    }
    if mods != Mods::default() {
        return false;
    }
    match event.key {
        Key::Up | Key::Down => {
            let forward = event.key == Key::Down;
            let next = shown(state, form)
                .and_then(|shown| move_active(shown.active, shown.rows.len(), forward));
            if let Some(next) = next {
                select_row(state, next);
                list::reveal(next, tx);
            }
            next.is_some()
        }
        // Any other control that has focus takes Enter itself.
        Key::Enter if tx.focus_within(INPUT) || tx.focus_within(LIST) => {
            submit(state, tx);
            true
        }
        _ => false,
    }
}

fn shown(state: &State, form: &Form) -> Option<Shown> {
    let lang = state.settings.lang();
    let model = &form.model;
    let host = model.host()?;
    let paths = suggested_paths(state, &host.server_id);
    let remembered = state.add_project_locations.get(&host.server_id);
    let default = || default_location(remembered.map(String::as_str), &paths);
    let mut shown = match model.tab {
        Tab::Existing => {
            let query = &model.existing.query.text;
            let found = form.folders.found(form.folders_host(), query);
            let rows = if host.can_add {
                existing_rows(&paths, found.items, query, lang)
            } else {
                Vec::new()
            };
            let selected = model.existing.selected_id.as_deref();
            let active = active_row(&rows, selected, found.pending);
            let outdated = "プロジェクトを追加するにはホストを更新してください";
            let outdated = (!host.can_add).then(|| tr(lang, outdated));
            let empty = if query.trim().is_empty() {
                "フォルダはまだありません"
            } else {
                "一致するフォルダがありません"
            };
            Shown {
                action: active.map(|index| Action::Add(rows[index].id.clone())),
                notice: Some(notice(
                    outdated,
                    found.error,
                    found.pending,
                    tr(lang, empty),
                )),
                rows,
                active,
                outdated,
                name_error: None,
                location: String::new(),
                destination: String::new(),
            }
        }
        Tab::Clone => {
            let query = &model.clone.query.text;
            let found = form.repositories.found(form.repositories_host(), query);
            let rows = if host.can_clone {
                clone_rows(query, found.items, lang)
            } else {
                Vec::new()
            };
            let selected = model.clone.selected_id.as_deref();
            let active = active_row(rows.iter().map(|row| &row.row), selected, found.pending);
            let outdated = "プロジェクトをクローンするにはホストを更新してください";
            let outdated = (!host.can_clone).then(|| tr(lang, outdated));
            let empty = if !host.can_search_github {
                "Git URL または owner/repo を貼り付け"
            } else if query.trim().is_empty() {
                "GitHub を検索、または Git URL を貼り付け"
            } else {
                "一致するプロジェクトがありません"
            };
            let location = model.clone.location.clone().unwrap_or_else(default);
            let repository = active.map(|index| &rows[index]);
            Shown {
                action: repository.map(|repository| Action::Clone {
                    repo: repository.clone_url.clone(),
                    target_directory: location.clone(),
                    protocol: repository.protocol.clone(),
                }),
                destination: clone_destination(&location, repository),
                notice: Some(notice(
                    outdated,
                    found.error,
                    found.pending,
                    tr(lang, empty),
                )),
                rows: rows.into_iter().map(|row| row.row).collect(),
                active,
                outdated,
                name_error: None,
                location,
            }
        }
        Tab::NewFolder => {
            let name = &model.new_folder.name.text;
            let error = validate_folder_name(name, lang);
            let outdated = "フォルダを作成するにはホストを更新してください";
            let location = model.new_folder.location.clone().unwrap_or_else(default);
            Shown {
                action: (host.can_create && error.is_none()).then(|| Action::Create {
                    parent_path: location.clone(),
                    name: name.trim().to_owned(),
                }),
                destination: new_folder_destination(&location, name),
                notice: None,
                rows: Vec::new(),
                active: None,
                outdated: (!host.can_create).then(|| tr(lang, outdated)),
                name_error: error.filter(|_| !name.trim().is_empty()),
                location,
            }
        }
    };
    if !host.online || model.submitting() {
        shown.action = None;
    }
    Some(shown)
}

fn notice(
    outdated: Option<&'static str>,
    error: Option<&str>,
    pending: bool,
    empty: &'static str,
) -> Notice {
    match (outdated, error) {
        (Some(outdated), _) => Notice::Empty(outdated),
        (None, Some(error)) => Notice::Error(error.to_owned()),
        (None, None) if pending => Notice::Pending,
        (None, None) => Notice::Empty(empty),
    }
}

/// Upstream draws the dialog and what opens over it on `surface0`, with larger fields.
fn dialog_kit(t: &Theme, kit: &Kit) -> Kit {
    let mut kit = kit.clone();
    kit.c.layer_01 = t.surface0;
    kit.c.bg_base = t.surface2;
    kit.c.border_focus = t.accent;
    kit.metrics.dialog = Some(DialogMetrics {
        radius: RADIUS,
        ..DialogMetrics::kit(&kit)
    });
    kit.metrics.field = Some(FieldMetrics {
        height: 32.,
        padding_x: 12.,
        radius: 8.,
        focus_width: 2.,
        focus_offset: 1.,
        ..FieldMetrics::kit(&kit)
    });
    kit.metrics.segmented = Some(SegmentedMetrics {
        height: 32.,
        padding_x: 12.,
        radius: 16.,
        inset: 2.,
        gap: 2.,
    });
    kit
}

pub(crate) fn overlay(
    state: &State,
    window_height: f32,
    t: &Theme,
    kit: &Kit,
    layer: &mut Vec<El>,
) {
    let Some(form) = &state.add_project_dialog else {
        return;
    };
    let lang = state.settings.lang();
    let kit = &dialog_kit(t, kit);
    // What opens over the dialog has to come after it.
    let mut over = Vec::new();
    let title = tr(lang, "プロジェクトを追加");
    let close_button = el()
        .key("add-project-close")
        .role("button")
        .label(tr(lang, "閉じる"))
        .focusable(true)
        .press_on_return()
        .size(26., 26.)
        .center()
        .radius(13.)
        // The cross itself lines up with the content below.
        .mr(-5.)
        .hover_fill(t.interaction_highlight)
        .child(icon(&icons::X, metrics::ICON_MD).color(t.foreground_muted))
        .on_press(close);
    let header = row()
        .w_full()
        .min_h(64.)
        .px(PADDING)
        .gap(8.)
        .center_y()
        .border_sides([0., 0., 1., 0.], t.border)
        .child(
            text(title)
                .font(type_scale::base_medium())
                .color(t.foreground)
                .grow(1.),
        )
        .children(host::pill(state, form, t, kit, &mut over))
        .child(close_button);
    let mut body = col()
        .w_full()
        .grow(1.)
        .shrink()
        .min_h(0.)
        .radius(RADIUS)
        .border(1., t.border_accent)
        .on_key_preview(key)
        .child(header);
    match shown(state, form) {
        Some(shown) => {
            let view = View {
                state,
                form,
                shown: &shown,
                locked: form.locked(),
                t,
                kit,
            };
            let content = col()
                .w_full()
                .grow(1.)
                .shrink()
                .min_h(0.)
                .padding(PADDING)
                .gap(16.)
                .child(tabs(form, lang, t, kit))
                .child(view.tab(&mut over));
            body.push_child(content);
            body.push_child(footer::footer(form, &shown, lang, t));
        }
        None => {
            body.push_child(host::none(lang, t));
        }
    }
    Dialog::new("add-project-dialog", title)
        .open(true)
        .width(WIDTH)
        .height(HEIGHT.min(window_height * 0.85))
        .header(false)
        .child(body)
        .on_close(close)
        .build(kit, layer);
    layer.append(&mut over);
}

fn tabs(form: &Form, lang: Lang, t: &Theme, kit: &Kit) -> El {
    let model = &form.model;
    // The track and its thumb use the kit's colours of a dialog and a field.
    let mut kit = kit.clone();
    kit.c.layer_01 = t.surface2;
    kit.c.bg_base = if t.dark { t.surface3 } else { t.surface0 };
    let labels = [
        tr(lang, "既存"),
        tr(lang, "クローン"),
        tr(lang, "新規フォルダ"),
    ];
    let mut tabs = SegmentedControl::new(&labels, TABS.iter().position(|tab| *tab == model.tab))
        .icons(&[
            Some(&icons::FOLDER),
            Some(&icons::GITHUB),
            Some(&icons::FOLDER_PLUS),
        ])
        .width(None)
        .label(tr(lang, "プロジェクトを追加"))
        .on_pick(|state: &mut State, index, tx| select_tab(state, TABS[index], tx));
    let modifier = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };
    for (index, tab) in TABS.into_iter().enumerate() {
        tabs = tabs.help(index, format!("{modifier}{}", index + 1));
        if model.submitting() && tab != model.tab {
            tabs = tabs.segment_state(index, rune_kit::State::Disabled);
        }
    }
    tabs.build(&kit).key("add-project-tabs")
}

/// What the parts of a tab need.
struct View<'a> {
    state: &'a State,
    form: &'a Form,
    shown: &'a Shown,
    /// Nothing can be entered.
    locked: bool,
    t: &'a Theme,
    kit: &'a Kit,
}

impl View<'_> {
    /// Each tab has a key of its own, so that its field starts afresh and takes focus.
    fn tab(&self, over: &mut Vec<El>) -> El {
        let (model, t) = (&self.form.model, self.t);
        let lang = self.state.settings.lang();
        let body = col().w_full().grow(1.).shrink().min_h(0.).gap(12.);
        match model.tab {
            Tab::Existing => {
                let field = TextInput::new(&model.existing.query)
                    .leading_icon(&icons::SEARCH)
                    .label(tr(lang, "フォルダを検索"))
                    .placeholder(tr(lang, "フォルダを検索、またはパスを入力"));
                let mut line = row()
                    .w_full()
                    .center_y()
                    .gap(8.)
                    .child(self.input(field).grow(1.).shrink().min_w(0.));
                if can_browse(self.state, self.form) {
                    let (label, ink) = (tr(lang, "参照"), t.foreground);
                    let glyph = icon(&icons::FOLDER_OPEN, metrics::ICON_SM).color(ink);
                    let button = button("add-project-browse", label, !self.locked, t.surface3, ink)
                        .child(glyph)
                        .child(button_text(label, ink));
                    line.push_child(if self.locked {
                        button
                    } else {
                        button.on_press(browse)
                    });
                }
                body.key("add-project-existing")
                    .child(line)
                    .child(self.list())
            }
            Tab::Clone => {
                let field = TextInput::new(&model.clone.query)
                    .leading_icon(&icons::GITHUB)
                    .label(tr(lang, "GitHub を検索"))
                    .placeholder(tr(lang, "GitHub を検索、または Git URL を貼り付け"));
                body.key("add-project-clone")
                    .child(self.input(field).w_full())
                    .child(self.list())
                    .child(self.location(over))
            }
            Tab::NewFolder => {
                let error = self.shown.name_error;
                let field = TextInput::new(&model.new_folder.name)
                    .label(tr(lang, "フォルダ名"))
                    .placeholder("my-project")
                    .invalid(error.is_some());
                let hint = error
                    .map(|error| (error, t.status_danger))
                    .or(self.shown.outdated.map(|hint| (hint, t.foreground_muted)));
                let hint = hint.map(|(hint, ink)| {
                    text(hint)
                        .key("add-project-name-hint")
                        .font(type_scale::sm())
                        .color(ink)
                        .w_full()
                        .wrap()
                });
                let label = text(tr(lang, "名前"))
                    .font(type_scale::base())
                    .color(t.foreground_muted);
                let name = col()
                    .w_full()
                    .gap(8.)
                    .child(label)
                    .child(self.input(field).w_full())
                    .children(hint);
                body.key("add-project-new-folder")
                    .gap(16.)
                    .child(name)
                    .child(self.location(over))
            }
        }
    }

    /// The field of the tab. It stays focused while locked, so the dialog's keys go on working.
    fn input(&self, field: TextInput) -> El {
        let field = field
            .width(None)
            .read_only(self.locked)
            .autofocus()
            .on_edit(|state: &mut State| {
                let Some(form) = &mut state.add_project_dialog else {
                    unreachable!("the field belongs to the open dialog");
                };
                form.edit()
            })
            .on_change(|state: &mut State, tx: &mut Tx| {
                let Some(form) = &mut state.add_project_dialog else {
                    return;
                };
                match form.model.tab {
                    Tab::NewFolder => form.model.name_changed(),
                    Tab::Existing | Tab::Clone => form.model.query_changed(),
                }
                list::reveal(0, tx);
                tx.wake_after(Duration::ZERO);
            })
            .build(self.kit)
            .key(INPUT);
        if self.locked {
            field.opacity(0.5)
        } else {
            field
        }
    }
}

/// A round button without its content and handler.
fn button(key: &'static str, label: &'static str, enabled: bool, fill: Color, ink: Color) -> El {
    let button = row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(enabled)
        .press_on_return()
        .disabled(!enabled)
        .h(32.)
        .px(16.)
        .gap(8.)
        .center()
        .radius(16.)
        .fill(fill);
    if enabled {
        button.hover_fill(ink.alpha(0.08))
    } else {
        button.opacity(0.5)
    }
}

fn button_text(label: &'static str, ink: Color) -> El {
    text(label).font(type_scale::base_medium()).color(ink)
}

/// The host with the projects of the sidebar, and another one that is online.
pub(crate) fn scene(state: &mut State) {
    *state = State::default();
    let (projects, workspaces) = (state.projects.clone(), state.workspaces.clone());
    crate::scenes::host_picker_scene(state);
    state.host_management.picker_open = false;
    state.page = crate::state::Page::Workspace;
    state.projects = projects;
    state.replace_live_workspaces(workspaces);
    state.connection = ConnectionStatus::Connected {
        endpoint: "127.0.0.1:6767".into(),
    };
    let features = [
        "projectAdd",
        "stableProjectIdentity",
        "projectCreateDirectory",
        "projectGithubClone",
        "workspaceGithubRepositorySearch",
    ]
    .map(str::to_owned);
    let infos = [&mut state.server_info, &mut state.manager_server_info];
    for info in infos.into_iter().flatten() {
        info.features.extend(features.clone());
    }
    open(state, None);
}

pub(crate) fn hosts_scene(state: &mut State) {
    scene(state);
    if let Some(form) = &mut state.add_project_dialog {
        form.host_open = true;
    }
}

pub(crate) fn clone_scene(state: &mut State) {
    scene(state);
    let Some(form) = &mut state.add_project_dialog else {
        return;
    };
    form.model.select_tab(Tab::Clone);
    let repository = |name: &str, description: Option<&str>| RepositoryMatch {
        name_with_owner: format!("getpaseo/{name}"),
        clone_url: format!("https://github.com/getpaseo/{name}.git"),
        description: description.map(str::to_owned),
    };
    let found = vec![
        repository("paseo", Some("Run coding agents from anywhere")),
        repository("skills", None),
        repository("website", Some("The website and its documentation")),
    ];
    if let Some(host_id) = &form.model.host_id
        && let Some(query) = form.repositories.poll(Some(host_id), "", Instant::now())
    {
        form.repositories.finish(host_id, &query, Ok(found));
    }
}

pub(crate) fn new_folder_scene(state: &mut State) {
    scene(state);
    if let Some(form) = &mut state.add_project_dialog {
        form.model.select_tab(Tab::NewFolder);
        form.model.new_folder.name = TextEdit::new("my-app");
    }
}
