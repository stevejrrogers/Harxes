# Harxes for VS Code

Chat with Harxes beside your code, on GitHub Copilot, ChatGPT, Claude, Gemini,
OpenRouter, LiteLLM or your own endpoint.

- Every proposed change opens as a normal VS Code diff. Accept or reject it
  there (⌘Enter, ⌘Backspace) or in the chat, or type in the diff first: your
  version is what gets written, and the agent is told.
- "Restore files" on any message puts the project back to before it, including
  what commands changed. "Review Everything This Chat Changed" shows it all.
- ↶ above a diff leaves out the change at the cursor and keeps the rest.
- In Plan mode the plan opens as a document: comment on its lines, send the
  comments back, or build it.
- The agent can look at the Problems panel, and at your terminal if you allow it.
- "MCP Servers" and "Plugins" in the chat's menu add, check and remove them.
- New errors in the files a reply changed are pointed out, with a button to fix
  them.
- Chats run side by side, in the side bar and in editor tabs.
- The code you select goes along with your message. ⌘K H asks about it.
- "Fix with Harxes" is in the light bulb of every error and warning.
- `@` mentions a file, `/` runs a command, and images can be pasted.
- Write the next message while a reply is running; it is sent afterwards.
- Chats are the same ones as in the terminal and the desktop app.

On Windows and Linux use Ctrl instead of ⌘.

## Install

Build `harxes-cli` (`cargo build --release`) and put it on your PATH, or set
`harxes.path` in Settings. Then:

```bash
./package.sh
code --install-extension harxes.vsix
```

## Test

```bash
node --test          # Markdown, colours and diffs
host-test/run.sh     # the whole extension, in a VS Code window of its own
```

There is nothing to install or compile: it is plain JavaScript without
dependencies.
