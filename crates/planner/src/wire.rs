//! The two dialects: what a request looks like and how an answer is read.
//!
//! Everything here is a function from values to values. The network is in
//! [`crate::transport`].

use serde_json::{Value, json};

use crate::endpoint::{Credential, Endpoint, Wire};

/// The version of Anthropic's API these requests are written for.
const ANTHROPIC_VERSION: &str = "2026-10-21";

/// The beta that lets a request declined by Anthropic's safety classifiers
/// continue, in the same answer, on the model Anthropic recommends instead.
const ANTHROPIC_FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// The models that accept that beta.
const MODELS_WITH_FALLBACK: [&str; 5] = [
    "claude-fable-5-2",
    "claude-fable-5-1",
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-sonnet-5-5",
];

/// The most an Anthropic model may write. A plan is a few lines; the rest is
/// room for the model's own thinking, which counts against the same limit.
const ANTHROPIC_MOST_TOKENS: u32 = 16_000;

/// A request, ready to send.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Outgoing {
    pub(crate) url: String,
    pub(crate) headers: Vec<(&'static str, String)>,
    pub(crate) body: Value,
}

/// What one event of a streamed answer amounts to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Piece {
    /// More of the answer.
    Text(String),
    /// Nothing the plan needs: a heartbeat, the model's own thinking, usage.
    Nothing,
    /// The answer is complete.
    End,
}

/// The request that asks for a plan, streamed.
pub(crate) fn plan(
    endpoint: &Endpoint,
    instructions: &str,
    screen: &str,
    request: &str,
) -> Outgoing {
    let mut body = match endpoint.wire {
        Wire::OpenAi => json!({
            "model": endpoint.model,
            "messages": [
                {"role": "system", "content": instructions},
                {"role": "user", "content": format!("{screen}\n\n{request}")},
            ],
        }),
        Wire::Anthropic => json!({
            "model": endpoint.model,
            "max_tokens": ANTHROPIC_MOST_TOKENS,
            "output_config": {"effort": "low"},
            "system": [{"type": "text", "text": instructions}],
            "messages": [{"role": "user", "content": [
                // The mark ends the part of the request that an early,
                // speculative request and the final one have in common.
                {"type": "text", "text": screen, "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": request},
            ]}],
        }),
    };
    finish(endpoint, &mut body);
    set(&mut body, "stream", json!(true));
    outgoing(endpoint, body)
}

/// A request that produces no answer but has the endpoint read everything a
/// plan request will start with, so the real one finds that work done and
/// its connection already open.
pub(crate) fn warm(endpoint: &Endpoint, instructions: &str, screen: &str) -> Outgoing {
    let mut body = match endpoint.wire {
        Wire::OpenAi => json!({
            "model": endpoint.model,
            "messages": [
                {"role": "system", "content": instructions},
                {"role": "user", "content": screen},
            ],
        }),
        Wire::Anthropic => json!({
            "model": endpoint.model,
            "output_config": {"effort": "low"},
            "system": [{"type": "text", "text": instructions}],
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": screen, "cache_control": {"type": "ephemeral"}},
            ]}],
        }),
    };
    finish(endpoint, &mut body);
    set(&mut body, "stream", json!(false));
    // Anthropic fills its cache and returns at once when asked for nothing.
    // The other dialect has no such request, so it is asked for one token.
    let most = match endpoint.wire {
        Wire::OpenAi => 1,
        Wire::Anthropic => 0,
    };
    set(&mut body, "max_tokens", json!(most));
    outgoing(endpoint, body)
}

/// Adds what every request to this endpoint carries.
fn finish(endpoint: &Endpoint, body: &mut Value) {
    if falls_back(endpoint) {
        set(body, "fallbacks", json!("default"));
    }
    let Some(fields) = body.as_object_mut() else {
        return;
    };
    for (name, value) in &endpoint.extra {
        if value.is_null() {
            fields.remove(name);
        } else {
            fields.insert(name.clone(), value.clone());
        }
    }
}

fn set(body: &mut Value, name: &str, value: Value) {
    if let Some(fields) = body.as_object_mut() {
        fields.insert(name.to_owned(), value);
    }
}

/// Whether a declined request can continue on another model. Only Anthropic's
/// own service offers that, and only for some of its models.
fn falls_back(endpoint: &Endpoint) -> bool {
    endpoint.is_anthropic_itself() && MODELS_WITH_FALLBACK.contains(&endpoint.model.as_str())
}

