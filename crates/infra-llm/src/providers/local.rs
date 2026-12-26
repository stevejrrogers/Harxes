//! Models on this computer, served by Ollama or LM Studio. Talking to them is
//! the usual Chat Completions; what differs is that a model has to be loaded,
//! and with how much context.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use harxes_core_domain::domain::value_objects::{Message, ProviderId, ToolSpec};
use harxes_core_domain::ports::{AgentResponse, LlmError, LlmPort, TextDeltaSink};
use serde_json::{json, Value};

use super::openai::OpenAiClient;

/// Context to load a model with where that is ours to choose: enough for the
/// tools and some files, without filling the memory of a laptop.
const WANTED: u64 = 32_768;
/// What to go by when the server does not tell.
const UNKNOWN: u64 = 8_192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    Ollama,
    LmStudio,
}

pub struct LocalClient {
    server: Server,
    /// Without a path, such as `http://localhost:11434`.
    address: String,
    chat: OpenAiClient,
    http: reqwest::Client,
}

impl LocalClient {
    /// `url` is the chat endpoint.
    pub fn new(server: Server, url: &str) -> Self {
        let url = url.trim_end_matches('/');
        let address = url.strip_suffix("/v1/chat/completions").unwrap_or(url);
        Self {
            server,
            address: address.to_string(),
            chat: OpenAiClient::new(url, Arc::new(String::new())),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(3))
                // Loading a large model from disk takes a while.
                .timeout(Duration::from_secs(300))
                .build()
                .unwrap_or_default(),
        }
    }

    fn explain(&self, error: LlmError) -> LlmError {
        let text = error.to_string();
        if !text.contains("transport error") {
            return error;
        }
        LlmError::Request(match self.server {
            Server::Ollama => {
                format!("Ollama did not answer at {}. Is it running?", self.address)
            }
            Server::LmStudio => format!(
                "LM Studio did not answer at {}. Start its server, with `lms server start` or on its Developer page.",
                self.address
            ),
        })
    }

    async fn get(&self, path: &str) -> Option<Value> {
        let request = self.http.get(format!("{}{path}", self.address));
        request.send().await.ok()?.json().await.ok()
    }

    async fn post(&self, path: &str, body: Value) -> Option<Value> {
        let request = self.http.post(format!("{}{path}", self.address));
        let reply = request.json(&body).send().await.ok()?;
        reply.error_for_status().ok()?.json().await.ok()
    }

    /// Load the model if it is not, and tell with how much context it runs.
    async fn loaded_context(&self, model: &str) -> Option<u64> {
        match self.server {
            // It loads with the context its own settings say. Asking for more
            // here is no use: the next chat request loads it anew.
            Server::Ollama => {
                self.post("/api/generate", json!({ "model": model }))
                    .await?;
                let running = self.get("/api/ps").await?;
                let tagged = format!("{model}:latest");
                let running = running["models"].as_array()?;
                let ours = running
                    .iter()
                    .find(|one| one["name"] == model || one["name"] == tagged.as_str());
                ours?["context_length"].as_u64()
            }
            Server::LmStudio => {
                let known = self.get("/api/v0/models").await?;
                let known = known["data"].as_array()?;
                let ours = known.iter().find(|one| one["id"] == model)?;
                if ours["state"] == "loaded" {
                    return ours["loaded_context_length"].as_u64();
                }
                let most = ours["max_context_length"].as_u64().unwrap_or(WANTED);
                let context = most.min(WANTED);
                let load = json!({ "model": model, "context_length": context });
                self.post("/api/v1/models/load", load).await?;
                Some(context)
            }
        }
    }
}

/// Nothing is charged, whatever model the name resembles.
fn free(mut reply: AgentResponse) -> AgentResponse {
    reply.usage.billed_nano_usd = Some(0);
    reply
}

#[async_trait]
impl LlmPort for LocalClient {
    async fn models(&self) -> Result<Vec<(String, String)>, LlmError> {
        let all = self
            .chat
            .models()
            .await
            .map_err(|error| self.explain(error))?;
        if all.is_empty() {
            return Err(LlmError::Request(match self.server {
                Server::Ollama => {
                    "Ollama has no models yet; get one with `ollama pull NAME`".into()
                }
                Server::LmStudio => "LM Studio has no models yet; get one in the app".into(),
            }));
        }
        Ok(all)
    }

