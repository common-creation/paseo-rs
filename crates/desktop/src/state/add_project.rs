//! What the Add project dialog holds and offers (upstream `add-project-flow`): the hosts a project
//! can go to, the drafts of its three tabs, and the rows and paths made from them. It neither
//! draws nor sends.
use std::time::{Duration, Instant};

use paseo_core::git_remote::parse_git_remote_location;
use paseo_protocol::{HostStatus, ProjectGithubCloneProtocol};

use super::*;
use crate::bridge::RepositoryMatch;
use crate::view::shorten_path;

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Host {
    pub server_id: String,
    pub label: String,
    pub online: bool,
    pub can_add: bool,
    pub can_clone: bool,
    pub can_search_github: bool,
    pub can_create: bool,
    /// Until the features are known, the host counts as able to do everything.
    pub features_known: bool,
}

/// The manager first, then the connected hosts in their saved order.
pub(crate) fn hosts(state: &State) -> Vec<Host> {
    let connected = state.is_connected();
    let mut found: Vec<(&str, bool)> = Vec::new();
    if let Some(manager) = host_id(state) {
        found.push((manager, connected));
    }
    for host in &state.connected_hosts {
        let Some(id) = host.server_id.as_option().filter(|id| !id.is_empty()) else {
            continue;
        };
        if host_id(state) == Some(id.as_str()) {
            continue;
        }
        let online = connected && host.enabled && host.status == HostStatus::Online;
        // A host can be registered more than once; any way to it will do.
        match found.iter_mut().find(|(known, _)| known == id) {
            Some((_, known_online)) => *known_online |= online,
            None => found.push((id, online)),
        }
    }
    found
        .into_iter()
        .map(|(id, online)| {
            let features = state.host_features(id);
            let can = |feature: &str| features.is_none_or(|features| features.contains(feature));
            Host {
                server_id: id.to_owned(),
                label: host_label_for(state, id),
                online,
                can_add: can("projectAdd") && can("stableProjectIdentity"),
                can_clone: can("projectGithubClone"),
                can_search_github: can("workspaceGithubRepositorySearch"),
                can_create: can("projectCreateDirectory"),
                features_known: features.is_some(),
            }
        })
        .collect()
}

/// The project roots of the host's workspaces, in the order of the workspaces.
pub(crate) fn suggested_paths(state: &State, server_id: &str) -> Vec<String> {
    let workspaces = if displayed_host(state) == Some(server_id) {
        state.workspaces.as_slice()
    } else {
        state
            .host_directories
            .get(server_id)
            .map_or(&[][..], |directory| directory.workspaces.as_slice())
    };
    unique_paths(
        workspaces
            .iter()
            .map(|workspace| workspace.project_root_path.as_str()),
    )
}

/// The ways to add a project, in the order of the tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Existing,
    Clone,
    NewFolder,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Submission {
    Idle,
    Submitting(Tab),
    Failed(Tab, String),
}

#[derive(Default)]
pub(crate) struct ExistingDraft {
    pub query: TextEdit,
    /// The picked row by id, so it stays picked when an answer reorders the rows. None means the
    /// first row.
    pub selected_id: Option<String>,
}

#[derive(Default)]
pub(crate) struct CloneDraft {
    pub query: TextEdit,
    pub selected_id: Option<String>,
    /// The parent folder; None means the default of the host.
    pub location: Option<String>,
}

#[derive(Default)]
pub(crate) struct NewFolderDraft {
    pub name: TextEdit,
    /// The parent folder; None means the default of the host.
    pub location: Option<String>,
}

pub(crate) struct Model {
    pub hosts: Vec<Host>,
    pub host_id: Option<String>,
    pub tab: Tab,
    pub existing: ExistingDraft,
    pub clone: CloneDraft,
    pub new_folder: NewFolderDraft,
    pub submission: Submission,
}

fn pick_host(hosts: &[Host], preferred: Option<&str>) -> Option<String> {
    let mut online = hosts.iter().filter(|host| host.online);
    online
        .clone()
        .find(|host| preferred == Some(host.server_id.as_str()))
        .or_else(|| online.next())
        .map(|host| host.server_id.clone())
}

impl Model {
    pub(crate) fn new(hosts: Vec<Host>, preferred: Option<&str>) -> Self {
        Self {
            host_id: pick_host(&hosts, preferred),
            hosts,
            tab: Tab::Existing,
            existing: ExistingDraft::default(),
            clone: CloneDraft::default(),
            new_folder: NewFolderDraft::default(),
            submission: Submission::Idle,
        }
    }

