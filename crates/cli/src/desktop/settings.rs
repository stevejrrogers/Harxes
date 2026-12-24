//! Provider and account settings.

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
use harxes_app::services::provider_registry::ProviderRegistry;
use harxes_core_domain::ports::{ConfigStorePort, ProviderConfig, SecretsVaultPort};
use harxes_infra_auth::EnvSecretsVault;

use crate::theme::{self, pal, semibold};
use crate::widgets::{self, icon_button, Icon, Kind};
use crate::{compose, copilot, DesktopApp};

#[derive(Default)]
pub(crate) struct SettingsDraft {
    pub(crate) provider_id: String,
    original_provider_id: Option<String>,
    model: String,
    base_url: String,
    api_key_env: String,
    api_key: String,
    custom: bool,
}

impl DesktopApp {
    pub(crate) fn refresh_copilot_auth_status(&mut self) {
        self.copilot_connected = EnvSecretsVault.has_stored_secret(copilot::TOKEN_KEY)
            || copilot::github_auth_available();
    }

    fn start_copilot_login(&mut self) {
        self.copilot_login_status = None;
        self.copilot_login_in_progress = true;
        self.settings_error = None;

        let updates = self.copilot_login_tx.clone();
        self.runtime.spawn(async move {
            let update = match copilot::github_cli_login(updates.clone()).await {
                Ok(()) => copilot::LoginUpdate::Complete,
                Err(error) => copilot::LoginUpdate::Failed(error),
            };
            let _ = updates.send(update);
        });
    }

    pub(crate) fn poll_copilot_login(&mut self) {
        while let Ok(update) = self.copilot_login_rx.try_recv() {
            match &update {
                copilot::LoginUpdate::DeviceCode { .. } => {}
                copilot::LoginUpdate::Complete => {
                    self.copilot_login_in_progress = false;
                    self.refresh_copilot_auth_status();
                    self.settings_notice = Some(
                        "GitHub login connected. Copilot access is checked when you send a request."
                            .into(),
                    );
                    if self.chat.provider_id == "copilot" {
                        self.reconnect();
                    }
                }
                copilot::LoginUpdate::Failed(error) => {
                    self.copilot_login_in_progress = false;
                    self.settings_error = Some(error.clone());
                }
            }
            self.copilot_login_status = Some(update);
        }
    }

    fn logout_copilot(&mut self) {
        match EnvSecretsVault.delete_secret(copilot::TOKEN_KEY) {
            Ok(()) => {
                self.copilot_login_status = None;
                self.settings_error = None;
                self.refresh_copilot_auth_status();
                self.settings_notice = Some(if self.copilot_connected {
                    "Removed the saved Harxes token. GitHub CLI sign-in is still available.".into()
                } else {
                    "Removed the saved Harxes GitHub token.".into()
                });
                if self.chat.provider_id == "copilot" {
                    self.reconnect();
                }
            }
            Err(error) => {
                self.settings_notice = None;
                self.settings_error = Some(format!(
                    "Could not remove the saved Harxes GitHub token: {error}"
                ));
            }
        }
    }

    pub(crate) fn draft_for_provider(&self, provider_id: &str) -> SettingsDraft {
        if provider_id == "copilot" {
            return SettingsDraft {
                provider_id: "copilot".into(),
                original_provider_id: None,
                model: if provider_id == self.chat.provider_id && !self.chat.model.is_empty() {
                    self.chat.model.clone()
                } else {
                    "auto".into()
                },
                base_url: String::new(),
                api_key_env: copilot::TOKEN_KEY.into(),
                api_key: String::new(),
                custom: false,
            };
        }
        if let Some(provider) = self.config.providers.get(provider_id) {
            return SettingsDraft {
                provider_id: provider.id.clone(),
                original_provider_id: Some(provider.id.clone()),
                model: if provider_id == self.chat.provider_id && !self.chat.model.is_empty() {
                    self.chat.model.clone()
                } else {
                    provider.default_model.clone()
                },
                base_url: provider.base_url.clone(),
                api_key_env: provider.api_key_env.clone(),
                api_key: String::new(),
                custom: true,
            };
        }
        if let Some(provider) = ProviderRegistry::find(provider_id) {
            return SettingsDraft {
                provider_id: provider.id.to_string(),
                original_provider_id: None,
                model: if provider_id == self.chat.provider_id && !self.chat.model.is_empty() {
                    self.chat.model.clone()
                } else {
                    provider.default_model.to_string()
                },
                base_url: provider.base_url.to_string(),
                api_key_env: provider.api_key_env_var.to_string(),
                api_key: String::new(),
                custom: false,
            };
        }
        SettingsDraft::default()
    }

