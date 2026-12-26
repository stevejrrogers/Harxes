//! Signing in: with GitHub for Copilot, in the browser for the others.

use std::sync::mpsc;

use eframe::egui::{self, RichText};

use harxes_core_domain::ports::ConfigStorePort;
use harxes_infra_auth::oauth;

use crate::copilot::{self, Account, LoginUpdate};
use crate::theme::{self, pal, semibold};
use crate::widgets::{self, Kind};
use crate::{compose, DesktopApp};

/// News of a sign-in in the browser.
enum BrowserUpdate {
    Page(String),
    Done(String),
    Failed(String),
}

pub(crate) struct SignIn {
    updates: mpsc::Receiver<LoginUpdate>,
    sender: mpsc::Sender<LoginUpdate>,
    /// Who is signed in; `None` until known.
    pub(crate) account: Option<Option<Account>>,
    /// The code to enter and where, while waiting for the user.
    code: Option<(String, String)>,
    task: Option<tokio::task::AbortHandle>,
    error: Option<String>,
    browser_updates: mpsc::Receiver<BrowserUpdate>,
    browser_sender: mpsc::Sender<BrowserUpdate>,
    /// The provider being signed in to, and its page once known.
    browser: Option<(String, Option<String>)>,
    /// Which account a provider has, by provider and address; asking the
    /// credential store on every frame would be slow.
    browser_account: Option<(String, Option<String>)>,
}

impl Default for SignIn {
    fn default() -> Self {
        let (sender, updates) = mpsc::channel();
        let (browser_sender, browser_updates) = mpsc::channel();
        Self {
            updates,
            sender,
            account: None,
            code: None,
            task: None,
            error: None,
            browser_updates,
            browser_sender,
            browser: None,
            browser_account: None,
        }
    }
}

impl DesktopApp {
    pub(crate) fn refresh_account(&mut self) {
        let sender = self.sign_in.sender.clone();
        self.runtime.spawn(async move {
            // Failing to ask is not news: sending a message reports it.
            if let Ok(account) = copilot::account().await {
                let _ = sender.send(LoginUpdate::Account(account));
            }
        });
    }

    pub(crate) fn start_sign_in(&mut self) {
        self.cancel_sign_in();
        let sender = self.sign_in.sender.clone();
        let task = self.runtime.spawn(async move {
            let codes = sender.clone();
            let send = move |update| {
                let _ = codes.send(update);
            };
            let update = match copilot::sign_in(send).await {
                Ok(account) => LoginUpdate::Complete(account),
                Err(error) => LoginUpdate::Failed(error),
            };
            let _ = sender.send(update);
        });
        self.sign_in.task = Some(task.abort_handle());
    }

    pub(crate) fn cancel_sign_in(&mut self) {
        if let Some(task) = self.sign_in.task.take() {
            task.abort();
        }
        self.sign_in.code = None;
        self.sign_in.error = None;
        self.sign_in.browser = None;
        self.sign_in.browser_account = None;
    }

    fn sign_out(&mut self) {
        self.cancel_sign_in();
        self.sign_in.account = None;
        let sender = self.sign_in.sender.clone();
        self.runtime.spawn(async move {
            let (account, error) = match copilot::sign_out().await {
                Ok(account) => (Ok(account), None),
                Err(error) => (copilot::account().await, Some(error)),
            };
            if let Ok(account) = account {
                let _ = sender.send(LoginUpdate::Account(account));
            }
            if let Some(error) = error {
                let _ = sender.send(LoginUpdate::Failed(error));
            }
        });
    }

    pub(crate) fn start_browser_sign_in(&mut self, id: &str, service: oauth::Service) {
        self.cancel_sign_in();
        if let oauth::Service::LiteLlm(address) = &service {
            if let Err(error) = compose::save_litellm(address) {
                self.sign_in.error = Some(error);
                return;
            }
            self.config = self.config_store.load();
        }
        let sender = self.sign_in.browser_sender.clone();
        let task = self.runtime.spawn(async move {
            let pages = sender.clone();
            let open = move |page| {
                let _ = pages.send(BrowserUpdate::Page(page));
            };
            let update = match oauth::sign_in(&service, open).await {
                Ok(account) => BrowserUpdate::Done(account),
                Err(error) => BrowserUpdate::Failed(error),
            };
            let _ = sender.send(update);
        });
        self.sign_in.task = Some(task.abort_handle());
        self.sign_in.browser = Some((id.to_string(), None));
    }