    pub(crate) fn host(&self) -> Option<&Host> {
        self.hosts
            .iter()
            .find(|host| Some(&host.server_id) == self.host_id.as_ref())
    }

    pub(crate) fn submitting(&self) -> bool {
        matches!(self.submission, Submission::Submitting(_))
    }

    /// Why the last submission of the current tab failed.
    pub(crate) fn failure(&self) -> Option<&str> {
        match &self.submission {
            Submission::Failed(tab, message) if *tab == self.tab => Some(message),
            _ => None,
        }
    }

    /// The online hosts, and the chosen one even while it is offline.
    pub(crate) fn selectable_hosts(&self) -> Vec<&Host> {
        self.hosts
            .iter()
            .filter(|host| host.online || Some(&host.server_id) == self.host_id.as_ref())
            .collect()
    }

    /// Takes the current hosts, and says whether the chosen one changed. The chosen host stays
    /// chosen while it is offline, so its drafts never go to another host by themselves.
    pub(crate) fn apply_hosts(&mut self, hosts: Vec<Host>) -> bool {
        self.hosts = hosts;
        if self.host().is_some() {
            return false;
        }
        let picked = pick_host(&self.hosts, None);
        let changed = picked != self.host_id;
        self.set_host(picked);
        changed
    }

    pub(crate) fn select_host(&mut self, server_id: &str) -> bool {
        if self.submitting()
            || self.host_id.as_deref() == Some(server_id)
            || !self
                .hosts
                .iter()
                .any(|host| host.online && host.server_id == server_id)
        {
            return false;
        }
        self.set_host(Some(server_id.to_owned()));
        true
    }

    /// Typed text stays; what belongs to the last host goes.
    fn set_host(&mut self, host_id: Option<String>) {
        self.host_id = host_id;
        self.existing.selected_id = None;
        self.clone.selected_id = None;
        self.clone.location = None;
        self.new_folder.location = None;
        self.submission = Submission::Idle;
    }

    pub(crate) fn select_tab(&mut self, tab: Tab) {
        if !self.submitting() && tab != self.tab {
            self.tab = tab;
            self.submission = Submission::Idle;
        }
    }

    /// Call after the query of the current tab was edited.
    pub(crate) fn query_changed(&mut self) {
        match self.tab {
            Tab::Existing => self.existing.selected_id = None,
            Tab::Clone => self.clone.selected_id = None,
            Tab::NewFolder => return,
        }
        self.submission = Submission::Idle;
    }

    /// Call after the name of the new folder was edited.
    pub(crate) fn name_changed(&mut self) {
        self.submission = Submission::Idle;
    }

    /// Sets the parent folder of the current tab.
    pub(crate) fn set_location(&mut self, location: String) {
        match self.tab {
            Tab::Existing => return,
            Tab::Clone => self.clone.location = Some(location),
            Tab::NewFolder => self.new_folder.location = Some(location),
        }
        self.submission = Submission::Idle;
    }

    pub(crate) fn select_row(&mut self, id: &str) {
        if self.submitting() {
            return;
        }
        match self.tab {
            Tab::Existing => self.existing.selected_id = Some(id.to_owned()),
            Tab::Clone => self.clone.selected_id = Some(id.to_owned()),
            Tab::NewFolder => return,
        }
        self.submission = Submission::Idle;
    }

    /// False when a submission already runs.
    pub(crate) fn start_submission(&mut self) -> bool {
        if self.submitting() {
            return false;
        }
        self.submission = Submission::Submitting(self.tab);
        true
    }

    pub(crate) fn fail_submission(&mut self, message: String) {
        if let Submission::Submitting(tab) = self.submission {
            self.submission = Submission::Failed(tab, message);
        }
    }
}

/// The next row for Up or Down, going around at both ends.
pub(crate) fn move_active(active: Option<usize>, count: usize, forward: bool) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match active {
        Some(index) if forward && index < last => index + 1,
        Some(index) if !forward && index > 0 => index - 1,
        _ if forward => 0,
        _ => last,
    })
}

struct Answer<T> {
    host_id: String,
    query: String,
    result: Result<Vec<T>, String>,
}

/// What a search shows for the current text.
#[derive(Debug, PartialEq)]
pub(crate) struct Found<'a, T> {
    pub items: &'a [T],
    /// The answer for the current text has not arrived yet.
    pub pending: bool,
    pub error: Option<&'a str>,
}

