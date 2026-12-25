//! Signing in with GitHub, the only step Copilot needs.

use std::sync::mpsc;

use eframe::egui::{self, RichText};

use crate::copilot::{self, Account, LoginUpdate};
use crate::theme::{self, pal, semibold};
use crate::widgets::{self, Kind};
use crate::DesktopApp;

pub(crate) struct SignIn {
    updates: mpsc::Receiver<LoginUpdate>,
    sender: mpsc::Sender<LoginUpdate>,
    /// Who is signed in; `None` until known.
    pub(crate) account: Option<Option<Account>>,
    /// The code to enter and where, while waiting for the user.
    code: Option<(String, String)>,
    task: Option<tokio::task::AbortHandle>,
    error: Option<String>,
}

impl Default for SignIn {
    fn default() -> Self {
        let (sender, updates) = mpsc::channel();
        Self {
            updates,
            sender,
            account: None,
            code: None,
            task: None,
            error: None,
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

    pub(crate) fn poll_sign_in(&mut self) {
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
                    self.use_copilot();
                }
                LoginUpdate::Failed(error) => {
                    self.cancel_sign_in();
                    self.sign_in.error = Some(error);
                }
            }
        }
    }

    /// Make Copilot the provider, and start with the new account.
    fn use_copilot(&mut self) {
        if self.chat.busy() {
            return;
        }
        if self.chat.provider_id != "copilot" {
            self.chat.provider_id = "copilot".into();
            self.set_model("auto");
        }
        self.reconnect();
    }

    /// Whether the start screen should ask to sign in instead of suggesting
    /// what to do: nothing can be sent yet.
    pub(crate) fn needs_sign_in(&self) -> bool {
        let signed_out = self.sign_in.account == Some(None);
        self.sign_in.task.is_some()
            || self.startup_error.is_some()
            || (self.chat.provider_id == "copilot" && signed_out)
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
        if self.sign_in.task.is_some() {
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
                        self.use_copilot();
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
