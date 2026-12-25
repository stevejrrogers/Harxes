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

class Harxes {
  constructor(context) {
    this.context = context;
    this.chat = new Chat();
    /** Chats that are open, by id: they go on working when another is shown. */
    this.chats = new Map();
    /** Questions waiting for an answer, by their id. */
    this.questions = new Map();
    this.documents = new Map();
    this.documentsChanged = new vscode.EventEmitter();
    this.status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 90);
    this.status.command = 'harxes.focus';
    this.showStatus();
    this.status.show();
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
    for (const chat of new Set([...this.chats.values(), this.chat])) {
      chat.open = false;
      chat.busy = false;
    }
    this.record(this.chat, {
      type: 'error',
      text: `Harxes stopped: ${reason}. Your next message starts it again.`,
    });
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
    this.view = view;
    const media = vscode.Uri.joinPath(this.context.extensionUri, 'media');
    view.webview.options = { enableScripts: true, localResourceRoots: [media] };
    view.webview.html = page(view.webview, media);
    view.webview.onDidReceiveMessage((message) => {
      Promise.resolve(this.fromPanel(message)).catch((error) => this.failed(error));
    });
    view.onDidDispose(() => {
      this.view = undefined;
    });
  }

  tell(message) {
    this.view?.webview.postMessage(message);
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
    if (chat === this.chat) this.tell(entry);
  }

  show(chat) {
    this.chat = chat;
    this.tell({ type: 'reset', entries: chat.log });
    for (const question of this.questions.values()) {
      if (question.chat === chat) this.tell(question.shown);
    }
    this.showState();
  }

  showState() {
    const { options, commands, busy, queue, usage, title } = this.chat;
    this.tell({
      type: 'state',
      options,
      commands,
      busy,
      queue: queue.map((message) => message.text),
      usage,
      folder: Boolean(this.folder),
      selection: this.selection(),
    });
    if (this.view) this.view.description = title === 'New chat' ? undefined : title;
    this.showStatus();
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
    if (this.view) {
      const count = this.questions.size;
      this.view.badge = count ? { value: count, tooltip: 'Waiting for your answer' } : undefined;
    }
  }

  async fromPanel(message) {
    switch (message.type) {
      case 'ready':
        this.show(this.chat);
        // Models and the like, without waiting for the first message.
        if (this.folder) await this.open(this.chat);
        break;
      case 'send':
        return this.send(message);
      case 'stop':
        return this.stop();
      case 'unqueue':
        this.chat.queue.splice(message.index, 1);
        return this.showState();
      case 'answer':
        return this.answer(message.id, message.option);
      case 'diff':
        return this.showDiff(message.change);
      case 'choose':
        return this.choose(message.option);
      case 'connect':
        return this.connect();
      case 'files':
        return this.tell({ type: 'files', needle: message.needle, files: await this.files(message.needle) });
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
    this.record(chat, {
      type: 'user',
      text: message.text,
      images: message.images,
      context: message.context && label(message.context),
    });
    this.showState();
    try {
      await this.saveFiles();
      const agent = await this.open(chat);
      const prompt = [{ type: 'text', text: message.text }];
      for (const image of message.images ?? []) {
        prompt.push({ type: 'image', mimeType: image.type, data: image.data });
      }
      if (message.context) prompt.push(resource(message.context));
      const result = await agent.request('session/prompt', { sessionId: chat.id, prompt });
      this.record(chat, { type: 'end', reason: result.stopReason });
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
    const question = { id, chat, options, change };
    question.shown = { type: 'ask', id, call: toolCall, options };
    this.questions.set(id, question);
    if (chat === this.chat) this.tell(question.shown);
    this.mark();
    if (change && this.setting('reviewInEditor')) this.showDiff(change, question);
    if (!this.view?.visible || chat !== this.chat) {
      const answer = vscode.window.showInformationMessage(`Harxes asks: ${toolCall.title}`, 'Show');
      answer.then((choice) => {
        if (!choice || !this.questions.has(id)) return;
        if (chat !== this.chat) this.show(chat);
        vscode.commands.executeCommand('harxes.focus');
      });
    }
  }

  mark() {
    const open = [...this.questions.values()].some((question) => question.diff);
    vscode.commands.executeCommand('setContext', 'harxes.asking', open);
    this.showStatus();
  }

  async answer(id, option) {
    const question = this.questions.get(id);
    if (!question) return;
    const allowed = question.options.find((one) => one.optionId === option);
    if (!allowed) return;
    this.questions.delete(id);
    // Unsaved typing in that file would be lost, or stop the change.
    if (question.change && option !== 'no') await this.saveFiles();
    this.agent?.respond(id, { outcome: { outcome: 'selected', optionId: option } });
    this.forget(question);
  }

  forget(question) {
    this.questions.delete(question.id);
    if (question.chat === this.chat) this.tell({ type: 'answered', id: question.id });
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
    const side = (which, text) => {
      // The path at the end picks the language and the name shown.
      const uri = vscode.Uri.from({ scheme: DIFF, path: change.path, query: `${key}-${which}` });
      this.documents.set(uri.toString(), text ?? '');
      return uri;
    };
    const [before, after] = [side('before', change.oldText), side('after', change.newText)];
    if (question) {
      question.diff = after;
      this.mark();
    }
    const name = path.basename(change.path);
    const title = `${name} (${question ? 'proposed by Harxes' : 'changed by Harxes'})`;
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
      if (this.chat.id === item.session.sessionId) this.show(new Chat());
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
      this.show(known);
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
      this.show(chat);
    }
    await vscode.commands.executeCommand('harxes.focus');
  }

  async newChat() {
    this.show(new Chat());
    await vscode.commands.executeCommand('harxes.focus');
    this.tell({ type: 'focus' });
    if (this.folder) await this.open(this.chat);
  }

  async ask() {
    await vscode.commands.executeCommand('harxes.focus');
    this.showState();
    this.tell({ type: 'focus', attach: true });
  }

  async fix(uri, problems) {
    const document = await vscode.workspace.openTextDocument(uri);
    const name = vscode.workspace.asRelativePath(uri, false);
    const lines = problems.map((one) => `- ${name}:${one.range.start.line + 1}: ${one.message}`);
    const start = Math.max(0, Math.min(...problems.map((one) => one.range.start.line)) - 10);
    const end = Math.min(document.lineCount, Math.max(...problems.map((one) => one.range.end.line)) + 11);
    const range = new vscode.Range(start, 0, end, 0);
    await vscode.commands.executeCommand('harxes.focus');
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
    vscode.workspace.registerTextDocumentContentProvider(DIFF, {
      provideTextDocumentContent: (uri) => harxes.documents.get(uri.toString()) ?? '',
    }),
    vscode.workspace.onDidCloseTextDocument((document) => {
      if (document.uri.scheme === DIFF) harxes.documents.delete(document.uri.toString());
    }),
    vscode.languages.registerCodeActionsProvider({ scheme: 'file' }, fixes, {
      providedCodeActionKinds: [vscode.CodeActionKind.QuickFix],
    }),
    vscode.window.onDidChangeTextEditorSelection(looked),
    vscode.window.onDidChangeActiveTextEditor(looked),
    command('harxes.focus', () => vscode.commands.executeCommand('harxes.chat.focus')),
    command('harxes.new', () => harxes.newChat()),
    command('harxes.history', () => harxes.history()),
    command('harxes.connect', () => harxes.connect()),
    command('harxes.model', () => harxes.choose('model')),
    command('harxes.stop', () => harxes.stop()),
    command('harxes.ask', () => harxes.ask()),
    command('harxes.fix', (uri, problems) => harxes.fix(uri, problems)),
    command('harxes.accept', () => harxes.answerShown('yes')),
    command('harxes.reject', () => harxes.answerShown('no')),
    { dispose: () => harxes.agent?.dispose() },
  );
  looked();
  // For the tests.
  return harxes;
}

module.exports = { activate, deactivate() {} };
