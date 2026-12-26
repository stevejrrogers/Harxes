//! Provider and account settings.

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
use harxes_app::services::provider_registry::ProviderRegistry;
use harxes_core_domain::ports::{ConfigStorePort, ProviderConfig, SecretsVaultPort};
use harxes_infra_auth::oauth::Service;
use harxes_infra_auth::EnvSecretsVault;

use crate::theme::{self, pal, semibold};
use crate::widgets::{self, icon_button, Icon, Kind};
use crate::{compose, DesktopApp};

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
    pub(crate) fn draft_for_provider(&self, provider_id: &str) -> SettingsDraft {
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
        if provider_id == "litellm" {
            return SettingsDraft {
                provider_id: "litellm".into(),
                api_key_env: compose::LITELLM_KEY.into(),
                custom: true,
                ..SettingsDraft::default()
            };
        }
        SettingsDraft::default()
    }

    pub(crate) fn open_settings(&mut self) {
        self.refresh_account();
        self.settings_providers = compose::available_providers();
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
        let litellm = id == "litellm";
        let mut base_url = self.settings_draft.base_url.trim().to_string();
        if litellm && !base_url.is_empty() {
            base_url = compose::litellm_endpoint(&base_url);
        }

        if !valid_provider_id(&id) {
            self.settings_error =
                Some("Provider ID must use lowercase letters, numbers, '-' or '_'.".to_string());
            return;
        }
        // LiteLLM: the first one its proxy offers.
        let local = compose::is_local(&id);
        if model.is_empty() && !litellm && !local {
            self.settings_error = Some("Model cannot be empty.".to_string());
            return;
        }
        if !local && !valid_env_name(&api_key_env) {
            self.settings_error = Some("Enter a valid API-key environment variable name.".into());
            return;
        }
        self.settings_error = None;
        self.settings_notice = None;

        let mut config = self.config_store.load();
        if self.settings_draft.custom {
            if ProviderRegistry::find(&id).is_some() && !config.providers.contains_key(&id) {
                self.settings_error = Some("That ID belongs to a built-in provider.".to_string());
                return;
            }
            if !litellm
                && config.providers.contains_key(&id)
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
        } else if ProviderRegistry::find(&id).is_none() {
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
            model: String::new(),
            base_url: "https://api.openai.com/v1/chat/completions".into(),
            api_key_env: format!("HARXES_{env_suffix}_API_KEY"),
            api_key: String::new(),
            custom: true,
        };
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
        let mut save = false;
        let mut cancel = false;
        let mut remove_key = false;
        let available_providers = self.settings_providers.clone();
        // Keychain probes are cached per api_key_env; invalidated when the
        // draft's env name changes or on open/save.
        let env_name = self.settings_draft.api_key_env.clone();
        let cache_stale = self
            .settings_key_cache
            .as_ref()
            .map(|(cached_env, _, _)| *cached_env != env_name)
            .unwrap_or(true);
        if cache_stale {
            let configured =
                !env_name.is_empty() && EnvSecretsVault.get_secret(&env_name).is_some();
            let saved = !env_name.is_empty() && EnvSecretsVault.has_stored_secret(&env_name);
            self.settings_key_cache = Some((env_name.clone(), configured, saved));
        }
        let (_, key_configured, key_saved) = self.settings_key_cache.clone().unwrap_or_default();
        let id = self.settings_draft.provider_id.clone();
        let litellm = id == "litellm";
        // Nothing to fill in: the account is all they need.
        let sign_in_only = matches!(id.as_str(), "copilot" | "chatgpt");
        let service = compose::sign_in_service(&id, &self.settings_draft.base_url);
        let own_model = self.settings_draft.custom;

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
                            .height(420.0)
                            .width(ui.available_width())
                            .selected_text(compose::provider_name(&id))
                            .show_ui(ui, |ui| {
                                for id in &available_providers {
                                    let current = self.settings_draft.provider_id == *id;
                                    if ui
                                        .selectable_label(current, compose::provider_name(id))
                                        .clicked()
                                    {
                                        selected_provider = Some(id.clone());
                                    }
                                }
                                ui.separator();
                                add_custom = ui
                                    .selectable_label(false, "Add OpenAI-compatible provider")
                                    .clicked();
                            });

                        if litellm {
                            field(
                                ui,
                                "Proxy address",
                                &mut self.settings_draft.base_url,
                                "localhost:4000 or https://ai.example.com",
                                false,
                            );
                        } else if self.settings_draft.custom {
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
                            field(
                                ui,
                                "API key variable name",
                                &mut self.settings_draft.api_key_env,
                                "MY_PROVIDER_API_KEY",
                                false,
                            );
                        }
                        if id == "copilot" {
                            field_label(ui, "GitHub account");
                            self.sign_in_panel(ui);
                        } else if id == "chatgpt" {
                            field_label(ui, "ChatGPT account");
                            self.browser_panel(ui, &id, Service::ChatGpt);
                            hint(ui, "Uses your ChatGPT plan. No API key needed.");
                        } else if compose::is_local(&id) {
                            ui.add_space(6.0);
                            hint(
                                ui,
                                "Runs on this computer: no key and no internet. Your code stays here, \
                                 so web search and image making are off.",
                            );
                        } else {
                            if let Some(service) = service.clone().filter(|_| !litellm) {
                                field_label(ui, "Account");
                                self.browser_panel(ui, &id, service);
                                ui.add_space(4.0);
                                hint(ui, "Or use a key you already have:");
                            }
                            let (label, placeholder) = match (litellm, key_saved) {
                                (_, true) => ("Key", "Saved. Paste another to replace it"),
                                (true, _) => ("Virtual key", "sk-…"),
                                _ => ("API key", "Paste your key"),
                            };
                            field(
                                ui,
                                label,
                                &mut self.settings_draft.api_key,
                                placeholder,
                                true,
                            );
                            ui.horizontal(|ui| {
                                if let Some(page) = compose::key_page(&id) {
                                    ui.hyperlink_to("Get a key", page);
                                }
                                if key_saved {
                                    remove_key =
                                        widgets::button(ui, "Remove saved key", Kind::Ghost, true)
                                            .clicked();
                                }
                            });
                            if key_configured && !key_saved {
                                hint(ui, &format!("Using {env_name} from your environment."));
                            }
                            if let Some(service) = service.filter(|_| litellm) {
                                let address = self.settings_draft.base_url.trim().to_string();
                                if !address.is_empty() {
                                    hint(ui, "No key? If your proxy has single sign-on:");
                                    let service = match service {
                                        Service::LiteLlm(_) => {
                                            Service::LiteLlm(compose::litellm_endpoint(&address))
                                        }
                                        other => other,
                                    };
                                    self.browser_panel(ui, &id, service);
                                }
                            }
                            if own_model {
                                let any = if litellm {
                                    "Leave empty for the first one offered"
                                } else {
                                    "Model ID"
                                };
                                field(ui, "Model", &mut self.settings_draft.model, any, false);
                            }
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
                if sign_in_only {
                    return;
                }
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    save = widgets::button(ui, "Save", Kind::Primary, true).clicked();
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
        if remove_key {
            self.remove_saved_api_key();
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
