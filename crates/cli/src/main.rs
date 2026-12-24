//! `harxes` CLI entrypoint.
//!
//! Composition root for the hexagonal application: wires real infrastructure
//! adapters into the application ports, then either runs a one-shot prompt or
//! an interactive REPL that carries conversation state across turns and can be
//! resumed later via a persisted session.

mod compose;
#[allow(dead_code)]
mod copilot;
mod md;
mod tui;
mod ui;

use clap::Parser;
use harxes_app::ports::agent::AgentPort;
use harxes_core_domain::domain::value_objects::{Message, ProviderId, Role};
use harxes_core_domain::ports::{ConfigStorePort, SessionRecord, SessionStorePort};
use harxes_infra_fs::context::ContextStore;
use harxes_infra_session::{JsonConfigStore, JsonSessionStore};
use std::sync::Arc;

/// Harxes — a Rust coding agent harness.
#[derive(Debug, Parser)]
#[command(name = "harxes", version)]
struct Cli {
    /// One-shot prompt to run; omit for interactive REPL.
    #[arg(value_name = "PROMPT")]
    prompt: Option<String>,

    /// Provider id to use (e.g. anthropic|openai|litellm|copilot).
    #[arg(long)]
    provider: Option<String>,

    /// Model id override.
    #[arg(long)]
    model: Option<String>,

    /// Resume a saved session: `--resume <id>`, or bare `--resume` to pick
    /// from a list of recent sessions.
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    resume: Option<String>,

    /// List all saved sessions and exit.
    #[arg(long)]
    list: bool,

    /// List available providers and exit.
    #[arg(long)]
    providers: bool,

    /// Override the LLM base URL for the chosen provider.
    #[arg(long)]
    base_url: Option<String>,

    /// Auto-approve tool permission requests (one-shot mode only; for scripts).
    #[arg(long)]
    yes: bool,

    /// Session cost cap in USD; the agent loop stops before exceeding it.
    #[arg(long, value_name = "USD")]
    budget: Option<f64>,

    /// Replay a saved session step by step (←/→ to move, f to fork, q to quit).
    #[arg(long, value_name = "SESSION_ID")]
    replay: Option<String>,
}

fn main() {
    let cli = Cli::parse();
    let wiring = match compose::assemble(cli.provider.as_deref(), cli.base_url.as_deref()) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("harxes : {e}");
            std::process::exit(1);
        }
    };

    // Create the standard agent-scoped project structure (AGENTS.md + .harxes/)
    // that is shared with other AI agents, before any work begins.
    compose::ensure_project_scaffold();

    if cli.providers {
        for p in compose::available_providers() {
            println!("{p}");
        }
        return;
    }
    if cli.list {
        let store = JsonSessionStore::new(compose::default_config_dir());
        let ids = store.list();
        if ids.is_empty() {
            println!("no saved sessions");
        } else {
            for id in ids {
                println!("{id}");
            }
        }
        return;
    }
    if let Some(id) = cli.replay.clone() {
        run_replay(&id);
        return;
    }
    if let Some(prompt) = cli.prompt.clone() {
        run_one_shot(&wiring, &cli, &prompt);
        return;
    }
    run_repl(wiring, &cli);
}

fn resolve_model(wiring: &compose::Wiring, cli: &Cli) -> String {
    if let Some(model) = &cli.model {
        return model.clone();
    }
    let config = JsonConfigStore::new(compose::default_config_dir()).load();
    if config.active_provider.as_deref() == Some(wiring.provider_id.as_str()) {
        if let Some(model) = config.active_model {
            return model;
        }
    }
    match compose::resolve_provider(&wiring.provider_id) {
        Ok(rp) => compose::effective_model(&rp, None),
        Err(_) => "claude-sonnet-4-5".to_string(),
    }
}

fn make_pid(wiring: &compose::Wiring) -> ProviderId {
    ProviderId::new(&wiring.provider_id).unwrap_or_else(|_| ProviderId::new("anthropic").unwrap())
}

/// Services the approval gate while a one-shot run is in flight. Without this
/// the agent blocks forever on its first permission request: in one-shot mode
/// there is no TUI to resolve it. A TTY gets an interactive y/n prompt; a
/// non-TTY (pipe, CI) denies unless --yes was passed.
fn spawn_one_shot_approver(
    gate: std::sync::Arc<compose::ApprovalGate>,
    auto_approve: bool,
) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    use std::io::IsTerminal;
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_flag = done.clone();
    let interactive = std::io::stdin().is_terminal();
    std::thread::spawn(move || {
        while !done_flag.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(description) = gate.has_pending() {
                let allowed = if auto_approve {
                    true
                } else if interactive {
                    eprintln!("{}", ui::C::yellow(&format!("permission: {description}")));
                    eprint!("allow? [y/N] ");
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    matches!(line.trim(), "y" | "Y" | "yes")
                } else {
                    eprintln!(
                        "{}",
                        ui::C::yellow(&format!(
                            "denied (non-interactive; rerun with --yes to allow): {description}"
                        ))
                    );
                    false
                };
                gate.resolve(allowed);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    });
    done
}

