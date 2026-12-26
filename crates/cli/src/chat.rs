//! One conversation and its running turn. Each chat owns its agent, so several
//! can work at the same time.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use harxes_app::ports::{AgentPort, ConversationResult};
use harxes_app::usecases::agent_loop::{LoopLimits, LoopOutcome};
use harxes_core_domain::domain::value_objects::{ImageRef, Message, ProviderId, Role};
use harxes_core_domain::ports::{SessionRecord, SessionStorePort, TextDeltaSink, TurnUsage};
use harxes_infra_fs::context::ContextStore;
use harxes_infra_fs::{checkpoints::Checkpoints, images::ImageStore};
use harxes_infra_session::JsonSessionStore;

use crate::compose::{self, ApprovalGate, GateDecider, PermissionMode};
use crate::mcp::State;
use crate::ui::LiveTurn;
use crate::workflow;

/// A finished background task, tagged with the turn it belongs to.
pub struct TurnEvent {
    pub turn_id: u64,
    pub outcome: TurnOutcome,
}

pub enum TurnOutcome {
    Reply(Result<Box<ConversationResult>, String>),
    Compacted(Result<String, String>),
}

/// What a chat needs from the app to run and save a turn.
pub struct Env<'a> {
    pub runtime: &'a tokio::runtime::Runtime,
    pub events: &'a mpsc::Sender<TurnEvent>,
    pub store: &'a JsonSessionStore,
    pub turn_id: u64,
}

/// The agent and the handles the UI watches it through.
pub struct Engine {
    pub agent: Arc<dyn AgentPort>,
    pub gate: Arc<ApprovalGate>,
    pub decider: Arc<GateDecider>,
    pub active_tools: Arc<Mutex<Vec<String>>>,
    pub live: Arc<Mutex<LiveTurn>>,
    pub limits: LoopLimits,
    pub mcp: BTreeMap<String, crate::mcp::Entry>,
}

/// Shown in place of an error for a chat whose last turn never ended.
pub const INTERRUPTED: &str = "This reply was interrupted. Its finished steps are kept.";

pub struct Turn {
    pub id: u64,
    pub started: Instant,
    pub compacting: bool,
    join: tokio::task::JoinHandle<()>,
    /// Set once the worker may no longer write this chat to disk.
    closed: Arc<Mutex<bool>>,
}

/// Saves a running turn's finished steps from its worker, so that a crash, or
/// a window that has stopped drawing, loses at most the step in progress.
struct StepSaver {
    store: JsonSessionStore,
    record: SessionRecord,
    live: Arc<Mutex<LiveTurn>>,
    closed: Arc<Mutex<bool>>,
    saved: usize,
}

impl StepSaver {
    const EVERY: std::time::Duration = std::time::Duration::from_millis(300);

    fn save_new_steps(&mut self) {
        let Ok(mut partial) = self.live.lock().map(|live| live.clone()) else {
            return;
        };
        let steps = partial.messages.len();
        if steps == self.saved {
            return;
        }
        // Text still being written would make the turn look finished.
        partial.text.clear();
        let mut record = self.record.clone();
        record.transcript.extend(partial.take_partial());
        if self.write(&record) {
            self.saved = steps;
        }
    }

    /// Held while writing: a stopped turn must not overwrite what came after.
    fn write(&self, record: &SessionRecord) -> bool {
        match self.closed.lock() {
            Ok(closed) if !*closed => self.store.save(record).is_ok(),
            _ => false,
        }
    }
}

pub struct Chat {
    pub id: String,
    pub transcript: Vec<Message>,
    pub usage: Vec<TurnUsage>,
    pub input: String,
    /// Messages to send, in order, once the running turn ends.
    pub queue: Vec<String>,
    /// Images attached to this chat, by the number their marker shows.
    pub images: BTreeMap<usize, ImageRef>,
    pub turn: Option<Turn>,
    pub engine: Option<Engine>,
    pub provider_id: String,
    pub model: String,
    pub coding: bool,
    pub workspace: Option<PathBuf>,
    pub mode: PermissionMode,
    /// How full the context is, from the last reply. Zero when unknown.
    pub context_tokens: u64,
    pub context_window: Option<u64>,
    /// Why the last turn failed, until the next one starts.
    pub error: Option<String>,
    /// Why the last turn stopped early, when it did.
    pub notice: Option<String>,
    /// Endpoint to use instead of the provider's own.
    pub base_url: Option<String>,
    /// What an editor adds to the next message, such as the selected code.
    pub attachments: Vec<(String, String)>,
    /// Tools and MCP servers from the editor.
    pub extras: compose::Extras,
}

