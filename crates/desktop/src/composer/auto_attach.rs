//! The issues and change requests whose address a prompt names become its attachments (upstream
//! `composer/forge-auto-attach.ts`).
use super::search::{Items, Search};
use super::*;
use crate::forge_url::{ForgeRef, linked, may_link};
use paseo_protocol::{ForgeSearchItem, ForgeSearchRequest};

const DEBOUNCE: Duration = Duration::from_millis(300);
/// How long a host that could not tell a remote is left alone.
const RETRY: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct Store {
    owners: BTreeMap<ComposerDraftKey, Owner>,
    active: Option<Active>,
    /// The remotes of checkouts that no workspace tells, by their host and directory.
    remotes: BTreeMap<(Option<String>, String), Remote>,
    /// The selected composer waited for one of them at the last look.
    waiting: bool,
}

struct Remote {
    reply: BranchReply<Option<String>>,
    asked: Instant,
    /// An earlier request failed: nothing waits for this one.
    again: bool,
}

/// What one composer remembers after its text changed.
#[derive(Default)]
struct Owner {
    cwd: String,
    /// Those the user detached: their address does not attach them again.
    removed: BTreeSet<ForgeRef>,
    /// The change requests that the text named when last looked at.
    change_requests: BTreeSet<ForgeRef>,
}

/// The lookups for the selected composer, in the order of its text.
struct Active {
    owner: ComposerDraftKey,
    cwd: String,
    remote: String,
    entries: Vec<(ForgeRef, Lookup)>,
    /// When those that wait are asked for.
    deadline: Option<Instant>,
}

#[derive(Clone)]
enum Lookup {
    Waiting,
    Pending(String),
    Found(Box<ForgeSearchItem>),
    Attached,
    /// Not found, until the text names something else.
    Missing,
}

impl Lookup {
    fn is_settled(&self) -> bool {
        matches!(self, Self::Attached | Self::Missing)
    }
}

impl Store {
    pub(super) fn forget(&mut self, owner: &ComposerDraftKey) {
        self.owners.remove(owner);
        self.active.take_if(|active| active.owner == *owner);
    }

    pub(super) fn disconnected(&mut self) {
        self.active = None;
        self.remotes.clear();
    }

    pub(super) fn removed(&mut self, owner: ComposerDraftKey, attachment: &ComposerAttachment) {
        if let Some(reference) = reference(attachment) {
            let own = self.owners.entry(owner).or_default();
            own.removed.insert(reference);
        }
    }
}

/// What an attachment points at on the forge.
pub(super) fn reference(attachment: &ComposerAttachment) -> Option<ForgeRef> {
    let AttachmentKind::Restored { value, .. } = &attachment.kind else {
        return None;
    };
    let (change_request, number) = match value.as_ref() {
        AgentAttachment::ForgeIssue { number, .. }
        | AgentAttachment::GitHubIssue { number, .. } => (false, *number),
        AgentAttachment::ForgeChangeRequest { number, .. }
        | AgentAttachment::GitHubPr { number, .. } => (true, *number),
        _ => return None,
    };
    Some(ForgeRef {
        change_request,
        number,
    })
}

fn references(state: &State, owner: &ComposerDraftKey) -> BTreeSet<ForgeRef> {
    let attachments = state.compose.attachments.get(owner);
    let attachments = attachments.into_iter().flatten();
    attachments.filter_map(reference).collect()
}

pub(super) fn attached(state: &State, owner: &ComposerDraftKey, item: &ForgeSearchItem) -> bool {
    references(state, owner).contains(&ForgeRef::new(item.kind, item.number))
}

