//! Harxes desktop app: state and actions. The views live in `desktop/`.

#[path = "../chat.rs"]
mod chat;
#[allow(dead_code)]
#[path = "../compose.rs"]
mod compose;
#[allow(dead_code)]
#[path = "../copilot.rs"]
mod copilot;
#[path = "../local.rs"]
mod local;
#[path = "../desktop/markdown.rs"]
mod markdown;
#[path = "../mcp.rs"]
mod mcp;
#[allow(dead_code)]
#[path = "../md.rs"]
mod md;
#[path = "../desktop/settings.rs"]
mod settings;
#[path = "../desktop/sign_in.rs"]
mod sign_in;
#[path = "../steps.rs"]
mod steps;
#[path = "../desktop/theme.rs"]
mod theme;
#[path = "../desktop/transcript.rs"]
mod transcript;
#[allow(dead_code)]
#[path = "../ui.rs"]
mod ui;
#[path = "../desktop/views.rs"]
mod views;
#[path = "../desktop/widgets.rs"]
mod widgets;
#[allow(dead_code)]
#[path = "../workflow.rs"]
mod workflow;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui;
use harxes_core_domain::domain::value_objects::Role;
use harxes_core_domain::ports::{ConfigStorePort, HarxesConfig, SessionStorePort};
use harxes_infra_session::{JsonConfigStore, JsonSessionStore};

use chat::{Chat, Env, TurnEvent};
use compose::PermissionMode;
use workflow::FileChange;

struct SessionSummary {
    id: String,
    title: String,
    /// Lowercase text of the conversation, for search.
    text: String,
    modified: Option<SystemTime>,
}

/// Results of slow work done off the UI thread.
enum Background {
    Models(String, Result<Vec<(String, String)>, String>),
    Changes(PathBuf, Option<Vec<FileChange>>),
    Files(PathBuf, Vec<String>),
    Local(Result<local::Done, String>),
    LocalProgress(u64),
}

enum Models {
    Loading,
    Ready(Vec<(String, String)>),
    Failed(String),
}

enum NoticeAction {
    Restore(String),
    /// Fetch what `/local` has offered.
    Download,
}

struct Notice {
    text: String,
    action: Option<NoticeAction>,
}

/// Built-in slash commands: name, what it does, whether it takes text.
const COMMANDS: [(&str, &str, bool); 15] = [
    ("new", "Start a new chat", false),
    ("plan", "Plan first: explore without editing", true),
    ("compact", "Summarize this chat to free up context", false),
    ("undo", "Take back your last message", false),
    ("plugin", "Plugins; /plugin add owner/repo adds one", true),
    (
        "local",
        "Models on this computer; /local get OWNER/NAME",
        true,
    ),
    ("mcp", "MCP servers; /mcp allow starts the project's", true),
    (
        "rewind",
        "Put back all files the last message changed",
        false,
    ),
    ("revert", "Undo the agent's last file change", false),
    ("changes", "Review uncommitted changes", false),
    (
        "remember",
        "Save a note for later chats in this project",
        true,
    ),
    ("export", "Save this chat as Markdown", false),
    ("rename", "Rename this chat", false),
    ("theme", "Switch between light and dark", false),
    ("settings", "Provider, model and keys", false),
];

#[derive(Clone, Debug, PartialEq)]
enum Suggestion {
    /// Name, description, takes text.
    Command(String, String, bool),
    File(String),
}

/// The `/` and `@` picker above the composer.
#[derive(Default)]
struct Picker {
    items: Vec<Suggestion>,
    selected: usize,
    /// Input the items were computed for.
    input: Option<String>,
    /// Closed with Esc until the input changes.
    dismissed: bool,
}