fn image_store() -> ImageStore {
    ImageStore::new(compose::default_config_dir())
}

/// The numbered images of a saved chat.
fn attached_images(transcript: &[Message]) -> BTreeMap<usize, ImageRef> {
    transcript
        .iter()
        .filter(|message| message.role == Role::User)
        .flat_map(|message| {
            let numbers = workflow::image_numbers(workflow::typed_text(&message.content));
            numbers.into_iter().zip(message.images.iter().cloned())
        })
        .collect()
}

pub fn new_session_id() -> String {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("sess-{timestamp}")
}

/// How often in a row hooks may ask for more after a reply.
const MOST_ROUNDS: usize = 5;

/// Count what the rounds before this one used.
fn add_usage(outcome: &mut LoopOutcome, earlier: &LoopOutcome) {
    outcome.iterations += earlier.iterations;
    outcome.usage_total_tokens += earlier.usage_total_tokens;
    outcome.input_tokens += earlier.input_tokens;
    outcome.output_tokens += earlier.output_tokens;
    if let (Some(cost), Some(before)) = (&mut outcome.cost_usd, earlier.cost_usd) {
        *cost += before;
    }
}

impl Chat {
    pub fn new() -> Self {
        Self {
            id: new_session_id(),
            transcript: Vec::new(),
            usage: Vec::new(),
            input: String::new(),
            queue: Vec::new(),
            images: BTreeMap::new(),
            turn: None,
            engine: None,
            provider_id: String::new(),
            model: String::new(),
            coding: false,
            workspace: None,
            mode: PermissionMode::default(),
            context_tokens: 0,
            context_window: None,
            error: None,
            notice: None,
            base_url: None,
            attachments: Vec::new(),
            extras: Default::default(),
        }
    }

    /// An empty chat with the same settings and no agent yet.
    #[allow(dead_code)] // Only the desktop app runs several chats.
    pub fn sibling(&self) -> Self {
        Self {
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            coding: self.coding,
            workspace: self.workspace.clone(),
            base_url: self.base_url.clone(),
            ..Self::new()
        }
    }

    /// Show another conversation with the current agent.
    pub fn load(&mut self, id: String, record: Option<SessionRecord>) {
        let record = record.map(|r| (r.transcript, r.turn_usage));
        let (transcript, usage) = record.unwrap_or_default();
        self.id = id;
        self.transcript = transcript;
        self.usage = usage;
        self.input.clear();
        self.queue.clear();
        self.images = attached_images(&self.transcript);
        self.context_tokens = 0;
        self.context_window = None;
        // Work that was cut off can be picked up again.
        let last = self.transcript.last().map(|message| message.role);
        self.error = matches!(last, Some(Role::User | Role::Tool)).then(|| INTERRUPTED.to_string());
        self.notice = None;
        self.set_mode(PermissionMode::default());
        self.reset_live();
    }

    /// Attach an image and return the marker that stands for it in the text.
    fn attach(&mut self, image: ImageRef) -> String {
        let number = self.images.keys().last().map_or(1, |last| last + 1);
        self.images.insert(number, image);
        workflow::image_marker(number)
    }

    pub fn attach_file(&mut self, path: &Path) -> Result<String, String> {
        let image = image_store().store_file(path)?;
        Ok(self.attach(image))
    }

