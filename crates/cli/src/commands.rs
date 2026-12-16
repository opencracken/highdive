//! One module per subcommand.
//!
//! Each exposes `run`, which writes to the writer it is given instead of
//! printing, so a command can be tested without capturing a process.

pub(crate) mod doctor;
pub(crate) mod listen;
pub(crate) mod parse;
pub(crate) mod reflex;
pub(crate) mod replay;
pub(crate) mod snapshot;
pub(crate) mod transcribe;