/// Whether a new workspace waits for what its prompt names: a change request there is also where
/// the workspace starts.
pub(super) fn is_resolving(state: &State, owner: &ComposerDraftKey) -> bool {
    let draft = state.compose.drafts.get(owner);
    let form = draft.and_then(|draft| draft.fork.as_ref()?.new_workspace.as_ref());
    let Store {
        active, remotes, ..
    } = &state.compose.auto_attach;
    let waits = |remote: &Remote| !remote.again && remote.reply.get().is_none();
    let asked = |cwd: &str| {
        let remote = remotes.get(&(owner.server_id.clone(), cwd.to_owned()));
        remote.is_some_and(waits)
    };
    form.is_some()
        && (forge_cwd(state).is_some_and(asked) && may_link(&state.composer.text)
            || active.as_ref().is_some_and(|active| {
                let mut entries = active.entries.iter();
                active.owner == *owner && entries.any(|(_, look)| !look.is_settled())
            }))
}

/// The address of the remote of `cwd`, empty without one; `None` until its host tells.
fn remote(state: &mut State, owner: &ComposerDraftKey, cwd: &str) -> Option<String> {
    let url = |workspace: &crate::state::Workspace| workspace.git.as_ref()?.remote_url.clone();
    // A directory inside a workspace may be a repository of its own.
    let workspaces = match &owner.server_id {
        Some(id) => state.host_directories.get(id).map(|host| &host.workspaces),
        None => Some(&state.workspaces),
    };
    let mut workspaces = workspaces.into_iter().flatten();
    if let Some(url) = workspaces.find(|w| w.path == cwd).and_then(url) {
        return Some(url);
    }
    let draft = state.compose.drafts.get(owner);
    let form = draft.and_then(|draft| draft.fork.as_ref()?.new_workspace.as_ref());
    if let Some(form) = form.filter(|form| !form.project.id.is_empty()) {
        let mut workspaces = state.workspaces.iter();
        let same = |w: &&crate::state::Workspace| {
            crate::sidebar_model::project_key(w) == form.project.id && url(w).is_some()
        };
        if let Some(workspace) = workspaces.find(same) {
            return url(workspace);
        }
    }
    let mut again = false;
    let key = (owner.server_id.clone(), cwd.to_owned());
    if let Some(remote) = state.compose.auto_attach.remotes.get(&key) {
        match remote.reply.get()? {
            Ok(url) => return Some(url.clone().unwrap_or_default()),
            Err(_) if remote.asked.elapsed() < RETRY => return Some(String::new()),
            Err(_) => again = true,
        }
    }
    let reply = BranchReply::default();
    let remote = Remote {
        reply: reply.clone(),
        asked: Instant::now(),
        again,
    };
    let (server_id, cwd) = key.clone();
    state.compose.auto_attach.remotes.insert(key, remote);
    let query = BranchQuery::RemoteUrl {
        server_id,
        cwd,
        reply,
    };
    send_branch_query(state, query);
    None
}

