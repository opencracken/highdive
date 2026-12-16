//! The kill switch: one counter everything that can act must consult.

use core::sync::atomic::{AtomicU64, Ordering};

use highdive_proto::Epoch;

/// A generation counter shared by the input monitor, the executor and the
/// runtime.
///
/// The input monitor advances it the instant the user touches the mouse or
/// keyboard, without waiting on any other thread. The executor compares it
/// with the epoch stamped on each action immediately before every
/// operating-system call. An action dispatched before a takeover therefore
/// cannot fire after it, however the threads interleave.
#[derive(Debug, Default)]
pub struct KillSwitch {
    generation: AtomicU64,
}

impl KillSwitch {
    /// A switch at generation zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
        }
    }

    /// The current generation.
    #[must_use]
    pub fn current(&self) -> Epoch {
        Epoch(self.generation.load(Ordering::SeqCst))
    }

    /// Advances the generation, invalidating every action stamped before now.
    /// Returns the new generation.
    pub fn trip(&self) -> Epoch {
        Epoch(
            self.generation
                .fetch_add(1, Ordering::SeqCst)
                .wrapping_add(1),
        )
    }

    /// Whether an action stamped with `epoch` may still run.
    #[must_use]
    pub fn permits(&self, epoch: Epoch) -> bool {
        self.current() == epoch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tripping_invalidates_earlier_epochs() {
        let switch = KillSwitch::new();
        let before = switch.current();
        assert!(switch.permits(before));

        let after = switch.trip();
        assert_eq!(after, Epoch(1));
        assert!(!switch.permits(before));
        assert!(switch.permits(after));
    }

    #[test]
    fn concurrent_trips_are_all_counted() {
        let switch = KillSwitch::new();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..1_000 {
                        switch.trip();
                    }
                });
            }
        });
        assert_eq!(switch.current(), Epoch(4_000));
    }
}
