//! Device tiers: what optional local work a machine can afford.
//!
//! The cloud path runs the same everywhere. Tiers only decide how much
//! *optional* on-device work is switched on, and they are chosen from what is
//! measured at start-up, not from the name of the chip: unified memory is
//! what limits local models, so an older machine with more memory outranks a
//! newer one with less.

/// Facts about the machine, reported by the platform layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceProfile {
    /// Installed memory, in bytes.
    pub memory_bytes: u64,
    /// Number of performance cores.
    pub performance_cores: u32,
    /// Number of efficiency cores.
    pub efficiency_cores: u32,
}

/// How much optional local work a machine is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// Under 12 GiB: no local reasoning model, the smallest speech model.
    Lean,
    /// 12 GiB up to 28 GiB: a mid-size speech model and a low-rate screen stream.
    Standard,
    /// 28 GiB and above: large speech model, local vision model allowed.
    Pro,
}

/// Limits that follow from a [`Tier`].
///
/// These numbers are starting points to be tuned against measurements, not
/// facts about hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budgets {
    /// Largest speech model worth loading, in megabytes of weights.
    pub speech_model_megabytes: u32,
    /// Screen frames per second while a task needs pixels. Zero means single
    /// frames on demand only.
    pub capture_frames_per_second: u32,
    /// Whether a local vision model may be loaded.
    pub local_vision: bool,
}

impl Tier {
    const GIBIBYTE: u64 = 1 << 30;

    /// The tier for a machine.
    #[must_use]
    pub const fn for_device(profile: DeviceProfile) -> Self {
        if profile.memory_bytes < 12 * Self::GIBIBYTE {
            Self::Lean
        } else if profile.memory_bytes < 28 * Self::GIBIBYTE {
            Self::Standard
        } else {
            Self::Pro
        }
    }

    /// The limits for this tier.
    #[must_use]
    pub const fn budgets(self) -> Budgets {
        match self {
            Self::Lean => Budgets {
                speech_model_megabytes: 250,
                capture_frames_per_second: 0,
                local_vision: false,
            },
            Self::Standard => Budgets {
                speech_model_megabytes: 500,
                capture_frames_per_second: 2,
                local_vision: false,
            },
            Self::Pro => Budgets {
                speech_model_megabytes: 2_000,
                capture_frames_per_second: 5,
                local_vision: true,
            },
        }
    }

    /// The tier's name, for display.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Lean => "lean",
            Self::Standard => "standard",
            Self::Pro => "pro",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn machine(gibibytes: u64) -> DeviceProfile {
        DeviceProfile {
            memory_bytes: gibibytes * Tier::GIBIBYTE,
            performance_cores: 4,
            efficiency_cores: 4,
        }
    }

    #[test]
    fn memory_decides_the_tier() {
        assert_eq!(Tier::for_device(machine(8)), Tier::Lean);
        assert_eq!(Tier::for_device(machine(16)), Tier::Standard);
        assert_eq!(Tier::for_device(machine(24)), Tier::Standard);
        assert_eq!(Tier::for_device(machine(32)), Tier::Pro);
        assert_eq!(Tier::for_device(machine(128)), Tier::Pro);
    }

    #[test]
    fn budgets_never_shrink_as_the_tier_rises() {
        let tiers = [Tier::Lean, Tier::Standard, Tier::Pro];
        for pair in tiers.windows(2) {
            let (lower, higher) = (pair[0].budgets(), pair[1].budgets());
            assert!(lower.speech_model_megabytes <= higher.speech_model_megabytes);
            assert!(lower.capture_frames_per_second <= higher.capture_frames_per_second);
            assert!(!lower.local_vision || higher.local_vision);
        }
    }

    #[test]
    fn the_lean_tier_never_loads_a_vision_model() {
        assert!(!Tier::Lean.budgets().local_vision);
        assert_eq!(Tier::Lean.budgets().capture_frames_per_second, 0);
    }
}
