//! Connecting to a provider: signing in, or typing its key.

use harxes_core_domain::ports::SecretsVaultPort;
use harxes_infra_auth::{oauth, EnvSecretsVault};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

use super::{copy_to_clipboard, open_in_browser, App, Background, NoteLine};
use crate::compose;
use crate::copilot::{self, LoginUpdate};

/// A sign-in in the browser, for any provider but Copilot.
pub(super) enum BrowserLogin {
    Page(String),
    /// Provider and account.
    Done(String, String),
    Failed(String),
}

/// A question asked in place of the message box, so that a key never ends up
/// in the message history.
pub(super) struct Prompt {
    pub provider: String,
    /// LiteLLM's address, asked before its key.
    address: Option<String>,
    value: String,
}

impl Prompt {
    fn asks_address(&self) -> bool {
        self.provider == "litellm" && self.address.is_none()
    }

    pub fn title(&self) -> String {
        let name = compose::provider_name(&self.provider);
        if self.asks_address() {
            format!("Address of your {name} proxy")
        } else {
            format!("{name} key")
        }
    }

    pub fn hint(&self) -> String {
        if self.asks_address() {
            return "Such as localhost:4000 or https://ai.example.com".into();
        }
        match compose::key_page(&self.provider) {
            Some(page) => format!("Make one at {page}, then paste it here"),
            None => "Your virtual key (sk-…). Leave it empty to sign in in the browser".into(),
        }
    }

    /// What may be shown of the answer.
    pub fn shown(&self) -> String {
        if self.asks_address() {
            self.value.clone()
        } else {
            "•".repeat(self.value.chars().count().min(40))
        }
    }

    pub fn insert(&mut self, text: &str) {
        let typed = text
            .chars()
            .filter(|c| !c.is_whitespace() && !c.is_control());
        self.value.extend(typed);
    }
}

impl App {
    /// Do what a provider needs to be used, then switch to it.
    pub(super) fn connect_provider(&mut self, id: &str) {
        let id = match id.to_lowercase().as_str() {
            "github" => "copilot",
            "claude" => "anthropic",
            "google" => "gemini",
            _ => id,
        };
        if !compose::available_providers()
            .iter()
            .any(|known| known == id)
        {
            return self.say(format!(
                "There is no provider {id}. Type /login to see them all."
            ));
        }
        self.cancel_login();
        match id {
            "copilot" => self.github_login(),
            "chatgpt" => self.browser_login(oauth::Service::ChatGpt, id),
            "openrouter" => self.browser_login(oauth::Service::OpenRouter, id),
            _ if compose::is_local(id) => self.set_provider(id),
            _ => {
                self.prompt = Some(Prompt {
                    provider: id.to_string(),
                    address: None,
                    value: String::new(),
                })
            }
        }
    }

    pub(super) fn cancel_login(&mut self) {
        self.prompt = None;
        if let Some(earlier) = self.login.take() {
            earlier.abort();
        }
    }

    pub(super) fn handle_prompt_key(&mut self, key: KeyEvent) {
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Enter => self.answer_prompt(),
            KeyCode::Backspace => {
                prompt.value.pop();
            }
            KeyCode::Char(c) => prompt.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
    }

    fn answer_prompt(&mut self) {
        let Some(mut prompt) = self.prompt.take() else {
            return;
        };
        let value = std::mem::take(&mut prompt.value);
        if prompt.asks_address() {
            if !value.is_empty() {
                prompt.address = Some(value);
            }
            self.prompt = Some(prompt);
            return;
        }
        if let Some(address) = &prompt.address {
            if let Err(error) = compose::save_litellm(address) {
                return self.report(Err(error));
            }
            if value.is_empty() {
                let service = oauth::Service::LiteLlm(compose::litellm_endpoint(address));
                return self.browser_login(service, "litellm");
            }
        } else if value.is_empty() {
            self.prompt = Some(prompt);
            return;
        }
        let name = match compose::resolve_provider(&prompt.provider) {
            Ok(compose::ResolvedProvider::Native(provider)) => provider.api_key_env_var.to_string(),
            Ok(compose::ResolvedProvider::Custom(provider)) => provider.api_key_env,
            Err(error) => return self.report(Err(error)),
        };
        if let Err(error) = EnvSecretsVault.set_secret(&name, &value) {
            return self.report(Err(format!("Could not save the key: {error}")));
        }
        // The environment wins over a saved key, which would be puzzling.
        if EnvSecretsVault.get_secret(&name).as_deref() != Some(value.as_str()) {
            self.say(format!(
                "Saved, but {name} is set in your environment and is used instead."
            ));
        }
        self.set_provider(&prompt.provider);
    }

    fn browser_login(&mut self, service: oauth::Service, id: &str) {
        let name = compose::provider_name(id);
        self.say(format!("Opening {name} in your browser…"));
        let (results, id) = (self.background_tx.clone(), id.to_string());
        let task = self.runtime.spawn(async move {
            let pages = results.clone();
            let open = move |page| {
                let _ = pages.send(Background::Browser(BrowserLogin::Page(page)));
            };
            let update = match oauth::sign_in(&service, open).await {
                Ok(account) => BrowserLogin::Done(id, account),
                Err(error) => BrowserLogin::Failed(error),
            };
            let _ = results.send(Background::Browser(update));
        });
        self.login = Some(task.abort_handle());
    }

