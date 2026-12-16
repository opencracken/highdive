//! Watches the user's own keyboard and mouse.
//!
//! The user's input always wins. This module is what notices it: a
//! listen-only event tap on a thread of its own. When the user takes over,
//! the kill switch is advanced right here, in the tap's callback, before
//! anything else is told. The executor consults that switch before every
//! event it posts, so nothing queued can fire after the user has touched the
//! machine, whatever the other threads are doing.
//!
//! The tap only listens. It cannot delay or alter the user's input.
//!
//! It fails closed. When the system switches the tap off, input may have
//! gone unseen, so a running task is treated as taken over; if the tap
//! cannot be switched back on, the session is stopped outright.

use core::{cell::Cell, cell::RefCell, ffi::c_void, fmt, time::Duration};
use std::{
    io,
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
    },
    thread::{self, JoinHandle},
};

use core_foundation::{
    base::TCFType,
    mach_port::CFMachPort,
    runloop::{CFRunLoop, kCFRunLoopCommonModes},
};
use core_foundation_sys::mach_port::{CFMachPortInvalidate, CFMachPortRef};
use highdive_core::{
    arbiter::{Decision, InputArbiter, Observed},
    kill::KillSwitch,
    platform::Clock,
};
use highdive_proto::{Epoch, InterruptCause};
use thiserror::Error;

use crate::{
    input::EVENT_TAG,
    permission,
    sys::{self, CGEventRef, event_field, event_type},
};

/// The virtual key code of Escape, from `Events.h`.
const ESCAPE_KEY_CODE: i64 = 0x35;

/// The event types the tap asks for, as a `CGEventMask`.
const EVENTS_OF_INTEREST: u64 = (1 << event_type::KEY_DOWN)
    | (1 << event_type::FLAGS_CHANGED)
    | (1 << event_type::LEFT_MOUSE_DOWN)
    | (1 << event_type::RIGHT_MOUSE_DOWN)
    | (1 << event_type::OTHER_MOUSE_DOWN)
    | (1 << event_type::SCROLL_WHEEL)
    | (1 << event_type::MOUSE_MOVED)
    | (1 << event_type::LEFT_MOUSE_DRAGGED)
    | (1 << event_type::RIGHT_MOUSE_DRAGGED)
    | (1 << event_type::OTHER_MOUSE_DRAGGED);

/// Why the input monitor could not start.
#[derive(Debug, Error)]
pub enum MonitorError {
    /// This process may not observe input.
    #[error(
        "permission to observe input is not granted; enable Input Monitoring or Accessibility for this application in System Settings > Privacy & Security"
    )]
    NotPermitted,
    /// The system would not create the event tap.
    #[error("the system refused to create an input tap")]
    TapUnavailable,
    /// The monitor's thread could not be started.
    #[error("the input monitor thread could not be started: {0}")]
    Thread(#[from] io::Error),
}

/// Called with the kill switch's new generation each time the user interrupts.
pub type OnInterrupt = Box<dyn Fn(Epoch, InterruptCause) + Send>;

/// A running input monitor. Dropping it stops the tap and its thread.
pub struct InputMonitor {
    run_loop: CFRunLoop,
    thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for InputMonitor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputMonitor").finish_non_exhaustive()
    }
}

impl InputMonitor {
    /// Starts watching.
    ///
    /// Escape pressed twice advances `switch` whether or not a task is
    /// running; a held Escape repeating is not a second press. Any other
    /// input does so only while `armed` is set, which is while a task is
    /// running: at other times the user typing is just the user typing.
    /// After advancing the switch, `on_interrupt` is called on the monitor's
    /// thread; it must return quickly, because the system disables a tap
    /// whose callback is slow.
    ///
    /// While another application has secure keyboard entry on, the tap
    /// receives no keys at all; the hands refuse to act then, for that reason.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::NotPermitted`] without the permission to
    /// observe input. It never prompts for it.
    pub fn start(
        switch: Arc<KillSwitch>,
        armed: Arc<AtomicBool>,
        clock: Arc<dyn Clock>,
        on_interrupt: OnInterrupt,
    ) -> Result<Self, MonitorError> {
        if !permission::input_monitoring_granted() {
            return Err(MonitorError::NotPermitted);
        }
        let (ready, started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("highdive-input-monitor".to_owned())
            .spawn(move || {
                let watcher = Watcher {
                    arbiter: RefCell::new(InputArbiter::default()),
                    switch,
                    armed,
                    clock,
                    on_interrupt,
                    port: Cell::new(core::ptr::null_mut()),
                };
                watch(&watcher, &ready);
            })?;
        match started.recv() {
            Ok(Ok(run_loop)) => Ok(Self {
                run_loop,
                thread: Some(thread),
            }),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(MonitorError::TapUnavailable),
        }
    }
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Stopping a run loop that has not begun to run does nothing, so the
        // request is repeated until the thread has really finished.
        while !thread.is_finished() {
            self.run_loop.stop();
            thread::park_timeout(Duration::from_millis(1));
        }
        if thread.join().is_err() {
            // The monitor thread panicked. It is gone either way, and a
            // destructor has no one to report to.
        }
    }
}

