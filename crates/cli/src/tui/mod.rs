//! Full-screen terminal UI: state, keys and commands. Drawing is in `draw`.

mod draw;
mod editor;
mod login;
mod render;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    KeyboardEnhancementFlags, MouseButton, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::{execute, terminal};
use harxes_core_domain::domain::value_objects::{Message, Role};
use harxes_core_domain::ports::{ConfigStorePort, SessionRecord, SessionStorePort};
use harxes_infra_session::{JsonConfigStore, JsonSessionStore};
use ratatui::text::Line;

use crate::chat::{self, Chat, Env, TurnEvent, TurnOutcome};
use crate::compose::{self, PermissionMode, RequestKind};
use crate::copilot::{self, LoginUpdate};
use crate::workflow::{self, FileChange};
use editor::Editor;
use login::{BrowserLogin, Prompt};
use render::{Palette, View};

/// Slash commands: name, what it does, whether it takes text.
const COMMANDS: [(&str, &str, bool); 28] = [
    ("new", "Start a new chat", false),
    ("resume", "Open an earlier chat", false),
    ("rename", "Name this chat", true),
    ("model", "Choose the model", false),
    ("effort", "How hard the model thinks, as /effort high", true),
    ("provider", "Choose where the models come from", false),
    ("login", "Sign in, or enter a key", false),
    ("logout", "Disconnect the current provider", false),
    ("permissions", "Choose what needs your approval", false),
    ("plan", "Plan first: explore without editing", true),
    ("compact", "Summarize this chat to free up context", false),
    ("diff", "Show uncommitted changes", false),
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
    ("undo", "Take back your last message", false),
    ("retry", "Try again after a failed reply", false),
    (
        "remember",
        "Save a note for later chats in this project",
        true,
    ),
    ("copy", "Copy the last reply", false),
    ("export", "Save this chat as Markdown", true),
    ("cost", "Tokens and cost of this chat", false),
    ("budget", "Cap the cost of this chat in USD", true),
    ("theme", "Switch between dark and light", false),
    ("clear", "Same as /new", false),
    ("help", "Keys and commands", false),
    ("exit", "Quit", false),
];

const HELP: &str = "\
| Key | Does |
|---|---|
| Enter | Send. While a reply is running, send next |
| Shift+Enter, Alt+Enter, Ctrl+J | New line |
| Esc | Stop the running reply |
| Shift+Tab | Switch between asking, accepting edits and planning |
| Ctrl+V | Attach the image on the clipboard; dropping a file works too |
| Ctrl+O | Show or hide full tool output |
| PageUp, PageDown, wheel | Scroll |
| Drag | Select and copy |
| Up, Down | Earlier messages |
| Ctrl+C | Clear the message, stop the reply, or quit |

Type `/` for commands and `@` to attach a file or folder.";

/// Keys typed this soon after a request appears go to the message box, so
/// someone in the middle of typing cannot approve it by accident.
const APPROVAL_DELAY: Duration = Duration::from_millis(700);

/// Results of slow work done off the UI thread.
enum Background {
    Models(String, Result<Vec<(String, String)>, String>),
    Files(Vec<String>),
    Changes(Option<Vec<FileChange>>),
    Login(LoginUpdate),
    Browser(BrowserLogin),
    Local(Result<crate::local::Done, String>),
    LocalProgress(u64),
}

/// A command's output, drawn after the message it followed.
struct Note {
    after: usize,
    lines: Vec<NoteLine>,
}

enum NoteLine {
    Text(String),
    Error(String),
    Markdown(String),
    Diff(String),
}

#[derive(Clone, Copy, PartialEq)]
enum MenuKind {
    Model,
    Provider,
    Login,
    Session,
    Permissions,
}

struct MenuItem {
    label: String,
    detail: String,
    value: String,
}

/// A list to choose from, shown in place of the message box.
struct Menu {
    kind: MenuKind,
    items: Vec<MenuItem>,
    filter: String,
    selected: usize,
    loading: bool,
}

impl Menu {
    fn matches(&self) -> Vec<&MenuItem> {
        let filter = self.filter.to_lowercase();
        self.items
            .iter()
            .filter(|item| {
                item.label.to_lowercase().contains(&filter)
                    || item.value.to_lowercase().contains(&filter)
            })
            .collect()
    }
}

#[derive(Clone, PartialEq, Debug)]
enum Suggestion {
    /// Name, description, takes text.
    Command(String, String, bool),
    File(String),
}

/// A request for approval, as shown.
struct Approval {
    description: String,
    kind: RequestKind,
    word: Option<String>,
    selected: usize,
    scroll: usize,
    ready_at: Instant,
}

impl Approval {
    fn options(&self) -> Vec<String> {
        let mut options = vec!["Yes".to_string()];
        match (self.kind, &self.word) {
            (RequestKind::Edit, _) => {
                options.push("Yes, and accept all edits in this chat".into());
            }
            (RequestKind::Command, Some(word)) => {
                let subject = crate::steps::allow_subject(word);
                options.push(format!("Yes, and never ask again for {subject}"));
            }
            _ => {}
        }
        options.push("No".into());
        options
    }
}

struct App {
    runtime: tokio::runtime::Runtime,
    chat: Chat,
    config_store: JsonConfigStore,
    store: JsonSessionStore,
    events_tx: mpsc::Sender<TurnEvent>,
    events_rx: mpsc::Receiver<TurnEvent>,
    background_tx: mpsc::Sender<Background>,
    background_rx: mpsc::Receiver<Background>,
    turn_sequence: u64,
    editor: Editor,
    commands: Vec<(String, String)>,
    files: Vec<String>,
    suggestions: Vec<Suggestion>,
    suggestion: usize,
    /// Text before the cursor when the picker was closed with Esc.
    dismissed: Option<String>,
    models: Option<(String, Vec<(String, String)>)>,
    menu: Option<Menu>,
    approval: Option<Approval>,
    notes: Vec<Note>,
    /// Short message in the footer, until the time given.
    toast: Option<(String, Instant)>,
    title: Option<String>,
    budget: Option<f64>,
    branch: Option<String>,
    detail: bool,
    palette: Palette,
    /// First visible row, or None to follow the end.
    top: Option<usize>,
    /// Rows of conversation and of the window showing it, from the last draw.
    content_rows: usize,
    view_rows: usize,
    /// Bumped when finished messages change, to redraw them.
    revision: u64,
    cache: draw::Cache,
    /// A GitHub sign-in waiting for the user.
    login: Option<tokio::task::AbortHandle>,
    /// A key or address being asked for.
    prompt: Option<Prompt>,
    selection: Option<((u16, u16), (u16, u16))>,
    selected_text: String,
    focused: bool,
    truecolor: bool,
    quit: bool,
}

