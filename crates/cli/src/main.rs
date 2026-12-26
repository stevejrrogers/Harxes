//! `harxes` CLI entrypoint.
//!
//! Composition root for the hexagonal application: wires real infrastructure
//! adapters into the application ports, then either runs a one-shot prompt or
//! opens the terminal UI.

mod acp;
mod chat;
mod compose;
#[allow(dead_code)]
mod copilot;
mod mcp;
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
    /// Run this prompt and exit; omit for the interactive app. Text piped in
    /// is added to it, and `-` means only the piped text.
    #[arg(value_name = "PROMPT")]
    prompt: Option<String>,

    /// Provider id to use (e.g. anthropic|openai|litellm|copilot, or local to work offline).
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

    /// Print the result of a prompt as one JSON object.
    #[arg(long, requires = "prompt")]
    json: bool,

    /// Serve an editor over stdin and stdout, with the Agent Client Protocol.
    #[arg(long, conflicts_with = "prompt")]
    acp: bool,

    /// Leave out your own skills, commands, agents, plugins, hooks and MCP
    /// servers.
    #[arg(long)]
    plain: bool,

    /// Models that run on this computer, without another program: `setup` gets
    /// the engine, `get OWNER/NAME [FILE]` a model from Hugging Face, `add
    /// FILE` takes in one you have; also `list` and `remove NAME`.
    #[arg(long, num_args = 1.., value_name = "ACTION")]
    local: Option<Vec<String>>,

    /// Plugins: `list`, `add SOURCE [NAME]` or `remove NAME`.
    #[arg(long, num_args = 0..=3, value_name = "ACTION", conflicts_with = "prompt")]
    plugin: Option<Vec<String>>,

    /// Session cost cap in USD; the agent loop stops before exceeding it.
    #[arg(long, value_name = "USD")]
    budget: Option<f64>,

    /// Replay a saved session step by step (←/→ to move, f to fork, q to quit).
    #[arg(long, value_name = "SESSION_ID")]
    replay: Option<String>,
}

