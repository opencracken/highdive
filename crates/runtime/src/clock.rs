//! The one place that reads the operating system's clock.

use std::time::Instant;

use highdive_core::platform::Clock;
use highdive_proto::Nanos;

/// The session clock: monotonic, starting at zero when it is created.
///
/// Reading `Instant::now` anywhere else in the workspace is a lint error.
/// Everything that needs the time is handed a [`Clock`], which is what lets a
/// test or a replay substitute its own.
#[derive(Debug, Clone, Copy)]
pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    /// Starts the clock at zero.
    #[must_use]
    pub fn start() -> Self {
        #[expect(
            clippy::disallowed_methods,
            reason = "the single sanctioned read of the system clock; all other code takes a `Clock`"
        )]
        let origin = Instant::now();
        Self { origin }
    }
}

impl Clock for MonotonicClock {
    fn now(&self) -> Nanos {
        Nanos(u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_near_zero_and_never_goes_backwards() {
        let clock = MonotonicClock::start();
        let first = clock.now();
        let second = clock.now();
        assert!(
            first.as_millis() < 1_000,
            "a fresh clock reads close to zero"
        );
        assert!(second >= first);
    }
}