/// A search on the chosen host that follows what the user types.
pub(crate) struct Search<T> {
    /// The text once the user stopped typing.
    settled: String,
    /// Newer text, and when it settles.
    typed: Option<(String, Instant)>,
    /// The host and text of the last request.
    requested: Option<(String, String)>,
    answer: Option<Answer<T>>,
}

impl<T> Default for Search<T> {
    fn default() -> Self {
        Self {
            settled: String::new(),
            typed: None,
            requested: None,
            answer: None,
        }
    }
}

impl<T> Search<T> {
    /// The text to search for on `host_id` now, if a request is due. Its answer goes to
    /// [`Self::finish`], and replaces that of any earlier request. No host means the search is
    /// off.
    pub(crate) fn poll(
        &mut self,
        host_id: Option<&str>,
        query: &str,
        now: Instant,
    ) -> Option<String> {
        if query == self.settled {
            self.typed = None;
        } else if self.typed.as_ref().is_none_or(|(text, _)| text != query) {
            self.typed = Some((query.to_owned(), now + SEARCH_DEBOUNCE));
        }
        if let Some((text, _)) = self.typed.take_if(|(_, due)| *due <= now) {
            self.settled = text;
        }
        let Some(host_id) = host_id else {
            // Ask again once the search is back on, unless the answer is already here.
            let answered = |(host, query): &mut (String, String)| {
                self.answer.as_ref().is_some_and(|answer| {
                    answer.result.is_ok() && answer.host_id == *host && answer.query == *query
                })
            };
            self.requested.take_if(|requested| !answered(requested));
            return None;
        };
        if self
            .requested
            .as_ref()
            .is_some_and(|(host, query)| host == host_id && *query == self.settled)
        {
            return None;
        }
        self.requested = Some((host_id.to_owned(), self.settled.clone()));
        Some(self.settled.clone())
    }

    /// How long until typed text settles and [`Self::poll`] has to run again.
    pub(crate) fn wake_after(&self, now: Instant) -> Option<Duration> {
        self.typed
            .as_ref()
            .map(|(_, due)| due.saturating_duration_since(now))
    }

    /// Takes an answer; one that is not for the last request is dropped.
    pub(crate) fn finish(&mut self, host_id: &str, query: &str, result: Result<Vec<T>, String>) {
        if self
            .requested
            .as_ref()
            .is_some_and(|(host, text)| host == host_id && text == query)
        {
            self.answer = Some(Answer {
                host_id: host_id.to_owned(),
                query: query.to_owned(),
                result,
            });
        }
    }

    /// What to show for `query` on `host_id`; no host means the search is off. The last items stay
    /// while a new answer is pending, but an old error does not, and an answer from another host
    /// never shows.
    pub(crate) fn found(&self, host_id: Option<&str>, query: &str) -> Found<'_, T> {
        let mut found = Found {
            items: &[],
            pending: host_id.is_some(),
            error: None,
        };
        let Some(answer) = self
            .answer
            .as_ref()
            .filter(|answer| host_id == Some(answer.host_id.as_str()))
        else {
            return found;
        };
        found.pending = answer.query != query;
        match &answer.result {
            Ok(items) => found.items = items,
            Err(error) if !found.pending => found.error = Some(error),
            Err(_) => {}
        }
        found
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowItem {
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    /// Made from what the user typed, not from an answer.
    pub typed: bool,
}

/// The row that Enter acts on. Without a pick it is the first one, except that rows of an older
/// search are not picked by themselves. A pick that is no longer listed is not replaced.
pub(crate) fn active_row<'a>(
    rows: impl IntoIterator<Item = &'a RowItem>,
    selected_id: Option<&str>,
    pending: bool,
) -> Option<usize> {
    let mut rows = rows.into_iter();
    match selected_id {
        Some(id) => rows.position(|row| row.id == id),
        None => rows.next().filter(|row| row.typed || !pending).map(|_| 0),
    }
}

fn unique_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    paths
        .into_iter()
        .map(str::trim)
        .filter(|path| !path.is_empty() && seen.insert(*path))
        .map(str::to_owned)
        .collect()
}

fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Whether the text is a path for any kind of host, whatever this computer runs.
fn is_path(text: &str) -> bool {
    text.starts_with(['/', '~'])
        || text.starts_with(r"\\")
        || has_drive(text) && text[2..].starts_with(is_separator)
}

/// Upstream `scorePathMatch` on normalized paths, as far as whether it matches.
fn path_matches(path: &str, query: &str) -> bool {
    let normalize = |text: &str| text.trim().replace('\\', "/").to_lowercase();
    let (path, query) = (normalize(path), normalize(query));
    if matches!(query.as_str(), "~" | "~/") || crate::autocomplete::score(&query, &path).is_some() {
        return true;
    }
    let compact = |text: &str| {
        text.chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
    };
    let (path, query) = (compact(&path), compact(&query));
    !query.is_empty() && crate::autocomplete::score(&query, &path).is_some()
}

