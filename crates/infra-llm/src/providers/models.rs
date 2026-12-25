//! The models a key can use.

use harxes_core_domain::ports::LlmError;
use serde_json::Value;

/// The list belonging to a chat endpoint such as `.../v1/chat/completions`.
pub(super) fn url_for(endpoint: &str) -> String {
    let endpoint = endpoint.trim_end_matches('/');
    let base = ["/chat/completions", "/responses", "/messages"]
        .iter()
        .find_map(|path| endpoint.strip_suffix(path))
        .unwrap_or(endpoint);
    format!("{base}/models")
}

pub(super) async fn fetch(
    request: reqwest::RequestBuilder,
) -> Result<Vec<(String, String)>, LlmError> {
    let failed = |error: reqwest::Error| LlmError::Request(format!("transport error: {error}"));
    let response = request
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(failed)?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(LlmError::Request(super::refusal(status.as_u16(), &body)));
    }
    Ok(parse(&response.json().await.map_err(failed)?))
}

/// Read the list in the shapes OpenAI, ChatGPT plans, Anthropic, Gemini and
/// OpenRouter send.
fn parse(reply: &Value) -> Vec<(String, String)> {
    let list = reply["data"].as_array().or(reply["models"].as_array());
    let text = |item: &Value, keys: &[&str]| {
        let found = keys.iter().find_map(|key| item[*key].as_str());
        found.map(str::to_string)
    };
    list.into_iter()
        .flatten()
        .filter(|item| item["visibility"].as_str().is_none_or(|v| v == "list"))
        .filter_map(|item| {
            let id = text(item, &["id", "slug"])?;
            let id = id.strip_prefix("models/").unwrap_or(&id).to_string();
            let name = text(item, &["display_name", "name"]).unwrap_or_else(|| id.clone());
            writes_text(&id).then_some((id, name))
        })
        .collect()
}

/// Leave out what only makes pictures, sound or vectors.
fn writes_text(id: &str) -> bool {
    const OTHER: [&str; 13] = [
        "embedding",
        "whisper",
        "tts",
        "dall-e",
        "image",
        "audio",
        "realtime",
        "transcribe",
        "moderation",
        "sora",
        "imagen",
        "veo-",
        "babbage",
    ];
    !OTHER.iter().any(|kind| id.contains(kind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_lists_of_every_provider_are_read() {
        assert_eq!(
            url_for("http://localhost:4000/v1/chat/completions/"),
            "http://localhost:4000/v1/models"
        );
        assert_eq!(url_for("https://a.b/v1/messages"), "https://a.b/v1/models");
        let pair = |id: &str, name: &str| (id.to_string(), name.to_string());
        let gemini =
            json!({"data": [{"id": "models/gemini-x"}, {"id": "models/gemini-embedding-2"}]});
        assert_eq!(parse(&gemini), [pair("gemini-x", "gemini-x")]);
        let plan = json!({"models": [
            {"slug": "gpt-a", "display_name": "GPT A", "visibility": "list"},
            {"slug": "gpt-b", "display_name": "GPT B", "visibility": "hide"}
        ]});
        assert_eq!(parse(&plan), [pair("gpt-a", "GPT A")]);
        assert_eq!(parse(&json!({})), []);
    }
}
