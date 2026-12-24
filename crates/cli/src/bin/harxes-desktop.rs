#[allow(dead_code)]
#[path = "../compose.rs"]
mod compose;
#[allow(dead_code)]
#[path = "../copilot.rs"]
mod copilot;
#[allow(dead_code)]
#[path = "../md.rs"]
mod md;
#[allow(dead_code)]
#[path = "../ui.rs"]
mod ui;
#[path = "../desktop/markdown.rs"]
mod markdown;
#[path = "../desktop/theme.rs"]
mod theme;
#[path = "../desktop/widgets.rs"]
mod widgets;

use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
use harxes_app::ports::AgentPort;
use harxes_app::services::provider_registry::ProviderRegistry;
use harxes_core_domain::domain::value_objects::{Message, ProviderId, Role};
use harxes_core_domain::ports::{
    ConfigStorePort, HarxesConfig, ProviderConfig, SecretsVaultPort, SessionRecord,
    SessionStorePort,
};
use harxes_infra_auth::EnvSecretsVault;
use harxes_infra_fs::context::ContextStore;
use harxes_infra_session::{JsonConfigStore, JsonSessionStore};

use theme::{pal, semibold};
use widgets::{icon_button, nav_row, Icon, Kind};

type TurnResult = Result<(Vec<Message>, u64, u64), String>;

enum TurnEvent {
    TextDelta { turn_id: u64, text: String },
    Finished { turn_id: u64, result: TurnResult },
}

struct SessionSummary {
    id: String,
    title: String,
}

#[derive(Default)]
struct SettingsDraft {
    provider_id: String,
    original_provider_id: Option<String>,
    model: String,
    base_url: String,
    api_key_env: String,
    api_key: String,
    custom: bool,
}


struct DesktopApp {
    agent: Option<Arc<dyn AgentPort>>,
    dark: bool,
    runtime: Option<tokio::runtime::Runtime>,
    provider_id: String,
    model: String,
    limits: harxes_app::usecases::agent_loop::LoopLimits,
    config_store: JsonConfigStore,
    config: HarxesConfig,
    session_store: JsonSessionStore,
    context_store: ContextStore,
    approval_gate: Option<Arc<compose::ApprovalGate>>,
    decider: Option<Arc<compose::GateDecider>>,
    total_input_tokens: u64,
    total_output_tokens: u64,
    last_input_tokens: u64,
    turn_usage_log: Vec<(String, u64, u64)>,
    active_tools: Option<Arc<Mutex<Vec<String>>>>,
    sessions: Vec<SessionSummary>,
    session_id: String,
    transcript: Vec<Message>,
    input: String,
    busy: bool,
    status: Option<String>,
    pending_send: bool,
    focus_composer: bool,
    sidebar_open: bool,
    startup_error: Option<String>,
    settings_open: bool,
    settings_draft: SettingsDraft,
    /// Cached per settings-open (and per draft change): provider list and key
    /// status, so the frame loop does no disk/keychain IO.
    settings_providers: Vec<String>,
    settings_key_cache: Option<(String, bool, bool, bool)>,
    settings_error: Option<String>,
    settings_notice: Option<String>,
    coding_mode: bool,
    workspace_path: Option<PathBuf>,
    copilot_connected: bool,
    copilot_login_tx: mpsc::Sender<copilot::LoginUpdate>,
    copilot_login_rx: mpsc::Receiver<copilot::LoginUpdate>,
    copilot_login_status: Option<copilot::LoginUpdate>,
    copilot_login_in_progress: bool,
    streaming_text: String,
    turn_sequence: u64,
    turn_started: std::time::Instant,
    active_turn_id: Option<u64>,
    turn_join: Option<tokio::task::JoinHandle<()>>,
    turn_abort: Option<tokio::task::AbortHandle>,
    result_tx: mpsc::Sender<TurnEvent>,
    result_rx: mpsc::Receiver<TurnEvent>,
}

impl DesktopApp {
    fn new() -> Self {
        let config_dir = compose::default_config_dir();
        let config_store = JsonConfigStore::new(&config_dir);
        let session_store = JsonSessionStore::new(&config_dir);
        let context_store = ContextStore::new(PathBuf::from(&config_dir).join(".harxes"));
        let (copilot_login_tx, copilot_login_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let mut app = Self {
            agent: None,
            runtime: None,
            provider_id: String::new(),
            model: String::new(),
            dark: false,
            limits: harxes_app::usecases::agent_loop::LoopLimits::default(),
            config_store,
            config: HarxesConfig::default(),
            session_store,
            context_store,
            approval_gate: None,
            decider: None,
            total_input_tokens: 0,
            total_output_tokens: 0,
            last_input_tokens: 0,
            turn_usage_log: Vec::new(),
            active_tools: None,
            sessions: Vec::new(),
            session_id: new_session_id(),
            transcript: Vec::new(),
            input: String::new(),
            busy: false,
            status: None,
            pending_send: false,
            focus_composer: true,
            sidebar_open: true,
            startup_error: None,
            settings_open: false,
            settings_draft: SettingsDraft::default(),
            settings_providers: Vec::new(),
            settings_key_cache: None,
            settings_error: None,
            settings_notice: None,
            coding_mode: false,
            workspace_path: None,
            copilot_connected: false,
            copilot_login_tx,
            copilot_login_rx,
            copilot_login_status: None,
            copilot_login_in_progress: false,
            streaming_text: String::new(),
            turn_sequence: 0,
            turn_started: std::time::Instant::now(),
            active_turn_id: None,
            turn_abort: None,
            turn_join: None,
            result_tx,
            result_rx,
        };

        match app.initialize() {
            Ok(()) => {}
            Err(error) => app.startup_error = Some(error),
        }
        app
    }

    fn initialize(&mut self) -> Result<(), String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("Failed to start async runtime: {error}"))?;
        ui::tui_mode(true);
        self.runtime = Some(runtime);
        self.config = self.config_store.load();
        self.coding_mode = self.config.coding_mode;
        self.dark = self.config.desktop_theme.as_deref() == Some("dark");
        self.refresh_copilot_auth_status();
        self.workspace_path = self.config.workspace_path.as_ref().map(PathBuf::from);
        self.context_store = ContextStore::new(
            self.workspace_path
                .as_ref()
                .filter(|path| path.is_dir())
                .cloned()
                .unwrap_or_else(|| PathBuf::from(compose::default_config_dir()))
                .join(".harxes"),
        );
        self.provider_id = self
            .config
            .active_provider
            .clone()
            .unwrap_or_else(compose::default_provider_id);
        self.model = self
            .config
            .active_model
            .clone()
            .or_else(|| {
                compose::resolve_provider(&self.provider_id)
                    .ok()
                    .map(|provider| compose::effective_model(&provider, None))
            })
            .unwrap_or_default();
        self.settings_draft = self.draft_for_provider(&self.provider_id);
        self.refresh_sessions();

