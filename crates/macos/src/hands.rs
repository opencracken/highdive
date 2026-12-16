//! The hands: carrying out one action on this Mac.
//!
//! An element named by number is acted on through the accessibility API,
//! which moves nothing on screen. A click goes through the pointer. Either
//! way the kill switch is consulted first, and again immediately before
//! every call that acts, after any read that came before it.

use core::time::Duration;
use std::{process::Command, sync::Arc, thread};

use highdive_core::{
    kill::KillSwitch,
    platform::{Clock, Hands},
};
use highdive_proto::{Action, Epoch, Outcome, Point, Snapshot, Target};

use crate::{
    ax::{Accessibility, AxError, SnapshotOptions, Subject},
    input::{self, Gate, InputError, Synthesizer},
};

/// Longest a wait sleeps before looking at the kill switch again.
const WAIT_SLICE: Duration = Duration::from_millis(10);

/// Why nothing is done while another application has secure keyboard entry on.
const SECURE_INPUT: &str = "another application has secure keyboard entry on (a password field has focus, or a terminal's Secure Keyboard Entry is enabled), so Highdive could not notice you pressing a key to stop it; finish or close the password prompt, then ask again";

/// Why an action did not happen.
enum Failure {
    /// The kill switch advanced.
    Cancelled,
    /// Something went wrong; the message is for the planner.
    Failed(String),
}

impl From<AxError> for Failure {
    fn from(error: AxError) -> Self {
        match error {
            AxError::Cancelled => Self::Cancelled,
            other @ (AxError::NotTrusted
            | AxError::NoFocusedApplication
            | AxError::NoWindow
            | AxError::NotResponding
            | AxError::NoSnapshot
            | AxError::UnknownElement(_)
            | AxError::StaleElement(_)
            | AxError::NotVisible(_)
            | AxError::Unsupported { .. }
            | AxError::Api { .. }) => Self::Failed(other.to_string()),
        }
    }
}

impl From<InputError> for Failure {
    fn from(error: InputError) -> Self {
        match error {
            InputError::Cancelled => Self::Cancelled,
            other @ (InputError::SourceUnavailable
            | InputError::EventUnavailable
            | InputError::NoKeyFor(_)
            | InputError::NoSuchFunctionKey(_)
            | InputError::NotMainThread) => Self::Failed(other.to_string()),
        }
    }
}

/// Carries out actions on this Mac.
#[derive(Debug)]
pub struct MacHands {
    accessibility: Accessibility,
    synthesizer: Synthesizer,
    switch: Arc<KillSwitch>,
    clock: Arc<dyn Clock>,
}

impl MacHands {
    /// Prepares to act.
    ///
    /// Call this on the main thread, for the reason given on
    /// [`Synthesizer::new`], and keep the hands on that thread.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::NotMainThread`] on any other thread, and an
    /// error if the system will not create an input event source.
    pub fn new(switch: Arc<KillSwitch>, clock: Arc<dyn Clock>) -> Result<Self, InputError> {
        Ok(Self {
            accessibility: Accessibility::new(),
            synthesizer: Synthesizer::new()?,
            switch,
            clock,
        })
    }

    /// The accessibility reader, whose latest snapshot element numbers refer to.
    pub const fn accessibility(&mut self) -> &mut Accessibility {
        &mut self.accessibility
    }

    /// The input synthesizer.
    #[must_use]
    pub const fn synthesizer(&self) -> &Synthesizer {
        &self.synthesizer
    }