pub struct Options {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub budget: Option<f64>,
    pub resume: Resume,
}

pub enum Resume {
    No,
    Pick,
    Latest,
    Id(String),
}

/// Run the terminal UI until the user quits.
pub fn run(options: Options) -> Result<(), String> {
    crate::ui::tui_mode(true);
    let mut app = App::new(options)?;
    let mut terminal = start_terminal()?;
    let result = app.main_loop(&mut terminal);
    // Saves partial work, and frees a thread waiting for an approval.
    let saved = app.chat.stop(&app.store);
    stop_terminal();
    result.map_err(|error| format!("terminal error: {error}"))?;
    if !app.chat.is_empty() {
        let program = std::env::args()
            .next()
            .and_then(|path| Some(Path::new(&path).file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "harxes-cli".into());
        println!("Resume this chat: {program} --resume {}", app.chat.id);
    }
    // A provider still starting up must not hold the shell prompt.
    let App { runtime, chat, .. } = app;
    drop(chat);
    runtime.shutdown_timeout(Duration::from_secs(1));
    saved
}

fn start_terminal() -> Result<ratatui::DefaultTerminal, String> {
    // Restore mouse and paste modes too when a panic ends the program.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_modes();
        hook(info);
    }));
    let terminal =
        ratatui::try_init().map_err(|error| format!("cannot start terminal: {error}"))?;
    let mut out = std::io::stdout();
    let _ = execute!(
        out,
        EnableMouseCapture,
        EnableBracketedPaste,
        EnableFocusChange
    );
    if terminal::supports_keyboard_enhancement().unwrap_or(false) {
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
        let _ = execute!(out, PushKeyboardEnhancementFlags(flags));
    }
    Ok(terminal)
}

fn restore_modes() {
    let _ = execute!(
        std::io::stdout(),
        PopKeyboardEnhancementFlags,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture
    );
}

fn stop_terminal() {
    restore_modes();
    ratatui::restore();
}

impl App {
    fn new(options: Options) -> Result<Self, String> {
        let runtime = tokio::runtime::Runtime::new().map_err(|error| error.to_string())?;
        let config_dir = compose::default_config_dir();
        let config_store = JsonConfigStore::new(&config_dir);
        let config = config_store.load();
        let workspace = std::env::current_dir().map_err(|error| error.to_string())?;
        let mut chat = Chat::new();
        chat.coding = true;
        chat.workspace = Some(workspace);
        chat.base_url = options.base_url;
        chat.provider_id = options
            .provider
            .or_else(|| config.active_provider.clone())
            .unwrap_or_else(compose::default_provider_id);
        chat.model = options
            .model
            .or_else(|| {
                let same = config.active_provider.as_deref() == Some(chat.provider_id.as_str());
                config.active_model.clone().filter(|_| same)
            })
            .unwrap_or_default();
        let (events_tx, events_rx) = mpsc::channel();
        let (background_tx, background_rx) = mpsc::channel();
        let truecolor =
            std::env::var("COLORTERM").is_ok_and(|value| value == "truecolor" || value == "24bit");
        let mut app = Self {
            runtime,
            chat,
            store: JsonSessionStore::new(&config_dir),
            config_store,
            events_tx,
            events_rx,
            background_tx,
            background_rx,
            turn_sequence: 0,
            editor: Editor::default(),
            commands: Vec::new(),
            files: Vec::new(),
            suggestions: Vec::new(),
            suggestion: 0,
            dismissed: None,
            models: None,
            menu: None,
            approval: None,
            notes: Vec::new(),
            toast: None,
            title: None,
            budget: options.budget,
            branch: None,
            detail: false,
            palette: Palette::new(config.terminal_theme.as_deref() != Some("light")),
            top: None,
            content_rows: 0,
            view_rows: 0,
            revision: 0,
            cache: draw::Cache::default(),
            login: None,
            prompt: None,
            selection: None,
            selected_text: String::new(),
            focused: true,
            truecolor,
            quit: false,
        };
        app.commands = workflow::custom_commands(app.chat.project(), Path::new(&config_dir));
        app.connect();
        app.refresh_project();
        match options.resume {
            Resume::No => {}
            Resume::Pick => app.open_sessions(),
            Resume::Latest => match app.store.list().first().cloned() {
                Some(id) => app.open_session(&id),
                None => app.say("There is no earlier chat to continue."),
            },
            Resume::Id(id) => app.open_session(&id),
        }
        Ok(app)
    }

    fn main_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> std::io::Result<()> {
        let mut shown_title = None;
        while !self.quit {
            self.poll_background();
            self.poll_turn();
            self.poll_approval();
            if shown_title != self.title {
                shown_title = self.title.clone();
                let title = shown_title.as_deref().unwrap_or("Harxes");
                let _ = execute!(
                    std::io::stdout(),
                    terminal::SetTitle(render::clean(title).replace('\n', " "))
                );
            }
            terminal.draw(|frame| self.draw(frame))?;
            // Everything already typed is handled before the next draw, so
            // fast input and paste do not lag.
            let mut wait = Duration::from_millis(if self.chat.busy() { 80 } else { 200 });
            while !self.quit && event::poll(wait)? {
                self.handle(event::read()?);
                wait = Duration::ZERO;
            }
        }
        Ok(())
    }

    // ---- Messages to the user ----

    fn note(&mut self, line: NoteLine) {
        self.notes.push(Note {
            after: self.chat.transcript.len(),
            lines: vec![line],
        });
        self.revision += 1;
        self.top = None;
    }

    fn say(&mut self, text: impl Into<String>) {
        self.note(NoteLine::Text(text.into()));
    }

