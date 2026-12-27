import { beforeEach, describe, expect, it } from 'vitest';
import { useHelpStore } from '../keyboard/help-store';
import { usePaletteStore } from './store';

beforeEach(() => {
  usePaletteStore.setState({ open: false });
  useHelpStore.setState({ open: false });
});

describe('palette store', () => {
  it('records the open request and the close', () => {
    expect(usePaletteStore.getState().open).toBe(false);
    usePaletteStore.getState().openPalette();
    expect(usePaletteStore.getState().open).toBe(true);
    usePaletteStore.getState().closePalette();
    expect(usePaletteStore.getState().open).toBe(false);
  });

  it('opening twice stays open; toggle flips', () => {
    usePaletteStore.getState().openPalette();
    usePaletteStore.getState().openPalette();
    expect(usePaletteStore.getState().open).toBe(true);
    usePaletteStore.getState().togglePalette();
    expect(usePaletteStore.getState().open).toBe(false);
  });
});

describe('palette scope', () => {
  it('starts on this project, keeps a choice while open and resets on close', () => {
    usePaletteStore.getState().openPalette();
    expect(usePaletteStore.getState().scope).toBe('this');
    usePaletteStore.getState().setScope('all');
    expect(usePaletteStore.getState().scope).toBe('all');
    usePaletteStore.getState().closePalette();
    expect(usePaletteStore.getState().scope).toBe('this');
  });
});

describe('help store', () => {
  it('records the open request', () => {
    useHelpStore.getState().openHelp();
    expect(useHelpStore.getState().open).toBe(true);
    useHelpStore.getState().closeHelp();
    expect(useHelpStore.getState().open).toBe(false);
  });
});
