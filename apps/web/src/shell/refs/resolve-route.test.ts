import { describe, expect, it } from 'vitest';
import { fixtureModules, fixtureModulesCrmFlagged } from '@/test/fixtures/modules';
import type { Viewer } from '../gating';
import { createModuleRegistry } from '../registry';
import { resolveRefRoute } from './resolve-route';

const registry = createModuleRegistry(fixtureModules);
const flagged = createModuleRegistry(fixtureModulesCrmFlagged);
const admin: Viewer = { role: 'admin', features: [] };
const guest: Viewer = { role: 'guest', features: [] };

const route = (splat: string, extra: { t?: number; hash?: string } = {}, viewer = admin) =>
  resolveRefRoute({ splat, ...extra }, registry, viewer);

describe('resolveRefRoute: known prefixes redirect to the module route', () => {
  it.each([
    ['T-205', '/tasks/$ref', { ref: 'T-205' }],
    ['t-205', '/tasks/$ref', { ref: 'T-205' }],
    ['N-4', '/notes/$ref', { ref: 'N-4' }],
    ['M-41', '/meetings/$ref', { ref: 'M-41' }],
    ['TH-1', '/threads/$ref', { ref: 'TH-1' }],
    ['L-3', '/loops/$ref', { ref: 'L-3' }],
    ['AB-14', '/ab/$ref', { ref: 'AB-14' }],
    ['FF-2', '/ab/flags/$ref', { ref: 'FF-2' }],
    ['C-41', '/crm/companies/$ref', { ref: 'C-41' }],
    ['P-3', '/crm/people/$ref', { ref: 'P-3' }],
    ['D-9', '/crm/deals/$ref', { ref: 'D-9' }],
    ['MET-5', '/product/metrics/$ref', { ref: 'MET-5' }],
  ])('%s -> %s', (splat, to, params) => {
    expect(route(splat)).toEqual({ kind: 'redirect', to, params, search: {}, hash: undefined });
  });

  it('maps a child ref and hands the module the parsed KeyRef', () => {
    expect(route('L-3/run-42')).toMatchObject({
      kind: 'redirect',
      to: '/loops/$ref/runs/$run',
      params: { ref: 'L-3', run: '42' },
    });
  });

  it('routes the shell-owned PC prefix to the review inbox', () => {
    expect(route('PC-88')).toEqual({
      kind: 'redirect',
      to: '/inbox/$tab',
      params: { tab: 'review' },
      search: { item: 'PC-88' },
      hash: undefined,
    });
  });
});

describe('resolveRefRoute: anchors', () => {
  it('turns a time anchor into t in seconds', () => {
    expect(route('M-41@12:34')).toMatchObject({ search: { t: 754 } });
    expect(route('M-41@100s')).toMatchObject({ search: { t: 100 } });
    expect(route('M-41@01:00:00')).toMatchObject({ search: { t: 3600 } });
  });

  it('passes an explicit ?t= through, and the ref anchor wins when both are set', () => {
    expect(route('M-41', { t: 90 })).toMatchObject({ search: { t: 90 } });
    expect(route('M-41@12:34', { t: 90 })).toMatchObject({ search: { t: 754 } });
  });

  it('turns a fragment anchor into the hash, and keeps the URL hash otherwise', () => {
    expect(route('M-41#u-311')).toMatchObject({ hash: 'u-311' });
    expect(route('M-41', { hash: 'u-9' })).toMatchObject({ hash: 'u-9' });
    expect(route('M-41#u-311', { hash: 'u-9' })).toMatchObject({ hash: 'u-311' });
  });

  it('keeps the module search and adds t beside it', () => {
    expect(route('PC-88@00:05')).toMatchObject({ search: { item: 'PC-88', t: 5 } });
  });
});

describe('resolveRefRoute: everything else goes to the resolver', () => {
  it('sends an unknown prefix with the canonical ref and anchors', () => {
    expect(route('zz-1@00:05')).toEqual({ kind: 'resolve', ref: 'ZZ-1', t: 5, hash: undefined });
    expect(route('ZZ-1', { hash: 'x' })).toEqual({
      kind: 'resolve',
      ref: 'ZZ-1',
      t: undefined,
      hash: 'x',
    });
  });

  it('sends an external ref (the namespace is lower-cased, the id keeps its case)', () => {
    expect(route('stripe:acme:cus_123')).toMatchObject({
      kind: 'resolve',
      ref: 'stripe:acme:cus_123',
    });
    expect(route('Stripe:Quince:Cus_ABC')).toMatchObject({ ref: 'stripe:Quince:Cus_ABC' });
  });

  it('treats the prefix of a module the viewer cannot see as unknown', () => {
    expect(route('C-41', {}, guest)).toMatchObject({ kind: 'resolve', ref: 'C-41' });
    expect(resolveRefRoute({ splat: 'C-41' }, flagged, admin)).toMatchObject({ kind: 'resolve' });
    expect(
      resolveRefRoute({ splat: 'C-41' }, flagged, { role: 'admin', features: ['module.crm'] }),
    ).toMatchObject({ kind: 'redirect', to: '/crm/companies/$ref' });
  });

  it.each([
    '',
    'nope',
    'T-0',
    'T-0123',
    '%%%',
    'T-1%25',
    'T-1%',
    'L-3%2Frun-42',
    '.',
    '..',
    'M-41@99',
    'a b',
  ])('reports %j as invalid', (splat) => {
    expect(route(splat)).toEqual({ kind: 'invalid' });
  });
});
