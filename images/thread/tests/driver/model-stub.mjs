// A stub model server for OpenCode: Anthropic Messages, OpenAI chat completions and Ollama's listing. Fictional and
// local. The last message of the person says what the model does: `RUN <command>` runs it in the shell, `AGENT
// <command>` lets a subagent run it, `SLOW` takes long; anything else is answered with "Answer to: <its last line>".
//
//   node model-stub.mjs <port>     or     const { port, requests, close } = await startStub()
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { fileURLToPath } from 'node:url';

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
// Ollama's listing.
const details = { format: 'gguf', family: 'stub', families: ['stub'], parameter_size: '1B', quantization_level: 'Q4' };
const LISTS = {
  '/api/tags': { models: [{ name: 'stub:latest', model: 'stub:latest', size: 1, digest: 'd', modified_at: '2026-01-01T00:00:00Z', details }] },
  '/api/show': { capabilities: ['completion', 'tools'], model_info: { 'general.architecture': 'stub', 'stub.context_length': 32768 }, details },
  '/api/version': { version: '0.9.0' },
  '/models': { object: 'list', data: [{ id: 'stub:latest', object: 'model' }] },
};

/** `requests`: what the models were asked; `result` is what a command printed, as the model sees it. */
export async function startStub(port = 0) {
  const requests = [];
  const server = createServer((req, res) => {
    const list = Object.entries(LISTS).find(([path]) => req.url.endsWith(path));
    if (list) {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(list[1]));
      return;
    }
    let raw = '';
    req.on('data', data => { raw += data; });
    req.on('end', async () => {
      const body = raw ? JSON.parse(raw) : {};
      const words = message => typeof message.content === 'string' ? message.content : (message.content ?? []).map(part => part.text ?? '').join('\n');
      const said = (body.messages ?? []).filter(m => m.role === 'user' && words(m).trim()).map(words).at(-1) ?? '';
      const last = body.messages?.at(-1);
      const answered = last?.role === 'tool' || (Array.isArray(last?.content) && last.content.some(part => part.type === 'tool_result'));
      // What a command printed, as the model sees it: a subagent's commands are only here.
      const result = !answered ? '' : typeof last.content === 'string' ? last.content : JSON.stringify(last.content.filter(part => part.type === 'tool_result' || part.type === 'text'));
      requests.push({ url: req.url, model: body.model, raw, result });
      const order = /^\W*(RUN|AGENT) (.+)$/m.exec(said);
      const tools = (body.tools ?? []).map(tool => tool.name ?? tool.function?.name);
      let call;
      if (order && !answered && tools.includes('shell')) {
        call = order[1] === 'RUN' || !tools.includes('subagent') ? ['shell', { command: order[2], description: 'Run it' }]
          : ['subagent', { agent: 'general', description: 'Run it', prompt: `RUN ${order[2]}` }];
      }
      const text = `Answer to: ${said.split('\n').filter(Boolean).at(-1)?.slice(0, 60)}`;
      if (/SLOW/.test(said)) await sleep(20_000);
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      const id = `c_${randomUUID().slice(0, 8)}`;
      if (req.url.includes('/chat/completions')) {
        const chunk = (delta, finish_reason = null, usage) => res.write(`data: ${JSON.stringify({ id, object: 'chat.completion.chunk', created: 1, model: body.model, choices: [{ index: 0, delta, finish_reason }], ...(usage && { usage }) })}\n\n`);
        if (call) chunk({ role: 'assistant', tool_calls: [{ index: 0, id, type: 'function', function: { name: call[0], arguments: JSON.stringify(call[1]) } }] });
        else chunk({ role: 'assistant', content: text });
        chunk({}, call ? 'tool_calls' : 'stop', { prompt_tokens: 100, completion_tokens: 7, total_tokens: 107 });
        res.end('data: [DONE]\n\n');
        return;
      }
      const event = (type, data) => res.write(`event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`);
      event('message_start', { message: { id, type: 'message', role: 'assistant', model: body.model, content: [], usage: { input_tokens: 100, output_tokens: 1 } } });
      event('content_block_start', { index: 0, content_block: call ? { type: 'tool_use', id, name: call[0], input: {} } : { type: 'text', text: '' } });
      event('content_block_delta', { index: 0, delta: call ? { type: 'input_json_delta', partial_json: JSON.stringify(call[1]) } : { type: 'text_delta', text } });
      event('content_block_stop', { index: 0 });
      event('message_delta', { delta: { stop_reason: call ? 'tool_use' : 'end_turn' }, usage: { output_tokens: 7 } });
      event('message_stop', {});
      res.end();
    });
  }).listen(port, '127.0.0.1');
  await once(server, 'listening');
  return { port: server.address().port, requests, close: () => server.close() };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) await startStub(Number(process.argv[2]));
