//! Models that Harxes runs by itself. The engine is a program of its own, so
//! that one that crashes does not take the chat along; it starts with the
//! first message and ends with Harxes.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use harxes_core_domain::domain::value_objects::{Message, ProviderId, ToolSpec};
use harxes_core_domain::ports::{AgentResponse, LlmError, LlmPort, TextDeltaSink};
use serde_json::Value;
use tokio::sync::Mutex;

use super::openai::OpenAiClient;
use crate::store;

/// Enough for the tools and some files, without filling a laptop's memory.
const CONTEXT: &str = "32768";
/// How long a large model may take to load from disk.
const PATIENCE: Duration = Duration::from_secs(300);

pub const NO_ENGINE: &str =
    "the engine for models on this computer is missing; get it with /local setup, or `harxes-cli --local setup`";
pub const NO_MODEL: &str = "there is no model on this computer yet; get one with /local get OWNER/NAME, such as ggml-org/gpt-oss-20b-GGUF (12 GB), or take in a file with /local add FILE. On the command line it is `harxes-cli --local`";

struct Running {
    file: PathBuf,
    process: Child,
    /// Its chat address, and the key it asks for.
    chat: (String, String),
    context: u64,
}

impl Drop for Running {
    fn drop(&mut self) {
        stop(&mut self.process);
    }
}

/// The engine ends when its input does.
fn stop(process: &mut Child) {
    drop(process.stdin.take());
    if cfg!(not(unix)) {
        let _ = process.kill();
    }
    let _ = process.wait();
}

/// One model at a time for the whole app: two would not fit in memory.
static RUNNING: Mutex<Option<Running>> = Mutex::const_new(None);

pub struct BuiltInClient {
    home: PathBuf,
    effort: Option<String>,
}

impl BuiltInClient {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            effort: None,
        }
    }

    pub fn with_effort(mut self, level: Option<String>) -> Self {
        self.effort = level;
        self
    }

    fn chat(&self, (address, key): &(String, String)) -> OpenAiClient {
        OpenAiClient::new(address, Arc::new(key.clone()))
            .with_effort(self.effort.clone())
            .with_thought_returned()
    }

    async fn ready(&self, model: &str) -> Result<(OpenAiClient, u64), LlmError> {
        let models = store::models(&self.home);
        if models.is_empty() {
            return Err(LlmError::Request(NO_MODEL.into()));
        }
        let found = models.into_iter().find(|(name, _)| name == model);
        let (_, file) = found.ok_or_else(|| {
            LlmError::Request(format!("there is no model {model} on this computer"))
        })?;
        let engine =
            store::engine(&self.home).ok_or_else(|| LlmError::Request(NO_ENGINE.into()))?;
        let mut running = RUNNING.lock().await;
        if let Some(now) = running.as_mut().filter(|now| now.file == file) {
            if matches!(now.process.try_wait(), Ok(None)) {
                return Ok((self.chat(&now.chat), now.context));
            }
        }
        // The one before makes room first.
        *running = None;
        let log = self.home.join("engine.log");
        let now = start(&engine, file, &log)
            .await
            .map_err(LlmError::Request)?;
        let ready = (self.chat(&now.chat), now.context);
        *running = Some(now);
        Ok(ready)
    }
}

/// A program that is killed cannot clean up, so the engine is watched by a
/// shell that ends it once Harxes, at the other end of its input, is gone.
#[cfg(unix)]
fn watched(engine: &Path) -> Command {
    const WATCH: &str = r#"exec 3<&0
"$0" "$@" </dev/null 3<&- &
engine=$!
(cat <&3 >/dev/null; kill "$engine" 2>/dev/null) &
exec 3<&-
wait "$engine""#;
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(WATCH).arg(engine);
    command
}

#[cfg(not(unix))]
fn watched(engine: &Path) -> Command {
    Command::new(engine)
}

fn random_key() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

