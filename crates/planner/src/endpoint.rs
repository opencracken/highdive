//! Where the reasoning model lives and how to talk to it.

use std::fmt;

use serde_json::{Map, Value};
use thiserror::Error;

/// The dialect an endpoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    /// Chat completions as `OpenAI` defined them, which most hosted providers
    /// and local servers such as Ollama, LM Studio and llama.cpp also speak.
    OpenAi,
    /// Anthropic's Messages API.
    Anthropic,
}

impl Wire {
    /// Where requests go when no address is given: a local Ollama for the
    /// chat completions dialect, Anthropic's own service for theirs.
    #[must_use]
    pub const fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "http://localhost:11434/v1",
            Self::Anthropic => ANTHROPIC_BASE_URL,
        }
    }
}

/// Anthropic's own service.
pub(crate) const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";

/// A reasoning model, chosen and paid for by the user.
#[derive(Clone, PartialEq)]
pub struct Endpoint {
    /// The dialect the endpoint speaks.
    pub wire: Wire,
    /// The address requests are sent under, without a trailing slash.
    pub base_url: String,
    /// The model to ask for, as the endpoint names it.
    pub model: String,
    /// What authorizes requests. Local servers usually need nothing.
    pub credential: Credential,
    /// Fields merged into the body of every request, for whatever a provider
    /// or model needs that Highdive does not know about. A `null` removes a
    /// field Highdive would otherwise send.
    pub extra: Map<String, Value>,
}

/// What authorizes requests to an endpoint.
///
/// Its `Debug` output says only whether there is one, never what it is.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Credential {
    /// Nothing; a server on this machine usually needs nothing.
    #[default]
    None,
    /// An API key, created by the user in the provider's console.
    ApiKey(String),
    /// A short-lived token obtained by signing in, such as the one
    /// `ant auth print-credentials --access-token` prints after
    /// `ant auth login`.
    Bearer(String),
}

impl Credential {
    /// Whether there is anything to send.
    #[must_use]
    pub const fn is_set(&self) -> bool {
        match self {
            Self::None => false,
            Self::ApiKey(_) | Self::Bearer(_) => true,
        }
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_set() { "(set)" } else { "(none)" })
    }
}

/// Why an endpoint cannot be used as configured.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum EndpointError {
    /// The address is not a web address.
    #[error("the model address `{0}` must start with https:// or http://")]
    NotHttp(String),
    /// A credential would cross the network in the clear.
    #[error(
        "refusing to send an API key or sign-in token to `{0}` over plain HTTP, where anyone on the network could read it; use an https:// address"
    )]
    CredentialInTheClear(String),
    /// No model was named.
    #[error("no model is named; pass the name the endpoint knows it by")]
    NoModel,
}

impl Endpoint {
    /// Checks that requests to this endpoint can be sent safely.
    ///
    /// # Errors
    ///
    /// Returns an error if the address is not HTTP or HTTPS, if no model is
    /// named, or if a credential of either kind would be sent unencrypted to
    /// another machine.
    pub fn validate(&self) -> Result<(), EndpointError> {
        if self.model.trim().is_empty() {
            return Err(EndpointError::NoModel);
        }
        if self.base_url.starts_with("https://") {
            return Ok(());
        }
        let Some(rest) = self.base_url.strip_prefix("http://") else {
            return Err(EndpointError::NotHttp(self.base_url.clone()));
        };
        if self.credential.is_set() && !is_this_machine(rest) {
            return Err(EndpointError::CredentialInTheClear(self.base_url.clone()));
        }
        Ok(())
    }

    /// The full address of `path` under this endpoint.
    pub(crate) fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url.trim_end_matches('/'))
    }

    /// Whether the endpoint runs on this machine, so that nothing sent to it
    /// leaves the machine or is billed.
    #[must_use]
    pub fn is_on_this_machine(&self) -> bool {
        let address = self
            .base_url
            .split_once("://")
            .map_or(self.base_url.as_str(), |(_, rest)| rest);
        is_this_machine(address)
    }

    /// Whether this is Anthropic's own service rather than something that
    /// speaks its dialect.
    pub(crate) fn is_anthropic_itself(&self) -> bool {
        self.wire == Wire::Anthropic && self.base_url.trim_end_matches('/') == ANTHROPIC_BASE_URL
    }
}

