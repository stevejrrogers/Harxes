use async_trait::async_trait;
use harxes_core_domain::domain::value_objects::{
    Message, ProviderId, Role, TokenUsage, ToolCall, ToolSpec,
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
struct ApiMessage {
    role: &'static str,
    content: Vec<RequestContentBlock>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RequestContentBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: ToolResultContent,
    },
    Image {
        source: ImageSource,
    },
    /// Thinking, exactly as it was received.
    #[serde(untagged)]
    Raw(Value),
}

#[derive(Serialize)]
#[serde(untagged)]
enum ToolResultContent {
    Text(String),
    Blocks(Vec<RequestContentBlock>),
}

#[derive(Serialize)]
struct ImageSource {
    #[serde(rename = "type")]
    kind: &'static str,
    media_type: String,
    data: String,
}

/// A message's images, then its text.
fn with_images(message: &Message) -> Vec<RequestContentBlock> {
    let images = message
        .images
        .iter()
        .map(|image| match super::image_data(image) {
            Some(data) => RequestContentBlock::Image {
                source: ImageSource {
                    kind: "base64",
                    media_type: image.media_type.clone(),
                    data,
                },
            },
            None => RequestContentBlock::Text {
                text: super::IMAGE_GONE.into(),
            },
        });
    let text = RequestContentBlock::Text {
        text: message.content.clone(),
    };
    images.chain([text]).collect()
}

fn to_api_message(message: &Message) -> Result<ApiMessage, String> {
    let (role, mut content) = match message.role {
        Role::User => ("user", with_images(message)),
        Role::Tool => {
            let block = match &message.tool_call_id {
                Some(id) => RequestContentBlock::ToolResult {
                    tool_use_id: id.clone(),
                    content: if message.images.is_empty() {
                        ToolResultContent::Text(message.content.clone())
                    } else {
                        ToolResultContent::Blocks(with_images(message))
                    },
                },
                None => RequestContentBlock::Text {
                    text: message.content.clone(),
                },
            };
            ("user", vec![block])
        }
        Role::Assistant => ("assistant", Vec::new()),
        Role::System => return Err("system messages must be sent separately".into()),
    };

    if message.role == Role::Assistant {
        // None of it when another provider wrote this message.
        let thinking = message.reasoning.as_deref().unwrap_or_default();
        let thinking: Vec<Value> = serde_json::from_str(thinking).unwrap_or_default();
        content.extend(
            thinking
                .into_iter()
                .filter(is_thinking)
                .map(RequestContentBlock::Raw),
        );
        if !message.content.is_empty() {
            content.push(RequestContentBlock::Text {
                text: message.content.clone(),
            });
        }
        for call in &message.tool_calls {
            let input = serde_json::from_str(&call.arguments)
                .map_err(|error| format!("invalid tool arguments for {}: {error}", call.name))?;
            content.push(RequestContentBlock::ToolUse {
                id: call.id.clone(),
                name: call.name.clone(),
                input,
            });
        }
    }

    Ok(ApiMessage { role, content })
}

#[derive(Serialize)]
struct RequestTool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a Value,
}

#[derive(Serialize)]
struct RequestBody<'a> {
    model: &'a str,
    max_tokens: u32,
    system: Option<&'a str>,
    messages: Vec<ApiMessage>,
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<RequestTool<'a>>,
    #[serde(skip_serializing_if = "is_false")]
    stream: bool,
}

