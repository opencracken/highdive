//! The network: one request out, the answer back a line at a time.

use std::{
    io::{BufRead as _, BufReader},
    time::Duration,
};

use ureq::{Agent, Body, http::Response};

use crate::{
    endpoint::Wire,
    wire::{self, Outgoing, Piece},
};

/// Longest wait for a connection.
const CONNECT: Duration = Duration::from_secs(5);

/// Longest wait for an answer to begin. A local server may have to load the
/// model first.
const FIRST_BYTE: Duration = Duration::from_secs(60);

/// Longest an answer may take to arrive in full.
const WHOLE_ANSWER: Duration = Duration::from_secs(120);

/// How long an idle connection is kept, so the request after a warm-up, and
/// the next step of a task, need not open one.
const KEEP_OPEN: Duration = Duration::from_secs(120);

/// Sends requests to model endpoints.
#[derive(Debug, Clone)]
pub(crate) struct Transport {
    agent: Agent,
}

impl Transport {
    pub(crate) fn new() -> Self {
        let config = Agent::config_builder()
            // Refusals carry the endpoint's own explanation in their body.
            .http_status_as_error(false)
            .timeout_connect(Some(CONNECT))
            .timeout_recv_response(Some(FIRST_BYTE))
            .timeout_recv_body(Some(WHOLE_ANSWER))
            .max_idle_age(KEEP_OPEN)
            .user_agent(concat!("highdive/", env!("CARGO_PKG_VERSION")))
            .build();
        Self {
            agent: config.into(),
        }
    }

    /// Sends a plan request and hands over each piece of the answer as it
    /// arrives, until the answer ends or `cancelled` says to stop reading.
    ///
    /// # Errors
    ///
    /// Returns a message for the user if the endpoint cannot be reached,
    /// refuses the request, or fails part of the way through its answer.
    pub(crate) fn stream(
        &self,
        wire: Wire,
        outgoing: &Outgoing,
        cancelled: &dyn Fn() -> bool,
        on_text: &mut dyn FnMut(String),
    ) -> Result<(), String> {
        let mut response = self.send(outgoing)?;
        let lines = BufReader::new(response.body_mut().as_reader()).lines();
        for line in lines {
            if cancelled() {
                break;
            }
            let line =
                line.map_err(|error| format!("the connection to the model was lost: {error}"))?;
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            match wire::interpret(wire, data.trim())? {
                Piece::Text(text) => on_text(text),
                Piece::Nothing => {}
                Piece::End => break,
            }
        }
        Ok(())
    }

    /// Sends a warm-up request and waits for it to be over.
    ///
    /// # Errors
    ///
    /// Returns what went wrong. Nothing depends on a warm-up, so callers may
    /// ignore it.
    pub(crate) fn warm(&self, outgoing: &Outgoing) -> Result<(), String> {
        let mut response = self.send(outgoing)?;
        // Reading to the end is what returns the connection for reuse.
        response
            .body_mut()
            .read_to_string()
            .map(drop)
            .map_err(|error| error.to_string())
    }

    /// Opens a connection to `address` and leaves it ready for the request
    /// that follows. Nothing about the user is sent.
    ///
    /// # Errors
    ///
    /// Returns what went wrong. Nothing depends on this, so callers may
    /// ignore it.
    pub(crate) fn open(&self, address: &str) -> Result<(), String> {
        let mut response = self
            .agent
            .get(address)
            .call()
            .map_err(|error| error.to_string())?;
        response
            .body_mut()
            .read_to_string()
            .map(drop)
            .map_err(|error| error.to_string())
    }

    /// Sends `outgoing` and returns the answer if the endpoint accepted it.
    fn send(&self, outgoing: &Outgoing) -> Result<Response<Body>, String> {
        let mut request = self.agent.post(&outgoing.url);
        for (name, value) in &outgoing.headers {
            request = request.header(*name, value);
        }
        let mut response = request
            .send(outgoing.body.to_string())
            .map_err(|error| format!("could not reach the model at {}: {error}", outgoing.url))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let said = response.body_mut().read_to_string().unwrap_or_default();
        Err(wire::failure(status.as_u16(), &said))
    }
}
