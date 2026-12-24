//! `harxes` CLI entrypoint.
//!
//! Composition root for the hexagonal application: wires real infrastructure
//! adapters into the application ports, then either runs a one-shot prompt or
//! opens the terminal UI.

mod chat;
mod compose;
#[allow(dead_code)]
mod copilot;
mod md;
mod steps;
mod tui;
mod ui;
mod workflow;

use clap::Parser;
use harxes_core_domain::domain::value_objects::ProviderId;
use harxes_core_domain::ports::{ConfigStorePort, SessionRecord, SessionStorePort};
use harxes_infra_fs::context::ContextStore;
use harxes_infra_session::{JsonConfigStore, JsonSessionStore};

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

    /// Continue the most recent session.
    #[arg(long = "continue", short = 'c', conflicts_with = "resume")]
    continue_latest: bool,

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
    if cli.providers {
        for provider in compose::available_providers() {
            println!("{provider}");
        }
        return;
    }
    if cli.list {
        list_sessions();
        return;
    }
    if let Some(id) = &cli.replay {
        return exit_on_error(run_replay(id));
    }
    // Create the standard agent-scoped project structure (AGENTS.md + .harxes/)
    // that is shared with other AI agents, before any work begins.
    compose::ensure_project_scaffold();
    if let Some(prompt) = &cli.prompt {
        match compose::assemble(cli.provider.as_deref(), cli.base_url.as_deref()) {
            Ok(wiring) => run_one_shot(&wiring, &cli, prompt),
            Err(error) => exit_on_error(Err(error)),
        }
        return;
    }
    let resume = match cli.resume {
        _ if cli.continue_latest => tui::Resume::Latest,
        None => tui::Resume::No,
        Some(id) if id.is_empty() => tui::Resume::Pick,
        Some(id) => tui::Resume::Id(id),
    };
    exit_on_error(tui::run(tui::Options {
        provider: cli.provider,
        model: cli.model,
        base_url: cli.base_url,
        budget: cli.budget,
        resume,
    }));
}

fn exit_on_error(result: Result<(), String>) {
    if let Err(error) = result {
        eprintln!("harxes: {error}");
        std::process::exit(1);
    }
}

fn list_sessions() {
    let store = JsonSessionStore::new(compose::default_config_dir());
    let ids = store.list();
    if ids.is_empty() {
        println!("no saved sessions");
    }
    for id in ids {
        let title = store
            .load(&id)
            .map(|record| workflow::session_title(&record).replace('\n', " "))
            .unwrap_or_default();
        println!("{id}  {title}");
    }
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
            let root = std::env::current_dir().unwrap_or_default();
            let context = ContextStore::new(root.join(".harxes")).build_context_block("one-shot");
            let system = workflow::system_prompt(Some(&root), &context, "");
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

/// `harxes --replay <id>`: step through a saved session. `f` forks it at the
/// current step into a new session that can be resumed.
fn run_replay(id: &str) -> Result<(), String> {
    let store = JsonSessionStore::new(compose::default_config_dir());
    let record = store
        .load(id)
        .ok_or_else(|| format!("no saved session {id}"))?;
    let Some(length) = tui::replay(&record)? else {
        return Ok(());
    };
    let fork = SessionRecord {
        id: format!("{id}-fork-{}", std::process::id()),
        created_at: String::new(),
        transcript: record.transcript[..length].to_vec(),
        turn_usage: vec![],
        title: None,
    };
    store
        .save(&fork)
        .map_err(|error| format!("could not save the fork: {error}"))?;
    println!("Forked. Continue with: harxes-cli --resume {}", fork.id);
    Ok(())
}
