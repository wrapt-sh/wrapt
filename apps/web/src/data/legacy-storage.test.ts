import { afterEach, describe, expect, it } from 'vitest';
import { migrateLegacyStorage } from './legacy-storage';

afterEach(() => {
  localStorage.clear();
  sessionStorage.clear();
});

describe('migrateLegacyStorage', () => {
  it('copies a harness.* key to wrapt.* and removes the old key', () => {
    localStorage.setItem('harness.theme', 'dark');
    localStorage.setItem('harness.shortcuts.single-key', 'off');
    migrateLegacyStorage();
    expect(localStorage.getItem('wrapt.theme')).toBe('dark');
    expect(localStorage.getItem('wrapt.shortcuts.single-key')).toBe('off');
    expect(localStorage.getItem('harness.theme')).toBeNull();
    expect(localStorage.getItem('harness.shortcuts.single-key')).toBeNull();
  });

  it('keeps the new value when both keys exist, and still removes the old key', () => {
    localStorage.setItem('harness.theme', 'dark');
    localStorage.setItem('wrapt.theme', 'light');
    migrateLegacyStorage();
    expect(localStorage.getItem('wrapt.theme')).toBe('light');
    expect(localStorage.getItem('harness.theme')).toBeNull();
  });

  it('copies a workplace.* key to wrapt.* and removes the old key', () => {
    localStorage.setItem('workplace.theme', 'dark');
    localStorage.setItem('workplace.shortcuts.single-key', 'off');
    migrateLegacyStorage();
    expect(localStorage.getItem('wrapt.theme')).toBe('dark');
    expect(localStorage.getItem('wrapt.shortcuts.single-key')).toBe('off');
    expect(localStorage.getItem('workplace.theme')).toBeNull();
    expect(localStorage.getItem('workplace.shortcuts.single-key')).toBeNull();
  });

  it('keeps an existing wrapt.* value over a workplace.* one', () => {
    localStorage.setItem('workplace.theme', 'dark');
    localStorage.setItem('wrapt.theme', 'light');
    migrateLegacyStorage();
    expect(localStorage.getItem('wrapt.theme')).toBe('light');
    expect(localStorage.getItem('workplace.theme')).toBeNull();
  });

  it('prefers the workplace.* value over the harness.* one and removes both', () => {
    localStorage.setItem('harness.theme', 'light');
    localStorage.setItem('workplace.theme', 'dark');
    migrateLegacyStorage();
    expect(localStorage.getItem('wrapt.theme')).toBe('dark');
    expect(localStorage.getItem('workplace.theme')).toBeNull();
    expect(localStorage.getItem('harness.theme')).toBeNull();
    expect(localStorage.length).toBe(1);
  });

  it('touches only keys that start with the old prefix', () => {
    localStorage.setItem('other.theme', 'x');
    localStorage.setItem('myharness.theme', 'y');
    localStorage.setItem('harness-theme', 'z');
    localStorage.setItem('workplace-theme', 'w');
    localStorage.setItem('mywrapt.theme', 'v');
    migrateLegacyStorage();
    expect(localStorage.getItem('other.theme')).toBe('x');
    expect(localStorage.getItem('myharness.theme')).toBe('y');
    expect(localStorage.getItem('harness-theme')).toBe('z');
    expect(localStorage.getItem('workplace-theme')).toBe('w');
    expect(localStorage.getItem('mywrapt.theme')).toBe('v');
    expect(localStorage.length).toBe(5);
  });

  it('migrates session storage too, and keeps the two storages apart', () => {
    sessionStorage.setItem('harness.mock.session', '{"a":1}');
    localStorage.setItem('harness.theme', 'dark');
    migrateLegacyStorage();
    expect(sessionStorage.getItem('wrapt.mock.session')).toBe('{"a":1}');
    expect(sessionStorage.getItem('harness.mock.session')).toBeNull();
    expect(sessionStorage.getItem('wrapt.theme')).toBeNull();
    expect(localStorage.getItem('wrapt.theme')).toBe('dark');
  });

  it('ignores a storage that throws and still migrates the others', () => {
    const broken = {
      get length(): number {
        throw new Error('blocked');
      },
      key: () => {
        throw new Error('blocked');
      },
      getItem: () => {
        throw new Error('blocked');
      },
      setItem: () => {
        throw new Error('blocked');
      },
      removeItem: () => {
        throw new Error('blocked');
      },
      clear: () => {
        throw new Error('blocked');
      },
    } as Storage;
    localStorage.setItem('harness.theme', 'dark');
    expect(() => {
      migrateLegacyStorage([broken, localStorage]);
    }).not.toThrow();
    expect(localStorage.getItem('wrapt.theme')).toBe('dark');
  });

  it('is idempotent', () => {
    localStorage.setItem('harness.theme', 'dark');
    migrateLegacyStorage();
    localStorage.setItem('wrapt.theme', 'light');
    migrateLegacyStorage();
    expect(localStorage.getItem('wrapt.theme')).toBe('light');
    expect(localStorage.getItem('harness.theme')).toBeNull();
    expect(localStorage.length).toBe(1);
  });
});
