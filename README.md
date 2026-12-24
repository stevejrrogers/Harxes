# Harxes

A Rust coding agent with two first-class UIs — a ratatui terminal UI and a
native egui desktop app — sharing one hexagonal core. Provider-agnostic,
budget-aware, replayable.

```bash
cargo build --release
./target/release/harxes-cli            # TUI
./target/release/harxes-desktop        # desktop app
./target/release/harxes-cli "fix the failing test" --provider copilot --yes   # one-shot
```

## Why Harxes

| | |
|---|---|
| Multi-provider | Anthropic, OpenAI, GitHub Copilot (official SDK), any OpenAI-compatible endpoint (LiteLLM, local). `/provider` swaps mid-session. |
| Hard budget | `--budget 2` / `/budget 2`: real per-model pricing, the loop stops mid-run at the cap, warns at 80%. Unknown models priced at the highest tier. |
| Session replay & fork | `harxes --replay <id>` steps through a session; `f` forks at any step into a resumable session. |
| Parallel tools & subagents | Tool calls in one turn run concurrently; the `Agent` tool spawns isolated subagents that inherit the remaining budget. |
| MCP | `.harxes/mcp.json` (or `~/.harxes/mcp.json`) plugs stdio MCP servers into every provider path, Copilot included. |
| Hooks | `pre_tool_hook` / `post_tool_hook` in config; a non-zero pre-hook exit blocks the tool. |
| Skills & commands | `.harxes/skills/<name>/SKILL.md` (progressive disclosure) and `.harxes/commands/<name>.md` → `/name args`. |
| Safety | 4-level permission prompts (once / session / always / deny) with colored diffs, fail-closed approvals, workspace-confined writes, `/revert` file checkpoints, `/undo` transcript rollback. |

Reads `AGENTS.md` (falls back to `CLAUDE.md`) for project conventions.

## Everyday use

- `@file` fuzzy-attach, `@dir/` attaches a listing; auto-compaction at 80% context.
- `/resume` picker, `/sessions` with real per-session cost, `/cost` per-turn table.
- `Esc` cancels a turn; `Ctrl+O` expands tool output; streaming by default.
- Events log to `~/.harxes/sessions/<id>.events.jsonl` for audit/tooling.

## Configuration

`~/.harxes/config.json` — providers, `allowed_commands`, hooks, desktop theme.
API keys come from env vars (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`) or the OS
keychain; Copilot uses `gh auth login`.

MCP example (browser control via Playwright):

```json
{"servers": {"browser": {"command": "npx", "args": ["-y", "@playwright/mcp@latest", "--headless"]}}}
```

## Development

```bash
cargo test --workspace     # 100+ unit/integration tests, no network
cargo clippy --all-targets # CI enforces -D warnings
sh tool/check_layers.sh    # hexagonal layer rules, enforced in CI
```

Architecture and roadmap live in [SPEC.md](SPEC.md); the measured comparison
against Claude Code is in [docs/versus.md](docs/versus.md) (12/12 tasks).
