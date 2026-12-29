//! The commits of a workspace and the diffs of single ones (upstream `git/use-commits-query` and
//! `git/use-diff-files`).
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use paseo_protocol::checkout::{
    CheckoutCommit, CheckoutCommitFile, CheckoutCommitFileStatus, DiffFileStatus, ParsedDiffFile,
};

use crate::State;
use crate::bridge::{BridgeCommand, CommitRead, ExplorerReply};
use crate::explorer::{DiffView, ExplorerTab};
use crate::state::{Page, WorkspaceTab, WorkspaceTabSlot};

/// How long the list is good for whatever shows it next.
const FRESH: Duration = Duration::from_secs(30);
/// How many files of a commit are asked for at a time. The bridge has a short queue.
const AT_ONCE: usize = 4;

/// The commits of a checkout, the last one first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommitList {
    /// The branch the workspace's own commits are ahead of.
    pub base: Option<String>,
    pub commits: Vec<CheckoutCommit>,
}

impl CommitList {
    /// Those the base branch does not have.
    pub(crate) fn of_workspace(&self) -> impl Iterator<Item = &CheckoutCommit> {
        let commits = self.commits.iter();
        commits.filter(|commit| commit.is_on_base != Some(true))
    }
}

#[derive(Debug, Default)]
pub(crate) struct Commits {
    pub(crate) listed: Option<Result<CommitList, String>>,
    request: Option<u64>,
    read_at: Option<Instant>,
    /// The checkout has changed since they were asked for.
    stale: bool,
    /// What shows them: the list itself, and the diffs of commits.
    shown_by: Vec<Option<String>>,
    /// The commits that are open in a tab.
    diffs: BTreeMap<String, CommitDiff>,
}

/// The diff of one commit, whose files come one by one.
#[derive(Debug, Default)]
pub(crate) struct CommitDiff {
    /// How each of its tabs shows it.
    views: BTreeMap<u32, DiffView>,
    /// The answers by path. `None` for a file without text to compare.
    answers: BTreeMap<String, Result<Option<ParsedDiffFile>, String>>,
    requests: BTreeMap<u64, String>,
    /// The paths to ask for again, whatever their last answer was.
    again: BTreeSet<String>,
    /// The files that are here, in the order of the commit.
    files: Arc<Vec<ParsedDiffFile>>,
}

/// What the tab of a commit shows.
pub(crate) enum CommitContent<'a> {
    Loading,
    /// The host does not know commits.
    Unsupported,
    Failed,
    Files(&'a Arc<Vec<ParsedDiffFile>>),
}

impl CommitDiff {
    /// Upstream `resolveCommitDiffFiles`.
    fn collect(&mut self, files: &[CheckoutCommitFile]) {
        let files = files.iter().filter_map(|file| {
            Some(match self.answers.get(&file.path)? {
                Ok(Some(parsed)) => parsed.clone(),
                Ok(None) => ParsedDiffFile {
                    path: file.path.clone(),
                    old_path: None,
                    is_new: file.status == Some(CheckoutCommitFileStatus::Added),
                    is_deleted: file.status == Some(CheckoutCommitFileStatus::Deleted),
                    additions: file.additions,
                    deletions: file.deletions,
                    hunks: Vec::new(),
                    status: Some(DiffFileStatus::Binary),
                },
                Err(_) => return None,
            })
        });
        let files: Vec<_> = files.collect();
        // The rows are made anew for another list.
        if *self.files != files {
            self.files = files.into();
        }
    }
}

impl Commits {
    fn files(&self, sha: &str) -> &[CheckoutCommitFile] {
        let listed = self.listed.as_ref().and_then(|listed| listed.as_ref().ok());
        let mut commits = listed.into_iter().flat_map(|listed| &listed.commits);
        let commit = commits.find(|commit| commit.sha == sha);
        commit.map_or(&[], |commit| &commit.files)
    }

    pub(crate) fn view(&self, sha: &str, copy: u32) -> Option<&DiffView> {
        self.diffs.get(sha)?.views.get(&copy)
    }

    pub(crate) fn view_mut(&mut self, sha: &str, copy: u32) -> &mut DiffView {
        let diff = self.diffs.entry(sha.to_owned()).or_default();
        diff.views.entry(copy).or_default()
    }