struct DesktopApp {
    runtime: tokio::runtime::Runtime,
    dark: bool,
    config_store: JsonConfigStore,
    config: HarxesConfig,
    session_store: JsonSessionStore,
    chat: Chat,
    /// Other chats whose turn is still running.
    background: Vec<Chat>,
    /// Chats that finished while another one was open.
    unread: HashSet<String>,
    sessions: Vec<SessionSummary>,
    session_filter: String,
    renaming: Option<(String, String)>,
    notice: Option<Notice>,
    startup_error: Option<String>,
    pending_send: bool,
    focus_composer: bool,
    cursor_to_end: bool,
    /// Whether the last press of V reached the app as a key or as text.
    v_key_seen: bool,
    sidebar_open: bool,
    picker: Picker,
    files: Option<(PathBuf, Vec<String>)>,
    commands: Vec<(String, String)>,
    models: HashMap<String, Models>,
    model_input: String,
    changes: Option<Vec<FileChange>>,
    changes_open: bool,
    turn_sequence: u64,
    events_tx: mpsc::Sender<TurnEvent>,
    events_rx: mpsc::Receiver<TurnEvent>,
    background_tx: mpsc::Sender<Background>,
    background_rx: mpsc::Receiver<Background>,
    settings_open: bool,
    settings_draft: settings::SettingsDraft,
    /// Cached per settings-open (and per draft change): provider list and key
    /// status, so the frame loop does no disk/keychain IO.
    settings_providers: Vec<String>,
    settings_key_cache: Option<(String, bool, bool)>,
    settings_error: Option<String>,
    settings_notice: Option<String>,
    sign_in: sign_in::SignIn,
}

impl DesktopApp {
    fn new(runtime: tokio::runtime::Runtime) -> Self {
        let config_dir = compose::default_config_dir();
        let config_store = JsonConfigStore::new(&config_dir);
        let config = config_store.load();
        let (events_tx, events_rx) = mpsc::channel();
        let (background_tx, background_rx) = mpsc::channel();
        ui::tui_mode(true);

        let mut chat = Chat::new();
        chat.provider_id = config
            .active_provider
            .clone()
            .unwrap_or_else(compose::default_provider_id);
        chat.model = config.active_model.clone().unwrap_or_default();
        chat.coding = config.coding_mode;
        chat.workspace = config.workspace_path.as_ref().map(PathBuf::from);

        let mut app = Self {
            runtime,
            dark: config.desktop_theme.as_deref() == Some("dark"),
            config_store,
            config,
            session_store: JsonSessionStore::new(&config_dir),
            chat,
            background: Vec::new(),
            unread: HashSet::new(),
            sessions: Vec::new(),
            session_filter: String::new(),
            renaming: None,
            notice: None,
            startup_error: None,
            pending_send: false,
            focus_composer: true,
            cursor_to_end: false,
            v_key_seen: false,
            sidebar_open: true,
            picker: Picker::default(),
            files: None,
            commands: Vec::new(),
            models: HashMap::new(),
            model_input: String::new(),
            changes: None,
            changes_open: false,
            turn_sequence: 0,
            events_tx,
            events_rx,
            background_tx,
            background_rx,
            settings_open: false,
            settings_draft: settings::SettingsDraft::default(),
            settings_providers: Vec::new(),
            settings_key_cache: None,
            settings_error: None,
            settings_notice: None,
            sign_in: Default::default(),
        };
        app.refresh_account();
        app.settings_draft = app.draft_for_provider(&app.chat.provider_id);
        app.refresh_sessions();
        if let Some(latest) = app.sessions.first().map(|session| session.id.clone()) {
            let record = app.session_store.load(&latest);
            app.chat.load(latest, record);
        }
        app.reconnect();
        app.project_changed();
        app
    }

