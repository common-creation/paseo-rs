//! Files dropped on or pasted into a terminal (upstream `terminal/drop` and
//! `terminal/file-paste`). A file the terminal's host can read is typed as its own path; any
//! other is uploaded first and its path on the host is typed.

use std::path::{Path, PathBuf};

use rune::Tx;

use crate::bridge::{BridgeCommand, UploadSource};
use crate::composer::{self, UploadedFile};
use crate::i18n::{tr, trf};
use crate::state::State;
use crate::terminal::{self, terminal_workspace};

/// A paste or a dropped file on its way to a terminal's host.
pub(crate) struct FilePaste {
    id: u64,
    terminal_id: String,
    /// The connected host the terminal runs on; `None` is the displayed one.
    server_id: Option<String>,
    step: Step,
}

enum Step {
    /// The clipboard has not answered what it holds.
    Reading,
    /// Behind the terminal's earlier files.
    Waiting(File),
    Uploading,
}

struct File {
    source: UploadSource,
    name: String,
    mime_type: String,
}

impl File {
    fn at(path: &Path) -> Self {
        let name = path.file_name().unwrap_or(path.as_os_str());
        Self {
            source: UploadSource::File(path.to_owned()),
            name: shell_safe_name(&name.to_string_lossy()),
            mime_type: composer::mime_for_path(path).to_owned(),
        }
    }
}

fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with("\\\\")
        || matches!(bytes, [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

/// Quotes a path for the shell of the machine it belongs to, told by the path's shape (upstream
/// `prepareTerminalPath`).
fn quote(path: &str) -> String {
    if is_windows_path(path) {
        return if path.contains(' ') {
            format!("\"{path}\"")
        } else {
            path.to_owned()
        };
    }
    let path: String = path
        .replace('\\', "\\\\")
        .chars()
        .filter(|c| !"`$|&>~#!^*;<".contains(*c))
        .collect();
    if !path.contains('\'') {
        return format!("'{path}'");
    }
    let prefix = if path.contains('"') { "$" } else { "" };
    format!("{prefix}'{}'", path.replace('\'', "\\'"))
}

/// The path is typed into a shell or a TUI: its last segment needs no quoting.
fn shell_safe_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Whether `server_id` is the daemon this app runs itself, the only one sure to read this
/// machine's files by their path (upstream `useIsLocalDaemon`).
fn is_own_daemon(state: &State, server_id: Option<&str>) -> bool {
    let displayed = crate::state::displayed_host(state);
    !state.live_mode
        || (state.row_actions.own_daemon.is_some()
            && state.row_actions.own_daemon.as_deref() == server_id.or(displayed))
}

fn paste(state: &mut State, terminal_id: &str, text: &str) {
    let bracketed = state
        .terminals
        .views
        .get(terminal_id)
        .is_some_and(|view| view.screen.bracketed_paste());
    terminal::input(state, terminal_id, terminal::paste_data(text, bracketed));
}

/// What to say while a file is on its way to a terminal's host.
pub(crate) fn uploading(state: &State) -> Option<&'static str> {
    state
        .terminals
        .file_pastes
        .iter()
        .any(|paste| matches!(paste.step, Step::Uploading))
        .then(|| tr(state.settings.lang(), "ファイルをアップロード中…"))
}

fn add(state: &mut State, terminal_id: &str, server_id: Option<String>, step: Step) -> u64 {
    let id = state.compose.next_attachment_id();
    state.terminals.file_pastes.push(FilePaste {
        id,
        terminal_id: terminal_id.to_owned(),
        server_id,
        step,
    });
    id
}

/// Takes files dropped on a terminal.
pub(crate) fn dropped(state: &mut State, terminal_id: &str, paths: &[PathBuf]) {
    let Some((server_id, _, _)) = terminal_workspace(state) else {
        return;
    };
    if !is_own_daemon(state, server_id.as_deref()) {
        for path in paths {
            let step = Step::Waiting(File::at(path));
            add(state, terminal_id, server_id.clone(), step);
        }
        start_next(state, terminal_id);
        return;
    }
    let paths: Vec<String> = paths
        .iter()
        .map(|path| quote(&path.to_string_lossy()))
        .collect();
    if !paths.is_empty() {
        paste(state, terminal_id, &paths.join(" "));
    }
}

/// Pastes the clipboard into a terminal: its text, or else its file or image. The paste keeps
/// its place among the terminal's files, and its host, while the clipboard is read.
pub(crate) fn paste_clipboard(state: &mut State, terminal_id: &str, tx: &mut Tx) {
    let Some((server_id, _, _)) = terminal_workspace(state) else {
        return;
    };
    let id = add(state, terminal_id, server_id, Step::Reading);
    let terminal_id = terminal_id.to_owned();
    tx.read_clipboard(move |state: &mut State, content, _tx| {
        let text = content.text();
        let file = if !text.is_empty() {
            paste(state, &terminal_id, text);
            None
        } else if let Some(path) = content.files().first() {
            Some(File::at(path))
        } else {
            content.image().map(|image| File {
                source: UploadSource::Bytes(image.png().into()),
                name: "clipboard.png".to_owned(),
                mime_type: "image/png".to_owned(),
            })
        };
        let pastes = &mut state.terminals.file_pastes;
        // Interrupted while the clipboard was read.
        let Some(index) = pastes.iter().position(|paste| paste.id == id) else {
            return;
        };
        match file {
            Some(file) => pastes[index].step = Step::Waiting(file),
            None => {
                pastes.remove(index);
            }
        }
        start_next(state, &terminal_id);
    });
}

/// Starts the terminal's next upload unless one is running: files are typed in gesture order.
fn start_next(state: &mut State, terminal_id: &str) {
    loop {
        let displayed = crate::state::displayed_host(state).map(str::to_owned);
        let Some(paste) = state
            .terminals
            .file_pastes
            .iter_mut()
            .find(|paste| paste.terminal_id == terminal_id)
        else {
            return;
        };
        if !matches!(paste.step, Step::Waiting(_)) {
            return;
        }
        let Step::Waiting(file) = std::mem::replace(&mut paste.step, Step::Uploading) else {
            return;
        };
        let attachment_id = paste.id;
        let command = match paste.server_id.clone() {
            Some(server_id) if displayed.as_ref() != Some(&server_id) => {
                BridgeCommand::UploadRemoteFile {
                    server_id,
                    attachment_id,
                    source: file.source,
                    file_name: file.name,
                    mime_type: file.mime_type,
                }
            }
            _ => BridgeCommand::UploadFile {
                attachment_id,
                source: file.source,
                file_name: file.name,
                mime_type: file.mime_type,
            },
        };
        let sent = state.is_connected()
            && state
                .bridge_commands
                .as_ref()
                .is_some_and(|commands| commands.send(command).is_ok());
        if sent {
            return;
        }
        state
            .terminals
            .file_pastes
            .retain(|paste| paste.id != attachment_id);
        let lang = state.settings.lang();
        report_failure(state, tr(lang, "ホストが接続されていません"));
    }
}

fn report_failure(state: &mut State, reason: &str) {
    let message = trf(
        state.settings.lang(),
        "ファイルを貼り付けられませんでした: {0}",
        &[reason],
    );
    crate::sidebar_archive::toast(state, message);
}

/// Takes the end of upload `id`. Returns whether a terminal was waiting for it.
pub(crate) fn upload_finished(
    state: &mut State,
    id: u64,
    result: &Result<UploadedFile, String>,
) -> bool {
    let pastes = &mut state.terminals.file_pastes;
    let Some(index) = pastes.iter().position(|paste| paste.id == id) else {
        return false;
    };
    let terminal_id = pastes.remove(index).terminal_id;
    match result {
        Ok(file) => {
            paste(state, &terminal_id, &format!("{} ", quote(&file.path)));
            let message = tr(state.settings.lang(), "ファイルをアップロードしました");
            crate::sidebar_archive::toast(state, message);
        }
        Err(message) => report_failure(state, message),
    }
    start_next(state, &terminal_id);
    true
}

/// Drops the files on their way to a terminal: it was interrupted or is gone.
pub(crate) fn cancel(state: &mut State, terminal_id: &str) {
    state
        .terminals
        .file_pastes
        .retain(|paste| paste.terminal_id != terminal_id);
}

/// Fails every file on its way: the connection ended.
pub(crate) fn disconnected(state: &mut State) {
    if !std::mem::take(&mut state.terminals.file_pastes).is_empty() {
        let lang = state.settings.lang();
        report_failure(state, tr(lang, "ホストが接続されていません"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_quoted_for_the_shell_they_go_to() {
        for (path, quoted) in [
            ("/tmp/my image.png", "'/tmp/my image.png'"),
            ("/tmp/a$(touch bad).png", "'/tmp/a(touch bad).png'"),
            ("/tmp/it's.png", "'/tmp/it\\'s.png'"),
            ("/tmp/it's \"b\".png", "$'/tmp/it\\'s \"b\".png'"),
            ("C:\\Users\\me\\photo.png", "C:\\Users\\me\\photo.png"),
            (
                "C:\\Users\\me\\photo one.png",
                "\"C:\\Users\\me\\photo one.png\"",
            ),
            (
                "\\\\server\\share\\a b.png",
                "\"\\\\server\\share\\a b.png\"",
            ),
        ] {
            assert_eq!(quote(path), quoted, "{path}");
        }
        assert_eq!(shell_safe_name("画像 1's.png"), "___1_s.png");
    }
}
