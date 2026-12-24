//! OpenAI-compatible Chat Completions driven adapter with native tool-calling
//! support. Also used for LiteLLM and other OpenAI-compatible proxies.

use async_trait::async_trait;
use harxes_core_domain::domain::value_objects::{
    Message, ProviderId, Role, TokenUsage, ToolCall, ToolSpec,
};
use harxes_core_domain::ports::{AgentResponse, LlmError, LlmPort, TextDeltaSink};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Serialize)]
struct FunctionDef<'a> {
    name: &'a str,
    description: &'a str,
    parameters: serde_json::Value,
}

#[derive(Serialize)]
struct ToolDef<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: FunctionDef<'a>,
}

#[derive(Serialize)]
struct RequestToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: RequestFunction<'a>,
}

#[derive(Serialize)]
struct RequestFunction<'a> {
    name: &'a str,
    arguments: &'a str,
}

#[derive(Serialize)]
struct ApiMessage<'a> {
    role: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<RequestToolCall<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
}

/// Build the OpenAI wire representation of a domain message.
fn to_api_message(m: &Message) -> ApiMessage<'_> {
    match m.role {
        Role::System => ApiMessage {
            role: "system",
            content: Some(m.content.clone()),
            tool_calls: vec![],
            tool_call_id: None,
        },
        Role::User => ApiMessage {
            role: "user",
            content: Some(m.content.clone()),
            tool_calls: vec![],
            tool_call_id: None,
        },
        Role::Tool => ApiMessage {
            role: "tool",
            content: Some(m.content.clone()),
            tool_calls: vec![],
            tool_call_id: m.tool_call_id.as_deref(),
        },
        Role::Assistant if !m.tool_calls.is_empty() => {
            let calls = m
                .tool_calls
                .iter()
                .map(|c| RequestToolCall {
                    id: &c.id,
                    kind: "function",
                    function: RequestFunction {
                        name: &c.name,
                        arguments: &c.arguments,
                    },
                })
                .collect();
            // content may carry a preamble; keep it if present
            let content = if m.content.is_empty() {
                None
            } else {
                Some(m.content.clone())
            };
            ApiMessage {
                role: "assistant",
                content,
                tool_calls: calls,
                tool_call_id: None,
            }
        }
        Role::Assistant => ApiMessage {
            role: "assistant",
            content: Some(m.content.clone()),
            tool_calls: vec![],
            tool_call_id: None,
        },
    }
}

fn build_tools(tools: &[ToolSpec]) -> Vec<ToolDef<'_>> {
    tools
        .iter()
        .map(|t| ToolDef {
            kind: "function",
            function: FunctionDef {
                name: &t.id,
                description: &t.description,
                parameters: t.parameters.clone(),
            },
        })
        .collect()
}

#[derive(Serialize)]
struct RequestBody<'a> {
    model: &'a str,
    messages: Vec<ApiMessage<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ToolDef<'a>>,
    #[serde(skip_serializing_if = "is_false")]
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

fn estimate_tokens(messages: &[Message], tools: &[ToolSpec]) -> u64 {
    let message_bytes = messages
        .iter()
        .map(|message| {
            message.content.len()
                + message
                    .tool_calls
                    .iter()
                    .map(|call| call.name.len() + call.arguments.len())
                    .sum::<usize>()
        })
        .sum::<usize>();
    let tool_bytes = tools
        .iter()
        .map(|tool| tool.id.len() + tool.description.len())
        .sum::<usize>();
    ((message_bytes + tool_bytes).saturating_add(2) / 3) as u64
}