fn run_one_shot(wiring: &compose::Wiring, cli: &Cli, prompt: &str) {
    let pid = make_pid(wiring);
    let model = resolve_model(wiring, cli);
    let mut limits = wiring.limits.clone();
    limits.budget.max_cost_usd = cli.budget;
    let approver_done = spawn_one_shot_approver(wiring.approval_gate.clone(), cli.yes);
    match tokio::runtime::Runtime::new() {
        Ok(rt) => rt.block_on(async {
            // One-shot gets the same workspace context (AGENTS.md, memory,
            // skills) as the TUI.
            let ctx_store = harxes_infra_fs::context::ContextStore::new(
                std::env::current_dir().unwrap_or_default().join(".harxes"),
            );
            let ctx_block = ctx_store.build_context_block("one-shot");
            let system = if ctx_block.trim().is_empty() {
                String::from("You are Harxes.")
            } else {
                format!("You are Harxes.\n\n{ctx_block}")
            };
            match wiring
                .agent
                .run(&pid, &model, &system, prompt, &limits)
                .await
            {
                Ok(out) => {
                    println!("{}", ui::render_assistant(&out.final_text));
                    if out.truncated_by_guardrail {
                        eprintln!(
                            "{}",
                            ui::C::yellow(&format!(
                                "[stopped by guardrail after {} iterations]",
                                out.iterations
                            ))
                        );
                    }
                    println!(
                        "{} {}",
                        ui::C::dim("[iterations=]"),
                        ui::C::dim(&out.iterations.to_string())
                    );
                }
                Err(e) => eprintln!("harxes:{e}"),
            }
        }),
        Err(e) => {
            eprintln!("harxes : failed to start runtime : {e}");
            std::process::exit(1);
        }
    }
    approver_done.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn run_repl(wiring: compose::Wiring, cli: &Cli) {
    // Mutable so /provider can swap the whole wiring mid-session.
    let wiring = std::cell::RefCell::new(wiring);

    let model = resolve_model(&wiring.borrow(), cli);
    let session_id = match &cli.resume {
        Some(id) if id.is_empty() => match pick_session_interactively() {
            Some(id) => id,
            None => {
                eprintln!("no session picked");
                std::process::exit(1);
            }
        },
        Some(id) => id.clone(),
        None => format!(
            "sess-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ),
    };
    let mut state = tui::AppState::new(&wiring.borrow().provider_id, &model);
    state.active_tools = wiring.borrow().active_tools.clone();
    let custom_commands = Rc::new(load_custom_commands(std::path::Path::new(
        &compose::default_config_dir(),
    )));
    state.extra_commands = custom_commands
        .iter()
        .map(|(n, _)| format!("/{n} "))
        .collect();

    use harxes_core_domain::domain::value_objects::Role;
    // Seed chat pane from any resumed history.
    let transcript = load_history_for(&session_id, cli.resume.is_some());
    for m in &transcript {
        if m.role == Role::User {
            state.lines.push(tui::ChatLine::User(m.content.clone()));
        }
    }

    let rt = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("harxes : {e}");
            std::process::exit(1);
        }
    };

    ui::tui_mode(true);
    use std::cell::RefCell;
    let trx = RefCell::new(transcript);
    // Current active session id; mutable so /resume can switch mid-session.
    let sess_cell = RefCell::new(session_id.clone());

    use std::rc::Rc;
    let model_cell = Rc::new(RefCell::new(model));
    // Session cost cap (USD) and per-turn usage history for /cost.
    let budget_cell: Rc<RefCell<Option<f64>>> = Rc::new(RefCell::new(cli.budget));
    type TurnUsage = (String, u64, u64, f64);
    let turns_cell: Rc<RefCell<Vec<TurnUsage>>> = Rc::new(RefCell::new(Vec::new()));
    // Cross-thread event channel: background turn task -> TUI poll_events.
    let (tx, rx) =
        std::sync::mpsc::channel::<Result<(Vec<tui::ChatLine>, u64, u64, Vec<Message>), String>>();
    // Live text deltas streamed from the in-flight turn.
    let (dtx, drx) = std::sync::mpsc::channel::<String>();
    let config_dir = compose::default_config_dir();
    // Project-scoped agent context: agents write/re-read state under `<cwd>/.harxes`.
    let ctx_store = ContextStore::new(std::path::PathBuf::from(".harxes"));
    let handle = rt.handle().clone();

    if state.lines.is_empty() {
        state.lines.push(tui::ChatLine::Agent(welcome_banner()));
    }
    state
        .lines
        .push(tui::ChatLine::Tool(format!("session {session_id}")));

    // Abort handle of the in-flight turn, so Esc can cancel it.
    let turn_abort: std::rc::Rc<std::cell::RefCell<Option<tokio::task::AbortHandle>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let turn_abort_spawn = turn_abort.clone();

    let result = tui::run(
        &mut state,
        |st, msg| {
            let t = msg.trim().to_string();
            // One turn at a time: a second Enter mid-turn must not spawn a
            // competing turn that overwrites the shared transcript.
            if st.processing && !t.starts_with('/') {
                st.lines.push(tui::ChatLine::Tool(String::from(
                    "busy — Esc to cancel the running turn first",
                )));
                return;
            }
            if t.is_empty() {
                return;
            }
            // While an approval is pending, intercept y/n replies.
            if st.approval_prompt.is_some() {
                match t.to_lowercase().as_str() {
                    "y" | "yes" | "allow" => {
                        wiring.borrow().approval_gate.resolve(true);
                        st.lines.push(tui::ChatLine::Tool("allowed".into()));
                        return;
                    }
                    "n" | "no" | "deny" => {
                        wiring.borrow().approval_gate.resolve(false);
                        st.lines.push(tui::ChatLine::Tool("denied".into()));
                        return;
                    }
                    _ => {}
                }
            }
            // Session-mutating commands mid-turn would mix transcripts when
            // the in-flight result lands; refuse them while processing.
            if st.processing
                && (t == "/undo"
                    || t == "/compact"
                    || t == "/revert"
                    || t == "/resume"
                    || t.starts_with("/resume ")
                    || t.starts_with("/provider"))
            {
                st.lines.push(tui::ChatLine::Tool(String::from(
                    "busy — finish or Esc-cancel the running turn first",
                )));
                return;
            }
            // Slash commands handled here.
            match t.as_str() {
                "/help" => {
                    st.lines.push(tui::ChatLine::Agent(String ::from("/help      this help\n/clear     clear the screen\n/cost      total tokens used\n/model X   switch model\n/provider X  switch provider mid-session\n/budget N  cap session cost (USD)\n/compact   summarize context\n/sessions  list saved sessions\n/remember X save a note to agent memory\n/resume    pick a saved session (or /resume <id>)\n/revert    restore the file state before the agent's last write\n/plan T    break task T into a checklist
/theme D|L   switch light/dark theme\n/todo done N   tick item N on the plan\n/export F  write transcript to file F.md\n/cost      tokens + estimated cost\n/exit      quit")));
                    return;
                }
                t if t == "/budget" || t.starts_with("/budget ") => {
                    let arg = t.strip_prefix("/budget").unwrap_or_default().trim();
                    let reply = if arg.is_empty() {
                        match *budget_cell.borrow() {
                            Some(cap) => format!(
                                "budget: ${cap:.2} (spent ${:.4}) — `/budget off` to clear",
                                st.status.total_cost
                            ),
                            None => "no budget set — `/budget 2` caps this session at $2".into(),
                        }
                    } else if arg.eq_ignore_ascii_case("off") {
                        *budget_cell.borrow_mut() = None;
                        "budget cleared".into()
                    } else {
                        match arg.trim_start_matches('$').parse::<f64>() {
                            Ok(v) if v > 0.0 => {
                                *budget_cell.borrow_mut() = Some(v);
                                format!("budget set: ${v:.2} for this session")
                            }
                            _ => "usage: /budget 2 | /budget off".into(),
                        }
                    };
                    st.lines.push(tui::ChatLine::Agent(reply));
                    return;
                }
                "/cost" => {
                    let turns = turns_cell.borrow();
                    let mut body =
                        String::from("| # | model | in | out | cost |\n|---|---|---|---|---|\n");
                    for (i, (m, ti, to, c)) in turns.iter().enumerate() {
                        body.push_str(&format!("| {} | {m} | {ti} | {to} | ${c:.4} |\n", i + 1));
                    }
                    let total = st.status.total_tokens;
                    let spent = st.status.total_cost;
                    body.push_str(&format!("\n**total:** {total} tokens · ${spent:.4}",));
                    if let Some(cap) = *budget_cell.borrow() {
                        body.push_str(&format!(" / budget ${cap:.2}"));
                    }
                    st.lines.push(tui::ChatLine::Agent(body));
                    return;
                }
                "/sessions" => {
                    let store = JsonSessionStore::new(config_dir.clone());
                    let ids = store.list();
                    if ids.is_empty() {
                        st.lines
                            .push(tui::ChatLine::Agent(String::from("no saved sessions")));
                        return;
                    }
                    for id in &ids {
                        let (n, cost) = store
                            .load(id)
                            .map(|r| {
                                let cost: f64 = r
                                    .turn_usage
                                    .iter()
                                    .map(|(m, ti, to)| ui::cost_usd(m, *ti, *to))
                                    .sum();
                                (r.transcript.len(), cost)
                            })
                            .unwrap_or((0, 0.0));
                        st.lines.push(tui::ChatLine::Tool(format!(
                            "{id}  ({n} msgs · ${cost:.4}) — /resume {id} · harxes --replay {id}"
                        )));
                    }
                    return;
                }
                "/revert" => {
                    let root = std::env::current_dir().unwrap_or_default();
                    match harxes_infra_fs::undo_last(&root) {
                        Some(msg) => st.lines.push(tui::ChatLine::Tool(format!("↩ {msg}"))),
                        None => st
                            .lines
                            .push(tui::ChatLine::Agent(String::from("nothing to undo"))),
                    }
                    return;
                }
                _ if t == "/resume" || t.starts_with("/resume ") => {
                    let store = JsonSessionStore::new(config_dir.clone());
                    let arg = t.strip_prefix("/resume").unwrap_or("").trim().to_string();
                    if arg.is_empty() {
                        // Picker: recent sessions, numbered, with a preview of
                        // the first user message. `/resume <n>` picks by index.
                        let ids = store.list();
                        if ids.is_empty() {
                            st.lines
                                .push(tui::ChatLine::Agent(String::from("no saved sessions")));
                            return;
                        }
                        st.lines.push(tui::ChatLine::Agent(String::from(
                            "pick with /resume <n> (or /resume <id>):",
                        )));
                        for (i, id) in ids.iter().take(10).enumerate() {
                            let (n, preview) = store
                                .load(id)
                                .map(|r| {
                                    let first = r
                                        .transcript
                                        .iter()
                                        .find(|m| m.role == Role::User)
                                        .map(|m| m.content.chars().take(48).collect::<String>())
                                        .unwrap_or_default();
                                    (r.transcript.len(), first.replace('\n', " "))
                                })
                                .unwrap_or((0, String::new()));
                            st.lines.push(tui::ChatLine::Tool(format!(
                                "{:2}. {id}  ({n} msgs)  {preview}",
                                i + 1
                            )));
                        }
                        return;
                    }
                    // A small number picks from the list; anything else is an id.
                    let id = match arg.parse::<usize>() {
                        Ok(n) if (1..=10).contains(&n) => {
                            let ids = store.list();
                            match ids.get(n - 1) {
                                Some(picked) => picked.clone(),
                                None => {
                                    st.lines
                                        .push(tui::ChatLine::Agent(format!("no session #{n}")));
                                    return;
                                }
                            }
                        }
                        _ => arg,
                    };
                    match store.load(&id) {
                        Some(rec) => {
                            *trx.borrow_mut() = rec.transcript.clone();
                            *sess_cell.borrow_mut() = id.clone();
                            st.lines.clear();
                            for m in &rec.transcript {
                                if m.role == Role::User {
                                    st.lines.push(tui::ChatLine::User(m.content.clone()));
                                }
                            }
                            st.scroll = 0;
                            st.lines
                                .push(tui::ChatLine::Tool(format!("resumed session {id}")));
                        }
                        None => st
                            .lines
                            .push(tui::ChatLine::Agent(format!("no session {id}"))),
                    }
                    return;
                }
                _ if t.starts_with("/plan") => {
                    let task = t.trim_start_matches("/plan").trim().to_string();
                    if task.is_empty() {
                        st.lines
                            .push(tui::ChatLine::Agent(String::from("usage: /plan <task>")));
                        return;
                    }
                    st.processing = true;
                    let cur_model = model_cell.borrow().clone();
                    let pid2 = make_pid(&wiring.borrow());
                    let labels = rt.block_on(generate_plan(
                        wiring.borrow().agent.clone(),
                        &pid2,
                        &cur_model,
                        &task,
                    ));
                    if labels.is_empty() {
                        st.lines.push(tui::ChatLine::Agent(String::from(
                            "could not generate plan",
                        )));
                    } else {
                        st.set_plan(labels);
                        for (i, t) in st.plan.iter().enumerate() {
                            st.lines.push(tui::ChatLine::Tool(format!(
                                "{} [ ] {}",
                                i + 1,
                                t.label
                            )));
                        }
                    }
                    st.processing = false;
                    return;
                }

                _ if t.starts_with("/todo") => {
                    let arg = t.trim_start_matches("/todo").trim();
                    if let Some(rest) = arg.strip_prefix("done ") {
                        if let Ok(n) = rest.trim().parse::<usize>() {
                            if let Some(item) = st.plan.get_mut(n.saturating_sub(1)) {
                                item.done = true;
                                st.lines
                                    .push(tui::ChatLine::Tool(format!("done: {}", item.label)));
                            } else {
                                st.lines
                                    .push(tui::ChatLine::Agent(String::from("no such item")));
                            }
                        } else {
                            st.lines
                                .push(tui::ChatLine::Agent(String::from("usage: /todo done <n>")));
                        }
                    } else if arg == "list" || arg.is_empty() {
                        if st.plan.is_empty() {
                            st.lines.push(tui::ChatLine::Tool(
                                "(empty plan — use /plan <task>)".into(),
                            ));
                        } else {
                            for (i, t) in st.plan.iter().enumerate() {
                                let m = if t.done { "[✓]" } else { "[ ]" };
                                st.lines.push(tui::ChatLine::Tool(format!(
                                    "{} {} {}",
                                    i + 1,
                                    m,
                                    t.label
                                )));
                            }
                        }
                    } else {
                        st.lines.push(tui::ChatLine::Agent(String::from(
                            "usage: /todo done <n> | /todo list",
                        )));
                    }
                    return;
                }

                _ if t == "/theme" || t.starts_with("/theme ") => {
                    let arg = t.trim_start_matches("/theme").trim().to_lowercase();
                    match arg.as_str() {
                        "light" => {
                            st.theme = tui::PaneTheme::light();
                            st.lines.push(tui::ChatLine::Tool("theme: light".into()));
                        }
                        "dark" => {
                            st.theme = tui::PaneTheme::dark();
                            st.lines.push(tui::ChatLine::Tool("theme: dark".into()));
                        }
                        _ => st.lines.push(tui::ChatLine::Agent(String::from(
                            "usage: /theme dark|light",
                        ))),
                    }
                    return;
                }
                _ if t.starts_with("/export ") => {
                    let path = t.trim_start_matches("/export ").trim().to_string();
                    if path.is_empty() {
                        st.lines.push(tui::ChatLine::Agent(String::from(
                            "usage: /export <file.md|.html>",
                        )));
                        return;
                    }
                    let tb = trx.borrow();
                    let mut body = String::new();
                    for m in tb.iter() {
                        match m.role {
                            Role::User => body.push_str(&format!("## User\n{}\n\n", m.content)),
                            Role::System => body.push_str(&format!("_system:_ {}\n\n", m.content)),
                            _ => body.push_str(&format!("## Assistant\n{}\n\n", m.content)),
                        }
                        for tc in &m.tool_calls {
                            body.push_str(&format!(
                                "> tool: **{}**\n```json\n{}\n```\n",
                                tc.name, tc.arguments
                            ));
                        }
                    }
                    let sess = sess_cell.borrow().clone();
                    let meta = format!("**session:** {sess}\n\n**model:** {}  \n**tokens:** {} (in {}/out {})  \n**cost:** ${:.4}\n\n", st.status.model, st.status.total_tokens, st.status.total_input_tokens, st.status.total_output_tokens, st.status.total_cost);
                    let is_html = path.to_lowercase().ends_with(".html");
                    let content = if is_html {
                        html_page(&sess, &meta, &body)
                    } else {
                        format!("# Harxes session\n\n{}\n{}", meta, body)
                    };
                    match std::fs::write(&path, &content) {
                        Ok(_) => st.lines.push(tui::ChatLine::Tool(format!(
                            "exported {} to {path}",
                            if is_html { "html" } else { "markdown" }
                        ))),
                        Err(e) => st.lines.push(tui::ChatLine::Agent(format!("error: {e}"))),
                    }
                    drop(tb);
                    return;
                }
                t if t == "/provider" || t.starts_with("/provider ") => {
                    let arg = t.strip_prefix("/provider").unwrap_or_default().trim();
                    if arg.is_empty() {
                        let cur = wiring.borrow().provider_id.clone();
                        let list = compose::available_providers().join(", ");
                        st.lines.push(tui::ChatLine::Agent(format!(
                            "provider: **{cur}**\navailable: {list}\nusage: /provider <id>"
                        )));
                        return;
                    }
                    match compose::assemble(Some(arg), None) {
                        Ok(new_wiring) => {
                            let new_model = compose::resolve_provider(arg)
                                .map(|rp| compose::effective_model(&rp, None))
                                .unwrap_or_default();
                            *model_cell.borrow_mut() = new_model.clone();
                            st.status.model = new_model.clone();
                            st.status.provider = arg.to_string();
                            *wiring.borrow_mut() = new_wiring;
                            st.lines.push(tui::ChatLine::Agent(format!(
                                "switched provider to **{arg}** (model {new_model}) — transcript giữ nguyên, cost tính theo giá model mới"
                            )));
                        }
                        Err(e) => st
                            .lines
                            .push(tui::ChatLine::Agent(format!("cannot switch: {e}"))),
                    }
                    return;
                }
                _ if t.starts_with("/model ") => {
                    let newm = t.trim_start_matches("/model ").trim().to_string();
                    if newm.is_empty() {
                        st.lines
                            .push(tui::ChatLine::Agent(String::from("usage: /model <name>")));
                        return;
                    }
                    *model_cell.borrow_mut() = newm.clone();
                    st.status.model = newm.clone();
                    st.lines
                        .push(tui::ChatLine::Agent(format!("switched model to {newm}")));
                    return;
                }
                "/compact" => {
                    let mut tb = trx.borrow_mut();
                    if tb.is_empty() {
                        drop(tb);
                        st.lines
                            .push(tui::ChatLine::Agent(String::from("nothing to compact")));
                        return;
                    }
                    st.processing = true;
                    let cur_model = model_cell.borrow().clone();
                    match compact_transcript(
                        &rt,
                        &wiring.borrow(),
                        &make_pid(&wiring.borrow()),
                        &cur_model,
                        &mut tb,
                    ) {
                        Ok(summary) => {
                            st.lines
                                .push(tui::ChatLine::Tool("context compacted".into()));
                            st.lines
                                .push(tui::ChatLine::Agent(format!("summary: {summary}")));
                        }
                        Err(e) => st.lines.push(tui::ChatLine::Agent(format!("error: {e}"))),
                    }
                    drop(tb);
                    st.processing = false;
                    return;
                }
                "/undo" => {
                    let mut tb = trx.borrow_mut();
                    let mut cut = None;
                    for (i, m) in tb.iter().enumerate() {
                        if m.role == Role::User {
                            cut = Some(i);
                        }
                    }
                    if let Some(c) = cut {
                        tb.truncate(c);
                    }
                    drop(tb);
                    if let Some(pos) = st
                        .lines
                        .iter()
                        .rposition(|l| matches!(l, tui::ChatLine::User(_)))
                    {
                        st.lines.truncate(pos);
                    }
                    st.lines.push(tui::ChatLine::Tool("undid last turn".into()));
                    return;
                }
                _ if t.starts_with("/remember ") => {
                    let note = t.trim_start_matches("/remember ").trim().to_string();
                    if note.is_empty() {
                        st.lines.push(tui::ChatLine::Agent(String::from(
                            "usage: /remember <note>",
                        )));
                    } else {
                        let cur_sid = sess_cell.borrow().clone();
                        match ctx_store.remember_session(&cur_sid, &note) {
                            Ok(_) => {
                                let _ =
                                    ctx_store.remember_workspace(&format!("[{cur_sid}] {note}"));
                                st.lines
                                    .push(tui::ChatLine::Tool(format!("remembered: {note}")));
                            }
                            Err(e) => st
                                .lines
                                .push(tui::ChatLine::Agent(format!("error saving memory: {e}"))),
                        }
                    }
                    return;
                }
                _ => {}
            }

            // Custom commands from .harxes/commands/*.md: body becomes the
            // prompt, $ARGUMENTS replaced by whatever follows the name.
            let msg = if let Some(rest) = t.strip_prefix('/') {
                let (name, args) = match rest.split_once(' ') {
                    Some((n, a)) => (n, a.trim()),
                    None => (rest, ""),
                };
                match custom_commands.iter().find(|(n, _)| n == name) {
                    Some((_, body)) => {
                        st.lines
                            .push(tui::ChatLine::User(format!("/{name} {args}")));
                        body.replace("$ARGUMENTS", args)
                    }
                    None => return,
                }
            } else {
                st.lines.push(tui::ChatLine::User(msg.clone()));
                msg.clone()
            };
            let t = msg.trim().to_string();
            st.processing = true;
            // Auto-propose a plan for a new task (only when none is active yet).
            if st.plan.is_empty() && t.split_whitespace().count() > 2 {
                let cur_model2 = model_cell.borrow().clone();
                let pid3 = make_pid(&wiring.borrow());
                let labels = rt.block_on(generate_plan(
                    wiring.borrow().agent.clone(),
                    &pid3,
                    &cur_model2,
                    &t,
                ));
                if !labels.is_empty() {
                    st.set_plan(labels);
                    for (i, it) in st.plan.iter().enumerate() {
                        st.lines
                            .push(tui::ChatLine::Tool(format!("{} [ ] {}", i + 1, it.label)));
                    }
                }
            }
            // @file mentions: attach file contents to the prompt.
            let (t, attached) = expand_file_mentions(&t);
            for path in &attached {
                st.lines
                    .push(tui::ChatLine::Tool(format!("📎 attached: {path}")));
            }
            // Auto-compact when context crosses 80% of the model window.
            {
                let window = tui::context_window(&st.status.model);
                if st.status.last_input_tokens.saturating_mul(100) >= window.saturating_mul(80) {
                    let cur_model = model_cell.borrow().clone();
                    let mut tb = trx.borrow_mut();
                    if !tb.is_empty() {
                        match compact_transcript(
                            &rt,
                            &wiring.borrow(),
                            &make_pid(&wiring.borrow()),
                            &cur_model,
                            &mut tb,
                        ) {
                            Ok(_) => {
                                st.status.last_input_tokens = 0;
                                st.lines.push(tui::ChatLine::Tool(
                                    "context ≥ 80% — auto-compacted".into(),
                                ));
                            }
                            Err(e) => st
                                .lines
                                .push(tui::ChatLine::Tool(format!("auto-compact failed: {e}"))),
                        }
                    }
                }
            }
            let cur_model = model_cell.borrow().clone();
            // Snapshot owned values for the background turn task.
            let agent = wiring.borrow().agent.clone();
            let pid_str = wiring.borrow().provider_id.clone();
            let cfg_dir = config_dir.clone();
            let ctx_for_turn = ctx_store.clone();
            let sid = sess_cell.borrow().clone();
            let mut limits = wiring.borrow().limits.clone();
            if let Some(cap) = *budget_cell.borrow() {
                let remaining = cap - st.status.total_cost;
                if remaining <= 0.0 {
                    st.lines.push(tui::ChatLine::Agent(format!(
                        "budget ${cap:.2} is spent (${:.4}). Raise it with `/budget <usd>` or clear with `/budget off`.",
                        st.status.total_cost
                    )));
                    st.processing = false;
                    return;
                }
                limits.budget.max_cost_usd = Some(remaining);
            }
            let history_snapshot = trx.borrow().clone();
            let txc = tx.clone();
            let dtxc = dtx.clone();
            let handle2 = handle.clone();
            let join = handle2.spawn(async move {
                let sink: harxes_core_domain::ports::TextDeltaSink =
                    std::sync::Arc::new(move |delta: String| {
                        let _ = dtxc.send(delta);
                    });
                let r = run_turn_owned(
                    agent,
                    pid_str,
                    cur_model,
                    cfg_dir,
                    ctx_for_turn,
                    sid,
                    history_snapshot,
                    t,
                    limits,
                    sink,
                )
                .await;
                let _ = txc.send(r);
            });
            *turn_abort_spawn.borrow_mut() = Some(join.abort_handle());
        },
        |st| {
            // Esc while a turn runs: abort the task (shell children are
            // kill_on_drop) and auto-deny anything still waiting on the gate.
            if std::mem::take(&mut st.cancel_requested) {
                if let Some(h) = turn_abort.borrow_mut().take() {
                    h.abort();
                }
                wiring.borrow().approval_gate.cancel_all();
                st.processing = false;
                st.lines.push(tui::ChatLine::Tool("⏹ cancelled".into()));
            }
            // Single-key answer to a pending permission request.
            if let Some(choice) = std::mem::take(&mut st.approval_choice) {
                match choice {
                    'y' => {
                        wiring.borrow().approval_gate.resolve(true);
                        st.lines.push(tui::ChatLine::Tool("allowed once".into()));
                    }
                    's' => {
                        wiring.borrow().approval_gate.allow_session();
                        wiring.borrow().approval_gate.resolve(true);
                        st.lines
                            .push(tui::ChatLine::Tool("allowed for this session".into()));
                    }
                    'w' => {
                        if let Some(word) = wiring.borrow().approval_gate.pending_command_word() {
                            wiring
                                .borrow()
                                .decider
                                .allowed_commands
                                .lock()
                                .unwrap()
                                .insert(word.clone());
                            let store = JsonConfigStore::new(config_dir.clone());
                            let mut cfg = store.load();
                            if !cfg.allowed_commands.contains(&word) {
                                cfg.allowed_commands.push(word.clone());
                                let _ = store.save(&cfg);
                            }
                            st.lines.push(tui::ChatLine::Tool(format!(
                                "always allowing `{word}` (saved to config)"
                            )));
                        } else {
                            st.lines.push(tui::ChatLine::Tool(
                                "always-allow applies to shell commands; allowed once".into(),
                            ));
                        }
                        wiring.borrow().approval_gate.resolve(true);
                    }
                    _ => {
                        wiring.borrow().approval_gate.resolve(false);
                        st.lines.push(tui::ChatLine::Tool("denied".into()));
                    }
                }
            }
            st.status.budget_usd = *budget_cell.borrow();
            // Surface any outstanding approval request for the user to answer.
            st.approval_prompt = wiring.borrow().approval_gate.has_pending();
            // Live-stream deltas into the typewriter buffer.
            while let Ok(delta) = drx.try_recv() {
                if st.processing {
                    st.typing_text.push_str(&delta);
                }
            }
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    Ok((lines, in_tok, out_tok, new_hist)) => {
                        // Drop the live-stream buffer: the authoritative
                        // transcript lines replace it (tool blocks + final text).
                        st.typing_text.clear();
                        st.typing_shown = 0;
                        for l in lines {
                            match l {
                                tui::ChatLine::Agent(txt) => {
                                    st.typing_text = txt;
                                    st.typing_shown = 0;
                                }
                                other => st.lines.push(other),
                            }
                        }
                        let tok = in_tok.saturating_add(out_tok);
                        st.status.total_input_tokens += in_tok;
                        st.status.last_input_tokens = in_tok;
                        st.status.total_output_tokens += out_tok;
                        st.status.total_tokens += tok;
                        let m = st.status.model.clone();
                        let turn_cost = ui::cost_usd(&m, in_tok, out_tok);
                        st.status.total_cost += turn_cost;
                        turns_cell
                            .borrow_mut()
                            .push((m, in_tok, out_tok, turn_cost));
                        *trx.borrow_mut() = new_hist;
                        // Auto-tick plan items whose key words appeared.
                        let combined: String = trx
                            .borrow()
                            .iter()
                            .filter(|m| m.role == Role::Assistant)
                            .map(|m| m.content.clone())
                            .collect::<Vec<_>>()
                            .join(" ");
                        st.plan_auto_tick(&combined);
                        st.processing = false;
                    }
                    Err(e) => {
                        st.lines.push(tui::ChatLine::Agent(format!("error: {e}")));
                        st.processing = false;
                    }
                }
            }
        },
    );
    if let Err(e) = result {
        eprintln!("harxes tui error: {e}");
    }
}

fn load_history_for(session_id: &str, had_resume: bool) -> Vec<Message> {
    if !had_resume {
        return vec![];
    }
    let store = JsonSessionStore::new(compose::default_config_dir());
    match store.load(session_id) {
        Some(rec) => rec.transcript,
        None => {
            eprintln!("harxes: no saved session '{session_id}', starting fresh");
            vec![]
        }
    }
}

/// Run one conversational turn from owned values (usable inside tokio::spawn).
/// Returns display lines, token usage, and the updated transcript.
#[allow(clippy::too_many_arguments)]
async fn run_turn_owned(
    agent: Arc<dyn AgentPort>,
    pid_str: String,
    model: String,
    config_dir: String,
    ctx_store: ContextStore,
    session_id: String,
    history: Vec<Message>,
    user_msg: String,
    limits: harxes_app::usecases::agent_loop::LoopLimits,
    on_delta: harxes_core_domain::ports::TextDeltaSink,
) -> Result<(Vec<tui::ChatLine>, u64, u64, Vec<Message>), String> {
    let pid = ProviderId::new(&pid_str).unwrap_or_else(|_| ProviderId::new("anthropic").unwrap());
    let store = JsonSessionStore::new(config_dir);
    // Agent started working: ensure its session context directory exists.
    let _ = ctx_store.ensure_session(&session_id);
    // Load persisted session + workspace memory into the transcript.
    let mut messages = history;
    let ctx_block = ctx_store.build_context_block(&session_id);
    if !ctx_block.trim().is_empty() {
        messages.insert(0, Message::new(Role::System, ctx_block));
    }
    match agent
        .continue_chat_stream(&pid, &model, &messages, &user_msg, &limits, on_delta)
        .await
    {
        Ok(res) => {
            let in_tok = res.outcome.input_tokens;
            let out_tok = res.outcome.output_tokens;
            let new_hist = res.transcript.clone();
            let mut turn_usage = store
                .load(&session_id)
                .map(|r| r.turn_usage)
                .unwrap_or_default();
            turn_usage.push((model.clone(), in_tok, out_tok));
            let _ = store.save(&SessionRecord {
                id: session_id.clone(),
                created_at: String::new(),
                transcript: new_hist.clone(),
                turn_usage,
                title: None,
            });
            append_events(&session_id, &model, in_tok, out_tok, &new_hist);
            // Emit what the agent did and said, in chronological order.
            let mut results: std::collections::HashMap<String, String> = Default::default();
            for m in &new_hist {
                if m.role == Role::Tool {
                    if let Some(id) = &m.tool_call_id {
                        results.insert(id.clone(), m.content.clone());
                    }
                }
            }
            let mut lines: Vec<tui::ChatLine> = Vec::new();
            for m in &new_hist {
                // Surface the agent’s spoken (non-empty) commentary.
                if m.role == Role::Assistant && !m.content.trim().is_empty() {
                    lines.push(tui::ChatLine::Agent(m.content.clone()));
                }
                // Pair each requested tool call with its result.
                for tc in &m.tool_calls {
                    let detail = tool_preview(tc.name.as_str(), tc.arguments.as_str());
                    match results.get(&tc.id) {
                        Some(out) => lines.push(tui::ChatLine::ToolBlock {
                            summary: detail,
                            body: out.lines().map(str::to_string).collect(),
                        }),
                        None => lines.push(tui::ChatLine::Tool(detail)),
                    }
                }
            }
            if let Some(w) = &res.outcome.budget_warning {
                lines.push(tui::ChatLine::Tool(format!("⚠ budget: {w}")));
            }
            if let Some(reason) = &res.outcome.stopped_by_budget {
                lines.push(tui::ChatLine::Tool(format!(
                    "⏹ stopped by budget: {reason} — raise with /budget or continue without"
                )));
            }
            // Final answer last.
            lines.push(tui::ChatLine::Agent(res.outcome.final_text.clone()));

            Ok((lines, in_tok, out_tok, new_hist))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Expand `@path` tokens in a prompt: existing files get their contents
/// attached below the prompt (capped), and the list of attached paths is
/// returned for display.
fn expand_file_mentions(prompt: &str) -> (String, Vec<String>) {
    const MAX_BYTES: usize = 20_000;
    let mut attached = Vec::new();
    let mut out = prompt.to_string();
    for token in prompt.split_whitespace() {
        let Some(path) = token.strip_prefix('@') else {
            continue;
        };
        let path = path.trim_end_matches([',', ';', ')', ']']);
        if path.is_empty() || attached.iter().any(|a| a == path) {
            continue;
        }
        // @dir/ attaches a capped file listing instead of contents.
        if std::path::Path::new(path).is_dir() {
            let mut names: Vec<String> = Vec::new();
            let mut stack = vec![std::path::PathBuf::from(path)];
            while let Some(d) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&d) else {
                    continue;
                };
                for e in rd.flatten() {
                    let p = e.path();
                    let name = p.display().to_string();
                    if name.contains("/.git")
                        || name.contains("/target")
                        || name.contains("/node_modules")
                    {
                        continue;
                    }
                    if p.is_dir() {
                        stack.push(p);
                    } else {
                        names.push(name);
                    }
                    if names.len() >= 200 {
                        stack.clear();
                        break;
                    }
                }
            }
            names.sort();
            out.push_str(&format!(
                "\n\n[attached directory listing: {path} ({} files{})]\n```\n{}\n```",
                names.len(),
                if names.len() >= 200 { ", capped" } else { "" },
                names.join("\n")
            ));
            attached.push(path.to_string());
            continue;
        }
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        let clipped: String = content.chars().take(MAX_BYTES).collect();
        let truncated = if content.len() > clipped.len() {
            "\n… (file truncated)"
        } else {
            ""
        };
        out.push_str(&format!(
            "\n\n[attached file: {path}]\n```\n{clipped}{truncated}\n```"
        ));
        attached.push(path.to_string());
    }
    (out, attached)
}

/// Summarize `transcript` in place down to one system message. Returns the
/// summary text.
fn compact_transcript(
    rt: &tokio::runtime::Runtime,
    wiring: &compose::Wiring,
    pid: &ProviderId,
    model: &str,
    transcript: &mut Vec<Message>,
) -> Result<String, String> {
    let prompt = "Summarize this conversation into a concise recap that preserves all key facts, decisions, constraints and the current task. Return ONLY the summary text.";
    match rt.block_on(wiring.agent.continue_chat(
        pid,
        model,
        &transcript[..],
        prompt,
        &wiring.limits,
    )) {
        Ok(res) => {
            let summary = res.outcome.final_text.clone();
            *transcript = vec![Message::new(
                Role::System,
                format!("Previous conversation summary: {summary}"),
            )];
            Ok(summary)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Group a transcript into replay steps: each User/Assistant message (with
/// its tool calls paired to results) is one step.
/// Append this turn's events to `~/.harxes/sessions/<id>.events.jsonl`
/// (audit trail / machine-readable replay): one `turn` line with usage, one
/// `tool` line per tool call of the turn (new messages only).
fn append_events(session_id: &str, model: &str, in_tok: u64, out_tok: u64, hist: &[Message]) {
    let dir = std::path::Path::new(&compose::default_config_dir()).join("sessions");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(format!("{session_id}.events.jsonl"));
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut lines = Vec::new();
    lines.push(serde_json::json!({
        "ts": ts, "type": "turn", "model": model,
        "input_tokens": in_tok, "output_tokens": out_tok
    }));
    // Count prior tool lines so only this turn's calls are appended.
    let already = std::fs::read_to_string(&path)
        .map(|t| {
            t.lines()
                .filter(|l| l.contains("\"type\":\"tool\""))
                .count()
        })
        .unwrap_or(0);
    let mut seen = 0usize;
    for m in hist {
        if m.role == Role::Assistant {
            for c in &m.tool_calls {
                seen += 1;
                if seen <= already {
                    continue;
                }
                lines.push(serde_json::json!({
                    "ts": ts, "type": "tool", "name": c.name,
                    "arguments_preview": c.arguments.chars().take(120).collect::<String>()
                }));
            }
        }
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        for l in lines {
            let _ = writeln!(f, "{l}");
        }
    }
}

/// Terminal picker for `--resume` without an id: lists recent sessions with
/// a preview of the first user message and reads a number from stdin.
fn pick_session_interactively() -> Option<String> {
    let store = JsonSessionStore::new(compose::default_config_dir());
    let ids = store.list();
    if ids.is_empty() {
        eprintln!("no saved sessions");
        return None;
    }
    eprintln!("saved sessions:");
    let shown: Vec<&String> = ids.iter().take(15).collect();
    for (i, id) in shown.iter().enumerate() {
        let (n, preview) = store
            .load(id)
            .map(|r| {
                let first = r
                    .transcript
                    .iter()
                    .find(|m| m.role == Role::User)
                    .map(|m| m.content.chars().take(60).collect::<String>())
                    .unwrap_or_default();
                (r.transcript.len(), first.replace('\n', " "))
            })
            .unwrap_or((0, String::new()));
        eprintln!("{:3}. {id}  ({n} msgs)  {preview}", i + 1);
    }
    eprint!("pick [1-{}]: ", shown.len());
    use std::io::Write;
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).ok()?;
    let n: usize = line.trim().parse().ok()?;
    if n == 0 || n > shown.len() {
        return None;
    }
    Some(shown[n - 1].clone())
}

/// Custom slash commands: `.harxes/commands/<name>.md` (project) then
/// `~/.harxes/commands/<name>.md` (global); project wins on a name clash.
/// The file body is the prompt; `$ARGUMENTS` is replaced with what follows
/// the command.
fn load_custom_commands(config_dir: &std::path::Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let dirs = [
        std::path::PathBuf::from(".harxes/commands"),
        config_dir.join("commands"),
    ];
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("md") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|x| x.to_str()) else {
                continue;
            };
            if out.iter().any(|(n, _)| n == name) {
                continue; // project dir came first and wins
            }
            if let Ok(body) = std::fs::read_to_string(&path) {
                out.push((name.to_string(), body));
            }
        }
    }
    out
}

fn transcript_steps(transcript: &[Message]) -> (Vec<Vec<tui::ChatLine>>, Vec<usize>) {
    let mut results: std::collections::HashMap<String, String> = Default::default();
    for m in transcript {
        if m.role == Role::Tool {
            if let Some(id) = &m.tool_call_id {
                results.insert(id.clone(), m.content.clone());
            }
        }
    }
    let mut steps: Vec<Vec<tui::ChatLine>> = Vec::new();
    let mut ends: Vec<usize> = Vec::new();
    for (i, m) in transcript.iter().enumerate() {
        let mut step: Vec<tui::ChatLine> = Vec::new();
        match m.role {
            Role::User => step.push(tui::ChatLine::User(m.content.clone())),
            Role::Assistant => {
                if !m.content.trim().is_empty() {
                    step.push(tui::ChatLine::Agent(m.content.clone()));
                }
                for tc in &m.tool_calls {
                    let detail = tool_preview(tc.name.as_str(), tc.arguments.as_str());
                    match results.get(&tc.id) {
                        Some(out) => step.push(tui::ChatLine::ToolBlock {
                            summary: detail,
                            body: out.lines().map(str::to_string).collect(),
                        }),
                        None => step.push(tui::ChatLine::Tool(detail)),
                    }
                }
            }
            _ => {}
        }
        if !step.is_empty() {
            steps.push(step);
            ends.push(i + 1);
        }
    }
    (steps, ends)
}

/// `harxes --replay <id>`: open the TUI in step-through mode; `f` forks the
/// session at the current step into a new resumable session.
fn run_replay(id: &str) {
    let store = JsonSessionStore::new(compose::default_config_dir());
    let Some(record) = store.load(id) else {
        eprintln!("harxes : no saved session {id}");
        std::process::exit(1);
    };
    let (steps, ends) = transcript_steps(&record.transcript);
    if steps.is_empty() {
        eprintln!("harxes : session {id} has no replayable steps");
        return;
    }
    let nsteps = steps.len();
    let mut state = tui::AppState::new("replay", id);
    state.replay = Some(tui::ReplayState {
        steps,
        pos: 0,
        fork_at: None,
    });
    state.lines.push(tui::ChatLine::Tool(format!(
        "REPLAY 0/{nsteps} — ←/→ bước · f fork tại đây · q thoát"
    )));
    let result = tui::run(&mut state, |_, _| {}, |_| {});
    if let Err(e) = result {
        eprintln!("harxes tui error: {e}");
        return;
    }
    let fork_at = state.replay.as_ref().and_then(|r| r.fork_at);
    if let Some(pos) = fork_at {
        if pos == 0 {
            println!("fork tại bước 0 — không có gì để giữ, bỏ qua");
            return;
        }
        let cut = ends[pos - 1];
        let fork_id = format!("{}-fork-{}", id, std::process::id());
        let forked = harxes_core_domain::ports::SessionRecord {
            id: fork_id.clone(),
            created_at: String::new(),
            transcript: record.transcript[..cut].to_vec(),
            turn_usage: vec![],
            title: None,
        };
        match store.save(&forked) {
            Ok(()) => println!(
                "forked {id} tại bước {pos} → {fork_id}\ntiếp tục bằng: harxes --resume {fork_id}"
            ),
            Err(e) => eprintln!("harxes : could not save fork : {e}"),
        }
    }
}

/// Compact one-line label for a tool invocation, e.g. "Bash: echo hi".
fn tool_preview(name: &str, args: &str) -> String {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        name.to_string()
    } else {
        format!("{name}: {}", trimmed.chars().take(80).collect::<String>())
    }
}

/// Ask the model to break a task into a checklist; returns parsed labels.
async fn generate_plan(
    agent: Arc<dyn AgentPort>,
    pid: &ProviderId,
    model: &str,
    task: &str,
) -> Vec<String> {
    let prompt = format!("Break this task into a concise checklist of 2-6 actionable subtasks. Return ONLY the subtasks, one per line, with no numbering, no markdown bullets, no intro or outro text.\n\nTask: {task}");
    match agent
        .run(
            pid,
            model,
            "You are a task planner.",
            &prompt,
            &harxes_app::usecases::agent_loop::LoopLimits::default(),
        )
        .await
    {
        Ok(out) => out
            .final_text
            .lines()
            .map(|l| {
                l.trim()
                    .trim_start_matches('-')
                    .trim_start_matches("*")
                    .trim()
                    .to_string()
            })
            .filter(|l| !l.is_empty())
            .collect(),
        Err(_) => vec![],
    }
}

/// Render the session as a self-contained dark-styled HTML page.
fn html_page(session: &str, meta: &str, body: &str) -> String {
    let esc_body = body
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let tmpl = r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Harxes session</title>
<style>
body{background:#0d1117;color:#e6edf3;font-family:system-ui,sans-serif;max-width:820px;margin:40px auto;padding:0 20px}
h1{color:#58a6ff}h2{color:#79c0ff}pre{background:#161b22;padding:12px;border-radius:8px;overflow-x:auto}
code{background:#161b22;padding:2px 5px;border-radius:4px}blockquote{border-left:3px solid #30363d;margin-left:0;padding-left:14px}
</style></head><body>
<h1>Harxes session</h1>
<p><strong>session:</strong> {session}</p>
<hr>
<h2>Metadata</h2><div>{meta}</div>
<h2>Transcript</h2><pre>{esc_body}</pre>
</body></html>"#;
    tmpl.replace("{session}", session)
        .replace("{meta}", meta)
        .replace("{esc_body}", &esc_body)
}

/// Modern ASCII-art welcome banner shown when the TUI starts.
fn welcome_banner() -> String {
    let logo = r#"
       ___  __               
      / _ |/ /__  ____ ___   
     / __ / / _ \/ __ `__ \ 
    /_/ |_/_/\___/\_/ /_/ /_/
"#;
    format!("{}\n\n  Harxes v{} — a Rust coding agent that plans, runs tools and remembers.\n  \n  Type a task below and press Enter, or use commands:\n  /plan <task>   break a task into a checklist\n  /theme         switch light/dark\n  /export F      save session (markdown or HTML)\n  /resume <id>   load a past session\n  /help          all commands", logo, env!("CARGO_PKG_VERSION"))
}

/// Rough per-1k-token pricing estimate (USD) for common models.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_steps_groups_messages_and_marks_ends() {
        use harxes_core_domain::domain::value_objects::ToolCall;
        let mut assistant = Message::assistant_with_tools(vec![ToolCall {
            id: "c1".into(),
            name: "Bash".into(),
            arguments: "ls".into(),
        }]);
        assistant.content = "running ls".into();
        let transcript = vec![
            Message::new(Role::System, "sys"),
            Message::new(Role::User, "hi"),
            assistant,
            Message::tool_result("c1".to_string(), "a.txt\nb.txt".to_string()),
            Message::new(Role::Assistant, "done"),
        ];
        let (steps, ends) = transcript_steps(&transcript);
        // user, assistant+tool, final assistant — system and raw tool results fold in.
        assert_eq!(steps.len(), 3);
        assert_eq!(ends, vec![2, 3, 5]);
        // the tool call pairs with its output as a block
        assert!(steps[1].iter().any(|l| matches!(
            l,
            tui::ChatLine::ToolBlock { summary, body }
                if summary.contains("Bash") && body.len() == 2
        )));
        // forking after step 2 keeps messages up to index 3 (ends[1])
        assert_eq!(&transcript[..ends[1]].len(), &3);
    }

    #[test]
    fn file_mentions_attach_existing_files_only() {
        let dir = std::env::temp_dir().join(format!("harxes-mention-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "hello attachment").unwrap();
        let prompt = format!("summarize @{} and @missing.file", file.display());
        let (expanded, attached) = expand_file_mentions(&prompt);
        assert_eq!(attached.len(), 1);
        assert!(expanded.contains("hello attachment"));
        assert!(expanded.contains("[attached file:"));
        assert!(!expanded.contains("missing.file]"));
    }

    #[test]
    fn tool_preview_formats() {
        assert_eq!(tool_preview("Bash", "echo hi"), "Bash: echo hi");
        assert_eq!(tool_preview("Read", ""), "Read");
        // long args truncated
        let long = "x".repeat(200);
        let p = tool_preview("Write", &long);
        assert!(p.len() < 100);
    }
}
