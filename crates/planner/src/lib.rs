//! Highdive's reasoning: a model of the user's choosing decides what to do
//! about a request that is not a built-in command.
//!
//! Any endpoint that speaks chat completions ([`Wire::OpenAi`]) or Anthropic's
//! Messages API ([`Wire::Anthropic`]) will do, with the user's own key or sign-in
//! token, or none for a model on their own machine. The model is shown the frontmost window as text and answers in
//! the command language of [`highdive_core::command`], which the session
//! carries out a line at a time while the answer is still arriving.

#![forbid(unsafe_code)]

mod endpoint;
mod planner;
mod prompt;
mod transport;
mod wire;

pub use endpoint::{Credential, Endpoint, EndpointError, Wire};
pub use planner::{Eagerness, ModelPlanner};