    /// Attach the image on the clipboard. None when there is no image.
    pub fn attach_clipboard(&mut self) -> Result<Option<String>, String> {
        let image = match arboard::Clipboard::new().and_then(|mut board| board.get_image()) {
            Ok(image) => image,
            Err(arboard::Error::ContentNotAvailable) => return Ok(None),
            Err(error) => return Err(format!("Could not read the clipboard: {error}")),
        };
        let (width, height) = (image.width, image.height);
        let stored = image_store().store_pixels(width, height, image.bytes.into_owned())?;
        Ok(Some(self.attach(stored)))
    }

    /// Images for a message: those its markers stand for, then `@` mentions.
    fn images_in(&self, text: &str) -> Result<Vec<ImageRef>, String> {
        let mut images: Vec<ImageRef> = workflow::image_numbers(text)
            .iter()
            .filter_map(|number| self.images.get(number).cloned())
            .collect();
        if let Some(root) = self.project() {
            for path in workflow::image_mentions(root, text) {
                images.push(image_store().store_file(&path)?);
            }
        }
        Ok(images)
    }

    pub fn busy(&self) -> bool {
        self.turn.is_some()
    }

    pub fn is_empty(&self) -> bool {
        !self
            .transcript
            .iter()
            .any(|m| matches!(m.role, Role::User | Role::Assistant))
            && workflow::summary(&self.transcript).is_none()
    }

