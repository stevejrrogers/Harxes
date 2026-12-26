//! The command behind `/local` and `--local`: the engine and models that
//! Harxes runs by itself.

use std::path::Path;
use std::sync::Mutex;

use harxes_infra_llm::store::{self, Download};

use crate::compose::default_config_dir;

/// What the user was shown and has not agreed to yet.
#[derive(Default)]
struct Offer {
    engine: Option<Download>,
    model: Option<Download>,
}

static OFFER: Mutex<Option<Offer>> = Mutex::new(None);

#[derive(Debug, Default, Clone)]
pub struct Done {
    pub text: String,
    /// Something is offered; `yes` fetches it.
    pub waits: bool,
    /// A model that can be used from now on.
    #[allow(dead_code)] // The command line only names it.
    pub model: Option<String>,
}

fn say(text: impl Into<String>) -> Done {
    Done {
        text: text.into(),
        ..Done::default()
    }
}

pub const HOW: &str = "Get a model from huggingface.co with `get OWNER/NAME`, such as `get ggml-org/gpt-oss-20b-GGUF` (12 GB, for 24 GB of memory or more), or take in a `.gguf` file you have with `add FILE`. `remove NAME` deletes one.";

/// `progress` gets each new percent of a download.
pub async fn command(argument: &str, progress: impl Fn(u64)) -> Result<Done, String> {
    let home = default_config_dir();
    let home = Path::new(&home);
    let (action, rest) = argument
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((argument.trim(), ""));
    let rest = rest.trim();
    match (action, rest) {
        ("" | "list", "") => Ok(say(list(home))),
        ("setup", "") => {
            let engine = Some(store::engine_download().await?);
            Ok(offer(Offer {
                engine,
                model: None,
            }))
        }
        ("get", rest) if !rest.is_empty() => {
            let (repository, file) = match rest.split_once(char::is_whitespace) {
                Some((repository, file)) => (repository, Some(file.trim())),
                None => (rest, None),
            };
            let model = Some(store::model_download(repository, file).await?);
            // A model is of no use without the engine, so both are one step.
            let engine = match store::engine(home) {
                Some(_) => None,
                None => Some(store::engine_download().await?),
            };
            Ok(offer(Offer { engine, model }))
        }
        ("yes", "") => {
            let offer = OFFER.lock().ok().and_then(|mut offer| offer.take());
            let offer = offer.ok_or("nothing is waiting to be downloaded")?;
            fetch(home, offer, progress).await
        }
        ("add", file) if !file.is_empty() => {
            let file = match file.strip_prefix("~/") {
                Some(rest) => {
                    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest)
                }
                None => file.into(),
            };
            let name = tokio::task::spawn_blocking({
                let home = home.to_path_buf();
                move || store::add(&home, &file)
            })
            .await
            .map_err(|error| error.to_string())??;
            Ok(added(home, name))
        }
        ("remove", name) if !name.is_empty() => {
            store::remove(home, name)?;
            Ok(say(format!("Removed {name}.")))
        }
        _ => Err("use setup, get OWNER/NAME [FILE], add FILE, list or remove NAME".into()),
    }
}

fn list(home: &Path) -> String {
    let models = store::models(home);
    let mut lines: Vec<String> = models
        .iter()
        .map(|(name, file)| {
            let bytes = std::fs::metadata(file).map_or(0, |file| file.len());
            format!("- **{name}**, {}", store::size(bytes))
        })
        .collect();
    if models.is_empty() {
        lines.push("No models on this computer yet.".into());
    }
    if store::engine(home).is_none() {
        lines.push("The engine that runs them comes with the first `get`, or with `setup`.".into());
    }
    lines.push(format!("\n{HOW}"));
    lines.join("\n")
}

fn offer(offer: Offer) -> Done {
    let parts = offer.engine.iter().chain(&offer.model);
    let parts: Vec<String> = parts.map(|one| format!("- {}", one.describe())).collect();
    let total = offer.engine.iter().chain(&offer.model).map(|one| one.size);
    let total = store::size(total.sum());
    if let Ok(mut waiting) = OFFER.lock() {
        *waiting = Some(offer);
    }
    Done {
        text: format!("This downloads {total}:\n{}", parts.join("\n")),
        waits: true,
        model: None,
    }
}

async fn fetch(home: &Path, offer: Offer, progress: impl Fn(u64)) -> Result<Done, String> {
    let sizes = offer.engine.iter().chain(&offer.model).map(|one| one.size);
    let total = sizes.sum::<u64>().max(1);
    let shown = std::sync::atomic::AtomicU64::new(0);
    let tell = |bytes: u64| {
        let percent = bytes * 100 / total;
        if percent > shown.swap(percent, std::sync::atomic::Ordering::Relaxed) {
            progress(percent);
        }
    };
    let mut before = 0;
    if let Some(engine) = &offer.engine {
        store::fetch_engine(home, engine, &tell).await?;
        before = engine.size;
    }
    match &offer.model {
        None => Ok(say("The engine is ready.")),
        Some(model) => {
            let name = store::fetch_model(home, model, |got| tell(before + got)).await?;
            Ok(added(home, name))
        }
    }
}

fn added(home: &Path, name: String) -> Done {
    let text = match store::engine(home) {
        Some(_) => format!("{name} is ready. Use it with the provider `local`."),
        None => format!("{name} is here. It needs the engine too; get that with `setup`."),
    };
    let ready = store::engine(home).is_some();
    Done {
        text,
        waits: false,
        model: Some(name).filter(|_| ready),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nothing_is_fetched_that_was_not_offered() {
        let error = command("yes", |_| {}).await.unwrap_err();
        assert!(error.contains("nothing is waiting"), "{error}");
        assert!(command("get", |_| {}).await.is_err());
        assert!(command("get ../x", |_| {}).await.is_err());
        assert!(command("list", |_| {})
            .await
            .unwrap()
            .text
            .contains("get OWNER/NAME"));
    }
}
