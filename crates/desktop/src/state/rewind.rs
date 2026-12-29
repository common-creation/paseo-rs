//! Capture the prompt at click time: its retirement may arrive before the RPC reply.

use super::{
    AgentSession, BridgeCommand, ComposerDraftKey, RemoteAgentView, RemotePendingRewind, State,
    TimelineEntry, TimelineKind, TimelineLoad, TimelinePage, VisibleError,
    turn_overlay::TurnOverlay,
};
use crate::composer::ComposerAttachment;
use crate::composer::queue::{put_back_rewound, sent_with};
use crate::i18n::tr;
use paseo_protocol::AgentRewindMode;
use rune::Tx;

const DISCONNECTED: &str = "ホストが接続されていません";

pub(crate) struct PendingRewind {
    pub(crate) mode: AgentRewindMode,
    key: ComposerDraftKey,
    text: String,
    attachments: Vec<ComposerAttachment>,
    /// Whether a notice says so until the host answers, for one started away from the prompt.
    pub(crate) announced: bool,
}

impl State {
    fn prompt_is_empty(&self, entry: &TimelineEntry) -> bool {
        let recorded = &self.compose.recorded_attachments;
        entry.body.trim().is_empty()
            && entry.images.is_empty()
            && !entry.sent_id().is_some_and(|id| recorded.contains_key(id))
    }

    pub(crate) fn rewind_modes(&self, entry: &TimelineEntry) -> Vec<AgentRewindMode> {
        self.selected_agent()
            .map(|agent| self.rewind_modes_of(agent, entry))
            .unwrap_or_default()
    }

