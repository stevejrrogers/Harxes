//! OpenAI Responses API driven adapter. Newer OpenAI models call tools only
//! here, and it lets them keep their reasoning between tool calls.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use harxes_core_domain::domain::value_objects::{
    ImageRef, Message, ProviderId, Role, TokenUsage, ToolCall, ToolSpec,
};
use harxes_core_domain::ports::{AgentResponse, ApiKeyPort, LlmError, LlmPort, TextDeltaSink};
use serde_json::{json, Value};

pub struct ResponsesClient {
    http: reqwest::Client,
    base_url: String,
    api_key: Arc<dyn ApiKeyPort>,
    effort: super::Effort,
}

impl ResponsesClient {
    /// `base_url` is the full endpoint, such as `.../v1/responses`.
    pub fn new(base_url: impl Into<String>, api_key: Arc<dyn ApiKeyPort>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .read_timeout(std::time::Duration::from_secs(150))
                .build()
                .unwrap_or_default(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            effort: Default::default(),
        }
    }

    pub fn with_effort(mut self, level: Option<String>) -> Self {
        self.effort = super::Effort::new(level);
        self
    }

    /// Send a request, leaving out once what the model does not accept.
    async fn send(
        &self,
        provider: &ProviderId,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<reqwest::Response, LlmError> {
        // A ChatGPT plan takes tools in groups only, and always sends the
        // reasoning along.
        let grouped = provider.as_str() == "chatgpt";
        let mut request = json!({
            "model": model,
            "input": input_items(messages, true, grouped),
            "store": false,
            "stream": true,
            "parallel_tool_calls": true,
        });
        if !grouped {
            request["include"] = json!(["reasoning.encrypted_content"]);
        }
        let system: Vec<&str> = messages
            .iter()
            .filter(|message| message.role == Role::System)
            .map(|message| message.content.as_str())
            .collect();
        if !system.is_empty() {
            request["instructions"] = system.join("\n\n").into();
        }
        if !tools.is_empty() {
            request["tools"] = if grouped {
                tool_groups(tools)
            } else {
                tools.iter().map(tool_definition).collect()
            };
        }
        if let Some(level) = self.effort.for_model(model) {
            request["reasoning"] = json!({ "effort": level });
        }
        let mut replayed = messages.iter().any(|m| replay_items(m).is_some());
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
            if super::blames(&error, "effort") && request.get("reasoning").is_some() {
                self.effort.forget_for(model);
                if let Some(request) = request.as_object_mut() {
                    request.remove("reasoning");
                }
            } else if replayed
                && (super::blames(&error, "reasoning") || super::blames(&error, "encrypted"))
            {
                // Such as reasoning written by another model or account.
                replayed = false;
                request["input"] = input_items(messages, false, grouped).into();
            } else {
                return Err(error);
            }
        }
    }
}

fn tool_definition(tool: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "name": tool.id,
        "description": tool.description,
        "parameters": tool.parameters,
        // Strict schemas allow no optional fields, which the tools have.
        "strict": false,
    })
}

/// The group a tool goes in: one for each MCP server, and a few of our own,
/// as OpenAI advises fewer than ten tools in each. Plain names such as `web`
/// are reserved.
fn group_of(tool: &str) -> &str {
    if let Some(rest) = tool.strip_prefix("mcp__") {
        let server = rest.find("__").unwrap_or(rest.len());
        return &tool[..tool.len() - rest.len() + server];
    }
    match tool {
        "Fetch" | "WebSearch" => "harxes_web",
        _ => "harxes_workspace",
    }
}

fn tool_groups(tools: &[ToolSpec]) -> Value {
    let mut groups: Vec<(&str, Vec<Value>)> = Vec::new();
    for tool in tools {
        let name = group_of(&tool.id);
        let definition = tool_definition(tool);
        match groups.iter_mut().find(|(group, _)| *group == name) {
            Some((_, members)) => members.push(definition),
            None => groups.push((name, vec![definition])),
        }
    }
    let group = |(name, members): (&str, Vec<Value>)| {
        let description = match name {
            "harxes_workspace" => {
                "Work on the user's project: files, commands, subagents and the plan."
            }
            "harxes_web" => "Search the web and read pages.",
            _ => "Tools from an MCP server the user connected.",
        };
        json!({
            "type": "namespace",
            "name": name,
            "description": description,
            "tools": members,
        })
    };
    groups.into_iter().map(group).collect()
}

