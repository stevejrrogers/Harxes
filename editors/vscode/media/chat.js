// The chat panel. It only shows what the extension tells it; pages are built
// from elements and text, never from HTML.
'use strict';

const host = acquireVsCodeApi();
const post = (type, more) => host.postMessage({ type, ...more });

function el(name, props = {}, ...children) {
  const node = document.createElement(name);
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === false) continue;
    if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    else if (key === 'class') node.className = value;
    else node.setAttribute(key, value === true ? '' : value);
  }
  node.append(...children.flat().filter((child) => child !== undefined && child !== false));
  return node;
}

const SHAPES = {
  back: 'M6 3 3 6l3 3M3 6h6.500a3.500 3.500 0 0 1 0 7H6',
  send: 'M8 13V3M3.5 7.5 8 3l4.5 4.5',
  stop: 'M4.5 4.5h7v7h-7z',
  chevron: 'M6 4l4 4-4 4',
  down: 'M4 6l4 4 4-4',
  close: 'M4 4l8 8M12 4l-8 8',
  copy: 'M6 6h7v7H6zM10 6V3H3v7h3',
  insert: 'M8 3v7M5 7l3 3 3-3M3 13h10',
  image: 'M3 3h10v10H3zM3 11l3-3 2 2 3-4 2 3',
  read: 'M4 2.5h5L12 6v7.5H4zM9 2.5V6h3',
  edit: 'M3 13l.7-3L10.5 3.2l2.3 2.3L6 12.3z',
  execute: 'M3 5l3 3-3 3M8 11h5',
  search: 'M7 11.5a4.5 4.5 0 1 0 0-9 4.5 4.5 0 0 0 0 9zM10.5 10.5 14 14',
  fetch: 'M8 14A6 6 0 1 0 8 2a6 6 0 0 0 0 12zM2 8h12M8 2c2 2 2.5 4 2.5 6S10 12 8 14c-2-2-2.5-4-2.5-6S6 4 8 2z',
  think: 'M8 3v2M8 11v2M3 8h2M11 8h2M8 6.2A1.8 1.8 0 1 0 8 9.8 1.8 1.8 0 0 0 8 6.2z',
  other: 'M8 6.2A1.8 1.8 0 1 0 8 9.8 1.8 1.8 0 0 0 8 6.2z',
};

function icon(name) {
  const make = (tag, props) => {
    const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
    for (const [key, value] of Object.entries(props)) node.setAttribute(key, value);
    return node;
  };
  const svg = make('svg', { viewBox: '0 0 16 16', class: 'icon', 'aria-hidden': 'true' });
  svg.append(make('path', { d: SHAPES[name] ?? SHAPES.other }));
  return svg;
}

// ---- Markdown ----

function inline(pieces) {
  return pieces.map((piece) => {
    switch (piece.type) {
      case 'text': return document.createTextNode(piece.text);
      case 'code': return el('code', {}, piece.text);
      case 'link':
        return el('a', { href: '#', title: piece.url, onclick: (event) => {
          event.preventDefault();
          post('link', { url: piece.url });
        } }, inline(piece.inline));
      case 'file':
        return el('a', { href: '#', class: 'file', title: 'Open in the editor', onclick: (event) => {
          event.preventDefault();
          post('open', { path: piece.path, line: piece.line });
        } }, piece.text);
      default:
        return el({ strong: 'strong', em: 'em', strike: 's' }[piece.type], {}, inline(piece.inline));
    }
  });
}

function code(text, language) {
  const copy = el('button', { class: 'quiet', title: 'Copy', 'aria-label': 'Copy', onclick: () => {
    post('copy', { text });
    copy.replaceChildren('Copied');
    setTimeout(() => copy.replaceChildren(icon('copy')), 1500);
  } }, icon('copy'));
  const insert = el('button', {
    class: 'quiet', title: 'Insert at the cursor', 'aria-label': 'Insert at the cursor',
    onclick: () => post('insert', { text }),
  }, icon('insert'));
  const pieces = Text.colours(text, language).map(([kind, part]) =>
    kind ? el('span', { class: `code-${kind}` }, part) : part);
  return el('div', { class: 'code' },
    el('div', { class: 'code-bar' }, el('span', {}, language || 'text'), insert, copy),
    el('pre', {}, el('code', {}, pieces)));
}