        if let Some(latest_id) = self.sessions.first().map(|session| session.id.clone()) {
            self.open_session(&latest_id);
        }

        if let Err(error) = self.reload_agent() {
            self.startup_error = Some(error);
        }
        Ok(())
    }

    fn reload_agent(&mut self) -> Result<(), String> {
        if self.provider_id == "copilot" {
            let token = EnvSecretsVault.get_stored_secret(copilot::TOKEN_KEY);
            let workspace = if self.coding_mode {
                Some(
                    self.workspace_path
                        .as_deref()
                        .filter(|path| path.is_dir())
                        .ok_or_else(|| {
                            "Choose a valid workspace folder to use Code mode.".to_string()
                        })?
                        .to_path_buf(),
                )
            } else {
                None
            };
            let gate = Arc::new(compose::ApprovalGate::default());
            self.limits = harxes_app::usecases::agent_loop::LoopLimits::default();
            self.active_tools = None;
            self.approval_gate = Some(gate.clone());
            let decider = Arc::new(compose::GateDecider::new(gate.clone()));
            self.decider = Some(decider.clone());
            self.agent = Some(Arc::new(copilot::CopilotAgent::new(
                token, workspace, gate, decider,
            )));
            if self.model.is_empty() {
                self.model = "auto".into();
            }
            self.startup_error = None;
            return Ok(());
        }
        let workspace = if self.coding_mode {
            Some(
                self.workspace_path
                    .as_deref()
                    .filter(|path| path.is_dir())
                    .ok_or_else(|| {
                        "Choose a valid workspace folder to use Code mode.".to_string()
                    })?,
            )
        } else {
            None
        };
        let wiring = compose::assemble_with_workspace(
            Some(&self.provider_id),
            None,
            workspace,
            self.coding_mode,
            self.coding_mode,
        )?;
        let provider = compose::resolve_provider(&self.provider_id)?;
        if self.model.is_empty() {
            self.model = compose::effective_model(&provider, None);
        }
        self.limits = wiring.limits;
        self.active_tools = Some(wiring.active_tools);
        self.approval_gate = Some(wiring.approval_gate);
        self.decider = Some(wiring.decider);
        self.agent = Some(wiring.agent);
        self.startup_error = None;
        Ok(())
    }

    fn refresh_copilot_auth_status(&mut self) {
        self.copilot_connected = EnvSecretsVault.has_stored_secret(copilot::TOKEN_KEY)
            || copilot::github_auth_available();
    }

    fn set_workspace(&mut self, path: PathBuf) -> Result<(), String> {
        let path = std::fs::canonicalize(&path)
            .map_err(|error| format!("Could not open workspace folder: {error}"))?;
        if !path.is_dir() {
            return Err("The selected workspace path is not a folder.".into());
        }

        let mut config = self.config_store.load();
        config.workspace_path = Some(path.to_string_lossy().into_owned());
        self.config_store
            .save(&config)
            .map_err(|error| error.to_string())?;
        self.config = config;
        self.workspace_path = Some(path.clone());
        self.context_store = ContextStore::new(path.join(".harxes"));

        if self.coding_mode {
            self.agent = None;
            self.reload_agent()?;
        }
        self.status = None;
        Ok(())
    }

    fn set_coding_mode(&mut self, enabled: bool) {
        if self.busy || enabled == self.coding_mode {
            return;
        }
        if enabled
            && !self
                .workspace_path
                .as_deref()
                .is_some_and(|path| path.is_dir())
        {
            self.status = Some("Choose a project folder before entering Code mode.".into());
            return;
        }

        let mut config = self.config_store.load();
        config.coding_mode = enabled;
        if let Err(error) = self.config_store.save(&config) {
            self.status = Some(format!("Could not save mode preference: {error}"));
            return;
        }
        self.config = config;
        self.coding_mode = enabled;
        self.agent = None;
        match self.reload_agent() {
            Ok(()) => self.status = None,
            Err(error) => {
                self.startup_error = Some(error);
            }
        }
    }

    fn choose_workspace(&mut self, enter_code_mode: bool) {
        if self.busy {
            return;
        }
        if let Some(path) = rfd::FileDialog::new().pick_folder() {
            match self.set_workspace(path) {
                Ok(()) if enter_code_mode => self.set_coding_mode(true),
                Ok(()) => {}
                Err(error) => self.status = Some(error),
            }
        }
    }

    fn start_copilot_login(&mut self) {
        self.copilot_login_status = None;
        self.copilot_login_in_progress = true;
        self.settings_error = None;

        let Some(runtime) = self.runtime.as_ref() else {
            self.copilot_login_in_progress = false;
            self.settings_error = Some("The async runtime is not available.".into());
            return;
        };
        let updates = self.copilot_login_tx.clone();
        runtime.spawn(async move {
            let update = match copilot::github_cli_login(updates.clone()).await {
                Ok(()) => copilot::LoginUpdate::Complete,
                Err(error) => copilot::LoginUpdate::Failed(error),
            };
            let _ = updates.send(update);
        });
    }

    fn poll_copilot_login(&mut self) {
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
                    if self.provider_id == "copilot" {
                        self.agent = None;
                        if let Err(error) = self.reload_agent() {
                            self.startup_error = Some(error);
                        }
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
                if self.provider_id == "copilot" {
                    self.agent = None;
                    self.startup_error = self.reload_agent().err();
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

    fn draft_for_provider(&self, provider_id: &str) -> SettingsDraft {
        if provider_id == "copilot" {
            return SettingsDraft {
                provider_id: "copilot".into(),
                original_provider_id: None,
                model: if provider_id == self.provider_id && !self.model.is_empty() {
                    self.model.clone()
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
                model: if provider_id == self.provider_id && !self.model.is_empty() {
                    self.model.clone()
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
                model: if provider_id == self.provider_id && !self.model.is_empty() {
                    self.model.clone()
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

    fn open_settings(&mut self) {
        self.refresh_copilot_auth_status();
        let mut providers = compose::available_providers();
        if !providers.iter().any(|id| id == "copilot") {
            providers.push("copilot".into());
        }
        self.settings_providers = providers;
        self.settings_key_cache = None;
        self.settings_draft = self.draft_for_provider(&self.provider_id);
        self.settings_error = None;
        self.settings_notice = None;
        self.settings_open = true;
    }

    fn save_settings(&mut self) {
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
        self.provider_id = id;
        self.model = model;
        self.agent = None;
        self.active_tools = None;
        self.approval_gate = None;
        match self.reload_agent() {
            Ok(()) => {
                self.settings_open = false;
                self.settings_error = None;
                self.status = Some("Settings saved.".into());
            }
            Err(error) => {
                self.startup_error = Some(error.clone());
                self.settings_error = Some(error);
            }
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
                self.agent = None;
                if let Err(error) = self.reload_agent() {
                    self.startup_error = Some(error);
                }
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

    fn render_settings(&mut self, ctx: &egui::Context) {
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

    fn refresh_sessions(&mut self) {
        self.sessions = self
            .session_store
            .list()
            .into_iter()
            .filter_map(|id| {
                self.session_store.load(&id).map(|record| {
                    let title = record
                        .transcript
                        .iter()
                        .find(|message| message.role == Role::User)
                        .map(|message| title_from_message(&message.content))
                        .unwrap_or_else(|| "New chat".to_string());
                    SessionSummary { id, title }
                })
            })
            .collect();
    }

    fn open_session(&mut self, id: &str) {
        if self.busy {
            return;
        }
        match self.session_store.load(id) {
            Some(record) => {
                self.session_id = record.id;
                self.transcript = record.transcript;
                self.turn_usage_log = record.turn_usage;
                self.reset_usage_totals();
                self.focus_composer = true;
                self.input.clear();
                self.status = None;
            }
            None => self.status = Some(format!("Could not load session {id}.")),
        }
    }

    /// Usage figures describe the open session, so rebuild them on a switch.
    fn reset_usage_totals(&mut self) {
        self.total_input_tokens = self.turn_usage_log.iter().map(|turn| turn.1).sum();
        self.total_output_tokens = self.turn_usage_log.iter().map(|turn| turn.2).sum();
        self.last_input_tokens = self.turn_usage_log.last().map_or(0, |turn| turn.1);
    }

    fn start_new_session(&mut self) {
        if self.busy {
            return;
        }
        self.session_id = new_session_id();
        self.transcript.clear();
        self.turn_usage_log.clear();
        self.reset_usage_totals();
        self.focus_composer = true;
        self.input.clear();
        self.status = None;
    }

    fn send_message(&mut self) {
        let prompt = self.input.trim().to_string();
        if prompt.is_empty() || self.busy {
            return;
        }
        let Some(agent) = self.agent.clone() else {
            self.status = Some("The agent is not ready. Check the startup error above.".into());
            return;
        };
        let Some(runtime) = self.runtime.as_ref() else {
            self.status = Some("The async runtime is not available.".into());
            return;
        };
        let provider_id = match ProviderId::new(self.provider_id.clone()) {
            Ok(provider_id) => provider_id,
            Err(_) => {
                self.status = Some(format!("Invalid provider id: {}", self.provider_id));
                return;
            }
        };

        if let Err(error) = self.context_store.ensure_session(&self.session_id) {
            self.status = Some(format!("Could not prepare session context: {error}"));
            return;
        }

        let context = self.context_store.build_context_block(&self.session_id);
        let mode_prompt = if self.coding_mode {
            format!(
                "You are Harxes, a coding agent. Use this workspace for file tools: {}. Ask before every shell command; shell commands run here but are not sandboxed and can access other paths.",
                self.workspace_path
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default()
            )
        } else {
            "You are Harxes, a helpful assistant. Do not use tools or execute code in Chat mode."
                .to_string()
        };
        let system_prompt = if context.is_empty() {
            mode_prompt
        } else {
            format!("{mode_prompt}\n\n{context}")
        };
        if let Some(system_message) = self
            .transcript
            .iter_mut()
            .find(|message| message.role == Role::System)
        {
            system_message.content = system_prompt;
        } else {
            self.transcript
                .insert(0, Message::new(Role::System, system_prompt));
        }
        self.transcript
            .push(Message::new(Role::User, prompt.clone()));
        self.input.clear();

        let record = SessionRecord {
            id: self.session_id.clone(),
            created_at: String::new(),
            transcript: self.transcript.clone(),
            turn_usage: self.turn_usage_log.clone(),
        };
        if let Err(error) = self.session_store.save(&record) {
            self.status = Some(format!("Could not save this session: {error}"));
            self.transcript.pop();
            self.input = prompt;
            return;
        }

        let mut history = self.transcript.clone();
        history.pop();
        let model = self.model.clone();
        let limits = self.limits.clone();
        let result_tx = self.result_tx.clone();
        self.turn_sequence = self.turn_sequence.wrapping_add(1);
        let turn_id = self.turn_sequence;
        self.active_turn_id = Some(turn_id);
        self.turn_started = std::time::Instant::now();
        self.streaming_text.clear();

        self.busy = true;
        self.status = None;
        let delta_tx = result_tx.clone();
        let on_delta: harxes_core_domain::ports::TextDeltaSink = Arc::new(move |text| {
            let _ = delta_tx.send(TurnEvent::TextDelta { turn_id, text });
        });
        let handle = runtime.spawn(async move {
            let result = agent
                .continue_chat_stream(&provider_id, &model, &history, &prompt, &limits, on_delta)
                .await
                .map(|response| {
                    let input = response.outcome.input_tokens;
                    let output = response.outcome.output_tokens;
                    (
                        with_final_response(response.transcript, response.outcome.final_text),
                        input,
                        output,
                    )
                })
                .map_err(|error| error.to_string());
            let _ = result_tx.send(TurnEvent::Finished { turn_id, result });
        });
        self.turn_abort = Some(handle.abort_handle());
        self.turn_join = Some(handle);
        self.refresh_sessions();
    }

    fn poll_turn(&mut self) {
        for _ in 0..256 {
            match self.result_rx.try_recv() {
                Ok(TurnEvent::TextDelta { turn_id, text })
                    if self.busy && self.active_turn_id == Some(turn_id) =>
                {
                    self.streaming_text.push_str(&text);
                }
                Ok(TurnEvent::Finished { turn_id, result })
                    if self.busy && self.active_turn_id == Some(turn_id) =>
                {
                    self.busy = false;
                    self.active_turn_id = None;
                    self.turn_abort = None;
                    self.turn_join = None;
                    match result {
                        Ok((transcript, in_tok, out_tok)) => {
                            self.streaming_text.clear();
                            self.transcript = transcript;
                            self.total_input_tokens += in_tok;
                            self.total_output_tokens += out_tok;
                            self.last_input_tokens = in_tok;
                            self.turn_usage_log
                                .push((self.model.clone(), in_tok, out_tok));
                            self.persist_transcript();
                        }
                        Err(error) => {
                            let save_error = self.commit_partial_response().err();
                            self.status = Some(match save_error {
                                Some(save_error) => format!(
                                    "Request failed: {error}. The partial response could not be saved: {save_error}"
                                ),
                                None => format!("Request failed: {error}"),
                            });
                        }
                    }
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.busy {
                        self.busy = false;
                        self.active_turn_id = None;
                        self.turn_abort = None;
                    self.turn_join = None;
                        let save_error = self.commit_partial_response().err();
                        self.status = Some(match save_error {
                            Some(error) => format!(
                                "The agent task ended before returning a response. The partial response could not be saved: {error}"
                            ),
                            None => "The agent task ended before returning a response.".into(),
                        });
                    }
                    break;
                }
            }
        }
        // A panicked turn task sends no Finished event; once the channel is
        // drained and the task is dead, clear the spinner.
        if self.busy {
            if let Some(join) = &self.turn_join {
                if join.is_finished() {
                    self.busy = false;
                    self.turn_abort = None;
                    self.turn_join = None;
                    self.status = Some("The turn ended unexpectedly (task panicked).".into());
                }
            }
        }
    }
    fn persist_transcript(&mut self) {
        match self.save_transcript() {
            // Successful saves stay quiet; the reply itself is the signal.
            Ok(()) => self.status = None,
            Err(error) => {
                self.status = Some(format!(
                    "Response received, but the session could not be saved: {error}"
                ));
            }
        }
    }

    fn save_transcript(&mut self) -> Result<(), String> {
        let record = SessionRecord {
            id: self.session_id.clone(),
            created_at: String::new(),
            transcript: self.transcript.clone(),
            turn_usage: self.turn_usage_log.clone(),
        };
        self.session_store
            .save(&record)
            .map_err(|error| error.to_string())?;
        self.refresh_sessions();
        Ok(())
    }

    fn commit_partial_response(&mut self) -> Result<(), String> {
        let partial = std::mem::take(&mut self.streaming_text);
        if !partial.trim().is_empty() {
            self.transcript.push(Message::new(Role::Assistant, partial));
            self.save_transcript()?;
        }
        Ok(())
    }

    fn stop_turn(&mut self) {
        self.poll_turn();
        if !self.busy {
            return;
        }
        if let Some(gate) = &self.approval_gate {
            gate.cancel_all();
        }
        if let Some(handle) = self.turn_abort.take() {
            handle.abort();
        }
        self.busy = false;
        self.active_turn_id = None;
        if let Some(tools) = &self.active_tools {
            if let Ok(mut active) = tools.lock() {
                active.clear();
            }
        }
        self.status = self.commit_partial_response().err().map(|error| {
            format!("Response stopped, but the partial response could not be saved: {error}")
        });
    }

    fn is_empty_chat(&self) -> bool {
        !self
            .transcript
            .iter()
            .any(|message| matches!(message.role, Role::User | Role::Assistant))
    }

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        if !self.sidebar_open {
            return;
        }
        egui::SidePanel::left("sessions")
            .exact_width(252.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal().sidebar)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ctx, |ui| {
                let strip = ui.max_rect().with_max_y(ui.max_rect().top() + HEADER_HEIGHT);
                window_drag_area(ui, strip, "sidebar-drag");
                ui.allocate_ui_with_layout(
                    strip.size(),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.set_min_height(HEADER_HEIGHT);
                        if icon_button(ui, Icon::Sidebar, 30.0, "Hide sidebar (⌘B)").clicked() {
                            self.sidebar_open = false;
                        }
                    },
                );
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Harxes")
                            .font(theme::display(22.0))
                            .color(pal().text),
                    );
                });
                ui.add_space(12.0);
                if nav_row(ui, Some(Icon::Plus), "New chat", false, !self.busy)
                    .on_hover_text("⌘K")
                    .clicked()
                {
                    self.start_new_session();
                }
                if nav_row(ui, Some(Icon::Sliders), "Settings", false, !self.busy).clicked() {
                    self.open_settings();
                }
                ui.add_space(10.0);

                let sessions: Vec<(String, String)> = self
                    .sessions
                    .iter()
                    .map(|session| (session.id.clone(), session.title.clone()))
                    .collect();
                let now = unix_seconds();
                let mut group = "";
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (id, title) in sessions {
                            let label = age_group(&id, now);
                            if label != group {
                                group = label;
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new(label)
                                            .font(theme::medium(12.0))
                                            .color(pal().text_faint),
                                    );
                                });
                                ui.add_space(2.0);
                            }
                            let title = title.replace('\n', " ");
                            let selected = id == self.session_id;
                            if nav_row(ui, None, &title, selected, !self.busy).clicked() {
                                self.open_session(&id);
                            }
                        }
                        ui.add_space(12.0);
                    });
            });
    }

    fn render_header(&mut self, ctx: &egui::Context) {
        let mut next_mode = None;
        egui::TopBottomPanel::top("header")
            .exact_height(HEADER_HEIGHT)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal().bg)
                    .inner_margin(Margin::symmetric(14, 0)),
            )
            .show(ctx, |ui| {
                let bar = ui.max_rect();
                window_drag_area(ui, bar, "header-drag");
                let segment = egui::vec2(widgets::SEGMENT_WIDTH * 2.0 + 6.0, 32.0);
                let middle = egui::Rect::from_center_size(bar.center(), segment);

                let mut left = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(bar.with_max_x(middle.left() - 16.0))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                if !self.sidebar_open {
                    // Clear the macOS traffic lights.
                    left.add_space(if cfg!(target_os = "macos") { 66.0 } else { 0.0 });
                    if icon_button(&mut left, Icon::Sidebar, 30.0, "Show sidebar (⌘B)").clicked() {
                        self.sidebar_open = true;
                    }
                }
                let title = self
                    .transcript
                    .iter()
                    .find(|message| message.role == Role::User)
                    .map(|message| title_from_message(&message.content).replace('\n', " "));
                if let Some(title) = title {
                    let width = left.available_width();
                    let galley =
                        widgets::elided(&left, &title, theme::medium(13.5), pal().text_dim, width);
                    left.label(galley);
                }

                let mut center = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(middle)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                next_mode = widgets::segmented(
                    &mut center,
                    &["Chat", "Code"],
                    usize::from(self.coding_mode),
                    !self.busy,
                )
                .map(|index| index == 1);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (icon, label) = if self.dark {
                        (Icon::Sun, "Use light theme")
                    } else {
                        (Icon::Moon, "Use dark theme")
                    };
                    if icon_button(ui, icon, 30.0, label).clicked() {
                        self.dark = !self.dark;
                        let mut cfg = self.config.clone();
                        cfg.desktop_theme =
                            Some(if self.dark { "dark" } else { "light" }.to_string());
                        if let Err(error) = self.config_store.save(&cfg) {
                            self.status = Some(format!("Could not save the theme: {error}"));
                        }
                        self.config = cfg;
                    }
                });
            });
        if let Some(enabled) = next_mode {
            if enabled
                && !self
                    .workspace_path
                    .as_deref()
                    .is_some_and(|path| path.is_dir())
            {
                self.choose_workspace(true);
            } else {
                self.set_coding_mode(enabled);
            }
        }
    }

    /// The input card. Drawn mid-page in an empty chat, docked otherwise.
    fn composer(&mut self, ui: &mut egui::Ui, rows: usize) {
        let p = pal();
        let input_id = egui::Id::new("composer-input");
        let focused = ui.memory(|memory| memory.has_focus(input_id));
        let mut choose_workspace = false;
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(
                1.0,
                if focused { p.border_strong } else { p.border },
            ))
            .corner_radius(CornerRadius::same(18))
            .shadow(theme::shadow())
            .inner_margin(Margin {
                left: 16,
                right: 10,
                top: 14,
                bottom: 10,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("composer-scroll")
                    .max_height(200.0)
                    .min_scrolled_height(200.0)
                    .show(ui, |ui| {
                        let edit = ui.add(
                            egui::TextEdit::multiline(&mut self.input)
                                .id(input_id)
                                .font(theme::regular(15.0))
                                .desired_width(f32::INFINITY)
                                .desired_rows(rows)
                                .margin(Margin::ZERO)
                                .frame(false)
                                // Shift+Enter is the newline; plain Enter sends.
                                .return_key(Some(egui::KeyboardShortcut::new(
                                    egui::Modifiers::SHIFT,
                                    egui::Key::Enter,
                                )))
                                .hint_text(
                                    RichText::new(if self.coding_mode {
                                        "Describe a change to make in this project"
                                    } else {
                                        "Message Harxes"
                                    })
                                    .color(p.text_faint),
                                ),
                        );
                        let enter = ui
                            .input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                        if (edit.lost_focus() || focused) && enter {
                            self.pending_send = true;
                            edit.request_focus();
                        }
                        if std::mem::take(&mut self.focus_composer) {
                            edit.request_focus();
                        }
                    });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if self.coding_mode {
                        let (name, path) = match self.workspace_path.as_deref() {
                            Some(path) => (
                                path.file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string()),
                                path.display().to_string(),
                            ),
                            None => ("Choose folder".into(), "No workspace selected".into()),
                        };
                        choose_workspace =
                            widgets::chip(ui, Some(Icon::Folder), &name, true, !self.busy)
                                .on_hover_text(format!(
                                    "{path}\nFile tools are restricted to this folder."
                                ))
                                .clicked();
                    }
                    self.usage_label(ui);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.busy {
                            if widgets::round_button(ui, Icon::Stop, true, "Stop (Esc)").clicked()
                            {
                                self.stop_turn();
                            }
                        } else {
                            let ready =
                                !self.input.trim().is_empty() && self.startup_error.is_none();
                            if widgets::round_button(ui, Icon::ArrowUp, ready, "Send (Enter)")
                                .clicked()
                            {
                                self.pending_send = true;
                            }
                        }
                        ui.add_space(4.0);
                        let model = match (self.provider_id.as_str(), self.model.as_str()) {
                            ("copilot", "auto") => "Copilot Auto".to_string(),
                            (_, "") => "Choose model".to_string(),
                            (_, model) => model.to_string(),
                        };
                        if widgets::chip(ui, None, &model, true, !self.busy)
                            .on_hover_text(format!("Provider: {}", self.provider_id))
                            .clicked()
                        {
                            self.open_settings();
                        }
                    });
                });
            });
        if choose_workspace {
            self.choose_workspace(false);
        }
    }

    /// Token, cost and context figures, once the provider has reported any.
    fn usage_label(&self, ui: &mut egui::Ui) {
        let total = self.total_input_tokens + self.total_output_tokens;
        if total == 0 {
            return;
        }
        let p = pal();
        let cost = ui::cost_usd(
            &self.model,
            self.total_input_tokens,
            self.total_output_tokens,
        );
        let window = ui::context_window(&self.model);
        let pct = (self.last_input_tokens.saturating_mul(100) / window.max(1)).min(100);
        let color = match pct {
            85.. => p.err,
            60.. => p.warn,
            _ => p.text_faint,
        };
        ui.label(
            RichText::new(format!("{pct}% context · ${cost:.2}"))
                .size(12.0)
                .color(color),
        )
        .on_hover_text(format!("{total} tokens this session"));
    }

    fn render_composer(&mut self, ctx: &egui::Context) {
        if self.is_empty_chat() {
            return;
        }
        egui::TopBottomPanel::bottom("composer")
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(pal().bg).inner_margin(Margin {
                left: 0,
                right: 0,
                top: 4,
                bottom: 14,
            }))
            .show(ctx, |ui| {
                column(ui, |ui| {
                    self.composer(ui, 1);
                    if self.coding_mode {
                        ui.add_space(2.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(
                                    "Shell commands are not sandboxed. Review each one before allowing it.",
                                )
                                .size(11.5)
                                .color(pal().text_faint),
                            );
                        });
                    }
                });
            });
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let command = |key| ctx.input(|i| i.modifiers.command && i.key_pressed(key));
        let submit = std::mem::take(&mut self.pending_send) || command(egui::Key::Enter);
        if self.settings_open {
            return;
        }
        if submit && !self.busy && !self.input.trim().is_empty() {
            self.send_message();
        }
        // Esc cancels the running turn, matching the TUI.
        if self.busy && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.stop_turn();
        }
        if command(egui::Key::K) || command(egui::Key::N) {
            self.start_new_session();
        }
        if command(egui::Key::B) {
            self.sidebar_open = !self.sidebar_open;
        }
    }

    fn render_welcome(&mut self, ui: &mut egui::Ui) {
        ui.add_space((ui.available_height() * 0.27).max(24.0));
        column(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(if self.coding_mode {
                        "What should we build?"
                    } else {
                        "How can I help?"
                    })
                    .font(theme::display(36.0))
                    .color(pal().text),
                );
            });
            ui.add_space(20.0);
            self.composer(ui, 2);
            ui.add_space(14.0);
            let ideas: [(&str, &str); 3] = if self.coding_mode {
                [
                    ("Explain this project", "Explain how this project is structured and where to start reading."),
                    ("Find a bug", "Look for a likely bug in this project and explain how to fix it."),
                    ("Add tests", "Find an important function without tests and add tests for it."),
                ]
            } else {
                [
                    ("Explain a concept", "Explain, with an example: "),
                    ("Improve my writing", "Make this clearer and shorter:\n\n"),
                    ("Compare options", "Compare these options and recommend one: "),
                ]
            };
            let width: f32 = ideas
                .iter()
                .map(|(label, _)| {
                    ui.painter()
                        .layout_no_wrap(label.to_string(), theme::medium(13.0), Color32::WHITE)
                        .size()
                        .x
                        + 28.0
                })
                .sum::<f32>()
                + 16.0;
            ui.horizontal(|ui| {
                // add_space is followed by one item gap.
                ui.add_space(((ui.available_width() - width) / 2.0 - 4.0).max(0.0));
                for (label, prompt) in ideas {
                    if widgets::button(ui, label, Kind::Secondary, true).clicked() {
                        self.input = prompt.to_string();
                        self.focus_composer = true;
                    }
                }
            });
        });
    }

    fn render_messages(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal().bg))
            .show(ctx, |ui| {
                if self.is_empty_chat() {
                    self.render_welcome(ui);
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt(&self.session_id)
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(16.0);
                        column(ui, |ui| {
                            for (index, message) in self.transcript.iter().enumerate() {
                                ui.push_id(index, |ui| self.message(ui, message));
                            }
                            if !self.streaming_text.is_empty() {
                                markdown::render(ui, &self.streaming_text);
                            }
                            self.activity(ui);
                            self.approval_card(ui);
                        });
                        ui.add_space(24.0);
                    });
            });
    }

    fn message(&self, ui: &mut egui::Ui, message: &Message) {
        match message.role {
            Role::User => user_bubble(ui, &message.content),
            Role::Assistant => {
                if !message.content.trim().is_empty() {
                    let body = ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        markdown::render(ui, &message.content);
                        // Reserve the row so hovering never shifts the layout.
                        let row = ui.available_rect_before_wrap();
                        let height = if message.tool_calls.is_empty() {
                            28.0
                        } else {
                            2.0
                        };
                        let row = row.with_max_y(row.top() + height);
                        ui.advance_cursor_after_rect(row);
                        row
                    });
                    if message.tool_calls.is_empty() && ui.rect_contains_pointer(body.response.rect) {
                        let mut actions = ui.new_child(
                            egui::UiBuilder::new()
                                .id_salt("actions")
                                .max_rect(body.inner.translate(egui::vec2(-6.0, 0.0)))
                                .layout(Layout::left_to_right(Align::Center)),
                        );
                        widgets::copy_button(&mut actions, &message.content, "Copy reply");
                    }
                }
                for call in &message.tool_calls {
                    let output = self
                        .transcript
                        .iter()
                        .find(|m| {
                            m.role == Role::Tool
                                && m.tool_call_id.as_deref() == Some(call.id.as_str())
                        })
                        .map(|m| m.content.as_str());
                    tool_card(ui, &call.id, &call.name, &call.arguments, output);
                }
            }
            // Tool output is shown inside the card of the call that made it.
            Role::Tool | Role::System => {}
        }
    }

    /// What the running turn is doing right now.
    fn activity(&self, ui: &mut egui::Ui) {
        let waiting = self
            .approval_gate
            .as_ref()
            .is_some_and(|gate| gate.has_pending().is_some());
        if !self.busy || waiting {
            return;
        }
        let running = self
            .active_tools
            .as_ref()
            .and_then(|tools| tools.lock().ok().map(|active| active.join(", ")))
            .filter(|names| !names.is_empty());
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            widgets::thinking_dots(ui);
            let doing = match running {
                Some(names) => format!("Running {names}"),
                None if self.streaming_text.is_empty() => "Thinking".into(),
                None => "Working".into(),
            };
            let seconds = self.turn_started.elapsed().as_secs();
            ui.label(
                RichText::new(format!("{doing} · {seconds}s"))
                    .size(13.0)
                    .color(pal().text_faint),
            );
        });
    }

    fn approval_card(&self, ui: &mut egui::Ui) {
        let Some(gate) = &self.approval_gate else {
            return;
        };
        let Some(description) = gate.has_pending() else {
            return;
        };
        let (title, body) = describe_approval(&description);
        let p = pal();
        ui.add_space(10.0);
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border_strong))
            .corner_radius(CornerRadius::same(14))
            .shadow(theme::shadow())
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 20.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, p.warn);
                    ui.label(RichText::new(title).font(semibold(15.0)));
                });
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(p.code_bg)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(4, 8))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("approval-preview")
                            .max_height(320.0)
                            // Rows inside `column` report no spare height, so
                            // without a floor the preview collapses to 64px.
                            .min_scrolled_height(320.0)
                            .show(ui, |ui| markdown::diff(ui, &body));
                    });
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if widgets::button(ui, "Allow once", Kind::Primary, true).clicked() {
                        gate.resolve(true);
                    }
                    if widgets::button(ui, "Allow for this session", Kind::Secondary, true)
                        .clicked()
                    {
                        gate.allow_session();
                        gate.resolve(true);
                    }
                    if let Some(word) = gate.pending_command_word() {
                        let label = format!("Always allow {word}");
                        if widgets::button(ui, &label, Kind::Secondary, true).clicked() {
                            if let Some(decider) = &self.decider {
                                decider
                                    .allowed_commands
                                    .lock()
                                    .unwrap()
                                    .insert(word.clone());
                            }
                            let mut config = self.config_store.load();
                            if !config.allowed_commands.contains(&word) {
                                config.allowed_commands.push(word);
                                let _ = self.config_store.save(&config);
                            }
                            gate.resolve(true);
                        }
                    }
                    if widgets::button(ui, "Deny", Kind::Ghost, true).clicked() {
                        gate.resolve(false);
                    }
                });
            });
    }

    /// Startup errors and notices, floating under the header.
    fn render_notice(&mut self, ctx: &egui::Context) {
        let startup = self.startup_error.is_some();
        let Some(text) = self.startup_error.clone().or_else(|| self.status.clone()) else {
            return;
        };
        let p = pal();
        let mut open_settings = false;
        let mut dismiss = false;
        egui::Area::new(egui::Id::new("notice"))
            .anchor(egui::Align2::CENTER_TOP, [0.0, HEADER_HEIGHT + 6.0])
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border_strong))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(theme::shadow())
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(560.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_max_width(400.0);
                                ui.label(RichText::new(text).size(13.5).color(p.text));
                            });
                            if startup {
                                open_settings =
                                    widgets::button(ui, "Open settings", Kind::Secondary, true)
                                        .clicked();
                            } else {
                                dismiss = icon_button(ui, Icon::Close, 26.0, "Dismiss").clicked();
                            }
                        });
                    });
            });
        if open_settings {
            self.open_settings();
        }
        if dismiss {
            self.status = None;
        }
    }
}

