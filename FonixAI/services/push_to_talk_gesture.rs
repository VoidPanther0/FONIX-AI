// Port of FONIX-GEN1/Fonix/services/push-to-talk-gesture.js.
// Turns the auto-repeat of a Windows hotkey into press / hold / release / tap.
// Timers are caller-driven here: `hotkey(now)` and `tick(now)` return the events
// instead of scheduling setTimeout callbacks.

/// The first repeat arriving later than the delay plus this margin is a tap.
pub const FIRST_REPEAT_MARGIN_MS: u64 = 220;
const RELEASE_MIN_MS: u64 = 120;
const RELEASE_MAX_MS: u64 = 600;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GestureState {
    Idle,
    Pressed,
    Held,
}

pub struct PttGesture {
    delay_ms: f64,
    interval_ms: f64,
    state: GestureState,
    first_deadline_ms: Option<u64>,
    release_deadline_ms: Option<u64>,
}

impl Default for PttGesture {
    fn default() -> Self {
        Self::new()
    }
}

impl PttGesture {
    pub fn new() -> Self {
        Self { delay_ms: 500.0, interval_ms: 33.0, state: GestureState::Idle, first_deadline_ms: None, release_deadline_ms: None }
    }

    pub fn state(&self) -> GestureState {
        self.state
    }

    /// Windows' keyboard setting, from the helper's "ready" message.
    pub fn set_timing(&mut self, delay_ms: f64, interval_ms: f64) {
        if delay_ms.is_finite() && (100.0..=2000.0).contains(&delay_ms) {
            self.delay_ms = delay_ms;
        }
        if interval_ms.is_finite() && (10.0..=500.0).contains(&interval_ms) {
            self.interval_ms = interval_ms;
        }
    }

    pub fn release_gap_ms(&self) -> u64 {
        RELEASE_MIN_MS.max(RELEASE_MAX_MS.min((self.interval_ms * 2.5 + 60.0).round() as u64))
    }

    /// One WM_HOTKEY arrived at `now_ms`. Returns the events it produced.
    pub fn hotkey(&mut self, now_ms: u64) -> Vec<&'static str> {
        let mut events = Vec::new();
        if self.state == GestureState::Idle {
            self.state = GestureState::Pressed;
            events.push("press");
            self.clear();
            let wait = (self.delay_ms + FIRST_REPEAT_MARGIN_MS as f64).round() as u64;
            self.first_deadline_ms = Some(now_ms.saturating_add(wait));
            return events;
        }
        if self.state == GestureState::Pressed {
            self.state = GestureState::Held;
            self.first_deadline_ms = None;
            events.push("hold");
        }
        self.release_deadline_ms = Some(now_ms.saturating_add(self.release_gap_ms()));
        events
    }

    /// Forget everything (helper stopped, shortcut changed, locked). A held key
    /// counts as released.
    pub fn reset(&mut self) -> Vec<&'static str> {
        let was = self.state;
        self.clear();
        self.state = GestureState::Idle;
        if was == GestureState::Held || was == GestureState::Pressed {
            vec!["release"]
        } else {
            Vec::new()
        }
    }

    /// Fire the timers that are due at `now_ms`. Call it on every timer wake-up.
    pub fn tick(&mut self, now_ms: u64) -> Vec<&'static str> {
        let mut events = Vec::new();
        if let Some(deadline) = self.first_deadline_ms {
            if now_ms >= deadline {
                self.first_deadline_ms = None;
                if self.state == GestureState::Pressed {
                    self.state = GestureState::Idle;
                    events.push("tap");
                }
            }
        }
        if let Some(deadline) = self.release_deadline_ms {
            if now_ms >= deadline {
                self.release_deadline_ms = None;
                if self.state == GestureState::Held {
                    self.state = GestureState::Idle;
                    events.push("release");
                }
            }
        }
        events
    }

    /// When the next timer should fire, if any.
    pub fn next_deadline(&self) -> Option<u64> {
        match (self.first_deadline_ms, self.release_deadline_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn clear(&mut self) {
        self.first_deadline_ms = None;
        self.release_deadline_ms = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_press_without_repeat_is_a_tap() {
        let mut g = PttGesture::new();
        g.set_timing(500.0, 33.0);
        assert_eq!(g.hotkey(1000), vec!["press"]);
        assert_eq!(g.tick(1000 + 500 + FIRST_REPEAT_MARGIN_MS - 1), Vec::<&str>::new());
        assert_eq!(g.tick(1000 + 500 + FIRST_REPEAT_MARGIN_MS), vec!["tap"]);
        assert_eq!(g.state(), GestureState::Idle);
    }

    #[test]
    fn repeats_mean_hold_then_release() {
        let mut g = PttGesture::new();
        g.set_timing(500.0, 33.0);
        assert_eq!(g.hotkey(0), vec!["press"]);
        assert_eq!(g.hotkey(500), vec!["hold"]);
        let gap = g.release_gap_ms();
        assert_eq!(g.hotkey(533), Vec::<&str>::new());
        assert_eq!(g.tick(533 + gap - 1), Vec::<&str>::new());
        assert_eq!(g.tick(533 + gap), vec!["release"]);
    }

    #[test]
    fn reset_reports_a_release_while_pressed() {
        let mut g = PttGesture::new();
        g.hotkey(0);
        assert_eq!(g.reset(), vec!["release"]);
        assert!(g.reset().is_empty());
    }

    #[test]
    fn timing_is_clamped_to_sane_values() {
        let mut g = PttGesture::new();
        g.set_timing(5.0, 1000.0);
        // Rejected: the defaults stay.
        assert_eq!(g.release_gap_ms(), 120.max(600.min((33.0f64 * 2.5 + 60.0).round() as u64)));
        g.set_timing(400.0, 100.0);
        assert_eq!(g.release_gap_ms(), 310);
    }
}