function markdown(source) {
  const show = (block) => {
    switch (block.type) {
      case 'heading': return el(`h${Math.min(block.level + 1, 6)}`, {}, inline(block.inline));
      case 'code': return code(block.text, block.language);
      case 'rule': return el('hr');
      case 'quote': return el('blockquote', {}, block.blocks.map(show));
      case 'list':
        return el(block.ordered ? 'ol' : 'ul', { start: block.ordered ? block.start : undefined },
          block.items.map((item) => el('li', {}, item.map(show))));
      case 'table':
        return el('div', { class: 'table' }, el('table', {},
          el('thead', {}, el('tr', {}, block.head.map((cell) => el('th', {}, inline(cell))))),
          el('tbody', {}, block.rows.map((row) => el('tr', {}, row.map((cell) => el('td', {}, inline(cell))))))));
      default: return el('p', {}, inline(block.inline));
    }
  };
  return Text.blocks(source).map(show);
}

function changes({ rows }, most = 400) {
  const shown = rows.slice(0, most).map((row) => {
    const kind = { '+': 'added', '-': 'removed', '…': 'gap' }[row.sign] ?? '';
    return el('div', { class: `row ${kind}` },
      el('span', { class: 'number' }, String(row.now ?? row.old ?? '')),
      el('span', { class: 'sign' }, row.sign), el('span', { class: 'line' }, row.text || ' '));
  });
  if (rows.length > most) shown.push(el('div', { class: 'row gap' }, `${rows.length - most} more lines`));
  return el('div', { class: 'diff' }, shown);
}

// ---- The page ----

const log = el('main', { class: 'log', 'aria-live': 'polite' });
const start = el('section', { class: 'start' });
const plan = el('details', { class: 'plan', hidden: true });
const questions = el('div', { class: 'questions' });
const queue = el('div', { class: 'queue' });
const chips = el('div', { class: 'chips' });
const popup = el('div', { class: 'popup', role: 'listbox', hidden: true });
const input = el('textarea', { rows: '1', 'aria-label': 'Message Harxes', placeholder: 'Ask, or describe a change' });
const mode = el('button', { class: 'choice', title: 'What Harxes may do without asking', onclick: () => post('choose', { option: 'mode' }) });
const model = el('button', { class: 'choice', title: 'Choose a model', onclick: () => post('choose', { option: 'model' }) });
const context = el('span', { class: 'context' });
const go = el('button', { class: 'go', onclick: () => (state.busy && !input.value.trim() ? post('stop') : submit()) });
const latest = el('button', { class: 'latest', hidden: true, title: 'Go to the end', 'aria-label': 'Go to the end', onclick: () => follow(true) }, icon('down'));
document.body.append(
  el('div', { class: 'scroll' }, start, log), latest,
  el('footer', {}, plan, questions, queue, el('div', { class: 'composer' }, popup, chips, input,
    el('div', { class: 'bar' }, mode, model, context, go))),
);
const scroll = document.querySelector('.scroll');

let state = { options: [], commands: [], queue: [], busy: false, folder: true };
let images = [];
/** The selected code the user took off this message, and the file they added. */
let refused;
let wholeFile = false;
let steps = new Map();
let speaking;
let working;
let following = true;

// ---- Following the end ----

function follow(now) {
  if (now) following = true;
  if (following) scroll.scrollTop = scroll.scrollHeight;
  latest.hidden = following;
}

scroll.addEventListener('scroll', () => {
  following = scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 40;
  latest.hidden = following;
});
new ResizeObserver(() => follow()).observe(log);

// ---- What happened ----

function add(node) {
  log.append(node);
  if (working) log.append(working);
  start.hidden = true;
  return node;
}

function user({ text, images = [], context, key, checkpoint }) {
  speaking = undefined;
  steps = new Map();
  plan.hidden = true;
  const shown = el('div', { class: 'words' }, text);
  const box = el('article', { class: 'user' }, shown,
    context && el('div', { class: 'chips' }, el('span', { class: 'chip' }, context)),
    images.length > 0 && el('div', { class: 'thumbs' }, images.map(({ type, data }) =>
      el('img', { src: `data:${type};base64,${data}`, alt: 'Attached image' }))));
  if (key) box.dataset.key = key;
  if (checkpoint) offerRewind(box, checkpoint);
  add(box);
  // A long message is folded, so that the answer stays in reach.
  if (shown.scrollHeight > 220) {
    shown.classList.add('folded');
    const more = el('button', { class: 'more', onclick: () => {
      more.textContent = shown.classList.toggle('folded') ? 'Show all' : 'Show less';
    } }, 'Show all');
    shown.after(more);
  }
  follow(true);
}

