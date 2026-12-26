// The editor's side of Harxes: the chat panel, reviewing changes as diffs,
// and sending selected code. The agent itself is `harxes-cli --acp`.
'use strict';
const vscode = require('vscode');
const crypto = require('crypto');
const path = require('path');
const { Agent, findProgram } = require('./agent');

const SIGN_IN_FIRST = -32000;
const DIFF = 'harxes-diff';

/** One conversation, with everything the panel was told, to show it again. */
class Chat {
  constructor() {
    this.id = undefined;
    this.log = [];
    this.options = [];
    this.commands = [];
    this.title = 'New chat';
    this.busy = false;
    this.queue = [];
    this.usage = undefined;
    // Whether the running agent knows this chat.
    this.open = false;
  }
}

/** Files that exist only here: the two sides of a proposed change. */
class Documents {
  constructor() {
    this.files = new Map();
    this.changed = new vscode.EventEmitter();
    this.onDidChangeFile = this.changed.event;
  }

  /** The path at the end picks the language and the name shown. */
  add(name, key, text, editable = false) {
    const uri = vscode.Uri.from({ scheme: DIFF, path: name, query: key });
    const bytes = Buffer.from(text);
    this.files.set(uri.toString(), { bytes, editable, time: Date.now(), start: undefined });
    return uri;
  }

  file(uri) {
    const file = this.files.get(uri.toString());
    if (!file) throw vscode.FileSystemError.FileNotFound(uri);
    return file;
  }

  /** What the user made of a proposal. Undefined when it is unchanged. */
  async edited(uri) {
    const file = uri && this.files.get(uri.toString());
    const document = uri && vscode.workspace.textDocuments.find((one) => one.uri.toString() === uri.toString());
    if (!file?.editable || !document) return undefined;
    const text = document.getText();
    // Saved, or closing it would ask what to do with it.
    if (document.isDirty) await document.save();
    return file.start === undefined || text === file.start ? undefined : text;
  }

  opened(document) {
    const file = this.files.get(document.uri.toString());
    if (file) file.start ??= document.getText();
  }

  watch() {
    return { dispose() {} };
  }

  stat(uri) {
    const { bytes, editable, time } = this.file(uri);
    const permissions = editable ? undefined : vscode.FilePermission.Readonly;
    return { type: vscode.FileType.File, ctime: time, mtime: time, size: bytes.length, permissions };
  }

  readFile(uri) {
    return this.file(uri).bytes;
  }

  writeFile(uri, bytes) {
    const file = this.file(uri);
    if (!file.editable) throw vscode.FileSystemError.NoPermissions(uri);
    Object.assign(file, { bytes, time: Date.now() });
    this.changed.fire([{ type: vscode.FileChangeType.Changed, uri }]);
  }

  readDirectory() {
    return [];
  }

  createDirectory() {}

  delete(uri) {
    this.files.delete(uri.toString());
  }

  rename(uri) {
    throw vscode.FileSystemError.NoPermissions(uri);
  }
}

/** The latest commands in the terminal and what they printed. */
class TerminalLog {
  constructor() {
    this.commands = [];
  }

  async watch({ execution, terminal }) {
    const entry = { command: execution.commandLine.value, terminal: terminal.name, output: '', code: undefined, execution };
    this.commands = [...this.commands, entry].slice(-10);
    for await (const part of execution.read()) {
      // The end tells most, also of an endless log.
      entry.output = (entry.output + part).slice(-20_000);
    }
  }

  ended({ execution, exitCode }) {
    const entry = this.commands.find((one) => one.execution === execution);
    if (entry) entry.code = exitCode ?? 'unknown';
  }

  text() {
    if (!this.commands.length) return 'No commands were run in the terminal since the editor started, or its shell does not report them.';
    return this.commands.map(({ command, terminal, output, code }) => {
      const state = code === undefined ? 'still running' : `exit code ${code}`;
      return `[${terminal}] $ ${command}  (${state})\n${plain(output).trim().slice(-6000)}`;
    }).join('\n\n');
  }
}

/** Terminal output without colours and cursor movements. */
const plain = (text) => text
  // eslint-disable-next-line no-control-regex
  .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[@-Z\\-_=>]/g, '')
  .replace(/\r+\n/g, '\n')
  .replace(/[^\n]*\r(?!\n)/g, '');

