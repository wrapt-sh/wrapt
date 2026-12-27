/**
 * The real realtime bridge over the mock socket of the API client, for the tests of what an open
 * screen does when something changes elsewhere: the REST side is MSW's, so a test changes the mock
 * server and then announces the change.
 */
import {
  changeFrame,
  createMockRealtimeServer,
  type MockRealtimeServer,
} from '@wrapt/api-client/realtime/testing';
import type { ChangeFrame } from '@wrapt/api-client/realtime';
import { afterEach } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { createStubApi } from '@/data/api';
import { createRealtimeStep } from '@/data/realtime';
import { mockBootstrap } from '@/shell/mocks/user';
import { queryClient } from './harness';

const cleanups: (() => void)[] = [];
/** Registers the clean-up; call once at the top of a test file. */
export function setupLive(): void {
  afterEach(() => {
    for (const c of cleanups.splice(0)) c();
  });
}

export async function connect(): Promise<MockRealtimeServer> {
  const server = createMockRealtimeServer({ feedSeq: 100 });
  const step = await createRealtimeStep({ WebSocket: server.WebSocket, release: 'test' })({
    bootstrap: mockBootstrap,
    api: createStubApi({ getBootstrap: () => Promise.resolve(mockBootstrap) }),
    queryClient,
    location: createFakeLocation('http://localhost/notes/N-4'),
  });
  if (step?.dispose) cleanups.push(step.dispose);
  await server.flush();
  return server;
}

let feed = 100;
/** A `change` for the page; the review's and the sharing events carry no subject version. */
export function announce(
  server: MockRealtimeServer,
  eventType: string,
  version?: number,
  ref = 'N-4',
): void {
  const subs = [`entity:${ref}`, 'collection:notes'].flatMap((topic) => server.subId(topic) ?? []);
  const frame: ChangeFrame = changeFrame({
    ref,
    event_type: eventType,
    op: 'updated',
    feed_seq: ++feed,
    event_id: `ev-${String(feed)}`,
    subs,
  });
  if (version === undefined) delete (frame as { version?: number }).version;
  else frame.version = version;
  server.emit(frame);
}
