//! A server reached over HTTP: each message is one POST, answered with JSON
//! or with a stream of events.

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};

type Reply = Result<Option<Value>, String>;

/// Callers wait for an answer without knowing about async code, so the
/// requests are made on a thread of their own.
pub struct Remote {
    messages: mpsc::Sender<(Value, mpsc::Sender<Reply>)>,
    next_id: u64,
}

struct Http {
    client: reqwest::Client,
    url: String,
    headers: HeaderMap,
}

impl Remote {
    pub fn new(url: &str, headers: &BTreeMap<String, String>) -> Result<Self, String> {
        let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"];
        if !url.starts_with("https://") && !local.iter().any(|start| url.starts_with(start)) {
            return Err("the address must start with https://".into());
        }
        let mut all = HeaderMap::new();
        all.insert(
            "accept",
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        for (name, value) in headers {
            let bad = |_| format!("the header {name} is not valid");
            let key = HeaderName::try_from(name.as_str()).map_err(|_| bad(()))?;
            let mut value = HeaderValue::try_from(value.as_str()).map_err(|_| bad(()))?;
            value.set_sensitive(true);
            all.insert(key, value);
        }
        let mut http = Http {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                // A redirect could carry the headers to another place.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| error.to_string())?,
            url: url.to_string(),
            headers: all,
        };
        let (messages, incoming) = mpsc::channel::<(Value, mpsc::Sender<Reply>)>();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        std::thread::spawn(move || {
            while let Ok((message, answer)) = incoming.recv() {
                let _ = answer.send(runtime.block_on(http.send(&message)));
            }
        });
        Ok(Self {
            messages,
            next_id: 0,
        })
    }

    fn exchange(&self, message: Value) -> Reply {
        let (answer, answers) = mpsc::channel();
        let gone = |_| "the connection has ended".to_string();
        self.messages
            .send((message, answer))
            .map_err(|_| gone(()))?;
        answers.recv().map_err(|_| gone(()))?
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let reply = self.exchange(message)?.ok_or("the server did not answer")?;
        match reply.get("error") {
            Some(error) => Err(error["message"].as_str().unwrap_or("mcp error").into()),
            None => Ok(reply.get("result").cloned().unwrap_or(Value::Null)),
        }
    }

    pub fn notify(&mut self, method: &str) -> Result<(), String> {
        self.exchange(json!({"jsonrpc": "2.0", "method": method}))
            .map(drop)
    }
}

impl Http {
    async fn send(&mut self, message: &Value) -> Reply {
        const LARGEST: usize = 20_000_000;
        // The address may hold a key, so errors leave it out.
        let failed = |error: reqwest::Error| error.without_url().to_string();
        let request = self.client.post(&self.url).headers(self.headers.clone());
        let mut response = request.json(message).send().await.map_err(failed)?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err("the server wants a sign-in; add its key as a header".into());
        }
        if !status.is_success() {
            return Err(format!("the server answered {status}"));
        }
        if let Some(session) = response.headers().get("mcp-session-id") {
            self.headers.insert("mcp-session-id", session.clone());
        }
        let Some(id) = message.get("id") else {
            return Ok(None);
        };
        let kind = response.headers().get("content-type");
        let events = kind.is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"));
        let mut body = Vec::new();
        while let Some(part) = response.chunk().await.map_err(failed)? {
            body.extend_from_slice(&part);
            if body.len() > LARGEST {
                return Err("the answer is too long".into());
            }
            // The stream may stay open after the answer.
            if events {
                if let Some(reply) = answer(&body, id) {
                    self.note_version(message, &reply);
                    return Ok(Some(reply));
                }
            }
        }
        let reply = if events {
            answer(&body, id)
        } else {
            serde_json::from_slice(&body).ok()
        };
        let reply = reply.ok_or("the server did not answer")?;
        self.note_version(message, &reply);
        Ok(Some(reply))
    }

    /// Later requests name the version that was agreed on.
    fn note_version(&mut self, message: &Value, reply: &Value) {
        let version = reply["result"]["protocolVersion"].as_str();
        let version = version.filter(|_| message["method"] == "initialize");
        if let Some(Ok(version)) = version.map(HeaderValue::try_from) {
            self.headers.insert("mcp-protocol-version", version);
        }
    }
}

/// The answer to `id` among the finished events so far.
fn answer(body: &[u8], id: &Value) -> Option<Value> {
    let text = String::from_utf8_lossy(body).replace("\r\n", "\n");
    let (finished, _) = text.rsplit_once("\n\n")?;
    finished.split("\n\n").find_map(|event| {
        let data = event.lines().filter_map(|line| line.strip_prefix("data:"));
        let data: Vec<&str> = data
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .collect();
        let message: Value = serde_json::from_str(&data.join("\n")).ok()?;
        (message.get("id") == Some(id) && message.get("method").is_none()).then_some(message)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    #[test]
    fn talks_to_a_server_that_answers_in_either_way() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let seen = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for mut stream in listener.incoming().flatten().take(3) {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut head, mut line, mut length) = (String::new(), String::new(), 0);
                while reader.read_line(&mut line).unwrap() > 2 {
                    let line = std::mem::take(&mut line).to_lowercase();
                    if let Some(size) = line.strip_prefix("content-length:") {
                        length = size.trim().parse().unwrap();
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let message: Value = serde_json::from_slice(&body).unwrap();
                let reply = json!({"jsonrpc": "2.0", "id": message["id"],
                    "result": {"protocolVersion": "2025-06-18"}});
                let (status, kind, text) = match message["method"].as_str().unwrap() {
                    "initialize" => ("200 OK", "application/json", reply.to_string()),
                    "tools/list" => (
                        "200 OK",
                        "text/event-stream",
                        format!("data: {{\"method\":\"x\"}}\n\nevent: message\ndata: {reply}\n\n"),
                    ),
                    _ => ("202 Accepted", "text/plain", String::new()),
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\nmcp-session-id: s1\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                )
                .unwrap();
                seen.push(head);
            }
            seen
        });
        let headers = BTreeMap::from([("Authorization".to_string(), "Bearer k".to_string())]);
        let mut remote = Remote::new(&url, &headers).unwrap();
        remote.request("initialize", json!({})).unwrap();
        remote.notify("notifications/initialized").unwrap();
        remote.request("tools/list", json!({})).unwrap();
        let seen = seen.join().unwrap();
        assert!(!seen[0].contains("mcp-session-id"));
        for part in [
            "mcp-session-id: s1",
            "mcp-protocol-version: 2025-06-18",
            "bearer k",
        ] {
            assert!(seen[2].contains(part), "{part}: {}", seen[2]);
        }
        assert!(Remote::new("http://example.com", &headers).is_err());
    }
}
