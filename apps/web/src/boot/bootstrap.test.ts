import type { Bootstrap } from '@wrapt/api-client/platform';
import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { createStubApi } from '@/data/api';
import { mockBootstrap } from '@/shell/mocks/user';
import {
  isAuthPath,
  loadBootstrap,
  redirectToLogin,
  refetchBootstrap,
  sameAccess,
} from './bootstrap';
import { createFakeLocation } from './location';

const apiAnswering = (getBootstrap: () => Promise<Bootstrap>) => createStubApi({ getBootstrap });

describe('loadBootstrap', () => {
  it('maps 200 to ok', async () => {
    const result = await loadBootstrap(apiAnswering(() => Promise.resolve(mockBootstrap)));
    expect(result).toEqual({ kind: 'ok', bootstrap: mockBootstrap });
  });

  it('maps 401 to unauthenticated', async () => {
    const error = new ApiError({ kind: 'unauthenticated', status: 401 });
    expect(await loadBootstrap(apiAnswering(() => Promise.reject(error)))).toEqual({
      kind: 'unauthenticated',
    });
  });

  it('maps 5xx and network failures to failed, keeping an ApiError', async () => {
    const server = new ApiError({ kind: 'server', status: 503 });
    const a = await loadBootstrap(apiAnswering(() => Promise.reject(server)));
    expect(a).toEqual({ kind: 'failed', error: server });
    const b = await loadBootstrap(apiAnswering(() => Promise.reject(new TypeError('offline'))));
    expect(b).toMatchObject({ kind: 'failed', error: { kind: 'network' } });
  });
});

describe('redirectToLogin', () => {
  it('replaces the location with /auth/login and the encoded return path, search and hash', () => {
    const location = createFakeLocation('/inbox/mentions?x=1&y=a b#row-3');
    expect(redirectToLogin(location)).toBe(true);
    expect(location.navigations).toEqual([
      {
        kind: 'replace',
        url: `/auth/login?return=${encodeURIComponent('/inbox/mentions?x=1&y=a%20b#row-3')}`,
      },
    ]);
  });

  it('never redirects from a path under /auth/', () => {
    for (const path of ['/auth', '/auth/login', '/auth/callback?code=x']) {
      const location = createFakeLocation(path);
      expect(redirectToLogin(location)).toBe(false);
      expect(location.navigations).toEqual([]);
    }
    expect(isAuthPath('/authors')).toBe(false);
  });
});

describe('refetchBootstrap (plan D14)', () => {
  const changed = (patch: Partial<Bootstrap>): Bootstrap => ({ ...mockBootstrap, ...patch });
  const refetch = (next: () => Promise<Bootstrap>) =>
    refetchBootstrap(apiAnswering(next), mockBootstrap);

  it('is same when role, data classes, features and modules match, in any order', async () => {
    const reordered = changed({
      data_classes: ['crm.pii'],
      features: [...mockBootstrap.features].reverse(),
      modules: [...mockBootstrap.modules].reverse(),
    });
    expect(await refetch(() => Promise.resolve(reordered))).toBe('same');
  });

  it.each([
    ['role', { role: 'member' as const }],
    ['data classes', { data_classes: ['crm.pii', 'revenue'] as Bootstrap['data_classes'] }],
    ['features', { features: ['beta'] }],
    ['modules', { modules: ['tasks', 'notes'] }],
    ['isolation', { isolation: !mockBootstrap.isolation }],
    [
      'project list',
      {
        projects: [
          {
            id: '0198f0c0-0000-7000-8000-0000000000a1',
            slug: 'launch',
            name: 'Launch',
            role: 'admin' as const,
            modules: [{ id: 'tasks', enabled: true }],
          },
        ],
      },
    ],
  ])('is changed when the %s differ', async (_name, patch) => {
    expect(await refetch(() => Promise.resolve(changed(patch)))).toBe('changed');
  });

  it('is unauthenticated on 401 and same when the refetch fails', async () => {
    const reject = (error: Error) => () => Promise.reject(error);
    expect(await refetch(reject(new ApiError({ kind: 'unauthenticated', status: 401 })))).toBe(
      'unauthenticated',
    );
    expect(await refetch(reject(new ApiError({ kind: 'server', status: 500 })))).toBe('same');
  });

  it('compares a different user as changed', () => {
    expect(
      sameAccess(mockBootstrap, changed({ user: { ...mockBootstrap.user, id: 'someone-else' } })),
    ).toBe(false);
  });

  it('compares a project module switch as changed', () => {
    const project = {
      id: '0198f0c0-0000-7000-8000-0000000000a2',
      slug: 'launch',
      name: 'Launch',
      role: 'admin' as const,
      modules: [{ id: 'tasks', enabled: true }],
    };
    const on = changed({ isolation: true, projects: [project] });
    const off = changed({
      isolation: true,
      projects: [{ ...project, modules: [{ id: 'tasks', enabled: false }] }],
    });
    expect(sameAccess(on, on)).toBe(true);
    expect(sameAccess(on, off)).toBe(false);
  });
});
