import { CONNECTOR_PRESETS } from '@wrapt/board-engine';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  addSavedStyle,
  CONNECTOR_STYLES_KEY,
  loadSavedStyles,
  MAX_SAVED_STYLES,
  persistSavedStyles,
} from './connector-styles';

const bold = CONNECTOR_PRESETS[1]?.style;
if (!bold) throw new Error('no preset');

beforeEach(() => {
  window.localStorage.clear();
});
afterEach(() => {
  vi.restoreAllMocks();
});

describe('saved connector styles (per viewer, localStorage)', () => {
  it('starts empty and round-trips through the namespaced key', () => {
    expect(loadSavedStyles()).toEqual([]);
    const list = addSavedStyle([], 'Handoff', bold);
    expect(list).not.toBeNull();
    expect(persistSavedStyles(list ?? [])).toBe(true);
    expect(window.localStorage.getItem(CONNECTOR_STYLES_KEY)).not.toBeNull();
    expect(CONNECTOR_STYLES_KEY).toBe('wrapt.boards.connectorStyles.v1');
    const loaded = loadSavedStyles();
    expect(loaded).toHaveLength(1);
    expect(loaded[0]?.name).toBe('Handoff');
    expect(loaded[0]?.style).toEqual(bold);
  });

  it('falls back to nothing saved when the storage cannot be read', () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    expect(loadSavedStyles()).toEqual([]);
  });

  it('reports a failed write instead of throwing', () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('quota');
    });
    expect(persistSavedStyles([])).toBe(false);
  });

  it('drops garbage and invalid entries', () => {
    window.localStorage.setItem(CONNECTOR_STYLES_KEY, '{not json');
    expect(loadSavedStyles()).toEqual([]);
    window.localStorage.setItem(
      CONNECTOR_STYLES_KEY,
      JSON.stringify([
        { id: 'a', name: 'Good', style: bold },
        { id: 'b', name: 'Bad width', style: { ...bold, sw: 500 } },
        { id: 'c', name: 'Missing keys', style: { stroke: 'ink' } },
        { id: 'd', name: '', style: bold },
        'nope',
      ]),
    );
    expect(loadSavedStyles().map((entry) => entry.name)).toEqual(['Good']);
  });

  it('keeps at most 12, trims the name, and refuses an empty name', () => {
    expect(MAX_SAVED_STYLES).toBe(12);
    expect(addSavedStyle([], '   ', bold)).toBeNull();
    expect(addSavedStyle([], 'x'.repeat(40), bold)?.[0]?.name).toHaveLength(24);
    let list = [] as NonNullable<ReturnType<typeof addSavedStyle>>;
    for (let n = 0; n < 12; n += 1) list = addSavedStyle(list, `Style ${String(n)}`, bold) ?? list;
    expect(list).toHaveLength(12);
    expect(addSavedStyle(list, 'One more', bold)).toBeNull();
  });
});