/// A reply's own output items, when it came from this API with reasoning.
fn replay_items(message: &Message) -> Option<Vec<Value>> {
    let items: Vec<Value> = serde_json::from_str(message.reasoning.as_deref()?).ok()?;
    let ours = items.iter().any(|item| item["type"] == "reasoning");
    ours.then_some(items)
}

fn input_items(messages: &[Message], replay: bool, grouped: bool) -> Vec<Value> {
    let mut items = Vec::new();
    for message in messages {
        match message.role {
            // Sent as `instructions`.
            Role::System => {}
            Role::User => items.push(json!({
                "role": "user",
                "content": content(&message.content, &message.images),
            })),
            Role::Tool => items.push(json!({
                "type": "function_call_output",
                "call_id": message.tool_call_id,
                "output": content(&message.content, &message.images),
            })),
            Role::Assistant => {
                let own = replay_items(message).filter(|_| replay);
                let replayed = own.is_some();
                let own = own.unwrap_or_default();
                // Calls the app added have to be told as well.
                let known = |id: &str| own.iter().any(|item| item["call_id"] == id);
                let calls = message.tool_calls.iter();
                let calls: Vec<_> = calls.filter(|call| !known(&call.id)).collect();
                items.extend(own);
                if !replayed && !message.content.is_empty() {
                    items.push(json!({ "role": "assistant", "content": message.content }));
                }
                items.extend(calls.into_iter().map(|call| {
                    let mut item = json!({
                        "type": "function_call",
                        "call_id": call.id,
                        "name": call.name,
                        "arguments": call.arguments,
                    });
                    if grouped {
                        item["namespace"] = group_of(&call.name).into();
                    }
                    item
                }));
            }
        }
    }
    items
}

fn content(text: &str, images: &[ImageRef]) -> Value {
    if images.is_empty() {
        return text.into();
    }
    let images = images.iter().map(|image| match super::image_data(image) {
        Some(data) => json!({
            "type": "input_image",
            "image_url": format!("data:{};base64,{data}", image.media_type),
        }),
        None => json!({ "type": "input_text", "text": super::IMAGE_GONE }),
    });
    images
        .chain([json!({ "type": "input_text", "text": text })])
        .collect()
}

/// What has arrived of a reply.
#[derive(Default)]
struct Reply {
    items: BTreeMap<u64, Value>,
    /// The closing summary of the whole reply.
    end: Option<Value>,
}