    /// Fails what is under way when the connection is lost, to be read again after that.
    pub(crate) fn fail(&mut self, message: &str) {
        self.stale = true;
        if self.request.take().is_some() && !matches!(self.listed, Some(Ok(_))) {
            self.listed = Some(Err(message.to_owned()));
        }
        for diff in self.diffs.values_mut() {
            diff.requests.clear();
        }
    }

    pub(crate) fn expire(&mut self) {
        self.stale = true;
    }

    /// Puts what a commit changed in place, as if the host had answered.
    pub(crate) fn preset(&mut self, sha: &str, files: Vec<ParsedDiffFile>) {
        let diff = self.diffs.entry(sha.to_owned()).or_default();
        diff.files = files.into();
    }
}

impl State {
    /// Whether the host lists commits, and tells those of the base from the others.
    pub(crate) fn host_lists_commits(&self) -> bool {
        self.host_supports("commitsList") && self.host_supports("commitBaseClassification")
    }

    pub(crate) fn commits(&self) -> Option<&Commits> {
        Some(&self.explorer_model()?.commits)
    }

    pub(crate) fn commits_open(&self) -> bool {
        self.commits_shown.contains(&self.selected_workspace)
    }

    pub(crate) fn toggle_commits(&mut self) {
        let workspace = self.selected_workspace.clone();
        if !self.commits_shown.remove(&workspace) {
            self.commits_shown.insert(workspace);
        }
        self.mark_layout_dirty();
        self.sync_commits();
    }

    /// Shows the diff of a commit in the workspace, also where the Explorer covers that.
    pub(crate) fn open_commit(&mut self, sha: &str) {
        self.uncover_workspace();
        crate::state::open_workspace_tab(self, WorkspaceTab::CommitDiff { sha: sha.into() });
        self.sync_commits();
    }