    pub(crate) fn open_settings(&mut self) {
        self.refresh_copilot_auth_status();
        let mut providers = compose::available_providers();
        if !providers.iter().any(|id| id == "copilot") {
            providers.push("copilot".into());
        }
        self.settings_providers = providers;
        self.settings_key_cache = None;
        self.settings_draft = self.draft_for_provider(&self.chat.provider_id);
        self.settings_error = None;
        self.settings_notice = None;
        self.settings_open = true;
    }

    fn save_settings(&mut self) {
        if self.chat.busy() {
            self.settings_error =
                Some("Stop the running reply before changing the provider.".into());
            return;
        }
        self.settings_key_cache = None;
        let id = self.settings_draft.provider_id.trim().to_ascii_lowercase();
        let model = self.settings_draft.model.trim().to_string();
        let api_key_env = self.settings_draft.api_key_env.trim().to_string();
        let base_url = self.settings_draft.base_url.trim().to_string();

        if !valid_provider_id(&id) {
            self.settings_error =
                Some("Provider ID must use lowercase letters, numbers, '-' or '_'.".to_string());
            return;
        }
        if model.is_empty() {
            self.settings_error = Some("Model cannot be empty.".to_string());
            return;
        }
        if !valid_env_name(&api_key_env) {
            self.settings_error = Some("Enter a valid API-key environment variable name.".into());
            return;
        }
        self.settings_error = None;
        self.settings_notice = None;

        let mut config = self.config_store.load();
        if self.settings_draft.custom {
            if id == "copilot"
                || (ProviderRegistry::find(&id).is_some() && !config.providers.contains_key(&id))
            {
                self.settings_error = Some("That ID belongs to a built-in provider.".to_string());
                return;
            }
            if config.providers.contains_key(&id)
                && self.settings_draft.original_provider_id.as_deref() != Some(id.as_str())
            {
                self.settings_error = Some("A provider with that ID already exists.".into());
                return;
            }
            if !valid_endpoint(&base_url) {
                self.settings_error =
                    Some("Enter a valid http:// or https:// endpoint without spaces.".into());
                return;
            }
            if let Some(original_id) = &self.settings_draft.original_provider_id {
                if original_id != &id {
                    config.providers.remove(original_id);
                }
            }
            config.providers.insert(
                id.clone(),
                ProviderConfig {
                    id: id.clone(),
                    base_url,
                    default_model: model.clone(),
                    api_key_env: api_key_env.clone(),
                },
            );
        } else if id != "copilot" && ProviderRegistry::find(&id).is_none() {
            self.settings_error = Some("Select a built-in or configured provider.".into());
            return;
        }

        config.active_provider = Some(id.clone());
        config.active_model = Some(model.clone());
        let api_key = self.settings_draft.api_key.trim().to_string();
        if !api_key.is_empty() {
            if let Err(error) = EnvSecretsVault.set_secret(&api_key_env, &api_key) {
                self.settings_error = Some(format!("Could not save API key: {error}"));
                return;
            }
            self.settings_draft.api_key.clear();
        }
        if let Err(error) = self.config_store.save(&config) {
            self.settings_error = Some(error.to_string());
            return;
        }

        self.config = config;
        self.chat.provider_id = id;
        self.chat.model = model;
        self.reconnect();
        match self.startup_error.clone() {
            None => self.settings_open = false,
            error => self.settings_error = error,
        }
    }

