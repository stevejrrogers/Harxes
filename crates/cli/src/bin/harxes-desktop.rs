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

use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, Color32, Layout, RichText, Stroke};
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


/// Light/dark palette. The flag is set once per frame from the app state so
/// free rendering helpers (md_ui, diff preview) follow the theme too.
static DARK_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct Pal {
    sidebar_bg: Color32,
    panel_bg: Color32,
    input_bg: Color32,
    accent: Color32,
    accent_fg: Color32,
    bubble: Color32,
    bubble_user: Color32,
    inline_code_bg: Color32,
    border: Color32,
    warn_bg: Color32,
    warn_border: Color32,
    warn_text: Color32,
    err_bg: Color32,
    err_border: Color32,
    text: Color32,
    text_dim: Color32,
    text_faint: Color32,
    btn: Color32,
    ok: Color32,
    err: Color32,
    warn_fg: Color32,
    code_err: Color32,
    diff_add: Color32,
    diff_del: Color32,
    diff_hunk: Color32,
    diff_text: Color32,
}

fn pal() -> Pal {
    if DARK_MODE.load(std::sync::atomic::Ordering::Relaxed) {
        Pal {
            sidebar_bg: Color32::from_rgb(22, 22, 24),
            panel_bg: Color32::from_rgb(28, 28, 30),
            input_bg: Color32::from_rgb(40, 40, 44),
            accent: Color32::from_rgb(217, 119, 87),
            accent_fg: Color32::from_rgb(30, 20, 16),
            bubble: Color32::from_rgb(38, 38, 42),
            bubble_user: Color32::from_rgb(50, 50, 56),
            inline_code_bg: Color32::from_rgb(48, 48, 54),
            border: Color32::from_rgb(62, 62, 66),
            warn_bg: Color32::from_rgb(56, 46, 24),
            warn_border: Color32::from_rgb(130, 104, 52),
            warn_text: Color32::from_rgb(235, 205, 140),
            err_bg: Color32::from_rgb(58, 34, 32),
            err_border: Color32::from_rgb(140, 80, 74),
            text: Color32::from_rgb(226, 224, 219),
            text_dim: Color32::from_rgb(176, 173, 166),
            text_faint: Color32::from_rgb(140, 138, 132),
            btn: Color32::from_rgb(70, 70, 76),
            ok: Color32::from_rgb(125, 190, 135),
            err: Color32::from_rgb(235, 110, 100),
            warn_fg: Color32::from_rgb(230, 185, 80),
            code_err: Color32::from_rgb(235, 120, 110),
            diff_add: Color32::from_rgb(110, 200, 130),
            diff_del: Color32::from_rgb(235, 110, 100),
            diff_hunk: Color32::from_rgb(110, 175, 220),
            diff_text: Color32::from_rgb(205, 202, 196),
        }
    } else {
        Pal {
            sidebar_bg: Color32::from_rgb(244, 242, 236),
            panel_bg: Color32::from_rgb(250, 249, 246),
            input_bg: Color32::WHITE,
            accent: Color32::from_rgb(201, 100, 66),
            accent_fg: Color32::WHITE,
            bubble: Color32::from_rgb(239, 237, 230),
            bubble_user: Color32::from_rgb(231, 228, 220),
            inline_code_bg: Color32::from_rgb(235, 232, 224),
            border: Color32::from_rgb(220, 217, 209),
            warn_bg: Color32::from_rgb(255, 247, 230),
            warn_border: Color32::from_rgb(229, 187, 111),
            warn_text: Color32::from_rgb(96, 66, 22),
            err_bg: Color32::from_rgb(255, 242, 238),
            err_border: Color32::from_rgb(220, 160, 150),
            text: Color32::from_rgb(48, 47, 43),
            text_dim: Color32::from_rgb(100, 96, 88),
            text_faint: Color32::from_rgb(138, 134, 125),
            btn: Color32::from_rgb(61, 59, 53),
            ok: Color32::from_rgb(72, 112, 78),
            err: Color32::from_rgb(170, 55, 48),
            warn_fg: Color32::from_rgb(190, 140, 40),
            code_err: Color32::from_rgb(140, 60, 60),
            diff_add: Color32::from_rgb(34, 120, 54),
            diff_del: Color32::from_rgb(170, 48, 48),
            diff_hunk: Color32::from_rgb(40, 110, 150),
            diff_text: Color32::from_rgb(70, 66, 58),
        }
    }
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
        self.status = Some(format!("Workspace set to {}.", path.display()));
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
            Ok(()) => {
                self.status = Some(if enabled {
                    "Code mode enabled. Shell commands require approval.".into()
                } else {
                    "Chat mode enabled; tools are disabled.".into()
                });
            }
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

        egui::Window::new("Settings")
            .id(egui::Id::new("desktop-settings"))
            .default_width(560.0)
            .default_height(620.0)
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.heading("Provider & model");
                ui.add_space(12.0);
                ui.label("Provider");
                egui::ComboBox::from_id_salt("provider-select")
                    .selected_text(if self.settings_draft.provider_id.is_empty() {
                        "Select a provider"
                    } else {
                        self.settings_draft.provider_id.as_str()
                    })
                    .show_ui(ui, |ui| {
                        for provider_id in &available_providers {
                            let name = if provider_id == "copilot" {
                                "GitHub Copilot"
                            } else {
                                ProviderRegistry::find(provider_id)
                                    .map(|provider| provider.display_name)
                                    .unwrap_or(provider_id.as_str())
                            };
                            if ui
                                .selectable_label(
                                    self.settings_draft.provider_id == *provider_id,
                                    name,
                                )
                                .clicked()
                            {
                                selected_provider = Some(provider_id.clone());
                            }
                        }
                    });
                if ui.button("＋  Add OpenAI-compatible provider").clicked() {
                    add_custom = true;
                }
                if ui.button("＋  Add LiteLLM").clicked() {
                    add_litellm = true;
                }

                ui.add_space(10.0);
                if self.settings_draft.custom {
                    ui.label("Provider ID");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.provider_id)
                            .hint_text("my-provider"),
                    );
                    ui.label("API endpoint");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.base_url)
                            .hint_text("https://example.com/v1/chat/completions"),
                    );
                    if self.settings_draft.provider_id == "litellm" {
                        ui.label("Use the full LiteLLM /v1/chat/completions endpoint.");
                    }
                    ui.label("API-key variable name");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.api_key_env)
                            .hint_text("MY_PROVIDER_API_KEY"),
                    );
                } else if copilot_selected {
                    ui.label("GitHub Copilot uses GitHub sign-in; no API key is needed.");
                } else {
                    ui.label(format!("Endpoint: {}", self.settings_draft.base_url));
                    ui.label(format!(
                        "API-key variable: {}",
                        self.settings_draft.api_key_env
                    ));
                }

                ui.add_space(8.0);
                ui.label("Model");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings_draft.model)
                        .hint_text(if self.settings_draft.provider_id == "litellm" {
                            "Model alias configured in LiteLLM"
                        } else {
                            "Model ID"
                        }),
                );

                if copilot_selected {
                    ui.add_space(14.0);
                    ui.separator();
                    ui.label(RichText::new("GitHub sign-in").strong());
                    ui.label(
                        "Harxes uses GitHub CLI credentials or an existing Harxes token. Copilot access is checked when you send a request.",
                    );
                    ui.horizontal(|ui| {
                        ui.label(if copilot_connected {
                            "GitHub credentials available."
                        } else {
                            "Not signed in with GitHub CLI."
                        });
                        if copilot_connected {
                            if legacy_copilot_token_saved
                                && ui.small_button("Remove saved Harxes token").clicked()
                            {
                                logout_copilot = true;
                            }
                        } else if ui
                            .add_enabled(
                                !self.copilot_login_in_progress,
                                egui::Button::new("Sign in with GitHub"),
                            )
                            .clicked()
                        {
                            start_copilot_login = true;
                        }
                    });
                    if self.copilot_login_in_progress
                        && self.copilot_login_status.is_none()
                    {
                        ui.label("GitHub CLI is starting device sign-in...");
                    }
                    if let Some(update) = &self.copilot_login_status {
                        match update {
                            copilot::LoginUpdate::DeviceCode { code, login_url } => {
                                ui.label(
                                    "Enter this one-time code in the browser opened by GitHub CLI:",
                                );
                                ui.label(
                                    RichText::new(code)
                                        .monospace()
                                        .size(22.0)
                                        .strong()
                                        .color(pal().text),
                                );
                                ui.hyperlink_to("Open GitHub device login", login_url);
                            }
                            copilot::LoginUpdate::Complete => {
                                ui.colored_label(
                                    pal().ok,
                                    "Signed in. Copilot access is checked when you make a request.",
                                );
                            }
                            copilot::LoginUpdate::Failed(error) => {
                                ui.colored_label(pal().err, error);
                            }
                        }
                    }
                    if copilot_connected && !legacy_copilot_token_saved {
                        ui.label("To sign out, run `gh auth logout` in a terminal; this also signs out other GitHub CLI tools.");
                    }
                } else {
                    ui.add_space(14.0);
                    ui.separator();
                    ui.label(RichText::new("API key").strong());
                    ui.label(
                        "Stored in your OS credential store, not config.json. Environment variables take precedence.",
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.api_key)
                            .password(true)
                            .hint_text("Paste API key to add or replace it"),
                    );
                    ui.horizontal(|ui| {
                        ui.label(if key_configured {
                            "A credential is available."
                        } else {
                            "No credential found for this provider."
                        });
                        if key_saved && ui.small_button("Remove saved key").clicked() {
                            remove_key = true;
                        }
                    });
                }

                if let Some(error) = &self.settings_error {
                    ui.add_space(8.0);
                    ui.colored_label(pal().err, error);
                }
                if let Some(notice) = &self.settings_notice {
                    ui.add_space(8.0);
                    ui.colored_label(pal().ok, notice);
                }
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                    if ui
                        .add(egui::Button::new("Save settings").fill(pal().btn))
                        .clicked()
                    {
                        save = true;
                    }
                });
            });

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
                        .unwrap_or_else(|| "New conversation".to_string());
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
                self.input.clear();
                self.status = None;
            }
            None => self.status = Some(format!("Could not load session {id}.")),
        }
    }

    fn start_new_session(&mut self) {
        if self.busy {
            return;
        }
        self.session_id = new_session_id();
        self.transcript.clear();
        self.turn_usage_log.clear();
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
                            self.persist_transcript("Response complete.");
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
    fn persist_transcript(&mut self, success_status: &str) {
        match self.save_transcript() {
            // Successful saves stay quiet; the reply itself is the signal.
            Ok(()) => {
                let _ = success_status;
                self.status = None;
            }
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
        self.status = Some(match self.commit_partial_response() {
            Ok(()) => "Response stopped.".into(),
            Err(error) => {
                format!("Response stopped, but the partial response could not be saved: {error}")
            }
        });
    }

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        let mut open_settings = false;
        egui::SidePanel::left("sessions")
            .exact_width(255.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(pal().sidebar_bg)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    egui::Frame::new()
                        .fill(pal().accent)
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(7, 3))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("H")
                                    .size(15.0)
                                    .strong()
                                    .color(pal().accent_fg),
                            );
                        });
                    ui.label(
                        RichText::new("Harxes")
                            .size(17.0)
                            .strong()
                            .color(pal().text),
                    );
                });
                ui.add_space(20.0);
                if ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new(
                            RichText::new("+  New chat").color(pal().accent_fg).strong(),
                        )
                        .fill(pal().accent)
                        .corner_radius(egui::CornerRadius::same(10))
                        .min_size([220.0, 38.0].into()),
                    )
                    .clicked()
                {
                    self.start_new_session();
                }
                ui.add_space(22.0);
                ui.label(
                    RichText::new("RECENT")
                        .size(11.0)
                        .strong()
                        .color(pal().text_faint),
                );
                ui.add_space(8.0);

                let selected_id = self.session_id.clone();
                let sessions: Vec<(String, String)> = self
                    .sessions
                    .iter()
                    .map(|session| (session.id.clone(), session.title.clone()))
                    .collect();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (id, title) in sessions {
                        let selected = id == selected_id;
                        let mut title: String = title.chars().take(30).collect();
                        if title.is_empty() {
                            title = "New chat".into();
                        }
                        let button =
                            egui::Button::new(RichText::new(title).size(13.0).color(if selected {
                                pal().text
                            } else {
                                pal().text_dim
                            }))
                            .fill(if selected {
                                pal().bubble_user
                            } else {
                                Color32::TRANSPARENT
                            })
                            .stroke(Stroke::NONE)
                            .min_size([220.0, 34.0].into());
                        if ui.add_enabled(!self.busy, button).clicked() {
                            self.open_session(&id);
                        }
                    }
                });
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    if ui
                        .add_enabled(
                            !self.busy,
                            egui::Button::new("⚙  Settings").min_size([220.0, 34.0].into()),
                        )
                        .clicked()
                    {
                        open_settings = true;
                    }
                });
            });
        if open_settings {
            self.open_settings();
        }
    }

    fn render_header(&mut self, ctx: &egui::Context) {
        let mut open_settings = false;
        let mut choose_workspace = false;
        let mut next_mode = None;
        egui::TopBottomPanel::top("header")
            .exact_height(if self.coding_mode { 76.0 } else { 52.0 })
            .frame(
                egui::Frame::new()
                    .fill(pal().panel_bg)
                    .inner_margin(egui::Margin::symmetric(28, 9)),
            )
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Harxes")
                                .size(16.0)
                                .strong()
                                .color(pal().text),
                        );
                        ui.separator();
                        if ui
                            .add_enabled(
                                !self.busy,
                                egui::Button::new("Chat").selected(!self.coding_mode),
                            )
                            .clicked()
                        {
                            next_mode = Some(false);
                        }
                        if ui
                            .add_enabled(
                                !self.busy,
                                egui::Button::new("Code").selected(self.coding_mode),
                            )
                            .clicked()
                        {
                            next_mode = Some(true);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !self.busy,
                                    egui::Button::new(format!(
                                        "{} · {}",
                                        self.provider_id, self.model
                                    ))
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE),
                                )
                                .clicked()
                            {
                                open_settings = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new(if self.dark { "☀" } else { "🌙" })
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE),
                                )
                                .on_hover_text("toggle light/dark theme")
                                .clicked()
                            {
                                self.dark = !self.dark;
                                let mut cfg = self.config.clone();
                                cfg.desktop_theme =
                                    Some(if self.dark { "dark" } else { "light" }.to_string());
                                let _ = self.config_store.save(&cfg);
                                self.config = cfg;
                            }
                        });
                    });
                    if self.coding_mode {
                        ui.horizontal(|ui| {
                            let path = self
                                .workspace_path
                                .as_deref()
                                .map(|path| path.display().to_string())
                                .unwrap_or_else(|| "No workspace selected".into());
                            ui.label(
                                RichText::new(format!("Workspace  {path}"))
                                    .size(11.0)
                                    .color(pal().text_dim),
                            )
                            .on_hover_text(
                                "File tools are restricted to this folder. Shell commands run here but are not OS-sandboxed; each command requires your approval.",
                            );
                            if ui
                                .add_enabled(!self.busy, egui::Button::new("Choose folder"))
                                .clicked()
                            {
                                choose_workspace = true;
                            }
                        });
                    }
                });
            });
        if choose_workspace {
            self.choose_workspace(false);
        }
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
        if open_settings {
            self.open_settings();
        }
    }

    fn render_composer(&mut self, ctx: &egui::Context) {
        let mut stop_turn = false;
        egui::TopBottomPanel::bottom("composer")
            .frame(
                egui::Frame::new()
                    .fill(pal().panel_bg)
                    .inner_margin(egui::Margin::symmetric(24, 12)),
            )
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.set_max_width(760.0);
                    // vertical_centered would center the TextEdit's text too;
                    // reset to a left-aligned column inside the capped width.
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    egui::Frame::new()
                        .fill(pal().input_bg)
                        .stroke(Stroke::new(1.0, pal().border))
                        .corner_radius(egui::CornerRadius::same(20))
                        .inner_margin(egui::Margin::symmetric(16, 12))
                        .show(ui, |ui| {
                            ui.add_enabled_ui(!self.busy && self.startup_error.is_none(), |ui| {
                                let edit = ui.add(
                                    egui::TextEdit::multiline(&mut self.input)
                                        .desired_rows(3)
                                        .frame(false)
                                        .return_key(Some(egui::KeyboardShortcut::new(
                                            egui::Modifiers::SHIFT,
                                            egui::Key::Enter,
                                        )))
                                        .hint_text(if self.coding_mode {
                                            "Ask Harxes to work in this project..."
                                        } else {
                                            "Message Harxes..."
                                        }),
                                );
                                // Enter sends; Shift+Enter inserts a newline.
                                // With a custom return_key, plain Enter submits
                                // (the TextEdit drops focus on it).
                                let enter = ui.input(|i| {
                                    i.key_pressed(egui::Key::Enter) && !i.modifiers.shift
                                });
                                if (edit.lost_focus() || edit.has_focus()) && enter {
                                    self.pending_send = true;
                                    edit.request_focus();
                                }
                            });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let total = self.total_input_tokens + self.total_output_tokens;
                                let cost = ui::cost_usd(
                                    &self.model,
                                    self.total_input_tokens,
                                    self.total_output_tokens,
                                );
                                let window = ui::context_window(&self.model);
                                let pct = ((self.last_input_tokens.saturating_mul(100))
                                    / window.max(1))
                                .min(100);
                                let ctx_color = if pct >= 85 {
                                    pal().err
                                } else if pct >= 60 {
                                    pal().warn_fg
                                } else {
                                    pal().text_faint
                                };
                                ui.label(
                                    RichText::new(if self.coding_mode {
                                        "Code mode"
                                    } else {
                                        "Chat mode"
                                    })
                                    .size(11.0)
                                    .color(pal().text_faint),
                                );
                                if total > 0 {
                                    ui.label(
                                        RichText::new(format!(
                                            "· {total} tok · ${cost:.4}"
                                        ))
                                        .size(11.0)
                                        .color(pal().text_faint),
                                    );
                                    ui.label(
                                        RichText::new(format!("· ctx {pct}%"))
                                            .size(11.0)
                                            .color(ctx_color),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(
                                            "· Enter to send · Shift+Enter new line",
                                        )
                                        .size(11.0)
                                        .color(pal().text_faint),
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if self.busy {
                                        stop_turn = ui.button("Stop").clicked();
                                    } else {
                                        let send = ui
                                            .add_enabled(
                                                !self.input.trim().is_empty()
                                                    && self.startup_error.is_none(),
                                                egui::Button::new(
                                                    RichText::new("⬆")
                                                        .size(16.0)
                                                        .strong()
                                                        .color(pal().accent_fg),
                                                )
                                                .fill(pal().accent)
                                                .corner_radius(egui::CornerRadius::same(16))
                                                .min_size([32.0, 32.0].into()),
                                            )
                                            .on_hover_text("Send message (Enter)");
                                        if send.clicked() {
                                            self.send_message();
                                        }
                                    }
                                });
                            });
                        });
                    });
                    ui.add_space(7.0);
                    ui.label(
                        RichText::new(
                            "Harxes can make mistakes. Review tool actions before approving.",
                        )
                        .size(10.0)
                        .color(pal().text_faint),
                    );
                });
            });

        if stop_turn {
            self.stop_turn();
        }

        let submit = std::mem::take(&mut self.pending_send)
            || ctx.input(|input| input.modifiers.command && input.key_pressed(egui::Key::Enter));
        if submit && !self.busy && !self.input.trim().is_empty() {
            self.send_message();
        }
        // Esc cancels the running turn, matching the TUI.
        if self.busy && ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.stop_turn();
        }
        // Cmd/Ctrl+K starts a fresh session.
        if ctx.input(|input| input.modifiers.command && input.key_pressed(egui::Key::K)) {
            self.start_new_session();
        }
    }

    fn render_messages(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal().panel_bg))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Center a fixed-width column by hand: vertical_centered
                        // re-centers every child and lets wide ones overflow the
                        // left edge, so compute the gutter instead.
                        let full = ui.available_width();
                        let col = (full - 48.0).min(760.0).max(200.0);
                        let gutter = ((full - col) / 2.0).max(24.0);
                        ui.horizontal(|ui| {
                            ui.add_space(gutter);
                            ui.vertical(|ui| {
                            ui.set_width(col);
                            ui.set_max_width(col);
                            ui.add_space(32.0);

                            if self.transcript.iter().all(|message| {
                                !matches!(message.role, Role::User | Role::Assistant)
                            }) {
                                ui.add_space(64.0);
                                ui.label(
                                    RichText::new("What can I help you with?")
                                        .size(28.0)
                                        .strong()
                                        .color(pal().text),
                                );
                                ui.add_space(12.0);
                                ui.label(
                                    RichText::new(
                                        "Ask a question, explore an idea, or work on your code.",
                                    )
                                    .size(15.0)
                                    .color(pal().text_faint),
                                );
                                ui.add_space(28.0);
                            }

                            for message in &self.transcript {
                                match message.role {
                                    Role::User => {
                                        // top_down(Max) right-aligns the bubble while
                                        // keeping a vertical layout, so the label wraps
                                        // (labels never wrap in right_to_left rows).
                                        ui.with_layout(Layout::top_down(Align::Max), |ui| {
                                            egui::Frame::new()
                                                .fill(pal().bubble_user)
                                                .corner_radius(egui::CornerRadius::same(18))
                                                .inner_margin(egui::Margin::symmetric(16, 12))
                                                .show(ui, |ui| {
                                                    ui.set_max_width(560.0);
                                                    ui.label(
                                                        RichText::new(&message.content)
                                                            .size(15.0)
                                                            .color(pal().text),
                                                    );
                                                });
                                        });
                                        ui.add_space(22.0);
                                    }
                                    Role::Assistant => {
                                        if !message.content.trim().is_empty() {
                                            ui.with_layout(
                                                Layout::top_down(Align::Min),
                                                |ui| {
                                                    md_ui(ui, &message.content);
                                                },
                                            );
                                            ui.add_space(12.0);
                                        }
                                        for call in &message.tool_calls {
                                            let preview: String =
                                                call.arguments.chars().take(60).collect();
                                            egui::CollapsingHeader::new(
                                                RichText::new(format!(
                                                    "⚙  {}  {}",
                                                    call.name,
                                                    preview.replace('\n', " ")
                                                ))
                                                .size(12.0)
                                                .color(pal().text_dim),
                                            )
                                            .id_salt(&call.id)
                                            .show(
                                                ui,
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(&call.arguments)
                                                            .monospace()
                                                            .size(12.0),
                                                    );
                                                },
                                            );
                                            ui.add_space(8.0);
                                        }
                                        ui.add_space(12.0);
                                    }
                                    Role::Tool => {
                                        egui::CollapsingHeader::new("Tool output")
                                            .id_salt(message.tool_call_id.as_deref().unwrap_or(""))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(&message.content)
                                                        .monospace()
                                                        .size(12.0),
                                                );
                                            });
                                        ui.add_space(8.0);
                                    }
                                    Role::System => {}
                                }
                            }

                            if !self.streaming_text.is_empty() {
                                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                    md_ui(ui, &self.streaming_text);
                                });
                                ui.add_space(12.0);
                            }

                            if self.busy {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new(if self.streaming_text.is_empty() {
                                            "Harxes is thinking..."
                                        } else {
                                            "Harxes is responding..."
                                        })
                                        .color(pal().text_faint),
                                    );
                                });
                                if let Some(tools) = &self.active_tools {
                                    match tools.lock() {
                                        Ok(active) => {
                                            for tool in active.iter() {
                                                ui.label(
                                                    RichText::new(format!("Working: {tool}"))
                                                        .size(12.0)
                                                        .color(pal().text_faint),
                                                );
                                            }
                                        }
                                        Err(_) => {
                                            ui.label("Could not read the active tool status.");
                                        }
                                    }
                                }
                            }

                            if let Some(description) = self
                                .approval_gate
                                .as_ref()
                                .and_then(|gate| gate.has_pending())
                            {
                                ui.add_space(12.0);
                                egui::Frame::new()
                                    .fill(pal().warn_bg)
                                    .stroke(Stroke::new(1.0, pal().warn_border))
                                    .corner_radius(egui::CornerRadius::same(12))
                                    .inner_margin(egui::Margin::same(14))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new("Approval required")
                                                .strong()
                                                .color(pal().warn_text),
                                        );
                                        ui.add_space(4.0);
                                        egui::ScrollArea::vertical()
                                            .id_salt("approval-preview")
                                            .max_height(280.0)
                                            .show(ui, |ui| {
                                                diff_preview_ui(ui, &description);
                                            });
                                        ui.add_space(8.0);
                                        ui.horizontal(|ui| {
                                            if ui.button("Deny").clicked() {
                                                if let Some(gate) = &self.approval_gate {
                                                    gate.resolve(false);
                                                }
                                            }
                                            if ui
                                                .add(
                                                    egui::Button::new("Allow once")
                                                        .fill(pal().btn)
                                                        .min_size([90.0, 28.0].into()),
                                                )
                                                .clicked()
                                            {
                                                if let Some(gate) = &self.approval_gate {
                                                    gate.resolve(true);
                                                }
                                            }
                                            if ui.button("Allow this session").clicked() {
                                                if let Some(gate) = &self.approval_gate {
                                                    gate.allow_session();
                                                    gate.resolve(true);
                                                }
                                            }
                                            let word = self
                                                .approval_gate
                                                .as_ref()
                                                .and_then(|gate| gate.pending_command_word());
                                            if let Some(word) = word {
                                                if ui
                                                    .button(format!("Always allow `{word}`"))
                                                    .clicked()
                                                {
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
                                                    if let Some(gate) = &self.approval_gate {
                                                        gate.resolve(true);
                                                    }
                                                }
                                            }
                                        });
                                    });
                            }
                            });
                        });
                    });
            });
    }
}


