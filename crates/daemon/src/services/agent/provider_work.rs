use super::*;
use paseo_protocol::{
    AgentActionAck, AgentTimelineCursor, AgentTimelineDirection, ArchivedProviderSubagent,
    ProviderSubagentUpdatePayload, ProviderSubagentsArchiveRequestPayload,
    ProviderSubagentsArchiveResponsePayload,
};

// Never wait for a replay while holding daemon-wide state.
async fn child_store(
    inner: &AgentServiceInner,
) -> tokio::sync::OwnedMutexGuard<children::ChildStore> {
    let children = inner.state.lock().await.children.clone();
    children.lock_owned().await
}

/// The children, with what the agent's record says of archived ones.
async fn stored_children(
    inner: &AgentServiceInner,
    id: &str,
) -> tokio::sync::OwnedMutexGuard<children::ChildStore> {
    let store = child_store(inner).await;
    if store.knows_archived(id) {
        return store;
    }
    drop(store);
    let record = load_agent_record(inner, id).await;
    let mut store = child_store(inner).await;
    if let Ok(record) = record {
        store.remember_archived(id, &record.archived_subagents);
    }
    store
}

async fn update_archived(
    inner: &AgentServiceInner,
    id: &str,
    change: impl FnOnce(&mut std::collections::BTreeMap<String, String>) + Send + 'static,
) -> Result<(), String> {
    let (storage, id) = (inner.storage.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || {
        storage
            .update_with(&id, |record| change(&mut record.archived_subagents))
            .map_err(io_error_message)?
            .map(|_| ())
            .ok_or_else(|| format!("Unknown agent '{id}'"))
    })
    .await
    .map_err(|error| error.to_string())
    .and_then(|result| result)
}

async fn upsert_child(
    inner: &AgentServiceInner,
    id: &str,
    provider: String,
    child: paseo_protocol::ProviderSubagentState,
) -> Vec<SessionOutboundMessage> {
    let mut store = stored_children(inner, id).await;
    if child.status == paseo_protocol::ProviderSubagentStatus::Running
        && store.revive(id, &child.id)
    {
        let child = child.id.clone();
        let forget = move |archived: &mut std::collections::BTreeMap<String, String>| {
            archived.remove(&child);
        };
        if let Err(error) = update_archived(inner, id, forget).await {
            eprintln!("Failed to unarchive a subagent of {id}: {error}");
        }
    }
    store.upsert(id, provider, child)
}

impl AgentService {
    async fn known_parent(&self, parent: &str) -> bool {
        load_agent_record(&self.inner, parent)
            .await
            .is_ok_and(|record| record.internal != Some(true))
    }

    pub(crate) async fn list_children(
        &self,
        request_id: String,
        parent: String,
        include_archived: bool,
    ) -> SessionOutboundMessage {
        let known = self.known_parent(&parent).await;
        child_store(&self.inner)
            .await
            .list(request_id, parent, known, include_archived)
    }

    /// Upstream `archiveProviderSubagents`: puts the finished children away, for every client.
    pub(crate) async fn archive_children(
        &self,
        request: ProviderSubagentsArchiveRequestPayload,
    ) -> SessionOutboundMessage {
        let service = self.clone();
        let asked = request.clone();
        // Disconnecting must not leave what is stored apart from what is shown.
        let result = tokio::spawn(async move { service.archive_finished(&asked).await })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
        let (archived, skipped_ids, error) = match result {
            Ok((archived, running)) => (archived, running, None),
            Err(error) => (Vec::new(), Vec::new(), Some(error)),
        };
        SessionOutboundMessage::ProviderSubagentsArchiveResponse {
            payload: Box::new(ProviderSubagentsArchiveResponsePayload {
                request_id: request.request_id,
                parent_agent_id: request.parent_agent_id,
                archived,
                skipped_ids,
                error: error.into(),
            }),
        }
    }