const HEADER_HEIGHT: f32 = 52.0;
const COLUMN_WIDTH: f32 = 740.0;

/// Lay `content` out in a centred, left-aligned column.
fn column<R>(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let full = ui.available_width();
    let width = (full - 48.0).clamp(200.0, COLUMN_WIDTH);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(((full - width) / 2.0).floor());
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.set_width(width);
            content(ui)
        })
        .inner
    })
    .inner
}

/// The native title bar is hidden, so empty chrome moves the window.
fn window_drag_area(ui: &egui::Ui, rect: egui::Rect, id: &str) {
    let response = ui.interact(rect, egui::Id::new(id), egui::Sense::click_and_drag());
    if response.drag_started() {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if response.double_clicked() {
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
}

fn user_bubble(ui: &mut egui::Ui, text: &str) {
    let p = pal();
    let full = ui.available_width();
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        theme::regular(15.0),
        p.text,
        (full * 0.8).min(560.0) - 32.0,
    );
    job.sections[0].format.line_height = Some(22.0);
    let galley = ui.painter().layout_job(job);
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space((full - galley.size().x - 32.0).max(0.0));
        egui::Frame::new()
            .fill(p.bubble)
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::symmetric(16, 10))
            .show(ui, |ui| ui.label(galley));
    });
    ui.add_space(14.0);
}