    fn remove_saved_api_key(&mut self) {
        let key = self.settings_draft.api_key_env.trim().to_string();
        if key.is_empty() {
            return;
        }
        match EnvSecretsVault.delete_secret(&key) {
            Ok(()) => {
                self.settings_error = None;
                self.settings_notice = Some("Saved key removed from system storage.".into());
                self.reconnect();
            }
            Err(error) => {
                self.settings_notice = None;
                self.settings_error = Some(format!("Could not remove API key: {error}"));
            }
        }
    }

    fn add_custom_provider_draft(&mut self) {
        let mut id = "openai-compatible".to_string();
        let mut suffix = 2;
        while self.config.providers.contains_key(&id) {
            id = format!("openai-compatible-{suffix}");
            suffix += 1;
        }
        let env_suffix = id.replace('-', "_").to_ascii_uppercase();
        self.settings_draft = SettingsDraft {
            provider_id: id,
            original_provider_id: None,
            model: "gpt-4o".into(),
            base_url: "https://api.openai.com/v1/chat/completions".into(),
            api_key_env: format!("HARXES_{env_suffix}_API_KEY"),
            api_key: String::new(),
            custom: true,
        };
        self.settings_error = None;
        self.settings_notice = None;
    }

    fn add_litellm_draft(&mut self) {
        if self.config.providers.contains_key("litellm") {
            self.settings_draft = self.draft_for_provider("litellm");
        } else {
            self.settings_draft = SettingsDraft {
                provider_id: "litellm".into(),
                original_provider_id: None,
                model: String::new(),
                base_url: "http://localhost:4000/v1/chat/completions".into(),
                api_key_env: "LITELLM_API_KEY".into(),
                api_key: String::new(),
                custom: true,
            };
        }
        self.settings_error = None;
        self.settings_notice = None;
    }

    pub(crate) fn render_settings(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }

        let p = pal();
        let mut selected_provider = None;
        let mut add_custom = false;
        let mut add_litellm = false;
        let mut save = false;
        let mut cancel = false;
        let mut remove_key = false;
        let mut start_copilot_login = false;
        let mut logout_copilot = false;
        let available_providers = self.settings_providers.clone();
        let copilot_selected = self.settings_draft.provider_id == "copilot";
        let copilot_connected = self.copilot_connected;
        // Keychain probes are cached per api_key_env; invalidated when the
        // draft's env name changes or on open/save.
        let env_name = self.settings_draft.api_key_env.clone();
        let cache_stale = self
            .settings_key_cache
            .as_ref()
            .map(|(cached_env, _, _, _)| *cached_env != env_name)
            .unwrap_or(true);
        if cache_stale {
            let legacy = EnvSecretsVault.has_stored_secret(copilot::TOKEN_KEY);
            let configured =
                !env_name.is_empty() && EnvSecretsVault.get_secret(&env_name).is_some();
            let saved = !env_name.is_empty() && EnvSecretsVault.has_stored_secret(&env_name);
            self.settings_key_cache = Some((env_name.clone(), legacy, configured, saved));
        }
        let (_, legacy_copilot_token_saved, key_configured_raw, key_saved_raw) =
            self.settings_key_cache.clone().unwrap_or_default();
        let key_configured = !copilot_selected && key_configured_raw;
        let key_saved = !copilot_selected && key_saved_raw;
        let provider_name = |id: &str| -> String {
            match id {
                "" => "Select a provider".into(),
                "copilot" => "GitHub Copilot".into(),
                _ => ProviderRegistry::find(id)
                    .map(|provider| provider.display_name.to_string())
                    .unwrap_or_else(|| id.to_string()),
            }
        };