    pub(crate) fn commit_content(&self, sha: &str) -> CommitContent<'_> {
        if !self.host_lists_commits() {
            return CommitContent::Unsupported;
        }
        let Some(commits) = self.commits() else {
            return CommitContent::Loading;
        };
        let expected = match &commits.listed {
            None => return CommitContent::Loading,
            Some(Err(_)) => return CommitContent::Failed,
            Some(Ok(_)) => commits.files(sha),
        };
        match commits.diffs.get(sha) {
            Some(diff) if diff.answers.values().any(Result::is_err) => CommitContent::Failed,
            Some(diff) if !diff.files.is_empty() || expected.is_empty() => {
                CommitContent::Files(&diff.files)
            }
            _ => CommitContent::Loading,
        }
    }

    /// Reads what the visible list and diffs of commits still need.
    pub(crate) fn sync_commits(&mut self) {
        let selected = self.selected_workspace.clone();
        let open: BTreeSet<String> = self
            .selected_workspace_layout()
            .into_iter()
            .flat_map(|layout| layout.panes())
            .flat_map(|(pane, _)| &pane.slots)
            .filter_map(commit_of)
            .collect();
        let active = self.live_mode
            && self.page == Page::Workspace
            && self.is_connected()
            && self.host_lists_commits();
        let mut shown_by = Vec::new();
        if active {
            if self.commits_open()
                && self.explorer_visible()
                && self.explorer_tab() == ExplorerTab::Changes
            {
                shown_by.push(None);
            }
            let panes = self.viewed_panes();
            shown_by
                .extend(panes.filter_map(|(pane, _)| commit_of(pane.selected.as_ref()?).map(Some)));
        }
        for (id, model) in &mut self.explorers {
            if *id != selected {
                model.commits.shown_by.clear();
            }
        }
        if let Some(model) = self.explorers.get_mut(&selected)
            && self.live_mode
        {
            model.commits.diffs.retain(|sha, _| open.contains(sha));
        }
        if shown_by.is_empty() {
            if let Some(model) = self.explorers.get_mut(&selected) {
                model.commits.shown_by.clear();
            }
            return;
        }
        let commits = &mut self.explorer_model_mut().commits;
        let before = std::mem::replace(&mut commits.shown_by, shown_by.clone());
        let new = |by: &Option<String>| !before.contains(by);
        let fresh = commits.read_at.is_some_and(|at| at.elapsed() < FRESH);
        if commits.request.is_none() && (commits.stale || !fresh && shown_by.iter().any(new)) {
            let request = self.read_commits(CommitRead::List);
            let commits = &mut self.explorer_model_mut().commits;
            commits.stale = false;
            commits.request = request;
        }
        for by in &shown_by {
            if let Some(sha) = by {
                self.sync_commit_files(sha, new(by));
            }
        }
    }

    /// Asks for the files of a commit that are not here. One that `opens` has another try at those
    /// without a text, which can be wrong.
    fn sync_commit_files(&mut self, sha: &str, opens: bool) {
        let commits = &mut self.explorer_model_mut().commits;
        let files = commits.files(sha).to_vec();
        let diff = commits.diffs.entry(sha.to_owned()).or_default();
        if opens {
            let unsure = diff.answers.iter();
            let unsure = unsure.filter(|(_, answer)| !matches!(answer, Ok(Some(_))));
            diff.again = unsure.map(|(path, _)| path.clone()).collect();
        }
        let room = AT_ONCE.saturating_sub(diff.requests.len());
        let missing = files.iter().map(|file| &file.path).filter(|path| {
            (!diff.answers.contains_key(*path) || diff.again.contains(*path))
                && !diff.requests.values().any(|asked| asked == *path)
        });
        let missing: Vec<_> = missing.take(room).cloned().collect();
        diff.collect(&files);
        for path in missing {
            let read = CommitRead::File {
                sha: sha.to_owned(),
                path: path.clone(),
            };
            let Some(request) = self.read_commits(read) else {
                return;
            };
            let commits = &mut self.explorer_model_mut().commits;
            if let Some(diff) = commits.diffs.get_mut(sha) {
                diff.again.remove(&path);
                diff.requests.insert(request, path);
            }
        }
    }

    fn read_commits(&mut self, read: CommitRead) -> Option<u64> {
        let workspace = self.selected_workspace()?;
        let (workspace, cwd) = (workspace.id.clone(), workspace.path.clone());
        let generation = self.next_explorer_generation();
        let command = BridgeCommand::ExplorerCommits {
            workspace,
            cwd,
            read,
            generation,
        };
        let sent = self.bridge_commands.as_ref()?.send(command);
        sent.ok().map(|()| generation)
    }

    /// Takes an answer about commits. Gives back one that is not.
    pub(crate) fn apply_commits(
        &mut self,
        id: &str,
        generation: u64,
        result: Result<ExplorerReply, String>,
    ) -> Option<Result<ExplorerReply, String>> {
        let Some(model) = self.explorers.get_mut(id) else {
            return Some(result);
        };
        let commits = &mut model.commits;
        if commits.request == Some(generation) {
            commits.request = None;
            match result {
                Ok(ExplorerReply::Commits(listed)) => {
                    commits.read_at = Some(Instant::now());
                    commits.listed = Some(Ok(listed));
                }
                // The last list stays.
                Err(_) if matches!(commits.listed, Some(Ok(_))) => commits.read_at = None,
                Err(message) => commits.listed = Some(Err(message)),
                Ok(_) => {}
            }
        } else {
            let mut diffs = commits.diffs.iter_mut();
            let asked = diffs.find_map(|(sha, diff)| {
                let path = diff.requests.remove(&generation)?;
                Some((sha.clone(), path))
            });
            let Some((sha, path)) = asked else {
                return Some(result);
            };
            let answer = match result {
                Ok(ExplorerReply::CommitFile(file)) => Ok(file.map(|mut file| {
                    crate::diff_highlight::enrich(&mut file);
                    *file
                })),
                Ok(_) => Ok(None),
                Err(message) => Err(message),
            };
            let files = commits.files(&sha).to_vec();
            if let Some(diff) = commits.diffs.get_mut(&sha) {
                diff.answers.insert(path, answer);
                diff.collect(&files);
            }
        }
        if id == self.selected_workspace {
            self.sync_commits();
        }
        None
    }
}

fn commit_of(slot: &WorkspaceTabSlot) -> Option<String> {
    match slot.content()? {
        WorkspaceTab::CommitDiff { sha } => Some(sha.clone()),
        _ => None,
    }
}

#[cfg(test)]
#[path = "commits_tests.rs"]
mod tests;