/// Heading and body for an approval request. Anything unrecognised is shown
/// verbatim, so no part of what is being approved can go missing.
fn describe_approval(description: &str) -> (String, String) {
    if let Some(command) = description
        .strip_prefix("run bash \"")
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return ("Run this command?".into(), command.into());
    }
    if let Some((first, body)) = description.split_once('\n') {
        for (prefix, verb) in [
            ("Review proposed edit of ", "Edit"),
            ("Review proposed write of ", "Write"),
            ("Review proposed change to ", "Change"),
        ] {
            if let Some(path) = first.strip_prefix(prefix) {
                let path = path.trim_end_matches(':');
                // The heading already names the file.
                let header = format!("--- a/{path}\n+++ b/{path}\n");
                let body = body.strip_prefix(header.as_str()).unwrap_or(body);
                return (format!("{verb} {path}?"), body.into());
            }
        }
    }
    ("Allow this action?".into(), description.into())
}

/// Icon, past-tense action and short subject for a tool call.
fn describe_tool(name: &str, arguments: &str) -> (Icon, String, String) {
    let args: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let arg = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args.get(key).and_then(|value| value.as_str()))
            .unwrap_or_default()
            .replace('\n', " ")
    };
    match name {
        "Bash" => (Icon::Terminal, "Ran".into(), arg(&["command"])),
        "Read" => (Icon::File, "Read".into(), arg(&["path"])),
        "Write" => (Icon::Pencil, "Wrote".into(), arg(&["path"])),
        "Edit" => (Icon::Pencil, "Edited".into(), arg(&["path"])),
        "Search" => (Icon::Search, "Searched".into(), arg(&["query"])),
        _ => (
            Icon::Terminal,
            name.to_string(),
            arg(&["description", "path", "query", "command", "url"]),
        ),
    }
}