async function until(check) {
  for (let i = 0; i < 50; i++) {
    const found = check();
    if (found) return found;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  return undefined;
}

/** `npx -y "a b"` as a command and its arguments. */
function asCommand(line) {
  const parts = [...line.matchAll(/"([^"]*)"|'([^']*)'|(\S+)/g)].map((one) => one[1] ?? one[2] ?? one[3]);
  return { command: parts[0], args: parts.slice(1) };
}

function guessName(target) {
  const words = target.replace(/^https?:\/\/|@latest|\/mcp\/?$/g, '').split(/[^\w]+/);
  const common = ['npx', 'uvx', 'node', 'python', 'python3', 'mcp', 'server', 'y', 'www', 'api', 'com', 'dev', 'io', 'modelcontextprotocol', 'latest', ''];
  return words.find((word) => !common.includes(word.toLowerCase())) ?? 'server';
}

/** A place that shows a chat: the side bar, or an editor tab. */
class Pane {
  constructor(chat) {
    this.chat = chat;
    /** The view or panel, once it is on screen. */
    this.view = undefined;
  }

  tell(message) {
    this.view?.webview.postMessage(message);
  }
}

class Harxes {
  constructor(context) {
    this.context = context;
    this.side = new Pane(new Chat());
    this.panes = new Set([this.side]);
    /** The one used last; commands act on it. */
    this.pane = this.side;
    /** Chats that are open, by id: they go on working when another is shown. */
    this.chats = new Map();
    /** Questions waiting for an answer, by their id. */
    this.questions = new Map();
    this.documents = new Documents();
    this.terminal = new TerminalLog();
    /** Comments on plans. */
    this.threads = new Set();
    this.status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 90);
    this.status.command = 'harxes.focus';
    this.showStatus();
    this.status.show();
  }

  get chat() {
    return this.pane.chat;
  }

  get view() {
    return this.pane.view;
  }

  /** The place that shows this chat, if any. */
  paneOf(chat) {
    return [...this.panes].find((pane) => pane.chat === chat);
  }

  get folder() {
    return vscode.workspace.workspaceFolders?.find((folder) => folder.uri.scheme === 'file')?.uri
      .fsPath;
  }

  setting(name) {
    return vscode.workspace.getConfiguration('harxes').get(name);
  }

  // ---- The agent ----

  /** The running agent, started if needed. */
  start() {
    this.starting ??= this.launch().catch((error) => {
      this.starting = undefined;
      throw error;
    });
    return this.starting;
  }

  async launch() {
    if (!this.folder) throw new Error('Open a folder first: Harxes works on a project.');
    const program = findProgram(this.setting('path'), this.context.extensionPath);
    if (!program) {
      throw new Error('harxes-cli was not found. Install it, or set "harxes.path" in Settings.');
    }
    const agent = new Agent(program, this.folder, {
      notification: (method, params) => this.heard(method, params),
      request: (id, method, params) => {
        if (method === 'session/request_permission') this.asked(id, params);
        else if (method === '_harxes/tool') agent.respond(id, { text: this.tool(params) });
        else agent.refuse(id, `unknown method ${method}`);
      },
      closed: (reason) => this.stopped(reason),
    });
    this.agent = agent;
    await agent.request('initialize', {
      protocolVersion: 1,
      clientInfo: { name: 'harxes-vscode', version: this.context.extension.packageJSON.version },
      clientCapabilities: { session: { notices: {} } },
    });
    return agent;
  }

  stopped(reason) {
    this.starting = undefined;
    this.agent = undefined;
    for (const question of [...this.questions.values()]) this.forget(question);
    const shown = [...this.panes].map((pane) => pane.chat);
    for (const chat of new Set([...this.chats.values(), ...shown])) {
      chat.open = false;
      chat.busy = false;
    }
    for (const chat of shown) {
      this.record(chat, {
        type: 'error',
        text: `Harxes stopped: ${reason}. Your next message starts it again.`,
      });
    }
    this.showState();
  }

  /** Make sure the agent has this chat open. */
  async open(chat) {
    const agent = await this.start();
    if (chat.open) return agent;
    chat.opening ??= (async () => {
      const where = { cwd: this.folder, mcpServers: [] };
      const made = chat.id
        ? await agent.request('session/resume', { sessionId: chat.id, ...where })
        : await agent.request('session/new', where);
      chat.id ??= made.sessionId;
      chat.options = made.configOptions;
      chat.open = true;
      this.chats.set(chat.id, chat);
      // Said right after the reply, before this chat was known by its id.
      for (const update of this.early?.get(chat.id) ?? []) this.updated(chat, update);
      this.early?.delete(chat.id);
    })().finally(() => {
      chat.opening = undefined;
    });
    await chat.opening;
    this.showState();
    return agent;
  }

  heard(method, params) {
    if (method === 'session/update') {
      const chat = this.chats.get(params.sessionId);
      if (chat) return this.updated(chat, params.update);
      this.early ??= new Map();
      const early = this.early.get(params.sessionId) ?? [];
      this.early.set(params.sessionId, [...early, params.update]);
    } else if (method === '_harxes/answered') {
      const question = this.questions.get(params.id);
      if (question) this.forget(question);
    } else if (method === '_harxes/mcp_waiting') {
      this.askAboutServers(params.sessionId);
    } else if (method === '_harxes/local_progress') {
      this.downloading?.(params.percent);
    } else if (method === '_harxes/login_page') {
      vscode.env.openExternal(vscode.Uri.parse(params.url));
    } else if (method === '_harxes/login_code') {
      this.showCode(params.code, params.url);
    }
  }

  updated(chat, update) {
    switch (update.sessionUpdate) {
      case 'config_option_update':
        chat.options = update.configOptions;
        break;
      case 'current_mode_update': {
        const mode = chat.options.find((option) => option.id === 'mode');
        if (mode) mode.currentValue = update.currentModeId;
        break;
      }
      case 'available_commands_update':
        chat.commands = update.availableCommands;
        break;
      case 'session_info_update':
        chat.title = update.title ?? chat.title;
        break;
      case 'usage_update':
        chat.usage = update;
        break;
      default:
        return this.record(chat, { type: 'update', update });
    }
    this.showState();
  }

  // ---- The panel ----

  resolveWebviewView(view) {
    this.fill(this.side, view);
    view.onDidDispose(() => {
      this.side.view = undefined;
    });
  }

  fill(pane, view) {
    pane.view = view;
    const media = vscode.Uri.joinPath(this.context.extensionUri, 'media');
    view.webview.options = { enableScripts: true, localResourceRoots: [media] };
    view.webview.html = page(view.webview, media);
    view.webview.onDidReceiveMessage((message) => {
      // Only the user's own doing makes a pane the current one.
      if (!['ready', 'files'].includes(message.type)) this.pane = pane;
      Promise.resolve(this.fromPanel(message, pane)).catch((error) => this.failed(error, pane.chat));
    });
  }

  /** Show a chat in an editor tab, next to the code. */
  openTab(chat) {
    const known = this.paneOf(chat);
    if (known && known !== this.side) {
      this.pane = known;
      return known.view.reveal();
    }
    const pane = new Pane(chat);
    const panel = vscode.window.createWebviewPanel('harxes.tab', chat.title, vscode.ViewColumn.Beside, {
      enableFindWidget: true,
      retainContextWhenHidden: true,
    });
    panel.iconPath = vscode.Uri.joinPath(this.context.extensionUri, 'media', 'tab.svg');
    this.panes.add(pane);
    this.pane = pane;
    // One chat is shown in one place.
    if (known) this.show(new Chat(), known);
    this.fill(pane, panel);
    panel.onDidChangeViewState(() => {
      if (panel.active) this.pane = pane;
    });
    panel.onDidDispose(() => {
      this.panes.delete(pane);
      if (this.pane === pane) this.pane = this.side;
      this.showStatus();
    });
  }

  /** Add to a chat, and to the panel when it shows that chat. */
  record(chat, entry) {
    const last = chat.log.at(-1);
    const words = (one) =>
      one?.type === 'update' && one.update.sessionUpdate === 'agent_message_chunk';
    if (words(entry) && words(last) && last.update.messageId === entry.update.messageId) {
      // Kept as one piece, or a long reply would be thousands of them.
      const text = last.update.content.text + entry.update.content.text;
      chat.log[chat.log.length - 1] = {
        type: 'update',
        update: { ...last.update, content: { type: 'text', text } },
      };
    } else {
      chat.log.push(entry);
    }
    this.paneOf(chat)?.tell(entry);
  }

  show(chat, pane = this.pane) {
    pane.chat = chat;
    pane.tell({ type: 'reset', entries: chat.log });
    for (const question of this.questions.values()) {
      if (question.chat === chat) pane.tell(question.shown);
    }
    this.showState();
  }

  showState() {
    const selection = this.selection();
    for (const pane of this.panes) {
      const { options, commands, busy, queue, usage, title } = pane.chat;
      pane.tell({
        type: 'state',
        options,
        commands,
        busy,
        queue: queue.map((message) => message.text),
        usage,
        folder: Boolean(this.folder),
        selection,
      });
      if (!pane.view) continue;
      if (pane === this.side) pane.view.description = title === 'New chat' ? undefined : title;
      else pane.view.title = `${this.asks(pane.chat) ? '● ' : ''}${title}`;
    }
    this.showStatus();
  }

  asks(chat) {
    return [...this.questions.values()].some((question) => question.chat === chat);
  }

  showStatus() {
    const chats = [...this.chats.values()];
    if (this.questions.size) {
      this.status.text = '$(bell-dot) Harxes';
      this.status.tooltip = 'Harxes is waiting for your answer';
    } else if (chats.some((chat) => chat.busy)) {
      this.status.text = '$(loading~spin) Harxes';
      this.status.tooltip = 'Harxes is working';
    } else {
      this.status.text = '$(sparkle) Harxes';
      this.status.tooltip = 'Open the Harxes chat';
    }
    if (this.side.view) {
      const count = this.questions.size;
      this.side.view.badge = count ? { value: count, tooltip: 'Waiting for your answer' } : undefined;
    }
  }

  async fromPanel(message, pane) {
    const { chat } = pane;
    switch (message.type) {
      case 'ready':
        this.show(chat, pane);
        // Models and the like, without waiting for the first message.
        if (this.folder) await this.open(chat);
        break;
      case 'send':
        return this.send(message, chat);
      case 'stop':
        return this.stop();
      case 'unqueue':
        chat.queue.splice(message.index, 1);
        return this.showState();
      case 'answer':
        return this.answer(message.id, message.option);
      case 'diff':
        return this.showDiff(message.change);
      case 'rewind':
        return this.rewind(chat, message.checkpoint, message.undo);
      case 'plan':
        return message.action === 'open' ? this.openPlan(chat) : this.answerPlan(chat, message.action === 'go');
      case 'servers':
        return this.allowServers(chat);
      case 'choose':
        return this.choose(message.option);
      case 'connect':
        return this.connect();
      case 'files':
        return pane.tell({ type: 'files', needle: message.needle, files: await this.files(message.needle) });
      case 'open':
        return this.openFile(message.path, message.line);
      case 'link':
        if (/^https?:\/\//.test(message.url)) {
          await vscode.env.openExternal(vscode.Uri.parse(message.url));
        }
        break;
      case 'copy':
        await vscode.env.clipboard.writeText(message.text);
        break;
      case 'insert': {
        const editor = vscode.window.activeTextEditor ?? vscode.window.visibleTextEditors[0];
        if (editor) await editor.edit((edit) => edit.replace(editor.selection, message.text));
        else await vscode.window.showTextDocument(await vscode.workspace.openTextDocument({ content: message.text }));
        break;
      }
      case 'folder':
        return vscode.commands.executeCommand('workbench.action.files.openFolder');
    }
  }

  failed(error, chat = this.chat) {
    this.record(chat, {
      type: 'error',
      text: error.message,
      connect: error.code === SIGN_IN_FIRST,
    });
  }

  // ---- Messages ----

  async send(message, chat = this.chat) {
    if (chat.busy) {
      chat.queue.push(message);
      return this.showState();
    }
    chat.busy = true;
    const sent = {
      type: 'user',
      key: crypto.randomUUID(),
      text: message.text,
      images: message.images,
      context: message.context && label(message.context),
    };
    this.record(chat, sent);
    this.showState();
    try {
      await this.saveFiles();
      const agent = await this.open(chat);
      const prompt = [{ type: 'text', text: message.text }];
      for (const image of message.images ?? []) {
        prompt.push({ type: 'image', mimeType: image.type, data: image.data });
      }
      if (message.context) prompt.push(resource(message.context));
      const before = this.errors();
      const start = chat.log.length;
      const result = await agent.request('session/prompt', { sessionId: chat.id, prompt });
      this.record(chat, { type: 'end', reason: result.stopReason });
      this.offerPlan(chat, chat.log.slice(start), result.stopReason);
      await this.markCheckpoint(chat, sent);
      this.reportProblems(chat, before, chat.log.slice(start));
    } catch (error) {
      this.failed(error, chat);
      // Sending more would only fail the same way.
      chat.queue = [];
    }
    chat.busy = false;
    this.showState();
    const next = chat.queue.shift();
    if (next) this.send(next, chat);
  }

  // ---- Going back, and what a reply did ----

  async checkpoints(chat) {
    const agent = await this.open(chat);
    const { checkpoints } = await agent.request('_harxes/checkpoints', { sessionId: chat.id });
    // The place tells apart two of the same files in the same second.
    return checkpoints.map((one, place) => ({ ...one, place })).filter((one) => one.message);
  }

  /** Give the message just sent the state of the files before it. */
  async markCheckpoint(chat, sent) {
    try {
      const last = (await this.checkpoints(chat)).at(-1);
      // None was made for this message: do not offer an older one.
      if (!last || chat.log.some((entry) => entry.place === last.place)) return;
      Object.assign(sent, { checkpoint: last.id, place: last.place });
      this.paneOf(chat)?.tell({ type: 'checkpoint', key: sent.key, id: last.id });
    } catch {
      // An older harxes-cli has none.
    }
  }

  /** The same for a chat that is opened again. */
  async findCheckpoints(chat) {
    try {
      const points = await this.checkpoints(chat);
      let next = 0;
      for (const entry of chat.log.filter((one) => one.type === 'user')) {
        const found = points.findIndex((one, index) => index >= next && one.message === fingerprint(entry.text));
        if (found < 0) continue;
        Object.assign(entry, { checkpoint: points[found].id, place: points[found].place });
        next = found + 1;
      }
    } catch {
      // As above.
    }
  }

  async rewind(chat, checkpoint, undo) {
    const button = undo ? 'Undo' : 'Restore Files';
    if (!undo) {
      const detail = 'Every change to this project since then goes away, also your own. You can undo this. Ignored files stay as they are.';
      const how = { modal: true, detail };
      const choice = await vscode.window.showWarningMessage('Put the files back to before this message?', how, button);
      if (choice !== button) return;
    }
    await this.saveFiles();
    const agent = await this.open(chat);
    const done = await agent.request('_harxes/restore', { sessionId: chat.id, checkpoint });
    const text = done.files.length ? `Put back ${done.files.join(', ')}` : 'The files are already as they were';
    this.record(chat, { type: 'note', text, undo: done.files.length ? done.before : undefined });
  }

  /** Everything this chat changed, as one review. */
  async showChanges() {
    const { chat } = this;
    if (!chat.id) throw new Error('This chat has not changed anything yet.');
    await this.saveFiles();
    const agent = await this.open(chat);
    const { changes } = await agent.request('_harxes/changes', { sessionId: chat.id });
    if (!changes.length) return vscode.window.showInformationMessage('No files have changed since this chat began.');
    const files = changes.map(({ path: name, oldText, newText }) => {
      const uri = vscode.Uri.file(path.join(this.folder, name));
      const before = oldText === null ? undefined : this.documents.add(uri.path, `since-${chat.id}`, oldText);
      return [uri, before, newText === null ? undefined : uri];
    });
    await vscode.commands.executeCommand('vscode.changes', 'Changed since this chat began', files);
  }

  // ---- Tools for the agent ----

  tool({ name, arguments: input }) {
    if (name === 'Problems') return this.problems(input?.path);
    if (name === 'Terminal') return this.terminal.text();
    throw new Error(`unknown tool ${name}`);
  }

  problems(only) {
    const wanted = only && vscode.Uri.file(path.resolve(this.folder, only)).toString();
    const kinds = ['error', 'warning'];
    const lines = vscode.languages.getDiagnostics()
      .filter(([uri]) => (wanted ? uri.toString() === wanted : this.inside(uri)))
      .flatMap(([uri, found]) => found
        .filter((one) => one.severity <= vscode.DiagnosticSeverity.Warning)
        .map((one) => `${vscode.workspace.asRelativePath(uri, false)}:${one.range.start.line + 1}: ${kinds[one.severity]}: ${one.message}${one.source ? ` (${one.source})` : ''}`));
    if (!lines.length) return 'The editor shows no errors or warnings. Files that were never opened may not have been checked.';
    const more = lines.length > 200 ? `\n(${lines.length - 200} more)` : '';
    return lines.slice(0, 200).join('\n') + more;
  }

  // ---- MCP servers ----

  async askAboutServers(id) {
    // Said while the chat was still being opened.
    const chat = await until(() => this.chats.get(id));
    if (!chat) return;
    const { servers } = await this.agent.request('_harxes/mcp', { sessionId: id });
    const waiting = servers.filter((one) => one.state === 'waiting');
    const detail = `${waiting.map((one) => `${one.name}: ${one.target}`).join('\n')}\n\nOnly allow this if you trust the project: they run on your computer.`;
    this.record(chat, { type: 'servers', text: 'This project wants to start MCP servers', detail });
  }

  async allowServers(chat) {
    const agent = await this.open(chat);
    const { servers } = await agent.request('_harxes/mcp_allow', { sessionId: chat.id });
    const failed = servers.filter((one) => one.state === 'failed');
    const text = failed.length ? failed.map((one) => `${one.name} did not start: ${one.error}`).join('\n') : 'The MCP servers are running';
    this.record(chat, { type: 'note', text });
  }

  async servers() {
    const chat = this.chat;
    const agent = await this.open(chat);
    const { servers } = await agent.request('_harxes/mcp', { sessionId: chat.id });
    const states = {
      ready: (one) => (one.tools == null ? 'on' : `${one.tools} tools`),
      failed: (one) => `failed: ${one.error}`,
      waiting: () => 'waits for you to allow it',
    };
    const icons = { ready: 'pass', failed: 'error', waiting: 'question' };
    const remove = { iconPath: new vscode.ThemeIcon('trash'), tooltip: 'Remove' };
    const add = { label: '$(add) Add a server' };
    const allow = { label: '$(shield) Allow the servers this project names' };
    const list = vscode.window.createQuickPick();
    list.title = 'MCP servers';
    list.placeholder = 'Tools from other programs. Each asks before it runs.';
    list.items = [
      ...servers.map((one) => ({
        label: `$(${icons[one.state]}) ${one.name}`,
        description: `${states[one.state](one)} · ${one.scope === 'user' ? 'all projects' : `this ${one.scope}`}`,
        detail: one.target,
        server: one,
        buttons: one.scope === 'editor' ? [] : [remove],
      })),
      ...(servers.some((one) => one.state === 'waiting') ? [allow] : []),
      add,
    ];
    const change = (work) => work.catch((error) => this.failed(error, chat));
    list.onDidTriggerItemButton(({ item }) => {
      list.hide();
      const { name, scope } = item.server;
      change(agent.request('_harxes/mcp_save', { sessionId: chat.id, scope, name, server: null }).then(() => this.servers()));
    });
    list.onDidAccept(() => {
      const [item] = list.selectedItems;
      list.hide();
      if (item === add) change(this.addServer(chat));
      else if (item === allow) change(this.allowServers(chat));
    });
    list.onDidHide(() => list.dispose());
    list.show();
  }

  async addServer(chat) {
    const ask = (title, more) => vscode.window.showInputBox({ title, ignoreFocusOut: true, ...more });
    const target = await ask('Command or address of the server', {
      placeHolder: 'npx -y @playwright/mcp@latest   or   https://mcp.example.com/mcp',
    });
    if (!target?.trim()) return;
    const remote = /^https?:\/\//.test(target.trim());
    const server = remote ? { url: target.trim() } : asCommand(target);
    if (remote) {
      const header = await ask('Header with its key, if it needs one', {
        placeHolder: 'Authorization: Bearer ${MY_TOKEN}',
        prompt: '${NAME} stands for an environment variable, so the key is not written into the file',
      });
      if (header === undefined) return;
      const [name, ...value] = header.split(':');
      if (value.length) server.headers = { [name.trim()]: value.join(':').trim() };
    }
    const name = await ask('A short name', {
      value: guessName(target),
      validateInput: (text) => (/^[\w-]+$/.test(text) && !text.includes('__') ? undefined : 'Letters, digits, - and _'),
    });
    if (!name) return;
    const scopes = [
      { label: 'This project', detail: 'Saved in .harxes/mcp.json, which others may get too', scope: 'project' },
      { label: 'All my projects', detail: 'Saved in ~/.harxes/mcp.json', scope: 'user' },
    ];
    const where = await vscode.window.showQuickPick(scopes, { title: 'Where to use it' });
    if (!where) return;
    const agent = await this.open(chat);
    const how = { location: vscode.ProgressLocation.Notification, title: `Starting ${name}` };
    const { servers } = await vscode.window.withProgress(how, () =>
      agent.request('_harxes/mcp_save', { sessionId: chat.id, scope: where.scope, name, server }));
    const made = servers.find((one) => one.name === name);
    if (made?.state === 'failed') throw new Error(`${name} did not start: ${made.error}`);
    vscode.window.setStatusBarMessage(`$(check) ${name} is ready`, 4000);
  }

  // ---- Plugins ----

  async plugins() {
    const chat = this.chat;
    const agent = await this.open(chat);
    const ask = (argument) => agent.request('_harxes/plugin', { sessionId: chat.id, argument });
    const { installed } = await ask('list');
    const add = { label: '$(add) Add a plugin' };
    const items = [...installed.map((name) => ({ label: `$(extensions) ${name}`, name })), add];
    const item = await vscode.window.showQuickPick(items, { title: 'Plugins', placeHolder: 'Commands, skills, hooks and MCP servers in one. Choose one to remove it.' });
    if (!item) return;
    if (item !== add) {
      const choice = await vscode.window.showWarningMessage(`Remove the plugin ${item.name}?`, { modal: true }, 'Remove');
      if (choice === 'Remove') await ask(`remove ${item.name}`);
      return;
    }
    const source = await vscode.window.showInputBox({
      title: 'Where is the plugin?',
      placeHolder: 'owner/repo   or   https://example.com/plugin.git   or a folder',
      prompt: 'For a marketplace, add the name of the plugin after a space',
      ignoreFocusOut: true,
    });
    if (!source?.trim()) return;
    const how = { location: vscode.ProgressLocation.Notification, title: 'Fetching the plugin' };
    const { text } = await vscode.window.withProgress(how, () => ask(`add ${source.trim()}`));
    const detail = text.split('\n\nIts hooks')[0].replace(/\*\*|`/g, '');
    const choice = await vscode.window.showWarningMessage('Install this plugin?', {
      modal: true,
      detail: `${detail}\n\nIts hooks and servers run on your computer outside the sandbox. Only install it if you trust it.`,
    }, 'Install');
    if (choice === 'Install') this.record(chat, { type: 'note', text: (await ask('allow')).text });
  }

  // ---- Models on this computer ----

  async localModels() {
    const chat = this.chat;
    const agent = await this.open(chat);
    const ask = (argument) => agent.request('_harxes/local', { argument });
    const get = { label: '$(cloud-download) Get a model from Hugging Face' };
    const add = { label: '$(file-add) Use a .gguf file you have' };
    const { text } = await ask('list');
    const have = [...text.matchAll(/^- \*\*(.+?)\*\*, (.+)$/gm)];
    const items = [...have.map(([, name, size]) => ({ label: `$(device-desktop) ${name}`, description: size, name })), get, add];
    const item = await vscode.window.showQuickPick(items, {
      title: 'Models on this computer', placeHolder: 'They work offline, without a key or another program',
    });
    if (!item) return;
    if (item.name) return this.useLocal(chat, item.name);
    if (item === add) {
      const files = await vscode.window.showOpenDialog({ filters: { Models: ['gguf'] }, openLabel: 'Use this model' });
      if (!files?.length) return;
      const done = await ask(`add ${files[0].fsPath}`);
      if (done.model) return this.useLocal(chat, done.model);
      return this.offerDownload(chat, ask, await ask('setup'));
    }
    const name = await vscode.window.showInputBox({
      title: 'Which model?', value: 'ggml-org/gpt-oss-20b-GGUF', ignoreFocusOut: true,
      prompt: 'OWNER/NAME on huggingface.co. You see its size before anything is downloaded.',
    });
    if (name?.trim()) await this.offerDownload(chat, ask, await ask(`get ${name.trim()}`));
  }

  async offerDownload(chat, ask, offer) {
    const detail = offer.text.replace(/\*\*|`/g, '');
    const choice = await vscode.window.showInformationMessage('Download this?', { modal: true, detail }, 'Download');
    if (choice !== 'Download') return;
    const how = { location: vscode.ProgressLocation.Notification, title: 'Downloading' };
    const done = await vscode.window.withProgress(how, (progress) => {
      let last = 0;
      this.downloading = (percent) => {
        progress.report({ message: `${percent}%`, increment: percent - last });
        last = percent;
      };
      return ask('yes').finally(() => { this.downloading = undefined; });
    });
    if (done.model) return this.useLocal(chat, done.model);
    this.record(chat, { type: 'note', text: done.text });
  }

  async useLocal(chat, model) {
    if (!(await this.useProvider(chat, 'local'))) return;
    const agent = await this.open(chat);
    const params = { sessionId: chat.id, configId: 'model', value: model };
    chat.options = (await agent.request('session/set_config_option', params)).configOptions;
    this.connected(model);
  }

  // ---- Plans ----

  offerPlan(chat, log, reason) {
    const mode = chat.options.find((one) => one.id === 'mode')?.currentValue;
    if (mode !== 'plan' || reason !== 'end_turn') return;
    const said = log.filter((entry) => entry.update?.sessionUpdate === 'agent_message_chunk');
    chat.plan = said.at(-1)?.update.content.text;
    if (chat.plan) this.record(chat, { type: 'plan' });
  }

  /** Show the plan as a document that takes comments. */
  async openPlan(chat) {
    const text = chat.plan;
    if (!text) return;
    chat.planUri = this.documents.add('/Plan.md', `plan-${crypto.randomUUID()}`, text);
    await vscode.window.showTextDocument(chat.planUri, { preview: false, viewColumn: vscode.ViewColumn.One });
  }

  comment({ thread, text }) {
    const body = { body: text, mode: vscode.CommentMode.Preview, author: { name: 'You' } };
    thread.comments = [...thread.comments, body];
    this.threads.add(thread);
  }

  /** The user's answer to a plan: their comments, or go. */
  async answerPlan(chat, go) {
    const mine = [...this.threads].filter((thread) => thread.uri.toString() === chat.planUri?.toString());
    const lines = (chat.plan ?? '').split('\n');
    const comments = mine.sort((a, b) => a.range.start.line - b.range.start.line).map((thread) => {
      const quoted = lines.slice(thread.range.start.line, thread.range.end.line + 1).map((line) => `> ${line}`);
      return `${quoted.join('\n')}\n${thread.comments.map((one) => one.body).join('\n')}`;
    });
    if (!go && !comments.length) {
      await this.openPlan(chat);
      vscode.window.showInformationMessage('Click + beside a line of the plan to comment on it, then choose Send Comments.');
      return;
    }
    for (const thread of mine) {
      this.threads.delete(thread);
      thread.dispose();
    }
    const said = comments.length ? `My comments on the plan:\n\n${comments.join('\n\n')}` : '';
    if (go) {
      const agent = await this.open(chat);
      const params = { sessionId: chat.id, configId: 'mode', value: 'ask' };
      chat.options = (await agent.request('session/set_config_option', params)).configOptions;
    }
    const text = go ? `The plan is approved. Carry it out.${said && `\n\n${said}`}` : `${said}\n\nRevise the plan.`;
    this.paneOf(chat)?.tell({ type: 'planned' });
    await this.send({ text }, chat);
  }

  /** Errors the editor knows of, by file. */
  errors() {
    return new Map(vscode.languages.getDiagnostics().map(([uri, found]) => [
      uri.toString(),
      found.filter((one) => one.severity === vscode.DiagnosticSeverity.Error),
    ]));
  }

  /** Point out errors that appeared in files this reply changed. */
  async reportProblems(chat, before, log) {
    const places = log.filter((entry) => entry.update?.kind === 'edit').flatMap((entry) => entry.update.locations ?? []);
    const files = new Set(places.map((place) => vscode.Uri.file(place.path).toString()));
    if (!files.size) return;
    // Language servers take a moment to look again.
    await new Promise((resolve) => setTimeout(resolve, 2000));
    const problems = [...this.errors()].filter(([uri]) => files.has(uri)).flatMap(([uri, found]) => {
      const old = new Set((before.get(uri) ?? []).map((one) => one.message));
      const name = vscode.workspace.asRelativePath(vscode.Uri.parse(uri), false);
      return found.filter((one) => !old.has(one.message))
        .map((one) => `${name}:${one.range.start.line + 1}: ${one.message}`);
    });
    if (problems.length && !chat.busy) this.record(chat, { type: 'problems', problems });
  }

  stop() {
    const chat = this.chat;
    chat.queue = [];
    for (const question of [...this.questions.values()]) {
      if (question.chat === chat) {
        this.agent?.respond(question.id, { outcome: { outcome: 'cancelled' } });
        this.forget(question);
      }
    }
    if (chat.id) this.agent?.notify('session/cancel', { sessionId: chat.id });
    this.showState();
  }

  async saveFiles() {
    if (!this.setting('saveBeforeSending')) return;
    const changed = vscode.workspace.textDocuments.filter(
      (file) => file.isDirty && !file.isUntitled && this.inside(file.uri),
    );
    await Promise.all(changed.map((file) => file.save()));
  }

  inside(uri) {
    const relative = path.relative(this.folder ?? '/', uri.fsPath);
    return uri.scheme === 'file' && !relative.startsWith('..') && !path.isAbsolute(relative);
  }

  /** The code selected in the editor, to offer beside the message. */
  selection() {
    const editor = vscode.window.activeTextEditor ?? this.lastEditor;
    if (!editor || editor.document.isClosed || editor.document.uri.scheme !== 'file') return undefined;
    const { document, selection } = editor;
    const name = vscode.workspace.asRelativePath(document.uri, false);
    if (selection.isEmpty) return { name, path: name, whole: true };
    const last = selection.end.character === 0 && selection.end.line > selection.start.line
      ? selection.end.line
      : selection.end.line + 1;
    return {
      name,
      uri: document.uri.toString(),
      start: selection.start.line + 1,
      end: last,
      text: document.getText(selection).slice(0, 100_000),
    };
  }

  async files(needle) {
    if (!this.known || Date.now() - this.known.at > 15_000) {
      const found = await vscode.workspace.findFiles('**/*', '**/{node_modules,target,.git,dist,build}/**', 20_000);
      this.known = { at: Date.now(), names: found.map((uri) => vscode.workspace.asRelativePath(uri, false)) };
    }
    const wanted = needle.toLowerCase();
    const rank = (name) => {
      const lower = name.toLowerCase();
      const base = lower.slice(lower.lastIndexOf('/') + 1);
      if (base.startsWith(wanted)) return 0;
      if (base.includes(wanted)) return 1;
      return lower.includes(wanted) ? 2 : 3;
    };
    return this.known.names
      .map((name) => [rank(name), name.length, name])
      .filter(([order]) => order < 3)
      .sort((a, b) => a[0] - b[0] || a[1] - b[1])
      .slice(0, 8)
      .map(([, , name]) => name);
  }

  async openFile(name, line) {
    const uri = vscode.Uri.file(path.resolve(this.folder ?? '/', name));
    const at = new vscode.Position(Math.max(0, (line ?? 1) - 1), 0);
    try {
      await vscode.window.showTextDocument(uri, { selection: new vscode.Range(at, at), preview: true });
    } catch {
      vscode.window.showWarningMessage(`Harxes could not open ${name}.`);
    }
  }

  // ---- Questions and reviewing changes ----

  asked(id, { sessionId, toolCall, options }) {
    const chat = this.chats.get(sessionId) ?? this.chat;
    const change = toolCall.content?.find((part) => part.type === 'diff');
    const whole = toolCall._meta?.harxes?.whole === true;
    const question = { id, chat, options, change, whole };
    question.shown = { type: 'ask', id, call: toolCall, options };
    this.questions.set(id, question);
    this.paneOf(chat)?.tell(question.shown);
    this.mark();
    if (change && this.setting('reviewInEditor')) this.showDiff(change, question);
    if (!this.paneOf(chat)?.view?.visible) {
      const answer = vscode.window.showInformationMessage(`Harxes asks: ${toolCall.title}`, 'Show');
      answer.then((choice) => {
        if (!choice || !this.questions.has(id)) return;
        this.reveal(chat);
      });
    }
  }

  mark() {
    const open = [...this.questions.values()].some((question) => question.diff);
    vscode.commands.executeCommand('setContext', 'harxes.asking', open);
    this.showState();
  }

  async answer(id, option) {
    const question = this.questions.get(id);
    if (!question) return;
    const allowed = question.options.find((one) => one.optionId === option);
    if (!allowed) return;
    this.questions.delete(id);
    const result = { outcome: { outcome: 'selected', optionId: option } };
    if (question.change && option !== 'no') {
      const text = await this.documents.edited(question.diff);
      if (text !== undefined) result._meta = { harxes: { newText: text } };
      // Unsaved typing in that file would be lost, or stop the change.
      await this.saveFiles();
    }
    this.agent?.respond(id, result);
    this.forget(question);
  }

  forget(question) {
    this.questions.delete(question.id);
    this.paneOf(question.chat)?.tell({ type: 'answered', id: question.id });
    if (question.diff) this.closeDiff(question.diff);
    this.mark();
  }

  /** Answer the question whose change is in the diff being looked at. */
  answerShown(option) {
    const shown = vscode.window.tabGroups.activeTabGroup.activeTab?.input?.modified?.toString();
    const question = [...this.questions.values()].find((one) => one.diff?.toString() === shown);
    if (question) return this.answer(question.id, option);
  }

  async showDiff(change, question) {
    question ??= [...this.questions.values()].find(
      (one) => one.change?.path === change.path && one.change?.newText === change.newText,
    );
    const key = question ? `ask-${question.id}` : crypto.randomUUID();
    const before = this.documents.add(change.path, `${key}-before`, change.oldText ?? '');
    const after = this.documents.add(change.path, `${key}-after`, change.newText, question?.whole);
    if (question) {
      question.diff = after;
      this.mark();
    }
    const name = path.basename(change.path);
    const title = `${name} (${question?.whole ? 'proposed, you can edit it' : question ? 'proposed' : 'changed by Harxes'})`;
    // As a preview it would take the place of the file being read.
    const how = { preview: false, preserveFocus: true };
    await vscode.commands.executeCommand('vscode.diff', before, after, title, how);
    // Answered while it was opening.
    if (question && !this.questions.has(question.id)) this.closeDiff(after);
  }

  closeDiff(uri) {
    const tabs = vscode.window.tabGroups.all.flatMap((group) => group.tabs);
    const shown = tabs.filter((tab) => tab.input?.modified?.toString() === uri.toString());
    if (shown.length) vscode.window.tabGroups.close(shown, true).then(undefined, () => {});
  }

  // ---- Choices ----

  async choose(id) {
    if (id === 'provider') return this.connect();
    const chat = this.chat;
    const agent = await this.open(chat);
    const option = chat.options.find((one) => one.id === id);
    if (!option) return;
    const picked = await pick(option.name, option);
    if (!picked) return;
    const params = { sessionId: chat.id, configId: id, value: picked };
    chat.options = (await agent.request('session/set_config_option', params)).configOptions;
    this.showState();
  }

  /** Switch to a provider, signing in to it first when needed. */
  async connect() {
    const chat = this.chat;
    await this.open(chat);
    const option = chat.options.find((one) => one.id === 'provider');
    const provider = option && (await pick('Provider', option));
    if (!provider) return;
    const { name } = option.options.find((one) => one.value === provider);
    const again = provider === option.currentValue;
    if (!again && (await this.useProvider(chat, provider))) return this.connected(name);
    if (!(await this.signIn(provider, name))) return;
    if (await this.useProvider(chat, provider)) this.connected(name);
    else throw new Error(`${name} still cannot be used. Try connecting again.`);
  }

  connected(name) {
    this.showState();
    vscode.window.setStatusBarMessage(`$(check) Harxes now uses ${name}`, 4000);
  }

  async useProvider(chat, provider) {
    const agent = await this.open(chat);
    try {
      const params = { sessionId: chat.id, configId: 'provider', value: provider };
      chat.options = (await agent.request('session/set_config_option', params)).configOptions;
      return true;
    } catch (error) {
      if (error.code === SIGN_IN_FIRST) return false;
      throw error;
    }
  }

  async signIn(provider, name) {
    const agent = await this.start();
    if (provider === 'copilot' || provider === 'chatgpt') return this.browse(name, { provider });
    let address;
    if (provider === 'litellm') {
      address = await vscode.window.showInputBox({
        title: 'LiteLLM proxy address', placeHolder: 'localhost:4000 or https://ai.example.com',
        ignoreFocusOut: true,
      });
      if (!address) return false;
    }
    if (provider === 'openrouter' || provider === 'litellm') {
      const browser = { label: '$(globe) Sign in in the browser' };
      const how = await vscode.window.showQuickPick([browser, { label: '$(key) Enter a key' }], { title: name });
      if (!how) return false;
      if (how === browser) return this.browse(name, { provider, address });
    }
    const key = await vscode.window.showInputBox({
      title: `${name} key`, password: true, ignoreFocusOut: true,
      prompt: 'Kept in the keychain of this computer',
    });
    if (!key) return false;
    await agent.request('_harxes/save_key', { provider, key, address });
    return true;
  }

  async browse(name, params) {
    const agent = await this.start();
    const how = {
      location: vscode.ProgressLocation.Notification,
      title: `Waiting for you to approve in the browser: ${name}`,
      cancellable: true,
    };
    return vscode.window.withProgress(how, async (_, cancelled) => {
      let given = false;
      cancelled.onCancellationRequested(() => {
        given = true;
        agent.notify('_harxes/login_cancel', {});
      });
      try {
        await agent.request('_harxes/login', params);
        return true;
      } catch (error) {
        if (given) return false;
        throw error;
      }
    });
  }

  async showCode(code, url) {
    const open = 'Copy code and open GitHub';
    const choice = await vscode.window.showInformationMessage(`Your GitHub code is ${code}`, open);
    if (choice !== open) return;
    await vscode.env.clipboard.writeText(code);
    await vscode.env.openExternal(vscode.Uri.parse(url));
  }

  async history() {
    const agent = await this.start();
    const { sessions } = await agent.request('session/list', { cwd: this.folder });
    const remove = { iconPath: new vscode.ThemeIcon('trash'), tooltip: 'Delete' };
    const list = vscode.window.createQuickPick();
    list.title = 'Earlier chats in this folder';
    list.placeholder = sessions.length ? 'Search by title' : 'No chats here yet';
    list.items = sessions.map((session) => ({
      label: this.chats.get(session.sessionId)?.busy ? `$(loading~spin) ${session.title}` : session.title,
      description: ago(session.updatedAt),
      session,
      buttons: [remove],
    }));
    list.onDidTriggerItemButton(async ({ item }) => {
      await agent.request('session/delete', { sessionId: item.session.sessionId });
      list.items = list.items.filter((one) => one !== item);
      this.chats.delete(item.session.sessionId);
      for (const pane of this.panes) {
        if (pane.chat.id === item.session.sessionId) this.show(new Chat(), pane);
      }
    });
    list.onDidAccept(() => {
      const [item] = list.selectedItems;
      list.hide();
      if (item) this.reopen(item.session).catch((error) => this.failed(error));
    });
    list.onDidHide(() => list.dispose());
    list.show();
  }

  async reopen({ sessionId, title }) {
    const known = this.chats.get(sessionId);
    if (known?.open) {
      return this.reveal(known);
    } else {
      const chat = new Chat();
      chat.id = sessionId;
      chat.title = title;
      const agent = await this.start();
      this.chats.set(sessionId, chat);
      const params = { sessionId, cwd: this.folder, mcpServers: [] };
      const opened = await agent.request('session/load', params);
      // Shown as sent, not as if it were arriving now.
      chat.log = chat.log.map((entry) => entry.update?.sessionUpdate === 'user_message_chunk'
        ? { type: 'user', text: entry.update.content.text }
        : entry);
      chat.options = opened.configOptions;
      chat.open = true;
      await this.findCheckpoints(chat);
      this.show(chat);
    }
    await this.reveal(this.chat);
  }

  /** Bring the place that shows this chat to the front. */
  async reveal(chat) {
    const pane = this.paneOf(chat);
    if (pane && pane !== this.side) return pane.view.reveal();
    this.pane = this.side;
    if (!pane) this.show(chat);
    await vscode.commands.executeCommand('harxes.chat.focus');
  }

  async newChat() {
    this.show(new Chat());
    await this.reveal(this.chat);
    this.pane.tell({ type: 'focus' });
    if (this.folder) await this.open(this.chat);
  }

  async ask() {
    await this.reveal(this.chat);
    this.showState();
    this.pane.tell({ type: 'focus', attach: true });
  }

  async fix(uri, problems) {
    const document = await vscode.workspace.openTextDocument(uri);
    const name = vscode.workspace.asRelativePath(uri, false);
    const lines = problems.map((one) => `- ${name}:${one.range.start.line + 1}: ${one.message}`);
    const start = Math.max(0, Math.min(...problems.map((one) => one.range.start.line)) - 10);
    const end = Math.min(document.lineCount, Math.max(...problems.map((one) => one.range.end.line)) + 11);
    const range = new vscode.Range(start, 0, end, 0);
    await this.reveal(this.chat);
    await this.send({
      text: `Fix ${problems.length === 1 ? 'this problem' : 'these problems'}:\n${lines.join('\n')}`,
      context: { name, uri: uri.toString(), start: start + 1, end, text: document.getText(range) },
    });
  }
}

