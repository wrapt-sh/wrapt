import { describe, expect, it } from 'vitest';
import {
  consentRows,
  firesOn,
  firstProductionHost,
  goalMatches,
  goalsUsing,
  lastSeenText,
  modeLabel,
  nameFromDomain,
  pagesText,
  slugOf,
  trackerSnippet,
} from './format';
import type { Goal, MatchOp, RuleField } from './types';

const rule = (field: RuleField, op: MatchOp, value: string) => ({ field, op, value });

describe('firstProductionHost', () => {
  it('is the first production host, an entry without environment counting as production', () => {
    expect(
      firstProductionHost({
        slug: 's',
        hosts: [
          { host: 'staging.acme.example', environment: 'staging' },
          { host: 'acme.example' },
          { host: 'www.acme.example', environment: 'production' },
        ],
      }),
    ).toBe('acme.example');
  });
  it('falls back to the first host, then to the slug', () => {
    expect(
      firstProductionHost({
        slug: 's',
        hosts: [{ host: 'dev.acme.example', environment: 'dev' }],
      }),
    ).toBe('dev.acme.example');
    expect(firstProductionHost({ slug: 'acme-site', hosts: [] })).toBe('acme-site');
  });
});

describe('consent', () => {
  it('labels the modes', () => {
    expect(modeLabel('consent_required')).toBe('Consent required');
    expect(modeLabel('exempt_measurement')).toBe('Exempt measurement');
    expect(modeLabel('full')).toBe('Full');
  });
  it('lists the regions as written, then Elsewhere', () => {
    expect(
      consentRows({
        version: 2,
        default_mode: 'full',
        modes: { EEA: 'consent_required', FR: 'exempt_measurement' },
      }),
    ).toEqual([
      { label: 'EEA', mode: 'Consent required' },
      { label: 'FR', mode: 'Exempt measurement' },
      { label: 'Elsewhere', mode: 'Full' },
    ]);
  });
  it('writes the tracker snippet with the key', () => {
    expect(trackerSnippet('bk_1')).toBe('<script async src="/_hx/s.js" data-key="bk_1"></script>');
    expect(trackerSnippet('bk_1', 'web')).not.toContain('data-mode');
    expect(trackerSnippet('bk_1', 'app')).toBe(
      '<script async src="/_hx/s.js" data-key="bk_1" data-mode="app"></script>',
    );
  });
});

describe('firesOn (the rule in words)', () => {
  it('writes a click on an element and a page', () => {
    expect(
      firesOn('$click', [
        rule('data_track', 'eq', 'billing-toggle'),
        rule('path', 'eq', '/pricing'),
      ]),
    ).toBe('Click on [data-track=billing-toggle] on /pricing');
  });
  it('writes a form submit', () => {
    expect(firesOn('$form_submit', [rule('form_id', 'eq', 'webinar')])).toBe(
      'Form submit with [form_id=webinar]',
    );
  });
  it.each([
    ['el_id', '[id=go]'],
    ['text', '[text=go]'],
    ['form_id', '[form_id=go]'],
    ['link_host', '[link_host=go]'],
    ['link_path', '[link_path=go]'],
    ['data_track', '[data-track=go]'],
  ] as const)('writes the field %s', (field, shown) => {
    expect(firesOn('$click', [rule(field, 'eq', 'go')])).toBe(`Click on ${shown}`);
  });
  it.each([
    ['neq', '[text is not go]'],
    ['contains', '[text contains go]'],
    ['not_contains', '[text does not contain go]'],
    ['starts_with', '[text starts with go]'],
  ] as const)('writes the element operator %s', (op, shown) => {
    expect(firesOn('$click', [rule('text', op, 'go')])).toBe(`Click on ${shown}`);
  });
  it.each([
    ['eq', 'on /docs'],
    ['neq', 'not on /docs'],
    ['contains', 'on a path containing /docs'],
    ['not_contains', 'on a path not containing /docs'],
    ['starts_with', 'on a path starting with /docs'],
  ] as const)('writes the page operator %s', (op, shown) => {
    expect(firesOn('$click', [rule('path', op, '/docs')])).toBe(`Click ${shown}`);
  });
  it('joins several element rules with "and"', () => {
    expect(
      firesOn('$form_submit', [rule('form_id', 'eq', 'a'), rule('el_id', 'contains', 'b')]),
    ).toBe('Form submit with [form_id=a] and [id contains b]');
  });
});

