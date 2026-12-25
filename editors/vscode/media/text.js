// Markdown, code colours and diffs as plain data. Nothing here makes HTML, so
// what a model writes can only ever become text on the page.
'use strict';

const Text = (() => {
  const FENCE = /^ {0,3}(`{3,}|~{3,})\s*([^\s`]*).*$/;
  const ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/;
  const RULE = /^ {0,3}([-*_])(\s*\1){2,}\s*$/;
  const HEADING = /^ {0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;
  const ROW = /^\s*\|.*\|\s*$/;
  const DIVIDER = /^\s*\|?(\s*:?-+:?\s*\|)+\s*:?-*:?\s*\|?\s*$/;

  /** Blocks: paragraph, heading, code, list, quote, table, rule. */
  function blocks(source) {
    const lines = source.replace(/\r\n?/g, '\n').split('\n');
    const out = [];
    let at = 0;
    const plain = (line) =>
      line.trim() && !FENCE.test(line) && !ITEM.test(line) && !RULE.test(line) &&
      !HEADING.test(line) && !/^ {0,3}>/.test(line);
    while (at < lines.length) {
      const line = lines[at];
      const fence = line.match(FENCE);
      if (!line.trim()) {
        at++;
      } else if (fence) {
        const [, mark, language] = fence;
        const code = [];
        at++;
        // A block still being written has no end yet.
        while (at < lines.length && !(lines[at].trim().startsWith(mark) && !lines[at].trim().slice(mark.length).replaceAll(mark[0], ''))) {
          code.push(lines[at++]);
        }
        at++;
        out.push({ type: 'code', language, text: code.join('\n') });
      } else if (HEADING.test(line)) {
        const [, marks, text] = line.match(HEADING);
        out.push({ type: 'heading', level: marks.length, inline: inline(text) });
        at++;
      } else if (RULE.test(line)) {
        out.push({ type: 'rule' });
        at++;
      } else if (/^ {0,3}>/.test(line)) {
        const quoted = [];
        while (at < lines.length && /^ {0,3}>/.test(lines[at])) quoted.push(lines[at++].replace(/^ {0,3}> ?/, ''));
        out.push({ type: 'quote', blocks: blocks(quoted.join('\n')) });
      } else if (ITEM.test(line)) {
        const [, indent, first] = line.match(ITEM);
        const ordered = /\d/.test(first);
        const list = { type: 'list', ordered, start: ordered ? parseInt(first, 10) : 1, items: [] };
        while (at < lines.length) {
          const item = lines[at].match(ITEM);
          if (!item || item[1].length !== indent.length || /\d/.test(item[2]) !== ordered) break;
          const width = item[0].length - item[3].length;
          const inner = [item[3]];
          at++;
          while (at < lines.length) {
            const next = lines[at];
            const deeper = next.search(/\S/) > indent.length;
            const more = !next.trim() && (lines[at + 1] ?? '').search(/\S/) > indent.length;
            const lazy = plain(next) && inner.at(-1).trim() && !ROW.test(next);
            if (!deeper && !more && !lazy) break;
            inner.push(next.slice(Math.min(width, Math.max(0, next.search(/\S/)))));
            at++;
          }
          list.items.push(blocks(inner.join('\n')));
          // One blank line between items does not end the list.
          if (!lines[at]?.trim() && ITEM.test(lines[at + 1] ?? '')) at++;
        }
        out.push(list);
      } else if (ROW.test(line) && DIVIDER.test(lines[at + 1] ?? '')) {
        const cells = (row) => row.trim().replace(/^\||\|$/g, '').split(/(?<!\\)\|/)
          .map((cell) => inline(cell.trim().replaceAll('\\|', '|')));
        const table = { type: 'table', head: cells(line), rows: [] };
        at += 2;
        while (at < lines.length && ROW.test(lines[at])) table.rows.push(cells(lines[at++]));
        out.push(table);
      } else {
        const text = [line];
        at++;
        while (at < lines.length && plain(lines[at]) && !(ROW.test(lines[at]) && DIVIDER.test(lines[at + 1] ?? ''))) {
          text.push(lines[at++]);
        }
        out.push({ type: 'paragraph', inline: inline(text.join('\n')) });
      }
    }
    return out;
  }

  /** Pieces of a line: text, code, strong, em, strike, link, file. */
  function inline(source) {
    const out = [];
    const add = (text) => {
      if (!text) return;
      if (out.at(-1)?.type === 'text') out.at(-1).text += text;
      else out.push({ type: 'text', text });
    };
    const kinds = [
      [/^(`+)([\s\S]*?[^`])\1(?!`)/, (m) => {
        const text = m[2].replace(/^ (.*) $/s, '$1');
        const file = asFile(text);
        return file ? { type: 'file', text, ...file } : { type: 'code', text };
      }],
      [/^\*\*(?=\S)([\s\S]*?\S)\*\*/, (m) => ({ type: 'strong', inline: inline(m[1]) })],
      [/^\*(?=[^\s*])([\s\S]*?[^\s*])\*(?!\*)/, (m) => ({ type: 'em', inline: inline(m[1]) })],
      [/^~~(?=\S)([\s\S]*?\S)~~/, (m) => ({ type: 'strike', inline: inline(m[1]) })],
      [/^\[([^\]\n]+)\]\(<?([^)\s>]+)>?(?:\s+"[^"]*")?\)/, (m) => {
        if (/^https?:\/\//.test(m[2])) return { type: 'link', url: m[2], inline: inline(m[1]) };
        const file = asFile(m[2].replace(/#L?(\d+).*$/, ':$1'));
        return file ? { type: 'file', text: m[1], ...file } : { type: 'text', text: m[0] };
      }],
      [/^https?:\/\/[^\s<>)\]]*[^\s<>)\].,;:!?'"]/, (m) => ({ type: 'link', url: m[0], inline: [{ type: 'text', text: m[0] }] })],
    ];
    let at = 0;
    while (at < source.length) {
      const next = source.slice(at).search(/[`*~[\\]|https?:\/\//);
      if (next < 0) {
        add(source.slice(at));
        break;
      }
      add(source.slice(at, at + next));
      at += next;
      const rest = source.slice(at);
      if (rest[0] === '\\') {
        const escaped = /^\\[!-/:-@[-`{-~]/.test(rest);
        add(escaped ? rest[1] : '\\');
        at += escaped ? 2 : 1;
        continue;
      }
      const found = kinds.map(([shape, make]) => [rest.match(shape), make]).find(([match]) => match);
      if (found) {
        const piece = found[1](found[0]);
        if (piece.type === 'text') add(piece.text);
        else out.push(piece);
        at += found[0][0].length;
      } else {
        add(rest[0]);
        at++;
      }
    }
    return out;
  }

  /** `src/a.rs:12` as a file and line. */
  function asFile(text) {
    const match = text.match(/^((?:[\w@.+-]*\/)*[\w@.+-]*\.[A-Za-z][\w]{0,9})(?::(\d+)(?::\d+|-\d+)?)?$/);
    // `a.b` alone is more often code than a file.
    if (!match || (!match[1].includes('/') && !match[2] && !/\.(rs|js|ts|tsx|jsx|py|go|java|kt|swift|c|h|cpp|cs|rb|php|md|json|toml|ya?ml|html|css|sh|sql|txt|lock)$/.test(match[1]))) {
      return undefined;
    }
    return { path: match[1], line: match[2] ? Number(match[2]) : undefined };
  }

  const WORDS = new Set(('abstract as async await bool boolean break case catch char class const constexpr continue crate def ' +
    'default defer del delete do double elif else end enum except export extends extern false final finally float fn for ' +
    'from func function go goto guard if impl implements import in include inline instanceof int interface is lambda let ' +
    'long loop match mod module move mut namespace new nil none not null or and package pass private protected protocol pub public ' +
    'raise readonly ref return self short sizeof static struct super switch template this throw throws trait true try type ' +
    'typedef typeof undefined union unsafe unsigned use using val var virtual void volatile when where while with yield ' +
    'None True False select insert update create table then fi done echo').split(' '));
  const HASHED = /^(py|python|sh|bash|zsh|shell|rb|ruby|ya?ml|toml|make|makefile|dockerfile|r|perl|elixir|conf|ini)$/i;

  /** Code as [kind, text] pieces; kinds: comment, string, number, word, or none. */
  function colours(code, language) {
    if (/^(diff|patch)$/i.test(language)) {
      return code.split(/(?<=\n)/).map((line) =>
        [/^\+(?!\+\+)/.test(line) ? 'added' : /^-(?!--)/.test(line) ? 'removed' : '', line]);
    }
    if (!language || /^(text|txt|plain|console|output|md|markdown)$/i.test(language) || code.length > 60_000) return [['', code]];
    const comment = HASHED.test(language) ? '#[^\\n]*' : /^(sql|lua|haskell|hs)$/i.test(language)
      ? '--[^\\n]*' : /^(html|xml|svg|vue)$/i.test(language) ? '<!--[\\s\\S]*?(?:-->|$)' : '\\/\\/[^\\n]*|\\/\\*[\\s\\S]*?(?:\\*\\/|$)';
    // A Rust lifetime looks like the start of a character.
    const single = /^(rs|rust)$/i.test(language) ? "'(?:\\\\.|[^'\\\\])'" : "'(?:\\\\.|[^'\\\\\\n])*'?";
    const shape = new RegExp(`(${comment})|("(?:\\\\.|[^"\\\\])*"?|${single}|\`(?:\\\\.|[^\`\\\\])*\`?)|(\\b\\d[\\w.]*)|([A-Za-z_]\\w*)`, 'g');
    const out = [];
    const add = (kind, text) => {
      if (!text) return;
      if (out.at(-1)?.[0] === kind) out.at(-1)[1] += text;
      else out.push([kind, text]);
    };
    let last = 0;
    for (const match of code.matchAll(shape)) {
      add('', code.slice(last, match.index));
      const kind = match[1] ? 'comment' : match[2] ? 'string' : match[3] ? 'number' : WORDS.has(match[4]) ? 'word' : '';
      add(kind, match[0]);
      last = match.index + match[0].length;
    }
    add('', code.slice(last));
    return out;
  }

  /**
   * Changed lines with a little around them: `sign`, `text`, and the line
   * numbers `old` and `now`. A row with the sign `…` stands for lines left out.
   */
  function diff(before, after, around = 3) {
    const split = (text) => (text ? text.replace(/\n$/, '').split('\n') : []);
    const [a, b] = [split(before ?? ''), split(after ?? '')];
    let top = 0;
    while (top < a.length && top < b.length && a[top] === b[top]) top++;
    let tail = 0;
    while (tail < a.length - top && tail < b.length - top && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
    const [left, right] = [a.slice(top, a.length - tail), b.slice(top, b.length - tail)];
    const rows = [];
    for (let i = 0; i < top; i++) rows.push({ sign: ' ', text: a[i], old: i + 1, now: i + 1 });
    let [x, y] = [0, 0];
    const drop = () => rows.push({ sign: '-', text: left[x], old: top + ++x });
    const gain = () => rows.push({ sign: '+', text: right[y], now: top + ++y });
    if (left.length * right.length <= 1_000_000) {
      const width = right.length + 1;
      const best = new Uint32Array((left.length + 1) * width);
      for (let i = left.length - 1; i >= 0; i--) {
        for (let j = right.length - 1; j >= 0; j--) {
          best[i * width + j] = left[i] === right[j]
            ? best[(i + 1) * width + j + 1] + 1
            : Math.max(best[(i + 1) * width + j], best[i * width + j + 1]);
        }
      }
      while (x < left.length && y < right.length) {
        if (left[x] === right[y]) rows.push({ sign: ' ', text: left[x], old: top + ++x, now: top + ++y });
        else if (best[(x + 1) * width + y] >= best[x * width + y + 1]) drop();
        else gain();
      }
    }
    while (x < left.length) drop();
    while (y < right.length) gain();
    for (let i = tail; i > 0; i--) {
      rows.push({ sign: ' ', text: a[a.length - i], old: a.length - i + 1, now: b.length - i + 1 });
    }
    const near = new Array(rows.length).fill(false);
    rows.forEach((row, index) => {
      if (row.sign === ' ') return;
      for (let i = Math.max(0, index - around); i <= Math.min(rows.length - 1, index + around); i++) near[i] = true;
    });
    const out = [];
    rows.forEach((row, index) => {
      if (near[index]) out.push(row);
      else if (out.length && out.at(-1).sign !== '…') out.push({ sign: '…', text: '' });
    });
    if (out.at(-1)?.sign === '…') out.pop();
    return {
      rows: out,
      added: rows.filter((row) => row.sign === '+').length,
      removed: rows.filter((row) => row.sign === '-').length,
    };
  }

  return { blocks, inline, colours, diff };
})();

if (typeof module !== 'undefined') module.exports = Text;