    async fn context_window(&self, model_id: &str) -> Option<u64> {
        Some(self.loaded_context(model_id).await.unwrap_or(UNKNOWN))
    }

    async fn generate(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        temperature: Option<f64>,
    ) -> Result<AgentResponse, LlmError> {
        self.chat
            .generate(provider, model_id, messages, tools, temperature)
            .await
            .map(free)
            .map_err(|error| self.explain(error))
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
        self.chat
            .generate_stream(provider, model_id, messages, tools, temperature, on_delta)
            .await
            .map(free)
            .map_err(|error| self.explain(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    /// Answers by path, and notes what was asked.
    fn server(answers: &'static [(&str, &str)]) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = asked.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    if first.is_empty() {
                        first.clone_from(&line);
                    }
                    if let Some(size) = line.to_lowercase().strip_prefix("content-length:") {
                        length = size.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let path = first.split(' ').nth(1).unwrap_or_default().to_string();
                let body = String::from_utf8(body).unwrap();
                seen.lock().unwrap().push(format!("{path} {body}"));
                let answer = answers.iter().find(|(one, _)| *one == path);
                let (status, text) = match answer {
                    Some((_, text)) => ("200 OK", *text),
                    None => ("404 Not Found", "{}"),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
            }
        });
        (url, asked)
    }

    #[tokio::test]
    async fn the_context_is_what_the_server_loaded() {
        let (url, _) = server(&[
            ("/api/generate", r#"{"done":true}"#),
            (
                "/api/ps",
                r#"{"models":[{"name":"a:latest","context_length":4096}]}"#,
            ),
        ]);
        let ollama = LocalClient::new(Server::Ollama, &url);
        assert_eq!(ollama.context_window("a").await, Some(4096));
        assert_eq!(ollama.context_window("other").await, Some(UNKNOWN));

        let (url, asked) = server(&[
            (
                "/api/v0/models",
                r#"{"data":[
                    {"id":"on","state":"loaded","loaded_context_length":9000},
                    {"id":"off","state":"not-loaded","max_context_length":262144},
                    {"id":"small","state":"not-loaded","max_context_length":2048}]}"#,
            ),
            ("/api/v1/models/load", r#"{"status":"loaded"}"#),
        ]);
        let studio = LocalClient::new(Server::LmStudio, &url);
        assert_eq!(studio.context_window("on").await, Some(9000));
        assert!(!asked
            .lock()
            .unwrap()
            .iter()
            .any(|one| one.contains("load ")));
        assert_eq!(studio.context_window("off").await, Some(WANTED));
        assert_eq!(studio.context_window("small").await, Some(2048));
        let asked = asked.lock().unwrap();
        assert!(asked.iter().any(|one| one.contains("32768")), "{asked:?}");
    }

    #[tokio::test]
    async fn it_is_free_and_says_when_the_server_is_off() {
        let (url, _) = server(&[(
            "/v1/chat/completions",
            r#"{"choices":[{"message":{"role":"assistant","content":"hi"}}],
                "usage":{"prompt_tokens":1000000,"completion_tokens":1000000}}"#,
        )]);
        let client = LocalClient::new(Server::LmStudio, &url);
        let provider = ProviderId::new("lmstudio").unwrap();
        let name = "distilled-from-claude-opus";
        let ask = [Message::new(
            harxes_core_domain::domain::value_objects::Role::User,
            "hi",
        )];
        let reply = client.generate(&provider, name, &ask, &[], None).await;
        let usage = reply.unwrap().usage;
        let cost = harxes_core_domain::domain::value_objects::usage_cost(name, &usage);
        assert_eq!(cost, 0.0);

        let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/chat/completions", gone.local_addr().unwrap());
        drop(gone);
        let client = LocalClient::new(Server::Ollama, &url);
        let error = client.models().await.unwrap_err().to_string();
        assert!(error.contains("Is it running?"), "{error}");
    }
}
