import { describe, expect, it } from 'vitest';

import { createHandshake, type FrameWindowLike } from './handshake.ts';

interface Posted {
  message: unknown;
  targetOrigin: string;
  transfer: unknown[];
}

function createFrame(): { frame: FrameWindowLike; posted: Posted[] } {
  const posted: Posted[] = [];
  const frame: FrameWindowLike = {
    postMessage: (message, targetOrigin, transfer) => {
      posted.push({ message, targetOrigin, transfer });
    },
  };
  return { frame, posted };
}

function closeTransferred(posted: Posted[]): void {
  for (const entry of posted) {
    for (const item of entry.transfer) {
      (item as MessagePort).close();
    }
  }
}

describe('createHandshake', () => {
  it('posts the hello with the second port transferred and returns the first', () => {
    const { frame, posted } = createFrame();
    const handshake = createHandshake(frame);
    expect(posted).toHaveLength(1);
    const entry = posted[0];
    expect(entry?.targetOrigin).toBe('*');
    expect(entry?.transfer).toHaveLength(1);
    expect(entry?.message).toEqual({ type: 'wrapt.hello', v: 1, nonce: handshake.nonce });
    const transferred = entry?.transfer[0] as MessagePort;
    expect(typeof transferred.postMessage).toBe('function');
    expect(transferred).not.toBe(handshake.port);
    handshake.port.close();
    closeTransferred(posted);
  });

  it('posts nothing but type, v and nonce', () => {
    const { frame, posted } = createFrame();
    const handshake = createHandshake(frame);
    expect(Object.keys(posted[0]?.message as object).sort()).toEqual(['nonce', 'type', 'v']);
    handshake.port.close();
    closeTransferred(posted);
  });

  it('mints a random 16-byte hex nonce each time', () => {
    const { frame, posted } = createFrame();
    const first = createHandshake(frame);
    const second = createHandshake(frame);
    expect(first.nonce).toMatch(/^[0-9a-f]{32}$/);
    expect(second.nonce).toMatch(/^[0-9a-f]{32}$/);
    expect(first.nonce).not.toBe(second.nonce);
    first.port.close();
    second.port.close();
    closeTransferred(posted);
  });

  it('uses the nonce source it is given', () => {
    const { frame, posted } = createFrame();
    const handshake = createHandshake(frame, () => 'fixed');
    expect(handshake.nonce).toBe('fixed');
    expect(posted[0]?.message).toEqual({ type: 'wrapt.hello', v: 1, nonce: 'fixed' });
    handshake.port.close();
    closeTransferred(posted);
  });
});