impl Reply {
    fn take_event(&mut self, data: &str, on_delta: &TextDeltaSink) -> Result<(), LlmError> {
        if data == "[DONE]" {
            return Ok(());
        }
        let mut event: Value = serde_json::from_str(data)
            .map_err(|error| LlmError::Request(format!("invalid stream event: {error}")))?;
        let kind = event["type"].as_str().unwrap_or_default().to_string();
        match kind.as_str() {
            "response.output_text.delta" => {
                if let Some(text) = event["delta"].as_str().filter(|text| !text.is_empty()) {
                    on_delta(text.to_string());
                }
            }
            "response.output_item.done" => {
                let next = self.items.len() as u64;
                let index = event["output_index"].as_u64().unwrap_or(next);
                self.items.insert(index, event["item"].take());
            }
            "response.completed" | "response.incomplete" => {
                self.end = Some(event["response"].take());
            }
            "response.failed" | "error" => {
                let reason = ["/response/error/message", "/error/message", "/message"]
                    .iter()
                    .find_map(|path| event.pointer(path)?.as_str())
                    .unwrap_or("no reason given");
                let reason = super::plan_refusal(data).unwrap_or(reason);
                return Err(LlmError::Request(format!("the reply failed: {reason}")));
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<AgentResponse, LlmError> {
        let mut end = self.end.ok_or_else(|| {
            LlmError::Request("the connection closed before the reply was complete".into())
        })?;
        let items = match end["output"].take() {
            Value::Array(items) if !items.is_empty() => items,
            _ => self.items.into_values().collect(),
        };
        let mut text = String::new();
        let mut tool_calls = Vec::new();
        for item in &items {
            let field = |key: &str| item[key].as_str().unwrap_or_default().to_string();
            match item["type"].as_str() {
                Some("message") => {
                    for part in item["content"].as_array().into_iter().flatten() {
                        let part = part["text"].as_str().or(part["refusal"].as_str());
                        text.push_str(part.unwrap_or_default());
                    }
                }
                Some("function_call") => tool_calls.push(ToolCall {
                    id: field("call_id"),
                    name: field("name"),
                    arguments: field("arguments"),
                }),
                _ => {}
            }
        }
        // A call cut short is broken JSON, and would spoil later requests.
        if end["status"] == "incomplete" && !tool_calls.is_empty() {
            return Err(LlmError::Request(
                "the reply was cut off in the middle of a tool call".into(),
            ));
        }
        let count = |path: &str| end.pointer(path).and_then(Value::as_u64).unwrap_or(0);
        let usage = TokenUsage::new(count("/usage/input_tokens"), count("/usage/output_tokens"))
            .with_cache(
                count("/usage/input_tokens_details/cached_tokens"),
                count("/usage/input_tokens_details/cache_write_tokens"),
            );
        let reasoned = items.iter().any(|item| item["type"] == "reasoning");
        Ok(AgentResponse {
            content: text,
            usage,
            tool_calls,
            reasoning: reasoned.then(|| Value::Array(items).to_string()),
        })
    }
}

#[async_trait]
impl LlmPort for ResponsesClient {
    async fn models(&self) -> Result<Vec<(String, String)>, LlmError> {
        let request = self.http.get(super::models::url_for(&self.base_url));
        super::models::fetch(request.bearer_auth(super::key(&self.api_key).await?)).await
    }

    async fn generate(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        temperature: Option<f64>,
    ) -> Result<AgentResponse, LlmError> {
        let ignore: TextDeltaSink = std::sync::Arc::new(|_| {});
        self.generate_stream(provider, model_id, messages, tools, temperature, ignore)
            .await
    }

    async fn generate_stream(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        // Reasoning models do not take one.
        _temperature: Option<f64>,
        on_delta: TextDeltaSink,
    ) -> Result<AgentResponse, LlmError> {
        let response = self.send(provider, model_id, messages, tools).await?;
        let mut reply = Reply::default();
        crate::sse::read_data_events(response, |data| reply.take_event(data, &on_delta)).await?;
        reply.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn read(events: &[Value]) -> (Result<AgentResponse, LlmError>, String) {
        let seen = Arc::new(Mutex::new(String::new()));
        let sink = seen.clone();
        let on_delta: TextDeltaSink = Arc::new(move |text| sink.lock().unwrap().push_str(&text));
        let mut reply = Reply::default();
        let failed = events
            .iter()
            .find_map(|event| reply.take_event(&event.to_string(), &on_delta).err());
        let result = failed.map_or_else(|| reply.finish(), Err);
        let seen = seen.lock().unwrap().clone();
        (result, seen)
    }

    #[test]
    fn a_reply_is_read_and_replayed_whole() {
        let items = json!([
            {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"abc"},
            {"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"Looking."}]},
            {"type":"function_call","id":"fc_1","call_id":"call_1","name":"Read","arguments":"{}"}
        ]);
        let (result, seen) = read(&[
            json!({"type":"response.output_text.delta","delta":"Looking."}),
            json!({"type":"response.completed","response":{"status":"completed","output":items,
                "usage":{"input_tokens":9,"output_tokens":4,"input_tokens_details":{"cached_tokens":6}}}}),
        ]);
        let reply = result.unwrap();
        assert_eq!(
            (seen.as_str(), reply.content.as_str()),
            ("Looking.", "Looking.")
        );
        assert_eq!(reply.usage, TokenUsage::new(9, 4).with_cache(6, 0));
        assert_eq!(reply.tool_calls[0].id, "call_1");

        let mut step =
            Message::assistant_with_tools(reply.tool_calls).with_reasoning(reply.reasoning);
        step.content = reply.content;
        let history = [step, Message::tool_result("call_1", "text")];
        let sent = input_items(&history, true, false);
        assert_eq!(sent[..3], items.as_array().unwrap()[..]);
        assert_eq!(sent[3]["type"], "function_call_output");
        // A call the app added is told along with the reply's own.
        let mut more = history.clone();
        more[0].tool_calls.push(ToolCall {
            id: "call_1-then".into(),
            name: "Bash".into(),
            arguments: "{}".into(),
        });
        let sent = input_items(&more, true, true);
        assert_eq!(sent[3]["call_id"], "call_1-then");
        assert_eq!(sent[3]["namespace"], "harxes_workspace");
        assert_eq!(sent.len(), 5);
        // Without the reasoning, the same step is built from its parts.
        let plain = input_items(&history, false, false);
        assert_eq!(plain[0], json!({"role":"assistant","content":"Looking."}));
        assert_eq!(plain[1]["call_id"], "call_1");
        assert!(plain[1].get("namespace").is_none());
        let grouped = input_items(&history, false, true);
        assert_eq!(grouped[1]["namespace"], "harxes_workspace");
    }

    #[test]
    fn a_chatgpt_plan_gets_its_tools_in_groups() {
        let names = [
            "Read",
            "Fetch",
            "Bash",
            "mcp__git_hub__open",
            "mcp__git_hub__close",
        ];
        let tools = names.map(|name| ToolSpec::new(name, "Does it."));
        let groups = tool_groups(&tools);
        let shape: Vec<(&str, Vec<&str>)> = groups
            .as_array()
            .unwrap()
            .iter()
            .map(|group| {
                assert_eq!(group["type"], "namespace");
                assert!(!group["description"].as_str().unwrap().is_empty());
                let tools = group["tools"].as_array().unwrap().iter();
                let names = tools.map(|tool| tool["name"].as_str().unwrap());
                (group["name"].as_str().unwrap(), names.collect())
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("harxes_workspace", vec!["Read", "Bash"]),
                ("harxes_web", vec!["Fetch"]),
                (
                    "mcp__git_hub",
                    vec!["mcp__git_hub__open", "mcp__git_hub__close"]
                ),
            ]
        );
        // The name comes back without its group, and the group stays for replay.
        let call = json!({"type":"function_call","call_id":"c","name":"Read",
            "namespace":"harxes_workspace","arguments":"{}"});
        let output = json!([{"type":"reasoning","encrypted_content":"x"}, call]);
        let end = json!({"type":"response.completed",
            "response":{"status":"completed","output":output}});
        let reply = read(&[end]).0.unwrap();
        assert_eq!(reply.tool_calls[0].name, "Read");
        let step = Message::assistant_with_tools(reply.tool_calls).with_reasoning(reply.reasoning);
        assert_eq!(input_items(&[step], true, true)[1], call);
    }

    #[test]
    fn unfinished_and_failed_replies_are_errors() {
        let call = json!({"type":"function_call","call_id":"c","name":"Read","arguments":"{\"pa"});
        let done = json!({"type":"response.output_item.done","output_index":0,"item":call});
        assert!(read(std::slice::from_ref(&done)).0.is_err());
        let cut =
            json!({"type":"response.incomplete","response":{"status":"incomplete","output":[]}});
        assert!(read(&[done, cut]).0.is_err());
        let failed =
            json!({"type":"response.failed","response":{"error":{"message":"overloaded"}}});
        let error = read(&[failed]).0.unwrap_err().to_string();
        assert!(error.contains("overloaded"), "{error}");
    }

    #[test]
    fn thinking_from_another_provider_is_left_out() {
        let message = Message::new(Role::Assistant, "hi")
            .with_reasoning(Some(r#"[{"type":"thinking","thinking":""}]"#.into()));
        assert_eq!(
            input_items(&[message], true, false),
            [json!({"role":"assistant","content":"hi"})]
        );
    }
}