        let modal = egui::Modal::new(egui::Id::new("desktop-settings"))
            .backdrop_color(Color32::from_black_alpha(110))
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(16))
                    .shadow(theme::shadow())
                    .inner_margin(Margin::same(24)),
            )
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Settings").font(semibold(18.0)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        cancel |= icon_button(ui, Icon::Close, 30.0, "Close").clicked();
                    });
                });
                egui::ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 220.0).max(200.0))
                    .show(ui, |ui| {
                        field_label(ui, "Provider");
                        egui::ComboBox::from_id_salt("provider-select")
                            .width(ui.available_width())
                            .selected_text(provider_name(&self.settings_draft.provider_id))
                            .show_ui(ui, |ui| {
                                for id in &available_providers {
                                    let current = self.settings_draft.provider_id == *id;
                                    if ui.selectable_label(current, provider_name(id)).clicked() {
                                        selected_provider = Some(id.clone());
                                    }
                                }
                                ui.separator();
                                add_custom = ui
                                    .selectable_label(false, "Add OpenAI-compatible provider")
                                    .clicked();
                                add_litellm =
                                    ui.selectable_label(false, "Add LiteLLM").clicked();
                            });

                        if self.settings_draft.custom {
                            field(
                                ui,
                                "Provider ID",
                                &mut self.settings_draft.provider_id,
                                "my-provider",
                                false,
                            );
                            field(
                                ui,
                                "API endpoint",
                                &mut self.settings_draft.base_url,
                                "https://example.com/v1/chat/completions",
                                false,
                            );
                            if self.settings_draft.provider_id == "litellm" {
                                hint(ui, "Use the full LiteLLM /v1/chat/completions endpoint.");
                            }
                            field(
                                ui,
                                "API key variable name",
                                &mut self.settings_draft.api_key_env,
                                "MY_PROVIDER_API_KEY",
                                false,
                            );
                        } else if !copilot_selected {
                            hint(ui, &self.settings_draft.base_url);
                        }

                        let model_hint = if self.settings_draft.provider_id == "litellm" {
                            "Model alias configured in LiteLLM"
                        } else {
                            "Model ID"
                        };
                        field(
                            ui,
                            "Model",
                            &mut self.settings_draft.model,
                            model_hint,
                            false,
                        );

                        if copilot_selected {
                            field_label(ui, "GitHub account");
                            ui.horizontal(|ui| {
                                status_dot(ui, copilot_connected);
                                ui.label(if copilot_connected {
                                    "GitHub credentials available"
                                } else {
                                    "Not signed in with GitHub CLI"
                                });
                            });
                            hint(
                                ui,
                                "Copilot access is checked when you send a request. No API key is needed.",
                            );
                            if copilot_connected {
                                if legacy_copilot_token_saved {
                                    logout_copilot = widgets::button(
                                        ui,
                                        "Remove saved Harxes token",
                                        Kind::Secondary,
                                        true,
                                    )
                                    .clicked();
                                } else {
                                    hint(ui, "To sign out, run gh auth logout in a terminal; this also signs out other GitHub CLI tools.");
                                }
                            } else {
                                start_copilot_login = widgets::button(
                                    ui,
                                    "Sign in with GitHub",
                                    Kind::Secondary,
                                    !self.copilot_login_in_progress,
                                )
                                .clicked();
                            }
                            if self.copilot_login_in_progress
                                && self.copilot_login_status.is_none()
                            {
                                hint(ui, "GitHub CLI is starting device sign-in...");
                            }
                            match &self.copilot_login_status {
                                Some(copilot::LoginUpdate::DeviceCode { code, login_url }) => {
                                    hint(ui, "Enter this one-time code in the browser opened by GitHub CLI:");
                                    ui.label(RichText::new(code).font(theme::mono(24.0)));
                                    ui.hyperlink_to("Open GitHub device login", login_url);
                                }
                                Some(copilot::LoginUpdate::Complete) => {
                                    ui.colored_label(p.ok, "Signed in.");
                                }
                                Some(copilot::LoginUpdate::Failed(error)) => {
                                    ui.colored_label(p.err, error);
                                }
                                None => {}
                            }
                        } else {
                            field(
                                ui,
                                "API key",
                                &mut self.settings_draft.api_key,
                                "Paste a key to add or replace it",
                                true,
                            );
                            ui.horizontal(|ui| {
                                status_dot(ui, key_configured);
                                ui.label(if key_configured {
                                    "A credential is available"
                                } else {
                                    "No credential found for this provider"
                                });
                                if key_saved {
                                    remove_key =
                                        widgets::button(ui, "Remove saved key", Kind::Ghost, true)
                                            .clicked();
                                }
                            });
                            hint(ui, &format!(
                                "Stored in your OS credential store, not config.json. The {env_name} environment variable takes precedence."
                            ));
                        }
                    });

                if let Some(error) = &self.settings_error {
                    ui.add_space(8.0);
                    ui.colored_label(p.err, error);
                }
                if let Some(notice) = &self.settings_notice {
                    ui.add_space(8.0);
                    ui.colored_label(p.ok, notice);
                }
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    save = widgets::button(ui, "Save changes", Kind::Primary, true).clicked();
                    cancel |= widgets::button(ui, "Cancel", Kind::Secondary, true).clicked();
                });
            });
        cancel |= modal.should_close();

        if let Some(provider_id) = selected_provider {
            self.settings_draft = self.draft_for_provider(&provider_id);
            self.settings_error = None;
            self.settings_notice = None;
        }
        if add_custom {
            self.add_custom_provider_draft();
        }
        if add_litellm {
            self.add_litellm_draft();
        }
        if remove_key {
            self.remove_saved_api_key();
        }
        if start_copilot_login {
            self.start_copilot_login();
        }
        if logout_copilot {
            self.logout_copilot();
        }
        if save {
            self.save_settings();
        }
        if cancel {
            self.settings_open = false;
            self.settings_error = None;
            self.settings_notice = None;
            self.settings_draft.api_key.clear();
        }
    }
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.add_space(10.0);
    ui.label(
        RichText::new(text)
            .font(theme::medium(13.0))
            .color(pal().text),
    );
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String, placeholder: &str, secret: bool) {
    field_label(ui, label);
    ui.add(
        egui::TextEdit::singleline(value)
            .password(secret)
            .desired_width(f32::INFINITY)
            .margin(Margin::symmetric(12, 9))
            .hint_text(RichText::new(placeholder).color(pal().text_faint)),
    );
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(12.5).color(pal().text_faint));
}

fn status_dot(ui: &mut egui::Ui, ok: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 20.0), egui::Sense::hover());
    let color = if ok { pal().ok } else { pal().text_faint };
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

fn valid_provider_id(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some('a'..='z' | '0'..='9'))
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
}

fn valid_env_name(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some('A'..='Z' | '_'))
        && chars.all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
}

fn valid_endpoint(value: &str) -> bool {
    value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .is_some_and(|endpoint| {
            !endpoint.is_empty()
                && !endpoint.starts_with('/')
                && !endpoint.chars().any(char::is_whitespace)
        })
}

#[cfg(test)]
mod tests {
    use super::{valid_endpoint, valid_env_name, valid_provider_id};

    #[test]
    fn settings_values_are_validated() {
        assert!(valid_provider_id("openai-compatible"));
        assert!(!valid_provider_id("OpenAI"));
        assert!(valid_env_name("MY_PROVIDER_2_KEY"));
        assert!(!valid_env_name("my-key"));
        assert!(valid_endpoint(
            "https://api.example.com/v1/chat/completions"
        ));
        assert!(!valid_endpoint("https:///v1/chat/completions"));
        assert!(!valid_endpoint("https://api.example.com/endpoint path"));
    }
}
