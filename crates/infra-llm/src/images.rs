//! Makes images through OpenRouter and saves them in the project. A ChatGPT
//! plan does not do so for other apps: OpenAI refuses the tool there.

use std::sync::Arc;
use std::time::Duration;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use harxes_core_domain::domain::value_objects::{ProviderId, ToolSpec};
use harxes_core_domain::ports::{
    ApiKeyPort, FileSystemPort, LlmError, ToolApproval, ToolBackendPort, ToolReply,
};
use serde_json::{json, Value};

use crate::providers::{checked, key};

pub const TOOL: &str = "GenerateImage";
pub const OPENROUTER_IMAGES: &str = "https://openrouter.ai/api/v1/images";
/// Cheap by the image, at the time of writing, and also edits.
pub const DEFAULT_MODEL: &str = "bytedance-seed/seedream-5-5";
const RATIOS: [&str; 5] = ["1:1", "3:2", "2:3", "16:9", "9:16"];

pub struct ImageBackend {
    http: reqwest::Client,
    url: String,
    model: String,
    api_key: Arc<dyn ApiKeyPort>,
    files: Arc<dyn FileSystemPort>,
}

struct Wish {
    prompt: String,
    path: String,
    ratio: Option<String>,
    reference: Option<String>,
}

impl Wish {
    fn parse(arguments: &str) -> Result<Self, String> {
        let args: Value = serde_json::from_str(arguments).map_err(|error| error.to_string())?;
        let text = |key: &str| {
            let text = args[key].as_str().unwrap_or_default().trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        let ratio = text("aspect_ratio");
        if ratio
            .as_deref()
            .is_some_and(|ratio| !RATIOS.contains(&ratio))
        {
            return Err(format!("aspect_ratio must be one of {}", RATIOS.join(", ")));
        }
        Ok(Self {
            prompt: text("prompt").ok_or("a prompt is needed")?,
            path: text("path").ok_or("a path is needed")?,
            ratio,
            reference: text("reference"),
        })
    }
}

/// The kind of image, by its first bytes: file extension and media type.
fn kind(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(("png", "image/png")),
        [0xff, 0xd8, 0xff, ..] => Some(("jpg", "image/jpeg")),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => {
            Some(("webp", "image/webp"))
        }
        _ => None,
    }
}

impl ImageBackend {
    /// `url` is OpenRouter's, except in tests.
    pub fn new(
        url: &str,
        model: String,
        api_key: Arc<dyn ApiKeyPort>,
        files: Arc<dyn FileSystemPort>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .build()
            .unwrap_or_default();
        Self {
            http,
            url: url.into(),
            model,
            api_key,
            files,
        }
    }

    async fn make(&self, arguments: &str) -> Result<ToolReply, String> {
        let wish = Wish::parse(arguments)?;
        // Before anything is paid for.
        let check = self.files.validate_write(&wish.path).await;
        check.map_err(|error| format!("cannot save to {}: {error}", wish.path))?;
        let reference = match &wish.reference {
            None => None,
            Some(path) => {
                let bytes = self.files.read_bytes(path).await;
                let bytes = bytes.map_err(|error| format!("{path}: {error}"))?;
                let (_, media) = kind(&bytes).ok_or("the reference must be PNG, JPEG or WebP")?;
                Some(format!(
                    "data:{media};base64,{}",
                    BASE64_STANDARD.encode(bytes)
                ))
            }
        };
        let made = self.request(&wish, reference).await;
        let (data, note) = made.map_err(|error| error.to_string())?;
        let bytes = BASE64_STANDARD.decode(data.trim());
        let bytes = bytes.map_err(|_| "the image that came back is not readable")?;
        let (extension, _) = kind(&bytes).ok_or("what came back is not an image")?;
        let saved = match self.save(&wish.path, extension, &bytes).await {
            Ok(path) => format!("Saved {path}."),
            Err(error) => format!("The image was made but could not be saved: {error}"),
        };
        Ok(ToolReply {
            text: format!("{saved} {note}"),
            images: vec![bytes],
        })
    }

