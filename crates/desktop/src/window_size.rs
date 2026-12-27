//! Saves the desktop window's logical content size and restores it on launch.

use std::path::Path;
use std::time::{Duration, Instant};

use rune::{Tx, WindowGeometry};

use crate::bridge;
use crate::preferences::PreferenceStore;
use crate::state::State;

/// The size the first window opens at before the user has resized it.
pub(crate) const DEFAULT_SIZE: (f32, f32) = (1280.0, 800.0);

/// Rune's default minimum content size. A smaller saved size would only be clamped on launch.
const MIN_WIDTH: f32 = 420.0;
const MIN_HEIGHT: f32 = 400.0;
const MAX_SIDE: f32 = 32_768.0;
/// Wait for a drag to settle before writing the preference file.
const SAVE_DELAY: Duration = Duration::from_millis(400);

pub(crate) fn valid_size(width: f32, height: f32) -> Option<(f32, f32)> {
    (width.is_finite()
        && height.is_finite()
        && (MIN_WIDTH..=MAX_SIDE).contains(&width)
        && (MIN_HEIGHT..=MAX_SIDE).contains(&height))
    .then_some((width, height))
}

fn logical_size(
    physical_size: (u32, u32),
    scale_factor: f64,
    maximized: bool,
    full_screen: bool,
) -> Option<(f32, f32)> {
    if maximized || full_screen {
        return None;
    }
    let (width, height) = physical_size;
    if width == 0 || height == 0 || !scale_factor.is_finite() || scale_factor <= 0.0 {
        return None;
    }
    let width = (f64::from(width) / scale_factor).round() as f32;
    let height = (f64::from(height) / scale_factor).round() as f32;
    valid_size(width, height)
}

/// The size saved by the previous launch, before a window exists.
pub(crate) fn saved_size(home: &Path) -> Option<(f32, f32)> {
    PreferenceStore::load(PreferenceStore::default_path(home)).window_size()
}

/// The size the live app opens at.
pub(crate) fn restore_size() -> (f32, f32) {
    saved_size(&bridge::default_home()).unwrap_or(DEFAULT_SIZE)
}

#[derive(Default)]
pub(crate) struct SaveState {
    pending: Option<(f32, f32)>,
    due: Option<Instant>,
}

/// `App::on_window_geometry`: remember the window's logical content size while it is neither
/// maximized nor full screen, and save it once resizing settles.
pub(crate) fn on_geometry(state: &mut State, geometry: WindowGeometry, tx: &mut Tx) -> bool {
    let Some(size) = logical_size(
        geometry.physical_size,
        geometry.scale_factor,
        geometry.maximized,
        geometry.full_screen,
    ) else {
        return false;
    };
    if state.prefs.window_size() == Some(size) {
        state.window_size.pending = None;
        state.window_size.due = None;
        return false;
    }
    state.window_size.pending = Some(size);
    state.window_size.due = Some(Instant::now() + SAVE_DELAY);
    tx.wake_after(SAVE_DELAY);
    false
}

/// Flushes a settled window size and returns how long to wait before the next poll.
pub(crate) fn poll(state: &mut State) -> Option<Duration> {
    let due = state.window_size.due?;
    let now = Instant::now();
    if now >= due {
        flush(state);
        None
    } else {
        Some(due - now)
    }
}

/// Writes a pending window size now, such as when the window closes or the app quits.
pub(crate) fn flush(state: &mut State) {
    let Some(size) = state.window_size.pending.take() else {
        return;
    };
    state.window_size.due = None;
    state.prefs.save_window_size(size);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_size_uses_points_and_skips_maximized_or_empty_geometry() {
        assert_eq!(
            logical_size((2560, 1600), 2.0, false, false),
            Some((1280.0, 800.0))
        );
        assert_eq!(
            logical_size((1440, 900), 1.0, false, false),
            Some((1440.0, 900.0))
        );
        assert_eq!(logical_size((1920, 1080), 1.0, true, false), None);
        assert_eq!(logical_size((1920, 1080), 1.0, false, true), None);
        assert_eq!(logical_size((0, 800), 1.0, false, false), None);
        assert_eq!(logical_size((1280, 800), 0.0, false, false), None);
        assert_eq!(logical_size((100, 100), 1.0, false, false), None);
    }

    #[test]
    fn spec_opens_at_the_restored_size_and_keeps_the_default_without_one() {
        assert_eq!(crate::spec().size, DEFAULT_SIZE);
        assert_eq!(crate::spec_with_size((1024.0, 720.0)).size, (1024.0, 720.0));
    }

    #[test]
    fn saved_size_round_trips_through_the_preference_store() {
        let home = tempfile::tempdir().unwrap();
        let path = PreferenceStore::default_path(home.path());
        assert_eq!(saved_size(home.path()), None);

        let mut prefs = PreferenceStore::load(path.clone());
        prefs.save_window_size((1440.0, 900.0));
        assert_eq!(saved_size(home.path()), Some((1440.0, 900.0)));

        // Values outside the supported window range are ignored.
        prefs.set(
            crate::preferences::WINDOW_SIZE_KEY,
            serde_json::json!({"width": 100.0, "height": 900.0}),
        );
        assert_eq!(saved_size(home.path()), None);
    }

    #[test]
    fn flush_writes_the_pending_size_immediately() {
        let home = tempfile::tempdir().unwrap();
        let path = PreferenceStore::default_path(home.path());
        let mut state = State::default();
        state.prefs = PreferenceStore::load(path);
        state.window_size.pending = Some((1500.0, 950.0));
        flush(&mut state);
        assert_eq!(saved_size(home.path()), Some((1500.0, 950.0)));
        assert!(state.window_size.pending.is_none());
    }

    #[test]
    fn poll_flushes_once_the_delay_has_elapsed() {
        let home = tempfile::tempdir().unwrap();
        let path = PreferenceStore::default_path(home.path());
        let mut state = State::default();
        state.prefs = PreferenceStore::load(path);
        state.window_size.pending = Some((1600.0, 1000.0));
        state.window_size.due = Some(Instant::now() + Duration::from_secs(60));
        assert!(poll(&mut state).is_some());
        assert_eq!(saved_size(home.path()), None);

        state.window_size.due = Some(Instant::now());
        assert_eq!(poll(&mut state), None);
        assert_eq!(saved_size(home.path()), Some((1600.0, 1000.0)));
    }
}
