pub mod anthropic;
pub mod builtin;
pub mod local;
pub mod openai;
pub mod responses;

mod models;

use std::sync::Arc;

use harxes_core_domain::domain::value_objects::ProviderId;
use harxes_core_domain::ports::{ApiKeyPort, LlmError};

pub(crate) async fn key(source: &Arc<dyn ApiKeyPort>) -> Result<String, LlmError> {
    source.api_key().await.map_err(LlmError::Request)
}

/// A refused request, with the wait the provider asks for when it names one.
fn rate_limited(response: &reqwest::Response) -> LlmError {
    let header = response.headers().get(reqwest::header::RETRY_AFTER);
    LlmError::RateLimited {
        retry_after: header.and_then(|value| value.to_str().ok()?.trim().parse().ok()),
    }
}

/// Turn a refusal into an error that says why.
pub(crate) async fn checked(
    provider: &ProviderId,
    response: reqwest::Response,
) -> Result<reqwest::Response, LlmError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let limited = rate_limited(&response);
    let status = status.as_u16();
    // Our own engine tells what went wrong.
    let own = provider.as_str() == "local" && status == 500;
    let body = if matches!(status, 500..) && !own {
        String::new()
    } else {
        response.text().await.unwrap_or_default()
    };
    if let Some(reason) = plan_refusal(&body) {
        return Err(LlmError::Request(reason.into()));
    }
    match status {
        429 => Err(limited),
        // ChatGPT says so when, for one, it does not serve the region; a new
        // sign-in would not help.
        403 if provider.as_str() == "chatgpt" => Err(LlmError::Request(refusal(status, &body))),
        401 | 403 => Err(LlmError::Auth {
            provider: provider.clone(),
        }),
        500 if own => Err(LlmError::Request(refusal(status, &body))),
        status @ 500.. => Err(LlmError::Http { status }),
        status => Err(LlmError::Request(refusal(status, &body))),
    }
}

/// Refusals that concern a ChatGPT plan, which a retry or a new key does not
/// mend.
fn plan_refusal(text: &str) -> Option<&'static str> {
    let reasons = [
        (
            "subscription_sharing_usage_limit_exceeded",
            "your ChatGPT plan's usage limit is reached; wait for it to reset or switch model",
        ),
        (
            "subscription_sharing_user_not_eligible",
            "this ChatGPT account cannot use its plan in other apps",
        ),
        (
            "chatpass_v2",
            "ChatGPT did not grant plan use; sign in again and allow it",
        ),
        (
            "subscription_sharing_invalid_user",
            "the ChatGPT sign-in is no longer valid; sign in again",
        ),
    ];
    let found = reasons.iter().find(|(code, _)| text.contains(code));
    found.map(|(_, reason)| *reason)
}

fn refusal(status: u16, body: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let reason = parsed
        .pointer("/error/message")
        .or_else(|| parsed.get("message"))
        .or_else(|| parsed.get("detail"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if reason.is_empty() {
        return format!("the provider answered HTTP {status}");
    }
    let mut reason = reason.to_string();
    // OpenRouter passes on what the company running the model said.
    if let Some(raw) = parsed.pointer("/error/metadata/raw") {
        let said = match raw.as_str() {
            Some(text) => text.to_string(),
            None => raw.to_string(),
        };
        let name = parsed.pointer("/error/metadata/provider_name");
        let name = name.and_then(serde_json::Value::as_str);
        reason = format!("{reason} ({}: {said})", name.unwrap_or("it said"));
    }
    let reason: String = reason.chars().take(400).collect();
    format!("HTTP {status}: {reason}")
}

/// The chosen effort, and the last model that turned out not to know it.
#[derive(Default)]
struct Effort {
    level: Option<String>,
    unknown_to: std::sync::Mutex<Option<String>>,
}

impl Effort {
    fn new(level: Option<String>) -> Self {
        Self {
            level,
            unknown_to: Default::default(),
        }
    }

    fn for_model(&self, model: &str) -> Option<&str> {
        let unknown = self.unknown_to.lock().unwrap();
        let level = self.level.as_deref()?;
        (unknown.as_deref() != Some(model)).then_some(level)
    }

    fn forget_for(&self, model: &str) {
        *self.unknown_to.lock().unwrap() = Some(model.to_string());
    }
}

/// Whether a request was refused because of `subject`.
fn blames(error: &LlmError, subject: &str) -> bool {
    matches!(error, LlmError::Request(text)
        if text.starts_with("HTTP 4") && text.to_lowercase().contains(subject))
}

/// An image as base64 for a request. None when its file is gone, which must
/// not make the whole chat unusable.
fn image_data(image: &harxes_core_domain::domain::value_objects::ImageRef) -> Option<String> {
    use base64::prelude::{Engine as _, BASE64_STANDARD};
    let bytes = std::fs::read(&image.path).ok()?;
    Some(BASE64_STANDARD.encode(bytes))
}

const IMAGE_GONE: &str = "[an image that was here is no longer available]";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_say_why() {
        let text = refusal(400, r#"{"error":{"message":"effort: not supported"}}"#);
        assert_eq!(text, "HTTP 400: effort: not supported");
        assert!(blames(&LlmError::Request(text), "effort"));
        assert_eq!(refusal(404, "<html>"), "the provider answered HTTP 404");
        let passed_on = r#"{"error":{"message":"Provider returned error",
            "metadata":{"raw":"no such model","provider_name":"Acme"}}}"#;
        assert_eq!(
            refusal(404, passed_on),
            "HTTP 404: Provider returned error (Acme: no such model)"
        );

        let effort = Effort::new(Some("high".into()));
        effort.forget_for("old");
        assert_eq!(effort.for_model("old"), None);
        assert_eq!(effort.for_model("new"), Some("high"));
    }
}
