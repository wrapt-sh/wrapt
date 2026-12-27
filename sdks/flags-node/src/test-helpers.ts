import {
  startFakeFlagsServer,
  startFakeReceiver,
  type FakeFlagsServer,
  type FakeReceiver,
} from '@wrapt/analytics-conformance';
import { Analytics } from '@wrapt/analytics-node';
import { Flags, type FlagsOptions } from './flags.ts';

export const CLIENT_KEY = 'sdk-web-example';
export const EXP_ID = '018f2b6c-1111-7000-8000-000000000001';

export function rule(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    key: 'AB-1',
    seed: '0123456789abcdef',
    hashVersion: 2,
    hashAttribute: 'visitor_id',
    variations: [false, true],
    weights: [0.5, 0.5],
    coverage: 1,
    meta: [{ key: 'A' }, { key: 'B' }],
    ...over,
  };
}

export function payload(
  over: { version?: string; rules?: Record<string, unknown>[]; unitType?: string } = {},
): { payload_version: string } & Record<string, unknown> {
  return {
    format: 1,
    client_key: CLIENT_KEY,
    kind: 'browser',
    payload_version: over.version ?? '17',
    features: {
      'new-checkout': { defaultValue: false, rules: over.rules ?? [rule()] },
    },
    experiments: { 'AB-1': { id: EXP_ID, unit_type: over.unitType ?? 'visitor', phase: 2 } },
  };
}

export async function until(check: () => boolean, ms = 3000): Promise<void> {
  const end = Date.now() + ms;
  while (!check()) {
    if (Date.now() > end) throw new Error('timed out waiting for a condition');
    await new Promise((r) => setTimeout(r, 10));
  }
}

export interface Rig {
  server: FakeFlagsServer;
  receiver: FakeReceiver;
  analytics: Analytics;
  flags(extra?: Partial<FlagsOptions>): Flags;
  /** Messages delivered to the fake receiver after flushing. */
  delivered(): Record<string, unknown>[];
  close(): Promise<void>;
}

export async function rig(opts: { publish?: boolean } = {}): Promise<Rig> {
  const server = await startFakeFlagsServer();
  const receiver = await startFakeReceiver();
  const analytics = new Analytics({
    writeKey: 'wk_test_example',
    host: receiver.url,
    flushInterval: 20,
    maxRetries: 1,
  });
  if (opts.publish !== false) server.setPayload(CLIENT_KEY, payload());
  const flags: Flags[] = [];
  return {
    server,
    receiver,
    analytics,
    flags(extra = {}) {
      const f = new Flags({
        clientKey: CLIENT_KEY,
        flagsHost: server.flagsHost,
        analytics,
        pollIntervalMs: 0,
        apiHost: server.url,
        ...extra,
      });
      flags.push(f);
      return f;
    },
    delivered() {
      return receiver.requests.flatMap(
        (q) => (q.body as { batch: Record<string, unknown>[] }).batch,
      );
    },
    async close() {
      for (const f of flags) f.close();
      await analytics.shutdown({ timeout: 1000 });
      await receiver.close();
      await server.close();
    },
  };
}
