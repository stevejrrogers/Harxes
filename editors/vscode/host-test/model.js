// Answers like a chat model: the last user message says what to do.
'use strict';
const http = require('node:http');

http.createServer((request, response) => {
  let body = '';
  request.on('data', (part) => (body += part));
  request.on('end', () => {
    if (request.method === 'GET') return response.end(JSON.stringify({ data: [{ id: 'small' }, { id: 'large' }] }));
    const last = JSON.parse(body).messages.at(-1);
    const call = (name, args) => ({
      content: 'On it.', tool_calls: [{ index: 0, id: `call_${Date.now()}`, function: { name, arguments: JSON.stringify(args) } }],
    });
    const text = String(last.content);
    let delta = { content: `You said: ${text}` };
    if (last.role === 'tool') delta = { content: `Result: ${text}` };
    else if (text.startsWith('edit')) delta = call('Edit', { path: 'a.txt', old_string: 'one', new_string: 'two' });
    else if (text.startsWith('check')) delta = call('Problems', {});
    else if (text.startsWith('terminal')) delta = call('Terminal', {});
    else if (text.startsWith('run')) delta = call('Bash', { command: 'touch made && sleep 30' });
    const events = [{ choices: [{ delta }] }, { choices: [], usage: { prompt_tokens: 10, completion_tokens: 2 } }];
    response.end(events.map((event) => `data: ${JSON.stringify(event)}\n\n`).join('') + 'data: [DONE]\n\n');
  });
}).listen(0, '127.0.0.1', function () {
  console.log(this.address().port);
});