/// What the tap's callback needs. Lives on the monitor's thread only.
struct Watcher {
    arbiter: RefCell<InputArbiter>,
    switch: Arc<KillSwitch>,
    armed: Arc<AtomicBool>,
    clock: Arc<dyn Clock>,
    on_interrupt: OnInterrupt,
    /// The tap itself, so that it can be switched back on.
    port: Cell<CFMachPortRef>,
}

impl Watcher {
    fn on_event(&self, kind: u32, event: CGEventRef) {
        if matches!(
            kind,
            event_type::TAP_DISABLED_BY_TIMEOUT | event_type::TAP_DISABLED_BY_USER_INPUT
        ) {
            if let Some(cause) = when_disabled(self.armed.load(Ordering::SeqCst)) {
                self.interrupt(cause);
            }
            let enabled = self.enable(true);
            if let Some(cause) = after_enabling(enabled) {
                self.interrupt(cause);
            }
            return;
        }
        // SAFETY: `event` is the live event the system handed to the callback.
        let key_code =
            unsafe { sys::CGEventGetIntegerValueField(event, event_field::KEYBOARD_KEYCODE) };
        let repeat = kind == event_type::KEY_DOWN && {
            // SAFETY: as above.
            let repeat = unsafe {
                sys::CGEventGetIntegerValueField(event, event_field::KEYBOARD_AUTOREPEAT)
            };
            repeat != 0
        };
        let Some(observed) = observed(kind, key_code, repeat) else {
            return;
        };
        // SAFETY: as above.
        let tag = unsafe { sys::CGEventGetIntegerValueField(event, event_field::SOURCE_USER_DATA) };

        let decision = match self.arbiter.try_borrow_mut() {
            Ok(mut arbiter) => arbiter.observe(self.clock.now(), observed, tag == EVENT_TAG),
            Err(_) => return,
        };
        let cause = match decision {
            Decision::Ignore => return,
            Decision::Takeover if !self.armed.load(Ordering::SeqCst) => return,
            Decision::Takeover => InterruptCause::UserInput,
            Decision::EmergencyStop => InterruptCause::EmergencyStop,
        };
        self.interrupt(cause);
    }

    /// Advances the kill switch, then says why.
    fn interrupt(&self, cause: InterruptCause) {
        let epoch = self.switch.trip();
        (self.on_interrupt)(epoch, cause);
    }

    /// Switches the tap on or off. Returns whether it is on afterwards.
    fn enable(&self, enabled: bool) -> bool {
        let port = self.port.get();
        if port.is_null() {
            return false;
        }
        // SAFETY: a non-null `port` is the live tap this thread created.
        unsafe { sys::CGEventTapEnable(port, enabled) };
        // SAFETY: as above.
        unsafe { sys::CGEventTapIsEnabled(port) }
    }
}

/// What to do when the system has switched the tap off.
///
/// Input arrived while it was off and was never seen, so while a task is
/// running that counts as the user taking over.
const fn when_disabled(armed: bool) -> Option<InterruptCause> {
    if armed {
        Some(InterruptCause::UserInput)
    } else {
        None
    }
}

/// What to do once the tap has been switched back on, or failed to be.
///
/// A tap that stays off can no longer notice the user taking over, so the
/// session is stopped outright, as if Escape had been pressed twice.
const fn after_enabling(enabled: bool) -> Option<InterruptCause> {
    if enabled {
        None
    } else {
        Some(InterruptCause::EmergencyStop)
    }
}