const label = ({ name, start, end }) => (start === end ? `${name}:${start}` : `${name}:${start}-${end}`);

const resource = ({ uri, start, end, text }) => ({
  type: 'resource',
  resource: { uri: `${uri}#L${start}-${end}`, text },
});

/** As harxes-cli makes it: 64-bit FNV-1a. */
function fingerprint(text) {
  let hash = 0xcbf29ce484222325n;
  for (const byte of Buffer.from(text)) hash = ((hash ^ BigInt(byte)) * 0x100000001b3n) & 0xffffffffffffffffn;
  return hash.toString(16).padStart(16, '0');
}

async function pick(title, option) {
  const items = option.options.map((one) => ({
    label: one.name,
    description: one.value === option.currentValue ? 'now' : undefined,
    detail: one.description,
    value: one.value,
  }));
  const picked = await vscode.window.showQuickPick(items, { title, matchOnDetail: true });
  return picked?.value;
}

function ago(time) {
  const minutes = Math.round((Date.now() - Date.parse(time)) / 60_000);
  if (!(minutes >= 1)) return 'just now';
  if (minutes < 60) return `${minutes} min ago`;
  if (minutes < 60 * 24) return `${Math.round(minutes / 60)} h ago`;
  return new Date(time).toLocaleDateString();
}