fn process_stream_event(
    data: &str,
    content: &mut String,
    tool_calls: &mut BTreeMap<usize, PendingToolCall>,
    usage: &mut Option<(u64, u64)>,
    on_delta: &TextDeltaSink,
) -> Result<(), LlmError> {
    if data == "[DONE]" {
        return Ok(());
    }
    let value: Value = serde_json::from_str(data)
        .map_err(|error| LlmError::Request(format!("invalid OpenAI stream event: {error}")))?;

    if let Some(tokens) = value.get("usage") {
        let input = tokens
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = tokens
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        *usage = Some((input, output));
    }

    let Some(choice) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
    else {
        return Ok(());
    };
    let Some(delta) = choice.get("delta") else {
        return Ok(());
    };
    if let Some(text) = delta.get("content").and_then(Value::as_str) {
        content.push_str(text);
        on_delta(text.to_string());
    }
    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
        for (position, call) in calls.iter().enumerate() {
            let index = call
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .unwrap_or(position);
            let pending = tool_calls.entry(index).or_default();
            // OpenAI streams id/name fragments to concatenate, but some
            // compatible proxies resend the full value on every chunk —
            // appending those would yield "call_1call_1". A chunk equal to
            // what we already have is a resend, not a fragment.
            if let Some(id) = call.get("id").and_then(Value::as_str) {
                if pending.id != id {
                    pending.id.push_str(id);
                }
            }
            if let Some(function) = call.get("function") {
                if let Some(name) = function.get("name").and_then(Value::as_str) {
                    if pending.name != name {
                        pending.name.push_str(name);
                    }
                }
                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                    pending.arguments.push_str(arguments);
                }
            }
        }
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct ResponseBody {
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Usage,
}

#[derive(serde::Deserialize)]
struct Choice {
    message: ResponseMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(serde::Deserialize)]
struct ResponseMessage {
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ResponseToolCall>,
}

#[derive(serde::Deserialize)]
struct ResponseToolCall {
    id: String,
    function: ResponseFunction,
}
#[derive(serde::Deserialize)]
struct ResponseFunction {
    name: String,
    arguments: String,
}

#[derive(serde::Deserialize)]
#[derive(Default)]
struct Usage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

/// OpenAI Chat Completions API driven adapter with native tool-calling.
pub struct OpenAiClient {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
}

impl OpenAiClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            // A stalled connection must not hang the agent forever.
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .read_timeout(std::time::Duration::from_secs(120))
                .build()
                .unwrap_or_default(),
            // `base_url` is a FULL endpoint URL; do not append path.
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }
    fn url(&self) -> String {
        self.base_url.clone()
    }
}