    pub(super) fn browser_update(&mut self, update: BrowserLogin) {
        match update {
            BrowserLogin::Page(page) => {
                open_in_browser(&page);
                self.say(format!(
                    "Approve in the browser. If it did not open, go to:\n{page}"
                ));
            }
            BrowserLogin::Done(id, account) => {
                self.login = None;
                self.say(format!("Signed in as {account}."));
                if self.chat.busy() {
                    return self.say(format!("Use /provider {id} once the reply is done."));
                }
                self.set_provider(&id);
            }
            BrowserLogin::Failed(error) => {
                self.login = None;
                self.report(Err(format!("Not signed in: {error}.")));
            }
        }
    }

    fn github_login(&mut self) {
        self.say("Contacting GitHub…");
        let results = self.background_tx.clone();
        let task = self.runtime.spawn(async move {
            let codes = results.clone();
            let send = move |update| {
                let _ = codes.send(Background::Login(update));
            };
            let update = match copilot::sign_in(send).await {
                Ok(account) => LoginUpdate::Complete(account),
                Err(error) => LoginUpdate::Failed(error),
            };
            let _ = results.send(Background::Login(update));
        });
        self.login = Some(task.abort_handle());
    }

    pub(super) fn logout(&mut self) {
        self.cancel_login();
        let id = self.chat.provider_id.clone();
        let results = self.background_tx.clone();
        if id == "copilot" {
            self.runtime.spawn(async move {
                let update = match copilot::sign_out().await {
                    Ok(account) => LoginUpdate::Account(account),
                    Err(error) => LoginUpdate::Failed(error),
                };
                let _ = results.send(Background::Login(update));
            });
            return;
        }
        let provider = compose::resolve_provider(&id);
        let (key, url) = match &provider {
            Ok(compose::ResolvedProvider::Native(p)) => (p.api_key_env_var, p.base_url),
            Ok(compose::ResolvedProvider::Custom(p)) => (&*p.api_key_env, &*p.base_url),
            Err(_) => return,
        };
        let removed = if key.is_empty() {
            Ok(())
        } else {
            EnvSecretsVault.delete_secret(key)
        };
        if let Err(error) = removed {
            return self.report(Err(format!("Could not remove the key: {error}")));
        }
        if let Some(service) = compose::sign_in_service(&id, url) {
            self.runtime.spawn(async move {
                if let Err(error) = oauth::sign_out(&service).await {
                    let _ = results.send(Background::Browser(BrowserLogin::Failed(error)));
                }
            });
        }
        self.chat.engine = None;
        self.say(format!(
            "{} is disconnected. Type /provider to connect again or to another one.",
            compose::provider_name(&id)
        ));
    }

    pub(super) fn login_update(&mut self, update: LoginUpdate) {
        match update {
            LoginUpdate::DeviceCode { code, url } => {
                let copied = if copy_to_clipboard(&code) {
                    " (copied)"
                } else {
                    ""
                };
                open_in_browser(&url);
                self.say(format!(
                    "Your code is {code}{copied}. Enter it at {url} and approve. \
                     Waiting; /login starts over."
                ));
            }
            LoginUpdate::Complete(account) => {
                self.login = None;
                let plan = account.plan.map(|plan| format!(" (Copilot {plan})"));
                self.say(format!(
                    "Signed in as {}{}.",
                    account.login,
                    plan.unwrap_or_default()
                ));
                if self.chat.busy() {
                    return self.say("Use /provider copilot once the reply is done.");
                }
                self.set_provider("copilot");
            }
            LoginUpdate::Failed(error) => {
                self.login = None;
                self.note(NoteLine::Error(error));
            }
            LoginUpdate::Account(None) => {
                self.say("Signed out of GitHub.");
                self.reconnect_copilot();
            }
            LoginUpdate::Account(Some(account)) => {
                self.say(format!(
                    "Harxes is signed out, but Copilot still works as {} through the GitHub CLI \
                     or a token in your environment. To end that too, run gh auth logout.",
                    account.login
                ));
                self.reconnect_copilot();
            }
        }
    }

    /// The running agent keeps the account it started with.
    fn reconnect_copilot(&mut self) {
        if self.chat.provider_id == "copilot" && !self.chat.busy() {
            self.connect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_never_shown() {
        let mut prompt = Prompt {
            provider: "litellm".into(),
            address: None,
            value: String::new(),
        };
        prompt.insert(" localhost:4000\n");
        assert_eq!(prompt.shown(), "localhost:4000");
        prompt.address = Some(std::mem::take(&mut prompt.value));
        prompt.insert("sk-secret\r\n");
        assert_eq!(prompt.shown(), "•••••••••");
        assert_eq!(prompt.value, "sk-secret");
    }
}