/// Live poll hook: looks for what the text of the selected composer names, and attaches what was
/// found. Reports whether something to show changed.
pub(crate) fn poll(state: &mut State, tx: &mut Tx) -> bool {
    let owner = state.selected_composer_key().filter(|owner| {
        state.live_mode
            && state.is_connected()
            && !state.plain_composer(owner)
            && !state.compose.creating.contains_key(owner)
    });
    let cwd = forge_cwd(state).map(str::to_owned);
    if let Some(owner) = owner.as_ref().filter(|_| cwd.is_none())
        && let Some(own) = state.compose.auto_attach.owners.get_mut(owner)
    {
        own.cwd.clear();
    }
    let target = owner.zip(cwd);
    let waited = std::mem::take(&mut state.compose.auto_attach.waiting);
    let Some((owner, cwd)) = target else {
        return state.compose.auto_attach.active.take().is_some() | waited;
    };
    let mut refs = Vec::new();
    let mut url = String::new();
    if state.composer.text.contains("://") {
        let Some(remote) = remote(state, &owner, &cwd) else {
            state.compose.auto_attach.waiting = true;
            return state.compose.auto_attach.active.take().is_some() | !waited;
        };
        refs = linked(&state.composer.text, &remote);
        url = remote;
    }
    let own = state.compose.auto_attach.owners.entry(owner.clone());
    let own = own.or_default();
    if own.cwd != cwd {
        // What the text named in the other repository is not meant for this one.
        if !own.cwd.is_empty() {
            own.removed.extend(refs.iter().copied());
        }
        own.cwd.clone_from(&cwd);
    }
    let change_requests = refs.iter().copied().filter(|own| own.change_request);
    let before = std::mem::replace(&mut own.change_requests, change_requests.collect());
    let detected = !own.change_requests.is_subset(&before);
    refs.retain(|reference| !own.removed.contains(reference));
    if detected && workspace_form_mut(state, &owner).is_some() {
        let inputs = state.compose.branches.entry(owner.clone()).or_default();
        inputs.auto_pr = true;
    }

    let attached = references(state, &owner);
    let active = &mut state.compose.auto_attach.active;
    let mut changed = waited;
    let same = |own: &mut Active| own.owner != owner || own.cwd != cwd || own.remote != url;
    changed |= active.take_if(same).is_some();
    if refs.is_empty() {
        return changed | active.take().is_some();
    }
    let earlier = active.as_ref().map_or(&[][..], |active| &active.entries);
    // The picker takes the one it attached away with its choice.
    let taken = |(own, look): &(ForgeRef, Lookup)| {
        matches!(look, Lookup::Attached) && !attached.contains(own)
    };
    if !earlier.iter().map(|(own, _)| own).eq(&refs) || earlier.iter().any(taken) {
        let entries = refs.into_iter().map(|reference| {
            let same = earlier.iter().find(|(own, _)| *own == reference);
            let lookup = match same {
                // What was not found is looked for again.
                None => Lookup::Waiting,
                Some((_, lookup)) if lookup.is_settled() => Lookup::Waiting,
                Some((_, lookup)) => lookup.clone(),
            };
            (reference, lookup)
        });
        *active = Some(Active {
            entries: entries.collect(),
            owner: owner.clone(),
            cwd,
            remote: url,
            deadline: Some(Instant::now() + DEBOUNCE),
        });
        changed = true;
    }
    changed | advance(state, &attached, tx)
}

/// Asks for what waited long enough, and attaches what was found in the order of the text.
fn advance(state: &mut State, attached: &BTreeSet<ForgeRef>, tx: &mut Tx) -> bool {
    let Some(active) = &mut state.compose.auto_attach.active else {
        return false;
    };
    let mut changed = false;
    for (reference, lookup) in &mut active.entries {
        if attached.contains(reference) {
            changed |= !lookup.is_settled();
            *lookup = Lookup::Attached;
        }
    }
    if let Some(deadline) = active.deadline {
        if let Some(delay) = deadline.checked_duration_since(Instant::now()) {
            tx.wake_after(delay);
        } else {
            active.deadline = None;
            for (reference, lookup) in &mut active.entries {
                if !matches!(lookup, Lookup::Waiting) {
                    continue;
                }
                let id = paseo_client::new_request_id();
                let search = Search::Linked(ForgeSearchRequest {
                    cwd: active.cwd.clone(),
                    query: reference.number.to_string(),
                    limit: Some(20),
                    kinds: None,
                    request_id: id.clone(),
                })
                .for_owner(&active.owner);
                let sent = state.bridge_commands.as_ref().is_some_and(|commands| {
                    let command = BridgeCommand::SearchAttachments(search);
                    commands.send(command).is_ok()
                });
                *lookup = if sent {
                    Lookup::Pending(id)
                } else {
                    Lookup::Missing
                };
            }
            changed = true;
        }
    }
    let owner = active.owner.clone();
    let mut found = Vec::new();
    for (_, lookup) in &mut active.entries {
        match lookup {
            Lookup::Waiting | Lookup::Pending(_) => break,
            Lookup::Attached | Lookup::Missing => {}
            Lookup::Found(_) => {
                if let Lookup::Found(item) = std::mem::replace(lookup, Lookup::Attached) {
                    found.push(*item);
                }
            }
        }
    }
    changed |= !found.is_empty();
    for item in found {
        attach_forge(state, &owner, item.clone());
        if item.kind != paseo_protocol::ForgeSearchItemKind::ChangeRequest {
            continue;
        }
        if let Some(inputs) = state.compose.branches.get_mut(&owner)
            && std::mem::take(&mut inputs.auto_pr)
        {
            let checkout = !inputs.pr_new_branch;
            start_from_pr(state, &owner, &item, checkout);
        }
    }
    changed
}