#[derive(serde::Deserialize)]
struct ResponseBody {
    content: Vec<Value>,
    usage: Usage,
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(serde::Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
    id: Option<String>,
    name: Option<String>,
    input: Option<Value>,
}

#[derive(serde::Deserialize)]
struct Usage {
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
}

impl Usage {
    /// `input_tokens` leaves out what the cache handled; the total does not.
    fn total(&self) -> TokenUsage {
        let read = self.cache_read_input_tokens.unwrap_or(0);
        let written = self.cache_creation_input_tokens.unwrap_or(0);
        TokenUsage::new(self.input_tokens + read + written, self.output_tokens)
            .with_cache(read, written)
    }
}

/// Mark the end of the system prompt and of the conversation as cacheable, so
/// each step of a turn pays full price only for what is new. The first mark
/// covers the tools too: they come before the system prompt.
fn with_cache_marks(body: &RequestBody) -> Result<Value, LlmError> {
    let mut body = serde_json::to_value(body)
        .map_err(|error| LlmError::Request(format!("invalid request: {error}")))?;
    let mark = serde_json::json!({ "type": "ephemeral" });
    if let Some(system) = body["system"].as_str().filter(|text| !text.is_empty()) {
        body["system"] =
            serde_json::json!([{ "type": "text", "text": system, "cache_control": mark }]);
    }
    let last = body["messages"]
        .as_array_mut()
        .and_then(|messages| messages.last_mut())
        .and_then(|message| message["content"].as_array_mut())
        .and_then(|content| content.last_mut());
    if let Some(block) = last {
        // Empty text cannot carry a mark.
        if block["type"] == "tool_result" || block["text"].as_str().is_some_and(|t| !t.is_empty()) {
            block["cache_control"] = mark;
        }
    }
    Ok(body)
}

#[derive(Default)]
struct PendingToolCall {
    id: Option<String>,
    name: Option<String>,
    initial_input: Option<Value>,
    partial_json: String,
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
    thinking: &mut BTreeMap<usize, Value>,
    input: &mut Option<TokenUsage>,
    output_tokens: &mut Option<u64>,
    on_delta: &TextDeltaSink,
) -> Result<(), LlmError> {
    let value: Value = serde_json::from_str(data)
        .map_err(|error| LlmError::Request(format!("invalid Anthropic stream event: {error}")))?;
    match value.get("type").and_then(Value::as_str) {
        Some("message_start") => {
            let reported = value.pointer("/message/usage").cloned();
            let reported: Option<Usage> =
                reported.and_then(|usage| serde_json::from_value(usage).ok());
            *input = reported.map(|usage| usage.total());
        }
        Some("content_block_start") => {
            if let (Some(index), Some(block)) = (
                value
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|index| usize::try_from(index).ok()),
                value.get("content_block"),
            ) {
                if is_thinking(block) {
                    thinking.insert(index, block.clone());
                }
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let pending = tool_calls.entry(index).or_default();
                    pending.id = block.get("id").and_then(Value::as_str).map(str::to_string);
                    pending.name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    pending.initial_input = block.get("input").cloned();
                }
            }
        }
        Some("content_block_delta") => {
            let index = value
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok());
            if let Some(delta) = value.get("delta") {
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            content.push_str(text);
                            on_delta(text.to_string());
                        }
                    }
                    Some(kind @ ("thinking_delta" | "signature_delta")) => {
                        let field = kind.trim_end_matches("_delta");
                        let block = index.and_then(|index| thinking.get_mut(&index));
                        if let (Some(block), Some(more)) = (block, delta[field].as_str()) {
                            let so_far = block[field].as_str().unwrap_or_default();
                            block[field] = format!("{so_far}{more}").into();
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(index) = index {
                            if let Some(partial_json) =
                                delta.get("partial_json").and_then(Value::as_str)
                            {
                                tool_calls
                                    .entry(index)
                                    .or_default()
                                    .partial_json
                                    .push_str(partial_json);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Some("message_delta") => {
            let stop = value.pointer("/delta/stop_reason").and_then(Value::as_str);
            // A tool call cut short is broken JSON, and would make every later
            // request with this history fail.
            if stop == Some("max_tokens") && !tool_calls.is_empty() {
                return Err(LlmError::Request(
                    "response truncated at max_tokens mid tool call".into(),
                ));
            }
            *output_tokens = value
                .get("usage")
                .and_then(|usage| usage.get("output_tokens"))
                .and_then(Value::as_u64);
        }
        Some("error") => {
            let message = value
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown streaming error");
            return Err(LlmError::Request(format!(
                "Anthropic stream error: {message}"
            )));
        }
        _ => {}
    }
    Ok(())
}

/// Enough for a large file in one `Write`; every current model allows it.
const DEFAULT_MAX_TOKENS: u32 = 32_000;
/// Thinking counts toward the limit, so hard thinking needs more room.
const HARD_THINKING_MAX_TOKENS: u32 = 64_000;

/// Anthropic Messages API driven adapter.
pub struct AnthropicClient {
    http: reqwest::Client,
    base_url: String,
    api_key: Arc<dyn ApiKeyPort>,
    effort: super::Effort,
}

impl AnthropicClient {
    pub fn new(base_url: impl Into<String>, api_key: Arc<dyn ApiKeyPort>) -> Self {
        Self {
            // A stalled connection must not hang the agent forever.
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .read_timeout(std::time::Duration::from_secs(120))
                .build()
                .unwrap_or_default(),
            // `base_url` is a FULL endpoint URL (e.g. .../v1/messages).
            // Do NOT append any path here to avoid double-path bugs.
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            effort: Default::default(),
        }
    }

    pub fn with_effort(mut self, level: Option<String>) -> Self {
        self.effort = super::Effort::new(level);
        self
    }

    /// Send a request. What the model does not accept is left out once, rather
    /// than failing the whole chat.
    async fn send(
        &self,
        provider: &ProviderId,
        body: &RequestBody<'_>,
    ) -> Result<reqwest::Response, LlmError> {
        let mut request = with_cache_marks(body)?;
        if let Some(level) = self.effort.for_model(body.model) {
            request["output_config"] = serde_json::json!({ "effort": level });
            if matches!(level, "xhigh" | "max") {
                request["max_tokens"] = HARD_THINKING_MAX_TOKENS.into();
            }
        }
        loop {
            let response = self
                .http
                .post(&self.base_url)
                .header("x-api-key", super::key(&self.api_key).await?)
                .header("anthropic-version", "2023-06-01")
                .json(&request)
                .send()
                .await
                .map_err(|error| LlmError::Request(format!("transport error: {error}")))?;
            let error = match super::checked(provider, response).await {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            if super::blames(&error, "effort") && request.get("output_config").is_some() {
                self.effort.forget_for(body.model);
                if let Some(request) = request.as_object_mut() {
                    request.remove("output_config");
                }
            } else if !(super::blames(&error, "thinking") && drop_thinking(&mut request)) {
                return Err(error);
            }
        }
    }
}

/// Take all earlier thinking out of a request. Leaving out only some of it is
/// refused; leaving out all of it is not. False when there was none.
fn drop_thinking(request: &mut Value) -> bool {
    let mut dropped = false;
    for message in request["messages"].as_array_mut().into_iter().flatten() {
        if let Some(content) = message["content"].as_array_mut() {
            let before = content.len();
            content.retain(|block| !is_thinking(block));
            dropped |= content.len() < before;
        }
    }
    dropped
}

fn is_thinking(block: &Value) -> bool {
    let kind = block["type"].as_str().unwrap_or_default();
    matches!(kind, "thinking" | "redacted_thinking")
}

fn thinking_json(blocks: Vec<Value>) -> Option<String> {
    (!blocks.is_empty()).then(|| Value::Array(blocks).to_string())
}

#[async_trait]
impl LlmPort for AnthropicClient {
    async fn models(&self) -> Result<Vec<(String, String)>, LlmError> {
        let request = self.http.get(super::models::url_for(&self.base_url));
        super::models::fetch(
            request
                .query(&[("limit", "1000")])
                .header("x-api-key", super::key(&self.api_key).await?)
                .header("anthropic-version", "2023-06-01"),
        )
        .await
    }

    async fn generate(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        temperature: Option<f64>,
    ) -> Result<AgentResponse, LlmError> {
        let system = messages
            .iter()
            .find(|m| m.role == Role::System)
            .map(|m| m.content.as_str());
        let api_messages: Result<Vec<_>, _> = messages
            .iter()
            .filter(|m| m.role != Role::System)
            .map(to_api_message)
            .collect();
        let api_messages = api_messages
            .map_err(|error| LlmError::Request(format!("invalid message history: {error}")))?;

        let body = RequestBody {
            model: model_id,
            max_tokens: DEFAULT_MAX_TOKENS,
            system,
            messages: api_messages,
            temperature,
            tools: tools
                .iter()
                .map(|tool| RequestTool {
                    name: &tool.id,
                    description: &tool.description,
                    input_schema: &tool.parameters,
                })
                .collect(),
            stream: false,
        };

        let resp = self.send(provider, &body).await?;

        let parsed: Result<ResponseBody, _> = resp.json().await;
        let rb = match parsed {
            Ok(x) => x,
            Err(e) => return Err(LlmError::Request(format!("decode error: {e}"))),
        };

        let mut text = Vec::new();
        let mut tool_calls = Vec::new();
        let mut thinking = Vec::new();
        for block in rb.content {
            if is_thinking(&block) {
                thinking.push(block);
                continue;
            }
            let block: ContentBlock = serde_json::from_value(block)
                .map_err(|error| LlmError::Request(format!("decode error: {error}")))?;
            match block.kind.as_str() {
                "text" => {
                    if let Some(value) = block.text {
                        text.push(value);
                    }
                }
                "tool_use" => {
                    let (Some(id), Some(name), Some(input)) = (block.id, block.name, block.input)
                    else {
                        return Err(LlmError::Request(
                            "Anthropic returned an incomplete tool call.".into(),
                        ));
                    };
                    tool_calls.push(ToolCall {
                        id,
                        name,
                        arguments: input.to_string(),
                    });
                }
                _ => {}
            }
        }

        // Truncated-at-max_tokens tool input is incomplete JSON; refuse it.
        if rb.stop_reason.as_deref() == Some("max_tokens") && !tool_calls.is_empty() {
            return Err(LlmError::Request(
                "response truncated at max_tokens mid tool call".into(),
            ));
        }
        Ok(AgentResponse {
            content: text.join("\n"),
            usage: rb.usage.total(),
            tool_calls,
            reasoning: thinking_json(thinking),
        })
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
        let system = messages
            .iter()
            .find(|message| message.role == Role::System)
            .map(|message| message.content.as_str());
        let api_messages: Result<Vec<_>, _> = messages
            .iter()
            .filter(|message| message.role != Role::System)
            .map(to_api_message)
            .collect();
        let body = RequestBody {
            model: model_id,
            max_tokens: DEFAULT_MAX_TOKENS,
            system,
            messages: api_messages
                .map_err(|error| LlmError::Request(format!("invalid message history: {error}")))?,
            temperature,
            tools: tools
                .iter()
                .map(|tool| RequestTool {
                    name: &tool.id,
                    description: &tool.description,
                    input_schema: &tool.parameters,
                })
                .collect(),
            stream: true,
        };
        let response = self.send(provider, &body).await?;

        let mut content = String::new();
        let mut pending_tools = BTreeMap::new();
        let mut thinking = BTreeMap::new();
        let mut input = None;
        let mut output_tokens = None;
        crate::sse::read_data_events(response, |data| {
            process_stream_event(
                data,
                &mut content,
                &mut pending_tools,
                &mut thinking,
                &mut input,
                &mut output_tokens,
                &on_delta,
            )
        })
        .await?;

        let tool_calls = pending_tools
            .into_values()
            .map(|pending| {
                let (Some(id), Some(name)) = (pending.id, pending.name) else {
                    return Err(LlmError::Request(
                        "Anthropic stream returned an incomplete tool call.".into(),
                    ));
                };
                let arguments = if pending.partial_json.is_empty() {
                    pending
                        .initial_input
                        .unwrap_or_else(|| serde_json::json!({}))
                        .to_string()
                } else {
                    pending.partial_json
                };
                Ok(ToolCall {
                    id,
                    name,
                    arguments,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let input = input.unwrap_or_else(|| TokenUsage::new(estimate_tokens(messages, tools), 0));
        let output_tokens = output_tokens.unwrap_or_else(|| {
            let tool_bytes = tool_calls
                .iter()
                .map(|call| call.name.len() + call.arguments.len())
                .sum::<usize>();
            ((content.len() + tool_bytes).div_ceil(3)) as u64
        });

        Ok(AgentResponse {
            content,
            usage: TokenUsage::new(input.input_tokens, output_tokens)
                .with_cache(input.cached_tokens, input.cache_write_tokens),
            tool_calls,
            reasoning: thinking_json(thinking.into_values().collect()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[test]
    fn serializes_assistant_tool_calls_and_results() {
        let assistant = Message::assistant_with_tools(vec![ToolCall {
            id: "call-1".into(),
            name: "Edit".into(),
            arguments: json!({"path":"src/lib.rs"}).to_string(),
        }]);
        let result = Message::tool_result("call-1", "approved");

        let assistant_json = serde_json::to_value(to_api_message(&assistant).unwrap()).unwrap();
        let result_json = serde_json::to_value(to_api_message(&result).unwrap()).unwrap();

        assert_eq!(assistant_json["role"], "assistant");
        assert_eq!(assistant_json["content"][0]["type"], "tool_use");
        assert_eq!(assistant_json["content"][0]["input"]["path"], "src/lib.rs");
        assert_eq!(result_json["role"], "user");
        assert_eq!(result_json["content"][0]["type"], "tool_result");
        assert_eq!(result_json["content"][0]["tool_use_id"], "call-1");
    }

    #[test]
    fn thinking_is_collected_and_sent_back_whole() {
        let mut thinking = BTreeMap::new();
        for event in [
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"x"}}),
        ] {
            process_stream_event(
                &event.to_string(),
                &mut String::new(),
                &mut BTreeMap::new(),
                &mut thinking,
                &mut None,
                &mut None,
                &(Arc::new(|_| {}) as TextDeltaSink),
            )
            .unwrap();
        }
        let blocks = [
            json!({"type":"thinking","thinking":"hm","signature":"sig"}),
            json!({"type":"redacted_thinking","data":"x"}),
        ];
        let reasoning = thinking_json(thinking.into_values().collect());
        let message = Message::new(Role::Assistant, "done").with_reasoning(reasoning);
        let sent = serde_json::to_value(to_api_message(&message).unwrap()).unwrap();
        assert_eq!(sent["content"][0], blocks[0]);
        assert_eq!(sent["content"][1], blocks[1]);
        assert_eq!(sent["content"][2]["text"], "done");

        let mut request = json!({ "messages": [sent] });
        assert!(drop_thinking(&mut request));
        assert_eq!(
            request["messages"][0]["content"].as_array().unwrap().len(),
            1
        );
        assert!(!drop_thinking(&mut request));
    }

    #[test]
    fn images_go_with_messages_and_results() {
        let path = std::env::temp_dir().join(format!("harxes-llm-{}.png", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let image = |path: String| harxes_core_domain::domain::value_objects::ImageRef {
            path,
            media_type: "image/png".into(),
        };
        let images = vec![image(path.display().to_string()), image("/gone.png".into())];
        let user = Message::new(Role::User, "look").with_images(images.clone());
        let user = serde_json::to_value(to_api_message(&user).unwrap()).unwrap();
        assert_eq!(
            user["content"][0],
            json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"YWJj"}})
        );
        assert_eq!(user["content"][1]["text"], super::super::IMAGE_GONE);
        assert_eq!(user["content"][2]["text"], "look");
        let result = Message::tool_result("1", "shot").with_images(images);
        let result = serde_json::to_value(to_api_message(&result).unwrap()).unwrap();
        assert_eq!(result["content"][0]["content"][0]["type"], "image");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn system_prompt_and_last_block_are_marked_for_caching() {
        let messages = [
            Message::new(Role::User, "a"),
            Message::tool_result("1", "b"),
        ];
        let body = |system| RequestBody {
            model: "m",
            max_tokens: 1,
            system,
            messages: messages
                .iter()
                .map(|m| to_api_message(m).unwrap())
                .collect(),
            temperature: None,
            tools: Vec::new(),
            stream: true,
        };
        let sent = with_cache_marks(&body(Some("sys"))).unwrap();
        let mark = json!({"type": "ephemeral"});
        assert_eq!(sent["system"][0]["text"], "sys");
        assert_eq!(sent["system"][0]["cache_control"], mark);
        assert_eq!(sent["messages"][1]["content"][0]["cache_control"], mark);
        assert!(sent["messages"][0]["content"][0]
            .get("cache_control")
            .is_none());
        assert!(with_cache_marks(&body(None)).unwrap()["system"].is_null());
    }

    #[test]
    fn a_tool_call_cut_short_is_an_error() {
        let mut calls = BTreeMap::from([(0, PendingToolCall::default())]);
        let event = json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":5}});
        let result = process_stream_event(
            &event.to_string(),
            &mut String::new(),
            &mut calls,
            &mut BTreeMap::new(),
            &mut None,
            &mut None,
            &(Arc::new(|_| {}) as TextDeltaSink),
        );
        assert!(result.is_err());
    }

    #[test]
    fn assembles_streamed_text_tool_input_and_usage() {
        let mut content = String::new();
        let mut tool_calls = BTreeMap::new();
        let mut thinking = BTreeMap::new();
        let mut input = None;
        let mut output_tokens = None;
        let deltas = Arc::new(Mutex::new(Vec::new()));
        let captured = deltas.clone();
        let on_delta: TextDeltaSink = Arc::new(move |text| captured.lock().unwrap().push(text));

        for event in [
            json!({"type":"message_start","message":{"usage":{"input_tokens":1,"cache_read_input_tokens":8,"cache_creation_input_tokens":2}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tool-1","name":"workspace_read","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"src/lib.rs\"}"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Reading file"}}),
            json!({"type":"message_delta","usage":{"output_tokens":5}}),
        ] {
            process_stream_event(
                &event.to_string(),
                &mut content,
                &mut tool_calls,
                &mut thinking,
                &mut input,
                &mut output_tokens,
                &on_delta,
            )
            .unwrap();
        }

        let call = tool_calls.get(&0).unwrap();
        assert_eq!(content, "Reading file");
        assert_eq!(call.id.as_deref(), Some("tool-1"));
        assert_eq!(call.name.as_deref(), Some("workspace_read"));
        assert_eq!(call.partial_json, r#"{"path":"src/lib.rs"}"#);
        assert_eq!(input, Some(TokenUsage::new(11, 0).with_cache(8, 2)));
        assert_eq!(output_tokens, Some(5));
        assert_eq!(*deltas.lock().unwrap(), ["Reading file"]);
    }
}
