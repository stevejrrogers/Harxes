//! OpenAI-compatible Chat Completions driven adapter with native tool-calling
//! support. Also used for LiteLLM and other OpenAI-compatible proxies.

use async_trait::async_trait;
use harxes_core_domain::domain::value_objects::{
    ImageRef, Message, ProviderId, Role, TokenUsage, ToolCall, ToolSpec,
};
use harxes_core_domain::ports::{AgentResponse, ApiKeyPort, LlmError, LlmPort, TextDeltaSink};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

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
    content: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<RequestToolCall<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
}

/// Build the OpenAI wire representation of a domain message.
fn to_api_message(m: &Message) -> ApiMessage<'_> {
    match m.role {
        Role::System => ApiMessage {
            role: "system",
            content: Some(m.content.as_str().into()),
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
        },
        Role::User => ApiMessage {
            role: "user",
            content: Some(if m.images.is_empty() {
                m.content.as_str().into()
            } else {
                image_parts(&m.content, &m.images)
            }),
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
        },
        Role::Tool => ApiMessage {
            role: "tool",
            content: Some(m.content.as_str().into()),
            tool_calls: vec![],
            tool_call_id: m.tool_call_id.as_deref(),
            reasoning_content: None,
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
                Some(m.content.as_str().into())
            };
            ApiMessage {
                role: "assistant",
                content,
                tool_calls: calls,
                tool_call_id: None,
                reasoning_content: m.reasoning.as_deref().and_then(kept_thought),
            }
        }
        Role::Assistant => ApiMessage {
            role: "assistant",
            content: Some(m.content.as_str().into()),
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
        },
    }
}

/// The thinking behind a step, for servers that want it back.
fn keep_thought(thought: &str) -> Option<String> {
    let thought = thought.trim();
    (!thought.is_empty()).then(|| serde_json::json!({ "chat_thought": thought }).to_string())
}

fn kept_thought(kept: &str) -> Option<String> {
    let kept: Value = serde_json::from_str(kept).ok()?;
    kept.get("chat_thought")?.as_str().map(str::to_string)
}

/// Text and images as one message body.
fn image_parts(text: &str, images: &[ImageRef]) -> Value {
    let images = images.iter().map(|image| match super::image_data(image) {
        Some(data) => {
            let url = format!("data:{};base64,{data}", image.media_type);
            serde_json::json!({ "type": "image_url", "image_url": { "url": url } })
        }
        None => serde_json::json!({ "type": "text", "text": super::IMAGE_GONE }),
    });
    let text = serde_json::json!({ "type": "text", "text": text });
    images.chain([text]).collect()
}

fn to_api_messages(messages: &[Message]) -> Vec<ApiMessage<'_>> {
    let mut out = Vec::with_capacity(messages.len());
    // Tool messages hold only text here, so their images follow the last of
    // them as a user message.
    let mut images = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        out.push(to_api_message(message));
        if message.role != Role::Tool {
            continue;
        }
        images.extend(message.images.iter().cloned());
        let more = messages
            .get(index + 1)
            .is_some_and(|m| m.role == Role::Tool);
        if !more && !images.is_empty() {
            out.push(ApiMessage {
                role: "user",
                content: Some(image_parts(
                    "[Automatic note, not from the user] Images from the tool results above.",
                    &images,
                )),
                tool_calls: vec![],
                tool_call_id: None,
                reasoning_content: None,
            });
            images.clear();
        }
    }
    out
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
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<Value>,
}