function offerRewind(box, checkpoint) {
  box.querySelector('.rewind')?.remove();
  box.append(el('button', {
    class: 'quiet rewind', title: 'Put the files back to before this message',
    onclick: () => post('rewind', { checkpoint }),
  }, icon('back'), 'Restore files'));
}

function speak(id, text) {
  if (speaking?.id !== id) {
    const node = add(el('article', { class: 'agent' }));
    speaking = { id, text: '', node };
  }
  const one = speaking;
  one.text += text;
  // Many pieces arrive between two frames; drawing once is enough.
  one.drawing ??= requestAnimationFrame(() => {
    one.drawing = undefined;
    one.node.replaceChildren(...markdown(one.text));
    follow();
  });
}

function step(update) {
  let one = steps.get(update.toolCallId);
  if (!one) {
    speaking = undefined;
    one = { node: el('details', { class: 'step' }) };
    // Built when opened: a long chat has thousands of these.
    one.node.addEventListener('toggle', () => fill(one));
    steps.set(update.toolCallId, one);
    add(one.node);
  }
  // Text that comes with the result does not replace the change itself.
  const change = one.content?.find((part) => part.type === 'diff');
  Object.assign(one, Object.fromEntries(Object.entries(update).filter(([, value]) => value != null)));
  one.change = one.content?.find((part) => part.type === 'diff') ?? change;
  const [path] = (one.locations ?? []).map((place) => place.path);
  const counted = one.change && (one.counted ??= Text.diff(one.change.oldText, one.change.newText));
  const name = one.title ?? one.name ?? 'Step';
  one.node.className = `step ${one.status ?? 'pending'}`;
  one.node.replaceChildren(el('summary', { title: name },
    icon(one.kind), el('span', { class: 'title' }, name),
    counted && el('span', { class: 'count' },
      el('span', { class: 'plus' }, `+${counted.added}`), el('span', { class: 'minus' }, `−${counted.removed}`)),
    path && el('button', { class: 'quiet', title: one.change ? 'Show in the editor' : 'Open the file', onclick: (event) => {
      event.preventDefault();
      if (one.change) post('diff', { change: one.change });
      else post('open', { path });
    } }, 'Open'),
    icon('chevron')));
  one.filled = false;
  fill(one);
  follow();
}

function fill(one) {
  if (!one.node.open || one.filled) return;
  one.filled = true;
  const text = one.content?.filter((part) => part.type === 'content').map((part) => part.content.text ?? '').join('\n');
  const command = one.kind === 'execute' && one.rawInput?.command;
  one.node.append(el('div', { class: 'body' },
    command && el('pre', { class: 'command' }, command),
    one.change && changes(one.counted),
    text && el('pre', {}, text),
    !text && !one.change && one.status !== 'in_progress' && el('p', { class: 'quiet-text' }, 'No output')));
}

function showPlan(entries) {
  const done = entries.filter((entry) => entry.status === 'completed').length;
  const now = entries.find((entry) => entry.status === 'in_progress');
  plan.hidden = false;
  plan.replaceChildren(
    el('summary', {}, icon('chevron'), el('span', { class: 'title' }, now?.content ?? 'Plan'), el('span', {}, `${done}/${entries.length}`)),
    el('ul', {}, entries.map((entry) => el('li', { class: entry.status }, entry.content))));
}

function wait() {
  const since = Date.now();
  const words = el('span', {}, 'Working');
  working = el('div', { class: 'working' }, el('span', { class: 'pulse' }), words);
  working.timer = setInterval(() => {
    const seconds = Math.round((Date.now() - since) / 1000);
    words.textContent = questions.childElementCount ? 'Waiting for your answer' : `Working · ${seconds}s`;
  }, 1000);
  log.append(working);
}

function rest() {
  if (!working) return;
  clearInterval(working.timer);
  working.remove();
  working = undefined;
}

function note(kind, text, ...more) {
  speaking = undefined;
  add(el('div', { class: `note ${kind}` }, el('span', {}, text), ...more));
  follow();
}

