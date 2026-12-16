//! How urgently macOS schedules a thread.
//!
//! macOS sorts threads by quality-of-service class. One left at the default
//! can be put on an efficiency core behind background work, which is the
//! wrong place for a thread that someone is waiting on as they speak.

use thiserror::Error;

/// Why a thread's scheduling class could not be raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PriorityError {
    /// The system refused, with this `errno` value. It refuses threads that
    /// have opted out of quality-of-service classes by setting a scheduling
    /// policy directly.
    #[error(
        "macOS refused to mark this thread as interactive (error {errno}); it keeps running at its usual priority, which needs no action"
    )]
    Refused {
        /// The error number the system returned.
        errno: i32,
    },
}

/// Marks the calling thread as work the user is waiting on, so macOS runs
/// it promptly and on a performance core when it can.
///
/// # Errors
///
/// Returns [`PriorityError::Refused`] if the system declines. The thread
/// then runs as before.
pub fn make_current_thread_interactive() -> Result<(), PriorityError> {
    // SAFETY: the function only changes the calling thread's own scheduling
    // class, takes its arguments by value, and the class is one the header
    // lists as valid, with the relative priority zero that it allows.
    let status = unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0)
    };
    if status == 0 {
        Ok(())
    } else {
        Err(PriorityError::Refused { errno: status })
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    /// The calling thread's scheduling class, as the system reports it.
    fn current_class() -> libc::qos_class_t {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut relative = 0;
        // SAFETY: `pthread_self` always names a live thread: the caller.
        let this = unsafe { libc::pthread_self() };
        // SAFETY: `this` is the calling thread, which is alive for the whole
        // call, and both out-pointers refer to locals that outlive it.
        let status =
            unsafe { libc::pthread_get_qos_class_np(this, &raw mut class, &raw mut relative) };
        assert_eq!(status, 0, "the class could not be read");
        class
    }

    #[test]
    fn a_thread_marked_interactive_is_reported_as_interactive() {
        let interactive = libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE as u32;
        let (before, after) = thread::spawn(|| {
            let before = current_class();
            make_current_thread_interactive().unwrap();
            (before, current_class())
        })
        .join()
        .unwrap();
        assert_ne!(before as u32, interactive, "a new thread starts out lower");
        assert_eq!(after as u32, interactive);
    }
}
