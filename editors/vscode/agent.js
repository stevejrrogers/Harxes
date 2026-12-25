// Talks to `harxes-cli --acp`: one JSON message per line, both ways.
'use strict';
const { spawn } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

/** The program to run: the one the user chose, else the first one found. */
function findProgram(chosen, extensionFolder) {
  const name = process.platform === 'win32' ? 'harxes-cli.exe' : 'harxes-cli';
  if (chosen) {
    return chosen.replace(/^~(?=\/|$)/, os.homedir());
  }
  const folders = [
    path.join(extensionFolder, 'bin'),
    ...(process.env.PATH || '').split(path.delimiter),
    path.join(os.homedir(), '.cargo', 'bin'),
    // Started from a checkout of Harxes itself.
    path.join(extensionFolder, '..', '..', 'target', 'release'),
  ];
  return folders
    .filter((folder) => path.isAbsolute(folder))
    .map((folder) => path.join(folder, name))
    .find((file) => {
      try {
        fs.accessSync(file, fs.constants.X_OK);
        return fs.statSync(file).isFile();
      } catch {
        return false;
      }
    });
}

class Agent {
  /**
   * `handlers`: `notification(method, params)`, `request(id, method, params)`
   * and `closed(reason)`.
   */
  constructor(program, cwd, handlers) {
    this.handlers = handlers;
    this.waiting = new Map();
    this.nextId = 1;
    this.errors = '';
    this.process = spawn(program, ['--acp'], { cwd, stdio: 'pipe' });
    this.process.on('error', (error) => this.close(error.message));
    this.process.on('exit', (code) => {
      this.close(this.errors.trim().split('\n').pop() || `it ended with code ${code}`);
    });
    // A write to a program that is gone; `exit` tells the story.
    this.process.stdin.on('error', () => {});
    this.process.stderr.setEncoding('utf8');
    this.process.stderr.on('data', (text) => {
      this.errors = (this.errors + text).slice(-4000);
    });
    let rest = '';
    this.process.stdout.setEncoding('utf8');
    this.process.stdout.on('data', (text) => {
      const lines = (rest + text).split('\n');
      rest = lines.pop();
      for (const line of lines) this.receive(line);
    });
  }

  receive(line) {
    let message;
    try {
      message = JSON.parse(line);
    } catch {
      return;
    }
    if (message.method === undefined) {
      const waiting = this.waiting.get(message.id);
      this.waiting.delete(message.id);
      if (!waiting) return;
      if (message.error) {
        const error = new Error(message.error.message);
        error.code = message.error.code;
        waiting.reject(error);
      } else {
        waiting.resolve(message.result);
      }
    } else if (message.id === undefined) {
      this.handlers.notification(message.method, message.params);
    } else {
      this.handlers.request(message.id, message.method, message.params);
    }
  }

  write(message) {
    if (!this.closed) {
      this.process.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
    }
  }

  request(method, params) {
    if (this.closed) return Promise.reject(new Error('Harxes is not running'));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.waiting.set(id, { resolve, reject });
      this.write({ id, method, params });
    });
  }

  notify(method, params) {
    this.write({ method, params });
  }

  respond(id, result) {
    this.write({ id, result });
  }

  refuse(id, text) {
    this.write({ id, error: { code: -32601, message: text } });
  }

  close(reason) {
    if (this.closed) return;
    this.closed = true;
    for (const { reject } of this.waiting.values()) {
      reject(new Error(`Harxes stopped: ${reason}`));
    }
    this.waiting.clear();
    this.handlers.closed(reason);
  }

  /** Closing its input lets it save the running chats first. */
  dispose() {
    this.handlers = { notification() {}, request() {}, closed() {} };
    this.process.stdin.end();
    const late = setTimeout(() => this.process.kill(), 3000);
    late.unref();
    this.process.on('exit', () => clearTimeout(late));
  }
}

module.exports = { Agent, findProgram };
