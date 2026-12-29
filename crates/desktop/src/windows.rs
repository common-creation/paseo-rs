//! The windows of the running app, and what the app does as they close (upstream
//! `desktop-window-owner.ts` and `window-all-closed` in `main.ts`).
//!
//! The first window owns the managed daemon, the saved layout and the updates, so closing it only
//! hides it: its state lives as long as the app does. The other windows go for good.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{AppHandle, Tx};

use crate::state::State;

struct Window {
    id: usize,
    handle: AppHandle<State>,
    focused: bool,
}

/// One window's place among the windows of the app, which all of them share.
#[derive(Default)]
pub(crate) struct AppWindows {
    all: Rc<RefCell<Vec<Window>>>,
    /// Set once the window runs in the app.
    id: Option<usize>,
}

impl AppWindows {
    /// For a window opened from this one.
    pub(crate) fn sibling(&self) -> Self {
        Self {
            all: self.all.clone(),
            id: None,
        }
    }

    pub(crate) fn join(&mut self, handle: AppHandle<State>) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        self.id = Some(id);
        self.all.borrow_mut().push(Window {
            id,
            handle,
            focused: false,
        });
    }

    pub(crate) fn focus(&self, focused: bool) {
        let mut all = self.all.borrow_mut();
        if let Some(window) = all.iter_mut().find(|window| Some(window.id) == self.id) {
            window.focused = focused;
        }
    }

    fn own(&self) -> Option<AppHandle<State>> {
        let all = self.all.borrow();
        let window = all.iter().find(|window| Some(window.id) == self.id)?;
        Some(window.handle.clone())
    }

    fn others_visible(&self) -> bool {
        let all = self.all.borrow();
        let mut others = all.iter().filter(|window| Some(window.id) != self.id);
        others.any(|window| window.handle.is_visible())
    }

    /// The window that a link opens in.
    fn target(&self) -> Option<AppHandle<State>> {
        let all = self.all.borrow();
        let windows = all
            .iter()
            .map(|window| (window.focused, window.handle.is_visible()));
        let index = target(&windows.collect::<Vec<_>>())?;
        Some(all[index].handle.clone())
    }
}

impl Drop for AppWindows {
    fn drop(&mut self) {
        self.all
            .borrow_mut()
            .retain(|window| Some(window.id) != self.id);
    }
}

/// The focused window, else one that shows, else the first, of `(focused, visible)` pairs.
fn target(windows: &[(bool, bool)]) -> Option<usize> {
    let shown = |&(_, visible): &(bool, bool)| visible;
    windows
        .iter()
        .position(|&(focused, visible)| focused && visible)
        .or_else(|| windows.iter().position(shown))
        .or((!windows.is_empty()).then_some(0))
}

/// Brings the window that takes links forward and runs `open` in it.
pub(crate) fn open_in_front(
    state: &State,
    open: impl FnOnce(&mut State, &mut Tx) + Send + 'static,
) {
    if let Some(window) = state.quit_guard.windows.target() {
        window.open();
        window.update(open);
    }
}

/// Brings this window forward, also after it was closed.
pub(crate) fn show(state: &State) {
    if let Some(window) = state.quit_guard.windows.own() {
        window.open();
    }
}

/// `App::on_close` of the first window.
pub(crate) fn first_closed(state: &mut State, tx: &mut Tx) {
    crate::window_size::flush(state);
    if rune::quitting() || quit_after_last(state, tx) {
        return;
    }
    state.window_closed = true;
    state.launch = None;
    // Its owner agreed to lose them.
    state.discard_unsaved();
    state.notify_plugin_workspace();
}

/// `App::on_close` of the windows opened later.
pub(crate) fn additional_closed(state: &mut State, tx: &mut Tx) {
    crate::window_size::flush(state);
    quit_after_last(state, tx);
    crate::live::disconnect_bridge(state, tx);
}

/// Quits the app when no other window shows. On macOS it stays, and its Dock icon brings the
/// first window back.
fn quit_after_last(state: &State, tx: &mut Tx) -> bool {
    let quits = !cfg!(target_os = "macos") && !state.quit_guard.windows.others_visible();
    if quits {
        tx.quit();
    }
    quits
}

/// The window of `state` was created, at launch or to come back.
pub(crate) fn created(state: &mut State) {
    if std::mem::take(&mut state.window_closed) {
        state.notify_plugin_workspace();
    }
}

/// Runs on every poll of the live app.
pub(crate) fn poll(state: &State, tx: &mut Tx) {
    let Some(window) = state.quit_guard.windows.own() else {
        return;
    };
    // Nothing would ever show: the window could not be created at launch.
    if state.quit_guard.role == crate::live::WindowRole::Primary
        && !state.window_closed
        && !window.is_visible()
        && window.window_error().is_some()
        && !state.quit_guard.windows.others_visible()
    {
        tx.quit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::BridgeCommand;
    use crate::state::file_tab::open_dirty_file;

    #[test]
    fn a_link_opens_in_the_focused_window_then_a_visible_one_then_the_first() {
        assert_eq!(target(&[]), None);
        assert_eq!(target(&[(false, true), (true, true)]), Some(1));
        assert_eq!(target(&[(false, false), (false, true)]), Some(1));
        assert_eq!(target(&[(true, false), (false, true)]), Some(1));
        assert_eq!(target(&[(false, false), (false, false)]), Some(0));
    }

    #[test]
    fn windows_leave_the_list_as_they_go() {
        let app = crate::app(crate::spec());
        let mut first = AppWindows::default();
        first.join(app.handle());
        let mut second = first.sibling();
        assert!(second.own().is_none());
        second.join(app.handle());
        second.focus(true);
        let focused = |windows: &AppWindows| -> Vec<bool> {
            let all = windows.all.borrow();
            all.iter().map(|window| window.focused).collect()
        };
        assert_eq!(focused(&first), [false, true]);
        drop(second);
        assert_eq!(focused(&first), [false]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn closing_the_first_window_keeps_its_bridge_and_drops_its_edits() {
        let (commands, sent) = std::sync::mpsc::channel();
        let mut state = State::default();
        open_dirty_file(&mut state, "notes.txt");
        state.launch = Some(crate::open_project::Launch::new("/tmp".into()));
        state.bridge_commands = Some(commands);
        let mut tx = Tx::default();
        first_closed(&mut state, &mut tx);
        assert!(state.window_closed && state.launch.is_none());
        assert_eq!(crate::tab_menu::unsaved_tabs(&mut state), 0);
        assert!(!state.file_tab("notes.txt").unwrap().dirty());
        assert!(state.bridge_commands.is_some());
        assert!(!sent.try_iter().any(|sent| sent == BridgeCommand::Shutdown));
        created(&mut state);
        assert!(!state.window_closed);
    }
}