    #[allow(dead_code)] // The terminal tracks the request it shows.
    pub fn waiting_for_approval(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.gate.has_pending().is_some())
    }

    pub fn set_mode(&mut self, mode: PermissionMode) {
        self.mode = mode;
        if let Some(engine) = &self.engine {
            engine.gate.set_mode(mode);
        }
    }

    pub fn workspace_dir(&self) -> Option<&Path> {
        self.workspace.as_deref().filter(|path| path.is_dir())
    }

    /// Folder the agent works in; None in Chat mode.
    pub fn project(&self) -> Option<&Path> {
        self.workspace_dir().filter(|_| self.coding)
    }

    pub fn context_store(&self) -> ContextStore {
        ContextStore::new(match self.workspace_dir() {
            Some(path) => path.join(".harxes"),
            None => Path::new(&compose::default_config_dir()).join(".harxes"),
        })
    }

    /// Build the agent for the current provider, mode and folder.
    pub fn connect(&mut self) -> Result<(), String> {
        self.engine = None;
        let workspace = if self.coding {
            Some(
                self.workspace_dir()
                    .ok_or("Choose a valid workspace folder to use Code mode.")?,
            )
        } else {
            None
        };
        let wiring = compose::assemble_with_workspace(
            Some(&self.provider_id),
            self.base_url.as_deref(),
            workspace,
            self.coding,
            self.coding,
            &self.extras,
        )?;
        if self.model.is_empty() {
            let provider = compose::resolve_provider(&self.provider_id)?;
            self.model = compose::effective_model(&provider, None);
        }
        wiring.approval_gate.set_mode(self.mode);
        self.engine = Some(Engine {
            agent: wiring.agent,
            gate: wiring.approval_gate,
            decider: wiring.decider,
            active_tools: wiring.active_tools,
            live: wiring.live,
            limits: wiring.limits,
            mcp: wiring.mcp,
        });
        if self.waiting_servers() {
            let ask = "This project wants to start MCP servers. They stay off until you allow them: see /mcp.";
            self.notice = Some(ask.into());
        }
        Ok(())
    }

    /// Whether the project names MCP servers the user has not allowed.
    pub fn waiting_servers(&self) -> bool {
        let servers = self.engine.iter().flat_map(|engine| engine.mcp.values());
        servers.into_iter().any(|one| one.state == State::Waiting)
    }

    /// The `/plugin` command.
    pub fn plugin_command(&mut self, argument: &str) -> Result<String, String> {
        let (mut text, changed) = compose::plugin_command(argument)?;
        if changed {
            self.connect()?;
        } else if argument.trim_start().starts_with("add ") {
            text.push_str("\n\nIts hooks and servers run on your computer outside the sandbox. Install it with `/plugin allow` if you trust it.");
        }
        Ok(text)
    }

    /// The `/mcp` command: what is running, or `allow` for the project's.
    #[allow(dead_code)] // Editors show a list of their own.
    pub fn mcp_command(&mut self, argument: &str) -> String {
        if argument == "allow" {
            let Some(project) = self.project().map(Path::to_path_buf) else {
                return "There is no project.".into();
            };
            if let Err(error) = crate::mcp::trust(&project).and_then(|()| self.connect()) {
                return error;
            }
        }
        let none = BTreeMap::new();
        crate::mcp::describe(self.engine.as_ref().map_or(&none, |engine| &engine.mcp))
    }

    fn reset_live(&self) {
        if let Some(engine) = &self.engine {
            if let Ok(mut live) = engine.live.lock() {
                *live = LiveTurn::default();
            }
            if let Ok(mut active) = engine.active_tools.lock() {
                active.clear();
            }
        }
    }

    /// Start a turn, first compacting a nearly full context. When it cannot
    /// start, the text goes back to the composer.
    pub fn start(&mut self, text: String, env: &Env) -> Result<(), String> {
        // Copilot compacts its own sessions; other providers need room made.
        // Very long prompts are slow and costly even where they fit.
        const LONG: u64 = 400_000;
        let full = self.context_percent() >= 80 || self.context_tokens >= LONG;
        let full = full && self.provider_id != "copilot";
        if full {
            self.queue.insert(0, text);
            return self.compact(env);
        }
        let result = self.send(&text, env);
        if result.is_err() {
            self.input = text;
        }
        result
    }

    pub fn window(&self) -> u64 {
        self.context_window
            .unwrap_or_else(|| crate::ui::context_window(&self.model))
    }

    /// Whether a subscription pays for this chat, rather than each token.
    pub fn on_plan(&self) -> bool {
        matches!(self.provider_id.as_str(), "copilot" | "chatgpt")
    }

    /// How full the context is, 0 to 100.
    pub fn context_percent(&self) -> u64 {
        let window = self.window();
        (self.context_tokens.saturating_mul(100) / window.max(1)).min(100)
    }

    /// Cost of the whole chat at list prices.
    pub fn cost_usd(&self) -> f64 {
        self.usage.iter().map(TurnUsage::cost_usd).sum()
    }

    /// What to send to pick up after a failed turn: go on if work was done,
    /// else ask again.
    pub fn retry_text(&mut self) -> Option<String> {
        let answered = self
            .transcript
            .last()
            .is_some_and(|message| message.role != Role::User);
        if answered {
            Some("Continue from where you stopped.".to_string())
        } else {
            workflow::undo_turn(&mut self.transcript)
        }
    }

    /// Start a turn. On an error nothing was sent and the chat is unchanged.
    pub fn send(&mut self, prompt: &str, env: &Env) -> Result<(), String> {
        let engine = self
            .engine
            .as_ref()
            .ok_or("The agent is not ready. Check the provider in Settings.")?;
        let provider = ProviderId::new(self.provider_id.clone())
            .map_err(|_| format!("Invalid provider id: {}", self.provider_id))?;
        let context_store = self.context_store();
        context_store
            .ensure_session(&self.id)
            .map_err(|error| format!("Could not prepare session context: {error}"))?;

        let config_dir = compose::default_config_dir();
        let commands = workflow::custom_commands(self.project(), Path::new(&config_dir));
        let expanded = workflow::expand_command(prompt, &commands);
        let mut message = expanded.unwrap_or_else(|| prompt.to_string());
        let images = self.images_in(&message)?;
        if let Some(root) = self.project() {
            message = workflow::expand_file_mentions(root, &message).0;
        }
        // Last, so that an `@` inside them is never read as a file to attach.
        for (label, text) in &self.attachments {
            message.push_str(&workflow::attachment(label, text));
        }
        let system = workflow::system_prompt(
            self.project(),
            &context_store.build_context_block(&self.id),
            self.mode.instructions(),
        );
        let mut transcript = self.transcript.clone();
        workflow::set_system_prompt(&mut transcript, system);
        let history = transcript.clone();
        let mut message = Message::new(Role::User, message).with_images(images);
        transcript.push(message.clone());

        let (agent, mut limits) = (engine.agent.clone(), engine.limits.clone());
        // Estimates run low, so leave some room below the real window.
        limits.context_window_tokens = self.window() * 85 / 100;
        let live = engine.live.clone();
        let engine_live = live.clone();
        let previous = std::mem::replace(&mut self.transcript, transcript);
        if let Err(error) = self.save(env.store) {
            self.transcript = previous;
            return Err(error);
        }
        self.reset_live();
        self.attachments.clear();
        self.error = None;
        self.notice = None;

        let on_delta: TextDeltaSink = Arc::new(move |text: String| {
            if let Ok(mut live) = live.lock() {
                live.text.push_str(&text);
            }
        });
        let model = self.model.clone();
        let closed = Arc::new(Mutex::new(false));
        let mut saver = StepSaver {
            store: env.store.clone(),
            record: self.record(self.transcript.clone(), None),
            live: engine_live,
            closed: closed.clone(),
            saved: 0,
        };
        let points = self.checkpoints();
        let hooks = compose::message_hooks(self.project());
        let first = !history.iter().any(|one| one.role != Role::System);
        let outline = self.project().filter(|_| first);
        let outline = outline.and_then(workflow::project_outline);
        let opening = match &history[..] {
            messages if messages.iter().any(|one| one.role != Role::System) => None,
            [_] | [] => Some("startup"),
            _ => Some("compact"),
        };
        let (chat, typed) = (self.id.clone(), prompt.to_string());
        let chat_id = chat.clone();
        self.spawn(env, false, closed, async move {
            // Before anything can change a file. A chat without one goes on:
            // Git may be missing, or the project too large.
            if let Some(outline) = outline {
                let part = workflow::attachment("list of the project's files", &outline);
                message.content.push_str(&part);
            }
            let said = hooks.on_message(&chat, &typed, opening).await;
            match said {
                Ok(said) if said.is_empty() => {}
                Ok(said) => message
                    .content
                    .push_str(&workflow::attachment("from hooks", &said)),
                Err(reason) => {
                    let refused = format!("A hook refused this message: {reason}");
                    return TurnOutcome::Reply(Err(refused));
                }
            }
            if let Some(points) = points {
                let take = move || points.take(&chat, Some(&typed));
                let _ = tokio::task::spawn_blocking(take).await;
            }
            let mut history = history;
            let mut earlier: Option<LoopOutcome> = None;
            let mut rounds = 0;
            let result = loop {
                let mut result = {
                    let reply = agent.continue_chat_stream(
                        &provider,
                        &model,
                        &history,
                        &message,
                        &limits,
                        on_delta.clone(),
                    );
                    tokio::pin!(reply);
                    let mut tick = tokio::time::interval(StepSaver::EVERY);
                    let result = loop {
                        tokio::select! {
                            result = &mut reply => break result,
                            _ = tick.tick() => saver.save_new_steps(),
                        }
                    };
                    result
                };
                let Ok(done) = &mut result else { break result };
                if let Some(earlier) = &earlier {
                    add_usage(&mut done.outcome, earlier);
                }
                let cut =
                    done.outcome.truncated_by_guardrail || done.outcome.stopped_by_budget.is_some();
                // A hook that is never content must not keep it going.
                if cut || rounds == MOST_ROUNDS {
                    break result;
                }
                let text = &done.outcome.final_text;
                let Some(more) = hooks.on_stop(&chat_id, text, rounds > 0).await else {
                    break result;
                };
                rounds += 1;
                earlier = Some(done.outcome.clone());
                history = done.transcript.clone();
                message = Message::new(Role::User, format!("A hook asks for more: {more}"));
            };
            if let Ok(result) = &result {
                // Saved here too: the window may be stalled or closed before
                // it gets to handle the reply. It reports any error itself.
                let (id, usage) = (saver.record.id.clone(), saver.record.turn_usage.clone());
                let mut record = finished_record(id, &model, usage, result);
                record.workspace.clone_from(&saver.record.workspace);
                saver.write(&record);
            }
            TurnOutcome::Reply(result.map(Box::new).map_err(|error| error.to_string()))
        });
        Ok(())
    }

    /// The states of the project's files before each message.
    pub fn checkpoints(&self) -> Option<Checkpoints> {
        Checkpoints::open(&compose::default_config_dir(), self.project()?)
    }

    /// Put back the files the latest message changed. Says what happened.
    #[allow(dead_code)] // Editors choose the message.
    pub fn rewind(&self) -> String {
        if self.busy() {
            return "Wait for the reply to finish, or stop it first.".into();
        }
        let Some(points) = self.checkpoints() else {
            return "There is no project to put back.".into();
        };
        match points.restore_latest(&self.id) {
            Ok(Some(files)) => format!("Put back {}.", files.join(", ")),
            Ok(None) => "No earlier state of the files to go back to.".into(),
            Err(error) => format!("Could not put the files back: {error}"),
        }
    }

    /// Replace the conversation with a summary written by the model.
    pub fn compact(&mut self, env: &Env) -> Result<(), String> {
        let engine = self.engine.as_ref().ok_or("The agent is not ready.")?;
        let provider = ProviderId::new(self.provider_id.clone())
            .map_err(|_| format!("Invalid provider id: {}", self.provider_id))?;
        let (agent, limits) = (engine.agent.clone(), engine.limits.clone());
        let (model, history) = (self.model.clone(), self.transcript.clone());
        self.reset_live();
        self.spawn(env, true, Default::default(), async move {
            let prompt = Message::new(Role::User, workflow::COMPACT_PROMPT);
            TurnOutcome::Compacted(
                agent
                    .continue_chat(&provider, &model, &history, &prompt, &limits)
                    .await
                    .map(|result| result.outcome.final_text)
                    .map_err(|error| error.to_string()),
            )
        });
        Ok(())
    }

    fn spawn(
        &mut self,
        env: &Env,
        compacting: bool,
        closed: Arc<Mutex<bool>>,
        work: impl std::future::Future<Output = TurnOutcome> + Send + 'static,
    ) {
        let events = env.events.clone();
        let turn_id = env.turn_id;
        let join = env.runtime.spawn(async move {
            let outcome = work.await;
            let _ = events.send(TurnEvent { turn_id, outcome });
        });
        self.turn = Some(Turn {
            id: turn_id,
            started: Instant::now(),
            compacting,
            join,
            closed,
        });
    }

    /// Apply a finished turn. The caller has matched the turn id.
    pub fn finish(&mut self, outcome: TurnOutcome, store: &JsonSessionStore) -> Result<(), String> {
        self.turn = None;
        match outcome {
            TurnOutcome::Reply(Ok(result)) => {
                let ConversationResult {
                    outcome,
                    transcript,
                } = *result;
                self.usage.push(TurnUsage(
                    self.model.clone(),
                    outcome.input_tokens,
                    outcome.output_tokens,
                    outcome.cost_usd,
                ));
                self.notice = if let Some(reason) = &outcome.stopped_by_budget {
                    Some(format!("Stopped by the budget: {reason}"))
                } else if outcome.truncated_by_guardrail {
                    Some("Stopped at the step limit. Send \"continue\" to go on.".into())
                } else {
                    outcome.notice.clone()
                };
                self.context_tokens = outcome.context_tokens;
                self.context_window = outcome.context_window;
                self.transcript = with_final_response(transcript, outcome.final_text);
                self.reset_live();
                self.save(store)
            }
            TurnOutcome::Reply(Err(error)) => {
                self.error = Some(error);
                self.keep_partial(store)
            }
            TurnOutcome::Compacted(Ok(summary)) => {
                // The name comes from the first message, which goes away.
                let title = store
                    .load(&self.id)
                    .map(|record| workflow::session_title(&record));
                self.transcript = workflow::compacted(&summary);
                self.context_tokens = 0;
                self.reset_live();
                self.save_as(self.transcript.clone(), title, store)
            }
            TurnOutcome::Compacted(Err(error)) => {
                self.reset_live();
                Err(format!("Could not compact this chat: {error}"))
            }
        }
    }

    /// A panicked task sends no event; without this the chat would wait forever.
    pub fn died(&self) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|turn| turn.join.is_finished())
    }

    /// Stop the running turn, keeping the work done so far.
    pub fn stop(&mut self, store: &JsonSessionStore) -> Result<(), String> {
        let Some(turn) = self.turn.take() else {
            return Ok(());
        };
        turn.join.abort();
        if let Ok(mut closed) = turn.closed.lock() {
            *closed = true;
        }
        if let Some(engine) = &self.engine {
            engine.gate.cancel_all();
        }
        if turn.compacting {
            self.reset_live();
            return Ok(());
        }
        self.keep_partial(store)
    }

    fn keep_partial(&mut self, store: &JsonSessionStore) -> Result<(), String> {
        let partial = self
            .engine
            .as_ref()
            .and_then(|engine| engine.live.lock().ok().map(|mut live| live.take_partial()))
            .unwrap_or_default();
        self.reset_live();
        if partial.is_empty() {
            return Ok(());
        }
        self.transcript.extend(partial);
        self.save(store)
    }

    pub fn save(&self, store: &JsonSessionStore) -> Result<(), String> {
        self.save_as(self.transcript.clone(), None, store)
    }

    /// Save with a new title, or the one already stored.
    fn save_as(
        &self,
        transcript: Vec<Message>,
        title: Option<String>,
        store: &JsonSessionStore,
    ) -> Result<(), String> {
        store
            .save(&self.record(transcript, title))
            .map_err(|error| format!("Could not save this chat: {error}"))
    }

    fn record(&self, transcript: Vec<Message>, title: Option<String>) -> SessionRecord {
        SessionRecord {
            id: self.id.clone(),
            created_at: String::new(),
            transcript,
            turn_usage: self.usage.clone(),
            title,
            workspace: self.project().map(|path| path.display().to_string()),
        }
    }
}