    async fn archive_finished(
        &self,
        request: &ProviderSubagentsArchiveRequestPayload,
    ) -> Result<(Vec<ArchivedProviderSubagent>, Vec<String>), String> {
        let parent = &request.parent_agent_id;
        if !self.known_parent(parent).await {
            return Err(format!("Unknown agent '{parent}'"));
        }
        let mut store = stored_children(&self.inner, parent).await;
        let (finished, running) = store.finished(request);
        let now = iso8601_utc_now();
        let fresh: Vec<String> = finished
            .iter()
            .filter(|(_, at)| at.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        if !fresh.is_empty() {
            let (ids, at) = (fresh.clone(), now.clone());
            update_archived(&self.inner, parent, move |archived| {
                archived.extend(ids.into_iter().map(|id| (id, at.clone())));
            })
            .await?;
        }
        let messages = store.archive(parent, &fresh, &now);
        drop(store);
        for message in messages {
            deliver(&self.inner, parent, message).await;
        }
        let archived = finished.into_iter().map(|(subagent_id, at)| {
            let archived_at = at.unwrap_or_else(|| now.clone());
            ArchivedProviderSubagent {
                subagent_id,
                archived_at,
            }
        });
        Ok((archived.collect(), running))
    }

    pub(crate) async fn child_timeline(
        &self,
        request_id: String,
        parent: String,
        child: String,
        direction: Option<AgentTimelineDirection>,
        cursor: Option<AgentTimelineCursor>,
        limit: Option<u64>,
    ) -> SessionOutboundMessage {
        let known = self.known_parent(&parent).await;
        let store = child_store(&self.inner).await;
        children::ChildStore::timeline(
            known.then_some(&store),
            request_id,
            parent,
            child,
            direction,
            cursor,
            limit,
        )
    }

    pub(crate) async fn detach(
        &self,
        request_id: String,
        agent_id: String,
    ) -> SessionOutboundMessage {
        let storage = self.inner.storage.clone();
        let id = agent_id.clone();
        let result = tokio::task::spawn_blocking(move || {
            storage
                .update_with(&id, |record| {
                    let previous = record.labels.len();
                    record.labels.retain(|key, _| {
                        key != "paseo.parent-agent-id"
                            && key != "paseo.parent-server-id"
                            && !key.starts_with("paseo.open-agent-tab.")
                    });
                    if previous != record.labels.len() {
                        record.updated_at = iso8601_utc_now();
                    }
                })
                .map_err(io_error_message)?
                .ok_or_else(|| format!("Unknown agent '{id}'"))
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|result| result);
        let error = match result {
            Ok(record) => {
                subscriptions::detached(&self.inner, &agent_id).await;
                let workspace = record.workspace_id.clone();
                broadcast_agent_upsert(self.inner.clone(), record, None).await;
                if let Some(id) = workspace {
                    self.inner.workspace_updates.publish_agent_status(&id).await;
                }
                None
            }
            Err(error) => Some(error),
        };
        SessionOutboundMessage::AgentDetachResponse {
            payload: Box::new(AgentActionAck {
                request_id,
                agent_id,
                accepted: error.is_none(),
                error: error.into(),
                notice: OptionalNullable::Missing,
            }),
        }
    }
}

pub(super) async fn forward_usage(
    inner: &Weak<AgentServiceInner>,
    windows: &[paseo_agent::ObservedUsageWindow],
) {
    let Some(usage) = inner.upgrade().and_then(|inner| inner.usage.clone()) else {
        return;
    };
    usage.enqueue_observation(windows);
}

pub(super) fn forward_account_usage(
    inner: &Weak<AgentServiceInner>,
    agent_id: &str,
    usage: paseo_agent::providers::ObservedAccountUsage,
) {
    if let Some(inner) = inner.upgrade()
        && let Some(sender) = inner.account_usage.get()
    {
        let _ = sender.send((agent_id.to_owned(), usage));
    }
}

pub(super) async fn consume(inner: Arc<AgentServiceInner>, id: &str, event: AgentStreamEvent) {
    let mut observed_mode = None;
    let (messages, publish) = match event {
        AgentStreamEvent::UsageUpdated { usage, .. } => {
            inner
                .state
                .lock()
                .await
                .last_usage
                .insert(id.to_owned(), usage);
            (vec![], true)
        }
        AgentStreamEvent::ModeChanged {
            current_mode_id,
            available_modes,
            ..
        } => {
            let mut state = inner.state.lock().await;
            let live = state.live.entry(id.to_owned()).or_default();
            observed_mode = current_mode_id.clone();
            live.mode = Some(current_mode_id.into());
            if !available_modes.is_empty() {
                live.modes = available_modes;
            }
            (vec![], true)
        }
        AgentStreamEvent::SessionConfigChanged { config, .. } => {
            if let Err(error) = config::sync_session_config(inner, id, *config).await {
                eprintln!("Failed to persist the session config of {id}: {error}");
            }
            return;
        }
        AgentStreamEvent::SessionMetricsUpdated { mut metrics, .. } => {
            turn_metrics::sanitize(&mut metrics, None);
            let (storage, update_id) = (inner.storage.clone(), id.to_owned());
            let stored = tokio::task::spawn_blocking(move || {
                let metrics = serde_json::from_value(serde_json::to_value(metrics)?)?;
                storage.update_with(&update_id, |record| record.session_metrics = Some(metrics))
            })
            .await;
            match stored {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => eprintln!("Failed to store the metrics of {id}: {error}"),
                Err(error) => eprintln!("Failed to store the metrics of {id}: {error}"),
            }
            (vec![], true)
        }
        AgentStreamEvent::ProviderSubagentUpserted { provider, subagent } => {
            (upsert_child(&inner, id, provider, subagent).await, false)
        }
        AgentStreamEvent::ProviderSubagentTimeline {
            provider,
            subagent_id,
            item,
        } => (
            child_store(&inner)
                .await
                .append(id, provider, subagent_id, item),
            false,
        ),
        AgentStreamEvent::BackgroundWorkChanged { items, .. } => {
            let mut state = inner.state.lock().await;
            let live = state.live.entry(id.to_owned()).or_default();
            let mut update = live.background.replace(id, items);
            if let SessionOutboundMessage::AgentBackgroundWorkUpdate { payload } = &mut update {
                let work = inner.storage.work().get(id);
                payload.items.extend(work::items(&work));
            }
            (vec![update], true)
        }
        _ => return,
    };
    if observed_mode.is_some() {
        match config::sync_observed_mode(inner.clone(), id, observed_mode).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => eprintln!("Failed to persist observed mode for {id}: {error}"),
        }
    }
    if !publish && messages.is_empty() {
        return;
    }
    let Ok(record) = load_agent_record(&inner, id).await else {
        return;
    };
    if record.internal != Some(true) {
        for message in messages {
            deliver(&inner, id, message).await;
        }
    }
    if publish {
        broadcast_agent_upsert(inner, record, None).await;
    }
}

/// Shows the subagents again that a resumed session had before.
/// Whether the subagents of the agent are known without reading its session again.
pub(super) async fn holds_child_history(inner: &Weak<AgentServiceInner>, id: &str) -> bool {
    let Some(inner) = inner.upgrade() else {
        return true;
    };
    child_store(&inner).await.holds_history(id)
}

pub(super) async fn restore_children(
    inner: &Weak<AgentServiceInner>,
    id: &str,
    history: Vec<paseo_agent::ChildHistoryEntry>,
) {
    let Some(inner) = inner.upgrade() else { return };
    if let Ok(record) = load_agent_record(&inner, id).await {
        apply_history(&inner, &record, super::resume::child_events(history)).await;
    }
}

pub(super) async fn apply_history(
    inner: &AgentServiceInner,
    record: &StoredAgentRecord,
    history: children::ChildHistory,
) {
    if record.internal == Some(true) {
        return;
    }
    let mut store = stored_children(inner, &record.id).await;
    let parent = record.id.clone();
    let messages =
        match tokio::task::spawn_blocking(move || store.apply_history(&parent, history)).await {
            Ok(messages) => messages,
            Err(error) => {
                eprintln!("Child replay failed for {}: {error}", record.id);
                return;
            }
        };
    for message in messages {
        deliver(inner, &record.id, message).await;
    }
}

pub(super) async fn retire_children(
    inner: &AgentServiceInner,
    id: &str,
    rows: &[paseo_core::timeline::ProjectedTimelineRow],
) {
    let messages = child_store(inner).await.retire(id, rows);
    for message in messages {
        deliver(inner, id, message).await;
    }
}

pub(super) async fn deliver(inner: &AgentServiceInner, id: &str, message: SessionOutboundMessage) {
    let category = match message {
        SessionOutboundMessage::ProviderSubagentUpdate { .. } => {
            SessionEventSubscription::AgentProviderSubagentsUpdate
        }
        SessionOutboundMessage::AgentBackgroundWorkUpdate { .. } => {
            SessionEventSubscription::AgentBackgroundWorkUpdate
        }
        _ => return,
    };
    let hidden = hidden_from_older_clients(inner, id).await;
    let mut deliveries = Vec::new();
    let state = inner.state.lock().await;
    if state.live.get(id).is_some_and(|live| live.internal) {
        return;
    }
    for ctx in state.delivery_connections.values() {
        if !ctx.has_any_permission(&[paseo_protocol::DaemonPermission::WorkspaceRead])
            || (hidden && ctx.hides_projectless())
        {
            continue;
        }
        let archives = ctx.delivery_capabilities().provider_subagent_archive;
        for (sender, response_id) in ctx.event_deliveries(category) {
            deliveries.push((sender, ctx.owned_frame_tag(&response_id), archives));
        }
    }
    drop(state);
    for (sender, tag, archives) in deliveries {
        let mut frame = message.clone();
        if !archives
            && let SessionOutboundMessage::ProviderSubagentUpdate { payload } = &mut frame
            && let ProviderSubagentUpdatePayload::Upsert { subagent, .. } = payload.as_ref()
            && subagent.archived_at.is_some()
        {
            // An older client would list it among the others.
            **payload = ProviderSubagentUpdatePayload::Remove {
                subscription_id: None,
                parent_agent_id: subagent.parent_agent_id.clone(),
                subagent_id: subagent.id.clone(),
            };
        }
        match &mut frame {
            SessionOutboundMessage::ProviderSubagentUpdate { payload } => match payload.as_mut() {
                ProviderSubagentUpdatePayload::Upsert {
                    subscription_id, ..
                }
                | ProviderSubagentUpdatePayload::Timeline {
                    subscription_id, ..
                }
                | ProviderSubagentUpdatePayload::Remove {
                    subscription_id, ..
                } => *subscription_id = tag,
            },
            SessionOutboundMessage::AgentBackgroundWorkUpdate { payload } => {
                payload.subscription_id = tag
            }
            _ => unreachable!(),
        }
        sender.send_text(encode_session_message(frame)).await;
    }
}
