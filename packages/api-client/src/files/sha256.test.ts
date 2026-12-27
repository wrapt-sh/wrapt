import { createHash } from 'node:crypto';
import { describe, expect, it, vi } from 'vitest';
import { sha256 } from './sha256.ts';

describe('upload SHA-256 (E1)', () => {
  it.each(['', 'hello', 'A fictional brief.\n', '🔧'])(
    'hashes %j as lowercase hex using Web Crypto',
    async (text) => {
      expect(await sha256(new Blob([text]))).toBe(createHash('sha256').update(text).digest('hex'));
    },
  );

  it('hashes binary bytes without text conversion', async () => {
    const bytes = new Uint8Array([0, 255, 128, 13, 10, 42]);
    expect(await sha256(new Blob([bytes]))).toBe(createHash('sha256').update(bytes).digest('hex'));
  });

  it('does not read an aborted file', async () => {
    const blob = new Blob(['hello']);
    const read = vi.spyOn(blob, 'arrayBuffer');
    await expect(sha256(blob, AbortSignal.abort())).rejects.toMatchObject({ kind: 'aborted' });
    expect(read).not.toHaveBeenCalled();
  });

  it('stops after a read if canceled during hashing', async () => {
    const controller = new AbortController();
    const blob = new Blob(['hello']);
    vi.spyOn(blob, 'arrayBuffer').mockImplementation(() => {
      controller.abort();
      return Promise.resolve(new ArrayBuffer(0));
    });
    await expect(sha256(blob, controller.signal)).rejects.toMatchObject({ kind: 'aborted' });
  });
});