/// Takes the answer to a search of this module; false leaves it to the picker.
pub(crate) fn finish(state: &mut State, id: &str, results: &Result<Items, String>) -> bool {
    let active = state.compose.auto_attach.active.as_mut();
    let mut entries = active.into_iter().flat_map(|active| &mut active.entries);
    let asked = |lookup: &Lookup| matches!(lookup, Lookup::Pending(own) if own == id);
    let Some((reference, lookup)) = entries.find(|(_, lookup)| asked(lookup)) else {
        return false;
    };
    let mut items = match results {
        Ok(Items::Forge(items)) => items.iter(),
        _ => [].iter(),
    };
    let item = items.find(|item| ForgeRef::new(item.kind, item.number) == *reference);
    *lookup = item.map_or(Lookup::Missing, |item| {
        Lookup::Found(Box::new(item.clone()))
    });
    true
}

#[cfg(test)]
mod tests {
    use super::super::tests::live_state;
    use super::*;
    use paseo_protocol::ForgeSearchItemKind::{ChangeRequest, Issue};

    const REMOTE: &str = "git@github.com:o/r.git";

    fn prompt() -> (State, Receiver<BridgeCommand>) {
        let (mut state, received) = live_state();
        for workspace in &mut state.workspaces {
            workspace.git.get_or_insert_default().remote_url = Some(REMOTE.into());
        }
        (state, received)
    }

    /// Polls after the wait for more text is over.
    fn look(state: &mut State) {
        poll(state, &mut Tx::default());
        if let Some(active) = &mut state.compose.auto_attach.active {
            active.deadline = active.deadline.map(|_| Instant::now());
        }
        poll(state, &mut Tx::default());
    }

    /// The searches sent since the last look, by their number.
    fn searches(received: &Receiver<BridgeCommand>) -> Vec<(String, String)> {
        let commands = received.try_iter().filter_map(|command| match command {
            BridgeCommand::SearchAttachments(Search::Linked(r)) => Some((r.query, r.request_id)),
            _ => None,
        });
        commands.collect()
    }

    fn item(kind: paseo_protocol::ForgeSearchItemKind, number: u64) -> ForgeSearchItem {
        let head = matches!(kind, ChangeRequest).then(|| format!("topic-{number}"));
        serde_json::from_value(serde_json::json!({
            "kind": kind, "number": number, "title": format!("T{number}"),
            "url": format!("https://github.com/o/r/issues/{number}"), "state": "open",
            "body": null, "labels": [], "headRefName": head,
        }))
        .unwrap()
    }

    fn answer(state: &mut State, id: &str, items: Vec<ForgeSearchItem>) {
        assert!(finish(state, id, &Ok(Items::Forge(items))));
        poll(state, &mut Tx::default());
    }

    fn numbers(state: &State) -> Vec<u64> {
        let owner = state.selected_composer_key().unwrap();
        let list = state.compose.attachments.get(&owner).into_iter().flatten();
        list.filter_map(|own| Some(reference(own)?.number))
            .collect()
    }