describe('goalMatches', () => {
  const events = [{ slug: 'pricing_billing_toggle', name: 'Pricing billing toggle' }];
  it('writes a page path goal, exact or prefix', () => {
    expect(goalMatches({ kind: 'path', definition: { pattern: '/docs/*' } })).toBe('Visit /docs/*');
    expect(goalMatches({ kind: 'path', definition: { pattern: '/pricing' } })).toBe(
      'Visit /pricing',
    );
  });
  it('writes an event goal with and without filters', () => {
    expect(
      goalMatches({
        kind: 'event',
        definition: {
          event: 'signup_completed',
          filters: [{ field: 'properties.plan', op: 'eq', value: 'team' }],
        },
      }),
    ).toBe('Event signup_completed where properties.plan = team');
    expect(
      goalMatches({
        kind: 'event',
        definition: {
          event: 'signup_completed',
          filters: [
            { field: 'path', op: 'starts_with', value: '/app' },
            { field: 'host', op: 'neq', value: 'staging.acme.example' },
          ],
        },
      }),
    ).toBe(
      'Event signup_completed where path starts with /app and host is not staging.acme.example',
    );
    expect(goalMatches({ kind: 'event', definition: { event: 'signup_completed' } })).toBe(
      'Event signup_completed',
    );
  });
  it('writes a virtual-event goal with the event name, not the slug', () => {
    expect(
      goalMatches(
        { kind: 'virtual_event', definition: { virtual_event: 'pricing_billing_toggle' } },
        events,
      ),
    ).toBe('Virtual event Pricing billing toggle');
    expect(
      goalMatches({ kind: 'virtual_event', definition: { virtual_event: 'gone' } }, events),
    ).toBe('Virtual event gone');
  });
});

describe('goalsUsing', () => {
  const goal = (slug: string, ve: string, archived = false) =>
    ({
      slug,
      name: slug,
      kind: 'virtual_event',
      definition: { virtual_event: ve },
      archived_at: archived ? '2026-10-20T00:00:00Z' : null,
    }) as unknown as Goal;
  it('lists the live goals that point at the event', () => {
    expect(
      goalsUsing([goal('a', 'x'), goal('b', 'y'), goal('c', 'x', true)], 'x').map((g) => g.slug),
    ).toEqual(['a']);
  });
});

describe('slugOf', () => {
  it('derives a valid slug from a name', () => {
    expect(slugOf('Pricing billing toggle')).toBe('pricing_billing_toggle');
    expect(slugOf('  1st Visit!! ')).toBe('st_visit');
    expect(slugOf('Café menu')).toBe('cafe_menu');
    expect(slugOf('x'.repeat(100))).toHaveLength(64);
    expect(slugOf('123')).toBe('');
  });
});

describe('lastSeenText (D13)', () => {
  const now = new Date('2026-10-28T14:30:00Z');
  it('shows Today with the time, Yesterday, or the date, in the property time zone', () => {
    expect(lastSeenText('2026-10-28T07:12:00Z', 'Europe/Berlin', now)).toBe('Today 08:12');
    expect(lastSeenText('2026-10-27T20:00:00Z', 'Europe/Berlin', now)).toBe('Yesterday');
    expect(lastSeenText('2026-10-18T10:00:00Z', 'Europe/Berlin', now)).toBe('Oct 18');
    expect(lastSeenText('2025-12-03T10:00:00Z', 'Europe/Berlin', now)).toBe('Dec 3, 2025');
  });
  it('counts the day in the property time zone, not UTC', () => {
    // 23:30 UTC on the 27th is already the 28th in Berlin.
    expect(lastSeenText('2026-10-27T23:30:00Z', 'Europe/Berlin', now)).toBe('Today 00:30');
  });
  it('returns the input for a date it cannot read', () => {
    expect(lastSeenText('soon', 'Europe/Berlin', now)).toBe('soon');
  });
});

describe('nameFromDomain (D13)', () => {
  it('turns the registrable label into a name', () => {
    expect(nameFromDomain('vantage-grid.example')).toBe('Vantage Grid');
    expect(nameFromDomain('www.copperline.example')).toBe('Copperline');
    expect(nameFromDomain('kestrel.co.example')).toBe('Kestrel');
    expect(nameFromDomain('localhost')).toBe('Localhost');
  });
});

describe('pagesText (D13)', () => {
  it('joins the paths with a count after the first view', () => {
    expect(
      pagesText([
        { path: '/pricing', views: 3 },
        { path: '/docs/quickstart', views: 1 },
      ]),
    ).toBe('/pricing (3×), /docs/quickstart');
    expect(pagesText([])).toBe('');
  });
});