async fn start(engine: &Path, file: PathBuf, log: &Path) -> Result<Running, String> {
    let failed = |error: std::io::Error| format!("the engine could not be started: {error}");
    // Free now, and nobody else is likely to take it within the moment.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map_err(failed)?
        .port();
    let key = random_key()?;
    let output = std::fs::File::create(log).map_err(failed)?;
    let process = watched(engine)
        .arg("--model")
        .arg(&file)
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["--ctx-size", CONTEXT, "--parallel", "1", "--jinja"])
        // Other programs and pages on this computer have no business here.
        // In the environment, as arguments are for everyone to see.
        .env("LLAMA_API_KEY", &key)
        .stdin(Stdio::piped())
        .stdout(output.try_clone().map_err(failed)?)
        .stderr(output)
        .spawn()
        .map_err(failed)?;
    let address = format!("http://127.0.0.1:{port}");
    let mut running = Running {
        file,
        process,
        chat: (format!("{address}/v1/chat/completions"), key.clone()),
        context: 0,
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .unwrap_or_default();
    let started = std::time::Instant::now();
    loop {
        if !matches!(running.process.try_wait(), Ok(None)) {
            return Err(format!("the model could not be loaded: {}", reason(log)));
        }
        let health = http.get(format!("{address}/health")).send().await;
        if health.is_ok_and(|reply| reply.status().is_success()) {
            break;
        }
        if started.elapsed() > PATIENCE {
            return Err("the model took too long to load".into());
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let about = http
        .get(format!("{address}/props"))
        .bearer_auth(key)
        .send()
        .await;
    let about: Value = match about {
        Ok(reply) => reply.json().await.unwrap_or_default(),
        Err(_) => Value::Null,
    };
    let context = about.pointer("/default_generation_settings/n_ctx");
    running.context = context.and_then(Value::as_u64).unwrap_or(8_192);
    Ok(running)
}

/// The last line of the log that tells of an error, or else the last one.
fn reason(log: &Path) -> String {
    let text = std::fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let told = lines.iter().rev().find(|line| line.contains("error"));
    let line = told.or(lines.last()).copied().unwrap_or("no reason given");
    line.chars().take(300).collect()
}

/// How often to ask in all when a reply cannot be read.
const TRIES: u32 = 4;

/// Small models now and then break their own format, and the engine then
/// refuses the whole reply. Asked again they word it anew.
fn garbled(error: &LlmError) -> bool {
    error.to_string().contains("does not match the expected")
}

fn free(mut reply: AgentResponse) -> AgentResponse {
    reply.usage.billed_nano_usd = Some(0);
    reply
}

#[async_trait]
impl LlmPort for BuiltInClient {
    async fn models(&self) -> Result<Vec<(String, String)>, LlmError> {
        let models = store::models(&self.home);
        if models.is_empty() {
            return Err(LlmError::Request(NO_MODEL.into()));
        }
        let names = models.into_iter().map(|(name, _)| (name.clone(), name));
        Ok(names.collect())
    }

    async fn context_window(&self, model_id: &str) -> Option<u64> {
        self.ready(model_id).await.ok().map(|(_, context)| context)
    }

    async fn generate(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        temperature: Option<f64>,
    ) -> Result<AgentResponse, LlmError> {
        let (chat, _) = self.ready(model_id).await?;
        let mut tries = 1;
        loop {
            let reply = chat.generate(provider, model_id, messages, tools, temperature);
            match reply.await {
                Err(error) if garbled(&error) && tries < TRIES => tries += 1,
                reply => return reply.map(free),
            }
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
        let (chat, _) = self.ready(model_id).await?;
        let shown = Arc::new(AtomicBool::new(false));
        let mark = shown.clone();
        let on_delta: TextDeltaSink = Arc::new(move |text| {
            mark.store(true, Ordering::Relaxed);
            on_delta(text);
        });
        let mut tries = 1;
        loop {
            let on_delta = on_delta.clone();
            let reply =
                chat.generate_stream(provider, model_id, messages, tools, temperature, on_delta);
            match reply.await {
                // Text the user has seen would come twice.
                Err(error)
                    if garbled(&error) && tries < TRIES && !shown.load(Ordering::Relaxed) =>
                {
                    tries += 1;
                }
                reply => return reply.map(free),
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn script(name: &str, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let file = std::env::temp_dir().join(format!("hx-engine-{name}-{}", std::process::id()));
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    #[tokio::test]
    async fn a_model_that_does_not_load_says_why() {
        let engine = script(
            "bad",
            "#!/bin/sh\necho 'error: unknown model kind'\necho bye\nexit 1\n",
        );
        let log = engine.with_extension("log");
        let error = start(&engine, "m.gguf".into(), &log).await.err().unwrap();
        assert!(error.contains("unknown model kind"), "{error}");
        std::fs::remove_file(engine).unwrap();
        std::fs::remove_file(log).unwrap();
    }

    #[test]
    fn the_engine_ends_when_harxes_is_gone() {
        let engine = script("long", "#!/bin/sh\necho $$ > \"$1\"\nexec sleep 60\n");
        let note = engine.with_extension("pid");
        let mut process = watched(&engine)
            .arg(&note)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let written = || std::fs::read_to_string(&note).unwrap_or_default();
        while written().trim().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(process.try_wait(), Ok(None)));
        // As when Harxes is killed: the system closes its end.
        stop(&mut process);
        let alive = Command::new("kill").args(["-0", written().trim()]).output();
        assert!(!alive.unwrap().status.success());
        std::fs::remove_file(engine).unwrap();
        std::fs::remove_file(note).unwrap();
    }
}
