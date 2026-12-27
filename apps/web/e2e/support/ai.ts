import { createServer, type IncomingMessage, type Server } from 'node:http';

/*
 * The `ai` double of the Ask journey (plan HL6; ADR-0129): a scripted stand-in for the provider's
 * Messages API on the loopback port `dev/e2e.sh` points the server's `[ai.anthropic] base_url` at,
 * with a fictional key. Nothing reaches a real provider. The server's real `agent_loop` sends its
 * requests here; the script answers the first with one read tool call, which the server runs
 * through the real MCP gateway under the turn's grant, and the next (which carries the tool's
 * result) with a text that cites the ref it read.
 */

interface Block {
  type: string;
  name?: string;
  content?: unknown;
  is_error?: boolean;
}
interface MessagesBody {
  model?: string;
  tools?: { name: string }[];
  messages?: { role: string; content: string | Block[] }[];
}

/** What the double saw: every request body, in order. */
export interface ScriptedProvider {
  requests: MessagesBody[];
  close: () => Promise<void>;
}

const read = (request: IncomingMessage): Promise<string> =>
  new Promise((resolve, reject) => {
    let body = '';
    request.setEncoding('utf8');
    request.on('data', (chunk: string) => {
      body += chunk;
    });
    request.on('end', () => {
      resolve(body);
    });
    request.on('error', reject);
  });

const message = (stop: string, content: unknown[]) => ({
  id: `msg_e2e_${String(Date.now())}`,
  type: 'message',
  role: 'assistant',
  model: 'claude-opus-5-5',
  content,
  stop_reason: stop,
  stop_sequence: null,
  usage: { input_tokens: 12, output_tokens: 4 },
});

/** Whether the conversation already holds a tool's result (the loop's second request). */
export function hasToolResult(body: MessagesBody): boolean {
  return (body.messages ?? []).some(
    (m) => Array.isArray(m.content) && m.content.some((b) => b.type === 'tool_result'),
  );
}

/**
 * Serves the scripted loop on `WRAPT_E2E_AI_PORT`: a `wrapt_get` call for `ref` first, then the
 * answer `answer(ref)`. Any other path answers 404.
 */
export async function serveScriptedProvider(
  ref: string,
  answer: (ref: string) => string,
): Promise<ScriptedProvider> {
  const port = Number(process.env.WRAPT_E2E_AI_PORT);
  if (!port) throw new Error('WRAPT_E2E_AI_PORT is set by dev/e2e.sh');
  const requests: MessagesBody[] = [];
  const server: Server = createServer((request, response) => {
    void (async () => {
      if (request.method !== 'POST' || !request.url?.startsWith('/v1/messages')) {
        response.writeHead(404, { 'Content-Type': 'application/json' }).end('{}');
        return;
      }
      const body = JSON.parse(await read(request)) as MessagesBody;
      requests.push(body);
      const reply = hasToolResult(body)
        ? message('end_turn', [{ type: 'text', text: answer(ref) }])
        : message('tool_use', [
            {
              type: 'tool_use',
              id: `toolu_e2e_${String(requests.length)}`,
              name: 'wrapt_get',
              input: { refs: [ref] },
            },
          ]);
      response.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(reply));
    })();
  });
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', resolve);
  });
  return {
    requests,
    close: () =>
      new Promise<void>((resolve) => {
        server.close(() => {
          resolve();
        });
      }),
  };
}
