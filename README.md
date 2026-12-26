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
| Multi-provider | GitHub Copilot, ChatGPT and OpenRouter by signing in; Claude, OpenAI and Gemini by API key; LiteLLM and any OpenAI-compatible endpoint. `/provider` swaps mid-session. |
| Offline | Harxes runs a model itself: no key, no account, no internet, no other program. `harxes-cli --local setup` gets the engine (llama.cpp, about 18 MB; Apple Silicon and Linux), `--local get OWNER/NAME` a model from Hugging Face, `--local add FILE` takes in a `.gguf` file you have. Both show the size and ask first, and check what arrived. Then `/provider local`. The same works inside the apps with `/local`, and in VS Code with "Models on This Computer". Ollama and LM Studio work too if you prefer them. Web search and image making are off. `ggml-org/gpt-oss-20b-GGUF` (12 GB) did 5 of 5 small coding tasks on a 32 GB Mac, about four times slower than Claude Code; a 4B model did 2 of 5. |
| Hard budget | `--budget 2` / `/budget 2`: real per-model pricing, the loop stops mid-run at the cap, warns at 80%. Unknown models priced at the highest tier. |
| Session replay & fork | `harxes --replay <id>` steps through a session; `f` forks at any step into a resumable session. |
| Parallel tools & subagents | Tool calls in one turn run concurrently; the `Agent` tool spawns isolated subagents that inherit the remaining budget. |
| Web | `Fetch` reads a page as text and `WebSearch` searches without a key. Both ask first; allow a site once or always. |
| Plugins | `harxes-cli --plugin add owner/repo` (or `/plugin add`) installs commands, skills, agents, hooks and MCP servers from a plugin made for Claude Code, after showing what it runs. Hooks run around tools, when a chat starts, with each message and after each reply; others, and language servers, are left out, and it says so. Agents do not work with Copilot yet. |
| Coming from Claude Code | `CLAUDE.md`, `.claude/skills`, `.claude/commands` and `.claude/agents` are read as they are. |
| Images | Once OpenRouter is connected, the agent can make images and change existing ones with any provider, saved in the project. It asks before each, says what it cost, and never replaces a file. Choose the model with `image_model` in `~/.harxes/config.json`. (OpenAI does not let other apps make images on a ChatGPT plan.) |
| Notebooks | `.ipynb` files are read and edited cell by cell; outputs of other cells are kept. |
| MCP | `.harxes/mcp.json` (or `~/.harxes/mcp.json`) plugs MCP servers, local or remote, into every provider path, Copilot included. A project's own servers start only after `/mcp allow`, and each tool asks before it runs. |
| Hooks | `hooks.pre_tool` / `hooks.post_tool` in config, each a list of `{"matcher": "Edit\|Write", "command": "..."}`. A failing pre-hook blocks the tool; what a failing post-hook prints goes to the model. |
| Command rules | `allowed_commands` and `denied_commands` take patterns such as `git push *`. Denied always wins, but it only sees commands written plainly. |
| Skills & commands | `.harxes/skills/<name>/SKILL.md` (progressive disclosure) and `.harxes/commands/<name>.md` → `/name args`. |
| Safety | Permission modes (ask, accept edits, plan, skip) and per-command allow lists, colored diffs, fail-closed approvals, workspace-confined writes, `/revert` file checkpoints, `/undo` transcript rollback. |

Reads `AGENTS.md` and `CLAUDE.md` for project conventions.

## Everyday use

The terminal and the desktop app share chats, settings and behaviour.

- `@file` attaches a file and `@dir/` a listing; `/` lists the commands.
- `Shift+Tab` switches between asking first, accepting edits and planning.
  Plain read-only commands (`ls`, `cat`, `git diff`, ...) never ask.
- Keep typing while a reply is running: messages queue and send in order.
- `Esc` stops a reply and keeps the finished steps. `/undo` takes back a
  message, `/revert` the agent's last file change.
- Contexts over 80% full are compacted automatically; `/compact` does it now.
- `harxes-cli -c` continues the latest chat, `--resume` picks one.
- Images: paste them (`⌘V` in the app, `Ctrl+V` in the terminal), drop files on
  the window, or name one as `@shot.png`. A copy is kept in `~/.harxes/images`,
  also after its chat is deleted.
- Scripts: `git diff | harxes "review this" --json` prints one JSON object and
  exits with 1 on failure. `--yes` approves every step.
- Terminal: `Ctrl+O` shows full tool output, drag to copy, `/help` for keys.
- Desktop: several chats run at once; `⌘D` reviews uncommitted changes.
- Events log to `~/.harxes/sessions/<id>.events.jsonl` for audit and tooling
  (terminal chats).

### Commands and the sandbox

On macOS and Linux (with `bubblewrap` installed) a command that would need your
approval is tried in a sandbox first, and you are asked only when it needs more:

- on macOS a program that uses `HTTPS_PROXY` (most do) reaches a site once you
  allow it, and nothing else; on Linux there is no network at all;
- no access to the keychain, clipboard or other programs;
- your home folder is hidden except for the project and installed toolchains,
  and variables that look like keys or tokens are removed;
- in "Ask first" and "Plan" nothing can be written; in "Accept edits" only the
  project can, without its git hooks, git config and editor or agent settings.

Commands you always allow, and everything in "Skip approvals", run without it.
So do hooks and MCP servers. Turn it off with `"sandbox": false` in
`~/.harxes/config.json`. It limits accidents and unseen changes; for code you
do not trust at all, use a virtual machine.

### Going back

Before each message the project's files are remembered, so `/rewind` puts back
everything the last message changed, also by commands; again, and it goes back
one more. This needs Git installed, but not a Git project, and never touches
your own history. Ignored files are left out. The copies stay on this computer,
in `~/.harxes/checkpoints`, for about a month.

### In your editor

VS Code has its own extension: see [editors/vscode](editors/vscode/README.md).

Zed, JetBrains and other editors that speak the
[Agent Client Protocol](https://agentclientprotocol.com) can start Harxes
themselves. The command is `harxes-cli --acp`; in Zed's settings:

```json
{ "agent_servers": { "Harxes": { "type": "custom", "command": "/path/to/harxes-cli", "args": ["--acp"] } } }
```

MCP servers an editor offers are used too.

## Configuration

`~/.harxes/config.json` — providers, `allowed_commands`, hooks, themes, and
`fallback_models` (models of the same provider to try when the chosen one keeps
failing; not used with Copilot).

### Connecting to a provider

Type `/login`, or open Settings in the desktop app.

| Provider | How |
|---|---|
| GitHub Copilot | Sign in with GitHub: enter a code on github.com. No `gh` needed; an existing `gh` sign-in is used too |
| ChatGPT | Continue with ChatGPT in the browser; uses your plan. OpenAI does not allow this on every plan, and its page says so |
| OpenRouter | Sign in in the browser, or a key |
| Claude, OpenAI, Gemini | API key. Anthropic and Google do not let other apps use a Claude or Gemini CLI account |
| This computer (`local`) | The engine and a model, see Offline above. Each open Harxes loads its own copy of the model |
| Ollama, LM Studio | Nothing. The server has to be running and have a model that can use tools |
| LiteLLM | Proxy address and virtual key, or the proxy's single sign-on. Models come from the proxy |

Keys and sign-ins are kept in the OS keychain. `ANTHROPIC_API_KEY`,
`OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY` and `LITELLM_API_KEY`
win over a saved key.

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
