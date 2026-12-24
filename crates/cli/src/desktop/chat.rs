//! One conversation and its running turn. Each chat owns its agent, so several
//! can work at the same time.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use harxes_app::ports::{AgentPort, ConversationResult};
use harxes_app::usecases::agent_loop::LoopLimits;
use harxes_core_domain::domain::value_objects::{Message, ProviderId, Role};
use harxes_core_domain::ports::{SessionRecord, SessionStorePort, TextDeltaSink};
use harxes_infra_fs::context::ContextStore;
use harxes_infra_session::JsonSessionStore;

use crate::compose::{self, ApprovalGate, GateDecider, PermissionMode};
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
}

pub struct Turn {
    pub id: u64,
    pub started: Instant,
    pub compacting: bool,
    join: tokio::task::JoinHandle<()>,
}

pub struct Chat {
    pub id: String,
    pub transcript: Vec<Message>,
    pub usage: Vec<(String, u64, u64)>,
    pub input: String,
    /// Messages to send, in order, once the running turn ends.
    pub queue: Vec<String>,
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
}

pub fn new_session_id() -> String {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("sess-{timestamp}")
}

impl Chat {
    pub fn new() -> Self {
        Self {
            id: new_session_id(),
            transcript: Vec::new(),
            usage: Vec::new(),
            input: String::new(),
            queue: Vec::new(),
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
        }
    }

    /// An empty chat with the same settings and no agent yet.
    pub fn sibling(&self) -> Self {
        Self {
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            coding: self.coding,
            workspace: self.workspace.clone(),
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
        self.context_tokens = 0;
        self.context_window = None;
        self.error = None;
        self.set_mode(PermissionMode::default());
        self.reset_live();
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
            None,
            workspace,
            self.coding,
            self.coding,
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
        });
        Ok(())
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
        if let Some(root) = self.project() {
            message = workflow::expand_file_mentions(root, &message).0;
        }
        let system = workflow::system_prompt(
            self.project(),
            &context_store.build_context_block(&self.id),
            self.mode.instructions(),
        );
        let mut transcript = self.transcript.clone();
        workflow::set_system_prompt(&mut transcript, system);
        let history = transcript.clone();
        transcript.push(Message::new(Role::User, message.clone()));

        let (agent, limits) = (engine.agent.clone(), engine.limits.clone());
        let live = engine.live.clone();
        let previous = std::mem::replace(&mut self.transcript, transcript);
        if let Err(error) = self.save(env.store) {
            self.transcript = previous;
            return Err(error);
        }
        self.reset_live();
        self.error = None;

        let on_delta: TextDeltaSink = Arc::new(move |text: String| {
            if let Ok(mut live) = live.lock() {
                live.text.push_str(&text);
            }
        });
        let model = self.model.clone();
        self.spawn(env, false, async move {
            TurnOutcome::Reply(
                agent
                    .continue_chat_stream(&provider, &model, &history, &message, &limits, on_delta)
                    .await
                    .map(Box::new)
                    .map_err(|error| error.to_string()),
            )
        });
        Ok(())
    }

    /// Replace the conversation with a summary written by the model.
    pub fn compact(&mut self, env: &Env) -> Result<(), String> {
        let engine = self.engine.as_ref().ok_or("The agent is not ready.")?;
        let provider = ProviderId::new(self.provider_id.clone())
            .map_err(|_| format!("Invalid provider id: {}", self.provider_id))?;
        let (agent, limits) = (engine.agent.clone(), engine.limits.clone());
        let (model, history) = (self.model.clone(), self.transcript.clone());
        self.reset_live();
        self.spawn(env, true, async move {
            let prompt = workflow::COMPACT_PROMPT;
            TurnOutcome::Compacted(
                agent
                    .continue_chat(&provider, &model, &history, prompt, &limits)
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
                self.usage.push((
                    self.model.clone(),
                    outcome.input_tokens,
                    outcome.output_tokens,
                ));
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
                self.transcript = workflow::compacted(&summary);
                self.context_tokens = 0;
                self.reset_live();
                self.save(store)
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
        store
            .save(&SessionRecord {
                id: self.id.clone(),
                created_at: String::new(),
                transcript: self.transcript.clone(),
                turn_usage: self.usage.clone(),
                title: None,
            })
            .map_err(|error| format!("Could not save this chat: {error}"))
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
    fn final_answer_is_added_to_the_saved_transcript_once() {
        let transcript = vec![Message::new(Role::User, "hi")];
        let transcript = with_final_response(transcript, "hello".into());
        let transcript = with_final_response(transcript, "hello".into());
        assert_eq!(transcript.len(), 2);
        assert_eq!(transcript[1].content, "hello");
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