function ask({ id, call, options }) {
  if (questions.querySelector(`[data-id="${id}"]`)) return;
  const change = call.content?.find((part) => part.type === 'diff');
  const text = call.content?.filter((part) => part.type === 'content').map((part) => part.content.text).join('\n');
  const command = call.rawInput?.command ?? (change ? undefined : text);
  const heading = { edit: 'Make this change?', execute: 'Run this command?', fetch: 'Open this page?' }[call.kind] ?? call.title;
  const answer = (option) => post('answer', { id, option });
  const buttons = options.map((option, index) => el('button', {
    class: index === 0 ? 'primary' : 'secondary', onclick: () => answer(option.optionId),
  }, option.name));
  const card = el('section', { class: 'ask', 'data-id': id, role: 'group', 'aria-label': heading },
    el('div', { class: 'ask-head' }, el('strong', {}, heading),
      change && el('button', { class: 'quiet', onclick: () => post('diff', { change }) }, 'Open diff')),
    change && el('div', { class: 'path' }, call.title),
    command && el('pre', { class: 'command' }, command),
    !command && !change && call.title !== heading && el('div', { class: 'path' }, call.title),
    change && changes(Text.diff(change.oldText, change.newText)),
    el('div', { class: 'buttons' }, buttons));
  card.accept = () => answer(options[0].optionId);
  card.refuse = () => answer(options.at(-1).optionId);
  questions.append(card);
  follow();
}

const REASONS = {
  cancelled: 'Stopped',
  max_turn_requests: 'Stopped at the step limit. Send "continue" to go on.',
  max_tokens: 'The reply reached its longest length.',
  refusal: 'The model declined to answer.',
};

function show(entry) {
  switch (entry.type) {
    case 'user': return user(entry);
    case 'end':
      if (REASONS[entry.reason]) note('info', REASONS[entry.reason]);
      break;
    case 'note':
      return note('info', entry.text, entry.undo && el('button', {
        class: 'secondary', onclick: (event) => {
          event.target.remove();
          post('rewind', { checkpoint: entry.undo, undo: true });
        },
      }, 'Undo'));
    case 'servers':
      return note('warning', entry.text, el('button', { class: 'secondary', onclick: (event) => {
        event.target.remove();
        post('servers');
      } }, 'Allow'), el('pre', { class: 'problems' }, entry.detail));
    case 'plan': {
      // Only the newest plan can be answered.
      log.querySelector('.note.planned')?.remove();
      const act = (action) => () => post('plan', { action });
      return note('planned', 'The plan is ready',
        el('button', { class: 'primary', onclick: act('go') }, 'Build it'),
        el('button', { class: 'secondary', onclick: act('open') }, 'Comment on it'));
    }
    case 'problems': {
      const count = entry.problems.length;
      const list = entry.problems.slice(0, 20).join('\n');
      return note('warning', `${count} new ${count === 1 ? 'error' : 'errors'} in the changed files`,
        el('button', { class: 'secondary', onclick: (event) => {
          event.target.remove();
          post('send', { text: `Fix the errors that appeared after your change:\n${list}`, images: [] });
        } }, 'Fix'), el('pre', { class: 'problems' }, list));
    }
    case 'error':
      return note('error', entry.text, entry.connect && el('button', { class: 'secondary', onclick: () => post('connect') }, 'Connect a provider'));
    case 'update': {
      const { update } = entry;
      if (update.sessionUpdate === 'agent_message_chunk') speak(update.messageId, update.content.text);
      else if (update.sessionUpdate === 'user_message_chunk') user({ text: update.content.text });
      else if (update.sessionUpdate.startsWith('tool_call')) step(update);
      else if (update.sessionUpdate === 'plan') showPlan(update.entries);
      else if (update.sessionUpdate === 'notice') note(update.severity, update.title);
    }
  }
}

// ---- State ----

const chosen = (id) => {
  const option = state.options.find((one) => one.id === id);
  const now = option?.options.find((one) => one.value === option.currentValue);
  return { value: option?.currentValue, name: now?.name || option?.currentValue };
};

