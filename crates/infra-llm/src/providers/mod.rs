pub mod anthropic;
pub mod openai;
pub mod responses;

use harxes_core_domain::domain::value_objects::ProviderId;
use harxes_core_domain::ports::LlmError;

/// A refused request, with the wait the provider asks for when it names one.
fn rate_limited(response: &reqwest::Response) -> LlmError {
    let header = response.headers().get(reqwest::header::RETRY_AFTER);
    LlmError::RateLimited {
        retry_after: header.and_then(|value| value.to_str().ok()?.trim().parse().ok()),
    }
}

/// Turn a refusal into an error that says why.
async fn checked(
    provider: &ProviderId,
    response: reqwest::Response,
) -> Result<reqwest::Response, LlmError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    match status.as_u16() {
        429 => Err(rate_limited(&response)),
        401 | 403 => Err(LlmError::Auth {
            provider: provider.clone(),
        }),
        status @ 500.. => Err(LlmError::Http { status }),
        status => {
            let body = response.text().await.unwrap_or_default();
            Err(LlmError::Request(refusal(status, &body)))
        }
    }
}

fn refusal(status: u16, body: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let reason = parsed
        .pointer("/error/message")
        .or_else(|| parsed.get("message"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if reason.is_empty() {
        return format!("the provider answered HTTP {status}");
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

        let effort = Effort::new(Some("high".into()));
        effort.forget_for("old");
        assert_eq!(effort.for_model("old"), None);
        assert_eq!(effort.for_model("new"), Some("high"));
    }
}
