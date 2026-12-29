//! Only one turn's menu or statistics card can be open in the timeline.

use rune::{Key, KeyEvent, Tx};

/// The composer element whose details share this overlay; split panes prefix it.
pub(crate) const CONTEXT_DETAILS: &str = "composer-context";

#[derive(Clone, Debug, Default)]
pub(crate) enum TurnOverlay {
    #[default]
    Closed,
    Fork(String),
    Rewind(String),
    Stats {
        key: String,
        trigger: bool,
        surface: bool,
        focused: bool,
        inside: bool,
        /// The keys brought the focus that the card or its trigger had last.
        keys: bool,
        close_at: Option<f64>,
    },
    /// The card closed while focus was inside it, and its trigger is about to get that focus
    /// back. That focus does not open the card again.
    Returning(String),
}

#[derive(Clone, Copy)]
pub(crate) enum StatsSource {
    Trigger,
    Surface,
    Focus,
    /// Focus on something in the card.
    Inside,
}

/// Whether a focused trigger takes `event` as entering its card.
pub(crate) fn enters_card(event: &KeyEvent) -> bool {
    match &event.key {
        Key::Down | Key::Enter => true,
        Key::Text(typed) => typed == " ",
        _ => false,
    }
}

impl TurnOverlay {
    pub(crate) fn dismiss(&mut self) -> bool {
        !matches!(std::mem::take(self), Self::Closed | Self::Returning(_))
    }

    /// Closes what is open for Escape. `false` lets the key go on: the context details open
    /// under a pointer that merely rests beside Stop, and Escape there still means the agent.
    pub(crate) fn escape(&mut self) -> bool {
        let hovered = matches!(self, Self::Stats { key, focused: false, .. }
            if key.ends_with(CONTEXT_DETAILS));
        self.dismiss() && !hovered
    }

    pub(crate) fn shows_stats(&self, footer: &str) -> bool {
        matches!(self, Self::Stats { key, .. } if key == footer)
    }

    pub(crate) fn open_stats(&mut self, footer: &str) {
        *self = Self::Stats {
            key: footer.to_owned(),
            trigger: false,
            surface: false,
            focused: false,
            inside: false,
            keys: false,
            close_at: None,
        };
    }

    /// Opens the card for a key pressed on its focused trigger, which holds it open.
    pub(crate) fn enter_stats(&mut self, footer: &str) {
        if !self.shows_stats(footer) {
            self.open_stats(footer);
        }
        if let Self::Stats {
            focused,
            keys,
            close_at,
            ..
        } = self
        {
            *focused = true;
            *keys = true;
            *close_at = None;
        }
    }

    /// Closes the card of the trigger `key` for Escape. Focus inside `surface` goes back to it.
    pub(crate) fn leave_stats(&mut self, key: &str, surface: &str, tx: &mut Tx) {
        self.dismiss();
        if tx.focus_within(surface) {
            *self = Self::Returning(key.to_owned());
            tx.focus(key, tx.focus_visible());
        }
    }

    /// A leave can race the next enter (and an old card's unmount can follow a new
    /// trigger's enter). Track these separately so crossing the 8 pt gap never flickers.
    pub(crate) fn stats_changed(
        &mut self,
        footer: &str,
        source: StatsSource,
        active: bool,
        tx: &mut Tx,
    ) {
        if active
            && matches!(source, StatsSource::Focus)
            && matches!(self, Self::Returning(key) if key == footer)
        {
            *self = Self::Closed;
            return;
        }
        if !self.shows_stats(footer) {
            // The fork menu is modal while mounted. If its running turn completed
            // underneath it, the next trigger can replace the unmounted menu.
            if !active || matches!(source, StatsSource::Surface | StatsSource::Inside) {
                return;
            }
            self.open_stats(footer);
        }
        let Self::Stats {
            trigger,
            surface,
            focused,
            inside,
            keys,
            close_at,
            ..
        } = self
        else {
            return;
        };
        match source {
            StatsSource::Trigger => *trigger = active,
            StatsSource::Surface => *surface = active,
            StatsSource::Focus => *focused = active && tx.focus_visible(),
            StatsSource::Inside => *inside = active,
        }
        let focus = matches!(source, StatsSource::Focus | StatsSource::Inside);
        if focus && active {
            *keys = tx.focus_visible();
        }
        // The focus a press leaves in the card does not outlast the pointer.
        let held = *focused || (*inside && tx.focus_visible());
        let pointed = *trigger || *surface;
        // Focus that the keys take away closes the card even below the pointer, until that comes
        // in again.
        let left = focus && !active && *keys;
        if held || (pointed && active) {
            *close_at = None;
        } else if (!pointed || left) && close_at.is_none() {
            let due = tx.clock() + 0.1;
            *close_at = Some(due);
            tx.wake_at(due);
        }
    }

    pub(crate) fn expire(&mut self, seconds: f64) -> bool {
        matches!(self, Self::Stats { close_at: Some(due), .. } if seconds >= *due) && self.dismiss()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statistics_grace_allows_pointer_transit_and_ignores_stale_leaves() {
        let mut overlay = TurnOverlay::default();
        let tx = &mut Tx::default();
        overlay.stats_changed("a", StatsSource::Trigger, true, tx);
        assert!(overlay.shows_stats("a"));
        overlay.stats_changed("a", StatsSource::Trigger, false, tx);
        assert!(!overlay.expire(0.099));
        overlay.stats_changed("a", StatsSource::Surface, true, tx);
        assert!(!overlay.expire(0.1));
        overlay.stats_changed("b", StatsSource::Trigger, true, tx);
        overlay.stats_changed("a", StatsSource::Surface, false, tx);
        assert!(!overlay.expire(0.1));
        assert!(overlay.shows_stats("b"));
        overlay.stats_changed("b", StatsSource::Trigger, false, tx);
        assert!(overlay.expire(0.1));
        assert!(!overlay.shows_stats("b"));
    }

    #[test]
    fn focus_that_the_keys_take_away_closes_the_card_below_the_pointer() {
        let tx = &mut Tx::default();
        let mut overlay = TurnOverlay::default();
        overlay.stats_changed("a", StatsSource::Trigger, true, tx);
        overlay.stats_changed("a", StatsSource::Focus, false, tx);
        assert!(!overlay.expire(1.));
        overlay.enter_stats("a");
        overlay.stats_changed("a", StatsSource::Focus, false, tx);
        assert!(!overlay.expire(0.099));
        // The pointer comes back in.
        overlay.stats_changed("a", StatsSource::Surface, true, tx);
        assert!(!overlay.expire(1.));
        overlay.enter_stats("a");
        overlay.stats_changed("a", StatsSource::Focus, false, tx);
        assert!(overlay.expire(0.1));
    }
}