    /// How `agent` can go back to its prompt `entry`.
    pub(crate) fn rewind_modes_of(
        &self,
        agent: &AgentSession,
        entry: &TimelineEntry,
    ) -> Vec<AgentRewindMode> {
        use AgentRewindMode::*;
        if !self.supports_rewind
            || !self.is_connected()
            || entry.kind != TimelineKind::User
            || entry.message_id.as_deref().is_none_or(str::is_empty)
            || self.prompt_is_empty(entry)
        {
            return Vec::new();
        }
        if let Some(start) = self
            .timeline_pages
            .get(&agent.id)
            .and_then(|page| page.active_segment_start_seq)
            && entry.position.as_ref().is_some_and(|at| at.seq <= start)
        {
            return Vec::new();
        }
        [
            agent.supports_rewind_conversation.then_some(Conversation),
            agent.supports_rewind_files.then_some(Files),
            agent.supports_rewind_both.then_some(Both),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Rewind eligibility for a displayed remote agent: the host advertises `rewind` and
    /// the agent snapshot carries the mode capabilities.
    pub(crate) fn remote_rewind_modes(
        &self,
        view: &RemoteAgentView,
        entry: &TimelineEntry,
    ) -> Vec<AgentRewindMode> {
        use AgentRewindMode::*;
        if !view.supports_rewind
            || !self.is_connected()
            || entry.kind != TimelineKind::User
            || entry.message_id.as_deref().is_none_or(str::is_empty)
            || self.prompt_is_empty(entry)
        {
            return Vec::new();
        }
        if let Some(start) = view.active_segment_start_seq
            && entry.position.as_ref().is_some_and(|at| at.seq <= start)
        {
            return Vec::new();
        }
        [
            view.session
                .supports_rewind_conversation
                .then_some(Conversation),
            view.session.supports_rewind_files.then_some(Files),
            view.session.supports_rewind_both.then_some(Both),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    pub(crate) fn rewind_remote_prompt(
        &mut self,
        (server_id, agent_id): (&str, &str),
        id: &str,
        mode: AgentRewindMode,
    ) {
        let Some(view) = self.remote_view(server_id, agent_id) else {
            return;
        };
        if self.remote_rewinds.contains_key(&view.key()) {
            return;
        }
        let Some(row) = view.session.timeline.iter().find(|row| row.id == id) else {
            return;
        };
        let Some(message_id) = row.message_id.clone() else {
            return;
        };
        if !self.remote_rewind_modes(view, row).contains(&mode) {
            return;
        }
        let row = row.clone();
        let key = self.remote_composer_key(server_id, agent_id);
        self.next_remote_request = self.next_remote_request.wrapping_add(1);
        let request_id = self.next_remote_request;
        let command = BridgeCommand::RewindRemoteAgent {
            server_id: server_id.to_owned(),
            agent_id: agent_id.to_owned(),
            message_id,
            mode,
            request_id,
        };
        if !self
            .bridge_commands
            .as_ref()
            .is_some_and(|commands| commands.send(command).is_ok())
        {
            self.turn_overlay.dismiss();
            self.rewind_error(tr(self.settings.lang(), DISCONNECTED).to_owned());
            return;
        }
        let attachments = sent_with(self, Some(server_id), &row);
        self.remote_rewinds.insert(
            (server_id.to_owned(), agent_id.to_owned()),
            RemotePendingRewind {
                key,
                request_id,
                mode,
                text: row.body,
                attachments,
                announced: false,
            },
        );
    }

    pub(crate) fn rewind_prompt(&mut self, id: &str, mode: AgentRewindMode) {
        if let Some(agent) = self.selected_agent() {
            self.rewind_prompt_of(&agent.id.clone(), id, mode);
        }
    }

    pub(crate) fn rewind_prompt_of(&mut self, agent_id: &str, id: &str, mode: AgentRewindMode) {
        let Some(agent) = self.agent_by_id(agent_id) else {
            return;
        };
        if self.pending_rewinds.contains_key(&agent.id) {
            return;
        }
        let Some(row) = agent.timeline.iter().find(|row| row.id == id) else {
            return;
        };
        let Some(message_id) = &row.message_id else {
            return;
        };
        if !self.rewind_modes_of(agent, row).contains(&mode) {
            return;
        }
        let row = row.clone();
        let agent_id = agent.id.clone();
        let command = BridgeCommand::Rewind {
            agent_id: agent_id.clone(),
            message_id: message_id.clone(),
            mode,
        };
        if !self
            .bridge_commands
            .as_ref()
            .is_some_and(|commands| commands.send(command).is_ok())
        {
            self.turn_overlay.dismiss();
            self.rewind_error(tr(self.settings.lang(), DISCONNECTED).to_owned());
            return;
        }
        let key = self
            .chat_composer_key()
            .filter(|key| key.agent_id == agent_id)
            .or_else(|| crate::composer::provider_switch::agent_key(self, &agent_id))
            .unwrap_or_else(|| ComposerDraftKey::new(&self.selected_workspace, &agent_id));
        let host = super::displayed_host(self).map(str::to_owned);
        let attachments = sent_with(self, host.as_deref(), &row);
        self.pending_rewinds.insert(
            agent_id,
            PendingRewind {
                mode,
                key,
                text: row.body,
                attachments,
                announced: false,
            },
        );
    }

    /// Whether the agent of `key`'s composer is going back to an earlier prompt.
    pub(crate) fn is_rewinding(&self, key: &ComposerDraftKey) -> bool {
        match &key.server_id {
            Some(server_id) => {
                let target = (server_id.clone(), key.agent_id.clone());
                self.remote_rewinds.contains_key(&target)
            }
            None => self.pending_rewinds.contains_key(&key.agent_id),
        }
    }

    /// The latest prompt of the selected composer's agent, once the whole latest turn is known.
    fn latest_prompt(&self) -> Option<(ComposerDraftKey, String, Vec<AgentRewindMode>)> {
        let key = self.focused_composer_key()?.of_agent();
        if key.is_draft() {
            return None;
        }
        // Rows can be missing right after `gap`, and a newer prompt among them.
        let latest = |agent: &AgentSession, gap: Option<u64>| {
            let mut rows = agent.timeline.iter().rev();
            let row = rows.find(|row| row.kind == TimelineKind::User)?;
            let at = row.position.as_ref().map(|at| at.seq);
            (gap.is_none() || at > gap).then(|| row.clone())
        };
        let (row, modes) = if key.is_remote() {
            let view = self.remote_view_of(&key)?;
            if view.loading
                || view.error.is_some()
                || view.sending
                || self.remote_rewinds.contains_key(&view.key())
            {
                return None;
            }
            let row = latest(&view.session, view.retention.protected_through)?;
            let modes = self.remote_rewind_modes(view, &row);
            (row, modes)
        } else {
            let id = &key.agent_id;
            let page = self.timeline_pages.get(id);
            // Another client can have sent a newer prompt until the rows are read again.
            let known = page.map_or(!self.live_mode, |page| {
                page.load == TimelineLoad::Idle && page.history_ready
            });
            if !known || self.pending_rewinds.contains_key(id) || crate::composer::sending(self, id)
            {
                return None;
            }
            let agent = self.agent_by_id(id)?;
            let row = latest(agent, page.and_then(TimelinePage::latest_gap))?;
            let modes = self.rewind_modes_of(agent, &row);
            (row, modes)
        };
        // The prompt's own menu also offers this for attachments alone, as upstream.
        (!row.body.trim().is_empty()).then_some((key, row.id, modes))
    }

    /// How the selected agent can go back to its latest prompt.
    pub(crate) fn latest_rewind_modes(&self) -> Vec<AgentRewindMode> {
        self.latest_prompt().map_or_else(Vec::new, |found| found.2)
    }

    pub(crate) fn rewind_latest(&mut self, mode: AgentRewindMode) {
        let Some((key, row, _)) = self.latest_prompt() else {
            return;
        };
        let id = key.agent_id;
        if let Some(server) = key.server_id {
            self.rewind_remote_prompt((&server, &id), &row, mode);
            let pending = (server.to_string(), id.to_string());
            if let Some(pending) = self.remote_rewinds.get_mut(&pending) {
                pending.announced = true;
            }
        } else {
            self.rewind_prompt_of(&id, &row, mode);
            if let Some(pending) = self.pending_rewinds.get_mut(&*id) {
                pending.announced = true;
            }
        }
    }

    /// The rewind under way that a notice shows.
    pub(crate) fn announced_rewind(&self) -> Option<AgentRewindMode> {
        let local = self.pending_rewinds.values().map(|p| (p.announced, p.mode));
        let remote = self.remote_rewinds.values().map(|p| (p.announced, p.mode));
        let mut announced = local.chain(remote).filter(|(announced, _)| *announced);
        announced.next().map(|(_, mode)| mode)
    }

    fn rewind_error(&mut self, message: String) {
        self.visible_error = Some(VisibleError {
            title: tr(self.settings.lang(), "巻き戻しに失敗しました").to_owned(),
            message,
        });
    }

    pub(crate) fn fail_pending_rewinds(&mut self) {
        self.supports_rewind = false;
        if matches!(self.turn_overlay, TurnOverlay::Rewind(_)) {
            self.turn_overlay.dismiss();
        }
        if !self.pending_rewinds.is_empty() {
            self.pending_rewinds.clear();
            self.rewind_error(tr(self.settings.lang(), DISCONNECTED).to_owned());
        }
    }

    /// A disconnect or host change ends a pending remote rewind without a reply.
    pub(crate) fn fail_remote_rewind(&mut self) {
        if !std::mem::take(&mut self.remote_rewinds).is_empty() {
            if matches!(self.turn_overlay, TurnOverlay::Rewind(_)) {
                self.turn_overlay.dismiss();
            }
            self.rewind_error(tr(self.settings.lang(), DISCONNECTED).to_owned());
        }
    }

    /// Applies the host's answer to a remote rewind, restoring the prompt into an empty remote
    /// composer for conversation-mutating modes. The live subscription's rewind event updates
    /// the timeline; a host without it gets a page read instead.
    pub(crate) fn apply_remote_rewind_finished(
        &mut self,
        server_id: &str,
        agent_id: &str,
        request_id: u64,
        result: Result<(), String>,
        tx: &mut Tx,
    ) {
        let target = (server_id.to_owned(), agent_id.to_owned());
        let pending = self.remote_rewinds.get(&target);
        if pending.is_none_or(|pending| pending.request_id != request_id) {
            return;
        }
        let Some(RemotePendingRewind {
            key,
            mode,
            text,
            attachments,
            ..
        }) = self.remote_rewinds.remove(&target)
        else {
            return;
        };
        let key = self.shown_composer_key(key);
        if matches!(self.turn_overlay, TurnOverlay::Rewind(_)) {
            self.turn_overlay.dismiss();
        }
        if let Err(message) = result {
            self.rewind_error(message);
            return;
        }
        if mode == AgentRewindMode::Files {
            return;
        }
        if put_back_rewound(self, Some(server_id), &key, text, attachments)
            && self.selected_composer_key().as_ref() == Some(&key)
        {
            match key.chat {
                Some(_) => tx.scroll_to_bottom(self.composer_scroll_key()),
                None => tx.scroll_to_bottom("remote-agent-timeline-scroll"),
            }
            let input_key = self.composer_input_key(&key);
            tx.focus(&input_key, false);
        }
        let Some(view) = self.remote_view(server_id, agent_id) else {
            return;
        };
        if !view.live {
            self.refresh_remote_agent(server_id, agent_id);
        } else if !view.rewind_applies_live {
            self.request_remote_agent(server_id, agent_id, None);
        }
    }

    pub(crate) fn finish_rewind(
        &mut self,
        agent_id: &str,
        result: Result<(), String>,
        tx: &mut Tx,
    ) {
        let Some(pending) = self.pending_rewinds.remove(agent_id) else {
            return;
        };
        let chat = pending.key.chat.is_some();
        if (chat || self.selected_agent == agent_id)
            && matches!(self.turn_overlay, TurnOverlay::Rewind(_))
        {
            self.turn_overlay.dismiss();
        }
        if let Err(message) = result {
            self.rewind_error(message);
        } else if pending.mode != AgentRewindMode::Files {
            let host = super::displayed_host(self).map(str::to_owned);
            if put_back_rewound(
                self,
                host.as_deref(),
                &pending.key,
                pending.text,
                pending.attachments,
            ) && self.selected_composer_key().as_ref() == Some(&pending.key)
            {
                tx.scroll_to_bottom(self.composer_scroll_key());
                let input_key = self.composer_input_key(&pending.key);
                tx.focus(&input_key, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ConnectionStatus, TimelineEntry};
    use rune::{Env, Runtime};
    use std::sync::mpsc::channel;

    fn remote_rewind_state() -> (State, std::sync::mpsc::Receiver<BridgeCommand>) {
        let (commands, received) = channel();
        let mut state = State {
            live_mode: true,
            bridge_commands: Some(commands),
            connection: ConnectionStatus::Connected {
                endpoint: "test".into(),
            },
            ..Default::default()
        };
        state.open_remote_agent("remote", "agent-review");
        seed_remote_prompt(&mut state);
        received.try_iter().for_each(drop);
        (state, received)
    }

    fn seed_remote_prompt(state: &mut State) {
        let view = state.remote_agent.as_mut().expect("remote view");
        view.session.id = "agent-review".into();
        view.session.supports_rewind_conversation = true;
        view.supports_rewind = true;
        view.session.timeline = vec![TimelineEntry {
            id: "prompt-1".into(),
            kind: TimelineKind::User,
            message_id: Some("message-1".into()),
            body: "Rewind me".into(),
            ..Default::default()
        }];
    }

    #[test]
    fn the_latest_prompt_of_a_remote_agent_rewinds() {
        let (mut state, received) = remote_rewind_state();
        state.remote_agent.as_mut().unwrap().loading = false;
        let modes = [AgentRewindMode::Conversation];
        assert_eq!(state.latest_rewind_modes(), modes);
        state.remote_agent.as_mut().unwrap().sending = true;
        assert!(state.latest_rewind_modes().is_empty());
        state.remote_agent.as_mut().unwrap().sending = false;
        // The rows can lack newer turns.
        state.remote_agent.as_mut().unwrap().error = Some("offline".into());
        assert!(state.latest_rewind_modes().is_empty());
        state.remote_agent.as_mut().unwrap().error = None;
        state.rewind_latest(AgentRewindMode::Conversation);
        let request = rewind_request_id(&received);
        assert_eq!(state.announced_rewind(), Some(modes[0]));
        assert!(state.latest_rewind_modes().is_empty());
        let failed = Err("busy".into());
        state.apply_remote_rewind_finished(
            "remote",
            "agent-review",
            request,
            failed,
            &mut Tx::default(),
        );
        assert_eq!(state.announced_rewind(), None);
    }

    #[test]
    fn an_old_timeline_has_no_latest_prompt() {
        let mut state = State {
            live_mode: true,
            supports_rewind: true,
            ..Default::default()
        };
        let id = state.selected_agent.clone();
        let agent = state.agent_by_id_mut(&id).unwrap();
        agent.supports_rewind_files = true;
        agent.timeline = vec![TimelineEntry {
            kind: TimelineKind::User,
            message_id: Some("message-1".into()),
            body: "Rewind me".into(),
            ..Default::default()
        }];
        assert!(state.latest_rewind_modes().is_empty());
        state.timeline_pages.entry(id.clone()).or_default().synced();
        assert_eq!(state.latest_rewind_modes(), [AgentRewindMode::Files]);
        state.timeline_pages.get_mut(&id).unwrap().history_ready = false;
        assert!(state.latest_rewind_modes().is_empty());

        // The prompt of a long turn made room for its answers, but older rows are still there.
        let at = |seq| paseo_protocol::AgentTimelineCursor {
            epoch: "a".into(),
            seq,
        };
        for (prompt, latest) in [(3, false), (20, true)] {
            let mut page = TimelinePage::default();
            page.finish(None, Some(at(10)), true);
            page.record_window(&crate::bridge::TimelineWindow {
                retirements: vec![],
                active_segment_start_seq: None,
                entries: vec![],
                start_cursor: at(1),
                end_cursor: at(5),
                has_older: false,
            });
            state.timeline_pages.insert(id.clone(), page);
            let agent = state.agent_by_id_mut(&id).unwrap();
            agent.timeline[0].position = Some(Box::new(crate::timeline::TimelinePosition {
                epoch: "a".into(),
                seq: prompt,
                seq_end: prompt,
                covers: vec![],
            }));
            assert_eq!(!state.latest_rewind_modes().is_empty(), latest);
        }
    }

    fn rewind_request_id(received: &std::sync::mpsc::Receiver<BridgeCommand>) -> u64 {
        received
            .try_iter()
            .find_map(|command| match command {
                BridgeCommand::RewindRemoteAgent { request_id, .. } => Some(request_id),
                _ => None,
            })
            .expect("a remote rewind request")
    }

    #[test]
    fn a_remote_rewind_gives_its_prompt_back_after_the_view_was_left() {
        let (state, received) = remote_rewind_state();
        let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
        let rewind = |state: &mut State| {
            let target = ("remote", "agent-review");
            state.rewind_remote_prompt(target, "prompt-1", AgentRewindMode::Conversation);
        };
        rt.update(|state, _| rewind(state));
        let request = rewind_request_id(&received);
        rt.update(|state, tx| {
            state.close_remote_agent();
            state.open_remote_agent("remote", "agent-review");
            seed_remote_prompt(state);
            // One at a time, and only its own reply ends it.
            rewind(state);
            assert!(
                !received
                    .try_iter()
                    .any(|command| matches!(command, BridgeCommand::RewindRemoteAgent { .. }))
            );
            state.apply_remote_rewind_finished("remote", "agent-review", request + 1, Ok(()), tx);
            assert_eq!(state.remote_rewinds.len(), 1);
            state.close_remote_agent();
            state.apply_remote_rewind_finished("remote", "agent-review", request, Ok(()), tx);
        });
        assert!(rt.state.remote_rewinds.is_empty());
        let key = ComposerDraftKey::remote("remote", "agent-review");
        assert_eq!(rt.state.composer_text(&key), "Rewind me");
    }

    #[test]
    fn a_rewound_prompt_comes_back_with_its_attachments() {
        for (body, mode, typed) in [
            ("Look", AgentRewindMode::Conversation, ""),
            // A prompt can be attachments alone.
            ("", AgentRewindMode::Conversation, ""),
            ("Look", AgentRewindMode::Files, ""),
            ("Look", AgentRewindMode::Conversation, "Newer"),
        ] {
            let (commands, _received) = channel();
            let mut state = State {
                supports_rewind: true,
                bridge_commands: Some(commands),
                ..Default::default()
            };
            let id = state.selected_agent.clone();
            let key = state.selected_composer_key().unwrap();
            let selection = crate::composer::WorkspaceFileSelection::WholeFile;
            crate::composer::attach_workspace_file(&mut state, &key, "notes.txt", selection);
            let file = state.compose.attachments.remove(&key).unwrap();
            let recorded = &mut state.compose.recorded_attachments;
            recorded.insert("message-1".into(), file);
            let agent = state.agent_by_id_mut(&id).unwrap();
            agent.supports_rewind_conversation = true;
            agent.supports_rewind_files = true;
            agent.timeline = vec![TimelineEntry {
                id: "prompt-1".into(),
                kind: TimelineKind::User,
                message_id: Some("message-1".into()),
                body: body.into(),
                images: vec![crate::timeline::MessageImage {
                    id: "upload-1".into(),
                    file_name: "shot.png".into(),
                    path: "/uploads/shot.png".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }];
            assert_eq!(state.latest_rewind_modes().is_empty(), body.is_empty());
            // The host is asked for the image, which is not on this computer.
            state.live_mode = true;
            state.rewind_prompt("prompt-1", mode);
            state.set_composer_text(&key, "Too early".into());
            assert!(!crate::composer::can_send(&state));
            state.set_composer_text(&key, typed.into());
            state.finish_rewind(&id, Ok(()), &mut Tx::default());
            let attachments = state.compose.attachments.get(&key);
            let names: Vec<_> = attachments
                .into_iter()
                .flatten()
                .map(|attachment| attachment.name.as_str())
                .collect();
            if mode == AgentRewindMode::Files || !typed.is_empty() {
                assert!(names.is_empty());
                assert_eq!(state.composer_text(&key), typed);
            } else {
                assert_eq!(names, ["shot.png", "notes.txt"]);
                assert_eq!(attachments.unwrap()[0].mime_type, "image/png");
                assert_eq!(state.composer_text(&key), body);
                assert!(crate::composer::can_send(&state));
            }
        }
    }
}
