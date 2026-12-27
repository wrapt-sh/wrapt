import { describe, expect, it } from 'vitest';
import { MAX_INVITE_EMAILS } from '@/shell/admin/invites/rows';
import { PLUGIN_GROUPS, pluginCountText, PRESETS, presetOf } from './catalog';
import { MAX_INVITES, readInvites } from './people';

const tiles = PLUGIN_GROUPS.flatMap((g) => g.plugins);

describe('the plugins of the questions', () => {
  it('mark what needs a public address', () => {
    expect(tiles.filter((p) => p.public).map((p) => p.id)).toEqual([
      'revenue',
      'web-analytics',
      'product-analytics',
      'ab-tests',
    ]);
  });
});

describe('the presets', () => {
  it('are none, Tasks with Boards and Notes, and everything', () => {
    expect(PRESETS.map((p) => p.title)).toEqual(['Will decide later', 'Basic', 'Full']);
    expect(PRESETS.map((p) => p.plugins.length)).toEqual([0, 3, 11]);
  });

  it('are recognised whatever the order, and a choice of one’s own is none of them', () => {
    expect(presetOf(['notes', 'tasks', 'boards'])).toBe('basic');
    expect(presetOf([])).toBe('later');
    expect(presetOf(tiles.map((p) => p.id))).toBe('full');
    expect(presetOf(['tasks'])).toBeNull();
    expect(presetOf(['tasks', 'notes', 'crm'])).toBeNull();
  });

  it('counts in words', () => {
    expect(pluginCountText([])).toBe('');
    expect(pluginCountText(['tasks'])).toBe('1 plugin');
    expect(pluginCountText(['tasks', 'crm'])).toBe('2 plugins');
  });
});

describe('readInvites', () => {
  it('reads one address per line, or with commas, once each', () => {
    expect(readInvites(' Lena@wrapt.example\nomar@wrapt.example, lena@wrapt.example ')).toEqual({
      emails: ['lena@wrapt.example', 'omar@wrapt.example'],
      problem: null,
    });
  });

  it('names an address that is none', () => {
    expect(readInvites('lena@wrapt.example\nomar').problem).toBe('"omar" is not an email address.');
  });

  it('has the limit of the server', () => {
    expect(MAX_INVITES).toBe(MAX_INVITE_EMAILS);
    const many = Array.from({ length: 51 }, (_, i) => `p${String(i)}@wrapt.example`).join('\n');
    expect(readInvites(many).problem).toBe(
      '51 addresses is too many: invite up to 50 now, and the others later.',
    );
  });
});