/// What an event of this type means, or `None` for what the monitor ignores.
///
/// A held Escape repeats. The repeats are ignored: the first press already
/// counted, and a repeat must never be the second press of the emergency
/// stop, nor break off a pair the user is in the middle of pressing.
fn observed(kind: u32, key_code: i64, repeat: bool) -> Option<Observed> {
    match kind {
        event_type::KEY_DOWN if key_code == ESCAPE_KEY_CODE => {
            (!repeat).then_some(Observed::EscapeDown)
        }
        event_type::KEY_DOWN | event_type::FLAGS_CHANGED => Some(Observed::KeyDown),
        event_type::LEFT_MOUSE_DOWN
        | event_type::RIGHT_MOUSE_DOWN
        | event_type::OTHER_MOUSE_DOWN => Some(Observed::ButtonDown),
        event_type::SCROLL_WHEEL => Some(Observed::Scrolled),
        event_type::MOUSE_MOVED
        | event_type::LEFT_MOUSE_DRAGGED
        | event_type::RIGHT_MOUSE_DRAGGED
        | event_type::OTHER_MOUSE_DRAGGED => Some(Observed::PointerMoved),
        _ => None,
    }
}

/// The tap's callback.
unsafe extern "C" fn on_tap(
    _proxy: *mut c_void,
    kind: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    // SAFETY: `user_info` is the `Watcher` given to `CGEventTapCreate`. The
    // thread that owns it keeps it alive until the tap has been invalidated,
    // and the system calls back only on that thread.
    let watcher = unsafe { &*user_info.cast::<Watcher>() };
    // A panic must not unwind into the system's run loop. If the handler
    // panics the event is simply not acted on.
    if panic::catch_unwind(AssertUnwindSafe(|| watcher.on_event(kind, event))).is_err() {
        return event;
    }
    event
}

/// Runs the tap on the calling thread until its run loop is stopped.
fn watch(watcher: &Watcher, ready: &Sender<Result<CFRunLoop, MonitorError>>) {
    let user_info = ptr_of(watcher);
    // SAFETY: `on_tap` has the signature the system expects, and `user_info`
    // points at `watcher`, which outlives the tap: the tap is invalidated at
    // the end of this function, while `watcher` is still borrowed.
    let port = unsafe {
        sys::CGEventTapCreate(
            sys::SESSION_EVENT_TAP,
            sys::HEAD_INSERT_EVENT_TAP,
            sys::TAP_OPTION_LISTEN_ONLY,
            EVENTS_OF_INTEREST,
            on_tap,
            user_info,
        )
    };
    if port.is_null() {
        report(ready, Err(MonitorError::TapUnavailable));
        return;
    }
    // SAFETY: `port` is non-null and was just created for this call, which owns it.
    let port = unsafe { CFMachPort::wrap_under_create_rule(port) };
    let Ok(source) = port.create_runloop_source(0) else {
        report(ready, Err(MonitorError::TapUnavailable));
        return;
    };
    watcher.port.set(port.as_concrete_TypeRef());

    let run_loop = CFRunLoop::get_current();
    // SAFETY: the constant is initialised by the system before any code of
    // ours runs and is never written to.
    let modes = unsafe { kCFRunLoopCommonModes };
    run_loop.add_source(&source, modes);
    if !watcher.enable(true) {
        watcher.port.set(core::ptr::null_mut());
        run_loop.remove_source(&source, modes);
        // SAFETY: `port` is the live tap; invalidating it stops all callbacks
        // before `watcher` can go away.
        unsafe { CFMachPortInvalidate(port.as_concrete_TypeRef()) };
        report(ready, Err(MonitorError::TapUnavailable));
        return;
    }

    if report(ready, Ok(run_loop.clone())) {
        CFRunLoop::run_current();
    }

    let _ = watcher.enable(false);
    watcher.port.set(core::ptr::null_mut());
    run_loop.remove_source(&source, modes);
    // SAFETY: `port` is the live tap; invalidating it stops all callbacks
    // before `watcher` can go away.
    unsafe { CFMachPortInvalidate(port.as_concrete_TypeRef()) };
}

/// Tells the starter how it went. Returns whether anyone was still listening.
fn report(
    ready: &Sender<Result<CFRunLoop, MonitorError>>,
    outcome: Result<CFRunLoop, MonitorError>,
) -> bool {
    ready.send(outcome).is_ok()
}

fn ptr_of(watcher: &Watcher) -> *mut c_void {
    core::ptr::from_ref(watcher).cast_mut().cast()
}