#[async_trait]
impl LlmPort for OpenAiClient {
    async fn generate(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[harxes_core_domain::domain::value_objects::ToolSpec],
        temperature: Option<f64>,
    ) -> Result<AgentResponse, LlmError> {
        let api_messages = messages.iter().map(to_api_message).collect();
        let body = RequestBody {
            model: model_id,
            messages: api_messages,
            temperature,
            tools: build_tools(tools),
            stream: false,
            stream_options: None,
        };
        let resp = match self
            .http
            .post(self.url())
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return Err(LlmError::Request(format!("transport error : {e}"))),
        };
        if resp.status().is_server_error()
            || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
        {
            return Err(LlmError::RateLimited { retry_after: None });
        }
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED
            || resp.status() == reqwest::StatusCode::FORBIDDEN
        {
            return Err(LlmError::Auth {
                provider: provider.clone(),
            });
        }
        if !resp.status().is_success() {
            return Err(LlmError::Http {
                status: resp.status().as_u16(),
            });
        }
        let rb: ResponseBody = resp
            .json()
            .await
            .map_err(|e| LlmError::Request(format!("decode error : {e}")))?;
        let first = rb.choices.into_iter().next();
        match first {
            Some(choice) => {
                // A response cut at the token limit carries truncated tool
                // arguments; running them would corrupt files.
                if choice.finish_reason.as_deref() == Some("length")
                    && !choice.message.tool_calls.is_empty()
                {
                    return Err(LlmError::Request(
                        "response truncated at max_tokens mid tool call".into(),
                    ));
                }
                let content = choice.message.content.unwrap_or_default();
                let tool_calls = choice
                    .message
                    .tool_calls
                    .into_iter()
                    .map(|tc| ToolCall {
                        id: tc.id,
                        name: tc.function.name,
                        arguments: tc.function.arguments,
                    })
                    .collect();
                Ok(AgentResponse {
                    content,
                    usage: TokenUsage::new(rb.usage.prompt_tokens, rb.usage.completion_tokens),
                    tool_calls,
                })
            }
            None => Err(LlmError::Request(
                "provider returned no choices (HTTP 200 error body?)".into(),
            )),
        }
    }

    async fn generate_stream(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        temperature: Option<f64>,
        on_delta: TextDeltaSink,
    ) -> Result<AgentResponse, LlmError> {
        let body = RequestBody {
            model: model_id,
            messages: messages.iter().map(to_api_message).collect(),
            temperature,
            tools: build_tools(tools),
            stream: true,
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
        };
        let response = self
            .http
            .post(self.url())
            .bearer_auth(&self.api_key)
            .header("accept", "text/event-stream")
            .json(&body)
            .send()
            .await
            .map_err(|error| LlmError::Request(format!("transport error: {error}")))?;

        if response.status().is_server_error()
            || response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
        {
            return Err(LlmError::RateLimited { retry_after: None });
        }
        if response.status() == reqwest::StatusCode::UNAUTHORIZED
            || response.status() == reqwest::StatusCode::FORBIDDEN
        {
            return Err(LlmError::Auth {
                provider: provider.clone(),
            });
        }
        if !response.status().is_success() {
            return Err(LlmError::Request(format!("HTTP {}", response.status())));
        }

        let mut content = String::new();
        let mut pending_tools = BTreeMap::new();
        let mut reported_usage = None;
        crate::sse::read_data_events(response, |data| {
            process_stream_event(
                data,
                &mut content,
                &mut pending_tools,
                &mut reported_usage,
                &on_delta,
            )
        })
        .await?;

        let tool_calls = pending_tools
            .into_values()
            .map(|pending| {
                if pending.id.is_empty() || pending.name.is_empty() {
                    return Err(LlmError::Request(
                        "OpenAI stream returned an incomplete tool call.".into(),
                    ));
                }
                Ok(ToolCall {
                    id: pending.id,
                    name: pending.name,
                    arguments: if pending.arguments.is_empty() {
                        "{}".into()
                    } else {
                        pending.arguments
                    },
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (input_tokens, output_tokens) = reported_usage.unwrap_or_else(|| {
            let output_bytes = content.len()
                + tool_calls
                    .iter()
                    .map(|call| call.name.len() + call.arguments.len())
                    .sum::<usize>();
            (
                estimate_tokens(messages, tools),
                (output_bytes.div_ceil(3)) as u64,
            )
        });

        Ok(AgentResponse {
            content,
            usage: TokenUsage::new(input_tokens, output_tokens),
            tool_calls,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[test]
    fn assembles_streamed_text_tool_calls_and_reported_usage() {
        let mut content = String::new();
        let mut tool_calls = BTreeMap::new();
        let mut usage = None;
        let deltas = Arc::new(Mutex::new(Vec::new()));
        let captured = deltas.clone();
        let on_delta: TextDeltaSink = Arc::new(move |text| captured.lock().unwrap().push(text));

        process_stream_event(
            &json!({"choices":[{"delta":{"content":"Hello "}}]}).to_string(),
            &mut content,
            &mut tool_calls,
            &mut usage,
            &on_delta,
        )
        .unwrap();
        process_stream_event(
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_","function":{"name":"workspace_","arguments":"{\"path\":"}}]}}]}).to_string(),
            &mut content,
            &mut tool_calls,
            &mut usage,
            &on_delta,
        )
        .unwrap();
        process_stream_event(
            &json!({"choices":[{"delta":{"content":"world","tool_calls":[{"index":0,"id":"1","function":{"name":"read","arguments":"\"src/lib.rs\"}"}}]}}]}).to_string(),
            &mut content,
            &mut tool_calls,
            &mut usage,
            &on_delta,
        )
        .unwrap();
        process_stream_event(
            &json!({"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3}}).to_string(),
            &mut content,
            &mut tool_calls,
            &mut usage,
            &on_delta,
        )
        .unwrap();

        let call = tool_calls.get(&0).unwrap();
        assert_eq!(content, "Hello world");
        assert_eq!(call.id, "call_1");
        assert_eq!(call.name, "workspace_read");
        assert_eq!(call.arguments, r#"{"path":"src/lib.rs"}"#);
        assert_eq!(usage, Some((7, 3)));
        assert_eq!(*deltas.lock().unwrap(), ["Hello ", "world"]);
    }
}