    #[test]
    fn addresses_attach_in_the_order_of_the_text() {
        let (mut state, received) = prompt();
        state.composer.replace_text(
            "https://github.com/o/r/pull/2 https://github.com/o/r/issues/1 https://github.com/x/r/issues/3",
        );
        poll(&mut state, &mut Tx::default());
        assert!(searches(&received).is_empty());
        look(&mut state);
        let sent = searches(&received);
        let [(two, second), (one, first)] = &sent[..] else {
            panic!("{sent:?}")
        };
        assert_eq!([two, one], ["2", "1"]);
        answer(
            &mut state,
            first,
            vec![item(ChangeRequest, 1), item(Issue, 1)],
        );
        assert!(numbers(&state).is_empty());
        // An agent's prompt may be sent without them.
        assert!(can_send(&state));
        answer(&mut state, second, vec![item(ChangeRequest, 2)]);
        assert_eq!(numbers(&state), [2, 1]);
        look(&mut state);
        assert!(searches(&received).is_empty());

        // A removed one stays away while the text changes.
        let owner = state.selected_composer_key().unwrap();
        let id = state.compose.attachments[&owner][0].id;
        remove_attachment(&mut state, id);
        let text = format!("{} https://github.com/o/r/issues/4", state.composer.text);
        state.composer.replace_text(text);
        look(&mut state);
        let sent = searches(&received);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "4");
        // Its address is gone before the answer.
        state.composer.replace_text("");
        poll(&mut state, &mut Tx::default());
        assert!(!finish(
            &mut state,
            &sent[0].1,
            &Ok(Items::Forge(vec![item(Issue, 4)]))
        ));
        assert_eq!(numbers(&state), [1]);
    }

    #[test]
    fn an_address_brought_along_from_another_project_does_not_attach() {
        let (mut state, received) = prompt();
        crate::sidebar_actions::new_workspace(&mut state);
        let owner = state.selected_composer_key().unwrap();
        let text = "https://github.com/other/repo/pull/7";
        state.composer.replace_text(text);
        look(&mut state);
        for workspace in &mut state.workspaces {
            let git = workspace.git.as_mut().unwrap();
            git.remote_url = Some("git@github.com:other/repo.git".into());
        }
        let form = workspace_form_mut(&mut state, &owner).unwrap();
        let first = std::mem::take(&mut form.project.checkout);
        form.project.checkout = "/other".into();
        look(&mut state);
        assert!(searches(&received).is_empty());
        state
            .composer
            .replace_text(format!("{text} https://github.com/other/repo/pull/8"));
        look(&mut state);
        let sent = searches(&received);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "8");

        // Without a repository in between, nothing is brought along.
        let project = |state: &mut State, checkout: &str, is_git| {
            let form = workspace_form_mut(state, &owner).unwrap();
            form.project.checkout = checkout.into();
            form.project.is_git = is_git;
            look(state);
        };
        project(&mut state, &first, false);
        state
            .composer
            .replace_text("https://github.com/other/repo/pull/9");
        project(&mut state, "/other", true);
        assert_eq!(searches(&received).len(), 1);
    }

    #[test]
    fn a_remote_that_could_not_be_read_is_asked_for_again() {
        let (mut state, received) = prompt();
        for workspace in &mut state.workspaces {
            workspace.git = None;
        }
        state
            .composer
            .replace_text("https://github.com/o/r/issues/1");
        let ask = |state: &mut State| {
            poll(state, &mut Tx::default());
            received.try_iter().find_map(|command| match command {
                BridgeCommand::Branch(BranchQuery::RemoteUrl { reply, .. }) => Some(reply),
                _ => None,
            })
        };
        let reply = ask(&mut state).unwrap();
        reply.set(Err("timed out".into())).unwrap();
        assert!(ask(&mut state).is_none());
        for remote in state.compose.auto_attach.remotes.values_mut() {
            remote.asked -= RETRY;
        }
        let reply = ask(&mut state).unwrap();
        reply.set(Ok(Some(REMOTE.into()))).unwrap();
        look(&mut state);
        assert_eq!(searches(&received).len(), 1);
    }

    #[test]
    fn a_failed_search_waits_for_another_text() {
        let (mut state, received) = prompt();
        state
            .composer
            .replace_text("https://github.com/o/r/issues/1");
        look(&mut state);
        let id = searches(&received).remove(0).1;
        assert!(finish(&mut state, &id, &Err("offline".into())));
        look(&mut state);
        assert!(searches(&received).is_empty());
        state
            .composer
            .replace_text("https://github.com/o/r/issues/1 https://github.com/o/r/issues/2");
        look(&mut state);
        assert_eq!(searches(&received).len(), 2);
    }

    #[test]
    fn a_new_workspace_starts_from_the_change_request_its_prompt_names() {
        for chosen_since in [false, true] {
            let (mut state, received) = prompt();
            crate::sidebar_actions::new_workspace(&mut state);
            let owner = state.selected_composer_key().unwrap();
            choose_workspace_isolation(&mut state, &owner, WorkspaceIsolation::Worktree);
            for reply in state.compose.branches.values_mut() {
                reply.default_pending = None;
            }
            // No workspace of the project tells the remote: its host does.
            for workspace in &mut state.workspaces {
                workspace.git = None;
            }
            state.composer.replace_text("https://github.com/o/r/pull/7");
            assert!(can_send(&state));
            assert!(poll(&mut state, &mut Tx::default()));
            assert!(!poll(&mut state, &mut Tx::default()));
            let reply = received.try_iter().find_map(|command| match command {
                BridgeCommand::Branch(BranchQuery::RemoteUrl { reply, .. }) => Some(reply),
                _ => None,
            });
            assert!(!can_send(&state));
            reply.unwrap().set(Ok(Some(REMOTE.into()))).unwrap();
            assert!(poll(&mut state, &mut Tx::default()));
            look(&mut state);
            assert!(!can_send(&state));
            if chosen_since {
                clear_workspace_pr(&mut state, &owner);
            }
            let id = searches(&received).remove(0).1;
            answer(&mut state, &id, vec![item(ChangeRequest, 7)]);
            assert_eq!(numbers(&state), [7]);
            assert!(can_send(&state));
            let form = workspace_form_mut(&mut state, &owner).unwrap().clone();
            let source = serde_json::to_value(form.into_source()).unwrap();
            if chosen_since {
                assert!(source.get("checkoutSource").is_none());
                continue;
            }
            assert_eq!(source["action"], "checkout");
            assert_eq!(source["refName"], "topic-7");
            assert_eq!(source["githubPrNumber"], 7);
            assert_eq!(source["checkoutSource"]["number"], 7);
            // Picking it by hand as well does not attach it twice.
            choose_workspace_pr(&mut state, &owner, item(ChangeRequest, 7), true);
            assert_eq!(numbers(&state), [7]);

            // What was picked stays attached when the prompt names another one.
            choose_workspace_pr(&mut state, &owner, item(ChangeRequest, 8), true);
            let inputs = state.compose.branches.get_mut(&owner).unwrap();
            inputs.pr_new_branch = true;
            let text = "https://github.com/o/r/pull/7 https://github.com/o/r/pull/9";
            state.composer.replace_text(text);
            look(&mut state);
            let id = searches(&received).remove(0).1;
            answer(&mut state, &id, vec![item(ChangeRequest, 9)]);
            assert_eq!(numbers(&state), [7, 8, 9]);
            let form = workspace_form_mut(&mut state, &owner).unwrap();
            assert_eq!(form.worktree.pull_request.as_ref().unwrap().number, 9);
            assert!(!form.worktree.checkout);

            // One that the picker attached comes back when another start is chosen.
            choose_workspace_pr(&mut state, &owner, item(ChangeRequest, 8), true);
            state.composer.replace_text("https://github.com/o/r/pull/8");
            look(&mut state);
            clear_workspace_pr(&mut state, &owner);
            look(&mut state);
            let id = searches(&received).remove(0).1;
            answer(&mut state, &id, vec![item(ChangeRequest, 8)]);
            assert_eq!(numbers(&state), [7, 9, 8]);
            let form = workspace_form_mut(&mut state, &owner).unwrap();
            assert!(form.worktree.pull_request.is_none());
        }
    }
}