function showState() {
  const permission = chosen('mode');
  mode.textContent = permission.name ?? '…';
  mode.dataset.mode = permission.value ?? '';
  model.textContent = chosen('model').name || 'Choose a model';
  const { usage } = state;
  const percent = usage?.size ? Math.min(100, Math.round((usage.used / usage.size) * 100)) : 0;
  context.textContent = [
    percent >= 50 && `${percent}% full`,
    usage?.cost?.amount >= 0.005 && `$${usage.cost.amount.toFixed(2)}`,
  ].filter(Boolean).join(' · ');
  context.title = usage?.size ? `${usage.used.toLocaleString()} of ${usage.size.toLocaleString()} tokens in use` : '';
  queue.replaceChildren(...state.queue.map((text, index) => el('div', { class: 'queued' },
    el('span', {}, text), el('button', { class: 'quiet', title: 'Remove', 'aria-label': 'Remove', onclick: () => post('unqueue', { index }) }, icon('close')))));
  if (state.busy && !working) wait();
  if (!state.busy) rest();
  showGo();
  showChips();
  showStart();
}

function showGo() {
  const stop = state.busy && !input.value.trim();
  go.replaceChildren(icon(stop ? 'stop' : 'send'));
  go.title = stop ? 'Stop (Esc)' : state.busy ? 'Send next (Enter)' : 'Send (Enter)';
  go.setAttribute('aria-label', go.title);
  go.disabled = !stop && !input.value.trim() && !images.length;
}

const sameCode = (one, other) => one && other && one.uri === other.uri && one.start === other.start && one.end === other.end;

/** The selected code that goes with the message, unless taken off. */
function attached() {
  const { selection } = state;
  return selection && !selection.whole && !sameCode(selection, refused) ? selection : undefined;
}

function showChips() {
  const { selection } = state;
  const chip = (name, title, remove) => el('span', { class: 'chip', title }, name,
    el('button', { class: 'quiet', title: 'Remove', 'aria-label': `Remove ${name}`, onclick: remove }, icon('close')));
  const code = attached();
  const shown = images.map((image, index) => chip(`Image ${index + 1}`, 'Attached image', () => {
    images.splice(index, 1);
    showChips();
    showGo();
  }));
  if (code) {
    const lines = code.start === code.end ? code.start : `${code.start}-${code.end}`;
    shown.unshift(chip(`${code.name}:${lines}`, 'The selected code is sent with your message', () => {
      refused = code;
      showChips();
    }));
  } else if (selection?.whole) {
    shown.unshift(wholeFile === selection.path
      ? chip(selection.name, 'This file is sent with your message', () => {
        wholeFile = false;
        showChips();
      })
      : el('button', { class: 'chip offer', title: 'Send the open file with your message', onclick: () => {
        wholeFile = selection.path;
        showChips();
        input.focus();
      } }, `+ ${selection.name}`));
  }
  chips.replaceChildren(...shown);
}

function showStart() {
  start.hidden = log.childElementCount > 0;
  if (start.hidden) return;
  const mac = navigator.platform.startsWith('Mac');
  const tip = (keys, text) => el('li', {}, el('kbd', {}, keys), el('span', {}, text));
  start.replaceChildren(...(state.folder
    ? [el('h1', {}, 'What are we building?'), el('ul', { class: 'tips' },
      tip(mac ? '⌘K H' : 'Ctrl+K H', 'Ask about the selected code'),
      tip('@', 'Mention a file'),
      tip('/', 'Commands'),
      tip('Esc', 'Stop'))]
    : [el('h1', {}, 'Open a folder to begin'), el('p', {}, 'Harxes reads and changes the files of a project.'),
      el('button', { class: 'primary', onclick: () => post('folder') }, 'Open Folder')]));
}

// ---- Writing a message ----

function grow() {
  input.style.height = 'auto';
  input.style.height = `${Math.min(input.scrollHeight, 220)}px`;
}

function submit() {
  let text = input.value.trim();
  if (!text && !images.length) return;
  if (wholeFile) text += ` @${wholeFile}`;
  const context = attached();
  post('send', { text, images, context });
  // The same selection is not sent again by the next message.
  refused = context ?? refused;
  images = [];
  wholeFile = false;
  input.value = '';
  popup.hidden = true;
  grow();
  showGo();
  showChips();
}

let offers = [];
let offer = 0;