/// The typed path if it is one and not listed below, then the paths: recommended ones that match,
/// then what the host found, in the order it ranked them.
fn path_options(
    recommended: &[String],
    found: &[String],
    query: &str,
) -> (Option<String>, Vec<String>) {
    let query = query.trim();
    let recommended = recommended.iter().map(String::as_str);
    if query.is_empty() {
        return (None, unique_paths(recommended));
    }
    let paths = unique_paths(
        recommended
            .filter(|path| path_matches(path, query))
            .chain(found.iter().map(String::as_str)),
    );
    let typed = is_path(query) && !paths.iter().any(|path| path == query);
    (typed.then(|| query.to_owned()), paths)
}

/// The folders of the Existing tab. The id of a row is its path.
pub(crate) fn existing_rows(
    recommended: &[String],
    found: &[String],
    query: &str,
    lang: Lang,
) -> Vec<RowItem> {
    let (typed, paths) = path_options(recommended, found, query);
    let typed = typed.map(|path| RowItem {
        title: shorten_path(&path),
        subtitle: Some(tr(lang, "このパスを開く").to_owned()),
        typed: true,
        id: path,
    });
    typed
        .into_iter()
        .chain(paths.into_iter().map(|path| RowItem {
            title: base_name(&path).to_owned(),
            subtitle: Some(shorten_path(&path)),
            typed: false,
            id: path,
        }))
        .collect()
}

/// The parent folders the Location field offers, the current one first. The id of a row is its
/// path.
pub(crate) fn location_rows(
    location: &str,
    project_paths: &[String],
    found: &[String],
    query: &str,
    lang: Lang,
) -> Vec<RowItem> {
    let mut recommended = vec![location.to_owned()];
    recommended.extend(suggested_parents(project_paths));
    let (typed, paths) = path_options(&recommended, found, query);
    let row = |path: String, typed: bool| RowItem {
        title: shorten_path(&path),
        subtitle: typed.then(|| tr(lang, "このフォルダを使う").to_owned()),
        typed,
        id: path,
    };
    typed
        .map(|path| row(path, true))
        .into_iter()
        .chain(paths.into_iter().map(|path| row(path, false)))
        .collect()
}

/// A repository of the Clone tab.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CloneRow {
    pub row: RowItem,
    pub name_with_owner: String,
    /// What the host clones: a URL, or `owner/repo` along with `protocol`.
    pub clone_url: String,
    pub protocol: Option<ProjectGithubCloneProtocol>,
}

/// The rows made from a complete git remote or `owner/repo`.
fn typed_clone_rows(query: &str, lang: Lang) -> Vec<CloneRow> {
    let repo = query.trim();
    if let Some(remote) = parse_git_remote_location(repo) {
        let github = matches!(remote.host.as_str(), "github.com" | "ssh.github.com");
        let segments: Vec<_> = remote.path.split('/').filter(|s| !s.is_empty()).collect();
        let name = match segments[..] {
            [owner, name] if github => format!("{owner}/{name}"),
            _ => checkout_name(&remote.path).to_owned(),
        };
        return vec![CloneRow {
            row: RowItem {
                id: format!("manual:{repo}"),
                title: name.clone(),
                subtitle: Some(tr(lang, "このリポジトリ URL をクローン").to_owned()),
                typed: true,
            },
            name_with_owner: name,
            clone_url: repo.to_owned(),
            protocol: None,
        }];
    }
    let shorthand = repo
        .split_once('/')
        .is_some_and(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        && !repo.contains(char::is_whitespace);
    if !shorthand {
        return Vec::new();
    }
    [
        (
            ProjectGithubCloneProtocol::Https,
            "https",
            "{0}（HTTPS）",
            "HTTPS で owner/repo をクローン",
        ),
        (
            ProjectGithubCloneProtocol::Ssh,
            "ssh",
            "{0}（SSH）",
            "SSH で owner/repo をクローン",
        ),
    ]
    .into_iter()
    .map(|(protocol, id, title, subtitle)| CloneRow {
        row: RowItem {
            id: format!("manual:{id}:{repo}"),
            title: trf(lang, title, &[repo]),
            subtitle: Some(tr(lang, subtitle).to_owned()),
            typed: true,
        },
        name_with_owner: repo.to_owned(),
        clone_url: repo.to_owned(),
        protocol: Some(protocol),
    })
    .collect()
}

/// The repositories of the Clone tab. What the query names comes first: the found repository that
/// matches it exactly, or else the URL or `owner/repo` as typed.
pub(crate) fn clone_rows(query: &str, found: &[RepositoryMatch], lang: Lang) -> Vec<CloneRow> {
    let wanted = query.trim().to_lowercase();
    let (mut rows, rest): (Vec<_>, Vec<_>) = found
        .iter()
        .map(|repository| CloneRow {
            row: RowItem {
                id: repository.name_with_owner.clone(),
                title: repository.name_with_owner.clone(),
                subtitle: repository.description.clone(),
                typed: false,
            },
            name_with_owner: repository.name_with_owner.clone(),
            clone_url: repository.clone_url.clone(),
            protocol: None,
        })
        .partition(|row| {
            row.name_with_owner.to_lowercase() == wanted || row.clone_url.to_lowercase() == wanted
        });
    if rows.is_empty() {
        rows = typed_clone_rows(query, lang);
    }
    rows.extend(rest);
    rows
}

/// Why the name cannot be that of a new folder. The dialog says nothing while the name is blank.
pub(crate) fn validate_folder_name(name: &str, lang: Lang) -> Option<&'static str> {
    let name = name.trim();
    let error = if matches!(name, "" | "." | "..") {
        "フォルダ名を入力してください"
    } else if name.contains(is_separator) {
        "スラッシュを含まない名前にしてください"
    } else if has_drive(name) {
        // Hosts reject a drive prefix on every platform.
        "ドライブ文字を含まない名前にしてください"
    } else {
        return None;
    };
    Some(tr(lang, error))
}

