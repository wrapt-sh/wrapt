import { afterEach, describe, expect, it, vi } from 'vitest';
import { downloadBlob } from './download';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
describe('downloadBlob', () => {
  it('downloads with the supplied filename, removes the link and revokes the object URL', () => {
    vi.useFakeTimers();
    const create = vi.fn(() => 'blob:example');
    const revoke = vi.fn();
    vi.stubGlobal(
      'URL',
      Object.assign(class extends URL {}, { createObjectURL: create, revokeObjectURL: revoke }),
    );
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      expect(this.download).toBe('wrapt-audit.csv');
      expect(this.href).toBe('blob:example');
      expect(this.isConnected).toBe(true);
    });
    const blob = new Blob(['audit']);
    downloadBlob(blob, 'wrapt-audit.csv');
    expect(click).toHaveBeenCalledOnce();
    expect(create).toHaveBeenCalledWith(blob);
    expect(document.querySelector('a[download]')).toBeNull();
    vi.runAllTimers();
    expect(revoke).toHaveBeenCalledWith('blob:example');
  });
});