function word() {
  const before = input.value.slice(0, input.selectionStart);
  const file = before.match(/(?:^|\s)@([^\s@]*)$/);
  if (file) return { kind: '@', needle: file[1], from: before.length - file[1].length };
  const command = before.match(/^\/([^\s]*)$/);
  if (command) return { kind: '/', needle: command[1], from: 1 };
  return undefined;
}

function suggest() {
  const typed = word();
  if (typed?.kind === '@') {
    if (typed.needle) post('files', { needle: typed.needle });
    else offerThese([]);
  } else if (typed) {
    const wanted = typed.needle.toLowerCase();
    offerThese(state.commands.filter((one) => one.name.toLowerCase().includes(wanted))
      .map((one) => ({ value: one.name, about: one.description })));
  } else {
    offerThese([]);
  }
}

function offerThese(list) {
  offers = list;
  offer = 0;
  popup.hidden = !list.length;
  popup.replaceChildren(...list.map((one, index) => el('div', {
    class: 'offer-row', role: 'option', 'aria-selected': String(index === 0),
    onmousedown: (event) => {
      event.preventDefault();
      take(index);
    },
  }, el('span', {}, one.value), one.about && el('small', {}, one.about))));
}

function move(by) {
  popup.children[offer].setAttribute('aria-selected', 'false');
  offer = (offer + by + offers.length) % offers.length;
  popup.children[offer].setAttribute('aria-selected', 'true');
  popup.children[offer].scrollIntoView({ block: 'nearest' });
}

function take(index) {
  const typed = word();
  if (!typed) return;
  const after = input.value.slice(input.selectionStart);
  const before = `${input.value.slice(0, typed.from)}${offers[index].value} `;
  input.value = before + after.trimStart();
  input.setSelectionRange(before.length, before.length);
  popup.hidden = true;
  input.focus();
  showGo();
}

input.addEventListener('input', () => {
  grow();
  showGo();
  suggest();
});
input.addEventListener('blur', () => {
  popup.hidden = true;
});
input.addEventListener('keydown', (event) => {
  // Enter also confirms a word in Vietnamese, Japanese and other input methods.
  if (event.isComposing || event.keyCode === 229) return;
  const { key } = event;
  if (!popup.hidden) {
    const act = {
      ArrowDown: () => move(1), ArrowUp: () => move(-1), Enter: () => take(offer), Tab: () => take(offer),
      Escape: () => {
        popup.hidden = true;
      },
    }[key];
    if (act) {
      event.preventDefault();
      event.stopPropagation();
      return act();
    }
  }
  if (key === 'Enter' && !event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey) {
    event.preventDefault();
    submit();
  }
});
input.addEventListener('paste', (event) => {
  for (const item of event.clipboardData.items) {
    if (!/^image\/(png|jpeg|gif|webp)$/.test(item.type)) continue;
    event.preventDefault();
    const reader = new FileReader();
    reader.onload = () => {
      images.push({ type: item.type, data: reader.result.split(',')[1] });
      showChips();
      showGo();
    };
    reader.readAsDataURL(item.getAsFile());
  }
});
document.addEventListener('keydown', (event) => {
  const card = questions.firstElementChild;
  if (event.key === 'Escape' && state.busy) post('stop');
  else if (card && !input.value && (event.metaKey || event.ctrlKey)) {
    if (event.key === 'Enter') card.accept();
    if (event.key === 'Backspace') card.refuse();
  }
});

window.addEventListener('message', ({ data }) => {
  switch (data.type) {
    case 'reset':
      rest();
      log.replaceChildren();
      questions.replaceChildren();
      plan.hidden = true;
      speaking = undefined;
      steps = new Map();
      data.entries.forEach(show);
      follow(true);
      break;
    case 'state':
      state = data;
      return showState();
    case 'files':
      // Typing went on while they were looked up.
      if (word()?.needle === data.needle) offerThese(data.files.map((value) => ({ value })));
      break;
    case 'ask': return ask(data);
    case 'answered':
      questions.querySelector(`[data-id="${data.id}"]`)?.remove();
      break;
    case 'checkpoint': {
      const box = log.querySelector(`[data-key="${data.key}"]`);
      if (box) offerRewind(box, data.id);
      break;
    }
    case 'planned':
      log.querySelector('.note.planned')?.remove();
      break;
    case 'focus':
      if (data.attach) {
        refused = undefined;
        showChips();
      }
      return input.focus();
    default: show(data);
  }
});

showState();
post('ready');
