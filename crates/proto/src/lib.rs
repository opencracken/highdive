//! Message types shared by every Highdive component.
//!
//! This crate is the contract. The core state machine, the platform layers,
//! the trace file and (later) the Swift shell and socket server all speak
//! these types. It holds data only: no logic beyond parsing and formatting
//! its own values, no I/O and no clock, and it builds without the standard
//! library so nothing here can ever grow a hidden side effect.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

mod action;
mod element;
mod geometry;
mod key;
mod message;
mod time;

pub use action::{Action, ClickCount, Direction, ElementIndex, MouseButton, Target};
pub use element::{Element, Role, Snapshot, SnapshotStats, Truncation};
pub use geometry::{Point, Rect};
pub use key::{ChordError, Key, KeyChord, Modifiers};
pub use message::{
    ActionId, Effect, Epoch, Event, InterruptCause, Notice, Outcome, PlanId, Record, Risk,
    SessionState, TraceEntry, UtteranceTiming,
};
pub use time::Nanos;