    fn poll_browser_sign_in(&mut self, ctx: &egui::Context) {
        while let Ok(update) = self.sign_in.browser_updates.try_recv() {
            // Left over from a sign-in that was cancelled.
            let Some((id, page)) = &mut self.sign_in.browser else {
                continue;
            };
            let id = id.clone();
            match update {
                BrowserUpdate::Page(url) => {
                    ctx.open_url(egui::OpenUrl::new_tab(&url));
                    *page = Some(url);
                }
                BrowserUpdate::Done(account) => {
                    self.cancel_sign_in();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    let name = compose::provider_name(&id);
                    self.say(format!("Signed in to {name} as {account}."));
                    self.settings_open = false;
                    self.use_provider(&id);
                }
                BrowserUpdate::Failed(error) => {
                    self.cancel_sign_in();
                    self.sign_in.error = Some(format!("Not signed in: {error}."));
                }
            }
        }
    }

    /// Switch to a provider that is connected, with its own default model.
    pub(crate) fn use_provider(&mut self, id: &str) {
        if self.chat.busy() {
            return self.say("Choose the provider again once the reply is done.");
        }
        let model = match compose::resolve_provider(id) {
            Ok(provider) => compose::effective_model(&provider, None),
            Err(error) => return self.say(error),
        };
        if self.chat.provider_id != id || self.chat.model.is_empty() {
            self.chat.provider_id = id.to_string();
            self.set_model(&model);
        }
        self.reconnect();
    }