fn tool_card(ui: &mut egui::Ui, id: &str, name: &str, arguments: &str, output: Option<&str>) {
    let p = pal();
    let state = egui::Id::new(("tool-card", id));
    let mut open = ui.data(|d| d.get_temp::<bool>(state)).unwrap_or(false);
    let (icon, action, subject) = describe_tool(name, arguments);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{action} {subject}"))
    });
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(state, open));
    }
    ui.painter().rect(
        rect,
        CornerRadius::same(10),
        if response.hovered() {
            p.hover
        } else {
            Color32::TRANSPARENT
        },
        Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
    let y = rect.center().y;
    widgets::paint_icon(
        ui.painter(),
        icon,
        egui::pos2(rect.left() + 18.0, y),
        14.0,
        p.text_dim,
    );
    let action = widgets::elided(ui, &action, theme::medium(13.0), p.text, 200.0);
    let subject_x = rect.left() + 32.0 + action.size().x + 8.0;
    let subject = widgets::elided(
        ui,
        &subject,
        theme::mono(12.5),
        p.text_dim,
        rect.right() - 34.0 - subject_x,
    );
    ui.painter().galley(
        egui::pos2(rect.left() + 32.0, y - action.size().y / 2.0),
        action,
        p.text,
    );
    ui.painter().galley(
        egui::pos2(subject_x, y - subject.size().y / 2.0),
        subject,
        p.text_dim,
    );
    widgets::paint_icon(
        ui.painter(),
        if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
        egui::pos2(rect.right() - 18.0, y),
        14.0,
        p.text_faint,
    );
    if open {
        let pretty = serde_json::from_str::<serde_json::Value>(arguments)
            .and_then(|value| serde_json::to_string_pretty(&value))
            .unwrap_or_else(|_| arguments.to_string());
        markdown::code_block(ui, "json", &pretty);
        if let Some(output) = output.filter(|output| !output.is_empty()) {
            markdown::code_block(ui, "output", output);
        }
    }
    ui.add_space(2.0);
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

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Sidebar heading for a session, from the nanosecond timestamp in its id.
fn age_group(id: &str, now: u64) -> &'static str {
    const DAY: u64 = 86_400;
    let created = id
        .strip_prefix("sess-")
        .and_then(|stamp| stamp.parse::<u128>().ok())
        .map(|nanos| (nanos / 1_000_000_000) as u64);
    match created.map(|created| now.saturating_sub(created)) {
        Some(age) if age < DAY => "Last 24 hours",
        Some(age) if age < 7 * DAY => "Last 7 days",
        Some(age) if age < 30 * DAY => "Last 30 days",
        _ => "Older",
    }
}