/// The chat as it should be stored once a reply is finished.
fn finished_record(
    id: String,
    model: &str,
    mut usage: Vec<TurnUsage>,
    result: &ConversationResult,
) -> SessionRecord {
    let outcome = &result.outcome;
    usage.push(TurnUsage(
        model.into(),
        outcome.input_tokens,
        outcome.output_tokens,
        outcome.cost_usd,
    ));
    SessionRecord {
        id,
        created_at: String::new(),
        transcript: with_final_response(result.transcript.clone(), outcome.final_text.clone()),
        turn_usage: usage,
        title: None,
        workspace: None,
    }
}

pub fn with_final_response(mut transcript: Vec<Message>, final_text: String) -> Vec<Message> {
    let already_recorded = transcript
        .last()
        .is_some_and(|message| message.role == Role::Assistant && message.content == final_text);
    if !final_text.trim().is_empty() && !already_recorded {
        transcript.push(Message::new(Role::Assistant, final_text));
    }
    transcript
}

#[cfg(test)]
mod tests {
    use super::*;
    use harxes_core_domain::domain::value_objects::ToolCall;

    #[test]
    fn attached_images_survive_reopening_a_chat() {
        let image = |name: &str| ImageRef {
            path: name.into(),
            media_type: "image/png".into(),
        };
        let mut chat = Chat::new();
        assert_eq!(chat.attach(image("a")), "[Image 1]");
        assert_eq!(chat.attach(image("b")), "[Image 2]");
        // A removed marker drops its image; an unknown one is only text.
        let text = "see [Image 2] and [Image 9]";
        let images = chat.images_in(text).unwrap();
        assert_eq!(images, [image("b")]);
        let message = Message::new(Role::User, text).with_images(images);
        chat.images = attached_images(&[message]);
        assert_eq!(chat.images.get(&2), Some(&image("b")));
        assert_eq!(chat.attach(image("c")), "[Image 3]");
    }

