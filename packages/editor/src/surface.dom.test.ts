import { describe, expect, it } from 'vitest';
import { EDITOR_SURFACE_ATTRIBUTE, isInsideEditorSurface } from './surface.ts';

describe('isInsideEditorSurface', () => {
  it('is false for null and for nodes outside any surface', () => {
    const outside = document.createElement('button');
    document.body.append(outside);
    expect(isInsideEditorSurface(null)).toBe(false);
    expect(isInsideEditorSurface(outside)).toBe(false);
    outside.remove();
  });

  it('is true for the marked element, its descendants and their text nodes', () => {
    const surface = document.createElement('div');
    surface.setAttribute(EDITOR_SURFACE_ATTRIBUTE, '');
    const input = document.createElement('input');
    const text = document.createTextNode('words');
    surface.append(input, text);
    document.body.append(surface);
    expect(isInsideEditorSurface(surface)).toBe(true);
    expect(isInsideEditorSurface(input)).toBe(true);
    expect(isInsideEditorSurface(text)).toBe(true);
    surface.remove();
  });

  it('with a surface id, counts only the surface stamped with that id', () => {
    const mine = document.createElement('div');
    mine.setAttribute(EDITOR_SURFACE_ATTRIBUTE, 'mine');
    const other = document.createElement('div');
    other.setAttribute(EDITOR_SURFACE_ATTRIBUTE, '');
    const field = document.createElement('input');
    mine.append(field);
    document.body.append(mine, other);
    expect(isInsideEditorSurface(field, 'mine')).toBe(true);
    expect(isInsideEditorSurface(other, 'mine')).toBe(false);
    expect(isInsideEditorSurface(other)).toBe(true);
    mine.remove();
    other.remove();
  });
});
