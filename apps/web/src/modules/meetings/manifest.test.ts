import { describe, expect, it } from 'vitest';
import manifest from './manifest';

describe('meetings manifest (CC2b G8.1)', () => {
  it('declares the module behind the meetings.enabled feature', () => {
    expect(manifest.id).toBe('meetings');
    expect(manifest.label).toBe('Meetings');
    expect(manifest.icon).toBe('meetings');
    expect(manifest.basePath).toBe('/meetings');
    expect(manifest.gate).toEqual({ feature: 'meetings.enabled' });
  });

  it('is a top-menu module (after Tasks in nav.config.ts) with the three sub-tabs', () => {
    expect(manifest.nav.placement).toBe('top');
    expect(manifest.tabs.map((t) => [t.id, t.label, t.to])).toEqual([
      ['calls', 'Calls', '/meetings'],
      ['actions', 'Action items', '/meetings/actions'],
      ['recorder', 'Recorder', '/meetings/recorder'],
    ]);
    expect(manifest.tabs[1].Count).toBeDefined();
  });

  it('declares the M ref with a chip glyph, hover card, peek and the meeting query', () => {
    expect(manifest.refs).toHaveLength(1);
    const [ref] = manifest.refs;
    expect(ref).toMatchObject({ prefix: 'M', kind: 'meeting', collection: 'meetings' });
    expect(ref.ChipIcon).toBeDefined();
    expect(ref.HoverCard).toBeDefined();
    expect(ref.Peek).toBeDefined();
    expect(ref.entityQuery('M-41').queryKey).toEqual(['meetings', 'entity', 'M-41']);
  });

  it('routes M-n to the meeting page', () => {
    const [ref] = manifest.refs;
    expect(ref.route('M-41')).toEqual({
      to: '/meetings/$key',
      params: { key: 'M-41' },
    });
  });

  it('registers the meeting search row', () => {
    expect(Object.keys(manifest.search)).toEqual(['meeting']);
  });

  it('has no home slot (Home is the launchpad)', () => {
    expect(Object.hasOwn(manifest, 'home')).toBe(false);
  });

  it('registers the two inbox renderers', () => {
    expect(Object.keys(manifest.inbox).sort()).toEqual([
      'meetings.connect_calendar',
      'meetings.recording_failed',
    ]);
  });

  it('offers the Meetings palette entries', () => {
    expect(manifest.commands().map((c) => [c.id, c.title, c.href])).toEqual([
      ['meetings.calls', 'Meetings', '/meetings'],
      ['meetings.actions', 'Action items from meetings', '/meetings/actions'],
      ['meetings.recorder', 'Meetings recorder', '/meetings/recorder'],
    ]);
  });
});
