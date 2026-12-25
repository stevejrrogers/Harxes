# Harxes for VS Code

Chat with Harxes beside your code, on GitHub Copilot, ChatGPT, Claude, Gemini,
OpenRouter, LiteLLM or your own endpoint.

- Every proposed change opens as a normal VS Code diff. Accept or reject it
  there (⌘Enter, ⌘Backspace) or in the chat.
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
