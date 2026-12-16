//! Highdive's runtime.
//!
//! The core crate decides; this crate makes things happen. It is the only
//! place that reads the operating system's clock, writes the trace file, and
//! connects threads. Each thread has one job:
//!
//! * the **brain** owns the session and turns events into effects;
//! * the **hands** carry out one action at a time and report back;
//! * the **ears**, the planner and the interface are handed to the brain as
//!   trait objects, so a test, a command line and an application shell can
//!   each supply their own.
//!
//! Nothing here polls. Every thread blocks on a channel until there is work,
//! so an idle session costs nothing.

#![forbid(unsafe_code)]

mod brain;
mod clock;
mod hands;
mod trace;

pub use brain::{
    Brain, Channels, Ears, Eyes, Inbox, Interface, Job, Message, Next, NoPlanner, PlanRequest,
    Planner, channels,
};
pub use clock::MonotonicClock;
pub use hands::run_hands;
pub use trace::{TraceError, Tracer, read_trace};
