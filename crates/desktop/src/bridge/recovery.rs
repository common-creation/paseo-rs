//! History recovery runs on the control connection. The directory subscription
//! remains responsible for publishing the restored workspace.
use super::WorkspaceInspection;
use crate::i18n::{LangHandle, tr};
use paseo_client::{
    DaemonClient, new_request_id, workspace_archive_list_request,
    workspace_recovery_inspect_request, workspace_recovery_restore_request,
};
use paseo_protocol::{
    ArchivedWorkspacePayload, PageLimit, SessionOutboundMessage,
    WorkspaceArchiveListRequestPayload, WorkspaceRecoveryState,
};

pub(super) async fn list(
    lang: &LangHandle,
    client: &mut DaemonClient,
    query: Option<String>,
    include_background: Option<bool>,
) -> Result<Vec<ArchivedWorkspacePayload>, String> {
    let payload = WorkspaceArchiveListRequestPayload {
        request_id: new_request_id(),
        limit: PageLimit::new(200)?,
        query,
        workspace_id: None,
        include_background,
    };
    archive_list(lang, client, payload).await
}

async fn archive_list(
    lang: &LangHandle,
    client: &mut DaemonClient,
    payload: WorkspaceArchiveListRequestPayload,
) -> Result<Vec<ArchivedWorkspacePayload>, String> {
    let id = payload.request_id.clone();
    let message = workspace_archive_list_request(payload);
    match client.request(message, &id).await {
        Ok(SessionOutboundMessage::WorkspaceArchiveListResponse { payload }) => {
            Ok(payload.workspaces)
        }
        Ok(_) => Err(tr(
            lang.get(),
            "ワークスペースのアーカイブ一覧に対する応答が不正です",
        )
        .into()),
        Err(error) => Err(error.to_string()),
    }
}

async fn read_state(
    lang: &LangHandle,
    client: &mut DaemonClient,
    target: &str,
) -> Result<WorkspaceRecoveryState, String> {
    let id = new_request_id();
    let message = workspace_recovery_inspect_request(&id, target);
    match client.request(message, &id).await {
        Ok(SessionOutboundMessage::WorkspaceRecoveryInspectResponse { payload }) => {
            Ok(payload.state)
        }
        Ok(_) => Err(tr(lang.get(), "ワークスペースの確認要求に対する応答が不正です").into()),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) async fn inspect(
    lang: &LangHandle,
    client: &mut DaemonClient,
    target: &str,
) -> Result<WorkspaceInspection, String> {
    let state = read_state(lang, client, target).await?;
    let mut archived_at = None;
    if client.supports_workspace_archive_list() {
        let listed = archive_list(
            lang,
            client,
            WorkspaceArchiveListRequestPayload {
                request_id: new_request_id(),
                limit: PageLimit::new(1)?,
                query: None,
                workspace_id: Some(target.to_owned()),
                include_background: Some(true),
            },
        );
        // The screen shows without the time.
        let listed = listed.await.unwrap_or_default().into_iter();
        archived_at = listed
            .filter(|ws| ws.workspace_id == target)
            .map(|ws| ws.archived_at)
            .next();
    }
    Ok(WorkspaceInspection { state, archived_at })
}

pub(super) async fn recover(
    lang: &LangHandle,
    client: &mut DaemonClient,
    target: &str,
) -> Result<(), String> {
    let state = read_state(lang, client, target).await?;
    match state {
        WorkspaceRecoveryState::Unavailable { message, .. } => return Err(message),
        WorkspaceRecoveryState::Recoverable { workspace_id, .. } if workspace_id == target => {}
        _ => {
            return Err(tr(
                lang.get(),
                "復元の確認要求に対して別のワークスペースが返されました",
            )
            .into());
        }
    }
    let id = new_request_id();
    let message = workspace_recovery_restore_request(&id, target);
    match client.request(message, &id).await {
        Ok(SessionOutboundMessage::WorkspaceRecoveryRestoreResponse { payload })
            if payload.workspace_id == target =>
        {
            if payload.accepted {
                Ok(())
            } else {
                Err(payload.error.into_option().unwrap_or_else(|| {
                    tr(lang.get(), "ワークスペースを復元できませんでした").into()
                }))
            }
        }
        Ok(_) => Err(tr(lang.get(), "ワークスペースの復元要求に対する応答が不正です").into()),
        Err(error) => Err(error.to_string()),
    }
}
