import { cleanup, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { whenIdle } from './PaletteHost';
import { resetPaletteLoader, wasPaletteRequested } from './preload';
import { usePaletteStore } from './store';

let idle: (() => void) | undefined;
const requestIdle = vi.fn();
const cancelIdle = vi.fn();

beforeEach(() => {
  resetPaletteLoader();
  usePaletteStore.setState({ open: false, invoker: null });
  idle = undefined;
  requestIdle.mockReset();
  cancelIdle.mockReset();
  requestIdle.mockImplementation((callback: IdleRequestCallback) => {
    idle = () => {
      callback({ didTimeout: false, timeRemaining: () => 50 });
    };
    return 1;
  });
  window.requestIdleCallback = requestIdle;
  window.cancelIdleCallback = cancelIdle;
});
afterEach(() => {
  cleanup();
  // @ts-expect-error -- jsdom has none; remove the stub so other tests take the timer path
  delete window.requestIdleCallback;
  // @ts-expect-error -- as above
  delete window.cancelIdleCallback;
});

const services = () => createFixtureServices({ role: 'admin' });

describe('palette chunk loading', () => {
  it('is not requested at first render; the idle callback starts it', async () => {
    await renderApp('/tasks', { services: services() });
    expect(requestIdle).toHaveBeenCalled();
    expect(wasPaletteRequested()).toBe(false);
    idle?.();
    expect(wasPaletteRequested()).toBe(true);
  });

  it('pointer-enter on the search button starts it', async () => {
    const user = userEvent.setup();
    await renderApp('/tasks', { services: services() });
    expect(wasPaletteRequested()).toBe(false);
    await user.hover(screen.getByRole('button', { name: /Search/ }));
    expect(wasPaletteRequested()).toBe(true);
  });

  it('focus on the search button starts it', async () => {
    const user = userEvent.setup();
    await renderApp('/tasks', { services: services() });
    await user.tab();
    await user.tab();
    screen.getByRole('button', { name: /Search/ }).focus();
    expect(wasPaletteRequested()).toBe(true);
  });

  it('the first open starts it at the latest', async () => {
    await renderApp('/tasks', { services: services() });
    expect(wasPaletteRequested()).toBe(false);
    usePaletteStore.getState().openPalette();
    expect(wasPaletteRequested()).toBe(true);
    usePaletteStore.getState().closePalette();
  });
});

describe('whenIdle', () => {
  it('uses requestIdleCallback where there is one, and can be cancelled', () => {
    const callback = vi.fn();
    const cancel = whenIdle(callback);
    expect(requestIdle).toHaveBeenCalledTimes(1);
    cancel();
    expect(cancelIdle).toHaveBeenCalledWith(1);
  });

  it('falls back to a 2 s timer', () => {
    // @ts-expect-error -- the browsers without requestIdleCallback
    delete window.requestIdleCallback;
    vi.useFakeTimers();
    try {
      const callback = vi.fn();
      whenIdle(callback);
      vi.advanceTimersByTime(1999);
      expect(callback).not.toHaveBeenCalled();
      vi.advanceTimersByTime(1);
      expect(callback).toHaveBeenCalledTimes(1);
      const second = vi.fn();
      whenIdle(second)();
      vi.advanceTimersByTime(5000);
      expect(second).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });
});