#[cfg(test)]
mod tests {
    use highdive_proto::Nanos;

    use super::*;

    #[test]
    fn event_types_map_to_what_the_user_did() {
        let cases = [
            (
                event_type::KEY_DOWN,
                ESCAPE_KEY_CODE,
                Some(Observed::EscapeDown),
            ),
            (event_type::KEY_DOWN, 0x00, Some(Observed::KeyDown)),
            (event_type::FLAGS_CHANGED, 0x38, Some(Observed::KeyDown)),
            (event_type::LEFT_MOUSE_DOWN, 0, Some(Observed::ButtonDown)),
            (event_type::RIGHT_MOUSE_DOWN, 0, Some(Observed::ButtonDown)),
            (event_type::OTHER_MOUSE_DOWN, 0, Some(Observed::ButtonDown)),
            (event_type::SCROLL_WHEEL, 0, Some(Observed::Scrolled)),
            (event_type::MOUSE_MOVED, 0, Some(Observed::PointerMoved)),
            (
                event_type::LEFT_MOUSE_DRAGGED,
                0,
                Some(Observed::PointerMoved),
            ),
            (event_type::LEFT_MOUSE_UP, 0, None),
            (11, 0, None),
        ];
        for (kind, key_code, expected) in cases {
            assert_eq!(
                observed(kind, key_code, false),
                expected,
                "event type {kind}"
            );
        }
    }

    #[test]
    fn a_held_escape_repeating_is_not_a_second_press() {
        assert_eq!(observed(event_type::KEY_DOWN, ESCAPE_KEY_CODE, true), None);
        assert_eq!(
            observed(event_type::KEY_DOWN, 0x00, true),
            Some(Observed::KeyDown),
            "another key repeating is still the user at the keyboard"
        );
        assert_eq!(
            observed(event_type::KEY_DOWN, ESCAPE_KEY_CODE, false),
            Some(Observed::EscapeDown)
        );

        let mut arbiter = InputArbiter::default();
        let ms = Nanos::from_millis;
        let mut decide = |at, repeat| {
            observed(event_type::KEY_DOWN, ESCAPE_KEY_CODE, repeat)
                .map(|observed| arbiter.observe(ms(at), observed, false))
        };
        let held = [decide(0, false), decide(500, true), decide(533, true)];
        assert!(
            !held.contains(&Some(Decision::EmergencyStop)),
            "holding Escape is not pressing it twice: {held:?}"
        );
        assert_eq!(
            decide(700, false),
            Some(Decision::EmergencyStop),
            "a second real press still completes the pair"
        );
    }

    #[test]
    fn a_tap_switched_off_while_a_task_runs_counts_as_a_takeover() {
        assert_eq!(when_disabled(true), Some(InterruptCause::UserInput));
        assert_eq!(when_disabled(false), None, "nothing to interrupt");
    }

    #[test]
    fn a_tap_that_cannot_be_switched_back_on_stops_the_session() {
        assert_eq!(after_enabling(false), Some(InterruptCause::EmergencyStop));
        assert_eq!(after_enabling(true), None);
    }

    #[test]
    fn the_tap_asks_only_for_the_event_types_it_understands() {
        for kind in 0..64_u32 {
            let asked = EVENTS_OF_INTEREST & (1 << kind) != 0;
            assert_eq!(
                asked,
                observed(kind, 0, false).is_some(),
                "event type {kind}"
            );
        }
    }

    #[test]
    fn starting_without_permission_is_refused_without_a_prompt() {
        if permission::input_monitoring_granted() {
            return;
        }
        let result = InputMonitor::start(
            Arc::new(KillSwitch::new()),
            Arc::new(AtomicBool::new(false)),
            Arc::new(highdive_core::platform::ManualClock::default()),
            Box::new(|_, _| {}),
        );
        assert!(matches!(result, Err(MonitorError::NotPermitted)));
    }

    #[test]
    #[ignore = "needs Input Monitoring or Accessibility permission"]
    fn a_monitor_starts_and_stops_cleanly() {
        let monitor = InputMonitor::start(
            Arc::new(KillSwitch::new()),
            Arc::new(AtomicBool::new(false)),
            Arc::new(highdive_core::platform::ManualClock::default()),
            Box::new(|_, _| {}),
        )
        .unwrap();
        drop(monitor);
    }
}
