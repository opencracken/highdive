//! Session-relative monotonic time.

use core::time::Duration;

use serde::{Deserialize, Serialize};

/// Nanoseconds elapsed on the session's monotonic clock.
///
/// Every timestamp in a trace is a `Nanos`. Core logic never reads a clock:
/// time arrives as data alongside each event, which is what lets a recorded
/// session replay exactly.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Nanos(pub u64);

impl Nanos {
    /// The clock's origin.
    pub const ZERO: Self = Self(0);

    /// Builds a timestamp from whole milliseconds, saturating on overflow.
    #[must_use]
    pub const fn from_millis(millis: u64) -> Self {
        Self(millis.saturating_mul(1_000_000))
    }

    /// Whole milliseconds since the clock's origin.
    #[must_use]
    pub const fn as_millis(self) -> u64 {
        self.0 / 1_000_000
    }

    /// Time elapsed since `earlier`, or zero if `earlier` is not in the past.
    #[must_use]
    pub const fn since(self, earlier: Self) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }

    /// This timestamp moved forward by `delta`, saturating at the maximum.
    #[must_use]
    pub fn after(self, delta: Duration) -> Self {
        let nanos = u64::try_from(delta.as_nanos()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(nanos))
    }

    /// This timestamp moved back by `delta`, saturating at the clock's origin.
    #[must_use]
    pub fn before(self, delta: Duration) -> Self {
        let nanos = u64::try_from(delta.as_nanos()).unwrap_or(u64::MAX);
        Self(self.0.saturating_sub(nanos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millis_round_trip() {
        assert_eq!(Nanos::from_millis(1_500).as_millis(), 1_500);
        assert_eq!(Nanos::from_millis(u64::MAX), Nanos(u64::MAX));
    }

    #[test]
    fn since_saturates_instead_of_wrapping() {
        let early = Nanos::from_millis(10);
        let late = Nanos::from_millis(25);
        assert_eq!(late.since(early), Duration::from_millis(15));
        assert_eq!(early.since(late), Duration::ZERO);
    }

    #[test]
    fn after_saturates() {
        assert_eq!(
            Nanos::ZERO.after(Duration::from_millis(2)),
            Nanos::from_millis(2)
        );
        assert_eq!(
            Nanos(u64::MAX).after(Duration::from_secs(1)),
            Nanos(u64::MAX)
        );
        assert_eq!(Nanos::ZERO.after(Duration::MAX), Nanos(u64::MAX));
    }

    #[test]
    fn before_saturates_at_the_origin() {
        assert_eq!(
            Nanos::from_millis(10).before(Duration::from_millis(4)),
            Nanos::from_millis(6)
        );
        assert_eq!(
            Nanos::from_millis(10).before(Duration::from_secs(1)),
            Nanos::ZERO
        );
    }
}