/// Render assistant markdown into egui widgets: headings, bullets, fenced
/// code (framed, monospace), tables (monospace grid), inline bold/code.
fn md_ui(ui: &mut egui::Ui, text: &str) {
    let ink = pal().text;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            let lang = rest.trim().to_string();
            let mut code = String::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with("```") {
                    break;
                }
                code.push_str(l);
                code.push('\n');
            }
            egui::Frame::new()
                .fill(Color32::from_rgb(40, 40, 46))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    if !lang.is_empty() {
                        ui.label(
                            RichText::new(&lang)
                                .size(11.0)
                                .color(Color32::from_rgb(150, 150, 160)),
                        );
                    }
                    ui.label(
                        RichText::new(code.trim_end_matches('\n'))
                            .monospace()
                            .size(13.0)
                            .color(Color32::from_rgb(222, 222, 230)),
                    );
                });
            ui.add_space(6.0);
            continue;
        }
        if line.trim_start().starts_with('|') {
            let mut rows = vec![line.to_string()];
            while lines.peek().is_some_and(|l| l.trim_start().starts_with('|')) {
                rows.push(lines.next().unwrap().to_string());
            }
            let joined = rows.join("\n");
            ui.label(RichText::new(joined).monospace().size(13.0).color(ink));
            ui.add_space(4.0);
            continue;
        }
        let trimmed = line.trim_start();
        if let Some(h) = trimmed.strip_prefix("### ") {
            ui.label(RichText::new(h).size(15.0).strong().color(ink));
            ui.add_space(2.0);
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("## ") {
            ui.add_space(4.0);
            ui.label(RichText::new(h).size(17.0).strong().color(ink));
            ui.add_space(2.0);
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("# ") {
            ui.add_space(6.0);
            ui.label(RichText::new(h).size(20.0).strong().color(ink));
            ui.add_space(2.0);
            continue;
        }
        let (prefix, body) = if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            ("•  ", item)
        } else if let Some(q) = trimmed.strip_prefix("> ") {
            ("▎ ", q)
        } else {
            ("", trimmed)
        };
        if body.is_empty() && prefix.is_empty() {
            ui.add_space(6.0);
            continue;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if !prefix.is_empty() {
                ui.label(
                    RichText::new(prefix)
                        .size(14.0)
                        .color(pal().text_faint),
                );
            }
            for seg in md::inline_segments(body) {
                match seg {
                    md::Seg::Plain(t) => {
                        ui.label(RichText::new(t).size(14.0).color(ink));
                    }
                    md::Seg::Bold(t) => {
                        ui.label(RichText::new(t).size(14.0).strong().color(ink));
                    }
                    md::Seg::Italic(t) => {
                        ui.label(RichText::new(t).size(14.0).italics().color(ink));
                    }
                    md::Seg::Code(t) => {
                        ui.label(
                            RichText::new(t)
                                .monospace()
                                .size(13.0)
                                .background_color(pal().inline_code_bg)
                                .color(pal().code_err),
                        );
                    }
                }
            }
        });
    }
}

