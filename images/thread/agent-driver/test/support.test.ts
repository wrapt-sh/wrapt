import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { setImmediate } from 'node:timers/promises';
import type { SDKMessage, SDKUserMessage } from '@anthropic-ai/claude-agent-sdk';
import type { ThreadEvent } from '@openai/codex-sdk';
import type { ClaudeQuery, QueryFactory } from '../src/claude.ts';
import type { CodexFactory } from '../src/codex.ts';
import type { DriverLine, StartCommand } from '../src/protocol.ts';
import type { EventData, EventKind } from '../src/events.ts';

export const start: StartCommand = {
  t: 'start', agent: 'claude', session: '00000000-0000-4000-8000-000000000001',
  resume: false, cwd: '/data/workspace', model: 'fictional-model',
  permission_mode: 'autonomous',
};
export const send = (text = 'Hello', interrupt = false, plan = false) =>
  ({ t: 'send' as const, text, attachments: [], interrupt, ...(plan ? { plan: true } : {}) });

export async function until(predicate: () => boolean): Promise<void> {
  const deadline = Date.now() + 3000;
  while (!predicate()) {
    assert.ok(Date.now() < deadline, 'Expected condition was not reached');
    await setImmediate();
  }
}

export function data<K extends EventKind>(lines: DriverLine[], kind: K): EventData[K][] {
  return lines.flatMap(line => line.t === 'event' && line.event.kind === kind
    ? [line.event.data as EventData[K]] : []);
}

export async function fixture<T>(path: string): Promise<T[]> {
  const source = await readFile(new URL(`fixtures/${path}`, import.meta.url), 'utf8');
  return source.trim().split('\n').map(line => JSON.parse(line) as T);
}

// Replace only unstable identifiers, preserving equality between deltas and final messages.
export function normalize(lines: DriverLine[]): unknown {
  const ids = new Map<string, string>();
  return JSON.parse(JSON.stringify(lines, (key: string, value: unknown) => {
    if (key === 'event_id') return '<event_id>';
    if (key === 'at') return '<at>';
    if (key === 'turn' && value !== null) return '<turn>';
    if (key === 'msg_id' && typeof value === 'string') {
      if (!ids.has(value)) ids.set(value, `<msg_${ids.size + 1}>`);
      return ids.get(value);
    }
    return value;
  }));
}

export async function assertGolden(name: string, lines: DriverLine[]): Promise<void> {
  const expected = JSON.parse(await readFile(new URL(`fixtures/golden/${name}.json`, import.meta.url), 'utf8'));
  assert.deepEqual(normalize(lines), expected);
}

export function fakeClaude(messages: SDKMessage[] = [], ending?: 'end' | Error) {
  let captured: Parameters<QueryFactory>[0] | undefined;
  let input: AsyncIterator<SDKUserMessage> | undefined;
  let closed = false;
  let wakeClose: (() => void) | undefined;
  let interruptCalls = 0;
  const modes: string[] = [];
  const controls: unknown[] = [];
  let failControl: Error | undefined;
  let failMode: Error | undefined;
  // A mode switch the test holds open, as an SDK still answering its control request.
  let hold: { mode: string; gate: Promise<void> } | undefined;
  const inputs: SDKUserMessage[] = [];
  const ordering: string[] = [];
  const closing = new Promise<void>(resolve => { wakeClose = resolve; });
  const query: QueryFactory = params => {
    captured = params;
    assert.notEqual(typeof params.prompt, 'string');
    input = (params.prompt as AsyncIterable<SDKUserMessage>)[Symbol.asyncIterator]();
    // Record each later input the adapter pushes, to prove what happened before it.
    const queue = params.prompt as unknown as { push(value: SDKUserMessage): void };
    const push = queue.push.bind(queue);
    queue.push = value => { ordering.push(`push ${String(value.message.content)}`); push(value); };
    const value: ClaudeQuery = {
      async *[Symbol.asyncIterator]() {
        const first = await input!.next();
        assert.equal(first.done, false);
        inputs.push(first.value!);
        ordering.push('input');
        for (const message of messages) {
          if (closed) return;
          if (message.type === 'system' && message.subtype === 'init') ordering.push('init');
          yield message;
        }
        if (ending instanceof Error) throw ending;
        if (ending === 'end') return;
        await closing;
      },
      async interrupt() { interruptCalls++; return undefined; },
      async setPermissionMode(mode) {
        if (failMode) throw failMode;
        // Recorded when sent: the SDK applies control requests in the order they were sent.
        modes.push(mode); ordering.push(`mode ${mode}`);
        if (hold?.mode === mode) { const { gate } = hold; hold = undefined; await gate; }
      },
      async setModel(model) { ordering.push('setModel'); controls.push(['setModel', model]); if (failControl) throw failControl; },
      async applyFlagSettings(settings) { ordering.push('flags'); controls.push(['flags', settings]); },
      close() { closed = true; wakeClose!(); },
    };
    return value;
  };
  return {
    query, inputs, ordering, modes, controls,
    failModeWith(error: Error) { failMode = error; },
    failControlWith(error: Error) { failControl = error; },
    /** Holds the next switch to `mode` open until the returned function is called. */
    holdMode(mode: string): () => void {
      let release!: () => void;
      hold = { mode, gate: new Promise<void>(resolve => { release = resolve; }) };
      return release;
    },
    get params() { assert.ok(captured); return captured; },
    get closed() { return closed; },
    get interruptCalls() { return interruptCalls; },
    async nextInput() { const next = await input!.next(); if (!next.done) inputs.push(next.value); return next; },
  };
}

export function fakeCodex(messages: ThreadEvent[] = [], block = false, failure?: Error) {
  let options: Parameters<CodexFactory>[0] | undefined;
  const started: unknown[] = [];
  const calls: string[] = [];
  const resumed: unknown[] = [];
  const runs: { text: unknown; signal: AbortSignal | undefined }[] = [];
  const thread = {
      async runStreamed(text: unknown, turnOptions?: { signal?: AbortSignal }) {
        const signal = turnOptions?.signal;
        runs.push({ text, signal });
        calls.push('run');
        return { events: (async function* () {
          for (const message of messages) yield message;
          if (failure) throw failure;
          if (block) {
            await new Promise<void>(resolve => {
              if (signal?.aborted) resolve();
              else signal?.addEventListener('abort', () => resolve(), { once: true });
            });
            throw new Error('The operation was aborted');
          }
        })() };
      },
  };
  class FakeCodex {
    constructor(opts: Parameters<CodexFactory>[0]) { options = opts; }
    startThread(opts?: Parameters<ReturnType<CodexFactory>['startThread']>[0]) {
      started.push(opts); return thread;
    }
    resumeThread(id: string, opts?: Parameters<ReturnType<CodexFactory>['resumeThread']>[1]) {
      resumed.push([id, opts]); calls.push('resume'); return thread;
    }
  }
  const factory: CodexFactory = opts => new FakeCodex(opts);
  return { factory, started, resumed, runs, calls, get options() { return options; } };
}