    /// Save under a name that is free and tells the kind of image.
    async fn save(&self, wanted: &str, extension: &str, bytes: &[u8]) -> Result<String, String> {
        let known = [".png", ".jpg", ".jpeg", ".webp"];
        let lower = wanted.to_lowercase();
        let end = known.iter().find(|end| lower.ends_with(*end));
        let stem = &wanted[..wanted.len() - end.map_or(0, |end| end.len())];
        for number in 1..100 {
            let path = match number {
                1 => format!("{stem}.{extension}"),
                _ => format!("{stem}-{number}.{extension}"),
            };
            if self.files.read_bytes(&path).await.is_ok() {
                continue;
            }
            let done = self.files.create(&path, bytes).await;
            return done.map(|()| path).map_err(|error| error.to_string());
        }
        Err("too many files have this name".into())
    }

    /// The image as base64, and what to say about where it came from.
    async fn request(
        &self,
        wish: &Wish,
        reference: Option<String>,
    ) -> Result<(String, String), LlmError> {
        let model = &self.model;
        let mut request = json!({ "model": model, "prompt": wish.prompt });
        if let Some(ratio) = &wish.ratio {
            request["aspect_ratio"] = ratio.as_str().into();
        }
        if let Some(data) = reference {
            request["input_references"] =
                json!([{ "type": "image_url", "image_url": { "url": data } }]);
        }
        let sent = self
            .http
            .post(&self.url)
            .bearer_auth(key(&self.api_key).await?);
        let response = sent.json(&request).send().await;
        let response = response.map_err(|error| LlmError::Request(error.to_string()))?;
        let provider =
            ProviderId::new("openrouter").map_err(|_| LlmError::Request("bad id".into()))?;
        let response = checked(&provider, response).await?;
        let broken = |error: reqwest::Error| LlmError::Request(error.to_string());
        let mut reply: Value = response.json().await.map_err(broken)?;
        let cost = reply["usage"]["cost"].as_f64();
        let cost = cost.map_or(String::new(), |cost| format!(", {cost:.4} USD"));
        match reply["data"][0]["b64_json"].take() {
            Value::String(data) => Ok((data, format!("Made by {model} on OpenRouter{cost}."))),
            _ => Err(LlmError::Request("no image came back".into())),
        }
    }
}

#[async_trait::async_trait]
impl ToolBackendPort for ImageBackend {
    fn tool_specs(&self) -> Vec<ToolSpec> {
        let about = "Make one image from a description, or change an existing one, and save it in the project. Each call costs the user money, so make only what they asked for. You see the result.";
        vec![ToolSpec::new(TOOL, about).with_parameters(json!({
            "type": "object",
            "properties": {
                "prompt": { "type": "string", "description": "All of what the image should show and its style." },
                "path": { "type": "string", "description": "Where to save it, such as assets/hero.png. The folder must exist; an existing file is not replaced." },
                "aspect_ratio": { "type": "string", "enum": RATIOS },
                "reference": { "type": "string", "description": "Path of an image to start from." }
            },
            "required": ["prompt", "path"],
            "additionalProperties": false
        }))]
    }

    fn owns(&self, name: &str) -> bool {
        name == TOOL
    }

    fn approval(&self, _name: &str, arguments: &str) -> Option<ToolApproval> {
        // A call that cannot run costs nothing; it only says what is wrong.
        let wish = Wish::parse(arguments).ok()?;
        let cost = format!("With {}, paid from your OpenRouter credit.", self.model);
        let sends = wish.reference.map(|path| format!("\nSends {path} along."));
        let (path, prompt) = (wish.path, wish.prompt);
        let sends = sends.unwrap_or_default();
        Some(ToolApproval {
            description: format!("make an image: {cost}{sends}\nSaves to {path}\n\n{prompt}"),
            allow_key: TOOL.into(),
        })
    }

