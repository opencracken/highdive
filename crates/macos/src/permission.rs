//! Which of the permissions macOS gates are in place.
//!
//! These only ask. None of them shows a prompt, so they are safe to call at
//! any time, including from a health check.

use crate::sys;

/// Whether this process may read other applications' windows and act on them.
#[must_use]
pub fn accessibility_granted() -> bool {
    sys::AXIsProcessTrusted() != 0
}

/// Whether this process may observe the user's keyboard and mouse.
///
/// Accessibility permission includes it.
#[must_use]
pub fn input_monitoring_granted() -> bool {
    sys::CGPreflightListenEventAccess() || accessibility_granted()
}

/// Whether this process may post keyboard and mouse events to other applications.
#[must_use]
pub fn input_posting_granted() -> bool {
    sys::CGPreflightPostEventAccess()
}

/// Whether this process may capture the screen.
#[must_use]
pub fn screen_capture_granted() -> bool {
    sys::CGPreflightScreenCaptureAccess()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asking_never_blocks_and_is_consistent() {
        assert_eq!(accessibility_granted(), accessibility_granted());
        if accessibility_granted() {
            assert!(
                input_monitoring_granted(),
                "accessibility includes observing input"
            );
        }
        let _ = (input_posting_granted(), screen_capture_granted());
    }
}