    #[test]
    fn final_answer_is_added_to_the_saved_transcript_once() {
        let transcript = vec![Message::new(Role::User, "hi")];
        let transcript = with_final_response(transcript, "hello".into());
        let transcript = with_final_response(transcript, "hello".into());
        assert_eq!(transcript.len(), 2);
        assert_eq!(transcript[1].content, "hello");
    }

    #[test]
    fn the_worker_stores_the_same_chat_as_the_window() {
        let dir = std::env::temp_dir().join(format!("hx-worker-{}", std::process::id()));
        let store = JsonSessionStore::new(&dir);
        let result = ConversationResult {
            transcript: vec![Message::new(Role::User, "hi")],
            outcome: harxes_app::usecases::agent_loop::LoopOutcome {
                cost_usd: None,
                final_text: "hello".into(),
                input_tokens: 5,
                output_tokens: 2,
                iterations: 1,
                usage_total_tokens: 7,
                context_tokens: 5,
                context_window: None,
                truncated_by_guardrail: false,
                stopped_by_budget: None,
                notice: None,
            },
        };
        let mut chat = Chat::new();
        chat.model = "m".into();
        let stored = finished_record(chat.id.clone(), "m", Vec::new(), &result);
        chat.finish(TurnOutcome::Reply(Ok(Box::new(result))), &store)
            .unwrap();
        let record = store.load(&chat.id).unwrap();
        let text = |record: &SessionRecord| -> Vec<String> {
            let messages = record.transcript.iter();
            messages.map(|m| m.content.clone()).collect()
        };
        assert_eq!(text(&record), ["hi", "hello"]);
        assert_eq!(text(&stored), text(&record));
        assert_eq!(record.turn_usage, stored.turn_usage);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finished_steps_are_saved_until_the_turn_is_closed() {
        let dir = std::env::temp_dir().join(format!("hx-steps-{}", std::process::id()));
        let store = JsonSessionStore::new(&dir);
        let mut chat = Chat::new();
        chat.transcript = vec![Message::new(Role::User, "go")];
        let mut saver = StepSaver {
            store: store.clone(),
            record: chat.record(chat.transcript.clone(), None),
            live: Default::default(),
            closed: Default::default(),
            saved: 0,
        };
        let call = ToolCall {
            id: "a".into(),
            name: "Bash".into(),
            arguments: "{}".into(),
        };
        let step = Message::assistant_with_tools(vec![call]);
        saver.live.lock().unwrap().push(&step);
        saver.live.lock().unwrap().text.push_str("half a sen");
        saver.save_new_steps();

        let mut reopened = Chat::new();
        reopened.load(chat.id.clone(), store.load(&chat.id));
        assert_eq!(reopened.transcript.len(), 3);
        assert!(reopened.error.is_some());
        let go_on = reopened.retry_text().unwrap();
        assert!(go_on.starts_with("Continue"));

        *saver.closed.lock().unwrap() = true;
        let answer = Message::tool_result("a", "late");
        saver.live.lock().unwrap().push(&answer);
        saver.save_new_steps();
        let kept = store.load(&chat.id).unwrap().transcript;
        assert_ne!(kept[2].content, "late");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compacting_keeps_the_name_of_the_chat() {
        let dir = std::env::temp_dir().join(format!("hx-chat-{}", std::process::id()));
        let store = JsonSessionStore::new(&dir);
        let mut chat = Chat::new();
        chat.transcript = vec![Message::new(Role::User, "fix the login page")];
        chat.save(&store).unwrap();
        let summary = TurnOutcome::Compacted(Ok("Login was fixed.".into()));
        chat.finish(summary, &store).unwrap();
        let record = store.load(&chat.id).unwrap();
        assert_eq!(workflow::session_title(&record), "Fix the login page");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_work_leaves_a_valid_transcript() {
        let mut live = LiveTurn {
            text: "Looking".into(),
            ..Default::default()
        };
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "Bash".into(),
            arguments: "{}".into(),
        };
        live.push(&Message::assistant_with_tools(vec![call("a"), call("b")]));
        live.push(&Message::tool_result("a", "done"));
        live.text.push_str("Next");

        let partial = live.take_partial();
        let ids: Vec<_> = partial.iter().map(|m| m.tool_call_id.as_deref()).collect();
        assert_eq!(ids, [None, Some("a"), Some("b"), None]);
        assert_eq!(partial[3].content, "Next");
        assert!(live.messages.is_empty() && live.text.is_empty());
    }
}
