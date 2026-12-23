# Harxes — Dev Notes for Future Agents

## Current product

Harxes is a Rust desktop assistant with separate Chat and Code modes, a CLI, provider
settings, workspace-scoped file operations, and an approval-gated shell.

- `core-domain` contains entities, value objects, and ports; keep it free of infra dependencies.
- `app` implements the agent turn and tool loops through ports.
- `infra-*` crates implement LLM, auth, filesystem, shell, and session adapters.
- `crates/cli/src/compose.rs` is the composition root.
- `crates/cli/src/bin/harxes-desktop.rs` contains desktop UI and settings.
- `crates/cli/src/copilot.rs` adapts the official Copilot SDK and its custom workspace tools.

## Provider authentication

- GitHub Copilot uses the official Copilot SDK. It can use credentials from GitHub CLI
  (`gh auth login`) or the SDK's existing Copilot CLI login; Settings can launch GitHub CLI's
  browser/device login without asking the user for an OAuth Client ID. Harxes displays the
  one-time device code while GitHub CLI opens the browser, then refreshes the connected state
  after authorization. GitHub CLI manages its own credential storage; Harxes does not copy its token.
- Anthropic, OpenAI, LiteLLM, and custom OpenAI-compatible endpoints use API keys when required.
- Saved API keys are stored in the OS credential store, not `config.json`.

## Workspace and permissions

- Code-mode filesystem tools are confined to the selected workspace, including symlink checks.
- Search is workspace-scoped, bounded, and skips symlinks, generated directories, binary files,
  and oversized files. File edits show a diff and require approval; edits are rejected if the
  file changes while approval is pending.
- Shell commands run with the workspace as their working directory and require approval.
- Shell execution is not an OS-level sandbox; an approved command may access paths outside the
  workspace. Keep this limitation explicit in UI and documentation.
- Copilot custom file writes and shell commands use the same approval gate.

## Build and tests

```bash
cargo build
cargo test --lib
cargo test -p harxes-cli --bins
cargo run --bin harxes -- <args>
```

## Next work

The ordered product roadmap is in `docs/HARXES-PLAN.md`. Finish and validate one roadmap item
before starting the next; preserve workspace restrictions and explicit approval for shell/write
operations throughout.
