// Runs inside a real VS Code, with a stand-in for the model:
//   code --extensionDevelopmentPath=. --extensionTestsPath=host-test FOLDER
// See run.sh, which gives it its own settings and an empty project.
'use strict';
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const vscode = require('vscode');

const until = async (what, check) => {
  for (let i = 0; i < 300; i++) {
    const found = await check();
    if (found) return found;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  throw new Error(`waited too long for ${what}`);
};

exports.run = async () => {
  const say = (text) => fs.appendFileSync(process.env.HARXES_TEST_LOG, `${text}\n`);
  try {
    const harxes = await vscode.extensions.getExtension('harxes.harxes').activate();
    const folder = vscode.workspace.workspaceFolders[0].uri;
    const file = vscode.Uri.joinPath(folder, 'a.txt');
    const read = () => fs.readFileSync(file.fsPath, 'utf8');
    const diffs = () => vscode.window.tabGroups.all.flatMap((group) => group.tabs)
      .filter((tab) => tab.input?.modified?.scheme === 'harxes-diff');
    const waiting = () => [...harxes.questions.values()][0];
    const idle = () => until('the reply to end', () => !harxes.chat.busy);

    await vscode.commands.executeCommand('harxes.focus');
    await until('the panel', () => harxes.view && harxes.chat.open);
    await until('the models', () => harxes.chat.options.find((one) => one.id === 'model').options.length === 2);
    say('ok panel, agent and models');

    await vscode.window.showTextDocument(file, { preview: true });
    // A change is reviewed in the editor and refused there.
    harxes.send({ text: 'edit it' });
    await until('the diff', () => diffs().length === 1 && waiting()?.diff);
    const proposed = await vscode.workspace.openTextDocument(diffs()[0].input.modified);
    assert.equal(proposed.getText(), 'two\n');
    const group = vscode.window.tabGroups.activeTabGroup;
    assert.equal(group.activeTab.input.modified.scheme, 'harxes-diff');
    await vscode.commands.executeCommand('harxes.reject');
    await idle();
    await until('the diff to close', () => diffs().length === 0);
    assert.equal(read(), 'one\n');
    assert.ok(vscode.window.tabGroups.all.some((one) => one.tabs.some((tab) => tab.input?.uri?.fsPath === file.fsPath)));
    say('ok refused in the diff');

    // Unsaved typing is saved first, then the change is accepted.
    const editor = await vscode.window.showTextDocument(file);
    await editor.edit((edit) => edit.insert(new vscode.Position(1, 0), 'typed\n'));
    harxes.send({ text: 'edit it' });
    await until('the question', () => waiting()?.diff && diffs().length === 1);
    assert.equal(waiting().change.oldText, 'one\ntyped\n');
    await vscode.commands.executeCommand('harxes.accept');
    await idle();
    assert.equal(read(), 'two\ntyped\n');
    say('ok accepted, with unsaved typing kept');

    // The user changes the proposal in the diff before accepting it.
    fs.writeFileSync(file.fsPath, 'one\n');
    harxes.send({ text: 'edit it' });
    await until('the question', () => waiting()?.diff && diffs().length === 1);
    const theirs = await vscode.workspace.openTextDocument(waiting().diff);
    const change = new vscode.WorkspaceEdit();
    change.insert(theirs.uri, new vscode.Position(1, 0), 'mine\n');
    await vscode.workspace.applyEdit(change);
    await vscode.commands.executeCommand('harxes.accept');
    await idle();
    await until('the diff to close', () => diffs().length === 0);
    assert.equal(read(), 'two\nmine\n');
    assert.ok(JSON.stringify(harxes.chat.log).includes('The user changed your proposal'));
    say('ok changed the proposal');

    // One part of a proposal is left out.
    fs.writeFileSync(file.fsPath, 'one\n');
    harxes.send({ text: 'edit it' });
    await until('the question', () => waiting()?.diff && diffs().length === 1);
    const part = await vscode.workspace.openTextDocument(waiting().diff);
    // The diff is worked out a moment after it is shown.
    await until('the change to be left out', async () => {
      await vscode.commands.executeCommand('harxes.leaveOut');
      return part.getText() === 'one\n';
    });
    await vscode.commands.executeCommand('harxes.accept');
    await idle();
    assert.equal(read(), 'one\n');
    fs.writeFileSync(file.fsPath, 'two\nmine\n');
    say('ok left out a part');

    // Everything the chat changed in one review, then all of it put back.
    await vscode.commands.executeCommand('harxes.changes');
    await until('the review', () => vscode.window.tabGroups.all.flatMap((one) => one.tabs).some((tab) => tab.label.startsWith('Changed since')));
    const sent = harxes.chat.log.filter((one) => one.type === 'user');
    assert.ok(sent.every((one) => one.checkpoint));
    await harxes.rewind(harxes.chat, sent[2].checkpoint, true);
    assert.equal(read(), 'one\n');
    const { undo } = harxes.chat.log.at(-1);
    await harxes.rewind(harxes.chat, undo, true);
    assert.equal(read(), 'two\nmine\n');
    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    say('ok review, restore and undo');

    // Selected code goes along; a second message waits for the first.
    // The editor notices the restored file a moment later.
    const restored = await vscode.workspace.openTextDocument(file);
    await until('the restored text', () => restored.getText() === 'two\nmine\n');
    await vscode.window.showTextDocument(file, { selection: new vscode.Range(1, 0, 1, 4) });
    const code = await until('the selection', () => {
      const now = harxes.selection();
      return now?.text === 'mine' && now;
    });
    harxes.send({ text: 'what is this', context: code });
    harxes.send({ text: 'and this' });
    assert.equal(harxes.chat.queue.length, 1);
    await until('both replies', () => harxes.chat.log.filter((one) => one.type === 'end').length === 6);
    const said = JSON.stringify(harxes.chat.log);
    assert.ok(said.includes('code from the editor: a.txt, lines 2-2'));
    assert.ok(said.includes('You said: and this'));
    say('ok selection and queue');

    // Stopping while a command waits for an answer.
    harxes.send({ text: 'run it' });
    await until('the command', () => waiting());
    const first = harxes.chat;
    await vscode.commands.executeCommand('harxes.stop');
    await idle();
    assert.equal(harxes.questions.size, 0);
    assert.ok(!fs.existsSync(path.join(folder.fsPath, 'made')));
    say('ok stopped');

    // The agent dies: the next message brings it back, in the same chat.
    harxes.agent.process.kill('SIGKILL');
    await until('the end of the agent', () => !harxes.agent);
    harxes.send({ text: 'still there' });
    await until('an answer', () => !harxes.chat.busy && JSON.stringify(harxes.chat.log).includes('You said: still there'));
    say('ok restarted');

    // Another chat, then back to the first from what was saved.
    await vscode.commands.executeCommand('harxes.new');
    assert.notEqual(harxes.chat, first);
    harxes.chats.delete(first.id);
    await harxes.reopen({ sessionId: first.id, title: 'x' });
    assert.ok(JSON.stringify(harxes.chat.log).includes('You said: still there'));
    assert.equal(harxes.chat.log[0].type, 'user');
    assert.ok(harxes.chat.log[0].checkpoint);
    say('ok reopened');

    // The light bulb on a problem.
    const problems = vscode.languages.createDiagnosticCollection('test');
    problems.set(file, [new vscode.Diagnostic(new vscode.Range(0, 0, 0, 3), 'bad word')]);
    const actions = await vscode.commands.executeCommand('vscode.executeCodeActionProvider', file, new vscode.Range(0, 0, 0, 3));
    const fix = actions.find((one) => one.title === 'Fix with Harxes');
    await vscode.commands.executeCommand(fix.command.command, ...fix.command.arguments);
    assert.ok(JSON.stringify(harxes.chat.log).includes('a.txt:1: bad word'));
    say('ok fix a problem');

    // An error that appears after an edit is pointed out.
    problems.clear();
    fs.writeFileSync(file.fsPath, 'one\n');
    const slow = harxes.send({ text: 'edit it' });
    await until('the question', () => waiting()?.diff);
    await vscode.commands.executeCommand('harxes.accept');
    problems.set(file, [new vscode.Diagnostic(new vscode.Range(0, 0, 0, 3), 'fresh error')]);
    await slow;
    await until('the report', () => harxes.chat.log.at(-1).type === 'problems');
    assert.deepEqual(harxes.chat.log.at(-1).problems, ['a.txt:1: fresh error']);
    say('ok new errors');

    // The agent sees the editor's errors, and the terminal once allowed.
    await harxes.send({ text: 'check it' });
    assert.ok(JSON.stringify(harxes.chat.log).includes('Result: a.txt:1: error: fresh error'));
    const shell = vscode.window.createTerminal('mine');
    shell.show(true);
    const ready = await until('the shell', () => shell.shellIntegration);
    ready.executeCommand('echo from-the-terminal');
    await until('its output', () => harxes.terminal.text().includes('exit code 0'));
    harxes.send({ text: 'terminal' });
    await until('the question', () => waiting());
    assert.equal(waiting().shown.call.title, 'Let the agent read your terminal?');
    harxes.answer(waiting().id, 'yes');
    await idle();
    assert.ok(JSON.stringify(harxes.chat.log).includes('$ echo from-the-terminal  (exit code 0)\\nfrom-the-terminal'));
    shell.dispose();
    say('ok errors and terminal');

    // A plan is commented on, sent back, and then built.
    const setMode = (value) => harxes.agent.request('session/set_config_option', { sessionId: harxes.chat.id, configId: 'mode', value });
    await setMode('plan');
    await harxes.send({ text: 'plan something' });
    assert.ok(harxes.chat.log.some((one) => one.type === 'plan'));
    await harxes.openPlan(harxes.chat);
    const controller = vscode.comments.createCommentController('t', 't');
    const thread = controller.createCommentThread(harxes.chat.planUri, new vscode.Range(0, 0, 0, 0), []);
    await vscode.commands.executeCommand('harxes.plan.comment', { thread, text: 'not like this' });
    await vscode.commands.executeCommand('harxes.plan.send');
    assert.ok(JSON.stringify(harxes.chat.log).includes('> You said: plan something\\nnot like this'));
    await vscode.commands.executeCommand('harxes.plan.go');
    assert.ok(JSON.stringify(harxes.chat.log).includes('The plan is approved'));
    assert.equal(harxes.chat.options.find((one) => one.id === 'mode').currentValue, 'ask');
    say('ok plan');

    // Two chats at once, one of them in a tab.
    const side = harxes.chat;
    await vscode.commands.executeCommand('harxes.newTab');
    const tab = harxes.chat;
    assert.notEqual(tab, side);
    await until('the tab', () => tab.open);
    await Promise.all([harxes.send({ text: 'in the tab' }, tab), harxes.send({ text: 'in the side bar' }, side)]);
    assert.ok(JSON.stringify(tab.log).includes('You said: in the tab'));
    assert.ok(!JSON.stringify(tab.log).includes('in the side bar'));
    assert.ok(JSON.stringify(side.log).includes('You said: in the side bar'));
    say('ok two chats');
    say('done');
  } catch (error) {
    say(`FAILED ${error.stack}`);
    throw error;
  }
};