    /// Sign in to, or out of, a provider that does so in the browser.
    pub(crate) fn browser_panel(&mut self, ui: &mut egui::Ui, id: &str, service: oauth::Service) {
        let p = pal();
        let dim = |text: &str| RichText::new(text).size(13.0).color(p.text_dim);
        let name = compose::provider_name(id);
        let key = format!("{id} {service:?}");
        let known = self.sign_in.browser_account.as_ref();
        if known.is_none_or(|(asked, _)| *asked != key) {
            self.sign_in.browser_account = Some((key, oauth::account(&service)));
        }
        let account = self.sign_in.browser_account.clone().and_then(|(_, a)| a);
        let waiting = self.sign_in.browser.clone().filter(|(to, _)| to == id);
        if let Some((_, page)) = waiting {
            ui.label(dim("Waiting for your approval in the browser…"));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if let Some(page) = page {
                    if widgets::button(ui, "Open it again", Kind::Secondary, true).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(page));
                    }
                }
                if widgets::button(ui, "Cancel", Kind::Ghost, true).clicked() {
                    self.cancel_sign_in();
                }
            });
            return;
        }
        if let Some(account) = account {
            ui.label(RichText::new(format!("Signed in as {account}")).font(semibold(14.0)));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if self.chat.provider_id != id
                    && widgets::button(ui, &format!("Use {name}"), Kind::Primary, true).clicked()
                {
                    self.settings_open = false;
                    self.use_provider(id);
                }
                if widgets::button(ui, "Sign out", Kind::Secondary, true).clicked() {
                    self.browser_sign_out(id, service);
                }
            });
        } else {
            let label = match id {
                // The wording OpenAI asks for.
                "chatgpt" => "Continue with ChatGPT".to_string(),
                "litellm" => "Sign in through the proxy".to_string(),
                _ => format!("Sign in with {name}"),
            };
            let kind = match id {
                "litellm" => Kind::Secondary,
                _ => Kind::Primary,
            };
            if widgets::button(ui, &label, kind, true).clicked() {
                self.start_browser_sign_in(id, service);
            }
        }
        if let Some(error) = &self.sign_in.error {
            ui.add_space(4.0);
            ui.label(RichText::new(error).size(13.0).color(p.err));
        }
    }

    fn browser_sign_out(&mut self, id: &str, service: oauth::Service) {
        self.cancel_sign_in();
        // Forgetting is quick; telling the service may take a moment.
        let result = self.runtime.block_on(async {
            let time = std::time::Duration::from_secs(5);
            tokio::time::timeout(time, oauth::sign_out(&service)).await
        });
        if let Ok(Err(error)) = result {
            self.sign_in.error = Some(error);
        }
        if self.chat.provider_id == id {
            self.reconnect();
        }
    }

    pub(crate) fn poll_sign_in(&mut self, ctx: &egui::Context) {
        self.poll_browser_sign_in(ctx);
        while let Ok(update) = self.sign_in.updates.try_recv() {
            match update {
                LoginUpdate::Account(account) => {
                    let before = self.sign_in.account.replace(account);
                    // `None` right after signing out: the agent still holds
                    // the account it started with.
                    let left = before.is_none() && self.sign_in.account == Some(None);
                    if left && self.chat.provider_id == "copilot" {
                        self.reconnect();
                    }
                }
                LoginUpdate::DeviceCode { code, url } => self.sign_in.code = Some((code, url)),
                LoginUpdate::Complete(account) => {
                    self.cancel_sign_in();
                    self.say(format!("Signed in to GitHub as {}.", account.login));
                    self.sign_in.account = Some(Some(account));
                    self.settings_open = false;
                    self.use_provider("copilot");
                }
                LoginUpdate::Failed(error) => {
                    self.cancel_sign_in();
                    self.sign_in.error = Some(error);
                }
            }
        }
    }

    /// Whether the start screen should ask to sign in instead of suggesting
    /// what to do: nothing can be sent yet.
    pub(crate) fn needs_sign_in(&self) -> bool {
        let signed_out = self.sign_in.account == Some(None);
        self.sign_in.task.is_some()
            || self.startup_error.is_some()
            || (self.chat.provider_id == "copilot" && signed_out)
    }

    /// Every way to get going, for the start screen.
    pub(crate) fn connect_panel(&mut self, ui: &mut egui::Ui) {
        if let Some((id, _)) = self.sign_in.browser.clone() {
            return self.browser_panel(ui, &id, oauth::Service::ChatGpt);
        }
        self.sign_in_panel(ui);
        if self.sign_in.task.is_some() {
            return;
        }
        ui.add_space(10.0);
        if widgets::button(ui, "Continue with ChatGPT", Kind::Secondary, true).clicked() {
            self.start_browser_sign_in("chatgpt", oauth::Service::ChatGpt);
        }
        ui.add_space(6.0);
        if widgets::button(ui, "Work offline on this computer", Kind::Secondary, true).clicked() {
            match compose::running_local() {
                Some(id) => self.use_provider(id),
                None => self.say(
                    "There is no model on this computer yet. In a terminal, run `harxes-cli --local setup`, \
                     then `harxes-cli --local get OWNER/NAME`.",
                ),
            }
        }
        ui.add_space(2.0);
        let more = "Claude, Gemini, OpenRouter, LiteLLM and others";
        if widgets::button(ui, more, Kind::Ghost, true).clicked() {
            self.open_settings();
        }
    }

    /// The account, or the steps to sign in.
    pub(crate) fn sign_in_panel(&mut self, ui: &mut egui::Ui) {
        let p = pal();
        let dim = |text: &str| RichText::new(text).size(13.0).color(p.text_dim);
        if let Some((code, url)) = self.sign_in.code.clone() {
            ui.label(dim("Enter this code on GitHub and approve:"));
            ui.add_space(4.0);
            ui.label(RichText::new(&code).font(theme::mono(28.0)).color(p.text));
            ui.add_space(8.0);
            if widgets::button(ui, "Copy code and open GitHub", Kind::Primary, true).clicked() {
                ui.ctx().copy_text(code);
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
            ui.add_space(4.0);
            ui.label(dim("Waiting for your approval in the browser…"));
            if widgets::button(ui, "Cancel", Kind::Ghost, true).clicked() {
                self.cancel_sign_in();
            }
            return;
        }
        if self.sign_in.task.is_some() && self.sign_in.browser.is_none() {
            ui.label(dim("Contacting GitHub…"));
            return;
        }
        match self.sign_in.account.clone() {
            None => {
                ui.label(dim("Checking your GitHub account…"));
            }
            Some(Some(account)) => {
                ui.label(RichText::new(&account.login).font(semibold(15.0)));
                if let Some(plan) = &account.plan {
                    ui.label(dim(&format!("Copilot plan: {plan}")));
                }
                ui.add_space(6.0);
                if self.chat.provider_id != "copilot" {
                    if widgets::button(ui, "Use GitHub Copilot", Kind::Primary, true).clicked() {
                        self.settings_open = false;
                        self.use_provider("copilot");
                    }
                } else if account.own {
                    if widgets::button(ui, "Sign out", Kind::Secondary, true).clicked() {
                        self.sign_out();
                    }
                } else {
                    ui.label(dim("Signed in through the GitHub CLI or your environment."));
                }
            }
            Some(None) => {
                if widgets::button(ui, "Sign in with GitHub", Kind::Primary, true).clicked() {
                    self.start_sign_in();
                }
                ui.add_space(4.0);
                ui.label(dim("Uses your GitHub Copilot plan. No API key needed."));
            }
        }
        if let Some(error) = &self.sign_in.error {
            ui.add_space(4.0);
            ui.label(RichText::new(error).size(13.0).color(p.err));
        }
    }
}