/// OpenRouter caches prompts for Claude only when asked to; a cached prompt
/// costs a tenth. Other services may refuse the field.
fn cache_control(base_url: &str, model: &str) -> Option<Value> {
    let claude = model.trim_start_matches('~').starts_with("anthropic/");
    (claude && base_url.starts_with("https://openrouter.ai/"))
        .then(|| serde_json::json!({ "type": "ephemeral" }))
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

/// Hidden reasoning, under either of the names compatible providers use.
fn reasoning_text(message: &Value) -> Option<&str> {
    ["reasoning_content", "reasoning"]
        .iter()
        .find_map(|key| message.get(key)?.as_str())
}

/// Some models put their whole answer in the reasoning channel. Its end is
/// where the answer is.
fn answer_from_reasoning(reasoning: &str) -> String {
    const MAX_CHARS: usize = 4_000;
    let reasoning = reasoning.trim();
    let skip = reasoning.chars().count().saturating_sub(MAX_CHARS);
    reasoning.chars().skip(skip).collect()
}

fn token_usage(reported: &Value) -> TokenUsage {
    let count = |path: &str| reported.pointer(path).and_then(Value::as_u64).unwrap_or(0);
    TokenUsage::new(count("/prompt_tokens"), count("/completion_tokens"))
        .with_cache(
            count("/prompt_tokens_details/cached_tokens"),
            count("/prompt_tokens_details/cache_write_tokens"),
        )
        // OpenRouter says what it charged, in US dollars.
        .with_billed_usd(reported.get("cost").and_then(Value::as_f64))
}

fn process_stream_event(
    data: &str,
    content: &mut String,
    reasoning: &mut String,
    tool_calls: &mut BTreeMap<usize, PendingToolCall>,
    usage: &mut Option<TokenUsage>,
    on_delta: &TextDeltaSink,
) -> Result<(), LlmError> {
    if data == "[DONE]" {
        return Ok(());
    }
    let value: Value = serde_json::from_str(data)
        .map_err(|error| LlmError::Request(format!("invalid OpenAI stream event: {error}")))?;

    if let Some(reason) = value.pointer("/error/message").and_then(Value::as_str) {
        return Err(LlmError::Request(format!("the reply failed: {reason}")));
    }

    if let Some(tokens) = value.get("usage") {
        *usage = Some(token_usage(tokens));
    }

    let Some(choice) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
    else {
        return Ok(());
    };
    let cut_short = choice.get("finish_reason").and_then(Value::as_str) == Some("length");
    if cut_short && !tool_calls.is_empty() {
        return Err(LlmError::Request(
            "response truncated at max_tokens mid tool call".into(),
        ));
    }
    let Some(delta) = choice.get("delta") else {
        return Ok(());
    };
    if let Some(text) = reasoning_text(delta) {
        reasoning.push_str(text);
    }
    if let Some(text) = delta.get("content").and_then(Value::as_str) {
        content.push_str(text);
        // Reported text rules out a retry, so an empty piece must not count.
        if !text.is_empty() {
            on_delta(text.to_string());
        }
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
    usage: Value,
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
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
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

/// OpenAI Chat Completions API driven adapter with native tool-calling.
pub struct OpenAiClient {
    http: reqwest::Client,
    base_url: String,
    api_key: Arc<dyn ApiKeyPort>,
    effort: super::Effort,
    /// Whether the model gets its own thinking back between tool calls.
    returns_thought: bool,
}

impl OpenAiClient {
    pub fn new(base_url: impl Into<String>, api_key: Arc<dyn ApiKeyPort>) -> Self {
        Self {
            // A stalled connection must not hang the agent forever.
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .read_timeout(std::time::Duration::from_secs(120))
                .build()
                .unwrap_or_default(),
            // `base_url` is a FULL endpoint URL; do not append path.
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            effort: Default::default(),
            returns_thought: false,
        }
    }

    /// For our own engine; other services may refuse the field.
    pub fn with_thought_returned(mut self) -> Self {
        self.returns_thought = true;
        self
    }

    fn api_messages<'a>(&self, messages: &'a [Message]) -> Vec<ApiMessage<'a>> {
        let mut messages = to_api_messages(messages);
        if !self.returns_thought {
            for message in &mut messages {
                message.reasoning_content = None;
            }
        }
        messages
    }

    fn thought(&self, thought: &str) -> Option<String> {
        keep_thought(thought).filter(|_| self.returns_thought)
    }

    pub fn with_effort(mut self, level: Option<String>) -> Self {
        // Chat Completions has no level above `xhigh`.
        let level = level.map(|level| match level.as_str() {
            "max" => "xhigh".to_string(),
            _ => level,
        });
        self.effort = super::Effort::new(level);
        self
    }

    async fn send(
        &self,
        provider: &ProviderId,
        body: &RequestBody<'_>,
    ) -> Result<reqwest::Response, LlmError> {
        let mut request = serde_json::to_value(body)
            .map_err(|error| LlmError::Request(format!("invalid request: {error}")))?;
        if let Some(level) = self.effort.for_model(body.model) {
            request["reasoning_effort"] = level.into();
        }
        loop {
            let response = self
                .http
                .post(&self.base_url)
                .bearer_auth(super::key(&self.api_key).await?)
                .json(&request)
                .send()
                .await
                .map_err(|error| LlmError::Request(format!("transport error: {error}")))?;
            let error = match super::checked(provider, response).await {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            // Leave out an effort the model does not know, rather than fail.
            let sent = request.get("reasoning_effort").is_some();
            if !sent || !super::blames(&error, "effort") {
                return Err(error);
            }
            self.effort.forget_for(body.model);
            if let Some(request) = request.as_object_mut() {
                request.remove("reasoning_effort");
            }
        }
    }
}

#[async_trait]
impl LlmPort for OpenAiClient {
    async fn models(&self) -> Result<Vec<(String, String)>, LlmError> {
        let request = self.http.get(super::models::url_for(&self.base_url));
        super::models::fetch(request.bearer_auth(super::key(&self.api_key).await?)).await
    }

    async fn generate(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[harxes_core_domain::domain::value_objects::ToolSpec],
        temperature: Option<f64>,
    ) -> Result<AgentResponse, LlmError> {
        let api_messages = self.api_messages(messages);
        let body = RequestBody {
            model: model_id,
            messages: api_messages,
            temperature,
            tools: build_tools(tools),
            stream: false,
            stream_options: None,
            cache_control: cache_control(&self.base_url, model_id),
        };
        let resp = self.send(provider, &body).await?;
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
                let mut content = choice.message.content.unwrap_or_default();
                let reasoning = choice.message.reasoning_content;
                let reasoning = reasoning.or(choice.message.reasoning).unwrap_or_default();
                if content.trim().is_empty() && choice.message.tool_calls.is_empty() {
                    content = answer_from_reasoning(&reasoning);
                }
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
                    usage: token_usage(&rb.usage),
                    reasoning: self.thought(&reasoning),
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
            messages: self.api_messages(messages),
            temperature,
            tools: build_tools(tools),
            stream: true,
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
            cache_control: cache_control(&self.base_url, model_id),
        };
        let response = self.send(provider, &body).await?;

        let mut content = String::new();
        let mut reasoning = String::new();
        let mut pending_tools = BTreeMap::new();
        let mut reported_usage = None;
        crate::sse::read_data_events(response, |data| {
            process_stream_event(
                data,
                &mut content,
                &mut reasoning,
                &mut pending_tools,
                &mut reported_usage,
                &on_delta,
            )
        })
        .await?;
        if content.trim().is_empty() && pending_tools.is_empty() && !reasoning.trim().is_empty() {
            content = answer_from_reasoning(&reasoning);
            on_delta(content.clone());
        }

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
        let usage = reported_usage.unwrap_or_else(|| {
            let output_bytes = content.len()
                + tool_calls
                    .iter()
                    .map(|call| call.name.len() + call.arguments.len())
                    .sum::<usize>();
            TokenUsage::new(
                estimate_tokens(messages, tools),
                (output_bytes.div_ceil(3)) as u64,
            )
        });

        Ok(AgentResponse {
            content,
            usage,
            tool_calls,
            reasoning: self.thought(&reasoning),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[test]
    fn thinking_goes_back_only_where_it_is_wanted() {
        let call = ToolCall {
            id: "c".into(),
            name: "Read".into(),
            arguments: "{}".into(),
        };
        let client = || OpenAiClient::new("http://x/v1/chat/completions", Arc::new(String::new()));
        let ours = client().with_thought_returned();
        assert_eq!(client().thought("look first"), None);
        let step = [
            Message::assistant_with_tools(vec![call]).with_reasoning(ours.thought("look first"))
        ];
        let sent =
            |client: &OpenAiClient| serde_json::to_value(client.api_messages(&step)).unwrap();
        assert_eq!(sent(&ours)[0]["reasoning_content"], "look first");
        assert!(sent(&client())[0].get("reasoning_content").is_none());
    }

    #[test]
    fn an_error_within_the_stream_is_told() {
        let ignore: TextDeltaSink = Arc::new(|_| {});
        let event = r#"{"error":{"code":500,"message":"out of memory"}}"#;
        let (mut text, mut thought) = (String::new(), String::new());
        let (mut calls, mut usage) = (BTreeMap::new(), None);
        let read = process_stream_event(
            event,
            &mut text,
            &mut thought,
            &mut calls,
            &mut usage,
            &ignore,
        );
        assert!(read.unwrap_err().to_string().contains("out of memory"));
    }

    #[tokio::test]
    async fn an_answer_given_only_as_reasoning_is_kept() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 4096]).await;
            let event =
                json!({"choices":[{"delta":{"content":"","reasoning_content":"It is 4."}}]});
            let reply = format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\ndata: {event}\n\n");
            stream.write_all(reply.as_bytes()).await.unwrap();
        });
        let deltas = Arc::new(Mutex::new(Vec::new()));
        let captured = deltas.clone();
        let reply = OpenAiClient::new(url, Arc::new("key".to_string()))
            .generate_stream(
                &ProviderId::new("p").unwrap(),
                "m",
                &[Message::new(Role::User, "2+2?")],
                &[],
                None,
                Arc::new(move |text| captured.lock().unwrap().push(text)),
            )
            .await
            .unwrap();
        assert_eq!(reply.content, "It is 4.");
        assert_eq!(*deltas.lock().unwrap(), ["It is 4."]);
    }

    #[test]
    fn images_from_tools_follow_all_results() {
        let image = ImageRef {
            path: "/gone.png".into(),
            media_type: "image/png".into(),
        };
        let messages = [
            Message::tool_result("1", "a").with_images(vec![image.clone()]),
            Message::tool_result("2", "b"),
            Message::new(Role::User, "and this?").with_images(vec![image]),
            Message::new(Role::User, "plain"),
        ];
        let sent = serde_json::to_value(to_api_messages(&messages)).unwrap();
        let roles: Vec<&str> = (0..5).map(|i| sent[i]["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["tool", "tool", "user", "user", "user"]);
        assert_eq!(sent[2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(sent[3]["content"][1]["text"], "and this?");
        assert_eq!(sent[4]["content"], "plain");
    }

    #[test]
    fn only_the_end_of_long_reasoning_is_kept() {
        let text = format!("{}é", "x".repeat(5_000));
        let answer = answer_from_reasoning(&text);
        assert_eq!(answer.chars().count(), 4_000);
        assert!(answer.ends_with('é'));
    }

    #[test]
    fn a_tool_call_cut_short_is_an_error() {
        let mut calls = BTreeMap::from([(0, PendingToolCall::default())]);
        let result = process_stream_event(
            &json!({"choices":[{"delta":{},"finish_reason":"length"}]}).to_string(),
            &mut String::new(),
            &mut String::new(),
            &mut calls,
            &mut None,
            &(Arc::new(|_| {}) as TextDeltaSink),
        );
        assert!(result.is_err());
    }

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
            &mut String::new(),
            &mut tool_calls,
            &mut usage,
            &on_delta,
        )
        .unwrap();
        process_stream_event(
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_","function":{"name":"workspace_","arguments":"{\"path\":"}}]}}]}).to_string(),
            &mut content,
            &mut String::new(),
            &mut tool_calls,
            &mut usage,
            &on_delta,
        )
        .unwrap();
        process_stream_event(
            &json!({"choices":[{"delta":{"content":"world","tool_calls":[{"index":0,"id":"1","function":{"name":"read","arguments":"\"src/lib.rs\"}"}}]}}]}).to_string(),
            &mut content,
            &mut String::new(),
            &mut tool_calls,
            &mut usage,
            &on_delta,
        )
        .unwrap();
        process_stream_event(
            &json!({"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3,"cost":0.5}})
                .to_string(),
            &mut content,
            &mut String::new(),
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
        assert_eq!(
            usage,
            Some(TokenUsage::new(7, 3).with_billed_usd(Some(0.5)))
        );
        assert_eq!(*deltas.lock().unwrap(), ["Hello ", "world"]);
    }

    #[test]
    fn only_claude_on_openrouter_is_asked_to_cache() {
        let openrouter = "https://openrouter.ai/api/v1/chat/completions";
        assert!(cache_control(openrouter, "anthropic/claude-haiku-4.5").is_some());
        assert!(cache_control(openrouter, "openai/gpt-6.2-sol").is_none());
        let local = "http://localhost:4000/v1/chat/completions";
        assert!(cache_control(local, "anthropic/claude-haiku-4.5").is_none());
    }

    #[test]
    fn usage_includes_caching_and_the_charge() {
        let reported = json!({"prompt_tokens":100,"completion_tokens":5,"cost":0.002,
            "prompt_tokens_details":{"cached_tokens":60,"cache_write_tokens":30}});
        let expected = TokenUsage::new(100, 5).with_cache(60, 30);
        assert_eq!(
            token_usage(&reported),
            expected.with_billed_usd(Some(0.002))
        );
        assert_eq!(token_usage(&Value::Null), TokenUsage::default());
    }
}
