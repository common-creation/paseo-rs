//! Live workspace state on top of the registry: git/forge snapshots in
//! descriptors, the observer that re-checks observed checkouts and pushes
//! `workspace_update` upserts and `checkout_status_update` events, plus
//! `workspace.pin.set` and `project.list`.
//!
//! Upstream: `session.ts` `handleWorkspacePinSetRequest`,
//! `handleProjectListRequest`, `reconcileWorkspaceGitObservers` and
//! `WorkspaceGitService` observers.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use paseo_core::registry::{WorkspaceKind as RecordWorkspaceKind, WorkspaceRecord};
use paseo_protocol::workspace::WorkspaceDescriptor;
use paseo_protocol::{
    DirectorySyncRequest, ProjectListResponsePayload, RequiredNullable, SessionOutboundMessage,
    WorkspacePinSetResponsePayload, WorkspaceStatus,
};
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until};

use super::describe::apply_git_snapshot;
use super::{
    WorkspaceService, WorkspaceServiceInner, fan_out_upsert, project_descriptor, status_priority,
};
use crate::router::{SessionContext, iso8601_utc_now};
use crate::services::git::watch::{CheckoutWatch, OBSERVER_DEBOUNCE};
use crate::services::git::{GIT_SNAPSHOT_TTL, GitRuntimeService};

/// How long a request waits for git reads of checkouts it describes before
/// answering with what is cached (the rest follows as upserts).
pub(super) const GIT_WARM_BUDGET: Duration = Duration::from_millis(1_500);
/// Checkouts read in parallel by one observer pass.
const OBSERVER_CONCURRENCY: usize = 4;

/// The observer loop's lazily started state.
#[derive(Default)]
pub(super) struct Observer {
    started: AtomicBool,
    kick: Notify,
    stop: Notify,
}

impl Drop for WorkspaceService {
    fn drop(&mut self) {
        // An archive holds a handle of its own, which must not end the observer when it is done.
        if self.agents.is_some() {
            self.inner.observer.stop.notify_one();
        }
    }
}

/// Start filling the same cache fetch_workspaces consults without waiting
/// for the registries or any git process on the startup path.
pub(super) fn prewarm(inner: &Arc<WorkspaceServiceInner>) {
    let inner = Arc::clone(inner);
    tokio::spawn(async move {
        let cwds = active_git_cwds(&inner).await;
        warm_cwds(&inner.git, cwds).await;
    });
}

impl WorkspaceService {
    pub(crate) fn git(&self) -> &GitRuntimeService {
        &self.inner.git
    }

    /// Coalesce listing and subscription requests into a background pass.
    pub(crate) fn kick_observer(&self) {
        kick_observer(&self.inner);
    }