fn outgoing(endpoint: &Endpoint, body: Value) -> Outgoing {
    let mut headers = vec![("content-type", "application/json".to_owned())];
    match endpoint.wire {
        Wire::OpenAi => match &endpoint.credential {
            Credential::None => {}
            // This dialect has one way to authorize, whatever the credential.
            Credential::ApiKey(secret) | Credential::Bearer(secret) => {
                headers.push(("authorization", format!("Bearer {secret}")));
            }
        },
        Wire::Anthropic => {
            headers.push(("anthropic-version", ANTHROPIC_VERSION.to_owned()));
            match &endpoint.credential {
                Credential::None => {}
                Credential::ApiKey(key) => headers.push(("x-api-key", key.clone())),
                Credential::Bearer(token) => {
                    headers.push(("authorization", format!("Bearer {token}")));
                }
            }
            if falls_back(endpoint) {
                headers.push(("anthropic-beta", ANTHROPIC_FALLBACK_BETA.to_owned()));
            }
        }
    }
    let path = match endpoint.wire {
        Wire::OpenAi => "/chat/completions",
        Wire::Anthropic => "/v1/messages",
    };
    Outgoing {
        url: endpoint.url(path),
        headers,
        body,
    }
}

/// Reads the data of one server-sent event.
///
/// # Errors
///
/// Returns a message for the user when the event reports a failure or the
/// model declining the request.
pub(crate) fn interpret(wire: Wire, data: &str) -> Result<Piece, String> {
    if data == "[DONE]" {
        return Ok(Piece::End);
    }
    let event: Value = serde_json::from_str(data)
        .map_err(|_| "the model endpoint sent an event that is not JSON".to_owned())?;
    if let Some(error) = event.get("error") {
        return Err(format!("the model endpoint reported: {}", describe(error)));
    }
    let text = |path: &str| event.pointer(path).and_then(Value::as_str);
    Ok(match wire {
        Wire::OpenAi => text("/choices/0/delta/content").map_or(Piece::Nothing, piece),
        Wire::Anthropic => match text("/type") {
            // Thinking arrives as deltas of other types and is not part of the plan.
            Some("content_block_delta") if text("/delta/type") == Some("text_delta") => {
                text("/delta/text").map_or(Piece::Nothing, piece)
            }
            Some("message_delta") if text("/delta/stop_reason") == Some("refusal") => {
                let category = text("/delta/stop_details/category")
                    .map(|category| format!(" (category: {category})"))
                    .unwrap_or_default();
                return Err(format!("the model declined this request{category}"));
            }
            Some("message_stop") => Piece::End,
            Some(_) | None => Piece::Nothing,
        },
    })
}

fn piece(text: &str) -> Piece {
    if text.is_empty() {
        Piece::Nothing
    } else {
        Piece::Text(text.to_owned())
    }
}

/// What an endpoint said when it refused a request outright.
pub(crate) fn failure(status: u16, body: &str) -> String {
    let said = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| value.get("error").map(describe))
        .unwrap_or_else(|| clip(body.trim()));
    let hint = match status {
        401 | 403 => {
            "; check the API key or sign-in token and what it is allowed to do (a sign-in token expires and has to be fetched again)"
        }
        404 => "; check the address and the model name",
        429 => "; the provider is limiting how often or how much this key may ask",
        _ => "",
    };
    format!("the model endpoint answered {status}: {said}{hint}")
}

/// An error as an endpoint describes it: an object with a message, or just text.
fn describe(error: &Value) -> String {
    error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str())
        .map_or_else(|| clip(&error.to_string()), clip)
}