impl eframe::App for DesktopApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Wake any thread parked on a pending approval so dropping the tokio
        // runtime (which joins blocking threads) cannot hang the quit.
        if let Some(gate) = &self.approval_gate {
            gate.cancel_all();
        }
        if let Some(handle) = self.turn_abort.take() {
            handle.abort();
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_copilot_login();
        self.poll_turn();
        theme::set_dark(self.dark);
        theme::apply(ctx);

        self.render_sidebar(ctx);
        self.render_header(ctx);
        self.render_composer(ctx);
        self.render_messages(ctx);
        self.render_settings(ctx);
        self.render_notice(ctx);
        self.handle_shortcuts(ctx);
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

fn new_session_id() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("sess-{timestamp}")
}

fn title_from_message(message: &str) -> String {
    let length = message.chars().count();
    let title: String = message.chars().take(36).collect();
    if length > 36 {
        format!("{title}...")
    } else {
        title
    }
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

fn with_final_response(mut transcript: Vec<Message>, final_text: String) -> Vec<Message> {
    let already_recorded = transcript
        .last()
        .is_some_and(|message| message.role == Role::Assistant && message.content == final_text);
    if !final_text.trim().is_empty() && !already_recorded {
        transcript.push(Message::new(Role::Assistant, final_text));
    }
    transcript
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([720.0, 560.0])
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false),
        ..Default::default()
    };

    eframe::run_native(
        "Harxes",
        options,
        Box::new(|creation_context| {
            theme::install_fonts(&creation_context.egui_ctx);
            Ok(Box::new(DesktopApp::new()))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        age_group, describe_approval, title_from_message, valid_endpoint, valid_env_name, valid_provider_id, with_final_response,
    };
    use harxes_core_domain::domain::value_objects::{Message, Role};

    #[test]
    fn approval_shows_every_changed_line() {
        let diff = "Review proposed edit of a.rs:\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n--- x\n+y";
        assert_eq!(
            describe_approval(diff),
            ("Edit a.rs?".into(), "@@ -1 +1 @@\n--- x\n+y".into())
        );
        assert_eq!(
            describe_approval("run bash \"echo \"hi\"\"").1,
            "echo \"hi\""
        );
        assert_eq!(describe_approval("mcp thing\nz").1, "mcp thing\nz");
    }

    #[test]
    fn sessions_group_by_age() {
        let now = 100 * 86_400;
        let id = |days_ago: u64| format!("sess-{}000000000", now - days_ago * 86_400);
        assert_eq!(age_group(&id(0), now), "Last 24 hours");
        assert_eq!(age_group(&id(3), now), "Last 7 days");
        assert_eq!(age_group(&id(90), now), "Older");
        assert_eq!(age_group("custom", now), "Older");
    }

    #[test]
    fn title_uses_the_first_36_characters() {
        assert_eq!(title_from_message("A short question"), "A short question");
        assert_eq!(
            title_from_message("This is a longer question that should be shortened"),
            "This is a longer question that shoul..."
        );
    }

    #[test]
    fn title_truncation_respects_unicode_characters() {
        let title = title_from_message(&"é".repeat(38));
        assert_eq!(title, format!("{}...", "é".repeat(36)));
    }

    #[test]
    fn final_answer_is_added_to_the_saved_transcript_once() {
        let transcript = vec![Message::new(Role::User, "hi")];
        let transcript = with_final_response(transcript, "hello".into());
        let transcript = with_final_response(transcript, "hello".into());

        assert_eq!(transcript.len(), 2);
        assert_eq!(transcript[1].role, Role::Assistant);
        assert_eq!(transcript[1].content, "hello");
    }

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
