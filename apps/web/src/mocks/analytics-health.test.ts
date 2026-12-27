import { describe, expect, it } from 'vitest';
import { resetMockProduct } from './product-analytics';
import { endMockSession, startMockSession } from './state';
import { mockServer, request, tom } from './test-helpers';

mockServer(resetMockProduct);

interface Health {
  namespace: string;
  hours: number;
  received: number;
  rejected: { reason: string; count: number }[];
  sdk_versions: { lib: string; version: string; events: number }[];
}

describe('the ingestion health mock (DT6b I4)', () => {
  it('answers an administrator with the namespace figures', async () => {
    const res = await request('analytics/health?namespace=acme');
    expect(res.status).toBe(200);
    const body = (await res.json()) as Health;
    expect(body).toMatchObject({ namespace: 'acme', hours: 24 });
    expect(body.rejected[0]?.reason).toBe('missing_event');
    expect(body.sdk_versions.length).toBeGreaterThan(0);
  });

  it('scales with the window and refuses a bad one, an unknown namespace and a member', async () => {
    const day = (await (await request('analytics/health?namespace=acme')).json()) as Health;
    const hour = (await (
      await request('analytics/health?namespace=acme&hours=1')
    ).json()) as Health;
    expect(hour.received).toBeLessThan(day.received);
    expect((await request('analytics/health?namespace=acme&hours=0')).status).toBe(422);
    expect((await request('analytics/health')).status).toBe(400);
    expect((await request('analytics/health?namespace=nowhere.example')).status).toBe(404);
    endMockSession();
    startMockSession(tom);
    expect((await request('analytics/health?namespace=acme')).status).toBe(403);
  });
});
