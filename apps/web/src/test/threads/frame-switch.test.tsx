import { act, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { open, setupThreadsWorld } from './harness';

/* The frame keeps the routed page across the phone switch (OS3e): rotating a phone must not lose a draft. */
setupThreadsWorld();

const PHONE_QUERY = '(max-width: 767px)';
const original = window.matchMedia.bind(window);
afterEach(() => {
  window.matchMedia = original;
});

/** A controllable matchMedia for the phone query. */
function controllableMedia() {
  const listeners = new Set<() => void>();
  const state = { phone: false };
  window.matchMedia = (query: string) =>
    ({
      get matches() {
        return query === PHONE_QUERY && state.phone;
      },
      media: query,
      addEventListener: (_type: string, listener: () => void) => listeners.add(listener),
      removeEventListener: (_type: string, listener: () => void) => listeners.delete(listener),
    }) as unknown as MediaQueryList;
  return {
    set(phone: boolean) {
      state.phone = phone;
      act(() => {
        for (const listener of listeners) listener();
      });
    },
  };
}

describe('the frame keeps the routed page across the phone switch (OS3e)', () => {
  it('keeps the same composer node and its typed text when the viewport crosses 768 px', async () => {
    const media = controllableMedia();
    await open('/threads/TH-2');
    const main = document.getElementById('main');
    if (!main) throw new Error('Missing main');
    const box = await screen.findByLabelText('Message Codex');
    await userEvent.setup().type(box, 'half-written prompt');
    media.set(true);
    expect(await screen.findByRole('navigation', { name: 'Primary' })).toBeVisible();
    expect(document.getElementById('main')).toBe(main);
    expect(screen.getByLabelText('Message Codex')).toBe(box);
    expect(box).toHaveValue('half-written prompt');
    media.set(false);
    expect(screen.getByLabelText('Message Codex')).toBe(box);
  });
});