/// Enough of `text` to say what went wrong without flooding the terminal.
fn clip(text: &str) -> String {
    const MOST: usize = 300;
    if text.chars().count() <= MOST {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(MOST).collect();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;
    use crate::endpoint::ANTHROPIC_BASE_URL;

    fn endpoint(wire: Wire, model: &str) -> Endpoint {
        Endpoint {
            wire,
            base_url: wire.default_base_url().to_owned(),
            model: model.to_owned(),
            credential: Credential::ApiKey("secret".to_owned()),
            extra: Map::new(),
        }
    }

    fn signed_in(wire: Wire, model: &str) -> Endpoint {
        Endpoint {
            credential: Credential::Bearer("token".to_owned()),
            ..endpoint(wire, model)
        }
    }

    fn header<'a>(outgoing: &'a Outgoing, name: &str) -> Option<&'a str> {
        outgoing
            .headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn an_openai_request_is_a_streamed_chat_with_the_screen_before_the_words() {
        let outgoing = plan(
            &endpoint(Wire::OpenAi, "llama3.2"),
            "RULES",
            "SCREEN",
            "REQUEST",
        );
        assert_eq!(outgoing.url, "http://localhost:11434/v1/chat/completions");
        assert_eq!(header(&outgoing, "authorization"), Some("Bearer secret"));
        assert_eq!(
            outgoing.body,
            json!({
                "model": "llama3.2",
                "stream": true,
                "messages": [
                    {"role": "system", "content": "RULES"},
                    {"role": "user", "content": "SCREEN\n\nREQUEST"},
                ],
            })
        );
    }

    #[test]
    fn an_anthropic_request_marks_the_screen_as_the_end_of_what_can_be_reused() {
        let outgoing = plan(
            &endpoint(Wire::Anthropic, "claude-haiku-5-5"),
            "RULES",
            "SCREEN",
            "REQUEST",
        );
        assert_eq!(outgoing.url, format!("{ANTHROPIC_BASE_URL}/v1/messages"));
        assert_eq!(header(&outgoing, "x-api-key"), Some("secret"));
        assert_eq!(header(&outgoing, "anthropic-version"), Some("2026-10-21"));
        assert_eq!(header(&outgoing, "authorization"), None);
        assert_eq!(
            header(&outgoing, "anthropic-beta"),
            None,
            "this model has no fallback"
        );
        assert_eq!(
            outgoing.body,
            json!({
                "model": "claude-haiku-5-5",
                "max_tokens": 16_000,
                "stream": true,
                "output_config": {"effort": "low"},
                "system": [{"type": "text", "text": "RULES"}],
                "messages": [{"role": "user", "content": [
                    {"type": "text", "text": "SCREEN", "cache_control": {"type": "ephemeral"}},
                    {"type": "text", "text": "REQUEST"},
                ]}],
            })
        );
    }

    #[test]
    fn anthropic_takes_a_key_as_x_api_key_and_a_sign_in_token_as_a_bearer() {
        for outgoing in [
            plan(&signed_in(Wire::Anthropic, "claude-haiku-5-5"), "", "", ""),
            warm(&signed_in(Wire::Anthropic, "claude-haiku-5-5"), "", ""),
        ] {
            assert_eq!(header(&outgoing, "authorization"), Some("Bearer token"));
            assert_eq!(header(&outgoing, "x-api-key"), None);
            assert_eq!(header(&outgoing, "anthropic-version"), Some("2026-10-21"));
        }
    }

    #[test]
    fn the_openai_dialect_sends_either_credential_as_a_bearer() {
        let key = plan(&endpoint(Wire::OpenAi, "llama3.2"), "", "", "");
        let token = plan(&signed_in(Wire::OpenAi, "llama3.2"), "", "", "");
        assert_eq!(header(&key, "authorization"), Some("Bearer secret"));
        assert_eq!(header(&token, "authorization"), Some("Bearer token"));
        assert_eq!(header(&token, "x-api-key"), None);
    }

    #[test]
    fn nothing_authorizes_a_request_without_a_credential() {
        for wire in [Wire::OpenAi, Wire::Anthropic] {
            let open = Endpoint {
                credential: Credential::None,
                ..endpoint(wire, "some-model")
            };
            let outgoing = plan(&open, "", "", "");
            assert_eq!(header(&outgoing, "authorization"), None, "{wire:?}");
            assert_eq!(header(&outgoing, "x-api-key"), None, "{wire:?}");
        }
    }

    #[test]
    fn a_declined_request_may_continue_on_another_model_where_that_is_offered() {
        let offered = plan(&endpoint(Wire::Anthropic, "claude-opus-5-5"), "", "", "");
        assert_eq!(
            header(&offered, "anthropic-beta"),
            Some("server-side-fallback-2026-07-01")
        );
        assert_eq!(offered.body.get("fallbacks"), Some(&json!("default")));

        let elsewhere = Endpoint {
            base_url: "https://gateway.example.com".to_owned(),
            ..endpoint(Wire::Anthropic, "claude-opus-5-5")
        };
        let not_offered = plan(&elsewhere, "", "", "");
        assert_eq!(header(&not_offered, "anthropic-beta"), None);
        assert_eq!(not_offered.body.get("fallbacks"), None);
    }

    #[test]
    fn warming_sends_what_a_plan_request_starts_with_and_asks_for_no_answer() {
        let anthropic = warm(
            &endpoint(Wire::Anthropic, "claude-haiku-5-5"),
            "RULES",
            "SCREEN",
        );
        assert_eq!(anthropic.body.get("max_tokens"), Some(&json!(0)));
        assert_eq!(anthropic.body.get("stream"), Some(&json!(false)));
        assert_eq!(
            anthropic.body.pointer("/messages/0/content"),
            Some(&json!([
                {"type": "text", "text": "SCREEN", "cache_control": {"type": "ephemeral"}}
            ]))
        );

        let openai = warm(&endpoint(Wire::OpenAi, "llama3.2"), "RULES", "SCREEN");
        assert_eq!(openai.body.get("max_tokens"), Some(&json!(1)));
        assert_eq!(
            openai.body.pointer("/messages/1/content"),
            Some(&json!("SCREEN"))
        );
    }

    #[test]
    fn extra_fields_are_merged_in_and_a_null_removes_one() {
        let mut tuned = endpoint(Wire::Anthropic, "claude-haiku-5-5");
        tuned
            .extra
            .insert("thinking".to_owned(), json!({"type": "disabled"}));
        tuned.extra.insert("output_config".to_owned(), Value::Null);
        let body = plan(&tuned, "", "", "").body;
        assert_eq!(body.get("thinking"), Some(&json!({"type": "disabled"})));
        assert_eq!(body.get("output_config"), None);
        assert_eq!(
            body.get("stream"),
            Some(&json!(true)),
            "what makes it a plan request stays"
        );
    }

    #[test]
    fn openai_events_yield_their_text_and_end_on_the_done_marker() {
        let event =
            r#"{"choices":[{"index":0,"delta":{"content":"press #1\n"},"finish_reason":null}]}"#;
        assert_eq!(
            interpret(Wire::OpenAi, event),
            Ok(Piece::Text("press #1\n".to_owned()))
        );
        let role_only = r#"{"choices":[{"delta":{"role":"assistant","content":""}}]}"#;
        assert_eq!(interpret(Wire::OpenAi, role_only), Ok(Piece::Nothing));
        let usage_only = r#"{"choices":[],"usage":{"total_tokens":12}}"#;
        assert_eq!(interpret(Wire::OpenAi, usage_only), Ok(Piece::Nothing));
        assert_eq!(interpret(Wire::OpenAi, "[DONE]"), Ok(Piece::End));
    }

    #[test]
    fn anthropic_events_yield_only_the_text_of_the_answer() {
        let text = r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"press #1\n"}}"#;
        assert_eq!(
            interpret(Wire::Anthropic, text),
            Ok(Piece::Text("press #1\n".to_owned()))
        );
        let thinking = r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}"#;
        assert_eq!(interpret(Wire::Anthropic, thinking), Ok(Piece::Nothing));
        let finished = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}"#;
        assert_eq!(interpret(Wire::Anthropic, finished), Ok(Piece::Nothing));
        assert_eq!(
            interpret(Wire::Anthropic, r#"{"type":"message_stop"}"#),
            Ok(Piece::End)
        );
        assert_eq!(
            interpret(Wire::Anthropic, r#"{"type":"ping"}"#),
            Ok(Piece::Nothing)
        );
    }

    #[test]
    fn a_declined_request_and_a_failure_mid_answer_are_reported() {
        let declined = r#"{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber"}}}"#;
        assert_eq!(
            interpret(Wire::Anthropic, declined),
            Err("the model declined this request (category: cyber)".to_owned())
        );
        let overloaded =
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
        assert_eq!(
            interpret(Wire::Anthropic, overloaded),
            Err("the model endpoint reported: Overloaded".to_owned())
        );
        assert!(interpret(Wire::OpenAi, "not json").is_err());
    }

    #[test]
    fn a_refused_request_says_what_the_endpoint_said_and_what_to_check() {
        let anthropic = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        assert_eq!(
            failure(401, anthropic),
            "the model endpoint answered 401: invalid x-api-key; check the API key or sign-in token and what it is allowed to do (a sign-in token expires and has to be fetched again)"
        );
        let ollama = r#"{"error":"model 'nope' not found"}"#;
        assert_eq!(
            failure(404, ollama),
            "the model endpoint answered 404: model 'nope' not found; check the address and the model name"
        );
        assert_eq!(
            failure(502, "Bad Gateway\n"),
            "the model endpoint answered 502: Bad Gateway"
        );
        assert!(failure(500, &"x".repeat(1_000)).chars().count() < 400);
    }
}
