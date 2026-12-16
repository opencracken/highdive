//! Highdive's pure logic.
//!
//! Everything in this crate is a function of its inputs. It has no threads,
//! no clock and no I/O, and it builds without the standard library, so those
//! properties are checked by the compiler instead of by review. That is what
//! makes a recorded session replay exactly, and what lets the same logic run
//! unchanged behind any platform layer.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod arbiter;
pub mod command;
pub mod endpoint;
pub mod kill;
pub mod latency;
pub mod platform;
pub mod reflex;
pub mod render;
pub mod safety;
pub mod session;
pub mod tier;

mod text;