function page(webview, media) {
  const file = (name) => webview.asWebviewUri(vscode.Uri.joinPath(media, name));
  const nonce = crypto.randomBytes(16).toString('base64');
  const policy = `default-src 'none'; img-src data:; style-src ${webview.cspSource}; script-src 'nonce-${nonce}'`;
  const script = (name) => `<script nonce="${nonce}" src="${file(name)}"></script>`;
  return `<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="${policy}">
<link rel="stylesheet" href="${file('chat.css')}"></head>
<body>${script('text.js')}${script('chat.js')}</body></html>`;
}

function activate(context) {
  const harxes = new Harxes(context);
  const command = (name, work) => vscode.commands.registerCommand(name, async (...args) => {
    try {
      return await work(...args);
    } catch (error) {
      harxes.failed(error);
      if (!harxes.view?.visible) vscode.window.showErrorMessage(`Harxes: ${error.message}`);
    }
  });
  const fixes = {
    provideCodeActions(document, _range, { diagnostics }) {
      if (!diagnostics.length) return [];
      const action = new vscode.CodeAction('Fix with Harxes', vscode.CodeActionKind.QuickFix);
      action.command = { command: 'harxes.fix', title: 'Fix', arguments: [document.uri, diagnostics] };
      action.diagnostics = [...diagnostics];
      return [action];
    },
  };
  const comments = vscode.comments.createCommentController('harxes.plan', 'Harxes plan');
  comments.options = { prompt: 'Comment on this part of the plan' };
  comments.commentingRangeProvider = {
    provideCommentingRanges: (document) =>
      document.uri.scheme === DIFF && document.uri.query.startsWith('plan-') ? [new vscode.Range(0, 0, document.lineCount - 1, 0)] : [],
  };
  let settle;
  const looked = () => {
    const editor = vscode.window.activeTextEditor;
    if (editor?.document.uri.scheme === 'file') harxes.lastEditor = editor;
    // Dragging a selection reports every step of the way.
    clearTimeout(settle);
    settle = setTimeout(() => harxes.showState(), 120);
  };
  context.subscriptions.push(
    harxes.status,
    vscode.window.registerWebviewViewProvider('harxes.chat', harxes, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.workspace.registerFileSystemProvider(DIFF, harxes.documents, { isCaseSensitive: true }),
    vscode.workspace.onDidOpenTextDocument((document) => harxes.documents.opened(document)),
    vscode.workspace.onDidCloseTextDocument((document) => {
      if (document.uri.scheme === DIFF) harxes.documents.delete(document.uri);
    }),
    vscode.window.onDidStartTerminalShellExecution((event) => harxes.terminal.watch(event)),
    vscode.window.onDidEndTerminalShellExecution((event) => harxes.terminal.ended(event)),
    comments,
    vscode.languages.registerCodeActionsProvider({ scheme: 'file' }, fixes, {
      providedCodeActionKinds: [vscode.CodeActionKind.QuickFix],
    }),
    vscode.window.onDidChangeTextEditorSelection(looked),
    vscode.window.onDidChangeActiveTextEditor(looked),
    command('harxes.focus', () => harxes.reveal(harxes.chat)),
    command('harxes.tab', () => harxes.openTab(harxes.chat)),
    command('harxes.newTab', () => harxes.openTab(new Chat())),
    command('harxes.changes', () => harxes.showChanges()),
    command('harxes.new', () => harxes.newChat()),
    command('harxes.history', () => harxes.history()),
    command('harxes.connect', () => harxes.connect()),
    command('harxes.mcp', () => harxes.servers()),
    command('harxes.plugins', () => harxes.plugins()),
    command('harxes.localModels', () => harxes.localModels()),
    command('harxes.plan.comment', (reply) => harxes.comment(reply)),
    command('harxes.plan.send', () => harxes.answerPlan(harxes.chat, false)),
    command('harxes.plan.go', () => harxes.answerPlan(harxes.chat, true)),
    command('harxes.model', () => harxes.choose('model')),
    command('harxes.stop', () => harxes.stop()),
    command('harxes.ask', () => harxes.ask()),
    command('harxes.fix', (uri, problems) => harxes.fix(uri, problems)),
    command('harxes.accept', () => harxes.answerShown('yes')),
    command('harxes.leaveOut', async () => {
      // It works on the side that has the cursor.
      await vscode.commands.executeCommand('workbench.action.compareEditor.focusPrimarySide');
      await vscode.commands.executeCommand('diffEditor.revert');
    }),
    command('harxes.reject', () => harxes.answerShown('no')),
    { dispose: () => harxes.agent?.dispose() },
  );
  looked();
  // For the tests.
  return harxes;
}

module.exports = { activate, deactivate() {} };
