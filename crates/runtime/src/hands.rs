//! The hands loop: one action at a time, reported back to the brain.

use std::{
    panic::{self, AssertUnwindSafe},
    sync::mpsc::Receiver,
};

use highdive_core::platform::{Clock, Hands};
use highdive_proto::{Event, Outcome};

use crate::brain::{Inbox, Job};

/// Carries out jobs until the brain goes away.
///
/// Runs on the calling thread, which lets a platform layer that must live on
/// a particular thread stay there. Each outcome is reported to the brain as
/// an [`Event::ActionFinished`], stamped with when the hands began and
/// finished the action by `clock`, which must be the session clock. The
/// report reaches the brain after it was made, so only these stamps say how
/// long an action took and when it was done.
///
/// A panic inside the hands is contained: the action is reported as failed
/// and the loop carries on, so one bug cannot take the session down with it.
pub fn run_hands(hands: &mut dyn Hands, work: &Receiver<Job>, inbox: &Inbox, clock: &dyn Clock) {
    while let Ok(job) = work.recv() {
        match job {
            Job::Act { id, epoch, action } => {
                let began = clock.now();
                let attempt =
                    panic::catch_unwind(AssertUnwindSafe(|| hands.execute(epoch, &action)));
                let ended = clock.now();
                let outcome = attempt.unwrap_or_else(|_| Outcome::Failed {
                    message: "internal error while carrying out the action".to_owned(),
                });
                let finished = Event::ActionFinished {
                    id,
                    outcome,
                    began,
                    ended,
                };
                if !inbox.send(finished) {
                    break;
                }
            }
            Job::Observe { reply } => {
                let reading = panic::catch_unwind(AssertUnwindSafe(|| hands.observe()))
                    .unwrap_or_else(|_| Err("internal error while reading the screen".to_owned()));
                // The session judges an action on a control by the control's
                // name. Telling it the names before whoever asked can see the
                // reading means they reach its inbox ahead of any line of a
                // plan made from that reading, so no such line is ever judged
                // against older names.
                let told = match &reading {
                    Ok(snapshot) => inbox.send(Event::ScreenRead {
                        labels: snapshot
                            .elements
                            .iter()
                            .map(|element| element.label.clone())
                            .collect(),
                    }),
                    Err(_) => true,
                };
                if reply.send(reading).is_err() {
                    // Whoever asked has stopped waiting for the answer.
                }
                if !told {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, mpsc},
        thread,
        time::Duration,
    };

    use highdive_core::platform::ManualClock;
    use highdive_proto::{
        Action, ActionId, Element, ElementIndex, Epoch, Nanos, Role, Snapshot, SnapshotStats,
    };

    use super::*;
    use crate::brain::{Channels, Eyes, Message, channels};

    struct Fragile;

    impl Hands for Fragile {
        fn execute(&mut self, _epoch: Epoch, action: &Action) -> Outcome {
            match action {
                Action::Wait { millis: 0 } => panic!("a bug in the platform layer"),
                Action::Wait { .. } => Outcome::Done,
                Action::Press { .. }
                | Action::Focus { .. }
                | Action::SetValue { .. }
                | Action::Click { .. }
                | Action::Type { .. }
                | Action::Key { .. }
                | Action::Scroll { .. }
                | Action::Open { .. }
                | Action::Say { .. }
                | Action::Ask { .. }
                | Action::Look
                | Action::Done { .. } => Outcome::Cancelled,
            }
        }

        fn observe(&mut self) -> Result<Snapshot, String> {
            panic::panic_any("a bug in the platform layer")
        }
    }

    #[test]
    fn a_panic_in_the_hands_becomes_a_failed_action_and_the_loop_survives() {
        let Channels {
            inbox,
            messages,
            jobs,
            work,
        } = channels();
        let hands_inbox = inbox.clone();
        let hands = thread::spawn(move || {
            run_hands(&mut Fragile, &work, &hands_inbox, &ManualClock::default());
        });

        let job = |id, millis| Job::Act {
            id: ActionId(id),
            epoch: Epoch(0),
            action: Action::Wait { millis },
        };
        let mut outcomes = Vec::new();
        for (id, millis) in [(1, 0), (2, 5)] {
            jobs.send(job(id, millis)).unwrap();
            match messages.recv().unwrap() {
                Message::Event(Event::ActionFinished { id, outcome, .. }) => {
                    outcomes.push((id, outcome));
                }
                other @ (Message::Event(_) | Message::Drain | Message::Shutdown) => {
                    panic!("unexpected message: {other:?}")
                }
            }
        }

        assert!(matches!(outcomes[0], (ActionId(1), Outcome::Failed { .. })));
        assert_eq!(outcomes[1], (ActionId(2), Outcome::Done));

        let reading = Eyes::new(&jobs).observe();
        assert_eq!(
            reading,
            Err("internal error while reading the screen".to_owned())
        );
        assert!(
            messages.try_recv().is_err(),
            "a failed reading tells the session nothing"
        );

        drop(jobs);
        hands.join().unwrap();
    }

    /// Hands that take 40 ms of the session clock over every action.
    struct Slow(Arc<ManualClock>);

    impl Hands for Slow {
        fn execute(&mut self, _epoch: Epoch, _action: &Action) -> Outcome {
            self.0.advance(Duration::from_millis(40));
            Outcome::Done
        }

        fn observe(&mut self) -> Result<Snapshot, String> {
            Err("these hands cannot see".to_owned())
        }
    }

    #[test]
    fn a_finished_action_carries_when_the_hands_began_and_ended_it() {
        let Channels {
            inbox,
            messages,
            jobs,
            work,
        } = channels();
        let clock = Arc::new(ManualClock::new(Nanos::from_millis(1_000)));
        jobs.send(Job::Act {
            id: ActionId(3),
            epoch: Epoch(0),
            action: Action::Wait { millis: 5 },
        })
        .unwrap();
        drop(jobs);
        run_hands(
            &mut Slow(Arc::<ManualClock>::clone(&clock)),
            &work,
            &inbox,
            clock.as_ref(),
        );

        match messages.try_recv().unwrap() {
            Message::Event(Event::ActionFinished {
                id, began, ended, ..
            }) => {
                assert_eq!(id, ActionId(3));
                assert_eq!(began, Nanos::from_millis(1_000));
                assert_eq!(ended, Nanos::from_millis(1_040));
            }
            other @ (Message::Event(_) | Message::Drain | Message::Shutdown) => {
                panic!("unexpected message: {other:?}")
            }
        }
    }

    /// Hands that see a window with two controls, one of them unnamed.
    struct Sighted;

    impl Hands for Sighted {
        fn execute(&mut self, _epoch: Epoch, _action: &Action) -> Outcome {
            Outcome::Done
        }

        fn observe(&mut self) -> Result<Snapshot, String> {
            let numbered = |index| ElementIndex::new(index).ok_or("no element is number zero");
            let element = |index, label: &str| Element {
                index,
                depth: 0,
                role: Role::Button,
                label: label.to_owned(),
                value: None,
                frame: None,
                enabled: true,
                focused: false,
            };
            Ok(Snapshot {
                id: 1,
                taken_at: Nanos::ZERO,
                pid: 1,
                window_title: "Mail".to_owned(),
                window_frame: None,
                elements: vec![element(numbered(1)?, "Send"), element(numbered(2)?, "")],
                stats: SnapshotStats::default(),
            })
        }
    }

    #[test]
    fn the_session_is_told_the_names_on_screen_before_whoever_asked_sees_the_reading() {
        let Channels {
            inbox,
            messages,
            jobs,
            work,
        } = channels();
        let hands_inbox = inbox.clone();
        let hands = thread::spawn(move || {
            run_hands(&mut Sighted, &work, &hands_inbox, &ManualClock::default());
        });

        // A reply channel with no room: the hands cannot finish replying
        // until the reading is taken, which happens only after the session
        // has been told. Telling it afterwards would leave both waiting.
        let (reply, reading) = mpsc::sync_channel(0);
        jobs.send(Job::Observe { reply }).unwrap();
        let told = messages
            .recv_timeout(Duration::from_secs(10))
            .expect("the session was not told before the reply");
        match told {
            Message::Event(Event::ScreenRead { labels }) => assert_eq!(labels, ["Send", ""]),
            other @ (Message::Event(_) | Message::Drain | Message::Shutdown) => {
                panic!("unexpected message: {other:?}")
            }
        }
        assert_eq!(reading.recv().unwrap().unwrap().elements.len(), 2);

        drop(jobs);
        hands.join().unwrap();
    }
}