/// Whether the host at the start of `address` is this machine.
fn is_this_machine(address: &str) -> bool {
    let authority = address.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.strip_prefix('[').map_or_else(
        || authority.split(':').next().unwrap_or_default(),
        |bracketed| bracketed.split(']').next().unwrap_or_default(),
    );
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("wire", &self.wire)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("credential", &self.credential)
            .field("extra", &self.extra)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(base_url: &str, api_key: Option<&str>) -> Endpoint {
        Endpoint {
            wire: Wire::OpenAi,
            base_url: base_url.to_owned(),
            model: "some-model".to_owned(),
            credential: api_key.map_or(Credential::None, |key| Credential::ApiKey(key.to_owned())),
            extra: Map::new(),
        }
    }

    fn signed_in(base_url: &str, token: &str) -> Endpoint {
        Endpoint {
            credential: Credential::Bearer(token.to_owned()),
            ..endpoint(base_url, None)
        }
    }

    #[test]
    fn a_key_is_never_sent_in_the_clear_to_another_machine() {
        let refused = endpoint("http://models.example.com/v1", Some("secret")).validate();
        assert_eq!(
            refused,
            Err(EndpointError::CredentialInTheClear(
                "http://models.example.com/v1".to_owned()
            ))
        );
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .contains("use an https:// address")
        );
        assert_eq!(
            endpoint("https://models.example.com/v1", Some("secret")).validate(),
            Ok(())
        );
    }

    #[test]
    fn a_sign_in_token_is_never_sent_in_the_clear_to_another_machine_either() {
        assert_eq!(
            signed_in("http://models.example.com/v1", "token").validate(),
            Err(EndpointError::CredentialInTheClear(
                "http://models.example.com/v1".to_owned()
            ))
        );
        assert_eq!(
            signed_in("https://models.example.com/v1", "token").validate(),
            Ok(())
        );
        assert_eq!(
            signed_in("http://localhost:8080", "token").validate(),
            Ok(())
        );
    }

    #[test]
    fn this_machine_and_keyless_servers_may_use_plain_http() {
        for address in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:8080",
            "http://[::1]:1234/v1",
        ] {
            assert_eq!(
                endpoint(address, Some("secret")).validate(),
                Ok(()),
                "{address}"
            );
        }
        assert_eq!(
            endpoint("http://192.168.1.20:11434/v1", None).validate(),
            Ok(())
        );
        assert!(
            endpoint("http://localhost.example.com/v1", Some("secret"))
                .validate()
                .is_err(),
            "a name that merely starts with localhost is another machine"
        );
    }

    #[test]
    fn an_endpoint_knows_whether_it_is_on_this_machine() {
        assert!(endpoint("http://localhost:11434/v1", None).is_on_this_machine());
        assert!(endpoint("https://127.0.0.1:8443", None).is_on_this_machine());
        assert!(!endpoint("https://api.example.com/v1", None).is_on_this_machine());
        assert!(!endpoint("http://192.168.1.20:11434/v1", None).is_on_this_machine());
    }

    #[test]
    fn an_address_must_be_a_web_address_and_a_model_must_be_named() {
        assert_eq!(
            endpoint("localhost:11434", None).validate(),
            Err(EndpointError::NotHttp("localhost:11434".to_owned()))
        );
        let unnamed = Endpoint {
            model: "  ".to_owned(),
            ..endpoint("https://example.com", None)
        };
        assert_eq!(unnamed.validate(), Err(EndpointError::NoModel));
    }

    #[test]
    fn no_credential_appears_when_an_endpoint_is_printed() {
        for (endpoint, secret) in [
            (
                endpoint("https://example.com", Some("sk-very-secret")),
                "sk-very-secret",
            ),
            (
                signed_in("https://example.com", "token-very-secret"),
                "token-very-secret",
            ),
        ] {
            let printed = format!("{endpoint:?}");
            assert!(!printed.contains(secret), "{printed}");
            assert!(printed.contains("credential: (set)"), "{printed}");
        }
        let printed = format!("{:?}", endpoint("http://localhost:11434/v1", None));
        assert!(printed.contains("credential: (none)"), "{printed}");
    }

    #[test]
    fn addresses_join_without_doubled_slashes() {
        assert_eq!(
            endpoint("http://localhost:11434/v1/", None).url("/chat/completions"),
            "http://localhost:11434/v1/chat/completions"
        );
    }
}
