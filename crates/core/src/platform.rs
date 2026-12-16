//! The seams between pure logic and a platform layer.

use alloc::string::String;
use core::{
    fmt,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use highdive_proto::{Action, Epoch, Nanos, Outcome, Snapshot};

/// The session's monotonic clock.
///
/// Nothing outside the runtime reads the operating system's clock directly:
/// code that needs the time is handed one of these. Tests hand in a clock
/// they control, and a replay hands in the recorded times.
pub trait Clock: fmt::Debug + Send + Sync {
    /// Time elapsed since the session clock started.
    fn now(&self) -> Nanos;
}

/// A clock that only moves when it is told to.
///
/// Used by tests, and by replay to feed a session the times it recorded.
#[derive(Debug, Default)]
pub struct ManualClock {
    nanos: AtomicU64,
}

impl ManualClock {
    /// A clock stopped at `start`.
    #[must_use]
    pub const fn new(start: Nanos) -> Self {
        Self {
            nanos: AtomicU64::new(start.0),
        }
    }

    /// Moves the clock to `time`.
    pub fn set(&self, time: Nanos) {
        self.nanos.store(time.0, Ordering::SeqCst);
    }

    /// Moves the clock forward by `delta`.
    pub fn advance(&self, delta: Duration) {
        self.set(self.now().after(delta));
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Nanos {
        Nanos(self.nanos.load(Ordering::SeqCst))
    }
}

/// Carries out actions on the user's machine.
///
/// A platform layer implements this once per operating system. Tests
/// implement it with a recorder.
pub trait Hands {
    /// Carries out one action.
    ///
    /// Implementations must compare the kill switch with `epoch` immediately
    /// before every operating-system call, and return [`Outcome::Cancelled`]
    /// without acting once the switch has advanced. An action that is not
    /// meant for the hands (`say`, `ask`, `look`, `done`) is a failure, not a
    /// no-op.
    fn execute(&mut self, epoch: Epoch, action: &Action) -> Outcome;

    /// Reads what is on screen.
    ///
    /// Element numbers in the actions that follow refer to the newest
    /// reading, so a planner must be shown this one before it is asked to act.
    ///
    /// # Errors
    ///
    /// Returns a message for the planner when the screen cannot be read, for
    /// example because permission to read it has not been granted.
    fn observe(&mut self) -> Result<Snapshot, String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_clock_moves_only_when_told() {
        let clock = ManualClock::new(Nanos::from_millis(5));
        assert_eq!(clock.now(), Nanos::from_millis(5));
        clock.advance(Duration::from_millis(20));
        assert_eq!(clock.now(), Nanos::from_millis(25));
        clock.set(Nanos::ZERO);
        assert_eq!(clock.now(), Nanos::ZERO);
    }
}
