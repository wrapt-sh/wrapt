import { act, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { channelTopic } from '@wrapt/api-client/realtime';
import { appendStream, emitChunk, emitFrame, subIdsFor, subscribedTopics } from '@/mocks/realtime';
import { mockThreads } from '@/mocks/threads';
import type { ThreadEventV1 } from '@wrapt/api-client/platform';
import { open, setupThreadsWorld, startRealtime } from './harness';

/*
 * The chat stream over the mock socket (AG6b D1, D5): live events, deduplication with the REST
 * history, deltas in the incremental mode, a pointer chunk, a gap, a lost ACL and an unsupported
 * stream.
 */
setupThreadsWorld();

const outputTopic = (key: string) => channelTopic('thread', key, 'output');
const deltaTopic = (key: string) => channelTopic('thread', key, 'delta');

const record = (key: string) => {
  const rec = mockThreads.threads.get(key);
  if (!rec) throw new Error(`fixture ${key}`);
  return rec;
};

/** Adds an event to the thread as the server would; `stream: false` leaves the socket out of it. */
function serverEvent(
  key: string,
  kind: ThreadEventV1['kind'],
  data: unknown,
  options: { stream?: boolean } = {},
): ThreadEventV1 {
  const rec = record(key);
  const event = {
    v: 1,
    thread: key,
    seq: (rec.events.at(-1)?.seq ?? 0) + 1,
    at: new Date().toISOString(),
    origin: 'chat',
    kind,
    data,
  } as ThreadEventV1;
  rec.events.push(event);
  if (options.stream !== false)
    act(() => {
      appendStream(outputTopic(key), event.seq, event);
    });
  return event;
}

const delta = (key: string, offset: number, msgId: string, text: string) => {
  act(() => {
    emitChunk(deltaTopic(key), offset, {
      v: 1,
      thread: key,
      origin: 'chat',
      kind: 'message.agent.delta',
      at: new Date().toISOString(),
      data: { msg_id: msgId, text },
    });
  });
};

const subscribed = async (topic: string) => {
  await waitFor(() => {
    expect(subscribedTopics()).toContain(topic);
  });
};

describe('live events', () => {
  it('adds an event from the socket once, even when the history already has it', async () => {
    startRealtime();
    await open('/threads/TH-2');
    await screen.findByText(/Interim read/, { selector: 'h2' });
    await subscribed(outputTopic('TH-2'));
    const last = record('TH-2').events.at(-1);
    if (last)
      act(() => {
        appendStream(outputTopic('TH-2'), last.seq, last);
      });
    serverEvent('TH-2', 'message.agent', {
      msg_id: 'live-1',
      text: 'A fresh answer from the socket.',
    });
    expect(await screen.findByText('A fresh answer from the socket.')).toBeVisible();
    expect(screen.getAllByText('A fresh answer from the socket.')).toHaveLength(1);
  });

  it('takes an event the socket never delivered once it is live (catch-up over /events)', async () => {
    startRealtime();
    await open('/threads/TH-2');
    await subscribed(outputTopic('TH-2'));
    serverEvent(
      'TH-2',
      'message.agent',
      { msg_id: 'quiet-1', text: 'Only the REST route knows.' },
      { stream: false },
    );
    // A later event over the socket is above the buffer's first offset: the gap is repaired.
    const next = serverEvent(
      'TH-2',
      'message.agent',
      { msg_id: 'quiet-2', text: 'And then this.' },
      { stream: false },
    );
    act(() => {
      emitFrame({
        t: 'gap',
        sub: subIdsFor(outputTopic('TH-2'))[0] ?? '',
        from: next.seq - 1,
        to: next.seq,
      });
    });
    expect(await screen.findByText('Only the REST route knows.')).toBeVisible();
    expect(await screen.findByText('And then this.')).toBeVisible();
  });

  it('fetches the event behind a pointer chunk', async () => {
    startRealtime();
    await open('/threads/TH-2');
    await subscribed(outputTopic('TH-2'));
    const big = `${'A long answer. '.repeat(700)}THE END`;
    serverEvent('TH-2', 'message.agent', { msg_id: 'big-1', text: big });
    expect(await screen.findByText(/THE END$/)).toBeVisible();
  });
});

describe('deltas', () => {
  it('builds the full text from several incremental chunks, then the final message replaces it', async () => {
    startRealtime();
    await open('/threads/TH-2');
    await subscribed(deltaTopic('TH-2'));
    delta('TH-2', 1, 'stream-1', 'I will ');
    delta('TH-2', 2, 'stream-1', 'add the ');
    delta('TH-2', 3, 'stream-1', 'check.');
    expect(await screen.findByText('I will add the check.')).toBeVisible();
    serverEvent('TH-2', 'message.agent', {
      msg_id: 'stream-1',
      text: 'I will add the check. Done.',
    });
    expect(await screen.findByText('I will add the check. Done.')).toBeVisible();
    expect(screen.queryByText('I will add the check.')).toBeNull();
  });

  it('applies chunks that arrive out of order by offset', async () => {
    startRealtime();
    await open('/threads/TH-2');
    await subscribed(deltaTopic('TH-2'));
    delta('TH-2', 2, 'stream-2', 'world');
    delta('TH-2', 1, 'stream-2', 'Hello ');
    expect(await screen.findByText('Hello world')).toBeVisible();
  });

  it('shows live tool output while a tool runs', async () => {
    startRealtime();
    await open('/threads/TH-6');
    await subscribed(deltaTopic('TH-6'));
    act(() => {
      emitChunk(deltaTopic('TH-6'), 1, {
        v: 1,
        thread: 'TH-6',
        origin: 'chat',
        kind: 'tool.output.delta',
        at: new Date().toISOString(),
        data: { call_id: 'c-4', chunk: 'Creating pull request…\n' },
      });
    });
    await waitFor(() => {
      expect(
        screen
          .getAllByLabelText('Output')
          .some((o) => o.textContent.includes('Creating pull request…')),
      ).toBe(true);
    });
  });
});

describe('access and support', () => {
  it('replaces the view when access is lost', async () => {
    startRealtime();
    await open('/threads/TH-2');
    await subscribed(outputTopic('TH-2'));
    act(() => {
      emitFrame({ t: 'error', sub: subIdsFor(outputTopic('TH-2'))[0] ?? '', code: 'forbidden' });
    });
    expect(await screen.findByText('You no longer have access to this thread')).toBeVisible();
    expect(screen.queryByLabelText(/Message Codex/)).toBeNull();
  });

  it('keeps the REST history when the stream is unsupported', async () => {
    startRealtime();
    await open('/threads/TH-2');
    await subscribed(outputTopic('TH-2'));
    act(() => {
      emitFrame({ t: 'error', sub: subIdsFor(outputTopic('TH-2'))[0] ?? '', code: 'unsupported' });
    });
    const region = await screen.findByRole('region', { name: 'Conversation' });
    expect(await within(region).findAllByText(/./)).not.toHaveLength(0);
    expect(screen.queryByText('You no longer have access to this thread')).toBeNull();
  });

  it('works without a socket: the history is enough', async () => {
    await open('/threads/TH-2');
    expect(await screen.findByLabelText(/Message Codex/)).toBeVisible();
  });
});
