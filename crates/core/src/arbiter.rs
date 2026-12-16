//! Decides what the user's own input means for a running task.
//!
//! The input monitor reports every key, button, scroll and pointer move it
//! sees. This module turns that stream into the two decisions that matter:
//! the user has taken over, or the user wants everything to stop. It is pure
//! so the timing rules can be tested without a keyboard.

use core::time::Duration;

use highdive_proto::Nanos;

/// One input event seen by the monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observed {
    /// The Escape key went down.
    EscapeDown,
    /// Any other key went down, or a modifier changed.
    KeyDown,
    /// A mouse button went down.
    ButtonDown,
    /// The wheel or trackpad scrolled.
    Scrolled,
    /// The pointer moved.
    PointerMoved,
}

/// What an observed input means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Nothing: the event was ours, or was too little pointer motion to count.
    Ignore,
    /// The user is using the machine: the running task must yield.
    Takeover,
    /// The user pressed Escape twice: stop everything.
    EmergencyStop,
}

/// Timing rules for [`InputArbiter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArbiterConfig {
    /// Two Escape presses within this long stop everything.
    pub double_escape_window: Duration,
    /// Pointer motion is a takeover after this many moves ...
    pub motion_threshold: u32,
    /// ... within this long. A single stray move, such as a bumped desk, is ignored.
    pub motion_window: Duration,
}

impl Default for ArbiterConfig {
    fn default() -> Self {
        Self {
            double_escape_window: Duration::from_secs(1),
            motion_threshold: 3,
            motion_window: Duration::from_millis(250),
        }
    }
}

/// Classifies the user's input as it arrives.
#[derive(Debug, Clone)]
pub struct InputArbiter {
    config: ArbiterConfig,
    last_escape: Option<Nanos>,
    motion_started: Option<Nanos>,
    motion_count: u32,
}

impl InputArbiter {
    /// An arbiter with the given timing rules.
    #[must_use]
    pub const fn new(config: ArbiterConfig) -> Self {
        Self {
            config,
            last_escape: None,
            motion_started: None,
            motion_count: 0,
        }
    }

    /// Classifies one input event.
    ///
    /// `synthetic` is true for events Highdive posted itself; those never
    /// count, otherwise the agent would interrupt its own typing.
    pub fn observe(&mut self, now: Nanos, observed: Observed, synthetic: bool) -> Decision {
        if synthetic {
            return Decision::Ignore;
        }
        match observed {
            Observed::EscapeDown => self.escape(now),
            Observed::KeyDown | Observed::ButtonDown | Observed::Scrolled => {
                self.last_escape = None;
                Decision::Takeover
            }
            Observed::PointerMoved => self.motion(now),
        }
    }

    fn escape(&mut self, now: Nanos) -> Decision {
        let within_window = self
            .last_escape
            .is_some_and(|previous| now.since(previous) <= self.config.double_escape_window);
        if within_window {
            self.last_escape = None;
            Decision::EmergencyStop
        } else {
            self.last_escape = Some(now);
            Decision::Takeover
        }
    }

    fn motion(&mut self, now: Nanos) -> Decision {
        let in_burst = self
            .motion_started
            .is_some_and(|started| now.since(started) <= self.config.motion_window);
        if in_burst {
            self.motion_count = self.motion_count.saturating_add(1);
        } else {
            self.motion_started = Some(now);
            self.motion_count = 1;
        }
        if self.motion_count >= self.config.motion_threshold {
            self.motion_started = None;
            self.motion_count = 0;
            Decision::Takeover
        } else {
            Decision::Ignore
        }
    }
}

impl Default for InputArbiter {
    fn default() -> Self {
        Self::new(ArbiterConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(millis: u64) -> Nanos {
        Nanos::from_millis(millis)
    }

    #[test]
    fn our_own_events_never_count() {
        let mut arbiter = InputArbiter::default();
        for observed in [
            Observed::EscapeDown,
            Observed::EscapeDown,
            Observed::KeyDown,
            Observed::ButtonDown,
            Observed::Scrolled,
            Observed::PointerMoved,
        ] {
            assert_eq!(arbiter.observe(at(0), observed, true), Decision::Ignore);
        }
    }

    #[test]
    fn keys_buttons_and_scrolling_are_an_immediate_takeover() {
        let mut arbiter = InputArbiter::default();
        assert_eq!(
            arbiter.observe(at(0), Observed::KeyDown, false),
            Decision::Takeover
        );
        assert_eq!(
            arbiter.observe(at(1), Observed::ButtonDown, false),
            Decision::Takeover
        );
        assert_eq!(
            arbiter.observe(at(2), Observed::Scrolled, false),
            Decision::Takeover
        );
    }

    #[test]
    fn escape_twice_within_the_window_is_an_emergency_stop() {
        let mut arbiter = InputArbiter::default();
        assert_eq!(
            arbiter.observe(at(0), Observed::EscapeDown, false),
            Decision::Takeover
        );
        assert_eq!(
            arbiter.observe(at(900), Observed::EscapeDown, false),
            Decision::EmergencyStop
        );
        // The pair is consumed: a third press starts a new pair.
        assert_eq!(
            arbiter.observe(at(950), Observed::EscapeDown, false),
            Decision::Takeover
        );
    }

    #[test]
    fn escape_twice_too_slowly_is_two_takeovers() {
        let mut arbiter = InputArbiter::default();
        assert_eq!(
            arbiter.observe(at(0), Observed::EscapeDown, false),
            Decision::Takeover
        );
        assert_eq!(
            arbiter.observe(at(1_001), Observed::EscapeDown, false),
            Decision::Takeover
        );
        assert_eq!(
            arbiter.observe(at(1_500), Observed::EscapeDown, false),
            Decision::EmergencyStop
        );
    }

    #[test]
    fn another_key_between_escapes_breaks_the_pair() {
        let mut arbiter = InputArbiter::default();
        assert_eq!(
            arbiter.observe(at(0), Observed::EscapeDown, false),
            Decision::Takeover
        );
        assert_eq!(
            arbiter.observe(at(100), Observed::KeyDown, false),
            Decision::Takeover
        );
        assert_eq!(
            arbiter.observe(at(200), Observed::EscapeDown, false),
            Decision::Takeover
        );
    }

    #[test]
    fn a_stray_pointer_move_is_ignored_but_a_burst_is_a_takeover() {
        let mut arbiter = InputArbiter::default();
        assert_eq!(
            arbiter.observe(at(0), Observed::PointerMoved, false),
            Decision::Ignore
        );
        // Outside the window: the count starts again.
        assert_eq!(
            arbiter.observe(at(400), Observed::PointerMoved, false),
            Decision::Ignore
        );
        assert_eq!(
            arbiter.observe(at(450), Observed::PointerMoved, false),
            Decision::Ignore
        );
        assert_eq!(
            arbiter.observe(at(500), Observed::PointerMoved, false),
            Decision::Takeover
        );
        // And once more after a takeover.
        assert_eq!(
            arbiter.observe(at(510), Observed::PointerMoved, false),
            Decision::Ignore
        );
    }
}
