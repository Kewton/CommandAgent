//! The shared `/v1/systemone` choice-question client (Issue #1201).
//!
//! One leaf holds the transport every System One consumer shares: the JSON body
//! of `state` plus one named `choice` question, a POST carrying
//! `Authorization: Bearer` only when a key is given, a redirect-free client that
//! pools no idle connection, the cancel bridge, the status check, the
//! `answers.<id>.{choice, confidence}` parse, the raw response body digest, and a
//! fixed error enum. It never holds a `reqwest::Error` text, because that text
//! carries the URL.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::providers::streaming::{CancelToken, HttpCall};

const MAX_MODEL_ID_CHARS: usize = 64;

/// What a send can fail with. The variants are fixed; a `reqwest` error's text is
/// never carried onward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemOneError {
    Http,
    Timeout,
    Parse,
    Cancelled,
}

/// A named `choice` question: its id, the shared instructions, and each label's
/// definition. A `None` definition is written as JSON `null`.
pub struct ChoiceQuestion<'a> {
    pub id: &'a str,
    pub instructions: &'a str,
    pub criteria: &'a BTreeMap<String, Option<String>>,
}

/// The exact body sent to `/v1/systemone`: `state`, the model, and one question.
pub fn choice_body(state: &str, model: &str, question: &ChoiceQuestion<'_>) -> Value {
    let criteria = question
        .criteria
        .iter()
        .map(|(label, definition)| {
            let value = definition
                .as_ref()
                .map_or(Value::Null, |text| Value::String(text.clone()));
            (label.clone(), value)
        })
        .collect::<Map<_, _>>();
    let mut questions = Map::new();
    questions.insert(
        question.id.to_string(),
        json!({
            "type": "choice",
            "instructions": question.instructions,
            "criteria": criteria,
        }),
    );
    json!({
        "model": model,
        "state": state,
        "questions": questions,
    })
}

/// One parsed answer: the raw choice label (checked against the caller's labels
/// elsewhere), its confidence, a plain model id if the answer carried one, and
/// the SHA-256 of the raw body it was read from.
#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceAnswer {
    pub choice: String,
    pub confidence: f64,
    pub model: Option<String>,
    pub body_sha256: String,
}

/// Parses `answers.<id>.{choice, confidence}` from the raw response bytes. The
/// body digest covers those bytes, before any decoding, so a byte the lossy
/// decode rewrites is still counted. A missing field, a non-finite confidence,
/// or one outside `0..=1` is a parse failure. The label is not checked here. The
/// response model is recorded only when it is a short identifier-shaped id; a
/// repo-style id with `/` becomes `None`.
pub fn parse_choice_answer(body: &[u8], question_id: &str) -> Result<ChoiceAnswer, SystemOneError> {
    let body_sha256 = format!("{:x}", Sha256::digest(body));
    // The bytes are decoded lossily exactly as `reqwest::Response::text` does
    // without its `charset` feature, so parsing rules are unchanged; only the
    // digest now covers the raw bytes.
    let text = String::from_utf8_lossy(body);
    let value: Value = serde_json::from_str(&text).map_err(|_| SystemOneError::Parse)?;
    let answer = value
        .get("answers")
        .and_then(|answers| answers.get(question_id))
        .ok_or(SystemOneError::Parse)?;
    let choice = answer
        .get("choice")
        .and_then(Value::as_str)
        .ok_or(SystemOneError::Parse)?
        .to_string();
    let confidence = answer
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|confidence| confidence.is_finite() && (0.0..=1.0).contains(confidence))
        .ok_or(SystemOneError::Parse)?;
    Ok(ChoiceAnswer {
        choice,
        confidence,
        model: value
            .get("model")
            .and_then(Value::as_str)
            .filter(|model| is_plain_model_id(model))
            .map(str::to_string),
        body_sha256,
    })
}

/// Only a short identifier-shaped model id is recorded; anything else from the
/// remote side is dropped rather than echoed into events.
fn is_plain_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.chars().count() <= MAX_MODEL_ID_CHARS
        && model
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_' | ':'))
}

/// A `/v1/systemone` endpoint, model, timeout, and optional key.
pub struct SystemOneClient {
    endpoint: String,
    model: String,
    timeout: Duration,
    auth: Option<String>,
}

impl fmt::Debug for SystemOneClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The endpoint and model are configuration values that may carry a query
        // or a synthetic id; Debug shows only that they are set, never the text.
        formatter
            .debug_struct("SystemOneClient")
            .field("endpoint", &"<configured>")
            .field("model", &"<configured>")
            .field("timeout", &self.timeout)
            .field("auth", &self.auth.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl SystemOneClient {
    pub fn new(
        endpoint: impl Into<String>,
        model: impl Into<String>,
        timeout: Duration,
        auth: Option<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            model: model.into(),
            timeout,
            auth,
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Sends the question and parses the answer with a fresh, uncancelled token.
    /// A timeout is `Timeout`; a cancelled wait is `Cancelled`; any other
    /// transport failure is `Http`.
    pub fn ask_choice(
        &self,
        state: &str,
        question: &ChoiceQuestion<'_>,
    ) -> Result<ChoiceAnswer, SystemOneError> {
        self.ask_choice_with_cancel(state, question, &CancelToken::default())
    }

    /// Sends the question with the caller's cancel token, so a caller that owns
    /// one can stop the wait. Dropping the in-flight request closes its socket,
    /// and the wait returns `Cancelled`.
    pub fn ask_choice_with_cancel(
        &self,
        state: &str,
        question: &ChoiceQuestion<'_>,
        cancel: &CancelToken,
    ) -> Result<ChoiceAnswer, SystemOneError> {
        let call = HttpCall::new(cancel).map_err(|_| SystemOneError::Http)?;
        let body = choice_body(state, &self.model, question);
        // The client is built inside the call's runtime, which its timers need.
        let response = call
            .run(async {
                let mut request = reqwest::Client::builder()
                    .connect_timeout(self.timeout)
                    .timeout(self.timeout)
                    .pool_max_idle_per_host(0)
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?
                    .post(&self.endpoint);
                if let Some(auth) = &self.auth {
                    request = request.bearer_auth(auth);
                }
                request.json(&body).send().await
            })
            .map_err(|_| SystemOneError::Cancelled)?
            .map_err(failure_from)?;
        if !response.status().is_success() {
            return Err(SystemOneError::Http);
        }
        let bytes = call
            .run(response.bytes())
            .map_err(|_| SystemOneError::Cancelled)?
            .map_err(failure_from)?;
        parse_choice_answer(&bytes, question.id)
    }
}

fn failure_from(error: reqwest::Error) -> SystemOneError {
    if error.is_timeout() {
        SystemOneError::Timeout
    } else {
        SystemOneError::Http
    }
}