    fn perform(&mut self, epoch: Epoch, action: &Action) -> Result<(), Failure> {
        let gate = Gate::new(&self.switch, epoch);
        if !gate.permits() {
            return Err(Failure::Cancelled);
        }
        refuse_under_secure_input(action, input::secure_input_enabled)?;
        match action {
            Action::Press { target } => self.accessibility.press(&gate, *target)?,
            Action::Focus { target } => self.accessibility.focus(&gate, *target)?,
            Action::SetValue { target, text } => {
                self.accessibility.set_value(&gate, *target, text)?;
            }
            Action::Click { at, button, count } => {
                let point = match self.point_of(*at)? {
                    Some(point) => point,
                    None => Synthesizer::pointer()?,
                };
                self.synthesizer.click(&gate, point, *button, *count)?;
            }
            Action::Type { text } => self.synthesizer.type_text(&gate, text)?,
            Action::Key { chord } => self.synthesizer.key(&gate, *chord)?,
            Action::Scroll {
                at,
                direction,
                lines,
            } => {
                let point = self.point_of(*at)?;
                self.synthesizer.scroll(&gate, point, *direction, *lines)?;
            }
            Action::Wait { millis } => {
                self.wait(&gate, Duration::from_millis(u64::from(*millis)))?;
            }
            Action::Open { app } => open(app)?,
            Action::Say { .. } | Action::Ask { .. } | Action::Look | Action::Done { .. } => {
                return Err(Failure::Failed(
                    "this is for the session to handle, not for the hands to carry out".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Where a target is on screen. `None` means wherever the pointer is.
    ///
    /// An element is checked to be the one the snapshot described, as
    /// before a press, and aimed at where it can be seen.
    fn point_of(&self, target: Target) -> Result<Option<Point>, Failure> {
        Ok(match target {
            Target::Element(index) => Some(self.accessibility.aim(index)?),
            Target::Point(point) => Some(point),
            Target::Pointer => None,
        })
    }

    /// Waits, waking often enough that a takeover ends the wait at once.
    fn wait(&self, gate: &Gate<'_>, duration: Duration) -> Result<(), Failure> {
        let until = self.clock.now().after(duration);
        loop {
            if !gate.permits() {
                return Err(Failure::Cancelled);
            }
            let remaining = until.since(self.clock.now());
            if remaining.is_zero() {
                return Ok(());
            }
            thread::park_timeout(remaining.min(WAIT_SLICE));
        }
    }
}

impl Hands for MacHands {
    fn execute(&mut self, epoch: Epoch, action: &Action) -> Outcome {
        match self.perform(epoch, action) {
            Ok(()) => Outcome::Done,
            Err(Failure::Cancelled) => Outcome::Cancelled,
            Err(Failure::Failed(message)) => Outcome::Failed { message },
        }
    }

    fn observe(&mut self) -> Result<Snapshot, String> {
        self.accessibility
            .snapshot(
                Subject::Frontmost,
                &SnapshotOptions::default(),
                self.clock.as_ref(),
            )
            .cloned()
            .map_err(|error| error.to_string())
    }
}

/// Whether an action does something to the machine, as opposed to waiting
/// or being the session's own business.
const fn acts_on_machine(action: &Action) -> bool {
    match action {
        Action::Press { .. }
        | Action::Focus { .. }
        | Action::SetValue { .. }
        | Action::Click { .. }
        | Action::Type { .. }
        | Action::Key { .. }
        | Action::Scroll { .. }
        | Action::Open { .. } => true,
        Action::Wait { .. }
        | Action::Say { .. }
        | Action::Ask { .. }
        | Action::Look
        | Action::Done { .. } => false,
    }
}

/// Refuses an action that acts while secure keyboard entry is on.
///
/// While it is on the input monitor receives no keys, so neither typing nor
/// Escape twice could stop what the action starts. `secure_input` is asked
/// only for an action that acts.
fn refuse_under_secure_input(
    action: &Action,
    secure_input: impl FnOnce() -> Result<bool, InputError>,
) -> Result<(), Failure> {
    if acts_on_machine(action) && secure_input()? {
        Err(Failure::Failed(SECURE_INPUT.to_owned()))
    } else {
        Ok(())
    }
}

/// Brings an application forward by name, launching it if it is not running.
fn open(app: &str) -> Result<(), Failure> {
    let output = Command::new("/usr/bin/open")
        .arg("-a")
        .arg(app)
        .output()
        .map_err(|error| Failure::Failed(format!("could not run `open`: {error}")))?;
    if output.status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&output.stderr);
    Err(Failure::Failed(format!(
        "could not open \"{app}\": {}",
        reason.trim()
    )))
}

#[cfg(test)]
mod tests {
    use highdive_proto::ElementIndex;

    use super::*;

    #[test]
    fn errors_become_outcomes_the_session_understands() {
        assert!(matches!(
            Failure::from(InputError::Cancelled),
            Failure::Cancelled
        ));
        let Failure::Failed(message) = Failure::from(InputError::NoKeyFor('é')) else {
            panic!("a missing key is a failure, not a cancellation");
        };
        assert!(message.contains("type it as text instead"), "{message}");

        let stale = AxError::StaleElement(ElementIndex::new(3).unwrap());
        let Failure::Failed(message) = Failure::from(stale) else {
            panic!("expected a failure")
        };
        assert_eq!(
            message,
            "element #3 changed since the snapshot; take a new snapshot"
        );
        assert!(
            matches!(Failure::from(AxError::Cancelled), Failure::Cancelled),
            "a takeover during an accessibility action is a cancellation"
        );
    }

    #[test]
    fn nothing_acts_while_secure_keyboard_entry_is_on() {
        let press = Action::Press {
            target: ElementIndex::new(1).unwrap(),
        };
        let Err(Failure::Failed(message)) = refuse_under_secure_input(&press, || Ok(true)) else {
            panic!("a press under secure keyboard entry must be refused");
        };
        assert!(message.contains("secure keyboard entry"), "{message}");
        assert!(
            message.ends_with("finish or close the password prompt, then ask again"),
            "{message}"
        );
        assert!(refuse_under_secure_input(&press, || Ok(false)).is_ok());

        let acting = [
            press,
            Action::Type {
                text: "hello".to_owned(),
            },
            Action::Key {
                chord: highdive_proto::KeyChord::bare(highdive_proto::Key::Return),
            },
            Action::Open {
                app: "Safari".to_owned(),
            },
        ];
        for action in &acting {
            assert!(
                refuse_under_secure_input(action, || Ok(true)).is_err(),
                "{action:?}"
            );
        }
        let wait = Action::Wait { millis: 10 };
        let result = refuse_under_secure_input(&wait, || Err(InputError::NotMainThread));
        assert!(
            result.is_ok(),
            "a wait acts on nothing, so the state is not even asked for"
        );
    }

    #[test]
    fn an_application_that_does_not_exist_cannot_be_opened() {
        let Err(Failure::Failed(message)) = open("Highdive No Such Application 7f3a") else {
            panic!("opening a missing application must fail");
        };
        assert!(
            message.starts_with("could not open \"Highdive No Such Application 7f3a\""),
            "{message}"
        );
    }
}