    /// Upstream `handleWorkspacePinSetRequest`.
    pub(crate) async fn handle_pin_set(
        &self,
        ctx: &SessionContext,
        workspace_id: String,
        pinned: bool,
        request_id: String,
    ) {
        let inner = Arc::clone(&self.inner);
        let id = workspace_id.clone();
        let pinned_at = pinned.then(iso8601_utc_now);
        let next_pinned_at = pinned_at.clone();
        let updated = tokio::task::spawn_blocking(move || {
            let updated_at = iso8601_utc_now();
            inner.workspaces.update_with(&id, |record| {
                record.pinned_at = next_pinned_at;
                record.updated_at = updated_at;
            })
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|result| result.map_err(|error| error.to_string()));
        let respond = |accepted: bool, pinned_at: Option<String>, error: Option<String>| {
            SessionOutboundMessage::WorkspacePinSetResponse {
                payload: Box::new(WorkspacePinSetResponsePayload {
                    request_id: request_id.clone(),
                    workspace_id: workspace_id.clone(),
                    accepted,
                    pinned_at: RequiredNullable::from(pinned_at),
                    error: RequiredNullable::from(error),
                }),
            }
        };
        match updated {
            Ok(Some(_)) => {
                ctx.send_session(respond(true, pinned_at, None)).await;
                self.update_publisher().publish_upsert(&workspace_id).await;
            }
            Ok(None) => {
                ctx.send_session(respond(false, None, Some("Workspace not found".to_owned())))
                    .await;
            }
            Err(error) => {
                ctx.send_activity_log_error(format!("Failed to pin workspace: {error}"))
                    .await;
                ctx.send_session(respond(false, None, Some(error))).await;
            }
        }
    }

    /// Include every non-archived project, even those without active workspaces.
    pub(crate) async fn handle_project_list(
        &self,
        ctx: &SessionContext,
        request_id: String,
        sync: Option<DirectorySyncRequest>,
    ) {
        let inner = Arc::clone(&self.inner);
        let projects = tokio::task::spawn_blocking(move || {
            inner.projects.list_active().map(|projects| {
                projects
                    .iter()
                    .map(|project| project_descriptor(&inner.paseo_home, project))
                    .collect::<Vec<_>>()
            })
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|result| result.map_err(|error| error.to_string()));
        match projects {
            Ok(projects) => {
                let (projects, sync) = if let Some(cursor) = sync {
                    let directory = &self.inner.directory;
                    let (entries, metadata) = directory
                        .projects
                        .lock()
                        .expect("project sync poisoned")
                        .synchronize(
                            &projects,
                            &cursor,
                            directory.generation(false),
                            |row, seq| row.sync_seq = Some(seq),
                        );
                    (entries, Some(metadata))
                } else {
                    (projects, None)
                };
                ctx.send_session(SessionOutboundMessage::ProjectListResponse {
                    payload: Box::new(ProjectListResponsePayload {
                        request_id,
                        projects,
                        sync,
                    }),
                })
                .await;
            }
            Err(error) => {
                ctx.send_rpc_error(
                    request_id,
                    Some("project.list.request".to_owned()),
                    error,
                    Some("project_list_failed".to_owned()),
                )
                .await;
            }
        }
    }
}

/// Routes changed snapshots to workspace upserts and checkout status events.
pub(super) fn install_change_sink(inner: &Arc<WorkspaceServiceInner>) {
    let weak = Arc::downgrade(inner);
    inner.git.set_change_sink(Arc::new(move |cwd: String| {
        let weak = weak.clone();
        tokio::spawn(async move {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            // Request-driven reads can also refer to unpublished checkouts.
            if publish_cwd(&inner, &cwd).await {
                inner.git.emit_checkout_status(&cwd).await;
            }
        });
    }));
}

fn kick_observer(inner: &Arc<WorkspaceServiceInner>) {
    if !inner.observer.started.swap(true, Ordering::SeqCst) {
        let weak = Arc::downgrade(inner);
        let observer = Arc::clone(&inner.observer);
        tokio::spawn(async move {
            tokio::select! {
                _ = observer.stop.notified() => {}
                _ = observer_loop(weak, &observer) => {}
            }
        });
    }
    inner.observer.kick.notify_one();
}

// A failed watch stays in the map until the next full pass, so a resource
// limit doesn't cause a tight loop of registration attempts.
type Watches = BTreeMap<String, Option<CheckoutWatch>>;

/// Registry membership can change independently of a subscription (create,
/// archive, disconnect). Reconcile it even for long poll intervals, without
/// running git for unchanged members until a watch fires or the poll is due.
async fn observer_loop(weak: Weak<WorkspaceServiceInner>, observer: &Observer) {
    loop {
        observer.kick.notified().await;
        let mut watches = Watches::new();
        let changed = Arc::new(Notify::new());
        let mut poll = Instant::now();
        let mut full = true;
        loop {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            if !has_observers(&inner) {
                // A one-shot listing needs stale snapshots refreshed, but no
                // persistent watches. Notify coalesces requests during the pass.
                if full {
                    warm_cwds(&inner.git, active_git_cwds(&inner).await).await;
                }
                break;
            }
            observe_once(&inner, &mut watches, &changed, full).await;
            if full {
                poll = Instant::now() + inner.git.poll_interval();
            }
            drop(inner);
            full = wait_for_pass(observer, &watches, &changed, poll).await;
        }
    }
}

/// Only a kick or a poll rechecks every checkout. A filesystem wakeup
/// recalculates the nearest deadline, leaving the poll deadline intact.
async fn wait_for_pass(
    observer: &Observer,
    watches: &Watches,
    changed: &Notify,
    poll: Instant,
) -> bool {
    let reconcile = (Instant::now() + Duration::from_secs(1)).min(poll);
    loop {
        let deadline = watches
            .values()
            .flatten()
            .filter_map(CheckoutWatch::deadline)
            .fold(reconcile, Instant::min);
        tokio::select! {
            _ = observer.kick.notified() => return true,
            _ = changed.notified() => continue,
            _ = sleep_until(deadline) => return Instant::now() >= poll,
        }
    }
}

fn has_observers(inner: &WorkspaceServiceInner) -> bool {
    !inner
        .subscribers
        .lock()
        .expect("workspace subscribers mutex poisoned")
        .is_empty()
        || inner.git.has_checkout_subscribers()
}

async fn observe_once(
    inner: &Arc<WorkspaceServiceInner>,
    watches: &mut Watches,
    changed: &Arc<Notify>,
    full: bool,
) {
    let cwds = active_git_cwds(inner).await;
    watches.retain(|cwd, _| cwds.contains(cwd));
    let emit_status = inner.git.has_checkout_subscribers();
    let mut tasks = JoinSet::new();
    for cwd in cwds {
        let existing = watches.get(&cwd);
        let watch = existing.and_then(Option::as_ref);
        let dirty = watch.is_some_and(|watch| watch.take_due(Instant::now()));
        if !full && existing.is_some() && !dirty {
            continue;
        }
        let watch = watches.remove(&cwd).flatten();
        while tasks.len() >= OBSERVER_CONCURRENCY {
            if let Some(Ok((cwd, watch))) = tasks.join_next().await {
                watches.insert(cwd, watch);
            }
        }
        let git = inner.git.clone();
        let changed = Arc::clone(changed);
        tasks.spawn(async move {
            // Install before checking to cover writes during registration.
            let watch = match watch {
                Some(watch) => Some(watch),
                None => CheckoutWatch::start(&git, &cwd, changed, OBSERVER_DEBOUNCE).await,
            };
            if dirty {
                // A nested ref can move without changing the quick fingerprint.
                git.refresh_git(&cwd, None).await;
            } else if full && !git.is_fresh(&cwd, GIT_SNAPSHOT_TTL) {
                // A quick fingerprint can outlive the listing cache TTL.
                git.refresh_git(&cwd, Some(GIT_SNAPSHOT_TTL)).await;
            } else {
                git.observe_git(&cwd).await;
            }
            git.spawn_forge_refresh_if_due(&cwd);
            if emit_status {
                git.emit_checkout_status(&cwd).await;
            }
            (cwd, watch)
        });
    }
    while let Some(result) = tasks.join_next().await {
        if let Ok((cwd, watch)) = result {
            watches.insert(cwd, watch);
        }
    }
}

/// Checkout directories of active, non-directory workspaces, the ones to read first in front.
async fn active_git_cwds(inner: &Arc<WorkspaceServiceInner>) -> Vec<String> {
    let registries = Arc::clone(inner);
    tokio::task::spawn_blocking(move || {
        let archived_projects: BTreeSet<String> = registries
            .projects
            .list_all()
            .unwrap_or_default()
            .into_iter()
            .filter(|project| project.archived_at.as_option().is_some())
            .map(|project| project.project_id)
            .collect();
        let mut workspaces = registries.workspaces.list_active().unwrap_or_default();
        workspaces.retain(|workspace| {
            workspace.archived_at.as_option().is_none()
                && workspace.kind != RecordWorkspaceKind::Directory
                && workspace
                    .project_id
                    .as_ref()
                    .is_none_or(|id| !archived_projects.contains(id))
        });
        let activity =
            super::WorkspaceActivity::load(&registries.agents, &registries.terminals, &workspaces)
                .unwrap_or_default();
        observation_order(workspaces, &activity)
    })
    .await
    .unwrap_or_default()
}

/// Upstream `compareWorkspaceObservationPriority`: the sidebar's visible rows before the background
/// ones, then pinned, then what its agents need, then the most recently used. Workspaces that share
/// a checkout read it once.
fn observation_order(
    mut workspaces: Vec<WorkspaceRecord>,
    activity: &super::WorkspaceActivity,
) -> Vec<String> {
    workspaces.sort_by_cached_key(|workspace| {
        let id = &workspace.workspace_id;
        let status = activity.statuses.get(id);
        // The daemon writes every timestamp in one format, which sorts as text.
        let used = [
            Some(&workspace.updated_at),
            Some(&workspace.created_at),
            status.map(|(_, entered_at)| entered_at),
            activity.messages.get(id),
            activity.work.get(id).map(|work| &work.updated_at),
            activity.terminals.get(id),
        ];
        (
            workspace.background,
            workspace.pinned_at.as_deref().is_none_or(str::is_empty),
            status_priority(status.map_or(WorkspaceStatus::Done, |(status, _)| *status)),
            Reverse(used.into_iter().flatten().max().cloned()),
        )
    });
    let mut seen = BTreeSet::new();
    workspaces.retain(|workspace| seen.insert(workspace.cwd.clone()));
    workspaces
        .into_iter()
        .map(|workspace| workspace.cwd)
        .collect()
}

/// Startup and one-shot listings share the same bounded background reads.
async fn warm_cwds(git: &GitRuntimeService, cwds: Vec<String>) {
    let stale: Vec<String> = cwds
        .into_iter()
        .filter(|cwd| {
            let fresh = git.is_fresh(cwd, GIT_SNAPSHOT_TTL);
            if fresh {
                git.spawn_forge_refresh_if_due(cwd);
            }
            !fresh
        })
        .collect();
    let mut tasks = JoinSet::new();
    for cwd in stale {
        while tasks.len() >= OBSERVER_CONCURRENCY {
            let _ = tasks.join_next().await;
        }
        let git = git.clone();
        tasks.spawn(async move {
            git.warm(&cwd, GIT_WARM_BUDGET).await;
        });
    }
    while tasks.join_next().await.is_some() {}
}

/// Fills a just-built descriptor with its checkout's snapshot, reading git
/// first when there is no fresh one.
pub(super) async fn warm_descriptor(git: &GitRuntimeService, descriptor: &mut WorkspaceDescriptor) {
    if descriptor.workspace_kind == paseo_protocol::WorkspaceKind::Directory {
        return;
    }
    let cwd = descriptor.workspace_directory.clone();
    if let Some(snapshot) = git.warm(&cwd, GIT_WARM_BUDGET).await {
        apply_git_snapshot(descriptor, &snapshot);
    }
}

/// Fills a descriptor with its checkout's cached snapshot, without running git.
pub(super) fn apply_cached_git(git: &GitRuntimeService, descriptor: &mut WorkspaceDescriptor) {
    if descriptor.workspace_kind == paseo_protocol::WorkspaceKind::Directory {
        return;
    }
    if let Some(snapshot) = git.cached(&descriptor.workspace_directory) {
        apply_git_snapshot(descriptor, &snapshot);
    }
}

/// Sends an upsert for every active workspace checked out at `cwd`.
async fn publish_cwd(inner: &Arc<WorkspaceServiceInner>, cwd: &str) -> bool {
    // Read the snapshot under the lock, so concurrent announcements for one
    // cwd cannot publish an older snapshot last.
    let _guard = inner.publication_lock.lock().await;
    let Some(snapshot) = inner.git.cached(cwd) else {
        return false;
    };
    let registries = Arc::clone(inner);
    let owned_cwd = cwd.to_owned();
    let descriptors = tokio::task::spawn_blocking(move || {
        let workspaces = registries.workspaces.list_active().unwrap_or_default();
        let activity =
            super::WorkspaceActivity::load(&registries.agents, &registries.terminals, &workspaces)
                .unwrap_or_default();
        workspaces
            .iter()
            .filter(|workspace| {
                workspace.archived_at.as_option().is_none()
                    && workspace.kind != RecordWorkspaceKind::Directory
                    && workspace.cwd == owned_cwd
            })
            .filter_map(|workspace| {
                let project = registries.projects.of_workspace(workspace).ok().flatten();
                if project
                    .as_ref()
                    .is_some_and(|project| project.archived_at.as_option().is_some())
                {
                    return None;
                }
                Some(registries.describe_active(workspace, project.as_ref(), &activity))
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let published = !descriptors.is_empty();
    for mut descriptor in descriptors {
        apply_git_snapshot(&mut descriptor, &snapshot);
        fan_out_upsert(inner, &descriptor, None).await;
    }
    published
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(cwd: &str, used: &str, pinned: bool, background: bool) -> WorkspaceRecord {
        serde_json::from_value(serde_json::json!({
            "workspaceId": format!("{cwd}-{used}"),
            "projectId": null,
            "cwd": cwd,
            "kind": "worktree",
            "displayName": cwd,
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": used,
            "archivedAt": null,
            "pinnedAt": pinned.then_some("2026-01-01T00:00:00.000Z"),
            "background": background,
        }))
        .unwrap()
    }

    #[test]
    fn checkouts_are_read_in_the_order_the_sidebar_needs_them() {
        let old = "2026-01-02T00:00:00.000Z";
        let mut activity = super::super::WorkspaceActivity::default();
        for (id, status) in [
            ("/e-running", WorkspaceStatus::Running),
            ("/f-asking", WorkspaceStatus::NeedsInput),
        ] {
            activity
                .statuses
                .insert(format!("{id}-{old}"), (status, old.into()));
        }
        activity.messages.insert(
            format!("/g-prompted-{old}"),
            "2026-01-07T00:00:00.000Z".into(),
        );
        activity.work.insert(
            format!("/h-worked-{old}"),
            crate::services::agent::WorkspaceWork {
                updated_at: "2026-01-06T00:00:00.000Z".into(),
                ..Default::default()
            },
        );
        activity.terminals.insert(
            format!("/i-terminal-{old}"),
            "2026-01-05T00:00:00.000Z".into(),
        );
        let cwds = observation_order(
            vec![
                record("/a-background", "2026-01-09T00:00:00.000Z", true, true),
                record("/b-old", old, false, false),
                record("/c-pinned", old, true, false),
                record("/d-recent", "2026-01-08T00:00:00.000Z", false, false),
                record("/b-old", "2026-01-03T00:00:00.000Z", false, true),
                record("/e-running", old, false, false),
                record("/f-asking", old, false, false),
                record("/i-terminal", old, false, false),
                record("/h-worked", old, false, false),
                record("/g-prompted", old, false, false),
            ],
            &activity,
        );
        assert_eq!(
            cwds,
            [
                "/c-pinned",
                "/f-asking",
                "/e-running",
                "/d-recent",
                "/g-prompted",
                "/h-worked",
                "/i-terminal",
                "/b-old",
                "/a-background"
            ]
        );
    }
}