fn is_separator(ch: char) -> bool {
    matches!(ch, '/' | '\\')
}

fn base_name(path: &str) -> &str {
    let path = path.trim_end_matches(is_separator);
    path.rsplit(is_separator).next().unwrap_or(path)
}

/// The folder a clone goes to; the host drops a trailing `.git`.
fn checkout_name(name_with_owner: &str) -> &str {
    let name = base_name(name_with_owner);
    name.strip_suffix(".git").unwrap_or(name)
}

/// The folder that holds `path`. A root keeps its separator: `C:\repo` gives `C:\`.
fn parent_directory(path: &str) -> Option<&str> {
    let path = path.trim_end_matches(is_separator);
    // The root of a share (`\\server\share`) has no parent folder.
    if path.starts_with(['/', '\\'])
        && let Some(share) = path[1..].strip_prefix(is_separator)
        && let Some((server, name)) = share.split_once(is_separator)
        && !server.is_empty()
        && !name.is_empty()
        && !name.contains(is_separator)
    {
        return None;
    }
    let index = path.rfind(is_separator)?;
    let parent = &path[..index];
    let root = parent.is_empty() || parent.len() == 2 && has_drive(parent);
    Some(if root { &path[..=index] } else { parent })
}

fn join_path(parent: &str, name: &str) -> String {
    let separator = if parent.contains('\\') && !parent.contains('/') {
        '\\'
    } else {
        '/'
    };
    format!("{}{separator}{name}", parent.trim_end_matches(is_separator))
}

fn suggested_parents(project_paths: &[String]) -> Vec<String> {
    let parents = project_paths.iter().filter_map(|p| parent_directory(p));
    unique_paths(parents.chain([
        "~/dev",
        "~/Developer",
        "~/src",
        "~/projects",
        "~/workspace",
        "~",
    ]))
}

/// Where a clone or new folder goes until the user picks a location: the last one used on the
/// host, else the parent of a project there, else home. Guesses like `~/dev` are only offered.
pub(crate) fn default_location(remembered: Option<&str>, project_paths: &[String]) -> String {
    remembered
        .or_else(|| project_paths.iter().find_map(|p| parent_directory(p)))
        .unwrap_or("~")
        .to_owned()
}

/// Where the clone ends up, or the location while no repository is active.
pub(crate) fn clone_destination(location: &str, repository: Option<&CloneRow>) -> String {
    repository.map_or_else(
        || location.to_owned(),
        |repository| join_path(location, checkout_name(&repository.name_with_owner)),
    )
}

/// Where the new folder ends up, or the location while the name cannot be used.
pub(crate) fn new_folder_destination(location: &str, name: &str) -> String {
    if validate_folder_name(name, Lang::En).is_some() {
        location.to_owned()
    } else {
        join_path(location, name.trim())
    }
}

#[cfg(test)]
#[path = "add_project_tests.rs"]
mod tests;