    fn report(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            self.note(NoteLine::Error(error));
        }
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now() + Duration::from_secs(3)));
    }

    // ---- Agent ----

    fn connect(&mut self) {
        let result = self
            .chat
            .connect()
            .map_err(|error| format!("{error}. Type /provider to connect."));
        self.report(result);
        self.load_models();
    }

    /// Fetch the model list. For Copilot this also starts its runtime, which
    /// takes seconds, before the first message needs it.
    fn load_models(&mut self) {
        let Some(engine) = &self.chat.engine else {
            return;
        };
        let (agent, results) = (engine.agent.clone(), self.background_tx.clone());
        let provider = self.chat.provider_id.clone();
        self.runtime.spawn(async move {
            let models = agent.models().await;
            let _ = results.send(Background::Models(provider, models));
        });
    }

    fn refresh_project(&mut self) {
        let Some(root) = self.chat.project().map(Path::to_path_buf) else {
            return;
        };
        self.branch = git_branch(&root);
        let results = self.background_tx.clone();
        self.runtime.spawn_blocking(move || {
            let _ = results.send(Background::Files(workflow::workspace_files(&root)));
        });
    }

    fn poll_background(&mut self) {
        while let Ok(result) = self.background_rx.try_recv() {
            match result {
                Background::Files(files) => self.files = files,
                Background::Models(provider, _) if provider != self.chat.provider_id => {}
                Background::Models(provider, Ok(models)) => {
                    // LiteLLM has no default model: its proxy names them.
                    if let (true, Some((first, _))) = (self.chat.model.is_empty(), models.first()) {
                        self.set_model(&first.clone());
                    }
                    self.models = Some((provider, models));
                    self.fill_model_menu();
                }
                Background::Models(_, Err(error)) => {
                    if self.chat.model.is_empty() {
                        self.report(Err(format!(
                            "Could not list the models: {error}. Type /login to connect again, \
                             or /model NAME."
                        )));
                    }
                    if error.contains(copilot::NOT_SIGNED_IN) {
                        self.say(
                            "You are not signed in to GitHub Copilot. Type /login to sign in.",
                        );
                    }
                    let waiting = |menu: &Menu| menu.kind == MenuKind::Model && menu.loading;
                    if self.menu.as_ref().is_some_and(waiting) {
                        self.menu = None;
                        self.note(NoteLine::Error(error));
                    }
                }
                Background::Changes(changes) => self.show_changes(changes),
                Background::Login(update) => self.login_update(update),
                Background::Browser(update) => self.browser_update(update),
                Background::LocalProgress(percent) => {
                    self.toast(format!("Downloading: {percent}%"));
                }
                Background::Local(done) => self.local_done(done),
            }
        }
    }

    fn show_changes(&mut self, changes: Option<Vec<FileChange>>) {
        let Some(changes) = changes else {
            return self
                .say("This folder is not a git repository, so there is nothing to compare.");
        };
        if changes.is_empty() {
            return self.say("No uncommitted changes.");
        }
        let mut lines = Vec::new();
        for change in changes {
            let FileChange {
                path,
                added,
                removed,
                diff,
            } = change;
            lines.push(NoteLine::Text(format!("{path}  +{added} −{removed}")));
            lines.push(NoteLine::Diff(diff));
        }
        self.notes.push(Note {
            after: self.chat.transcript.len(),
            lines,
        });
        self.revision += 1;
        self.top = None;
    }

    fn poll_turn(&mut self) {
        // Checked before draining: a task that ended by now has already sent
        // its event, so one that is still pending afterwards crashed.
        let died = self.chat.died();
        let mut finished = None;
        while let Ok(event) = self.events_rx.try_recv() {
            // Any other id is a turn that was stopped.
            if self.turn_id() == Some(event.turn_id) {
                finished = Some(event.outcome);
            }
        }
        if finished.is_none() && died {
            let crash = "The agent stopped unexpectedly.".to_string();
            finished = Some(TurnOutcome::Reply(Err(crash)));
        }
        let Some(outcome) = finished else {
            return;
        };
        let compacted = matches!(outcome, TurnOutcome::Compacted(Ok(_)));
        let result = self.chat.finish(outcome, &self.store);
        self.revision += 1;
        let ok = result.is_ok() && self.chat.error.is_none();
        self.report(result);
        if compacted {
            self.notes.clear();
        } else if ok {
            log_turn(&self.chat);
        }
        if let Some(notice) = self.chat.notice.take() {
            self.say(notice);
        }
        self.refresh_project();
        if ok && !self.chat.queue.is_empty() {
            let next = self.chat.queue.remove(0);
            self.send(next);
        } else {
            self.call_attention();
        }
    }

    fn turn_id(&self) -> Option<u64> {
        self.chat.turn.as_ref().map(|turn| turn.id)
    }

    /// Ring the terminal bell when the user is looking elsewhere.
    fn call_attention(&self) {
        if !self.focused {
            use std::io::Write;
            let mut out = std::io::stdout();
            let _ = out.write_all(b"\x07").and_then(|()| out.flush());
        }
    }

    fn poll_approval(&mut self) {
        let Some(engine) = &self.chat.engine else {
            self.approval = None;
            return;
        };
        let gate = &engine.gate;
        let (Some(description), Some(kind)) = (gate.has_pending(), gate.pending_kind()) else {
            self.approval = None;
            return;
        };
        if self
            .approval
            .as_ref()
            .is_some_and(|shown| shown.description == description)
        {
            return;
        }
        self.approval = Some(Approval {
            word: gate.pending_command_word(),
            description,
            kind,
            selected: 0,
            scroll: 0,
            ready_at: Instant::now() + APPROVAL_DELAY,
        });
        self.top = None;
        self.call_attention();
    }

    fn answer_approval(&mut self, choice: usize) {
        let Some(approval) = self.approval.take() else {
            return;
        };
        let Some(engine) = &self.chat.engine else {
            return;
        };
        let gate = engine.gate.clone();
        // The request on screen must still be the one being answered.
        if gate.has_pending().as_deref() != Some(approval.description.as_str()) {
            return;
        }
        let last = approval.options().len() - 1;
        if choice == last {
            gate.resolve(false);
        } else if choice == 0 {
            gate.resolve(true);
        } else if approval.kind == RequestKind::Edit {
            self.chat.set_mode(PermissionMode::AcceptEdits);
        } else if let Some(word) = approval.word {
            if let Ok(mut allowed) = engine.decider.allowed_commands.lock() {
                allowed.insert(word.clone());
            }
            gate.resolve(true);
            let mut config = self.config_store.load();
            if !config.allowed_commands.contains(&word) {
                config.allowed_commands.push(word);
                self.save_config(config);
            }
        }
    }

    fn save_config(&mut self, config: harxes_core_domain::ports::HarxesConfig) {
        if let Err(error) = self.config_store.save(&config) {
            self.report(Err(format!("Could not save settings: {error}")));
        }
    }

    fn local_command(&mut self, argument: &str) {
        let (argument, results) = (argument.to_string(), self.background_tx.clone());
        self.runtime.spawn(async move {
            let tell = |percent| {
                let _ = results.send(Background::LocalProgress(percent));
            };
            let done = crate::local::command(&argument, tell).await;
            let _ = results.send(Background::Local(done));
        });
    }

    fn local_done(&mut self, done: Result<crate::local::Done, String>) {
        let done = match done {
            Ok(done) => done,
            Err(error) => return self.report(Err(error)),
        };
        let mut text = done.text;
        if done.waits {
            text.push_str("\n\nType `/local yes` to download.");
        }
        self.note(NoteLine::Markdown(text));
        if let Some(model) = done.model.filter(|_| !self.chat.busy()) {
            self.set_provider("local");
            self.set_model(&model);
        }
    }

    fn remember_model(&mut self) {
        let mut config = self.config_store.load();
        config.active_provider = Some(self.chat.provider_id.clone());
        config.active_model = Some(self.chat.model.clone());
        self.save_config(config);
    }

    // ---- Turns ----

    fn submit(&mut self) {
        let text = self.editor.take().trim().to_string();
        self.update_suggestions();
        if text.is_empty() {
            return;
        }
        self.editor.remember(&text);
        self.top = None;
        if self.run_command(&text) {
            return;
        }
        if self.chat.busy() {
            self.chat.queue.push(text);
        } else {
            self.send(text);
        }
    }

    fn send(&mut self, text: String) {
        if let (Some(cap), Some(engine)) = (self.budget, &mut self.chat.engine) {
            let spent: f64 = self
                .chat
                .usage
                .iter()
                .map(harxes_core_domain::ports::TurnUsage::cost_usd)
                .sum();
            if spent >= cap {
                self.editor.set(&text);
                return self.say(format!(
                    "The ${cap:.2} budget is spent. Raise it with /budget, or use /budget off."
                ));
            }
            engine.limits.budget.max_cost_usd = Some(cap - spent);
        }
        self.turn_sequence += 1;
        if self.title.is_none() {
            self.title = Some(workflow::title_from_message(&text));
        }
        let env = Env {
            runtime: &self.runtime,
            events: &self.events_tx,
            store: &self.store,
            turn_id: self.turn_sequence,
        };
        let result = self.chat.start(text, &env);
        if result.is_err() {
            let text = std::mem::take(&mut self.chat.input);
            self.editor.set(&text);
        }
        self.revision += 1;
        self.top = None;
        self.report(result);
    }

    fn stop(&mut self) {
        let result = self.chat.stop(&self.store);
        self.revision += 1;
        self.report(result);
        self.say("Stopped. Tell Harxes what to do instead.");
        // Queued messages wait in the box instead of sending themselves.
        let mut waiting = std::mem::take(&mut self.chat.queue);
        if !waiting.is_empty() {
            if !self.editor.is_empty() {
                waiting.push(self.editor.take());
            }
            self.editor.set(&waiting.join("\n\n"));
        }
        self.refresh_project();
    }

    // ---- Commands ----

    /// Run a built-in command. False when `text` should go to the agent.
    fn run_command(&mut self, text: &str) -> bool {
        let Some(rest) = text.strip_prefix('/') else {
            return false;
        };
        let (name, argument) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let argument = argument.trim();
        let name = match name {
            "sessions" => "resume",
            "changes" => "diff",
            "quit" => "exit",
            name => name,
        };
        if !COMMANDS.iter().any(|(known, _, _)| *known == name) {
            let custom = self.commands.iter().any(|(known, _)| known == name);
            // Paths such as /tmp/x are ordinary text.
            if custom || name.contains('/') {
                return false;
            }
            self.say(format!("Unknown command /{name}. Type / to see them all."));
            return true;
        }
        let changes_chat = matches!(
            name,
            "new"
                | "clear"
                | "resume"
                | "provider"
                | "login"
                | "logout"
                | "effort"
                | "plan"
                | "compact"
                | "revert"
                | "rewind"
                | "mcp"
                | "plugin"
                | "undo"
                | "retry"
        );
        if self.chat.busy() && changes_chat {
            self.say("Stop the running reply first (Esc).");
            return true;
        }
        match name {
            "new" | "clear" => {
                self.chat.load(chat::new_session_id(), None);
                self.after_switch();
            }
            "resume" if argument.is_empty() => self.open_sessions(),
            "resume" => self.open_session(argument),
            "rename" => self.rename(argument),
            "model" if argument.is_empty() => self.open_models(),
            "model" => self.set_model(argument),
            "provider" if argument.is_empty() => self.open_providers(MenuKind::Provider),
            "provider" => self.set_provider(argument),
            "login" if argument.is_empty() => self.open_providers(MenuKind::Login),
            "login" => self.connect_provider(argument),
            "logout" => self.logout(),
            "effort" => self.set_effort(argument),
            "permissions" => self.open_permissions(),
            "plan" => {
                self.chat.set_mode(PermissionMode::Plan);
                if !argument.is_empty() {
                    self.send(argument.to_string());
                }
            }
            "compact" => self.compact(),
            "diff" => {
                if let Some(root) = self.chat.project().map(Path::to_path_buf) {
                    let results = self.background_tx.clone();
                    self.runtime.spawn_blocking(move || {
                        let _ = results.send(Background::Changes(workflow::git_changes(&root)));
                    });
                }
            }
            "revert" => {
                let undone = self
                    .chat
                    .project()
                    .and_then(harxes_infra_fs::undo_last)
                    .unwrap_or_else(|| "No agent file change to undo".into());
                self.say(format!("{undone}."));
            }
            "plugin" => {
                let done = self.chat.plugin_command(argument);
                let text = done.unwrap_or_else(|error| error);
                self.commands = workflow::custom_commands(
                    self.chat.project(),
                    Path::new(&crate::compose::default_config_dir()),
                );
                self.note(NoteLine::Markdown(text));
            }
            "local" => self.local_command(argument),
            "mcp" => {
                let text = self.chat.mcp_command(argument);
                self.note(NoteLine::Markdown(text));
            }
            "rewind" => {
                let result = self.chat.rewind();
                self.say(result);
            }
            "undo" => self.undo(),
            "retry" => match self.chat.retry_text() {
                Some(text) => self.send(text),
                None => self.say("Nothing to try again."),
            },
            "remember" if argument.is_empty() => self.say("Write the note after /remember."),
            "remember" => match self.chat.context_store().remember_workspace(argument) {
                Ok(()) => self.say("Saved. Later chats in this project will know it."),
                Err(error) => self.report(Err(format!("Could not save the note: {error}"))),
            },
            "copy" => self.copy_reply(),
            "export" => self.export(argument),
            "cost" => self.show_cost(),
            "budget" => self.set_budget(argument),
            "theme" => {
                self.palette = Palette::new(!self.palette.dark);
                let mut config = self.config_store.load();
                let name = if self.palette.dark { "dark" } else { "light" };
                config.terminal_theme = Some(name.into());
                self.save_config(config);
            }
            "help" => {
                let mut help = format!("{HELP}\n\n| Command | Does |\n|---|---|\n");
                for (name, about, _) in COMMANDS {
                    help.push_str(&format!("| /{name} | {about} |\n"));
                }
                self.note(NoteLine::Markdown(help));
            }
            "exit" => self.quit = true,
            _ => return false,
        }
        true
    }

    fn after_switch(&mut self) {
        self.notes.clear();
        self.title = None;
        self.revision += 1;
        self.top = None;
        self.editor.set("");
    }

    fn open_session(&mut self, id: &str) {
        let Some(record) = self.store.load(id) else {
            return self.say(format!("There is no saved chat {id}."));
        };
        let title = workflow::session_title(&record);
        for message in record.transcript.iter().filter(|m| m.role == Role::User) {
            self.editor.remember(workflow::typed_text(&message.content));
        }
        self.chat.load(id.to_string(), Some(record));
        self.after_switch();
        self.title = Some(title);
    }

    fn rename(&mut self, title: &str) {
        if title.is_empty() {
            return self.say("Write the name after /rename.");
        }
        let Some(mut record) = self.store.load(&self.chat.id) else {
            return self.say("Send a message before naming this chat.");
        };
        record.title = Some(title.to_string());
        match self.store.save(&record) {
            Ok(()) => {
                self.title = Some(title.to_string());
                self.toast("Renamed");
            }
            Err(error) => self.report(Err(format!("Could not rename this chat: {error}"))),
        }
    }

    fn compact(&mut self) {
        if self.chat.is_empty() {
            return self.say("Nothing to compact yet.");
        }
        self.turn_sequence += 1;
        let env = Env {
            runtime: &self.runtime,
            events: &self.events_tx,
            store: &self.store,
            turn_id: self.turn_sequence,
        };
        let result = self.chat.compact(&env);
        self.report(result);
    }

    fn undo(&mut self) {
        let Some(text) = workflow::undo_turn(&mut self.chat.transcript) else {
            return self.say("Nothing to undo.");
        };
        let end = self.chat.transcript.len();
        self.notes.retain(|note| note.after <= end);
        self.chat.error = None;
        self.chat.context_tokens = 0;
        self.editor.set(&text);
        self.revision += 1;
        let result = self.chat.save(&self.store);
        self.report(result);
    }

    fn copy_reply(&mut self) {
        let reply = self
            .chat
            .transcript
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant && !m.content.trim().is_empty())
            .map(|m| m.content.clone());
        match reply {
            Some(text) => self.copy(&text),
            None => self.say("There is no reply to copy yet."),
        }
    }

    fn copy(&mut self, text: &str) {
        self.toast(if copy_to_clipboard(text) {
            "Copied"
        } else {
            "No clipboard tool found (pbcopy, wl-copy or xclip)"
        });
    }

    fn export(&mut self, path: &str) {
        let title = self.title.clone().unwrap_or_else(|| "Chat".into());
        let path = if path.is_empty() {
            format!("{}.md", self.chat.id)
        } else {
            path.to_string()
        };
        if Path::new(&path).exists() {
            return self.say(format!("{path} already exists. Choose another name."));
        }
        let text = workflow::export_markdown(&title, &self.chat.model, &self.chat.transcript);
        match std::fs::write(&path, text) {
            Ok(()) => self.say(format!("Saved to {path}")),
            Err(error) => self.report(Err(format!("Could not save {path}: {error}"))),
        }
    }

    fn show_cost(&mut self) {
        if self.chat.usage.is_empty() {
            return self.say("No tokens used yet.");
        }
        let mut table = String::from("| Turn | Model | In | Out | Cost |\n|---|---|---|---|---|\n");
        for (index, turn) in self.chat.usage.iter().enumerate() {
            let cost = turn.cost_usd();
            let harxes_core_domain::ports::TurnUsage(model, input, output, _) = turn;
            table.push_str(&format!(
                "| {} | {model} | {input} | {output} | ${cost:.4} |\n",
                index + 1
            ));
        }
        table.push_str(&format!("\nTotal: ${:.4}", self.chat.cost_usd()));
        if self.chat.on_plan() {
            table.push_str(" at list prices. This provider bills by subscription, not by token.");
        }
        self.note(NoteLine::Markdown(table));
    }

    fn set_budget(&mut self, argument: &str) {
        if argument.eq_ignore_ascii_case("off") {
            self.budget = None;
            if let Some(engine) = &mut self.chat.engine {
                engine.limits.budget.max_cost_usd = None;
            }
            return self.say("Budget removed.");
        }
        match argument.trim_start_matches('$').parse::<f64>() {
            Ok(cap) if cap > 0.0 && cap.is_finite() => {
                self.budget = Some(cap);
                self.say(format!("This chat stops at ${cap:.2}."));
            }
            _ => self.say("Write an amount, such as /budget 2, or /budget off."),
        }
    }

    // ---- Menus ----

    fn open_menu(&mut self, kind: MenuKind, items: Vec<MenuItem>, current: &str) {
        let selected = items
            .iter()
            .position(|item| item.value == current)
            .unwrap_or(0);
        self.menu = Some(Menu {
            kind,
            loading: false,
            filter: String::new(),
            selected,
            items,
        });
    }

    fn open_sessions(&mut self) {
        let items: Vec<MenuItem> = self
            .store
            .list()
            .into_iter()
            .take(50)
            .filter_map(|id| {
                let record = self.store.load(&id)?;
                let messages = record.transcript.iter().filter(|m| m.role == Role::User);
                let age = self
                    .store
                    .modified(&id)
                    .and_then(|time| time.elapsed().ok())
                    .map(|age| age_label(age.as_secs()))
                    .unwrap_or_default();
                Some(MenuItem {
                    label: workflow::session_title(&record).replace('\n', " "),
                    detail: match messages.count() {
                        // Compacting leaves only a summary.
                        0 => age,
                        1 => format!("{age} · 1 message"),
                        count => format!("{age} · {count} messages"),
                    },
                    value: id,
                })
            })
            .collect();
        if items.is_empty() {
            return self.say("There are no earlier chats.");
        }
        let current = self.chat.id.clone();
        self.open_menu(MenuKind::Session, items, &current);
    }

    fn open_providers(&mut self, kind: MenuKind) {
        let items = compose::available_providers()
            .into_iter()
            .map(|id| MenuItem {
                label: compose::provider_name(&id),
                detail: compose::connects_with(&id).into(),
                value: id,
            })
            .collect();
        let current = self.chat.provider_id.clone();
        self.open_menu(kind, items, &current);
    }

    fn open_permissions(&mut self) {
        let items = PermissionMode::ALL
            .iter()
            .map(|mode| MenuItem {
                label: mode.label().into(),
                detail: mode.hint().into(),
                value: mode.label().into(),
            })
            .collect();
        self.open_menu(MenuKind::Permissions, items, self.chat.mode.label());
    }

    fn open_models(&mut self) {
        self.open_menu(MenuKind::Model, Vec::new(), "");
        if let Some(menu) = &mut self.menu {
            menu.loading = true;
        }
        if self
            .models
            .as_ref()
            .is_some_and(|(provider, _)| *provider == self.chat.provider_id)
        {
            self.fill_model_menu();
        } else {
            self.load_models();
        }
    }

    fn fill_model_menu(&mut self) {
        let (Some(menu), Some((_, models))) = (&mut self.menu, &self.models) else {
            return;
        };
        if menu.kind != MenuKind::Model || !menu.loading {
            return;
        }
        if models.is_empty() {
            self.menu = None;
            let model = self.chat.model.clone();
            self.say(format!(
                "Using {model}. This provider does not list its models; write the name after /model."
            ));
            return;
        }
        menu.loading = false;
        menu.items = models
            .iter()
            .map(|(id, name)| MenuItem {
                label: name.clone(),
                detail: id.clone(),
                value: id.clone(),
            })
            .collect();
        let position = models.iter().position(|(id, _)| *id == self.chat.model);
        menu.selected = position.unwrap_or(0);
    }

    fn choose(&mut self) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        let Some(value) = menu.matches().get(menu.selected).map(|m| m.value.clone()) else {
            return;
        };
        match menu.kind {
            MenuKind::Model => self.set_model(&value),
            MenuKind::Provider => self.set_provider(&value),
            MenuKind::Login => self.connect_provider(&value),
            MenuKind::Session => self.open_session(&value),
            MenuKind::Permissions => {
                let mode = PermissionMode::ALL.into_iter().find(|m| m.label() == value);
                self.chat.set_mode(mode.unwrap_or_default());
            }
        }
    }

    fn set_model(&mut self, model: &str) {
        self.chat.model = model.to_string();
        self.remember_model();
        self.say(format!("Model set to {model}."));
    }

    fn set_effort(&mut self, level: &str) {
        use harxes_core_domain::ports::EFFORT_LEVELS;
        let store = JsonConfigStore::new(compose::default_config_dir());
        let mut config = store.load();
        let choices = EFFORT_LEVELS.join(", ");
        config.reasoning_effort = match level {
            "" => {
                let now = config.reasoning_effort.as_deref().unwrap_or("default");
                return self.say(format!("Effort is {now}. Choose {choices} or default."));
            }
            "default" => None,
            level if EFFORT_LEVELS.contains(&level) => Some(level.to_string()),
            _ => return self.say(format!("Choose {choices} or default.")),
        };
        let saved = store.save(&config).map_err(|error| error.to_string());
        match saved.and_then(|()| self.chat.connect()) {
            Ok(()) => self.say(format!("Effort set to {level}.")),
            Err(error) => self.say(error),
        }
    }

    fn set_provider(&mut self, id: &str) {
        let previous = (self.chat.provider_id.clone(), self.chat.model.clone());
        self.chat.provider_id = id.to_string();
        self.chat.model.clear();
        self.chat.base_url = None;
        if let Err(error) = self.chat.connect() {
            (self.chat.provider_id, self.chat.model) = previous;
            // Back to the provider that worked; its own error is not news.
            let _ = self.chat.connect();
            // Not connected yet, so do that first.
            if compose::available_providers()
                .iter()
                .any(|known| known == id && !compose::is_local(id))
            {
                return self.connect_provider(id);
            }
            return self.report(Err(format!("Could not switch to {id}: {error}")));
        }
        self.remember_model();
        self.load_models();
        let name = compose::provider_name(id);
        if self.chat.model.is_empty() {
            self.say(format!("Now using {name}. Looking up its models…"));
        } else {
            self.say(format!("Now using {name} with {}.", self.chat.model));
        }
    }

    // ---- Picker ----

    fn update_suggestions(&mut self) {
        let before = self.editor.before_cursor();
        if self.dismissed.as_deref() == Some(before) {
            return;
        }
        self.dismissed = None;
        let whole = before.len() == self.editor.text().len();
        self.suggestion = 0;
        self.suggestions = if let Some(needle) = workflow::mention_token(before) {
            workflow::match_files(&self.files, needle, 8)
                .into_iter()
                .map(Suggestion::File)
                .collect()
        } else {
            match before.strip_prefix('/') {
                Some(name) if whole && !name.contains(char::is_whitespace) => {
                    self.command_suggestions(name)
                }
                _ => Vec::new(),
            }
        };
    }

    fn command_suggestions(&self, typed: &str) -> Vec<Suggestion> {
        let typed = typed.to_lowercase();
        let builtin = COMMANDS.iter().map(|(name, about, text)| {
            Suggestion::Command(name.to_string(), about.to_string(), *text)
        });
        let custom = self.commands.iter().map(|(name, body)| {
            let about = body.lines().find(|line| !line.trim().is_empty());
            let about = about.unwrap_or_default().trim_start_matches('#').trim();
            Suggestion::Command(name.clone(), about.into(), body.contains("$ARGUMENTS"))
        });
        builtin
            .chain(custom)
            .filter(|item| {
                matches!(item, Suggestion::Command(name, _, _)
                    if name.to_lowercase().starts_with(&typed))
            })
            .collect()
    }

    fn accept_suggestion(&mut self, run: bool) {
        let Some(item) = self.suggestions.get(self.suggestion).cloned() else {
            return;
        };
        match item {
            Suggestion::File(path) => {
                let typed = workflow::mention_token(self.editor.before_cursor());
                let len = typed.map_or(0, str::len);
                self.editor.replace_before(len, &format!("{path} "));
            }
            Suggestion::Command(name, _, takes_text) => {
                if run && !takes_text {
                    self.editor.set(&format!("/{name}"));
                    return self.submit();
                }
                self.editor.set(&format!("/{name} "));
            }
        }
        self.update_suggestions();
    }

    // ---- Input ----

    fn insert_image(&mut self, marker: Result<String, String>) {
        match marker {
            Ok(marker) => self.editor.insert(&format!("{marker} ")),
            Err(error) => self.say(error),
        }
        self.update_suggestions();
    }

    /// Terminals paste only text themselves, so images have their own key.
    fn paste_image(&mut self) {
        match self.chat.attach_clipboard() {
            Ok(Some(marker)) => self.insert_image(Ok(marker)),
            Ok(None) => self.say("There is no image on the clipboard."),
            Err(error) => self.say(error),
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.selection = None;
                self.handle_key(key);
            }
            Event::Paste(text) => {
                if let Some(prompt) = &mut self.prompt {
                    return prompt.insert(&text);
                }
                self.delay_approval();
                if let Some(path) = workflow::pasted_image_path(&text) {
                    let result = self.chat.attach_file(&path);
                    return self.insert_image(result);
                }
                self.editor
                    .insert(&text.replace("\r\n", "\n").replace('\r', "\n"));
                self.update_suggestions();
            }
            Event::FocusGained => self.focused = true,
            Event::FocusLost => self.focused = false,
            Event::Mouse(mouse) => {
                let at = (mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::ScrollUp => self.scroll(-3),
                    MouseEventKind::ScrollDown => self.scroll(3),
                    MouseEventKind::Down(MouseButton::Left) => self.selection = Some((at, at)),
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if let Some((_, end)) = &mut self.selection {
                            *end = at;
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        let dragged = self.selection.is_some_and(|(start, end)| start != end);
                        if dragged && !self.selected_text.trim().is_empty() {
                            let text = self.selected_text.clone();
                            self.copy(&text);
                        } else {
                            self.selection = None;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Someone is typing: keep the request on screen from taking the keys.
    fn delay_approval(&mut self) {
        if let Some(approval) = &mut self.approval {
            approval.ready_at = Instant::now() + APPROVAL_DELAY;
        }
    }

    fn scroll(&mut self, rows: isize) {
        if let Some(approval) = &mut self.approval {
            approval.scroll = approval.scroll.saturating_add_signed(rows);
            return;
        }
        let end = self.content_rows.saturating_sub(self.view_rows);
        let top = self.top.unwrap_or(end).saturating_add_signed(rows);
        self.top = (top < end).then_some(top);
    }

    fn handle_key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = self.view_rows.saturating_sub(2).max(1) as isize;
        match key.code {
            KeyCode::Char('c') if control => return self.interrupt(),
            KeyCode::Char('o') if control => {
                self.detail = !self.detail;
                return;
            }
            KeyCode::PageUp => return self.scroll(-page),
            KeyCode::PageDown => return self.scroll(page),
            KeyCode::BackTab => {
                self.chat.set_mode(self.chat.mode.next());
                return;
            }
            _ => {}
        }
        if self.approval.is_some() && self.handle_approval_key(key) {
            return;
        }
        if self.menu.is_some() {
            return self.handle_menu_key(key);
        }
        if self.prompt.is_some() {
            return self.handle_prompt_key(key);
        }
        self.handle_editor_key(key);
    }

    fn interrupt(&mut self) {
        const AGAIN: &str = "Press Ctrl+C again to quit";
        let armed = self.toast.as_ref().is_some_and(|(text, _)| text == AGAIN);
        if self.menu.take().is_some() || self.prompt.take().is_some() {
        } else if !self.editor.is_empty() {
            self.editor.take();
            self.update_suggestions();
        } else if self.chat.busy() {
            self.stop();
        } else if armed {
            self.quit = true;
        } else {
            self.toast(AGAIN);
        }
    }

    /// Returns false for keys that belong to the message box.
    fn handle_approval_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Esc {
            self.stop();
            return true;
        }
        let Some(approval) = &mut self.approval else {
            return false;
        };
        if Instant::now() < approval.ready_at {
            // Enter must not send half a message either.
            if key.code != KeyCode::Enter {
                self.delay_approval();
                return false;
            }
            return true;
        }
        let count = approval.options().len();
        match key.code {
            KeyCode::Up => approval.selected = (approval.selected + count - 1) % count,
            KeyCode::Down | KeyCode::Tab => approval.selected = (approval.selected + 1) % count,
            KeyCode::Enter => {
                let choice = approval.selected;
                self.answer_approval(choice);
            }
            KeyCode::Char('y') => self.answer_approval(0),
            KeyCode::Char('n') => self.answer_approval(count - 1),
            KeyCode::Char(digit @ '1'..='9') => {
                let choice = digit as usize - '1' as usize;
                if choice < count {
                    self.answer_approval(choice);
                }
            }
            _ => {}
        }
        true
    }

    fn handle_menu_key(&mut self, key: KeyEvent) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        let count = menu.matches().len().max(1);
        match key.code {
            KeyCode::Esc => self.menu = None,
            KeyCode::Enter => self.choose(),
            KeyCode::Up => menu.selected = (menu.selected + count - 1) % count,
            KeyCode::Down | KeyCode::Tab => menu.selected = (menu.selected + 1) % count,
            KeyCode::Backspace => {
                menu.filter.pop();
                menu.selected = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                menu.filter.push(c);
                menu.selected = 0;
            }
            _ => {}
        }
    }

    fn handle_editor_key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let count = self.suggestions.len();
        match key.code {
            KeyCode::Enter if shift || alt => self.editor.insert("\n"),
            KeyCode::Char('j') if control => self.editor.insert("\n"),
            KeyCode::Enter if self.editor.before_cursor().ends_with('\\') => {
                self.editor.replace_before(1, "\n");
            }
            KeyCode::Enter if count > 0 => return self.accept_suggestion(true),
            KeyCode::Tab if count > 0 => return self.accept_suggestion(false),
            KeyCode::Up if count > 0 => {
                self.suggestion = (self.suggestion + count - 1) % count;
                return;
            }
            KeyCode::Down if count > 0 => {
                self.suggestion = (self.suggestion + 1) % count;
                return;
            }
            KeyCode::Esc if count > 0 => {
                self.dismissed = Some(self.editor.before_cursor().to_string());
                self.suggestions.clear();
                return;
            }
            KeyCode::Esc => {
                if self.chat.busy() {
                    self.stop();
                } else {
                    self.top = None;
                }
                return;
            }
            KeyCode::Enter => return self.submit(),
            KeyCode::Char('d') if control && self.editor.is_empty() => self.quit = true,
            KeyCode::Char('d') if control => self.editor.delete(),
            KeyCode::Char('a') if control => self.editor.home(),
            KeyCode::Char('e') if control => self.editor.end(),
            KeyCode::Char('v') if control => return self.paste_image(),
            KeyCode::Char('u') if control => self.editor.delete_to_start(),
            KeyCode::Char('k') if control => self.editor.delete_to_end(),
            KeyCode::Char('w') if control => self.editor.delete_word(),
            KeyCode::Char('b') if alt => self.editor.word_left(),
            KeyCode::Char('f') if alt => self.editor.word_right(),
            KeyCode::Char(c) if !control && !alt => {
                self.editor.insert(c.encode_utf8(&mut [0; 4]));
            }
            KeyCode::Backspace if alt || control => self.editor.delete_word(),
            KeyCode::Backspace => self.editor.backspace(),
            KeyCode::Delete => self.editor.delete(),
            KeyCode::Left if alt || control => self.editor.word_left(),
            KeyCode::Right if alt || control => self.editor.word_right(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End if self.editor.is_empty() => self.top = None,
            KeyCode::End => self.editor.end(),
            KeyCode::Up => self.editor.up(),
            KeyCode::Down => self.editor.down(),
            _ => return,
        }
        self.update_suggestions();
    }
}

fn age_label(seconds: u64) -> String {
    match seconds {
        0..=59 => "just now".into(),
        60..=3_599 => format!("{}m ago", seconds / 60),
        3_600..=86_399 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

/// Current branch, read from `.git/HEAD` in the folder or above it.
fn git_branch(root: &Path) -> Option<String> {
    let head = root
        .ancestors()
        .find_map(|dir| std::fs::read_to_string(dir.join(".git/HEAD")).ok())?;
    let branch = head.strip_prefix("ref: refs/heads/")?;
    Some(branch.trim().to_string())
}

pub(crate) fn open_in_browser(url: &str) {
    use std::process::{Command, Stdio};
    let tool = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    // Without a browser, as over SSH, the address on screen is enough.
    let _ = Command::new(tool)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn copy_to_clipboard(text: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let tools: [(&str, &[&str]); 3] = [
        ("pbcopy", &[]),
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
    ];
    tools.iter().any(|(tool, args)| {
        let child = Command::new(tool)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            return false;
        };
        let written = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
        written && child.wait().is_ok_and(|status| status.success())
    })
}

/// Append the finished turn to `sessions/<id>.events.jsonl`: one line with its
/// token use and one per tool call, for audits and tooling.
fn log_turn(chat: &Chat) {
    use std::io::Write;
    let Some(harxes_core_domain::ports::TurnUsage(model, input, output, _)) = chat.usage.last()
    else {
        return;
    };
    let dir = PathBuf::from(compose::default_config_dir()).join("sessions");
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let mut lines = vec![serde_json::json!({
        "ts": time, "type": "turn", "model": model,
        "input_tokens": input, "output_tokens": output
    })];
    let start = chat.transcript.iter().rposition(|m| m.role == Role::User);
    for call in chat.transcript[start.unwrap_or(0)..]
        .iter()
        .flat_map(|message| &message.tool_calls)
    {
        lines.push(serde_json::json!({
            "ts": time, "type": "tool", "name": call.name,
            "arguments_preview": call.arguments.chars().take(120).collect::<String>()
        }));
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{}.events.jsonl", chat.id)));
    if let Ok(mut file) = file {
        for line in lines {
            let _ = writeln!(file, "{line}");
        }
    }
}

// ---- Replay ----

/// Transcript lengths to stop at: after each message and its tool results.
fn replay_steps(transcript: &[Message]) -> Vec<usize> {
    transcript
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m.role, Role::User | Role::Assistant))
        .map(|(index, _)| {
            let results = transcript[index + 1..]
                .iter()
                .take_while(|m| m.role == Role::Tool)
                .count();
            index + 1 + results
        })
        .collect()
}

/// Step through a saved chat. Returns the transcript length to fork at when
/// the user asked for that.
pub fn replay(record: &SessionRecord) -> Result<Option<usize>, String> {
    let steps = replay_steps(&record.transcript);
    let dark = JsonConfigStore::new(compose::default_config_dir())
        .load()
        .terminal_theme
        .as_deref()
        != Some("light");
    let mut terminal = start_terminal()?;
    let mut position = usize::from(!steps.is_empty());
    let mut forked = None;
    let result = loop {
        let end = position.checked_sub(1).map_or(0, |index| steps[index]);
        let drawn = terminal.draw(|frame| {
            let view = View {
                width: frame.area().width as usize,
                detail: false,
                palette: Palette::new(dark),
            };
            let lines: Vec<Line> =
                render::messages(&record.transcript[..end], view, false).concat();
            draw::replay_frame(frame, &lines, position, steps.len(), view.palette);
        });
        if let Err(error) = drawn {
            break Err(error.to_string());
        }
        let key = match event::read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => key,
            Ok(_) => continue,
            Err(error) => break Err(error.to_string()),
        };
        match key.code {
            KeyCode::Right | KeyCode::Down | KeyCode::Enter | KeyCode::Char(' ') => {
                position = (position + 1).min(steps.len());
            }
            KeyCode::Left | KeyCode::Up => position = position.saturating_sub(1),
            KeyCode::Home => position = 0,
            KeyCode::End => position = steps.len(),
            KeyCode::Char('f') if position > 0 => {
                forked = Some(end);
                break Ok(());
            }
            KeyCode::Char('q') | KeyCode::Esc => break Ok(()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break Ok(()),
            _ => {}
        }
    };
    stop_terminal();
    result.map(|()| forked)
}

#[cfg(test)]
mod tests;
