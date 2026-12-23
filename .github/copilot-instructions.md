# Copilot Instructions for Harxes

## Build & Test Commands

**Build workspace:**
```bash
cargo build
```

**Run all unit tests:**
```bash
cargo test --lib
```

**Run specific test:**
```bash
cargo test --lib <test_name>
```

**Build and run CLI:**
```bash
cargo run --bin harxes -- <args>
```

## Architecture Overview

**Hexagonal (Clean) Architecture** via Cargo workspace. Core principle: `core-domain` has zero infra dependencies; `app` depends on ports; `infra-*` implements ports.

**Layer breakdown:**

- **`core-domain`** — Domain entities, value objects (`Message`, `Role`, `ProviderId`, `ModelId`, `TokenUsage`, `PermissionPolicy`, `ToolCall`, `ToolResult`), and ports (abstract interfaces).
- **`app`** — Usecases (`AgentRunner::run_turn()`, `AgentLoop`), services (`ProviderRegistry` static registry), and composition-root ports (agent, config, session).
- **`infra-auth`** — Reads API keys from environment variables.
- **`infra-llm`** — LLM adapter implementations (HTTP clients for Anthropic, OpenAI via `reqwest`).
- **`infra-shell`** — Executes shell commands via Tokio runtime.
- **`infra-fs`** — Filesystem reads/writes with `ContextStore` for safe scoped access.
- **`infra-session`** — Persists session state to JSON files on disk.
- **`cli`** — Composition root (`compose.rs`), TUI renderer (`tui.rs`), and argument parsing via `clap`.

**Data flow for a turn:** CLI args → composition root wires infra adapters → LLM adapter takes user message + prior history → returns streamed response with token usage → AgentRunner appends to session.

## Key Conventions

### Domain Modeling

- **Value Objects** live in `core-domain/src/domain/value_objects/`. Thin, immutable, derive `Debug, Clone` often with newtype wrapper (`ProviderId(String)`).
- **Entities** in `core-domain/src/domain/entities/` contain business logic (`Agent`, `Tool`).
- **Enums** for domain concepts: `Role::System | Role::User | Role::Assistant`, `ToolKind::Bash | ToolKind::Read | ToolKind::Write`, `FsOp::Read | FsOp::Write`.

### Error Handling

- Use `thiserror` for custom error types; leverage `#[from]` derives.
- Core domain and app return `Result<T, DomainError>` (domain-specific); infra layers return `Result<T, anyhow::Error>`.
- Ports raise `anyhow::Error` and are wrapped at app boundary.

### Async/Concurrency

- Use `tokio` runtime (features `full` workspace-wide).
- Ports are `async` trait methods (`async-trait`).
- JSON session store reads/writes synchronously (simple file I/O).

### Tool System

- **Tool definition** in `core-domain/src/domain/entities/tool.rs`: `ToolKind` enum, `Tool` struct with metadata.
- **Tool protocol** parsing in `core-domain/src/domain/services/tool_protocol.rs`: `parse_json_bash_args()`, `parse_plain_string_fallback()`.
- **Tool calls** represented as `ToolCall` (ID, args) → `ToolResult` (exit code, stdout, stderr).
- Bash commands subject to `PermissionPolicy` checks via `PermissionDeciderPort`.

### Permission & Safety

- Filesystem operations gated by `PermissionPolicy` (allow/deny paths and ops).
- Default: read-only unless explicitly allowed via config.
- Tool execution logged via `ToolObserverPort` for audit trails.

### Testing

- Unit tests co-located in same file (see `#[cfg(test)] mod tests` blocks).
- Mock ports use `anyhow` for error propagation in test fixtures.
- Core domain and app tests cover logic; infra stubs are minimal.

### Serialization

- Use `serde` + `serde_json` (workspace-wide); JSON session files.
- Preserve insertion order with `serde_json::json!()`.

### Session & Context

- Sessions carry `AgentConfig` (model, provider) and message history (`Vec<Message>`).
- Context window budget managed by `ContextWindow` (value object in core-domain) — truncates oldest messages when over limit.
- Sessions persisted to `~/.harxes/sessions/<id>.json` by `JsonSessionStore`.

## Project State & Next Steps

**Current phase:** Baseline (core-domain, app, infra stubs compile clean). **Next phase:** LLM adapters + one-shot CLI prompt (see `docs/AGENTS.md` for detailed milestone).

When working on LLM adapters:
- Ensure `crates/infra-llm/src/lib.rs` declares `pub mod providers;` for modules to compile.
- Map provider format (Anthropic messages vs OpenAI chat) in adapter layer.
- Parse token usage (`usage.input_tokens`, `usage.output_tokens`) from each provider's response.
- Handle HTTP errors (rate limit, auth) gracefully; return `anyhow::Error`.

## Reference Documents

- `docs/AGENTS.md` — Current state snapshot and Phase 1 milestone.
- `docs/ROADMAP.md` — Long-term vision (Phases 1–5).
- `crates/*/src/` — Inline comments in critical files (composition root, tool protocol, ports).
