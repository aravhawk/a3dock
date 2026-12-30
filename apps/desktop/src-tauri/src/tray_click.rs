//! AppKit can resign focus before the tray receives mouse-down or between
//! mouse-down and mouse-up. Either way, a click that closed the panel is done.
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct TrayClick {
    last_dismissal: Option<Instant>,
    closing: bool,
}

impl TrayClick {
    pub(super) fn dismissed(&mut self, now: Instant) {
        self.last_dismissal = Some(now);
    }

    pub(super) fn press(&mut self, visible: bool, now: Instant) {
        // Allow for a blur dispatched just ahead of the same press. Measure
        // against the press so holding the button never changes the intent.
        self.closing = visible
            || self
                .last_dismissal
                .take()
                .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(100));
    }

    pub(super) fn release(&mut self, visible: bool) -> bool {
        self.last_dismissal = None;
        std::mem::take(&mut self.closing) || visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_during_click_does_not_reopen_panel_or_swallow_next_click() {
        let mut click = TrayClick::default();
        let now = Instant::now();
        click.press(true, now);
        click.dismissed(now);
        assert!(click.release(false));
        click.press(false, now);
        assert!(!click.release(false));
    }

    #[test]
    fn blur_just_before_press_counts_as_close() {
        let mut click = TrayClick::default();
        let now = Instant::now();
        click.dismissed(now);
        click.press(false, now + Duration::from_millis(10));
        assert!(click.release(false));
    }

    #[test]
    fn earlier_outside_click_does_not_block_opening() {
        let mut click = TrayClick::default();
        let now = Instant::now();
        click.dismissed(now);
        click.press(false, now + Duration::from_secs(1));
        assert!(!click.release(false));
        click.press(true, now + Duration::from_secs(2));
        assert!(click.release(true));
    }
}