/// Permission preview with unified-diff coloring.
fn diff_preview_ui(ui: &mut egui::Ui, description: &str) {
    for line in description.lines() {
        let color = if line.starts_with('+') && !line.starts_with("+++") {
            pal().diff_add
        } else if line.starts_with('-') && !line.starts_with("---") {
            pal().diff_del
        } else if line.starts_with("@@") {
            pal().diff_hunk
        } else {
            pal().diff_text
        };
        ui.label(RichText::new(line).monospace().size(12.0).color(color));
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
        DARK_MODE.store(self.dark, std::sync::atomic::Ordering::Relaxed);
        let mut visuals = if self.dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.selection.bg_fill = pal().accent.gamma_multiply(0.35);
        for w in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.open,
        ] {
            w.corner_radius = egui::CornerRadius::same(8);
        }
        ctx.set_visuals(visuals);
        ctx.style_mut(|style| {
            use egui::{FontFamily, FontId, TextStyle};
            style
                .text_styles
                .insert(TextStyle::Body, FontId::new(15.0, FontFamily::Proportional));
            style
                .text_styles
                .insert(TextStyle::Button, FontId::new(14.0, FontFamily::Proportional));
            style
                .text_styles
                .insert(TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace));
            style.spacing.item_spacing.y = 6.0;
        });

        self.render_sidebar(ctx);
        self.render_header(ctx);
        self.render_composer(ctx);
        self.render_messages(ctx);
        self.render_settings(ctx);

        if let Some(error) = &self.startup_error {
            let mut open_settings = false;
            egui::Area::new(egui::Id::new("startup-error"))
                .anchor(egui::Align2::CENTER_TOP, [0.0, 66.0])
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(pal().err_bg)
                        .stroke(Stroke::new(1.0, pal().err_border))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(error);
                                if ui.button("Open settings").clicked() {
                                    open_settings = true;
                                }
                            });
                        });
                });
            if open_settings {
                self.open_settings();
            }
        } else if let Some(status) = &self.status {
            egui::Area::new(egui::Id::new("status"))
                .anchor(egui::Align2::CENTER_TOP, [0.0, 66.0])
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(pal().bubble)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.label(status);
                        });
                });
        }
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

/// Embed Inter (OFL) for a crisper UI; egui's default stays as fallback for
/// glyphs Inter lacks (emoji, box drawing).
fn install_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, FontFamily};
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".into(),
        FontData::from_static(include_bytes!("../../assets/Inter-Regular.ttf")).into(),
    );
    fonts.font_data.insert(
        "inter-semibold".into(),
        FontData::from_static(include_bytes!("../../assets/Inter-SemiBold.ttf")).into(),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "inter".into());
    fonts
        .families
        .insert(FontFamily::Name("semibold".into()), vec![
            "inter-semibold".into(),
            "inter".into(),
        ]);
    ctx.set_fonts(fonts);
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([720.0, 560.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Harxes",
        options,
        Box::new(|creation_context| {
            install_fonts(&creation_context.egui_ctx);
            Ok(Box::new(DesktopApp::new()))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        title_from_message, valid_endpoint, valid_env_name, valid_provider_id, with_final_response,
    };
    use harxes_core_domain::domain::value_objects::{Message, Role};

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
