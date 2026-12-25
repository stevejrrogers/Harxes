'use strict';
const test = require('node:test');
const assert = require('node:assert');
const Text = require('../media/text.js');

test('markdown becomes blocks', () => {
  const source = '# Hi *you*\n\nSome **bold** `code`\nnext\n\n1. one\n   - in\n2. two\n\n| a | b |\n|---|:-:|\n| `x\\|y` | 2 |\n\n> q\n\n---\n```rs\nfn a() {}\n\n```\nend';
  const found = Text.blocks(source);
  assert.deepEqual(found.map((block) => block.type),
    ['heading', 'paragraph', 'list', 'table', 'quote', 'rule', 'code', 'paragraph']);
  assert.equal(found[2].items.length, 2);
  assert.equal(found[2].items[0][1].type, 'list');
  assert.equal(found[3].rows[0].length, 2);
  assert.equal(found[6].text, 'fn a() {}\n');
});

test('a reply that is still being written does not hang or lose text', () => {
  const source = 'a\n\n```js\nlet x = `1`;\n```\n- **b\n  - [c](d\n\n| x |\n|--|';
  for (let end = 0; end <= source.length; end++) Text.blocks(source.slice(0, end));
  assert.equal(Text.blocks('```js\nlet x')[0].text, 'let x');
  assert.equal(Text.inline('2 * 3 * 4 **x')[0].text, '2 * 3 * 4 **x');
});

test('links and files are told apart, and scripts are only text', () => {
  const kinds = (text) => Text.inline(text).map((piece) => piece.type);
  assert.deepEqual(kinds('see https://a.dev/x. ok'), ['text', 'link', 'text']);
  assert.deepEqual(Text.inline('[main](src/a.rs#L12)')[0], { type: 'file', text: 'main', path: 'src/a.rs', line: 12 });
  assert.equal(Text.inline('`src/a.rs:7`')[0].line, 7);
  assert.deepEqual(kinds('`foo.bar`'), ['code']);
  assert.deepEqual(kinds('[x](javascript:alert(1))'), ['text']);
  assert.deepEqual(kinds('[x](command:a.b)'), ['text']);
  assert.deepEqual(kinds('<img onerror=x>'), ['text']);
});

test('colouring keeps every character', () => {
  const code = 'fn a<\'a>(x: &\'a str) -> char { \'x\' } // "no"\nlet s = "a // b"; 0x1f';
  const pieces = Text.colours(code, 'rust');
  assert.equal(pieces.map(([, text]) => text).join(''), code);
  assert.ok(pieces.some(([kind, text]) => kind === 'comment' && text === '// "no"'));
  assert.ok(pieces.some(([kind, text]) => kind === 'string' && text === '"a // b"'));
});

test('a diff shows changes with a little around them', () => {
  const lines = Array.from({ length: 30 }, (_, i) => `line ${i + 1}`);
  const after = [...lines];
  after[4] = 'five';
  after.splice(20, 1);
  const { rows, added, removed } = Text.diff(lines.join('\n'), after.join('\n'));
  assert.deepEqual([added, removed], [1, 2]);
  assert.equal(rows.filter((row) => row.sign === '…').length, 1);
  assert.deepEqual(rows.find((row) => row.sign === '+'), { sign: '+', text: 'five', now: 5 });
  const last = rows.at(-1);
  assert.deepEqual([last.old, last.now], [24, 23]);
  assert.equal(Text.diff(null, 'a\nb\n').added, 2);
  assert.equal(Text.diff('same', 'same').rows.length, 0);
});