    fn say(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice {
            text: text.into(),
            action: None,
        });
    }

    fn report(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            self.say(error);
        }
    }

    /// Change the saved settings, starting from what is on disk now.
    fn update_config(&mut self, change: impl FnOnce(&mut HarxesConfig)) {
        let mut config = self.config_store.load();
        change(&mut config);
        if let Err(error) = self.config_store.save(&config) {
            self.say(format!("Could not save settings: {error}"));
        }
        self.config = config;
    }

    /// Rebuild the open chat's agent. A running turn keeps the one it has.
    fn reconnect(&mut self) {
        if !self.chat.busy() {
            self.startup_error = self.chat.connect().err();
            // Copilot's runtime takes seconds to start; do it before the first
            // message instead of during it.
            self.load_models();
        }
    }

    // ---- Project ----

    fn set_workspace(&mut self, path: &Path) {
        let path = match std::fs::canonicalize(path) {
            Ok(path) if path.is_dir() => path,
            Ok(_) => return self.say("The selected path is not a folder."),
            Err(error) => return self.say(format!("Could not open that folder: {error}")),
        };
        let saved = path.to_string_lossy().into_owned();
        self.update_config(|config| config.workspace_path = Some(saved));
        self.chat.workspace = Some(path);
        self.reconnect();
        self.project_changed();
    }

    fn set_coding(&mut self, coding: bool) {
        if self.chat.busy() || coding == self.chat.coding {
            return;
        }
        if coding && self.chat.workspace_dir().is_none() && !self.choose_workspace() {
            return;
        }
        self.update_config(|config| config.coding_mode = coding);
        self.chat.coding = coding;
        self.reconnect();
        self.project_changed();
    }

    /// Ask for a folder. Returns whether one was chosen.
    fn choose_workspace(&mut self) -> bool {
        let Some(path) = rfd::FileDialog::new().pick_folder() else {
            return false;
        };
        self.set_workspace(&path);
        self.chat.workspace_dir().is_some()
    }

    fn project_changed(&mut self) {
        let config_dir = compose::default_config_dir();
        self.commands = workflow::custom_commands(self.chat.project(), Path::new(&config_dir));
        self.files = None;
        self.changes = None;
        self.picker = Picker::default();
        self.refresh_project();
    }

    /// Reload the file list and the diff in the background.
    fn refresh_project(&mut self) {
        let Some(root) = self.chat.project().map(Path::to_path_buf) else {
            self.changes_open = false;
            return;
        };
        let results = self.background_tx.clone();
        self.runtime.spawn_blocking(move || {
            let files = workflow::workspace_files(&root);
            let _ = results.send(Background::Files(root.clone(), files));
            let changes = workflow::git_changes(&root);
            let _ = results.send(Background::Changes(root, changes));
        });
    }

    fn load_models(&mut self) {
        let Some(engine) = &self.chat.engine else {
            return;
        };
        let provider = self.chat.provider_id.clone();
        let (agent, results) = (engine.agent.clone(), self.background_tx.clone());
        if !matches!(self.models.get(&provider), Some(Models::Ready(_))) {
            self.models.insert(provider.clone(), Models::Loading);
        }
        self.runtime.spawn(async move {
            let models = agent.models().await;
            let _ = results.send(Background::Models(provider, models));
        });
    }

    fn local_command(&mut self, argument: &str) {
        let (argument, results) = (argument.to_string(), self.background_tx.clone());
        self.runtime.spawn(async move {
            let tell = |percent| {
                let _ = results.send(Background::LocalProgress(percent));
            };
            let done = local::command(&argument, tell).await;
            let _ = results.send(Background::Local(done));
        });
    }

    fn local_done(&mut self, done: Result<local::Done, String>) {
        let done = match done {
            Ok(done) => done,
            Err(error) => return self.say(error),
        };
        self.notice = Some(Notice {
            text: done.text.replace("**", "").replace('`', ""),
            action: done.waits.then_some(NoticeAction::Download),
        });
        if let Some(model) = done.model.filter(|_| !self.chat.busy()) {
            self.use_provider("local");
            self.set_model(&model);
        }
    }

    fn set_model(&mut self, model: &str) {
        self.chat.model = model.to_string();
        let (provider, model) = (self.chat.provider_id.clone(), model.to_string());
        self.update_config(|config| {
            config.active_provider = Some(provider);
            config.active_model = Some(model);
        });
    }

    fn poll_background(&mut self) {
        while let Ok(result) = self.background_rx.try_recv() {
            let current = |root: &Path| self.chat.project() == Some(root);
            match result {
                Background::Models(provider, models) => {
                    let models = match models {
                        Ok(models) => {
                            // LiteLLM has no default model: its proxy names them.
                            let ours = provider == self.chat.provider_id;
                            if let (true, true, Some((first, _))) =
                                (ours, self.chat.model.is_empty(), models.first())
                            {
                                self.set_model(&first.clone());
                            }
                            Models::Ready(models)
                        }
                        Err(error) => Models::Failed(error),
                    };
                    self.models.insert(provider, models);
                }
                Background::LocalProgress(percent) => {
                    self.say(format!("Downloading: {percent}%"));
                }
                Background::Local(done) => self.local_done(done),
                Background::Changes(root, changes) if current(&root) => self.changes = changes,
                Background::Files(root, files) if current(&root) => {
                    self.files = Some((root, files));
                    self.picker.input = None;
                }
                _ => {}
            }
        }
    }

    // ---- Chats ----

    fn refresh_sessions(&mut self) {
        let mut known: HashMap<String, SessionSummary> = std::mem::take(&mut self.sessions)
            .into_iter()
            .map(|session| (session.id.clone(), session))
            .collect();
        self.sessions = self
            .session_store
            .list()
            .into_iter()
            .filter_map(|id| {
                let modified = self.session_store.modified(&id);
                if let Some(session) = known.remove(&id) {
                    if session.modified == modified {
                        return Some(session);
                    }
                }
                let record = self.session_store.load(&id)?;
                let spoken = |role: &Role| matches!(role, Role::User | Role::Assistant);
                let title = workflow::session_title(&record);
                let text = record
                    .transcript
                    .iter()
                    .filter(|m| spoken(&m.role))
                    .map(|m| workflow::typed_text(&m.content).to_lowercase())
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(SessionSummary {
                    text: format!("{}\n{text}", title.to_lowercase()),
                    id,
                    title: title.replace('\n', " "),
                    modified,
                })
            })
            .collect();
    }

    fn title(&self, id: &str) -> Option<&str> {
        self.sessions
            .iter()
            .find(|session| session.id == id)
            .map(|session| session.title.as_str())
    }

    /// Put `next` on screen, keeping the current chat if it is still working.
    fn show(&mut self, next: Chat) {
        let previous = std::mem::replace(&mut self.chat, next);
        if previous.busy() {
            self.background.push(previous);
        }
    }

    fn open_session(&mut self, id: &str) {
        self.unread.remove(id);
        if id == self.chat.id {
            return;
        }
        if let Some(index) = self.background.iter().position(|chat| chat.id == id) {
            let running = self.background.remove(index);
            self.show(running);
            self.startup_error = None;
        } else {
            let Some(record) = self.session_store.load(id) else {
                return self.say("Could not open that chat.");
            };
            self.show_saved(id.to_string(), Some(record));
        }
        self.after_switch();
    }

    fn start_new_session(&mut self) {
        if !self.chat.is_empty() {
            self.show_saved(chat::new_session_id(), None);
        }
        self.after_switch();
    }

    fn show_saved(&mut self, id: String, record: Option<harxes_core_domain::ports::SessionRecord>) {
        if self.chat.busy() {
            // The running turn keeps its agent, so this chat gets a new one.
            let sibling = self.chat.sibling();
            self.show(sibling);
            self.reconnect();
        }
        self.chat.load(id, record);
    }

    fn after_switch(&mut self) {
        self.notice = None;
        self.focus_composer = true;
        self.project_changed();
    }

    fn delete_session(&mut self, id: &str) {
        let running = self.background.iter().any(|chat| chat.id == id)
            || (self.chat.id == id && self.chat.busy());
        if running {
            return self.say("Stop this chat before deleting it.");
        }
        if let Err(error) = self.session_store.delete(id) {
            return self.say(format!("Could not delete this chat: {error}"));
        }
        if self.chat.id == id {
            self.chat.load(chat::new_session_id(), None);
        }
        self.refresh_sessions();
        self.notice = Some(Notice {
            text: "Chat deleted.".into(),
            action: Some(NoticeAction::Restore(id.to_string())),
        });
    }

    fn rename_session(&mut self, id: &str, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        let Some(mut record) = self.session_store.load(id) else {
            return self.say("Send a message before renaming this chat.");
        };
        record.title = Some(title.to_string());
        if let Err(error) = self.session_store.save(&record) {
            self.say(format!("Could not rename this chat: {error}"));
        }
        self.refresh_sessions();
    }

    fn run_notice_action(&mut self) {
        match self.notice.take().and_then(|notice| notice.action) {
            Some(NoticeAction::Restore(id)) => {
                if let Err(error) = self.session_store.restore(&id) {
                    self.say(format!("Could not restore the chat: {error}"));
                }
                self.refresh_sessions();
            }
            Some(NoticeAction::Download) => self.local_command("yes"),
            None => {}
        }
    }

    // ---- Images ----

    fn insert_image(&mut self, marker: Result<String, String>) {
        match marker {
            Ok(marker) => {
                let input = &mut self.chat.input;
                if !input.is_empty() && !input.ends_with(char::is_whitespace) {
                    input.push(' ');
                }
                input.push_str(&format!("{marker} "));
                self.focus_composer = true;
                self.cursor_to_end = true;
            }
            Err(error) => self.say(error),
        }
    }

    fn attach_file(&mut self, path: &Path) {
        let marker = self.chat.attach_file(path);
        self.insert_image(marker);
    }

    /// Take images dropped on the window or pasted into the composer.
    fn receive_images(&mut self, ctx: &egui::Context) {
        let (dropped, events) = ctx.input(|i| (i.raw.dropped_files.clone(), i.events.clone()));
        for path in dropped.into_iter().filter_map(|file| file.path) {
            if harxes_app::services::listing::is_image(&path.to_string_lossy()) {
                self.attach_file(&path);
            } else {
                self.say("Drop an image here, or type @ to name a file.");
            }
        }
        for event in events {
            match event {
                egui::Event::Paste(_) => self.v_key_seen = true,
                egui::Event::Key {
                    key: egui::Key::V,
                    pressed: true,
                    ..
                } => self.v_key_seen = true,
                // The toolkit drops a paste shortcut when the clipboard holds
                // no text, but still reports that the key was let go.
                egui::Event::Key {
                    key: egui::Key::V,
                    pressed: false,
                    ..
                } if !std::mem::take(&mut self.v_key_seen) => {
                    let composer = egui::Id::new("composer-input");
                    if ctx.memory(|m| m.focused().is_none_or(|id| id == composer)) {
                        match self.chat.attach_clipboard() {
                            Ok(Some(marker)) => self.insert_image(Ok(marker)),
                            Ok(None) => {}
                            Err(error) => self.say(error),
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // ---- Turns ----

    /// Send what is in the composer, or queue it behind the running turn.
    fn submit(&mut self) {
        let text = self.chat.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.chat.input.clear();
        self.picker = Picker::default();
        if self.run_command(&text) {
            return;
        }
        if self.chat.busy() {
            self.chat.queue.push(text);
        } else {
            self.send(None, text);
        }
    }

    /// Start a turn in the open chat, or in a background one by index.
    fn send(&mut self, background: Option<usize>, text: String) {
        self.turn_sequence += 1;
        let env = Env {
            runtime: &self.runtime,
            events: &self.events_tx,
            store: &self.session_store,
            turn_id: self.turn_sequence,
        };
        let chat = match background {
            Some(index) => &mut self.background[index],
            None => &mut self.chat,
        };
        let result = chat.start(text, &env);
        if result.is_ok() {
            self.notice = None;
        }
        self.report(result);
        self.refresh_sessions();
    }

    fn poll_turns(&mut self, ctx: &egui::Context) {
        // Checked before draining: a task that ended by now has already sent
        // its event, so one that is still pending afterwards crashed.
        let ended: Vec<u64> = std::iter::once(&self.chat)
            .chain(&self.background)
            .filter(|chat| chat.died())
            .filter_map(|chat| chat.turn.as_ref().map(|turn| turn.id))
            .collect();
        while let Ok(event) = self.events_rx.try_recv() {
            self.finish_turn(ctx, event.turn_id, event.outcome);
        }
        for turn_id in ended {
            let crash = Err("The agent stopped unexpectedly.".to_string());
            self.finish_turn(ctx, turn_id, chat::TurnOutcome::Reply(crash));
        }
    }

    fn finish_turn(&mut self, ctx: &egui::Context, turn_id: u64, outcome: chat::TurnOutcome) {
        let owns = |chat: &Chat| chat.turn.as_ref().is_some_and(|turn| turn.id == turn_id);
        // No owner means the turn was stopped; its result is stale.
        let background = if owns(&self.chat) {
            None
        } else if let Some(index) = self.background.iter().position(owns) {
            Some(index)
        } else {
            return;
        };
        let chat = match background {
            Some(index) => &mut self.background[index],
            None => &mut self.chat,
        };
        let result = chat.finish(outcome, &self.session_store);
        let (id, failure, notice) = (chat.id.clone(), chat.error.clone(), chat.notice.clone());
        let next = if failure.is_none() && result.is_ok() && !chat.queue.is_empty() {
            Some(chat.queue.remove(0))
        } else {
            None
        };
        self.report(result);
        if let Some(notice) = notice {
            self.say(notice);
        }
        self.refresh_sessions();
        if background.is_none() {
            self.refresh_project();
        }
        if !ctx.input(|i| i.focused) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
        if let Some(text) = next {
            return self.send(background, text);
        }
        if let Some(index) = background {
            // Everything worth keeping is saved; the sidebar reopens it.
            self.background.remove(index);
            if let Some(error) = failure {
                let title = self.title(&id).unwrap_or("A chat").to_string();
                self.say(format!("{title}: {error}"));
            }
            self.unread.insert(id);
        }
    }

    fn stop_turn(&mut self) {
        let result = self.chat.stop(&self.session_store);
        self.report(result);
        // Queued messages wait in the composer instead of sending themselves.
        let mut waiting = std::mem::take(&mut self.chat.queue);
        if !waiting.is_empty() {
            if !self.chat.input.trim().is_empty() {
                waiting.push(std::mem::take(&mut self.chat.input));
            }
            self.chat.input = waiting.join("\n\n");
            self.cursor_to_end = true;
        }
        self.focus_composer = true;
        self.refresh_project();
    }

    /// Pick up after a failed turn: go on if work was done, else ask again.
    fn try_again(&mut self) {
        if let Some(text) = self.chat.retry_text() {
            self.send(None, text);
        }
    }

    /// Put a sent message back in the composer and drop what followed it.
    fn edit_message(&mut self, index: usize) {
        if self.chat.busy() || index >= self.chat.transcript.len() {
            return;
        }
        let text = workflow::typed_text(&self.chat.transcript[index].content).to_string();
        self.chat.transcript.truncate(index);
        self.chat.input = text;
        self.chat.error = None;
        self.chat.context_tokens = 0;
        self.focus_composer = true;
        self.cursor_to_end = true;
    }

    // ---- Slash commands ----

    /// Run a built-in command. False when `text` is an ordinary message.
    fn run_command(&mut self, text: &str) -> bool {
        let Some(rest) = text.strip_prefix('/') else {
            return false;
        };
        let (name, argument) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let argument = argument.trim();
        if !COMMANDS.iter().any(|(known, _, _)| *known == name) {
            return false;
        }
        if self.chat.busy()
            && matches!(
                name,
                "compact" | "undo" | "revert" | "rewind" | "mcp" | "plugin" | "plan"
            )
        {
            self.say("Stop the running reply first.");
            return true;
        }
        match name {
            "new" => self.start_new_session(),
            "plan" => {
                if !self.chat.coding {
                    self.say("Plan mode works in Code mode.");
                } else {
                    self.chat.set_mode(PermissionMode::Plan);
                    if !argument.is_empty() {
                        self.send(None, argument.to_string());
                    }
                }
            }
            "compact" => self.compact(),
            "undo" => match self.last_user_message() {
                Some(index) => {
                    self.edit_message(index);
                    let result = self.chat.save(&self.session_store);
                    self.report(result);
                }
                None => self.say("Nothing to undo."),
            },
            "revert" => self.revert_file(),
            "plugin" => {
                let done = self.chat.plugin_command(argument);
                let text = done.unwrap_or_else(|error| error);
                self.commands = workflow::custom_commands(
                    self.chat.project(),
                    Path::new(&crate::compose::default_config_dir()),
                );
                self.say(text.replace("**", "").replace('`', ""));
            }
            "local" => self.local_command(argument),
            "mcp" => {
                let text = self.chat.mcp_command(argument);
                self.say(text.replace("**", "").replace('`', ""));
            }
            "rewind" => {
                let result = self.chat.rewind();
                self.say(&result);
                self.refresh_project();
            }
            "changes" => {
                self.changes_open = self.chat.project().is_some();
                self.refresh_project();
            }
            "remember" => self.remember(argument),
            "export" => self.export(),
            "rename" => {
                let title = self.title(&self.chat.id).unwrap_or_default().to_string();
                self.sidebar_open = true;
                self.renaming = Some((self.chat.id.clone(), title));
            }
            "theme" => self.toggle_theme(),
            "settings" => self.open_settings(),
            _ => return false,
        }
        true
    }

    fn last_user_message(&self) -> Option<usize> {
        self.chat
            .transcript
            .iter()
            .rposition(|message| message.role == Role::User)
    }

    fn compact(&mut self) {
        if self.chat.is_empty() {
            return self.say("Nothing to compact yet.");
        }
        self.turn_sequence += 1;
        let env = Env {
            runtime: &self.runtime,
            events: &self.events_tx,
            store: &self.session_store,
            turn_id: self.turn_sequence,
        };
        let result = self.chat.compact(&env);
        self.report(result);
    }

    fn revert_file(&mut self) {
        let undone = self
            .chat
            .project()
            .and_then(harxes_infra_fs::undo_last)
            .unwrap_or_else(|| "No agent file change to undo".into());
        self.say(format!("{undone}."));
        self.refresh_project();
    }

    fn remember(&mut self, note: &str) {
        if note.is_empty() {
            return self.say("Write the note after /remember.");
        }
        match self.chat.context_store().remember_workspace(note) {
            Ok(()) => self.say("Saved. Later chats in this project will know it."),
            Err(error) => self.say(format!("Could not save the note: {error}")),
        }
    }

    fn export(&mut self) {
        let title = self.title(&self.chat.id).unwrap_or("Chat").to_string();
        let file_name: String = title
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect();
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(format!("{}.md", file_name.trim_matches('-')))
            .save_file()
        else {
            return;
        };
        let text = workflow::export_markdown(&title, &self.chat.model, &self.chat.transcript);
        match std::fs::write(&path, text) {
            Ok(()) => self.say(format!("Saved to {}", path.display())),
            Err(error) => self.say(format!("Could not export: {error}")),
        }
    }

    fn toggle_theme(&mut self) {
        self.dark = !self.dark;
        let name = if self.dark { "dark" } else { "light" };
        self.update_config(|config| config.desktop_theme = Some(name.into()));
    }

    // ---- Picker ----

    fn update_picker(&mut self) {
        if self.picker.input.as_deref() == Some(self.chat.input.as_str()) {
            return;
        }
        let input = self.chat.input.clone();
        let items = if let Some(needle) = workflow::mention_token(&input) {
            let files = self.files.as_ref().map_or(&[][..], |(_, files)| files);
            workflow::match_files(files, needle, 8)
                .into_iter()
                .map(Suggestion::File)
                .collect()
        } else {
            match input.strip_prefix('/') {
                Some(name) if !name.contains(char::is_whitespace) => {
                    command_suggestions(name, &self.commands)
                }
                _ => Vec::new(),
            }
        };
        self.picker = Picker {
            items,
            selected: 0,
            input: Some(input),
            dismissed: false,
        };
    }

    fn picker_open(&self) -> bool {
        !self.picker.dismissed && !self.picker.items.is_empty()
    }

    fn accept_suggestion(&mut self, index: usize) {
        let Some(item) = self.picker.items.get(index).cloned() else {
            return;
        };
        match item {
            Suggestion::File(path) => {
                if let Some(at) = self.chat.input.rfind('@') {
                    self.chat.input.truncate(at);
                }
                self.chat.input.push_str(&format!("@{path} "));
            }
            Suggestion::Command(name, _, true) => self.chat.input = format!("/{name} "),
            Suggestion::Command(name, _, false) => {
                self.chat.input = format!("/{name}");
                self.pending_send = true;
            }
        }
        self.focus_composer = true;
        self.cursor_to_end = true;
    }

    /// Keys that must be read before the text field sees them.
    fn handle_picker_keys(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        let pressed = |modifiers, key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        if !self.settings_open && self.chat.coding && pressed(Modifiers::SHIFT, Key::Tab) {
            ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            self.chat.set_mode(self.chat.mode.next());
            self.focus_composer = true;
        }
        if !self.picker_open() {
            return;
        }
        let count = self.picker.items.len();
        if pressed(Modifiers::NONE, Key::ArrowDown) {
            self.picker.selected = (self.picker.selected + 1) % count;
        }
        if pressed(Modifiers::NONE, Key::ArrowUp) {
            self.picker.selected = (self.picker.selected + count - 1) % count;
        }
        if pressed(Modifiers::NONE, Key::Escape) {
            self.picker.dismissed = true;
        }
        let tab = pressed(Modifiers::NONE, Key::Tab);
        if tab {
            ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
        }
        if tab || pressed(Modifiers::NONE, Key::Enter) {
            self.accept_suggestion(self.picker.selected);
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let command = |key| ctx.input(|i| i.modifiers.command && i.key_pressed(key));
        let enter = command(egui::Key::Enter);
        let submit = std::mem::take(&mut self.pending_send) || enter;
        if self.settings_open || self.renaming.is_some() {
            return;
        }
        if enter && self.chat.input.trim().is_empty() {
            if let Some(engine) = &self.chat.engine {
                engine.gate.resolve(true);
            }
        } else if submit {
            self.submit();
        }
        if self.chat.busy() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.stop_turn();
        }
        if command(egui::Key::K) || command(egui::Key::N) {
            self.start_new_session();
        }
        if command(egui::Key::B) {
            self.sidebar_open = !self.sidebar_open;
        }
        if command(egui::Key::D) && self.chat.project().is_some() {
            self.changes_open = !self.changes_open;
        }
    }
}

fn command_suggestions(typed: &str, custom: &[(String, String)]) -> Vec<Suggestion> {
    let typed = typed.to_lowercase();
    let builtin = COMMANDS
        .iter()
        .map(|(name, about, text)| Suggestion::Command(name.to_string(), about.to_string(), *text));
    let custom = custom.iter().map(|(name, body)| {
        let about = body.lines().find(|line| !line.trim().is_empty());
        Suggestion::Command(
            name.clone(),
            about
                .unwrap_or_default()
                .trim_start_matches('#')
                .trim()
                .into(),
            body.contains("$ARGUMENTS"),
        )
    });
    builtin
        .chain(custom)
        .filter(|item| matches!(item, Suggestion::Command(name, _, _) if name.to_lowercase().starts_with(&typed)))
        .collect()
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
        // Stopping saves partial work and wakes any thread waiting on an
        // approval, which would otherwise keep the process from quitting.
        for chat in self.background.iter_mut().chain([&mut self.chat]) {
            let _ = chat.stop(&self.session_store);
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_sign_in(ctx);
        self.poll_background();
        self.poll_turns(ctx);
        theme::set_dark(self.dark);
        theme::apply(ctx);
        self.receive_images(ctx);
        self.update_picker();
        self.handle_picker_keys(ctx);

        self.render_sidebar(ctx);
        self.render_header(ctx);
        self.render_changes(ctx);
        self.render_composer(ctx);
        self.render_messages(ctx);
        self.render_settings(ctx);
        self.render_notice(ctx);
        self.handle_shortcuts(ctx);
        ctx.request_repaint_after(Duration::from_millis(100));
    }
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
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            Ok(Box::new(DesktopApp::new(runtime)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_picker_lists_built_in_and_custom_commands() {
        let custom = [(
            "review".to_string(),
            "# Review the diff\n$ARGUMENTS".to_string(),
        )];
        assert_eq!(
            command_suggestions("rev", &custom),
            [
                Suggestion::Command(
                    "revert".into(),
                    "Undo the agent's last file change".into(),
                    false
                ),
                Suggestion::Command("review".into(), "Review the diff".into(), true),
            ]
        );
        assert!(command_suggestions("zzz", &custom).is_empty());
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
}