    async fn call_tool(&self, _name: &str, arguments: &str) -> ToolReply {
        let made = self.make(arguments).await;
        made.unwrap_or_else(|error| format!("image error: {error}").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harxes_core_domain::ports::FsError;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Files(Mutex<HashMap<String, Vec<u8>>>);

    #[async_trait::async_trait]
    impl FileSystemPort for Files {
        async fn read(&self, path: &str) -> Result<String, FsError> {
            Err(FsError::NotFound(path.into()))
        }
        async fn read_bytes(&self, path: &str) -> Result<Vec<u8>, FsError> {
            let found = self.0.lock().unwrap().get(path).cloned();
            found.ok_or(FsError::NotFound(path.into()))
        }
        async fn write(&self, _: &str, _: &str) -> Result<(), FsError> {
            unreachable!()
        }
        async fn create(&self, path: &str, bytes: &[u8]) -> Result<(), FsError> {
            self.0.lock().unwrap().insert(path.into(), bytes.into());
            Ok(())
        }
        async fn validate_write(&self, path: &str) -> Result<(), FsError> {
            match path.starts_with("gone/") {
                true => Err(FsError::NotFound("gone".into())),
                false => Ok(()),
            }
        }
    }

    /// Answers one request with `body`, and gives back what was asked.
    fn serve(kind: &'static str, body: String) -> (String, std::thread::JoinHandle<Value>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", listener.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut line, mut length) = (String::new(), 0);
            while reader.read_line(&mut line).unwrap() > 2 {
                let head = std::mem::take(&mut line).to_lowercase();
                if let Some(size) = head.strip_prefix("content-length:") {
                    length = size.trim().parse().unwrap();
                }
            }
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            let size = body.len();
            write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {size}\r\nconnection: close\r\n\r\n{body}").unwrap();
            serde_json::from_slice(&request).unwrap()
        });
        (url, asked)
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn backend(url: &str, files: Arc<Files>) -> ImageBackend {
        ImageBackend::new(url, "maker/model".into(), Arc::new("k".to_string()), files)
    }

    #[tokio::test]
    async fn openrouter_images_get_a_free_name() {
        let reply = json!({
            "data": [{ "b64_json": BASE64_STANDARD.encode(PNG) }], "usage": { "cost": 0.02 }
        });
        let (url, asked) = serve("application/json", reply.to_string());
        let files = Arc::new(Files::default());
        files.0.lock().unwrap().insert("a.png".into(), PNG.into());
        let tool = backend(&url, files.clone());
        let arguments =
            r#"{"prompt":"a cat","path":"a.jpg","aspect_ratio":"1:1","reference":"a.png"}"#;
        let question = tool.approval(TOOL, arguments).unwrap().description;
        for part in ["OpenRouter credit", "Sends a.png", "a cat"] {
            assert!(question.contains(part), "{question}");
        }
        let made = tool.call_tool(TOOL, arguments).await;
        assert_eq!(
            made.text,
            "Saved a-2.png. Made by maker/model on OpenRouter, 0.0200 USD."
        );
        assert_eq!(made.images, [PNG]);
        assert!(files.0.lock().unwrap().contains_key("a-2.png"));
        let asked = asked.join().unwrap();
        assert_eq!(asked["aspect_ratio"], "1:1");
        let sent = asked["input_references"][0]["image_url"]["url"]
            .as_str()
            .unwrap();
        assert!(sent.starts_with("data:image/png;base64,"));
    }

    #[tokio::test]
    async fn nothing_is_asked_for_when_it_cannot_be_saved() {
        // Nobody listens there: reaching it would be another error.
        let tool = backend("http://127.0.0.1:1/x", Arc::default());
        let made = tool
            .call_tool(TOOL, r#"{"prompt":"a cat","path":"gone/b.png"}"#)
            .await;
        assert!(
            made.text.contains("cannot save to gone/b.png"),
            "{}",
            made.text
        );
        assert!(tool.approval(TOOL, r#"{"prompt":"a cat"}"#).is_none());
    }
}