fn main() {
    let cli = Cli::parse();
    if cli.plain {
        // Before any thread starts.
        std::env::set_var(harxes_infra_fs::plugins::PLAIN, "1");
    }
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
    if let Some(words) = &cli.local {
        return exit_on_error(run_local(words, cli.yes));
    }
    if let Some(words) = &cli.plugin {
        return exit_on_error(run_plugin(words, cli.yes));
    }
    if cli.acp {
        return exit_on_error(acp::serve());
    }
    compose::ensure_project_scaffold();
    if let Some(prompt) = &cli.prompt {
        match compose::assemble(cli.provider.as_deref(), cli.base_url.as_deref()) {
            Ok(wiring) => {
                exit_on_error(piped_prompt(prompt).and_then(|p| run_one_shot(&wiring, &cli, &p)))
            }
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

/// Show what would be downloaded, and fetch it once the user agrees.
fn agreed(what: &harxes_infra_llm::store::Download, yes: bool) -> Result<(), String> {
    println!("{}", what.describe());
    if yes {
        return Ok(());
    }
    eprint!("Download it? [y/N] ");
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    match line.trim() {
        "y" | "Y" | "yes" => Ok(()),
        _ => Err("nothing was downloaded".into()),
    }
}

/// Manage the engine and the models of the provider `local`.
fn run_local(words: &[String], yes: bool) -> Result<(), String> {
    use harxes_infra_llm::store;
    let home = compose::default_config_dir();
    let home = std::path::Path::new(&home);
    let runtime = tokio::runtime::Runtime::new().map_err(|error| error.to_string())?;
    let progress = |total: u64| {
        let shown = std::cell::Cell::new(0);
        move |got: u64| {
            let percent = got * 100 / total.max(1);
            if percent > shown.get() {
                shown.set(percent);
                eprint!("\r{percent}% of {}", store::size(total));
            }
        }
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words[..] {
        ["setup"] => {
            let what = runtime.block_on(store::engine_download())?;
            agreed(&what, yes)?;
            runtime.block_on(store::fetch_engine(home, &what, progress(what.size)))?;
            println!("\nThe engine is ready.");
        }
        ["get", repository, ref file @ ..] if file.len() < 2 => {
            let file = file.first().copied();
            let what = runtime.block_on(store::model_download(repository, file))?;
            agreed(&what, yes)?;
            let name = runtime.block_on(store::fetch_model(home, &what, progress(what.size)))?;
            println!("\nUse it with: harxes-cli --provider local --model {name}");
        }
        ["add", file] => {
            let name = store::add(home, std::path::Path::new(file))?;
            println!("Use it with: harxes-cli --provider local --model {name}");
        }
        ["remove", name] => {
            store::remove(home, name)?;
            println!("Removed {name}.");
        }
        ["list"] => {
            match store::engine(home) {
                Some(engine) => println!("Engine: {}", engine.display()),
                None => println!("Engine: missing, get it with `harxes-cli --local setup`"),
            }
            let models = store::models(home);
            if models.is_empty() {
                println!("No models yet.");
            }
            for (name, file) in models {
                let bytes = std::fs::metadata(file).map_or(0, |file| file.len());
                println!("{name}  {}", store::size(bytes));
            }
        }
        _ => return Err("use setup, get OWNER/NAME [FILE], add FILE, list or remove NAME".into()),
    }
    Ok(())
}

/// Manage plugins. One is installed after the user has seen what it runs.
fn run_plugin(words: &[String], yes: bool) -> Result<(), String> {
    let (text, _) = compose::plugin_command(&words.join(" "))?;
    println!("{}", text.replace("**", "").replace('`', ""));
    if words.first().is_some_and(|word| word == "add") {
        if !yes {
            eprint!(
                "\nIts hooks and servers run on your computer outside the sandbox. Install? [y/N] "
            );
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            if !matches!(line.trim(), "y" | "Y" | "yes") {
                return Err("not installed".into());
            }
        }
        println!("{}", compose::plugin_command("allow")?.0);
    }
    Ok(())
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
        Err(_) => "claude-sonnet-5-6".to_string(),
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

/// The prompt, with what was piped in.
fn piped_prompt(prompt: &str) -> Result<String, String> {
    use std::io::{IsTerminal, Read};
    let mut piped = String::new();
    let mut input = std::io::stdin();
    // Only a pipe or file: other kinds of input may never end.
    if !input.is_terminal() && stdin_has_content() {
        input
            .read_to_string(&mut piped)
            .map_err(|error| format!("could not read the piped text: {error}"))?;
    }
    match (prompt, piped.trim()) {
        ("-", "") => Err("nothing was piped in".into()),
        ("-", piped) => Ok(piped.to_string()),
        (prompt, "") => Ok(prompt.to_string()),
        (prompt, piped) => Ok(format!("{prompt}\n\n{piped}")),
    }
}

#[cfg(unix)]
fn stdin_has_content() -> bool {
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;
    let handle = std::io::stdin().as_fd().try_clone_to_owned();
    let kind = handle.and_then(|handle| std::fs::File::from(handle).metadata());
    kind.is_ok_and(|kind| kind.file_type().is_fifo() || kind.is_file())
}

#[cfg(not(unix))]
fn stdin_has_content() -> bool {
    true
}

fn run_one_shot(wiring: &compose::Wiring, cli: &Cli, prompt: &str) -> Result<(), String> {
    let pid = make_pid(wiring);
    let mut model = resolve_model(wiring, cli);
    let mut limits = wiring.limits.clone();
    limits.budget.max_cost_usd = cli.budget;
    let started = std::time::Instant::now();
    let approver_done = spawn_one_shot_approver(wiring.approval_gate.clone(), cli.yes);
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|error| format!("failed to start runtime: {error}"))?;
    if model.is_empty() {
        // Only the server knows its models; the first one will do.
        let known = runtime.block_on(wiring.agent.models())?;
        let first = known.into_iter().next();
        model = first.ok_or("no model was found; name one with --model")?.0;
    }
    limits.context_window_tokens = ui::context_window(&model) * 85 / 100;
    let root = std::env::current_dir().unwrap_or_default();
    let context = ContextStore::new(root.join(".harxes")).build_context_block("one-shot");
    let system = workflow::system_prompt(Some(&root), &context, "");
    let hooks = compose::message_hooks(Some(&root));
    let said = runtime.block_on(hooks.on_message("one-shot", prompt, Some("startup")));
    let said = said.map_err(|reason| format!("a hook refused this message: {reason}"))?;
    let mut prompt = prompt.to_string();
    if let Some(outline) = workflow::project_outline(&root) {
        prompt.push_str(&workflow::attachment(
            "list of the project's files",
            &outline,
        ));
    }
    if !said.is_empty() {
        prompt.push_str(&workflow::attachment("from hooks", &said));
    }
    let result = runtime.block_on(wiring.agent.run(&pid, &model, &system, &prompt, &limits));
    approver_done.store(true, std::sync::atomic::Ordering::Relaxed);
    let stopped = result.as_ref().ok().and_then(|out| {
        out.stopped_by_budget.clone().or(out
            .truncated_by_guardrail
            .then(|| format!("stopped after {} steps", out.iterations)))
    });
    if cli.json {
        let mut report = serde_json::json!({
            "ok": result.is_ok() && stopped.is_none(),
            "model": model,
            "seconds": started.elapsed().as_secs_f64(),
        });
        match &result {
            Ok(out) => {
                report["result"] = out.final_text.clone().into();
                report["steps"] = out.iterations.into();
                report["input_tokens"] = out.input_tokens.into();
                report["output_tokens"] = out.output_tokens.into();
                // A plan is not charged by the token.
                let billed = out.cost_usd.filter(|_| pid.as_str() != "chatgpt");
                report["cost_usd"] = billed.into();
                report["stopped"] = stopped.clone().into();
            }
            Err(error) => report["error"] = error.to_string().into(),
        }
        println!("{report}");
        if report["ok"] != true {
            std::process::exit(1);
        }
        return Ok(());
    }
    let out = result.map_err(|error| error.to_string())?;
    println!("{}", ui::render_assistant(&out.final_text));
    stopped.map_or(Ok(()), Err)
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
        workspace: record.workspace,
    };
    store
        .save(&fork)
        .map_err(|error| format!("could not save the fork: {error}"))?;
    println!("Forked. Continue with: harxes-cli --resume {}", fork.id);
    Ok(())
}
